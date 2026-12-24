use super::*;

mod blocking;
mod dispatch;
mod rejected;

pub(super) use blocking::*;
pub use dispatch::*;
use rejected::*;

pub(super) struct CurrentThreadExecutor {
  id: u64,
  generation: u64,
  pub(super) stop: Arc<GenerationStop>,
  pub(super) queue: Mutex<CurrentThreadQueue>,
  pub(super) blocking_admission: CurrentThreadBlockingAdmission,
  draining: AtomicBool,
  pub(super) scheduler_idle_lock: Mutex<CurrentThreadSchedulerState>,
  scheduler_idle: Condvar,
  /// Exact nonzero internal capability for the currently published host turn.
  /// The host registry maps this to distinct registration-scoped delivery
  /// capabilities, so delayed drive/cancel calls cannot cross host attempts.
  pub(super) dispatch_pending: AtomicU64,
  /// Exact capability of the one replacement dispatch allowed after a host
  /// scheduler rejects an accepted callback. A second matching cancellation
  /// fails the queued work instead of retrying forever.
  pub(super) recovery_dispatch: AtomicU64,
  /// Terminal dispatch failure rejects scheduler publications and admission
  /// from the moment it is claimed (under `scheduler_idle_lock`) until
  /// `cancel_work_after_host_dispatch_failure` reopens the executor under the
  /// queue lock: after cancelling the queued work on a clean stack, or as
  /// soon as it has moved that work aside on a waker's stack.
  pub(super) cancelling_failed_dispatch: AtomicBool,
  task_dispatch: fn(u64) -> CurrentThreadHostDispatchResult,
  task_drivers: &'static CurrentThreadTaskDriverRegistry,
  metrics: Arc<RuntimeMetrics>,
  // Deadlock detection. `threadless`: no second thread can EVER deliver a
  // wake to a parked `block_on`, so a park decision with an
  // empty queue and no pending wake token is a PROVABLE deadlock (panic
  // immediately, no timing involved). `park_deadline`: on threaded builds,
  // the optional bound for a park with zero runtime progress -- off unless
  // configured, because a legitimately long park must never panic a
  // production build.
  threadless: bool,
  park_deadline: Option<Duration>,
  // HOST-driver timers currently armed on this runtime.
  // On the THREADED CT flavor a pending entry is a future wake token -- the
  // host event loop's timer callback -- so the deadline verdict treats a LIVE
  // wait (deadline still in the future) as a legitimate park. On a THREADLESS
  // build it is NOT a wake token (the host relay shares the parked thread and
  // can never run); there the CERTAIN check only consults it to pick the
  // timer-backed variant of the typed diagnostic. Shared with the `Sleep`
  // futures minted for this executor (they insert at first poll and remove on
  // completion/drop).
  pub(super) host_timers: Arc<HostTimerRegistry>,
  // The generation this executor serves, attached by its `RuntimeBackend`.
  // A runnable rejected after the queue closed still owns its
  // `GenerationWorkGuard`, so `schedule` must wake the generation's idle
  // waiter, which retires such runnables on its own stack.
  generation_work: ArcSwapOption<GenerationWork>,
}

impl Drop for CurrentThreadExecutor {
  fn drop(&mut self) {
    // Last drain point for rejected work (each runnable still owns its
    // `GenerationWorkGuard`) when no idle wait ran after the queue closed.
    self.retire_rejected_work();
  }
}

