#[cfg(any(not(target_family = "wasm"), custom_runtime_wasi_threads))]
use std::thread;
use std::{
  collections::VecDeque,
  future::Future,
  pin::Pin,
  sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex, Weak,
  },
  task::Context,
};

use futures::task::{waker_ref, ArcWake};
use napi::bindgen_prelude::{AsyncRuntimeTask, Error, Result, Status};
use rustc_hash::FxHashMap;

use super::{lock, task::Task, RuntimeState};

#[derive(Default)]
pub(super) struct SchedulerState {
  pub(super) queue: VecDeque<Arc<Task>>,
  pub(super) tasks: FxHashMap<usize, Arc<Task>>,
  pub(super) task_refs: Vec<Weak<Task>>,
  block_on_refs: Vec<Weak<BlockOnWaker>>,
  pub(super) accepting: bool,
  pub(super) generation: usize,
  next_task_id: usize,
  draining: bool,
  active_polls: usize,
}

pub(super) struct SchedulerQuiescence {
  task_refs: Vec<Weak<Task>>,
  block_on_refs: Vec<Weak<BlockOnWaker>>,
}

impl SchedulerQuiescence {
  pub(super) fn validate_retained_wakers(self) {
    // Every scheduler-owned strong reference is gone at this point. An
    // upgrade can therefore only come from a reference retained outside the
    // scheduler, including a cloned task Waker whose vtable lives in this
    // addon image. Returning would let Node unload code that the reference can
    // still invoke, so the unsafe AsyncRuntime contract requires failing
    // closed.
    let retained_task_waker = self
      .task_refs
      .into_iter()
      .any(|task| task.upgrade().is_some());
    let retained_block_on_waker = self
      .block_on_refs
      .into_iter()
      .any(|waker| waker.upgrade().is_some());
    if retained_task_waker || retained_block_on_waker {
      eprintln!(
        "custom async runtime shutdown found an externally retained task waker or block_on waker"
      );
      std::process::abort();
    }
  }
}

impl SchedulerState {
  pub(super) fn reserve_task_id(&mut self) -> usize {
    loop {
      self.next_task_id = self.next_task_id.wrapping_add(1);
      if !self.tasks.contains_key(&self.next_task_id) {
        return self.next_task_id;
      }
    }
  }
}

impl RuntimeState {
  pub(super) fn start_scheduler(&self) -> Result<()> {
    let mut scheduler = lock(&self.scheduler);
    if scheduler.accepting {
      self.accepting.store(true, Ordering::Release);
      return Ok(());
    }
    scheduler.task_refs.retain(|task| task.strong_count() != 0);
    scheduler
      .block_on_refs
      .retain(|waker| waker.strong_count() != 0);
    if scheduler.draining
      || scheduler.active_polls != 0
      || !scheduler.tasks.is_empty()
      || !scheduler.queue.is_empty()
      || !scheduler.task_refs.is_empty()
      || !scheduler.block_on_refs.is_empty()
    {
      return Err(Error::new(
        Status::GenericFailure,
        "custom async runtime cannot restart before its previous scheduler generation is quiescent",
      ));
    }
    scheduler.generation = scheduler.generation.wrapping_add(1);
    scheduler.accepting = true;
    drop(scheduler);
    self.accepting.store(true, Ordering::Release);
    Ok(())
  }

  pub(super) fn register_task(
    self: &Arc<Self>,
    task: AsyncRuntimeTask,
  ) -> std::result::Result<Arc<Task>, AsyncRuntimeTask> {
    let mut scheduler = lock(&self.scheduler);
    if !scheduler.accepting {
      return Err(task);
    }
    let id = scheduler.reserve_task_id();
    let task = Arc::new(Task {
      id,
      generation: scheduler.generation,
      future: Mutex::new(Some(Box::pin(task))),
      runtime: Arc::downgrade(self),
      queued: AtomicBool::new(true),
      cancelled: AtomicBool::new(false),
    });
    scheduler.task_refs.retain(|task| task.strong_count() != 0);
    scheduler.task_refs.push(Arc::downgrade(&task));
    scheduler.tasks.insert(id, Arc::clone(&task));
    scheduler.queue.push_back(Arc::clone(&task));
    Self::notify_block_on_waiters(&mut scheduler);
    Ok(task)
  }

