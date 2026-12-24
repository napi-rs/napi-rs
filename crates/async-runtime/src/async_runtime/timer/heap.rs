use super::*;

/// Runtime-owned timer heap for the MultiThread executor.
///
/// The timekeeper is a dedicated lifecycle-managed OS thread. It never enters
/// Rayon and therefore cannot consume one of the configured CPU workers while
/// a long timer is armed.
#[cfg(napi_runtime_os_threads)]
pub(in crate::async_runtime) struct TimerHeap {
  pub(in crate::async_runtime) inner: Arc<Mutex<TimerHeapInner>>,
  parker: Arc<DriverParker>,
  pub(in crate::async_runtime) thread: Mutex<Option<std::thread::JoinHandle<()>>>,
  deadlock_state: Arc<MultiThreadDeadlockState>,
  #[cfg(test)]
  pub(in crate::async_runtime) fail_next_start: AtomicBool,
  generation: u64,
  executor_id: u64,
  thread_name: String,
}

#[cfg(napi_runtime_os_threads)]
#[derive(Default)]
pub(in crate::async_runtime) struct TimerHeapInner {
  /// Indexed min-heap of `(deadline, id)`. Cancellation removes its node in
  /// `O(log n)`, so non-earliest timer churn cannot accumulate tombstones for
  /// one later unbounded cleanup pass.
  pub(in crate::async_runtime) queue: TimerDeadlineQueue,
  pub(in crate::async_runtime) entries: FxHashMap<TimerId, HeapTimerEntry>,
  /// The parker of the dedicated timekeeper while it is waiting on a timer.
  /// `register_timer` unparks it when the earliest deadline moves up, so the
  /// timekeeper re-arms (task requirement: re-arm-to-earlier re-wakes).
  pub(in crate::async_runtime) timekeeper_parker: Option<Arc<DriverParker>>,
  /// Set by `shutdown_timers`: every pending entry has been drain-fired and
  /// later registrations must fire immediately (a `Sleep` polled after
  /// shutdown resolves early instead of parking a closing runtime forever).
  closed: bool,
}

#[cfg(napi_runtime_os_threads)]
pub(in crate::async_runtime) struct HeapTimerEntry {
  pub(in crate::async_runtime) waker: Waker,
  /// Shared with the owning [`Sleep`]: set (under the heap lock) when this
  /// timer fires or the heap shuts down, so the woken poll returns `Ready`
  /// even when the wall clock has not reached `deadline` (shutdown
  /// drain-fire).
  pub(in crate::async_runtime) fired: Arc<AtomicBool>,
}

#[cfg(napi_runtime_os_threads)]
#[derive(Default)]
pub(in crate::async_runtime) struct TimerDeadlineQueue {
  nodes: Vec<(Instant, TimerId)>,
  positions: FxHashMap<TimerId, usize>,
}

#[cfg(napi_runtime_os_threads)]
impl TimerDeadlineQueue {
  #[cfg(test)]
  pub(in crate::async_runtime) fn len(&self) -> usize {
    self.nodes.len()
  }

  #[cfg(test)]
  pub(in crate::async_runtime) fn is_empty(&self) -> bool {
    self.nodes.is_empty()
  }

  fn clear(&mut self) {
    self.nodes.clear();
    self.positions.clear();
  }

  pub(in crate::async_runtime) fn peek(&self) -> Option<(Instant, TimerId)> {
    self.nodes.first().copied()
  }

  pub(in crate::async_runtime) fn push(&mut self, deadline: Instant, id: TimerId) {
    let index = self.nodes.len();
    assert!(
      self.positions.insert(id, index).is_none(),
      "timer deadline queue received duplicate id {id}"
    );
    self.nodes.push((deadline, id));
    self.sift_up(index);
  }

  fn pop(&mut self) -> Option<(Instant, TimerId)> {
    let first = self.nodes.first().copied()?;
    self.positions.remove(&first.1);
    let last = self
      .nodes
      .pop()
      .expect("the non-empty timer heap must have a final node");
    if !self.nodes.is_empty() {
      self.nodes[0] = last;
      self.positions.insert(last.1, 0);
      self.sift_down(0);
    }
    Some(first)
  }

  pub(in crate::async_runtime) fn remove(&mut self, id: TimerId) -> Option<(Instant, TimerId)> {
    let index = self.positions.remove(&id)?;
    let removed = self.nodes[index];
    let last = self.nodes.pop().expect("an indexed timer node must exist");
    if index < self.nodes.len() {
      self.nodes[index] = last;
      self.positions.insert(last.1, index);
      if index > 0 && self.nodes[index] < self.nodes[(index - 1) / 2] {
        self.sift_up(index);
      } else {
        self.sift_down(index);
      }
    }
    Some(removed)
  }