pub(super) struct CurrentThreadQueue {
  pub(super) closed: bool,
  pub(super) runnables: VecDeque<Runnable>,
  /// Runnables the executor owes a cancellation: the work that was queued
  /// when a terminal dispatch failure happened (moved here by
  /// `cancel_work_after_host_dispatch_failure`), a schedule that arrived
  /// while that transition held the executor closed, or a schedule that
  /// arrived after shutdown closed the queue. Their `queued_runnables` debit
  /// has already been taken. They are dropped only on clean stacks: by the
  /// transition itself when it is not on a waker's stack, and otherwise by
  /// `retire_rejected_work` at host entry points (a host turn, delivery
  /// completion, driver unregistration, a drain request) outside `schedule`
  /// and on the shutdown side (`begin_shutdown`, the generation's idle wait,
  /// `wait_until_scheduler_idle`, the executor's destructor). Never on the
  /// waker's stack: that waker may run while its producer holds a mutex
  /// (`futures::Shared` wakes awaiters under its `wakers` lock) that the
  /// rejected future's destructor re-locks. See `CurrentThreadScheduleScope`.
  rejected: Vec<Runnable>,
  /// Blocking jobs queued when a terminal dispatch failure happened. Same
  /// contract as `rejected`: dropping a job destroys its closure and its
  /// result sender, which wakes the awaiting task.
  #[cfg(napi_runtime_os_threads)]
  rejected_blocking: Vec<Box<dyn FnOnce() + Send + 'static>>,
}

impl CurrentThreadExecutor {
  /// Bound one host callback so a self-waking task cannot monopolize the
  /// JavaScript event loop. Remaining work is continued in a fresh host turn.
  pub(super) const HOST_TURN_RUNNABLE_BUDGET: usize = 64;
  /// Force one blocking turn after this many consecutive runnable polls.
  #[cfg(napi_runtime_os_threads)]
  const RUNNABLE_FAIRNESS_QUANTUM: usize = 16;
  /// How many retirement turns one waker-stack terminal failure may take --
  /// the turns another thread's submissions can inflate. The one offer nothing
  /// can inflate follows them; see `request_rejected_work_retirement`.
  pub(super) const REJECTED_WORK_RETIREMENT_ATTEMPTS: usize = 8;

  /// Build-default construction, kept for the pre-existing unit tests
  /// (production goes through [`Self::with_detection`] in
  /// `RuntimeBackend::new`, which also resolves the env deadline).
  #[cfg(test)]
  pub(super) fn new(metrics: Arc<RuntimeMetrics>) -> Self {
    Self::with_detection(metrics, THREADLESS_BUILD, None)
  }

  /// Full constructor for the deadlock-detection knobs: `new` fixes
  /// `threadless` to the build's [`THREADLESS_BUILD`] with the deadline off;
  /// `RuntimeBackend::new` resolves the deadline from
  /// `RuntimeOptions::park_deadline` / [`PARK_DEADLINE_ENV`]; tests inject a
  /// native `threadless` stand-in and short deadlines through it.
  #[cfg(test)]
  pub(super) fn with_detection(
    metrics: Arc<RuntimeMetrics>,
    threadless: bool,
    park_deadline: Option<Duration>,
  ) -> Self {
    Self::with_generation(
      metrics,
      threadless,
      park_deadline,
      u64::MAX,
      Arc::new(GenerationStop::default()),
    )
  }

  pub(super) fn with_generation(
    metrics: Arc<RuntimeMetrics>,
    threadless: bool,
    park_deadline: Option<Duration>,
    generation: u64,
    stop: Arc<GenerationStop>,
  ) -> Self {
    Self {
      id: next_unique_id(
        &NEXT_RUNTIME_EXECUTOR_ID,
        "async runtime executor id space exhausted",
      ),
      generation,
      stop,
      queue: Mutex::new(CurrentThreadQueue {
        closed: false,
        runnables: VecDeque::new(),
        rejected: Vec::new(),
        #[cfg(napi_runtime_os_threads)]
        rejected_blocking: Vec::new(),
      }),
      blocking_admission: CurrentThreadBlockingAdmission {
        state: Mutex::new(CurrentThreadBlockingAdmissionState {
          owner: None,
          closed: false,
          #[cfg(napi_runtime_os_threads)]
          queue: BlockingQueue {
            closed: false,
            head: None,
            tail: None,
            jobs: FxHashMap::default(),
          },
        }),
      },
      draining: AtomicBool::new(false),
      scheduler_idle_lock: Mutex::new(CurrentThreadSchedulerState::default()),
      scheduler_idle: Condvar::new(),
      dispatch_pending: AtomicU64::new(0),
      recovery_dispatch: AtomicU64::new(0),
      cancelling_failed_dispatch: AtomicBool::new(false),
      task_dispatch: dispatch_current_thread_tasks,
      task_drivers: &CURRENT_THREAD_TASK_DRIVERS,
      metrics,
      threadless,
      park_deadline,
      host_timers: Arc::new(HostTimerRegistry::default()),
      generation_work: ArcSwapOption::empty(),
    }
  }