  pub(super) fn enqueue(self: &Arc<Self>, task: Arc<Task>) -> bool {
    if task.cancelled.load(Ordering::Acquire) {
      return false;
    }
    if task.queued.swap(true, Ordering::AcqRel) {
      return false;
    }
    let mut scheduler = lock(&self.scheduler);
    let registered = scheduler
      .tasks
      .get(&task.id)
      .is_some_and(|registered| Arc::ptr_eq(registered, &task));
    if !scheduler.accepting
      || scheduler.generation != task.generation
      || !registered
      || task.cancelled.load(Ordering::Acquire)
    {
      task.queued.store(false, Ordering::Release);
      return false;
    }
    scheduler.queue.push_back(task);
    Self::notify_block_on_waiters(&mut scheduler);
    true
  }

  fn notify_block_on_waiters(scheduler: &mut SchedulerState) {
    scheduler
      .block_on_refs
      .retain(|waker| waker.strong_count() != 0);
    for waiter in &scheduler.block_on_refs {
      if let Some(waiter) = waiter.upgrade() {
        waiter.notify();
      }
    }
  }

  pub(crate) fn drain(self: &Arc<Self>) {
    {
      let mut scheduler = lock(&self.scheduler);
      if scheduler.draining || !scheduler.accepting || scheduler.queue.is_empty() {
        return;
      }
      scheduler.draining = true;
    }

    let mut drain = DrainGuard {
      runtime: Arc::clone(self),
      active: true,
    };
    while let Some(task) = self.next_task() {
      task.queued.store(false, Ordering::Release);
      task.poll();
    }
    drain.active = false;
  }

  fn has_ready_tasks(&self) -> bool {
    let scheduler = lock(&self.scheduler);
    scheduler.accepting && !scheduler.queue.is_empty()
  }

  fn next_task(&self) -> Option<Arc<Task>> {
    let mut scheduler = lock(&self.scheduler);
    if scheduler.accepting {
      if let Some(task) = scheduler.queue.pop_front() {
        return Some(task);
      }
    }
    scheduler.draining = false;
    self.scheduler_idle.notify_all();
    None
  }

  fn finish_drain(&self) {
    let mut scheduler = lock(&self.scheduler);
    scheduler.draining = false;
    self.scheduler_idle.notify_all();
  }

  pub(super) fn begin_poll(self: &Arc<Self>, task: &Arc<Task>) -> Option<PollGuard> {
    let mut scheduler = lock(&self.scheduler);
    let registered = scheduler
      .tasks
      .get(&task.id)
      .is_some_and(|registered| Arc::ptr_eq(registered, task));
    if !scheduler.accepting
      || scheduler.generation != task.generation
      || !registered
      || task.cancelled.load(Ordering::Acquire)
    {
      return None;
    }
    scheduler.active_polls += 1;
    Some(PollGuard {
      runtime: Arc::clone(self),
    })
  }

  fn finish_poll(&self) {
    let mut scheduler = lock(&self.scheduler);
    scheduler.active_polls -= 1;
    self.scheduler_idle.notify_all();
  }

  pub(super) fn finish_task(&self, task: &Task) {
    let mut scheduler = lock(&self.scheduler);
    if scheduler
      .tasks
      .get(&task.id)
      .is_some_and(|registered| std::ptr::eq(Arc::as_ptr(registered), task))
    {
      scheduler.tasks.remove(&task.id);
    }
  }

  /// Stop accepting new work on every lane, without waiting for anything already accepted.
  ///
  /// [`Self::quiesce_scheduler`] clears `SchedulerState::accepting` too, but that is the call
  /// that waits, so it belongs to phase 2 of the two-phase teardown. Phase 1 has to close
  /// admission by itself: the host turns its event loop between the phases, and for that whole
  /// window `AsyncRuntime::begin_shutdown` requires the backend to keep rejecting submissions.
  /// The `RuntimeState::accepting` atomic alone does not do it — the blocking lane and the
  /// parked-task hand-off read it, but an ordinary `spawn` is admitted by `register_task`,
  /// which gates on the scheduler's own flag.
  pub(super) fn close_admission(&self) {
    self.accepting.store(false, Ordering::Release);
    lock(&self.scheduler).accepting = false;
  }