  fn sift_up(&mut self, mut index: usize) {
    while index > 0 {
      let parent = (index - 1) / 2;
      if self.nodes[parent] <= self.nodes[index] {
        break;
      }
      self.swap(parent, index);
      index = parent;
    }
  }

  fn sift_down(&mut self, mut index: usize) {
    loop {
      let left = index * 2 + 1;
      if left >= self.nodes.len() {
        return;
      }
      let right = left + 1;
      let child = if right < self.nodes.len() && self.nodes[right] < self.nodes[left] {
        right
      } else {
        left
      };
      if self.nodes[index] <= self.nodes[child] {
        return;
      }
      self.swap(index, child);
      index = child;
    }
  }

  fn swap(&mut self, left: usize, right: usize) {
    self.nodes.swap(left, right);
    self.positions.insert(self.nodes[left].1, left);
    self.positions.insert(self.nodes[right].1, right);
  }
}

#[cfg(napi_runtime_os_threads)]
impl TimerHeapInner {
  fn next_deadline(&self) -> Option<Instant> {
    self.queue.peek().map(|(deadline, _)| deadline)
  }
}

#[cfg(napi_runtime_os_threads)]
impl TimerHeap {
  pub(in crate::async_runtime) fn new(
    generation: u64,
    executor_id: u64,
    thread_name: String,
    deadlock_state: Arc<MultiThreadDeadlockState>,
  ) -> Self {
    Self {
      inner: Arc::new(Mutex::new(TimerHeapInner::default())),
      parker: Arc::new(DriverParker::default()),
      thread: Mutex::new(None),
      deadlock_state,
      #[cfg(test)]
      fail_next_start: AtomicBool::new(false),
      generation,
      executor_id,
      thread_name,
    }
  }

  pub(in crate::async_runtime) fn ensure_started(&self) -> Result<(), RuntimeConfigError> {
    if self
      .inner
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner)
      .closed
    {
      return Ok(());
    }
    let current_thread = std::thread::current().id();
    loop {
      let finished = {
        let mut thread = self
          .thread
          .lock()
          .unwrap_or_else(std::sync::PoisonError::into_inner);
        match thread.as_ref() {
          Some(handle) if handle.thread().id() == current_thread => return Ok(()),
          Some(handle) if !handle.is_finished() => return Ok(()),
          Some(_) => thread.take(),
          None => {
            // Shutdown can close the heap after the optimistic check above.
            // Recheck before publishing another service thread.
            if self
              .inner
              .lock()
              .unwrap_or_else(std::sync::PoisonError::into_inner)
              .closed
            {
              return Ok(());
            }
            #[cfg(test)]
            if self.fail_next_start.swap(false, Ordering::SeqCst) {
              return Err(RuntimeConfigError(
                "injected runtime timer thread creation failure".to_string(),
              ));
            }

            let inner = Arc::clone(&self.inner);
            let parker = Arc::clone(&self.parker);
            let deadlock_state = Arc::clone(&self.deadlock_state);
            let generation = self.generation;
            let executor_id = self.executor_id;
            let handle = std::thread::Builder::new()
              .name(self.thread_name.clone())
              .spawn(move || {
                // Keep the identity through OS-thread TLS teardown. Unlike
                // `ON_POOL_WORKER`, this marker never authorizes scheduler driving.
                ON_TIMER_THREAD.with(|current| current.set(Some(executor_id)));
                let _generation = RuntimeGenerationGuard::enter(generation);
                timer_timekeeper_main(&inner, &parker, &deadlock_state);
              })
              .map_err(|error| {
                RuntimeConfigError(format!("failed to create runtime timer thread: {error}"))
              })?;
            *thread = Some(handle);
            return Ok(());
          }
        }
      };

      // A finished timer thread may still be running TLS destructors that
      // re-enter timer code. Never hold the handle mutex while waiting for
      // those destructors, and never attempt to join this thread from itself.
      if let Some(finished) = finished
        && finished.thread().id() != current_thread
        && let Err(payload) = finished.join()
      {
        discard_panic_payload(payload);
      }
      if self
        .inner
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .closed
      {
        return Ok(());
      }
    }
  }

  fn close(&self) -> Vec<Waker> {
    let mut inner = self
      .inner
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    inner.closed = true;
    inner.queue.clear();
    inner.timekeeper_parker = None;
    inner
      .entries
      .drain()
      .map(|(_, entry)| {
        entry.fired.store(true, Ordering::SeqCst);
        entry.waker
      })
      .collect()
  }

  pub(in crate::async_runtime) fn join(&self) {
    let handle = self
      .thread
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner)
      .take();
    if let Some(handle) = handle {
      if handle.thread().id() == std::thread::current().id() {
        // A custom RawWaker may own the final direct executor Arc and release
        // it from this thread. Closing the heap makes the loop exit after the
        // callback returns; joining self would deadlock that exit.
        drop(handle);
        return;
      }
      if let Err(payload) = crate::sync::join(handle) {
        discard_panic_payload(payload);
      }
    }
  }
}