  pub(super) fn attach_generation_work(&self, work: &Arc<GenerationWork>) {
    self.generation_work.store(Some(Arc::clone(work)));
  }

  /// The predicate `wait_until_scheduler_idle` sleeps on, read without
  /// sleeping; `read` decides whether it may wait for the scheduler lock.
  pub(super) fn scheduler_work_pending(&self, read: PendingRead) -> bool {
    read.read(&self.scheduler_idle_lock, |idle| {
      idle.active_host_turns != 0 || idle.active_dispatch_calls != 0
    })
  }

  pub(super) fn fresh_owner_token(&self) -> BlockingOwnerToken {
    BlockingOwnerToken {
      executor_id: self.id,
      frame: next_unique_id(
        &NEXT_BLOCKING_FRAME,
        "blocking owner frame id space exhausted",
      ),
    }
  }

  #[cfg(test)]
  pub(super) fn with_task_dispatch(
    metrics: Arc<RuntimeMetrics>,
    task_dispatch: fn(u64) -> CurrentThreadHostDispatchResult,
  ) -> Self {
    Self::with_task_dispatch_registry(metrics, task_dispatch, &CURRENT_THREAD_TASK_DRIVERS)
  }

  #[cfg(test)]
  pub(super) fn with_task_dispatch_registry(
    metrics: Arc<RuntimeMetrics>,
    task_dispatch: fn(u64) -> CurrentThreadHostDispatchResult,
    task_drivers: &'static CurrentThreadTaskDriverRegistry,
  ) -> Self {
    let mut executor = Self::new(metrics);
    executor.task_dispatch = task_dispatch;
    executor.task_drivers = task_drivers;
    executor
  }

  /// A wake, or any other schedule whose stack the executor does not own.
  /// `async-task` hands every `Waker::wake` to this callback, so the frame may
  /// belong to a producer that is holding its own mutex; see
  /// `CURRENT_THREAD_SCHEDULE_DEPTH`.
  pub(super) fn schedule(self: &Arc<Self>, runnable: Runnable) {
    let _scope = CurrentThreadScheduleScope::enter();
    self.schedule_runnable(runnable);
  }

  /// The first schedule of a freshly submitted task, made by the caller of
  /// `spawn` on its own stack. No waker is involved, so a terminal dispatch
  /// failure reached from here may cancel the rejected work inline -- and it
  /// must, because a submission that publishes no host delivery has no other
  /// continuation: nothing would ever reach `retire_rejected_work`, and the
  /// returned `JoinHandle` would stay pending with its generation guard held.
  pub(super) fn schedule_submission(self: &Arc<Self>, runnable: Runnable) {
    self.schedule_runnable(runnable);
  }

