use std::{
  collections::VecDeque,
  future::Future,
  pin::Pin,
  sync::{
    atomic::{AtomicBool, AtomicUsize, Ordering},
    Arc, Condvar, Mutex, MutexGuard, Once, OnceLock, Weak,
  },
  task::{Context, Poll},
};

#[cfg(any(not(target_family = "wasm"), custom_runtime_wasi_threads))]
use std::thread;
#[cfg(not(target_family = "wasm"))]
use std::{
  path::Path,
  task::Waker,
  time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

#[cfg(all(feature = "tokio-rt", not(target_family = "wasm")))]
use std::sync::mpsc;

use futures::task::{waker_ref, ArcWake};
use napi::bindgen_prelude::{
  register_async_runtime, shutdown_async_runtime, start_async_runtime, AsyncBlock,
  AsyncBlockBuilder, AsyncGenerator, AsyncRuntime, AsyncRuntimeGuard, AsyncRuntimeRejection,
  AsyncRuntimeTask, Buffer, Env, Error, JsValue, Object, PromiseRaw, Result, Status, Unknown,
};
// `set_named_property` on the global object; only the wasm-only
// registration-failure hook needs it.
#[cfg(target_family = "wasm")]
use napi::bindgen_prelude::JsObjectValue;
use napi_derive::napi;
use rustc_hash::FxHashMap;

static RUNTIME_STATE: OnceLock<Arc<RuntimeState>> = OnceLock::new();
static RUNTIME_REGISTRATION: Once = Once::new();
static BACKEND_IDENTITY: OnceLock<String> = OnceLock::new();
#[cfg(not(target_family = "wasm"))]
static EXTERNALLY_RETAINED_TASK_WAKER: Mutex<Option<Waker>> = Mutex::new(None);

type BlockingWork = Box<dyn FnOnce() + Send + 'static>;

thread_local! {
  /// The `TestRuntime::enter` guards alive on this thread: the backend's context is entered.
  static ENTERED_ON_THREAD: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(not(target_family = "wasm"))]
const BLOCKING_WORKER_COUNT: usize = 2;
#[cfg(not(target_family = "wasm"))]
const BLOCKING_QUEUE_CAPACITY: usize = 64;
#[cfg(all(target_family = "wasm", not(custom_runtime_wasi_threads)))]
const THREADLESS_WASI_BLOCKING_UNSUPPORTED: &str =
  "custom async runtime blocking work is unsupported on threadless wasm32-wasip1";

#[derive(Default)]
struct SchedulerState {
  queue: VecDeque<Arc<Task>>,
  tasks: FxHashMap<usize, Arc<Task>>,
  task_refs: Vec<Weak<Task>>,
  block_on_refs: Vec<Weak<BlockOnWaker>>,
  accepting: bool,
  generation: usize,
  next_task_id: usize,
  draining: bool,
  active_polls: usize,
}

struct SchedulerQuiescence {
  task_refs: Vec<Weak<Task>>,
  block_on_refs: Vec<Weak<BlockOnWaker>>,
}

impl SchedulerQuiescence {
  fn validate_retained_wakers(self) {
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
  fn reserve_task_id(&mut self) -> usize {
    loop {
      self.next_task_id = self.next_task_id.wrapping_add(1);
      if !self.tasks.contains_key(&self.next_task_id) {
        return self.next_task_id;
      }
    }
  }
}

/// Tasks handed to a background worker thread that simply holds them until shutdown.
///
/// Only the threaded WASI build has a background thread of its own, and this is the only way
/// this example can put a task somewhere other than the JavaScript thread: everywhere else on
/// wasm it polls tasks inline and runs blocking work inline too. A task parked here is dropped
/// by the worker, on the worker, which is the cross-thread cancellation the napi cancel mailbox
/// exists for (`crates/napi/src/tokio_runtime.rs`, `WASM_CANCEL_MAILBOX`).
#[cfg(all(target_family = "wasm", custom_runtime_wasi_threads))]
#[derive(Default)]
struct ParkedTaskState {
  /// Written by the JavaScript thread, taken by the worker.
  inbox: Vec<AsyncRuntimeTask>,
  /// How many tasks the worker thread currently owns. Observable from JavaScript so a test can
  /// wait for the hand-off to have actually happened instead of guessing a turn count.
  holding: usize,
  shutting_down: bool,
  /// Keep the worker inside its loop after the shutdown was published, until JavaScript calls
  /// `releaseParkedWorker()`.
  ///
  /// The whole point of the two-phase teardown, made reproducible: work that cannot finish
  /// without a JavaScript turn, on a thread the teardown joins. A single-call
  /// `napi_prepare_wasm_env_cleanup` joins this worker from the JavaScript thread, so the turn
  /// it is waiting for can never come; the two-phase form yields that turn between
  /// `napi_prepare_wasm_env_cleanup_begin` and `…_finish`.
  hold_until_released: bool,
  /// Set by the worker as it leaves its loop, so `shutdown_work_pending` can answer without
  /// joining anything.
  finished: bool,
  worker: Option<thread::JoinHandle<()>>,
}

#[cfg(not(target_family = "wasm"))]
#[derive(Default)]
struct BlockingPoolState {
  queue: VecDeque<BlockingWork>,
  workers: Vec<thread::JoinHandle<()>>,
  accepting: bool,
  active: usize,
  generation: usize,
}

#[derive(Default)]
struct RuntimeState {
  scheduler: Mutex<SchedulerState>,
  scheduler_idle: Condvar,
  #[cfg(not(target_family = "wasm"))]
  blocking_pool: Mutex<BlockingPoolState>,
  #[cfg(not(target_family = "wasm"))]
  blocking_ready: Condvar,
  #[cfg(all(target_family = "wasm", custom_runtime_wasi_threads))]
  parked_tasks: Mutex<ParkedTaskState>,
  #[cfg(all(target_family = "wasm", custom_runtime_wasi_threads))]
  parked_tasks_ready: Condvar,
  #[cfg(all(target_family = "wasm", custom_runtime_wasi_threads))]
  park_next_spawn_on_worker: AtomicBool,
  accepting: AtomicBool,
  reject_next_spawn: AtomicBool,
  reject_next_blocking_spawn: AtomicBool,
  defer_next_spawn_drain: AtomicBool,
  defer_next_task_wake: AtomicBool,
  #[cfg(all(feature = "tokio-rt", not(target_family = "wasm")))]
  shutdown_probe: Mutex<Option<ShutdownProbe>>,
  #[cfg(all(feature = "tokio-rt", not(target_family = "wasm")))]
  shutdown_probe_starts: AtomicUsize,
  #[cfg(all(feature = "tokio-rt", not(target_family = "wasm")))]
  shutdown_probe_stops: AtomicUsize,
  #[cfg(all(feature = "tokio-rt", not(target_family = "wasm")))]
  shutdown_probe_active: AtomicBool,
  module_init_calls: AtomicUsize,
  runtime_registration_calls: AtomicUsize,
  backend_drop_calls: AtomicUsize,
  start_calls: AtomicUsize,
  shutdown_calls: AtomicUsize,
  enter_calls: AtomicUsize,
  exit_calls: AtomicUsize,
  active_guards: AtomicUsize,
  spawn_calls: AtomicUsize,
  synchronous_spawn_completions: AtomicUsize,
  spawn_blocking_calls: AtomicUsize,
  wake_calls: AtomicUsize,
  task_polls: AtomicUsize,
  completed_tasks: AtomicUsize,
  block_on_calls: AtomicUsize,
  block_on_polls: AtomicUsize,
}

impl RuntimeState {
  fn start_scheduler(&self) -> Result<()> {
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

  fn register_task(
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

  fn enqueue(self: &Arc<Self>, task: Arc<Task>) -> bool {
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

  fn drain(self: &Arc<Self>) {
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

  fn begin_poll(self: &Arc<Self>, task: &Arc<Task>) -> Option<PollGuard> {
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

  fn finish_task(&self, task: &Task) {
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
  fn close_admission(&self) {
    self.accepting.store(false, Ordering::Release);
    lock(&self.scheduler).accepting = false;
  }

  fn quiesce_scheduler(&self) -> SchedulerQuiescence {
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
  fn shutdown_scheduler(&self) {
    self.quiesce_scheduler().validate_retained_wakers();
  }

  fn submit_backend_blocking(
    self: &Arc<Self>,
    work: BlockingWork,
  ) -> std::result::Result<(), AsyncRuntimeRejection<BlockingWork>> {
    if self
      .reject_next_blocking_spawn
      .swap(false, Ordering::AcqRel)
    {
      return Err(AsyncRuntimeRejection::new(
        work,
        Error::new(
          Status::QueueFull,
          "custom runtime rejected the blocking task",
        ),
      ));
    }
    if !self.accepting.load(Ordering::Acquire) {
      return Err(AsyncRuntimeRejection::new(
        work,
        Error::new(
          Status::Cancelled,
          "custom runtime is not accepting blocking work",
        ),
      ));
    }

    #[cfg(not(target_family = "wasm"))]
    {
      self.submit_blocking_work(work).map_err(|work| {
        AsyncRuntimeRejection::new(
          work,
          Error::new(
            Status::QueueFull,
            "custom runtime blocking queue is full or stopped",
          ),
        )
      })?;
      self.spawn_blocking_calls.fetch_add(1, Ordering::Relaxed);
      Ok(())
    }

    #[cfg(all(target_family = "wasm", not(custom_runtime_wasi_threads)))]
    {
      Err(AsyncRuntimeRejection::new(
        work,
        Error::new(Status::GenericFailure, THREADLESS_WASI_BLOCKING_UNSUPPORTED),
      ))
    }

    #[cfg(all(target_family = "wasm", custom_runtime_wasi_threads))]
    {
      work();
      self.spawn_blocking_calls.fetch_add(1, Ordering::Relaxed);
      Ok(())
    }
  }

  fn drive_block_on(self: &Arc<Self>, mut future: Pin<&mut dyn Future<Output = ()>>) -> Result<()> {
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

  /// Hand a task to the parked-task worker, starting that worker on first use.
  ///
  /// Runs on: the JavaScript thread (this is reached from `spawn`). The task itself is never
  /// polled — it only has to exist somewhere other than here until shutdown drops it.
  #[cfg(all(target_family = "wasm", custom_runtime_wasi_threads))]
  fn park_task_on_worker(
    self: &Arc<Self>,
    task: AsyncRuntimeTask,
  ) -> std::result::Result<(), AsyncRuntimeRejection<AsyncRuntimeTask>> {
    let mut parked = lock(&self.parked_tasks);
    if parked.shutting_down || !self.accepting.load(Ordering::Acquire) {
      return Err(AsyncRuntimeRejection::new(
        task,
        Error::new(Status::Cancelled, "custom runtime is not accepting tasks"),
      ));
    }
    if parked.worker.is_none() {
      let state = Arc::clone(self);
      match thread::Builder::new()
        .name("napi-custom-runtime-parked-tasks".to_owned())
        .spawn(move || state.parked_task_worker_loop())
      {
        Ok(worker) => {
          parked.finished = false;
          parked.worker = Some(worker);
        }
        Err(error) => {
          return Err(AsyncRuntimeRejection::new(
            task,
            Error::new(
              Status::GenericFailure,
              format!("failed to start custom runtime parked-task worker: {error}"),
            ),
          ));
        }
      }
    }
    parked.inbox.push(task);
    self.parked_tasks_ready.notify_all();
    self.spawn_calls.fetch_add(1, Ordering::Relaxed);
    Ok(())
  }

  /// Runs on: the parked-task worker thread. Owns every parked task on its own stack, so the
  /// drop at the end — and with it the cancellation that rejects each task's promise — happens
  /// on this thread, not on the JavaScript thread that is meanwhile inside
  /// `napi_prepare_wasm_env_cleanup`.
  #[cfg(all(target_family = "wasm", custom_runtime_wasi_threads))]
  fn parked_task_worker_loop(self: Arc<Self>) {
    let mut held: Vec<AsyncRuntimeTask> = Vec::new();
    let mut parked = lock(&self.parked_tasks);
    loop {
      held.append(&mut parked.inbox);
      parked.holding = held.len();
      // `hold_until_released` is the JavaScript turn this thread is waiting for: nothing but a
      // `releaseParkedWorker()` call from the JavaScript thread clears it.
      if parked.shutting_down && !parked.hold_until_released {
        break;
      }
      parked = self
        .parked_tasks_ready
        .wait(parked)
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    }
    // Before the lock is released, so a `shutdown_work_pending` poll cannot see this thread as
    // still live once it has left the loop.
    parked.finished = true;
    // Drop outside the lock: a cancellation calls back into napi, which must never run while
    // this example holds one of its own mutexes.
    drop(parked);
    held.clear();
  }

  /// Runs on: the JavaScript thread, from `begin_shutdown`. Publishes the shutdown and wakes the
  /// worker without joining it, so the caller can go back to its event loop.
  #[cfg(all(target_family = "wasm", custom_runtime_wasi_threads))]
  fn begin_parked_task_worker_shutdown(&self) {
    let mut parked = lock(&self.parked_tasks);
    parked.shutting_down = true;
    self.parked_tasks_ready.notify_all();
  }

  /// Whether the parked-task worker is still inside its loop: the non-blocking poll for the
  /// window between the two shutdown phases.
  #[cfg(all(target_family = "wasm", custom_runtime_wasi_threads))]
  fn parked_task_worker_running(&self) -> bool {
    let parked = lock(&self.parked_tasks);
    parked.worker.is_some() && !parked.finished
  }

  /// Runs on: the JavaScript thread, from `shutdown`. Joins the worker, so every parked task is
  /// already destroyed — and its cancellation already parked in napi's mailbox — by the time
  /// `AsyncRuntime::shutdown` returns.
  #[cfg(all(target_family = "wasm", custom_runtime_wasi_threads))]
  fn shutdown_parked_task_worker(&self) {
    let worker = {
      let mut parked = lock(&self.parked_tasks);
      parked.shutting_down = true;
      self.parked_tasks_ready.notify_all();
      parked.worker.take()
    };
    if let Some(worker) = worker {
      let _ = worker.join();
    }
    let leftover = {
      let mut parked = lock(&self.parked_tasks);
      parked.shutting_down = false;
      // Only after the join: clearing the hold before it would release a worker JavaScript
      // never released, which is exactly the wait this fixture exists to reproduce.
      parked.hold_until_released = false;
      parked.finished = false;
      parked.holding = 0;
      std::mem::take(&mut parked.inbox)
    };
    drop(leftover);
  }

  #[cfg(not(target_family = "wasm"))]
  fn start_blocking_pool(self: &Arc<Self>) -> Result<()> {
    let mut pool = lock(&self.blocking_pool);
    if pool.accepting {
      return Ok(());
    }
    if pool.active != 0 || !pool.queue.is_empty() || !pool.workers.is_empty() {
      return Err(Error::new(
        Status::GenericFailure,
        "custom async runtime cannot restart before its previous blocking worker generation is quiescent",
      ));
    }

    pool.generation = pool.generation.wrapping_add(1);
    let generation = pool.generation;
    pool.accepting = true;
    for index in 0..BLOCKING_WORKER_COUNT {
      let state = Arc::clone(self);
      match thread::Builder::new()
        .name(format!("napi-custom-runtime-blocking-{generation}-{index}"))
        .spawn(move || state.blocking_worker_loop())
      {
        Ok(worker) => pool.workers.push(worker),
        Err(error) => {
          pool.accepting = false;
          let queued = std::mem::take(&mut pool.queue);
          let workers = std::mem::take(&mut pool.workers);
          self.blocking_ready.notify_all();
          drop(pool);
          drop(queued);
          let mut worker_panicked = false;
          for worker in workers {
            worker_panicked |= worker.join().is_err();
          }
          let suffix = if worker_panicked {
            "; a partially started blocking worker panicked during rollback"
          } else {
            ""
          };
          return Err(Error::new(
            Status::GenericFailure,
            format!("failed to start custom runtime blocking worker: {error}{suffix}"),
          ));
        }
      }
    }
    Ok(())
  }

  #[cfg(not(target_family = "wasm"))]
  fn submit_blocking_work(&self, work: BlockingWork) -> std::result::Result<(), BlockingWork> {
    let mut pool = lock(&self.blocking_pool);
    if !pool.accepting || pool.queue.len() >= BLOCKING_QUEUE_CAPACITY {
      return Err(work);
    }
    pool.queue.push_back(work);
    self.blocking_ready.notify_one();
    Ok(())
  }

  #[cfg(not(target_family = "wasm"))]
  fn blocking_worker_loop(self: Arc<Self>) {
    loop {
      let work = {
        let mut pool = lock(&self.blocking_pool);
        while pool.accepting && pool.queue.is_empty() {
          pool = self
            .blocking_ready
            .wait(pool)
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
        if !pool.accepting {
          return;
        }
        let work = pool
          .queue
          .pop_front()
          .expect("an accepting blocking worker wakes only for queued work");
        pool.active += 1;
        work
      };
      let _active = BlockingWorkGuard {
        runtime: Arc::clone(&self),
      };
      work();
    }
  }

  #[cfg(not(target_family = "wasm"))]
  fn finish_blocking_work(&self) {
    let mut pool = lock(&self.blocking_pool);
    pool.active -= 1;
  }

  #[cfg(not(target_family = "wasm"))]
  fn shutdown_blocking_pool(&self) -> Result<()> {
    let (queued, workers) = {
      let mut pool = lock(&self.blocking_pool);
      pool.accepting = false;
      let queued = std::mem::take(&mut pool.queue);
      let workers = std::mem::take(&mut pool.workers);
      self.blocking_ready.notify_all();
      (queued, workers)
    };

    drop(queued);
    let mut worker_panicked = false;
    for worker in workers {
      worker_panicked |= worker.join().is_err();
    }
    let pool = lock(&self.blocking_pool);
    debug_assert_eq!(pool.active, 0);
    debug_assert!(pool.queue.is_empty());
    debug_assert!(pool.workers.is_empty());
    drop(pool);

    if worker_panicked {
      Err(Error::new(
        Status::GenericFailure,
        "custom async runtime blocking worker panicked",
      ))
    } else {
      Ok(())
    }
  }

  #[cfg(all(feature = "tokio-rt", not(target_family = "wasm")))]
  fn start_shutdown_probe(
    self: &Arc<Self>,
    started_path: String,
    stopped_path: String,
  ) -> Result<()> {
    let mut probe = lock(&self.shutdown_probe);
    if probe.is_some() {
      return Err(Error::new(
        Status::GenericFailure,
        "custom runtime shutdown probe is already running",
      ));
    }

    let (stop_tx, stop_rx) = mpsc::sync_channel(0);
    let (started_tx, started_rx) = mpsc::sync_channel(1);
    let state = Arc::clone(self);
    let worker = thread::Builder::new()
      .name("napi-custom-runtime-shutdown-probe".to_owned())
      .spawn(move || {
        state.shutdown_probe_active.store(true, Ordering::Release);
        state.shutdown_probe_starts.fetch_add(1, Ordering::Relaxed);
        let start_result = write_file(Path::new(&started_path), "started")
          .map_err(|error| format!("failed to publish shutdown probe startup: {error}"));
        let started = start_result.is_ok();
        let _ = started_tx.send(start_result);
        if started {
          let _ = stop_rx.recv();
          let _ = write_file(Path::new(&stopped_path), "stopped");
        }
        state.shutdown_probe_active.store(false, Ordering::Release);
        state.shutdown_probe_stops.fetch_add(1, Ordering::Relaxed);
      })
      .map_err(|error| {
        Error::new(
          Status::GenericFailure,
          format!("failed to start custom runtime shutdown probe: {error}"),
        )
      })?;

    match started_rx.recv_timeout(Duration::from_secs(10)) {
      Ok(Ok(())) => {
        *probe = Some(ShutdownProbe {
          stop: stop_tx,
          worker,
        });
        Ok(())
      }
      Ok(Err(error)) => {
        let _ = worker.join();
        Err(Error::new(Status::GenericFailure, error))
      }
      Err(error) => {
        drop(stop_tx);
        let _ = worker.join();
        Err(Error::new(
          Status::GenericFailure,
          format!("custom runtime shutdown probe did not start: {error}"),
        ))
      }
    }
  }

  #[cfg(all(feature = "tokio-rt", not(target_family = "wasm")))]
  fn stop_shutdown_probe(&self) -> Result<()> {
    let Some(probe) = lock(&self.shutdown_probe).take() else {
      return Ok(());
    };
    let _ = probe.stop.send(());
    probe.worker.join().map_err(|_| {
      Error::new(
        Status::GenericFailure,
        "custom runtime shutdown probe panicked",
      )
    })
  }
}

#[cfg(all(feature = "tokio-rt", not(target_family = "wasm")))]
struct ShutdownProbe {
  stop: mpsc::SyncSender<()>,
  worker: thread::JoinHandle<()>,
}

#[cfg(all(feature = "tokio-rt", not(target_family = "wasm")))]
#[derive(Default)]
struct DuplicateProbeRuntime {
  stopped_path: Mutex<Option<String>>,
}

#[cfg(all(feature = "tokio-rt", not(target_family = "wasm")))]
impl DuplicateProbeRuntime {
  fn with_probe(started_path: String, stopped_path: String) -> Result<Self> {
    // `module_init` runs while the native loader lock is held. Keep a
    // rejected duplicate dormant: a worker started here can block on lazy
    // symbol resolution while this thread waits to join it.
    write_file(Path::new(&started_path), "started").map_err(|error| {
      Error::new(
        Status::GenericFailure,
        format!("failed to publish duplicate probe startup: {error}"),
      )
    })?;
    Ok(Self {
      stopped_path: Mutex::new(Some(stopped_path)),
    })
  }
}

#[cfg(all(feature = "tokio-rt", not(target_family = "wasm")))]
unsafe impl AsyncRuntime for DuplicateProbeRuntime {
  fn spawn(
    &self,
    task: AsyncRuntimeTask,
  ) -> std::result::Result<(), AsyncRuntimeRejection<AsyncRuntimeTask>> {
    Err(AsyncRuntimeRejection::new(
      task,
      Error::from_reason("duplicate probe runtime does not accept tasks"),
    ))
  }

  fn block_on(&self, _future: Pin<&mut dyn Future<Output = ()>>) -> Result<()> {
    Ok(())
  }

  fn shutdown(&self) -> Result<()> {
    let Some(stopped_path) = lock(&self.stopped_path).take() else {
      return Ok(());
    };
    write_file(Path::new(&stopped_path), "stopped").map_err(|error| {
      Error::new(
        Status::GenericFailure,
        format!("failed to publish duplicate probe shutdown: {error}"),
      )
    })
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

struct PollGuard {
  runtime: Arc<RuntimeState>,
}

impl Drop for PollGuard {
  fn drop(&mut self) {
    self.runtime.finish_poll();
  }
}

#[cfg(not(target_family = "wasm"))]
struct BlockingWorkGuard {
  runtime: Arc<RuntimeState>,
}

#[cfg(not(target_family = "wasm"))]
impl Drop for BlockingWorkGuard {
  fn drop(&mut self) {
    self.runtime.finish_blocking_work();
  }
}

struct Task {
  id: usize,
  generation: usize,
  future: Mutex<Option<Pin<Box<dyn Future<Output = ()> + Send + 'static>>>>,
  runtime: Weak<RuntimeState>,
  queued: AtomicBool,
  cancelled: AtomicBool,
}

impl Task {
  fn cancel(self: &Arc<Self>) {
    self.cancelled.store(true, Ordering::Release);
    self.queued.store(false, Ordering::Release);
    let future = lock(&self.future).take();
    drop(future);
    if let Some(runtime) = self.runtime.upgrade() {
      runtime.finish_task(self);
    }
  }

  fn poll(self: Arc<Self>) {
    let Some(runtime) = self.runtime.upgrade() else {
      self.cancel();
      return;
    };
    let Some(_poll) = runtime.begin_poll(&self) else {
      self.cancel();
      return;
    };
    let Some(mut future) = lock(&self.future).take() else {
      return;
    };

    runtime.task_polls.fetch_add(1, Ordering::Relaxed);
    let waker = waker_ref(&self);
    let mut context = Context::from_waker(&waker);
    match future.as_mut().poll(&mut context) {
      Poll::Ready(()) => {
        self.cancelled.store(true, Ordering::Release);
        runtime.finish_task(&self);
        runtime.completed_tasks.fetch_add(1, Ordering::Relaxed);
      }
      Poll::Pending => {
        let mut pending = Some(future);
        {
          let mut slot = lock(&self.future);
          if !self.cancelled.load(Ordering::Acquire) {
            *slot = pending.take();
          }
        }
        drop(pending);
        if self.cancelled.load(Ordering::Acquire) {
          runtime.finish_task(&self);
        }
      }
    }
  }
}

impl ArcWake for Task {
  fn wake_by_ref(task: &Arc<Self>) {
    let Some(runtime) = task.runtime.upgrade() else {
      return;
    };
    runtime.wake_calls.fetch_add(1, Ordering::Relaxed);
    if runtime.enqueue(task.clone()) && !runtime.defer_next_task_wake.swap(false, Ordering::AcqRel)
    {
      runtime.drain();
    }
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

struct TestRuntime {
  state: Arc<RuntimeState>,
}

impl Drop for TestRuntime {
  fn drop(&mut self) {
    let _drop_calls = self
      .state
      .backend_drop_calls
      .fetch_add(1, Ordering::Relaxed)
      + 1;
    #[cfg(not(target_family = "wasm"))]
    if let Some(path) = std::env::var_os("NAPI_CUSTOM_RUNTIME_DROP_PROBE") {
      let identity = BACKEND_IDENTITY
        .get()
        .map(String::as_str)
        .unwrap_or("uninitialized");
      let _ = std::fs::write(path, format!("{identity}\n{_drop_calls}\n"));
    }
  }
}

// SAFETY: accepted tasks are tracked by weak identity until shutdown. Shutdown
// closes admission, drops every scheduler-owned future and queue reference,
// waits for active drains and polls, and aborts if any task or block_on waker
// identity still has an external strong reference. Native shutdown also drops
// queued blocking work and joins every blocking worker before checking those
// identities. Backend-owned probe threads are joined before a non-panicking
// shutdown returns.
unsafe impl AsyncRuntime for TestRuntime {
  fn spawn(
    &self,
    task: AsyncRuntimeTask,
  ) -> std::result::Result<(), AsyncRuntimeRejection<AsyncRuntimeTask>> {
    if self.state.reject_next_spawn.swap(false, Ordering::AcqRel) {
      return Err(AsyncRuntimeRejection::new(
        task,
        Error::new(Status::QueueFull, "custom runtime rejected the async task"),
      ));
    }
    #[cfg(all(target_family = "wasm", custom_runtime_wasi_threads))]
    if self
      .state
      .park_next_spawn_on_worker
      .swap(false, Ordering::AcqRel)
    {
      return self.state.park_task_on_worker(task);
    }
    let task = self.state.register_task(task).map_err(|task| {
      AsyncRuntimeRejection::new(
        task,
        Error::new(Status::Cancelled, "custom runtime is not accepting tasks"),
      )
    })?;
    self.state.spawn_calls.fetch_add(1, Ordering::Relaxed);
    if !self
      .state
      .defer_next_spawn_drain
      .swap(false, Ordering::AcqRel)
    {
      self.state.drain();
    }
    if lock(&task.future).is_none() {
      self
        .state
        .synchronous_spawn_completions
        .fetch_add(1, Ordering::Relaxed);
    }
    Ok(())
  }

  fn spawn_blocking(
    &self,
    work: BlockingWork,
  ) -> std::result::Result<(), AsyncRuntimeRejection<BlockingWork>> {
    self.state.submit_backend_blocking(work)
  }

  fn block_on(&self, future: Pin<&mut dyn Future<Output = ()>>) -> Result<()> {
    self.state.drive_block_on(future)
  }

  fn enter(&self) -> Result<Box<dyn AsyncRuntimeGuard + '_>> {
    self.state.enter_calls.fetch_add(1, Ordering::Relaxed);
    self.state.active_guards.fetch_add(1, Ordering::Relaxed);
    ENTERED_ON_THREAD.with(|entered| entered.set(entered.get() + 1));
    Ok(Box::new(TestRuntimeGuard {
      state: self.state.clone(),
    }))
  }

  fn start(&self) -> Result<()> {
    #[cfg(not(target_family = "wasm"))]
    if std::env::var_os("NAPI_CUSTOM_RUNTIME_TEST_START_ERROR").is_some() {
      #[cfg(feature = "tokio-rt")]
      if let (Ok(started_path), Ok(stopped_path)) = (
        std::env::var("NAPI_CUSTOM_RUNTIME_TEST_START_PROBE_STARTED"),
        std::env::var("NAPI_CUSTOM_RUNTIME_TEST_START_PROBE_STOPPED"),
      ) {
        self
          .state
          .start_shutdown_probe(started_path, stopped_path)?;
      }
      return Err(Error::new(
        Status::GenericFailure,
        "injected custom runtime start error",
      ));
    }
    self.state.start_scheduler()?;
    #[cfg(not(target_family = "wasm"))]
    self.state.start_blocking_pool()?;
    self.state.start_calls.fetch_add(1, Ordering::Relaxed);
    Ok(())
  }

  fn shutdown(&self) -> Result<()> {
    self.state.shutdown_calls.fetch_add(1, Ordering::Relaxed);
    self.state.close_admission();
    // Before the scheduler quiesces, so a task parked on the worker is cancelled inside the
    // same `shutdown` call as every scheduler-owned one.
    #[cfg(all(target_family = "wasm", custom_runtime_wasi_threads))]
    self.state.shutdown_parked_task_worker();
    let scheduler_quiescence = self.state.quiesce_scheduler();
    #[cfg(not(target_family = "wasm"))]
    let blocking_shutdown = self.state.shutdown_blocking_pool();
    scheduler_quiescence.validate_retained_wakers();
    #[cfg(all(feature = "tokio-rt", not(target_family = "wasm")))]
    self.state.stop_shutdown_probe()?;
    #[cfg(not(target_family = "wasm"))]
    blocking_shutdown?;
    Ok(())
  }

  /// Phase 1 of the two-phase teardown: publish the stop and wake the parked-task worker, then
  /// return without joining anything.
  ///
  /// The reported work is that worker. It can only leave its loop once JavaScript calls
  /// `releaseParkedWorker()`, and the thread that would have to make that call is the one
  /// inside this teardown — so a host that joins here waits forever, and a host that yields
  /// event-loop turns between the phases does not.
  #[cfg(all(target_family = "wasm", custom_runtime_wasi_threads))]
  fn begin_shutdown(&self) -> Result<bool> {
    // Admission closes here, not in the `quiesce_scheduler` that phase 2 runs: the window
    // between the phases is a host event loop, and a backend owes rejections for all of it.
    self.state.close_admission();
    self.state.begin_parked_task_worker_shutdown();
    Ok(self.shutdown_work_pending())
  }

  #[cfg(all(target_family = "wasm", custom_runtime_wasi_threads))]
  fn shutdown_work_pending(&self) -> bool {
    self.state.parked_task_worker_running()
  }

  /// Phase 2: the whole of [`shutdown`], which is where the join lives. Phase 1 only woke the
  /// worker, so this is the same sequence a single-call teardown runs — it just usually has
  /// nothing left to wait for by the time it gets here.
  #[cfg(all(target_family = "wasm", custom_runtime_wasi_threads))]
  fn finish_shutdown(&self) -> Result<()> {
    self.shutdown()
  }
}

struct TestRuntimeGuard {
  state: Arc<RuntimeState>,
}

impl AsyncRuntimeGuard for TestRuntimeGuard {}

impl Drop for TestRuntimeGuard {
  fn drop(&mut self) {
    ENTERED_ON_THREAD.with(|entered| entered.set(entered.get() - 1));
    self.state.active_guards.fetch_sub(1, Ordering::Relaxed);
    self.state.exit_calls.fetch_add(1, Ordering::Relaxed);
  }
}

struct YieldOnce {
  yielded: bool,
}

impl Future for YieldOnce {
  type Output = ();

  fn poll(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Self::Output> {
    if self.yielded {
      Poll::Ready(())
    } else {
      self.yielded = true;
      context.waker().wake_by_ref();
      Poll::Pending
    }
  }
}

fn yield_once() -> YieldOnce {
  YieldOnce { yielded: false }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
  mutex
    .lock()
    .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn state() -> &'static RuntimeState {
  RUNTIME_STATE
    .get()
    .map(Arc::as_ref)
    .expect("Custom async runtime was not initialized")
}

fn runtime_state() -> &'static Arc<RuntimeState> {
  RUNTIME_STATE
    .get()
    .expect("Custom async runtime was not initialized")
}

fn load(counter: &AtomicUsize) -> u32 {
  counter.load(Ordering::Relaxed) as u32
}

fn backend_identity(state: &Arc<RuntimeState>) -> String {
  #[cfg(not(target_family = "wasm"))]
  {
    let timestamp = SystemTime::now()
      .duration_since(UNIX_EPOCH)
      .unwrap_or_default()
      .as_nanos();
    format!(
      "{}-{timestamp:032x}-{:x}",
      std::process::id(),
      Arc::as_ptr(state) as usize
    )
  }
  #[cfg(target_family = "wasm")]
  format!("wasm-{:x}", Arc::as_ptr(state) as usize)
}

#[napi_derive::module_init]
fn init() {
  let state = Arc::clone(RUNTIME_STATE.get_or_init(|| Arc::new(RuntimeState::default())));
  BACKEND_IDENTITY.get_or_init(|| backend_identity(&state));
  state.module_init_calls.fetch_add(1, Ordering::Relaxed);
  RUNTIME_REGISTRATION.call_once(|| {
    #[cfg(not(target_family = "wasm"))]
    if std::env::var_os("NAPI_CUSTOM_RUNTIME_TEST_MISSING").is_some() {
      return;
    }

    state
      .runtime_registration_calls
      .fetch_add(1, Ordering::Relaxed);
    register_async_runtime(TestRuntime {
      state: Arc::clone(&state),
    });

    #[cfg(not(target_family = "wasm"))]
    if std::env::var_os("NAPI_CUSTOM_RUNTIME_TEST_DUPLICATE").is_some() {
      #[cfg(feature = "tokio-rt")]
      {
        let duplicate = match (
          std::env::var("NAPI_CUSTOM_RUNTIME_TEST_DUPLICATE_PROBE_STARTED"),
          std::env::var("NAPI_CUSTOM_RUNTIME_TEST_DUPLICATE_PROBE_STOPPED"),
        ) {
          (Ok(started_path), Ok(stopped_path)) => {
            DuplicateProbeRuntime::with_probe(started_path, stopped_path)
              .expect("failed to start duplicate runtime probe")
          }
          _ => DuplicateProbeRuntime::default(),
        };
        register_async_runtime(duplicate);
      }
      #[cfg(not(feature = "tokio-rt"))]
      register_async_runtime(TestRuntime { state });
    }
  });
}

#[napi(module_exports)]
pub fn module_exports_hook(_exports: Object, _env: Env) -> Result<()> {
  // NOTE: the old SPI branch wrapped a marker value here to prove that napi
  // leaves the exports wrap slot to the addon. The minimal SPI base still
  // owns that slot for its wasm env-cleanup bookkeeping, so wrapping the
  // exports object would fail module registration on WASI targets.

  // Registration runs with a live `Env`, so an addon can start async work here
  // and *then* fail, leaving a task in flight while instantiation unwinds into
  // the loader's initialization-rollback path. The barrier cancels that task and
  // queues its rejection, so a rollback that destroys the context without
  // draining first strands the promise — which is what the WASI loaders are
  // asserted not to do.
  //
  // Driven by a global rather than an environment variable: the deferred loader
  // builds its `WASI` with no `env`, so `std::env` is empty there.
  #[cfg(target_family = "wasm")]
  {
    let mut global = _env.get_global()?;
    let flag: Unknown =
      global.get_named_property("__napiCustomRuntimeFailRegistrationAfterSpawn")?;
    if !matches!(
      flag.get_type()?,
      napi::ValueType::Undefined | napi::ValueType::Null
    ) {
      // A task that completes right now. `TestRuntime::spawn` drains inline, so
      // this settles before the barrier ever runs — outside it, which is what
      // sends the settle through the threadsafe-function queue and leaves
      // `napi_wasm_env_cleanup_pending` above zero when the rollback starts.
      // Without it the rollback's drain has nothing to wait for and never
      // schedules a macrotask at all, so the failure modes of that scheduling
      // are unreachable.
      let queued = _env.spawn_future(async { Ok(7u32) })?;
      global.set_named_property("__napiRegistrationQueuedPromise", queued)?;
      let promise = _env.spawn_future(std::future::pending::<Result<()>>())?;
      // Escapes into JavaScript before registration fails, so the test can watch
      // it settle even though instantiation never hands out any exports.
      global.set_named_property("__napiRegistrationSpawnedPromise", promise)?;
      return Err(Error::new(
        Status::GenericFailure,
        "module_exports_hook failed on purpose after spawning a task",
      ));
    }
  }
  Ok(())
}

#[napi(object)]
pub struct RuntimeMetrics {
  #[napi(js_name = "backendIdentity")]
  pub backend_identity: String,
  #[napi(js_name = "tokioRuntimeEnabled")]
  pub tokio_runtime_enabled: bool,
  #[napi(js_name = "moduleInitCalls")]
  pub module_init_calls: u32,
  #[napi(js_name = "runtimeRegistrationCalls")]
  pub runtime_registration_calls: u32,
  #[napi(js_name = "backendDropCalls")]
  pub backend_drop_calls: u32,
  #[napi(js_name = "startCalls")]
  pub start_calls: u32,
  #[napi(js_name = "shutdownCalls")]
  pub shutdown_calls: u32,
  #[napi(js_name = "enterCalls")]
  pub enter_calls: u32,
  #[napi(js_name = "exitCalls")]
  pub exit_calls: u32,
  #[napi(js_name = "activeGuards")]
  pub active_guards: u32,
  #[napi(js_name = "spawnCalls")]
  pub spawn_calls: u32,
  #[napi(js_name = "synchronousSpawnCompletions")]
  pub synchronous_spawn_completions: u32,
  #[napi(js_name = "spawnBlockingCalls")]
  pub spawn_blocking_calls: u32,
  #[napi(js_name = "wakeCalls")]
  pub wake_calls: u32,
  #[napi(js_name = "taskPolls")]
  pub task_polls: u32,
  #[napi(js_name = "completedTasks")]
  pub completed_tasks: u32,
  #[napi(js_name = "blockOnCalls")]
  pub block_on_calls: u32,
  #[napi(js_name = "blockOnPolls")]
  pub block_on_polls: u32,
  #[napi(js_name = "shutdownProbeStarts")]
  pub shutdown_probe_starts: u32,
  #[napi(js_name = "shutdownProbeStops")]
  pub shutdown_probe_stops: u32,
  #[napi(js_name = "shutdownProbeActive")]
  pub shutdown_probe_active: bool,
}

#[napi]
pub fn get_runtime_metrics() -> RuntimeMetrics {
  let state = state();
  RuntimeMetrics {
    backend_identity: BACKEND_IDENTITY
      .get()
      .expect("Custom async runtime backend identity was not initialized")
      .clone(),
    tokio_runtime_enabled: cfg!(feature = "tokio-rt"),
    module_init_calls: load(&state.module_init_calls),
    runtime_registration_calls: load(&state.runtime_registration_calls),
    backend_drop_calls: load(&state.backend_drop_calls),
    start_calls: load(&state.start_calls),
    shutdown_calls: load(&state.shutdown_calls),
    enter_calls: load(&state.enter_calls),
    exit_calls: load(&state.exit_calls),
    active_guards: load(&state.active_guards),
    spawn_calls: load(&state.spawn_calls),
    synchronous_spawn_completions: load(&state.synchronous_spawn_completions),
    spawn_blocking_calls: load(&state.spawn_blocking_calls),
    wake_calls: load(&state.wake_calls),
    task_polls: load(&state.task_polls),
    completed_tasks: load(&state.completed_tasks),
    block_on_calls: load(&state.block_on_calls),
    block_on_polls: load(&state.block_on_polls),
    #[cfg(all(feature = "tokio-rt", not(target_family = "wasm")))]
    shutdown_probe_starts: load(&state.shutdown_probe_starts),
    #[cfg(not(all(feature = "tokio-rt", not(target_family = "wasm"))))]
    shutdown_probe_starts: 0,
    #[cfg(all(feature = "tokio-rt", not(target_family = "wasm")))]
    shutdown_probe_stops: load(&state.shutdown_probe_stops),
    #[cfg(not(all(feature = "tokio-rt", not(target_family = "wasm"))))]
    shutdown_probe_stops: 0,
    #[cfg(all(feature = "tokio-rt", not(target_family = "wasm")))]
    shutdown_probe_active: state.shutdown_probe_active.load(Ordering::Acquire),
    #[cfg(not(all(feature = "tokio-rt", not(target_family = "wasm"))))]
    shutdown_probe_active: false,
  }
}

#[napi]
pub async fn async_double(value: u32) -> u32 {
  yield_once().await;
  value * 2
}

#[napi]
pub async fn async_error() -> Result<()> {
  yield_once().await;
  Err(Error::new(
    Status::GenericFailure,
    "custom runtime async error",
  ))
}

#[napi]
pub async fn async_panic() {
  yield_once().await;
  panic!("custom runtime async panic");
}

#[napi]
pub async fn async_panic_string(value: u32) {
  yield_once().await;
  // Panics with a formatted `String` payload (not a `&'static str`), exercising the
  // `downcast_ref::<String>()` fallback in the async-runtime reject path.
  panic!("custom runtime async string panic: {}", value);
}

#[napi]
pub async fn async_never() {
  std::future::pending::<()>().await;
}

static ISSUE3748_DROPS_IN_CONTEXT: AtomicUsize = AtomicUsize::new(0);
static ISSUE3748_DROPS_WITHOUT_CONTEXT: AtomicUsize = AtomicUsize::new(0);

/// napi-rs#3748: like a pooled connection that returns to its pool on drop, this needs the
/// backend's context (its `enter` guard) on the thread that drops it.
struct NeedsContextOnDrop;

impl Drop for NeedsContextOnDrop {
  fn drop(&mut self) {
    if ENTERED_ON_THREAD.with(std::cell::Cell::get) > 0 {
      ISSUE3748_DROPS_IN_CONTEXT.fetch_add(1, Ordering::Relaxed);
    } else {
      ISSUE3748_DROPS_WITHOUT_CONTEXT.fetch_add(1, Ordering::Relaxed);
    }
  }
}

/// napi-rs#3748: a worker terminated while `wait_needing_context_on_drop` is pending drops its
/// future from the env teardown, on the worker's JavaScript thread.
#[napi]
pub struct Issue3748CustomHolder {
  value: u32,
}

#[napi]
impl Issue3748CustomHolder {
  #[napi(constructor)]
  pub fn new(value: u32) -> Self {
    Self { value }
  }

  /// Pending for ever, holding a value whose drop needs the backend's context.
  #[napi]
  pub async fn wait_needing_context_on_drop(&self) -> u32 {
    let _conn = NeedsContextOnDrop;
    std::future::pending::<()>().await;
    self.value
  }
}

#[napi(object)]
pub struct Issue3748CustomDrops {
  pub in_context: u32,
  pub without_context: u32,
}

#[napi]
pub fn issue3748_custom_drops() -> Issue3748CustomDrops {
  Issue3748CustomDrops {
    in_context: load(&ISSUE3748_DROPS_IN_CONTEXT),
    without_context: load(&ISSUE3748_DROPS_WITHOUT_CONTEXT),
  }
}

#[napi]
pub fn test_buffer() -> Buffer {
  Buffer::from(vec![0, 1, 255])
}

#[napi(async_iterator)]
pub struct RuntimeAsyncIterator {
  current: u32,
  max: u32,
  pending_first: bool,
}

#[napi]
impl AsyncGenerator for RuntimeAsyncIterator {
  type Yield = u32;
  type Next = ();
  type Return = ();

  #[allow(clippy::manual_async_fn)]
  fn next(
    &mut self,
    _value: Option<Self::Next>,
  ) -> impl Future<Output = Result<Option<Self::Yield>>> + Send + 'static {
    let current = self.current;
    self.current += 1;
    let max = self.max;
    let pending = self.pending_first && current == 0;
    async move {
      if pending {
        std::future::pending::<()>().await;
      } else {
        yield_once().await;
      }
      Ok((current < max).then_some(current))
    }
  }

  fn catch(
    &mut self,
    _env: Env,
    value: Unknown,
  ) -> impl Future<Output = Result<Option<Self::Yield>>> + Send + 'static {
    let result = value.coerce_to_string().map(|_| None);
    async move { result }
  }
}

#[napi]
impl RuntimeAsyncIterator {
  #[napi(constructor)]
  pub fn new(max: Option<u32>, pending_first: Option<bool>) -> Self {
    Self {
      current: 0,
      max: max.unwrap_or(3),
      pending_first: pending_first.unwrap_or(false),
    }
  }
}

// napi-rs#3608: this example builds with `napi4` natively, where `#[napi]`
// objects carry no type tag. A factory called with another class as `this`
// wraps its value onto an object of that class, whose methods and `&T`
// arguments must then reject it instead of reading the value as their type.
#[napi]
pub struct Issue3608Holder {
  payload: Vec<u8>,
}

#[napi]
impl Issue3608Holder {
  #[napi(factory)]
  pub fn create() -> Self {
    Self {
      payload: vec![1, 2, 3],
    }
  }

  #[napi]
  pub fn payload_len(&self) -> u32 {
    self.payload.len() as u32
  }
}

#[napi]
pub struct Issue3608Other {
  value: f64,
}

#[napi]
impl Issue3608Other {
  #[napi(constructor)]
  pub fn new(value: f64) -> Self {
    Self { value }
  }

  #[napi]
  pub fn value(&self) -> f64 {
    self.value
  }
}

#[napi]
pub fn issue3608_other_value(other: &Issue3608Other) -> f64 {
  other.value
}

#[cfg(not(target_family = "wasm"))]
struct RetainTaskWaker;

#[cfg(not(target_family = "wasm"))]
impl Future for RetainTaskWaker {
  type Output = ();

  fn poll(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Self::Output> {
    *lock(&EXTERNALLY_RETAINED_TASK_WAKER) = Some(context.waker().clone());
    Poll::Pending
  }
}

#[cfg(not(target_family = "wasm"))]
#[napi]
pub async fn retain_task_waker() {
  RetainTaskWaker.await;
}

#[napi]
pub fn reject_next_spawn() {
  state().reject_next_spawn.store(true, Ordering::Release);
}

/// Make the next `spawn` hand its task to a background worker thread that parks it until
/// shutdown, instead of registering it with the inline scheduler.
///
/// Only the threaded WASI build has such a thread; it is the only configuration of this example
/// in which a task's cancellation can land on a thread that is not the JavaScript thread.
#[cfg(all(target_family = "wasm", custom_runtime_wasi_threads))]
#[napi]
pub fn park_next_spawn_on_worker() {
  state()
    .park_next_spawn_on_worker
    .store(true, Ordering::Release);
}

/// How many tasks the parked-task worker thread currently owns.
///
/// A test polls this so it destroys the environment only once the hand-off has really happened.
#[cfg(all(target_family = "wasm", custom_runtime_wasi_threads))]
#[napi]
pub fn parked_tasks_on_worker() -> u32 {
  lock(&state().parked_tasks).holding as u32
}

/// Make the parked-task worker wait for [`release_parked_worker`] before it finishes, even
/// after the shutdown has been published.
///
/// Turns that worker into work that cannot complete without a JavaScript turn — the case the
/// two-phase wasm environment cleanup exists for. The runtime's `shutdown` joins that thread,
/// so with a single-call teardown the JavaScript thread blocks inside the join while the only
/// call that could release it would have to come from that same thread.
#[cfg(all(target_family = "wasm", custom_runtime_wasi_threads))]
#[napi]
pub fn hold_parked_worker_until_released() {
  lock(&state().parked_tasks).hold_until_released = true;
}

/// Let a held parked-task worker finish.
///
/// Called from JavaScript between `napi_prepare_wasm_env_cleanup_begin` and `…_finish`, which
/// is only reachable at all because the loader yields real event-loop turns there.
#[cfg(all(target_family = "wasm", custom_runtime_wasi_threads))]
#[napi]
pub fn release_parked_worker() {
  let state = state();
  lock(&state.parked_tasks).hold_until_released = false;
  state.parked_tasks_ready.notify_all();
}

#[napi]
pub fn reject_next_blocking_spawn() {
  state()
    .reject_next_blocking_spawn
    .store(true, Ordering::Release);
}

#[cfg(not(target_family = "wasm"))]
#[napi]
pub fn defer_next_spawn_drain() {
  state()
    .defer_next_spawn_drain
    .store(true, Ordering::Release);
}

#[cfg(not(target_family = "wasm"))]
#[napi]
pub fn defer_next_task_wake() {
  state().defer_next_task_wake.store(true, Ordering::Release);
}

#[cfg(not(target_family = "wasm"))]
#[napi]
pub fn drain_runtime_tasks() {
  RUNTIME_STATE
    .get()
    .expect("Custom async runtime was not initialized")
    .drain();
}

#[napi]
pub fn spawn_future<'env>(env: &'env Env, value: u32) -> Result<PromiseRaw<'env, u32>> {
  env.spawn_future(async move {
    yield_once().await;
    Ok(value + 1)
  })
}

static DISPOSE_EVENTS: Mutex<Vec<&'static str>> = Mutex::new(Vec::new());

/// What the `dispose` of [`spawn_with_dispose`] captures. Not `Send`: it must drop on the thread
/// that made it, not on the one that drops the task.
struct DisposeCapture(
  std::thread::ThreadId,
  std::marker::PhantomData<std::rc::Rc<()>>,
);

impl DisposeCapture {
  fn record(&self, here: &'static str, elsewhere: &'static str) {
    let same = std::thread::current().id() == self.0;
    lock(&DISPOSE_EVENTS).push(if same { here } else { elsewhere });
  }
}

impl Drop for DisposeCapture {
  fn drop(&mut self) {
    self.record("dropped", "dropped on another thread");
  }
}

/// Fails, or never completes.
#[napi]
pub fn spawn_with_dispose(env: &Env, never: bool) -> Result<AsyncBlock<u32>> {
  let capture = DisposeCapture(std::thread::current().id(), std::marker::PhantomData);
  AsyncBlockBuilder::with(async move {
    yield_once().await;
    if never {
      std::future::pending::<()>().await;
    }
    Err(Error::from_reason("custom runtime dispose error"))
  })
  .with_dispose(move |_| {
    capture.record("disposed", "disposed on another thread");
    Ok(())
  })
  .build(env)
}

#[napi]
pub fn take_dispose_events() -> Vec<String> {
  std::mem::take(&mut *lock(&DISPOSE_EVENTS))
    .into_iter()
    .map(Into::into)
    .collect()
}

/// Whether the capture was dropped, without `dispose`, on the JavaScript thread. A raw export: the
/// test asks after it destroyed the env.
#[cfg(target_family = "wasm")]
#[no_mangle]
pub extern "C" fn dispose_capture_was_only_dropped() -> bool {
  matches!(lock(&DISPOSE_EVENTS).as_slice(), ["dropped"])
}

#[napi(async_runtime)]
pub fn runtime_context_is_active() -> bool {
  state().active_guards.load(Ordering::Relaxed) > 0
}

#[napi(async_runtime)]
pub fn runtime_context_add(value: u32) -> u32 {
  #[cfg(not(feature = "tokio-rt"))]
  assert!(state().active_guards.load(Ordering::Relaxed) > 0);
  value + 1
}

#[napi]
pub fn block_on_value(value: u32) -> Result<u32> {
  let state = runtime_state();
  if !state.accepting.load(Ordering::Acquire) {
    return Err(Error::new(
      Status::GenericFailure,
      "custom async runtime is not running",
    ));
  }
  let result = std::cell::Cell::new(None);
  let mut future = std::pin::pin!(async {
    yield_once().await;
    result.set(Some(value + 1));
  });
  state.drive_block_on(future.as_mut() as Pin<&mut dyn Future<Output = ()>>)?;
  result.take().ok_or_else(|| {
    Error::new(
      Status::GenericFailure,
      "custom runtime block_on returned before the future completed",
    )
  })
}

#[napi]
pub fn spawn_blocking_value(value: u32) -> Result<u32> {
  let (sender, receiver) = std::sync::mpsc::channel();
  runtime_state()
    .submit_backend_blocking(Box::new(move || {
      let _ = sender.send(value + 1);
    }))
    .map_err(|rejection| rejection.into_parts().1)?;
  receiver
    .recv_timeout(std::time::Duration::from_secs(10))
    .map_err(|error| {
      Error::new(
        Status::GenericFailure,
        format!("custom runtime blocking work did not complete: {error}"),
      )
    })
}

/// Drive one of napi's built-in Tokio compatibility helpers from a **synchronous** export.
///
/// A combined `async-runtime` + `tokio_rt` build keeps `napi::spawn`, `napi::block_on` and
/// `napi::spawn_blocking` Tokio-backed even though a custom backend owns the runtime
/// lifecycle, so the built-in `RT` slot is never constructed. That is the configuration in
/// which the wasm cleanup barrier's `shutdown_async_runtime` has nothing to drain — and a
/// synchronous export reached from a JavaScript callback during the loader's drain could
/// therefore construct a brand-new Tokio runtime *after* the barrier declared the
/// environment quiescent.
///
/// Compiled only when `tokio-rt` is on, which is exactly when the helpers exist.
#[cfg(feature = "tokio-rt")]
#[napi]
pub fn tokio_helper_probe(kind: String) -> Result<u32> {
  match kind.as_str() {
    "spawn" => {
      drop(napi::bindgen_prelude::spawn(async {}));
      Ok(1)
    }
    "block_on" => Ok(napi::bindgen_prelude::block_on(async { 2 })),
    "spawn_blocking" => {
      drop(napi::bindgen_prelude::spawn_blocking(|| ()));
      Ok(3)
    }
    other => Err(Error::new(
      Status::InvalidArg,
      format!("unknown tokio helper probe: {other}"),
    )),
  }
}

#[cfg(not(target_family = "wasm"))]
#[napi(object)]
pub struct BlockingThreadProbe {
  #[napi(js_name = "ranOffCallerThread")]
  pub ran_off_caller_thread: bool,
  #[napi(js_name = "observedTimerRelease")]
  pub observed_timer_release: bool,
}

#[cfg(not(target_family = "wasm"))]
#[derive(Default)]
struct BlockingProbeShared {
  result: Mutex<Option<(bool, bool)>>,
  waker: Mutex<Option<Waker>>,
}

#[cfg(not(target_family = "wasm"))]
struct BlockingProbeFuture {
  shared: Arc<BlockingProbeShared>,
}

#[cfg(not(target_family = "wasm"))]
impl Future for BlockingProbeFuture {
  type Output = (bool, bool);

  fn poll(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Self::Output> {
    if let Some(result) = lock(&self.shared.result).take() {
      return Poll::Ready(result);
    }
    *lock(&self.shared.waker) = Some(context.waker().clone());
    if let Some(result) = lock(&self.shared.result).take() {
      return Poll::Ready(result);
    }
    Poll::Pending
  }
}

#[cfg(not(target_family = "wasm"))]
#[napi]
pub async fn probe_blocking_thread(release_path: String) -> Result<BlockingThreadProbe> {
  let caller_thread = thread::current().id();
  let shared = Arc::new(BlockingProbeShared::default());
  let shared_in_work = Arc::clone(&shared);
  runtime_state()
    .submit_backend_blocking(Box::new(move || {
      let result = (
        thread::current().id() != caller_thread,
        wait_for_file_timeout(Path::new(&release_path), Duration::from_secs(5)),
      );
      *lock(&shared_in_work.result) = Some(result);
      if let Some(waker) = lock(&shared_in_work.waker).take() {
        waker.wake();
      }
    }))
    .map_err(|rejection| rejection.into_parts().1)?;
  let (ran_off_caller_thread, observed_timer_release) = BlockingProbeFuture { shared }.await;
  Ok(BlockingThreadProbe {
    ran_off_caller_thread,
    observed_timer_release,
  })
}

#[cfg(not(target_family = "wasm"))]
fn wait_for_file_timeout(path: &Path, timeout: Duration) -> bool {
  let deadline = Instant::now() + timeout;
  while !path.exists() {
    if Instant::now() >= deadline {
      return false;
    }
    thread::sleep(Duration::from_millis(5));
  }
  true
}

#[cfg(not(target_family = "wasm"))]
fn write_file(path: &Path, contents: &str) -> std::io::Result<()> {
  let temporary_path = path.with_extension("tmp");
  std::fs::write(&temporary_path, contents)?;
  std::fs::rename(temporary_path, path)
}

#[napi]
pub fn start_runtime() {
  start_async_runtime();
}

#[napi]
pub fn shutdown_runtime() {
  shutdown_async_runtime();
}

#[napi]
pub fn is_wasm() -> bool {
  cfg!(target_family = "wasm")
}

#[cfg(all(test, not(target_family = "wasm")))]
mod tests {
  use std::{
    sync::{
      atomic::{AtomicBool, AtomicUsize, Ordering},
      mpsc, Arc, Mutex,
    },
    task::{Context, Poll, Waker},
    time::Duration,
  };

  use super::*;

  fn schedule_test_future(
    runtime: &Arc<RuntimeState>,
    future: impl Future<Output = ()> + Send + 'static,
  ) -> Arc<Task> {
    let mut scheduler = lock(&runtime.scheduler);
    assert!(scheduler.accepting);
    let id = scheduler.reserve_task_id();
    let task = Arc::new(Task {
      id,
      generation: scheduler.generation,
      future: Mutex::new(Some(Box::pin(future))),
      runtime: Arc::downgrade(runtime),
      queued: AtomicBool::new(true),
      cancelled: AtomicBool::new(false),
    });
    scheduler.task_refs.push(Arc::downgrade(&task));
    scheduler.tasks.insert(id, Arc::clone(&task));
    scheduler.queue.push_back(Arc::clone(&task));
    task
  }

  #[test]
  fn scheduler_start_is_idempotent() {
    let runtime = Arc::new(RuntimeState::default());
    runtime.start_scheduler().unwrap();
    let generation = lock(&runtime.scheduler).generation;

    runtime.start_scheduler().unwrap();

    assert_eq!(lock(&runtime.scheduler).generation, generation);
    runtime.shutdown_scheduler();
  }

  struct CapturedWakeFuture {
    polls: Arc<AtomicUsize>,
    dropped: Arc<AtomicBool>,
    waker: Arc<Mutex<Option<Waker>>>,
  }

  impl Future for CapturedWakeFuture {
    type Output = ();

    fn poll(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Self::Output> {
      self.polls.fetch_add(1, Ordering::SeqCst);
      *lock(&self.waker) = Some(context.waker().clone());
      Poll::Pending
    }
  }

  impl Drop for CapturedWakeFuture {
    fn drop(&mut self) {
      lock(&self.waker).take();
      self.dropped.store(true, Ordering::SeqCst);
    }
  }

  #[test]
  fn shutdown_cancels_retained_tasks_and_clears_external_wakers() {
    let runtime = Arc::new(RuntimeState::default());
    runtime.start_scheduler().unwrap();
    let polls = Arc::new(AtomicUsize::new(0));
    let dropped = Arc::new(AtomicBool::new(false));
    let waker = Arc::new(Mutex::new(None));
    let task = schedule_test_future(
      &runtime,
      CapturedWakeFuture {
        polls: Arc::clone(&polls),
        dropped: Arc::clone(&dropped),
        waker: Arc::clone(&waker),
      },
    );

    runtime.drain();
    assert_eq!(polls.load(Ordering::SeqCst), 1);
    assert!(lock(&task.future).is_some());
    assert_eq!(lock(&runtime.scheduler).tasks.len(), 1);

    drop(task);
    runtime.shutdown_scheduler();
    assert!(dropped.load(Ordering::SeqCst));
    assert!(lock(&waker).is_none());
    {
      let scheduler = lock(&runtime.scheduler);
      assert!(scheduler.tasks.is_empty());
      assert!(scheduler.queue.is_empty());
    }
  }

  #[test]
  fn stale_wake_before_shutdown_cannot_requeue_a_cancelled_task() {
    let runtime = Arc::new(RuntimeState::default());
    runtime.start_scheduler().unwrap();
    let polls = Arc::new(AtomicUsize::new(0));
    let dropped = Arc::new(AtomicBool::new(false));
    let waker = Arc::new(Mutex::new(None));
    let task = schedule_test_future(
      &runtime,
      CapturedWakeFuture {
        polls: Arc::clone(&polls),
        dropped: Arc::clone(&dropped),
        waker: Arc::clone(&waker),
      },
    );

    runtime.drain();
    assert_eq!(polls.load(Ordering::SeqCst), 1);
    let stale_waker = lock(&waker)
      .as_ref()
      .expect("future must capture its task waker")
      .clone();

    task.cancel();
    assert!(dropped.load(Ordering::SeqCst));
    assert!(lock(&waker).is_none());
    stale_waker.wake_by_ref();
    assert_eq!(polls.load(Ordering::SeqCst), 1);
    assert!(lock(&runtime.scheduler).queue.is_empty());
    drop(stale_waker);
    drop(task);

    runtime.shutdown_scheduler();
  }

  /// Phase 1 of the two-phase teardown has to close admission on its own.
  ///
  /// `quiesce_scheduler` clears `SchedulerState::accepting` too, but it runs in
  /// `finish_shutdown`, and the host turns its event loop between the phases: for that whole
  /// window `AsyncRuntime::begin_shutdown` requires the backend to keep rejecting submissions,
  /// and `register_task` — the admission gate every ordinary `spawn` goes through — reads that
  /// flag, not the `RuntimeState::accepting` atomic.
  #[test]
  fn closing_admission_stops_the_scheduler_before_it_quiesces() {
    let runtime = Arc::new(RuntimeState::default());
    runtime.start_scheduler().unwrap();
    let polls = Arc::new(AtomicUsize::new(0));
    let dropped = Arc::new(AtomicBool::new(false));
    let waker = Arc::new(Mutex::new(None));
    let task = schedule_test_future(
      &runtime,
      CapturedWakeFuture {
        polls: Arc::clone(&polls),
        dropped: Arc::clone(&dropped),
        waker: Arc::clone(&waker),
      },
    );

    runtime.close_admission();

    assert!(
      !lock(&runtime.scheduler).accepting,
      "a closed admission must be visible to `register_task`, which gates on this flag"
    );
    runtime.drain();
    assert_eq!(
      polls.load(Ordering::SeqCst),
      0,
      "a scheduler whose admission is closed must not drain"
    );

    drop(task);
    runtime.shutdown_scheduler();
    assert!(dropped.load(Ordering::SeqCst));
  }

  struct BlockingPollFuture {
    started: Option<mpsc::SyncSender<()>>,
    release: mpsc::Receiver<()>,
    dropped: Arc<AtomicBool>,
  }

  impl Future for BlockingPollFuture {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, _context: &mut Context<'_>) -> Poll<Self::Output> {
      self
        .started
        .take()
        .expect("blocking future is polled only once")
        .send(())
        .unwrap();
      self.release.recv().unwrap();
      Poll::Pending
    }
  }

  impl Drop for BlockingPollFuture {
    fn drop(&mut self) {
      self.dropped.store(true, Ordering::SeqCst);
    }
  }

  #[test]
  fn shutdown_waits_for_active_poll_and_drain_to_exit() {
    let runtime = Arc::new(RuntimeState::default());
    runtime.start_scheduler().unwrap();
    let (started_tx, started_rx) = mpsc::sync_channel(0);
    let (release_tx, release_rx) = mpsc::sync_channel(0);
    let dropped = Arc::new(AtomicBool::new(false));
    schedule_test_future(
      &runtime,
      BlockingPollFuture {
        started: Some(started_tx),
        release: release_rx,
        dropped: Arc::clone(&dropped),
      },
    );

    let drain_runtime = Arc::clone(&runtime);
    let drain = std::thread::spawn(move || drain_runtime.drain());
    started_rx.recv_timeout(Duration::from_secs(5)).unwrap();

    let shutdown_runtime = Arc::clone(&runtime);
    let (shutdown_tx, shutdown_rx) = mpsc::channel();
    let shutdown = std::thread::spawn(move || {
      shutdown_runtime.shutdown_scheduler();
      shutdown_tx.send(()).unwrap();
    });
    assert!(
      shutdown_rx.recv_timeout(Duration::from_millis(50)).is_err(),
      "shutdown returned while a task poll was still active"
    );

    release_tx.send(()).unwrap();
    shutdown_rx
      .recv_timeout(Duration::from_secs(5))
      .expect("shutdown did not finish after the active poll exited");
    drain.join().unwrap();
    shutdown.join().unwrap();
    assert!(dropped.load(Ordering::SeqCst));
  }

  struct NotifyOnDropFuture(Option<mpsc::Sender<()>>);

  impl Future for NotifyOnDropFuture {
    type Output = ();

    fn poll(self: Pin<&mut Self>, _context: &mut Context<'_>) -> Poll<Self::Output> {
      Poll::Pending
    }
  }

  impl Drop for NotifyOnDropFuture {
    fn drop(&mut self) {
      if let Some(dropped) = self.0.take() {
        let _ = dropped.send(());
      }
    }
  }

  #[test]
  fn shutdown_cancels_scheduler_before_joining_blocking_workers() {
    let runtime = Arc::new(RuntimeState::default());
    runtime.start_scheduler().unwrap();
    runtime.start_blocking_pool().unwrap();

    let (future_dropped_tx, future_dropped_rx) = mpsc::channel();
    drop(schedule_test_future(
      &runtime,
      NotifyOnDropFuture(Some(future_dropped_tx)),
    ));

    let (blocking_started_tx, blocking_started_rx) = mpsc::channel();
    let (observed_cancellation_tx, observed_cancellation_rx) = mpsc::channel();
    assert!(runtime
      .submit_blocking_work(Box::new(move || {
        blocking_started_tx.send(()).unwrap();
        observed_cancellation_tx
          .send(
            future_dropped_rx
              .recv_timeout(Duration::from_secs(1))
              .is_ok(),
          )
          .unwrap();
      }))
      .is_ok());
    blocking_started_rx
      .recv_timeout(Duration::from_secs(5))
      .expect("blocking worker did not start");

    TestRuntime {
      state: Arc::clone(&runtime),
    }
    .shutdown()
    .unwrap();

    assert!(
      observed_cancellation_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("blocking worker did not report scheduler cancellation"),
      "blocking workers must observe scheduler cancellation before shutdown joins them"
    );
  }

  #[test]
  fn blocking_pool_is_bounded_and_restartable() {
    let runtime = Arc::new(RuntimeState::default());
    runtime.start_blocking_pool().unwrap();
    let release = Arc::new((Mutex::new(false), Condvar::new()));
    let (started_tx, started_rx) = mpsc::channel();

    for _ in 0..BLOCKING_WORKER_COUNT {
      let started_tx = started_tx.clone();
      let release = Arc::clone(&release);
      assert!(runtime
        .submit_blocking_work(Box::new(move || {
          started_tx.send(()).unwrap();
          let (released, ready) = &*release;
          let mut released = lock(released);
          while !*released {
            released = ready
              .wait(released)
              .unwrap_or_else(std::sync::PoisonError::into_inner);
          }
        }))
        .is_ok());
    }
    drop(started_tx);
    for _ in 0..BLOCKING_WORKER_COUNT {
      started_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    }

    let queued_runs = Arc::new(AtomicUsize::new(0));
    for _ in 0..BLOCKING_QUEUE_CAPACITY {
      let queued_runs = Arc::clone(&queued_runs);
      assert!(runtime
        .submit_blocking_work(Box::new(move || {
          queued_runs.fetch_add(1, Ordering::SeqCst);
        }))
        .is_ok());
    }
    let rejected = runtime
      .submit_blocking_work(Box::new(|| {}))
      .expect_err("the bounded blocking queue must reject excess work");
    drop(rejected);

    let shutdown_runtime = Arc::clone(&runtime);
    let (shutdown_tx, shutdown_rx) = mpsc::channel();
    let shutdown = thread::spawn(move || {
      shutdown_runtime.shutdown_blocking_pool().unwrap();
      shutdown_tx.send(()).unwrap();
    });
    assert!(
      shutdown_rx.recv_timeout(Duration::from_millis(50)).is_err(),
      "blocking pool shutdown returned while workers were still active"
    );

    let (released, ready) = &*release;
    *lock(released) = true;
    ready.notify_all();
    shutdown_rx
      .recv_timeout(Duration::from_secs(5))
      .expect("blocking pool shutdown did not join released workers");
    shutdown.join().unwrap();
    assert_eq!(queued_runs.load(Ordering::SeqCst), 0);

    runtime.start_blocking_pool().unwrap();
    let (ran_tx, ran_rx) = mpsc::channel();
    assert!(runtime
      .submit_blocking_work(Box::new(move || ran_tx.send(()).unwrap()))
      .is_ok());
    ran_rx
      .recv_timeout(Duration::from_secs(5))
      .expect("restarted blocking worker did not run accepted work");
    runtime.shutdown_blocking_pool().unwrap();
  }
}