  pub(super) fn quiesce_scheduler(&self) -> SchedulerQuiescence {
    self.accepting.store(false, Ordering::Release);
    let (tasks, queued, task_refs, block_on_refs) = {
      let mut scheduler = lock(&self.scheduler);
      scheduler.accepting = false;
      let tasks = std::mem::take(&mut scheduler.tasks)
        .into_values()
        .collect::<Vec<_>>();
      let queued = std::mem::take(&mut scheduler.queue);
      let task_refs = std::mem::take(&mut scheduler.task_refs);
      let block_on_refs = std::mem::take(&mut scheduler.block_on_refs);
      (tasks, queued, task_refs, block_on_refs)
    };

    for task in &tasks {
      task.cancel();
    }
    drop(queued);

    let mut scheduler = lock(&self.scheduler);
    while scheduler.draining || scheduler.active_polls != 0 {
      scheduler = self
        .scheduler_idle
        .wait(scheduler)
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    }
    drop(scheduler);
    drop(tasks);

    SchedulerQuiescence {
      task_refs,
      block_on_refs,
    }
  }

  #[cfg(test)]
  pub(super) fn shutdown_scheduler(&self) {
    self.quiesce_scheduler().validate_retained_wakers();
  }

  pub(crate) fn drive_block_on(
    self: &Arc<Self>,
    mut future: Pin<&mut dyn Future<Output = ()>>,
  ) -> Result<()> {
    self.block_on_calls.fetch_add(1, Ordering::Relaxed);
    let signal = Arc::new(BlockOnWaker {
      notified: AtomicBool::new(false),
      #[cfg(any(not(target_family = "wasm"), custom_runtime_wasi_threads))]
      thread: thread::current(),
    });
    {
      let mut scheduler = lock(&self.scheduler);
      scheduler
        .block_on_refs
        .retain(|waker| waker.strong_count() != 0);
      scheduler.block_on_refs.push(Arc::downgrade(&signal));
    }
    let waker = waker_ref(&signal);
    let mut context = Context::from_waker(&waker);

    loop {
      signal.prepare_poll();
      self.block_on_polls.fetch_add(1, Ordering::Relaxed);
      if future.as_mut().poll(&mut context).is_ready() {
        return Ok(());
      }

      self.drain();
      if !signal.wait(self) {
        return Err(Error::new(
          Status::WouldDeadlock,
          "custom runtime block_on cannot make progress without a wake",
        ));
      }
    }
  }
}

struct DrainGuard {
  runtime: Arc<RuntimeState>,
  active: bool,
}

impl Drop for DrainGuard {
  fn drop(&mut self) {
    if self.active {
      self.runtime.finish_drain();
    }
  }
}

pub(super) struct PollGuard {
  runtime: Arc<RuntimeState>,
}

impl Drop for PollGuard {
  fn drop(&mut self) {
    self.runtime.finish_poll();
  }
}

struct BlockOnWaker {
  notified: AtomicBool,
  #[cfg(any(not(target_family = "wasm"), custom_runtime_wasi_threads))]
  thread: thread::Thread,
}

impl BlockOnWaker {
  fn prepare_poll(&self) {
    self.notified.store(false, Ordering::Release);
  }

  fn notify(&self) {
    self.notified.store(true, Ordering::Release);
    #[cfg(any(not(target_family = "wasm"), custom_runtime_wasi_threads))]
    self.thread.unpark();
  }

  fn wait(&self, runtime: &RuntimeState) -> bool {
    #[cfg(any(not(target_family = "wasm"), custom_runtime_wasi_threads))]
    {
      while !self.notified.swap(false, Ordering::AcqRel) && !runtime.has_ready_tasks() {
        thread::park();
      }
      true
    }

    #[cfg(all(target_family = "wasm", not(custom_runtime_wasi_threads)))]
    {
      self.notified.swap(false, Ordering::AcqRel) || runtime.has_ready_tasks()
    }
  }
}

impl ArcWake for BlockOnWaker {
  fn wake_by_ref(waker: &Arc<Self>) {
    waker.notify();
  }
}