  fn schedule_runnable(self: &Arc<Self>, runnable: Runnable) {
    self.metrics.runnable_scheduled();
    {
      let mut queue = self
        .queue
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
      // Never drop a rejected runnable here: that destroys the future inline
      // on the waker's thread, and a waker can be invoked while its producer
      // holds a mutex that this future's destructor needs (`futures::Shared`
      // wakes under its `wakers` lock and its clone re-locks it on drop).
      if queue.closed {
        // A wake can be in flight when shutdown starts: `async-task` marks
        // the task SCHEDULED before it invokes this closure, so the abort
        // that `close_and_abort` issues coalesces with the in-flight wake and
        // `begin_shutdown` closes the queue without waiting for it to land.
        // The runnable still owns its `GenerationWorkGuard`; hand it to the
        // shutdown side and wake the generation's idle waiter to retire it.
        self
          .metrics
          .queued_runnables
          .fetch_sub(1, Ordering::Relaxed);
        queue.rejected.push(runnable);
        drop(queue);
        if let Some(work) = self.generation_work.load_full() {
          work.notify_idle_waiters();
        }
        return;
      }
      if self.cancelling_failed_dispatch.load(Ordering::Acquire) {
        // A terminal failure transition is claimed but has not yet moved the
        // queue and reopened (it does both under this lock): the runnable
        // joins the work that transition cancels.
        self
          .metrics
          .queued_runnables
          .fetch_sub(1, Ordering::Relaxed);
        queue.rejected.push(runnable);
        return;
      }
      queue.runnables.push_back(runnable);
    }
    // Queue work and only then wake an explicit block_on driver. This is still
    // enqueue-only with respect to the wake caller: polling happens on the
    // driver's thread, never inline from an arbitrary waker invocation.
    self.stop.wake_all();
    if !self.draining.load(Ordering::Acquire) {
      self.request_drain();
    }
  }

  /// Ask the host to enter a fresh JavaScript turn before polling queued work.
  ///
  /// A `Waker` may be invoked while its producer holds an internal mutex
  /// (`futures::Shared` does this). Polling inline from the scheduler callback
  /// can then re-enter that future and self-deadlock on the same mutex. Once a
  /// host dispatcher has accepted work, this executor stays host-driven for
  /// the rest of its generation; a temporarily missing env leaves work queued
  /// for the next registration or for shutdown cancellation.
  fn request_drain(self: &Arc<Self>) {
    let _ = self.request_drain_with(next_current_thread_dispatch_id);
  }

  fn has_serviceable_work(&self) -> bool {
    let has_queued_runnable = {
      let queue = self
        .queue
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
      !queue.closed && !queue.runnables.is_empty()
    };
    #[cfg(napi_runtime_os_threads)]
    let has_queued_blocking = self.has_serviceable_blocking_work();
    #[cfg(not(napi_runtime_os_threads))]
    let has_queued_blocking = false;
    has_queued_runnable || has_queued_blocking
  }

  fn request_drain_if_work_remains(self: &Arc<Self>) {
    if self.has_serviceable_work() && !self.draining.load(Ordering::Acquire) {
      self.request_drain();
    }
  }

  fn take_runnable(&self) -> Option<Runnable> {
    // Terminal dispatch cancellation publishes while holding `scheduler_idle_lock`;
    // generation shutdown publishes while holding `stop.publication`. Claiming
    // under both locks gives each publication one exact ordering edge with the
    // runnable queue. The guards are released before polling user code.
    let scheduler = self
      .scheduler_idle_lock
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    #[cfg(all(test, napi_runtime_os_threads))]
    run_current_thread_runnable_claim_test_hook();
    let stop_publication = self.stop.publication_guard();
    if stop_publication.is_stopping() || self.cancelling_failed_dispatch.load(Ordering::Acquire) {
      return None;
    }
    let runnable = {
      let mut queue = self
        .queue
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
      if queue.closed {
        None
      } else {
        queue.runnables.pop_front()
      }
    };
    drop(stop_publication);
    drop(scheduler);
    runnable
  }

  pub(super) fn drain_one(&self) -> bool {
    let runnable = self.take_runnable();
    if let Some(runnable) = runnable {
      #[cfg(napi_runtime_os_threads)]
      let _non_owner = BlockingOwnerGuard::enter(None);
      run_runnable(&self.metrics, runnable);
      true
    } else {
      false
    }
  }