#[cfg(napi_runtime_os_threads)]
impl Drop for TimerHeap {
  fn drop(&mut self) {
    let mut admission = self.deadlock_state.begin_admission();
    let wakers = self.close();
    if !wakers.is_empty()
      && let Some(admission) = admission.as_mut()
    {
      admission.mark_published();
    }
    self.parker.unpark();
    for waker in wakers {
      wake_waker_contained(waker);
    }
    drop(admission);
    self.join();
  }
}

#[cfg(napi_runtime_os_threads)]
fn timer_timekeeper_main(
  inner: &Mutex<TimerHeapInner>,
  parker: &Arc<DriverParker>,
  deadlock_state: &Arc<MultiThreadDeadlockState>,
) {
  loop {
    // Acquire before touching the heap. If a verdict has already closed the
    // gate, a due timer remains visible until the verdict's final timer recheck
    // causes that guard to reopen.
    let mut admission = deadlock_state.begin_admission();
    let (due, deadline) = {
      let mut inner = inner
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
      if inner.closed {
        inner.timekeeper_parker = None;
        return;
      }
      let now = Instant::now();
      let mut due = Vec::new();
      while let Some((deadline, id)) = inner.queue.peek() {
        if deadline > now {
          break;
        }
        inner.queue.pop();
        if let Some(entry) = inner.entries.remove(&id) {
          entry.fired.store(true, Ordering::SeqCst);
          due.push(entry.waker);
        }
      }
      let deadline = inner.next_deadline();
      inner.timekeeper_parker = deadline.map(|_| Arc::clone(parker));
      (due, deadline)
    };

    if !due.is_empty() {
      if let Some(admission) = admission.as_mut() {
        admission.mark_published();
      }
      for waker in due {
        wake_waker_contained(waker);
      }
      continue;
    }
    // Never retain an admission while sleeping: it protects only the
    // remove-then-wake publication window.
    drop(admission);

    match deadline {
      Some(deadline) => {
        let now = Instant::now();
        if deadline > now {
          parker.park_timeout(deadline - now);
        }
      }
      None => parker.park(),
    }
  }
}

#[cfg(napi_runtime_os_threads)]
impl MultiThreadExecutor {
  /// Arm (or waker-refresh) heap timer `id` at `deadline`. `fired` is the
  /// owning `Sleep`'s completion flag: set under the heap lock on fire and on
  /// shutdown, and set here immediately when the heap is already closed (the
  /// caller re-checks it after registering, so a post-shutdown poll resolves
  /// instead of parking forever).
  pub(in crate::async_runtime) fn register_timer(
    self: &Arc<Self>,
    id: TimerId,
    deadline: Instant,
    waker: Waker,
    fired: &Arc<AtomicBool>,
  ) {
    let mut admission = self.begin_deadlock_admission();
    #[cfg(test)]
    run_timer_registration_admission_test_hook();
    // Establish the service thread before publishing the entry. If thread
    // creation fails, `Sleep::poll` unwinds with `registered == false` and no
    // heap state exists for Drop to miss.
    if let Err(error) = self.timers.ensure_started() {
      let _ = catch_unwind_contained(|| drop(waker));
      panic!("{error}");
    }
    let (became_earliest, published, discarded_waker) = {
      let mut inner = self
        .timers
        .inner
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
      if inner.closed || fired.load(Ordering::SeqCst) {
        fired.store(true, Ordering::SeqCst);
        (false, false, Some(waker))
      } else if let Some(entry) = inner.entries.get_mut(&id) {
        // Re-poll of a still-armed sleep: refresh the waker, nothing else.
        (
          false,
          false,
          Some(std::mem::replace(&mut entry.waker, waker)),
        )
      } else {
        let previous = inner.next_deadline();
        inner.entries.insert(
          id,
          HeapTimerEntry {
            waker,
            fired: Arc::clone(fired),
          },
        );
        inner.queue.push(deadline, id);
        (
          previous.is_none_or(|previous| deadline < previous),
          true,
          None,
        )
      }
    };
    if published && let Some(admission) = admission.as_mut() {
      admission.mark_published();
    }
    if let Some(waker) = discarded_waker {
      // RawWaker destruction is user code and may re-enter timer cancellation.
      // Keep it outside the heap mutex and contain hostile destructors.
      let _ = catch_unwind_contained(|| drop(waker));
    }
    if became_earliest {
      // Re-arm the lazy service thread and any cooperative timer wait.
      self.note_earlier_timer();
    }
  }