  /// Drive `future` to completion on this thread, draining queued runnables
  /// between polls. This loop OWNS its park site: the future is polled with
  /// this frame's own [`DriverParker`] as its waker, so the park DECISION can
  /// inspect the wake token directly instead of handing it to
  /// `futures::executor::block_on`'s opaque parker:
  ///
  ///   * `Pending` + queue empty + wake token pending: a self-waking future
  ///     (the `PendThenReady` shape) -- consume the token and re-poll. NOT a
  ///     park, NOT a deadlock; panic only at the park decision, never at
  ///     Pending-return.
  ///   * `Pending` + queue empty + NO token, threadless build: PROVABLE
  ///     deadlock -- no other thread exists that could ever deliver the wake
  ///     (the block_on-awaiting-JS class). Panic immediately with the typed
  ///     [`BlockOnDeadlock`] diagnostic. A pending HOST timer is no
  ///     rescue here: its `setTimeout` relay shares this very thread, so it
  ///     can never fire while the park holds it -- it only selects the
  ///     timer-backed variant of the same certain diagnostic.
  ///   * `Pending` + queue empty + NO token, threaded build: park. When a
  ///     `park_deadline` is armed, the park is bounded with progress-based
  ///     reset (see [`park_with_deadline`]) and panics typed if a full
  ///     window passes with zero runtime progress.
  pub(super) fn block_on(
    self: &Arc<Self>,
    mut future: Pin<&mut dyn Future<Output = ()>>,
  ) -> BlockOnOutcome {
    let parker = Arc::new(DriverParker::default());
    let _stop_registration = self.stop.register(&parker);
    #[cfg(napi_runtime_os_threads)]
    let dependency = BlockOnDependencyGuard::enter(self.generation);
    let waker = std::task::Waker::from(Arc::clone(&parker));
    let mut cx = Context::from_waker(&waker);
    #[cfg(napi_runtime_os_threads)]
    let mut runnable_streak = 0usize;
    loop {
      if self.stop.is_stopping() {
        return BlockOnOutcome::Stopped;
      }
      #[cfg(napi_runtime_os_threads)]
      dependency.clear();
      on_thread_handoff();
      if future.as_mut().poll(&mut cx).is_ready() {
        return BlockOnOutcome::Completed;
      }
      // Shutdown must outrank queue work and self-wake permits. Otherwise an
      // always-self-waking future can continue before reaching the park-site
      // check forever while its generation work guard blocks quiescence.
      if self.stop.is_stopping() {
        return BlockOnOutcome::Stopped;
      }
      #[cfg(napi_runtime_os_threads)]
      if runnable_streak >= Self::RUNNABLE_FAIRNESS_QUANTUM {
        runnable_streak = 0;
        if self.try_run_owned_blocking(&dependency.dependency) || self.run_one_blocking() {
          continue;
        }
      }
      if self.drain_one() {
        #[cfg(napi_runtime_os_threads)]
        {
          runnable_streak += 1;
        }
        continue;
      }
      #[cfg(napi_runtime_os_threads)]
      if self.try_run_owned_blocking(&dependency.dependency) || self.run_one_blocking() {
        runnable_streak = 0;
        continue;
      }
      #[cfg(napi_runtime_os_threads)]
      {
        runnable_streak = 0;
      }
      // PARK DECISION: the future is Pending and the queue is empty. A token
      // stored during the poll (or by a racing thread) means a wake is
      // already pending: consume it and re-poll instead of parking.
      if parker.consume_permit() {
        continue;
      }
      // Threadless timer invariant: on a THREADLESS build even a pending
      // HOST timer is NOT a wake-token source -- the host event loop's
      // `setTimeout` relay can only run on the very thread that is about to
      // park, so it can never fire while `block_on` holds it. EVERY threadless
      // park at this decision is therefore provably dead; a pending timer only
      // selects the more precise diagnostic. Falling through instead would hit
      // `parker.park()`, which on the real target (wasm32-wasip1 no_threads
      // std) is an untyped "condvar wait not supported" abort -- a diagnostics
      // downgrade, never a rescue. (The deadline verdict's LIVE-wait veto
      // below stays: it serves the THREADED CT flavor, where the host loop
      // genuinely runs concurrently.)
      if self.threadless {
        if self.host_timers.has_pending() {
          std::panic::panic_any(BlockOnDeadlock::current_thread_certain_timer_backed());
        }
        std::panic::panic_any(BlockOnDeadlock::current_thread_certain());
      }
      match self.park_deadline {
        // A wake landing between `consume_permit` above and the park is
        // stored as the parker's permit, so `park` returns immediately --
        // never lost.
        None => parker.park(),
        Some(deadline) => match park_with_deadline(&parker, deadline, &self.metrics) {
          DeadlineParkOutcome::Woken => {}
          DeadlineParkOutcome::Expired(armed) => {
            // EXPIRY DECISION (CurrentThread has no parked-driver registry):
            // a wake can land in the instructions after the window
            // closed, and the fingerprint read inside `park_with_deadline`
            // is stale by now. Re-check both before declaring death; a hit
            // means the park was healthy -- continue the loop (re-poll,
            // drain, fresh full window on the next park). A LIVE host-timer
            // wait also vetoes, re-checked LAST -- arming a host timer bumps
            // no progress
            // counter, so it is invisible to the fingerprint read: waiting
            // out a host timer with zero progress is legitimate, its wake is
            // scheduled on the host loop. `deadline` doubles as the grace
            // for host firing lag; a timer past due by more than one full
            // window without firing is the frozen-JS-loop signature this
            // detection exists for, so it stops vetoing.
            if parker.consume_permit()
              || self.metrics.progress_fingerprint() != armed
              || self.host_timers.has_live_wait(deadline)
            {
              continue;
            }
            std::panic::panic_any(BlockOnDeadlock::current_thread_deadline(deadline));
          }
        },
      }
    }
  }

  pub(super) fn begin_shutdown(&self) {
    let _generation = RuntimeGenerationGuard::enter(self.generation);
    self.stop.begin_shutdown();
    self.close_blocking_admission();
    let (queued, rejected) = {
      let mut queue = self
        .queue
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
      queue.closed = true;
      #[cfg(napi_runtime_os_threads)]
      let rejected_blocking = std::mem::take(&mut queue.rejected_blocking);
      let rejected = std::mem::take(&mut queue.rejected);
      #[cfg(napi_runtime_os_threads)]
      let rejected = (rejected, rejected_blocking);
      (std::mem::take(&mut queue.runnables), rejected)
    };
    self.dispatch_pending.store(0, Ordering::Release);
    self.recovery_dispatch.store(0, Ordering::Release);
    self.task_drivers.retire_for_shutdown();
    for runnable in queued {
      self
        .metrics
        .queued_runnables
        .fetch_sub(1, Ordering::Relaxed);
      // Dropping the last runnable cancels its detached async-task and retires
      // the generation guard. Isolate user future destructors from shutdown.
      let _ = catch_unwind_contained(|| drop(runnable));
    }
    // Rejected work (already unaccounted above) is cancelled by whichever
    // side takes it first: this one, or a host entry that got there earlier.
    #[cfg(napi_runtime_os_threads)]
    let (rejected, rejected_blocking) = rejected;
    for runnable in rejected {
      let _ = catch_unwind_contained(|| drop(runnable));
    }
    #[cfg(napi_runtime_os_threads)]
    for job in rejected_blocking {
      let _ = catch_unwind_contained(|| drop(job));
    }
    self.host_timers.shutdown();
  }

  pub(super) fn wait_until_scheduler_idle(&self) {
    // Registered work has retired by now on the backend path; this catches
    // rejections from unregistered tasks (tests) before the executor goes.
    self.retire_rejected_work();
    let mut idle = self
      .scheduler_idle_lock
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    while idle.active_host_turns != 0 || idle.active_dispatch_calls != 0 {
      idle = self
        .scheduler_idle
        .wait(idle)
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    }
    debug_assert!(
      idle.dispatch_publications.is_empty(),
      "an idle CurrentThread scheduler must not retain dispatch publications"
    );
  }
}