  /// Best-effort cancel: remove the entry and its indexed heap node.
  /// If cancellation changes the earliest deadline, wake every timer-bounded
  /// driver so no pool worker remains parked on the stale deadline.
  pub(in crate::async_runtime) fn cancel_timer(&self, id: TimerId) {
    let (removed, earliest_changed) = {
      let mut inner = self
        .timers
        .inner
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
      let previous = inner.next_deadline();
      let removed = inner.entries.remove(&id);
      if removed.is_some() {
        let queued = inner.queue.remove(id);
        debug_assert!(
          queued.is_some(),
          "a live timer entry must have one indexed deadline node"
        );
      }
      let current = inner.next_deadline();
      (removed, previous != current)
    };
    if let Some(entry) = removed {
      // A RawWaker destructor may cancel another timer. Never run it while
      // holding the heap lock.
      let _ = catch_unwind_contained(|| drop(entry));
    }
    if earliest_changed {
      self.timers.parker.unpark();
      self.parked_drivers.wake_all();
    }
  }

  /// Earliest pending deadline (None when the heap is empty or closed).
  pub(in crate::async_runtime) fn next_timer_deadline(&self) -> Option<Instant> {
    self
      .timers
      .inner
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner)
      .next_deadline()
  }

  /// Pop and wake everything due at/before now. Wakers are collected under
  /// the lock but woken OUTSIDE it (a wake runs `schedule`, which must not
  /// nest inside the heap lock). Firing sets each sleep's `fired` flag under
  /// the lock, before the wake, so the woken poll observes it.
  pub(in crate::async_runtime) fn fire_due_timers(&self) {
    let mut admission = self.begin_deadlock_admission();
    let due: Vec<Waker> = {
      let mut inner = self
        .timers
        .inner
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
      let now = Instant::now();
      let mut due = Vec::new();
      while let Some((deadline, id)) = inner.queue.peek() {
        if deadline > now {
          break;
        }
        inner.queue.pop();
        if let Some(entry) = inner.entries.remove(&id) {
          entry.fired.store(true, Ordering::SeqCst);
          due.push(entry.waker);
        }
      }
      due
    };
    if !due.is_empty()
      && let Some(admission) = admission.as_mut()
    {
      admission.mark_published();
    }
    for waker in due {
      // Wakers may originate outside this executor. Isolate user RawWaker
      // implementations so a panic cannot unwind the dedicated timekeeper.
      wake_waker_contained(waker);
    }
  }

  /// The earliest pending deadline moved up (or the heap went non-empty).
  /// Re-arm the dedicated timekeeper and one timer-bounded cooperative driver
  /// whose current park may still reflect the previous deadline.
  fn note_earlier_timer(self: &Arc<Self>) {
    self.timers.parker.unpark();
    self.parked_drivers.wake_one();
  }

  /// Drain-fire every pending heap timer and poison later registrations.
  /// `shutdown()` with armed timers must not hang a pending `close()`. Fired
  /// sleeps resolve on their next poll; the woken tasks are
  /// scheduled through the normal path, so a coordinator awaiting a debounce
  /// completes its close sequence instead of parking forever.
  pub(in crate::async_runtime) fn shutdown_timers(&self) {
    let mut admission = self.begin_deadlock_admission();
    let wakers = self.timers.close();
    if !wakers.is_empty()
      && let Some(admission) = admission.as_mut()
    {
      admission.mark_published();
    }
    for waker in wakers {
      // A user-provided RawWaker may panic. Shutdown is a lifecycle
      // transition, so one hostile wake must not leave the controller stuck
      // in `Stopping` and prevent every later restart.
      wake_waker_contained(waker);
    }
    self.timers.parker.unpark();
  }
}
