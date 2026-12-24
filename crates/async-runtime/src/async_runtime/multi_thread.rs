use super::*;

mod block_on;
mod deadlock;
mod parked_drivers;
mod worker;

pub(super) use deadlock::*;
pub(super) use parked_drivers::*;
pub(super) use worker::*;

enum RunnableClaim {
  Empty,
  Run(Runnable),
  Cancel(Runnable),
}

pub(super) struct MultiThreadExecutor {
  pub(super) generation: u64,
  pub(super) stop: Arc<GenerationStop>,
  // Stable per-executor id; tags owner tokens so a stale token from a shut-down
  // executor can never authorize an over-cap escape on a replacement.
  pub(super) id: u64,
  pub(super) pool: ThreadPool,
  // Lock-free MPMC queue of runnables. Every push goes through
  // `push_to_queue_and_wake` and every emptiness check through
  // `has_queued_runnable`: only their paired SeqCst fences prevent a lost
  // wakeup (see [`ParkedDrivers::wake_one`]). A raw `injector.push` or
  // `is_empty` at a new site silently breaks the pairing.
  pub(super) injector: Injector<Runnable>,
  pub(super) blocking_queue: Mutex<BlockingQueue>,
  pub(super) active_drainers: AtomicUsize,
  pub(super) active_blocking: AtomicUsize,
  // How many threads are in `wait_until_scheduler_idle`, which only shutdown
  // and restart reach. `finish_draining` runs once per drain batch (per task
  // when the drainer catches up with the producer), and `Condvar::notify_all`
  // is a futex SYSCALL on Linux even with no waiter, so it notifies only when
  // this count is nonzero.
  scheduler_idle_lock: Mutex<usize>,
  scheduler_idle: Condvar,
  pub(super) worker_lifecycle: Arc<WorkerLifecycle>,
  // Pool workers parked in a re-entrant cooperative `block_on` or lingering
  // idle in `drain`, woken ONE at a time when queue work is scheduled. The pool
  // has a fixed number of OS threads, so a worker parked in `block_on` cannot
  // rely on `ensure_drainer` for a replacement (no free thread would run it):
  // it must wake and run the work itself. Future-wakes do not go through this
  // registry; see the module docs of `parker`.
  pub(super) parked_drivers: ParkedDrivers,
  pub(super) active_blocking_owners: ActiveBlockingOwners,
  #[cfg(test)]
  pub(super) owner_lending_attempts: AtomicUsize,
  // Linger-lifecycle counters for tests: every linger parker registered in
  // `parked_drivers`, and every idle-budget EXPIRY, counted AFTER that parker
  // is deregistered, so a rise means it has left the registry for that episode.
  // Tests wait on these because the registry count is not monotonic: it also
  // has its settled value BEFORE the linger parker registers.
  #[cfg(test)]
  pub(super) drain_linger_registrations: AtomicUsize,
  #[cfg(test)]
  pub(super) drain_linger_expiries: AtomicUsize,
  pub(super) max_drainers: usize,
  pub(super) max_blocking: usize,
  // Deadline-based deadlock detection for COOPERATIVE driver parks ONLY.
  // `parking_block_on` is exempt by design: it parks for entire builds, and a
  // deadline there would panic healthy production runs. Off unless
  // `RuntimeOptions::park_deadline` is set (the embedder resolves
  // `PARK_DEADLINE_ENV` into it).
  park_deadline: Option<Duration>,
  // Idle-linger budget for pool drainers (`None` = disabled); resolved from
  // `RuntimeOptions::drain_linger` (`ZERO` = disabled, embedder-resolved from
  // `DRAIN_LINGER_ENV` at addon load) at construction and ceiling-clamped
  // there so even direct unvalidated test constructions stay bounded.
  pub(super) drain_linger: Option<Duration>,
  // Shared with the timer heap because firing removes the timer before invoking
  // its waker. The admission remains active until that wake has published any
  // resulting runnable, so a final verdict cannot observe both sources empty.
  pub(super) deadlock_state: Arc<MultiThreadDeadlockState>,
  // Runtime-owned timer heap plus its dedicated non-Rayon service thread.
  // Cooperative parks also fire due timers after timer-bounded waits.
  pub(super) timers: TimerHeap,
  pub(super) metrics: Arc<RuntimeMetrics>,
}

impl MultiThreadExecutor {
  /// Max work units before a drainer yields. Cooperative drivers use the same
  /// value as the LIFO streak cap.
  const RUNNABLE_BUDGET: usize = 64;
  /// Force one blocking admission after this many consecutive runnable polls
  /// when blocking capacity and queued work are both available.
  pub(super) const RUNNABLE_FAIRNESS_QUANTUM: usize = 16;

  #[cfg(test)]
  pub(super) fn new(
    options: &RuntimeOptions,
    metrics: Arc<RuntimeMetrics>,
  ) -> Result<Self, RuntimeConfigError> {
    Self::new_for_generation(
      options,
      metrics,
      u64::MAX,
      Arc::new(GenerationStop::default()),
    )
  }

  pub(super) fn new_for_generation(
    options: &RuntimeOptions,
    metrics: Arc<RuntimeMetrics>,
    generation: u64,
    stop: Arc<GenerationStop>,
  ) -> Result<Self, RuntimeConfigError> {
    let id = next_unique_id(
      &NEXT_RUNTIME_EXECUTOR_ID,
      "async runtime executor id space exhausted",
    );
    let thread_name_prefix = options.thread_name_prefix.clone();
    let deadlock_state = Arc::new(MultiThreadDeadlockState::new(
      options.park_deadline.is_some(),
    ));
    let timers = TimerHeap::new(
      generation,
      id,
      format!("{thread_name_prefix}-timer"),
      Arc::clone(&deadlock_state),
    );
    // Production options are validated before construction, so this exact
    // physical count is also the configured/reported count. Direct executor
    // unit tests may still construct a one-thread topology intentionally.
    let pool_threads = options.worker_threads;
    let worker_lifecycle = WorkerLifecycle::new(pool_threads);
    let exit_lifecycle = Arc::clone(&worker_lifecycle);
    let spawn_lifecycle = Arc::clone(&worker_lifecycle);
    let pool = ThreadPoolBuilder::new()
      .num_threads(pool_threads)
      .thread_name(move |index| format!("{thread_name_prefix}-{index}"))
      .start_handler(move |_| {
        ON_POOL_WORKER.with(|worker| worker.set(Some(id)));
      })
      .exit_handler(move |_| {
        IN_SCHEDULER_DRIVER.with(|driver| {
          if driver.get().is_some_and(|role| role.executor_id == id) {
            driver.set(None);
          }
        });
        // Keep ON_POOL_WORKER set until the OS thread exits. TLS destructors
        // run after this Rayon hook and may re-enter lifecycle APIs while the
        // external shutdown caller is joining this worker; retaining the
        // executor identity makes that re-entry fail fast instead of waiting
        // in Stopping and deadlocking the join.
        exit_lifecycle.worker_exited();
      })
      .spawn_handler(move |thread| {
        let mut builder = std::thread::Builder::new();
        if let Some(name) = thread.name() {
          builder = builder.name(name.to_string());
        }
        if let Some(stack_size) = thread.stack_size() {
          builder = builder.stack_size(stack_size);
        }
        let handle = builder.spawn(move || thread.run())?;
        spawn_lifecycle.retain(handle);
        Ok(())
      })
      .build()
      .map_err(|error| {
        worker_lifecycle.wait_for_all_workers();
        RuntimeConfigError(format!("failed to create runtime workers: {error}"))
      })?;
    Ok(Self {
      generation,
      stop,
      id,
      pool,
      injector: Injector::new(),
      blocking_queue: Mutex::new(BlockingQueue {
        closed: false,
        head: None,
        tail: None,
        jobs: FxHashMap::default(),
      }),
      active_drainers: AtomicUsize::new(0),
      active_blocking: AtomicUsize::new(0),
      scheduler_idle_lock: Mutex::new(0),
      scheduler_idle: Condvar::new(),
      worker_lifecycle,
      parked_drivers: ParkedDrivers::default(),
      active_blocking_owners: ActiveBlockingOwners::default(),
      #[cfg(test)]
      owner_lending_attempts: AtomicUsize::new(0),
      #[cfg(test)]
      drain_linger_registrations: AtomicUsize::new(0),
      #[cfg(test)]
      drain_linger_expiries: AtomicUsize::new(0),
      max_drainers: pool_threads,
      max_blocking: options.max_blocking_tasks,
      park_deadline: options.park_deadline,
      drain_linger: {
        // Defensive re-clamp: production options were already clamped by
        // `RuntimeOptions::validate`, but direct executor unit tests construct
        // from unvalidated options.
        let budget = options.drain_linger.min(MAX_DRAIN_LINGER);
        (!budget.is_zero()).then_some(budget)
      },
      deadlock_state,
      timers,
      metrics,
    })
  }

  pub(super) fn begin_deadlock_admission(&self) -> Option<MultiThreadDeadlockAdmissionGuard> {
    self.deadlock_state.begin_admission()
  }

  pub(super) fn try_begin_deadlock_verdict(&self) -> Option<MultiThreadDeadlockVerdictGuard> {
    self.deadlock_state.try_begin_verdict()
  }

  pub(super) fn schedule(self: &Arc<Self>, runnable: Runnable) {
    let mut admission = self.begin_deadlock_admission();
    // Fires for BOTH the slot and the FIFO path: a slot-resident runnable is
    // still "queued" until popped (`runnable_started` balances it either way).
    self.metrics.runnable_scheduled();
    // LIFO fast path: a runnable scheduled from a driver frame of THIS EXECUTOR
    // goes into this worker's slot. The thread pops it before its next FIFO
    // look, so it needs no shared queue, no wake and no drainer spawn.
    //
    // That holds only while RUNNABLE code is on the stack. A blocking closure
    // runs inside the same driver frame, and the slot is popped only after it
    // returns: a closure that spawns a task and synchronously waits for it
    // would deadlock with the task in the slot, even with idle workers.
    // `BLOCKING_OWNER` is `Some` exactly while blocking-closure code runs and
    // `None` while a runnable does, so an ambient owner bypasses the slot. (A
    // cooperative poll entered FROM a closure also carries its token and loses
    // the fast path: rare, and on the safe side.)
    if IN_SCHEDULER_DRIVER
      .with(std::cell::Cell::get)
      .is_some_and(|role| role.executor_id == self.id)
      && BLOCKING_OWNER.with(std::cell::Cell::get).is_none()
    {
      match LIFO_SLOT.with(std::cell::Cell::take) {
        None => {
          LIFO_SLOT.with(|slot| slot.set(Some((self.id, runnable))));
          if let Some(admission) = admission.as_mut() {
            admission.mark_published();
          }
          return;
        }
        // Same-executor occupant: the NEWEST runnable takes the slot (it is
        // the hottest); the displaced occupant falls back to the shared FIFO
        // with a normal wake so other workers can pick it up.
        Some((id, displaced)) if id == self.id => {
          LIFO_SLOT.with(|slot| slot.set(Some((self.id, runnable))));
          self.push_to_queue_and_wake(displaced);
          if let Some(admission) = admission.as_mut() {
            admission.mark_published();
          }
          return;
        }
        // Foreign-executor occupant (defensive: it takes a thread that works
        // for two executors, e.g. under a test-installed marker; the production
        // process has one global executor). Its runnable must not land on OUR
        // queue, so leave it for its own executor's drain on this thread and
        // route the new runnable to the FIFO.
        Some(foreign) => {
          LIFO_SLOT.with(|slot| slot.set(Some(foreign)));
        }
      }
    }
    self.push_to_queue_and_wake(runnable);
    if let Some(admission) = admission.as_mut() {
      admission.mark_published();
    }
  }

  /// Shared-FIFO tail of [`Self::schedule`]: push, then wake (also used for
  /// displaced/flushed slot runnables, whose `runnable_scheduled` accounting
  /// already happened at their original schedule).
  fn push_to_queue_and_wake(self: &Arc<Self>, runnable: Runnable) {
    self.injector.push(runnable);
    // SeqCst fence between the push and BOTH wake mechanisms (`wake_one`'s
    // `count` load and `ensure_drainer`'s `active_drainers` load), mirrored by
    // the fence in `has_queued_runnable` before a parking driver's or an
    // exiting drainer's re-check. The injector has no lock that would order the
    // two sides; without both fences a worker can park next to stealable work.
    // This is the Dekker ordering of rayon-core's injector+sleep protocol; the
    // argument is at [`ParkedDrivers::wake_one`].
    std::sync::atomic::fence(Ordering::SeqCst);
    self.wake_for_new_work();
  }

  /// Queue-wake for a runnable: wake ONE parked driver, or spawn a drainer when
  /// none is parked. MUST be called AFTER the push; see the lost-wakeup
  /// argument at [`ParkedDrivers::wake_one`]. One wake is enough: the woken
  /// driver re-checks every work source before it parks again, and a wake it
  /// absorbs without consuming is handed on at `cooperative_block_on` exit
  /// (miss compensation).
  fn wake_for_new_work(self: &Arc<Self>) {
    if !self.parked_drivers.wake_one() {
      self.ensure_drainer();
    }
  }

  fn wake_for_blocking_work(self: &Arc<Self>) {
    // Prefer a cooperative driver that can consume the blocking FIFO;
    // otherwise arm a normal Rayon drainer.
    if !self.parked_drivers.wake_one_blocking() {
      self.ensure_drainer();
    }
  }

  #[cfg(test)]
  pub(super) fn schedule_blocking<F, T>(self: &Arc<Self>, function: F) -> JoinHandle<T>
  where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
  {
    self.schedule_blocking_result(move || catch_unwind_join_error(function))
  }

  pub(super) fn schedule_blocking_result<F, T>(self: &Arc<Self>, function: F) -> JoinHandle<T>
  where
    F: FnOnce() -> Result<T, JoinError> + Send + 'static,
    T: Send + 'static,
  {
    let mut admission = self.begin_deadlock_admission();
    let (sender, receiver) = oneshot::channel();
    let generation = self.generation;
    let dependency = BlockingDependency {
      job: BlockingJobId(next_unique_id(
        &NEXT_BLOCKING_JOB_ID,
        "blocking job id space exhausted",
      )),
      owner: BLOCKING_OWNER
        .with(std::cell::Cell::get)
        .filter(|owner| owner.executor_id == self.id),
    };
    // Enqueue-time progress signal, BEFORE the queue push/wake: the deadlock
    // detector's fingerprint must be able to observe
    // this submission even while the job merely sits queued -- symmetric with
    // `runnable_scheduled` on the runnable path.
    self.metrics.blocking_scheduled();
    let queued = QueuedBlocking {
      id: dependency.job,
      run: Box::new(move || {
        let result = function().map(|output| ContainedTaskOutput::new(output, generation));
        let _ = sender.send(result);
      }),
    };
    let rejected = {
      let mut queue = self.blocking_queue.lock_unpoisoned();
      if queue.closed {
        Some(queued)
      } else {
        queue.push(queued);
        None
      }
    };
    if let Some(rejected) = rejected {
      // Shutdown may close the queue after the controller registered this
      // generation work but before it reaches the executor. Drop captured
      // user values outside the queue lock and contain hostile destructors,
      // matching the queued-job shutdown path.
      let _generation = RuntimeGenerationGuard::enter(self.generation);
      let _ = catch_unwind_contained(|| drop(rejected));
    } else {
      self.wake_for_blocking_work();
      if let Some(admission) = admission.as_mut() {
        admission.mark_published();
      }
    }
    JoinHandle(JoinHandleInner::Blocking {
      receiver,
      dependency,
      published: PublishedBlockingDependencies::default(),
    })
  }

  pub(super) fn ensure_drainer(self: &Arc<Self>) {
    loop {
      let active = self.active_drainers.load(Ordering::Acquire);
      if active >= self.max_drainers {
        return;
      }
      if self
        .active_drainers
        .compare_exchange_weak(active, active + 1, Ordering::AcqRel, Ordering::Relaxed)
        .is_ok()
      {
        let executor = Arc::clone(self);
        self.pool.spawn_fifo(move || executor.drain());
        return;
      }
    }
  }

  pub(super) fn drain(self: Arc<Self>) {
    // Linger only on a real pool worker. Read the marker BEFORE the guard below
    // installs it: in production `drain` always runs through `pool.spawn_fifo`,
    // on a worker whose start handler set it. A direct test call from another
    // thread returns as soon as the queue is empty.
    let on_pool_worker = ON_POOL_WORKER.with(std::cell::Cell::get) == Some(self.id);
    // Mark this worker so a re-entrant `block_on` (reached from a polled task)
    // drives the queue cooperatively instead of parking the worker.
    let _on_pool = OnPoolWorkerGuard::enter(self.id);
    // Unwind backstop for the LIFO slot. Normal exits flush explicitly BEFORE
    // `finish_draining`, so that its re-check sees the flushed runnable.
    // Unwinds should be impossible (runnables and blocking wrappers are
    // catch_unwind'd) but must not lose a task if they happen.
    let _slot_backstop = LifoSlotFlushGuard(&self);

    let linger_budget = self.drain_linger.filter(|_| on_pool_worker);
    // Linger state (parker + generation-stop registration), created lazily on
    // this frame's first idle episode and reused for the rest of the frame.
    let mut linger: Option<DrainLinger> = None;
    // Absolute exit deadline of the CURRENT idle episode, armed on the first
    // empty observation after work ran. A spurious wake (timer churn, a stolen
    // queue wake) re-parks with the REMAINING time, so a lingering drainer
    // occupies its pool slot for at most `linger_budget` past the last work
    // unit it executed.
    let mut idle_deadline: Option<Instant> = None;
    // Absolute residence deadline of the WHOLE frame, armed on its FIRST idle
    // observation and never reset by executed work. Without it, periodic
    // sub-budget work re-arms the episode deadline forever and this frame never
    // returns its rayon worker; see [`DRAIN_LINGER_FRAME_FACTOR`].
    let mut frame_deadline: Option<Instant> = None;

    'frame: loop {
      let mut runnable_streak = 0usize;
      for _ in 0..Self::RUNNABLE_BUDGET {
        if self.run_one_fair(&mut runnable_streak) {
          idle_deadline = None;
          continue;
        }
        // Queue observed empty. MANDATORY flush before the exit AND before any
        // park (see the stranding invariant at `LIFO_SLOT`). It is defensive
        // here, since the slot was observed empty in this iteration and no user
        // code ran since, but unconditional, so every exit upholds the
        // invariant by construction.
        self.flush_lifo_slot();
        // IDLE LINGER: exiting would make the NEXT wave pay a full `spawn_fifo`
        // round trip through rayon's idle protocol. Park on our own parker
        // instead, registered in `parked_drivers` for ONE targeted wake.
        // `active_drainers` stays counted for the whole linger: this frame is
        // still a live drainer, so `ensure_drainer`'s cap and the idle-wait
        // predicate keep their meaning.
        //
        // LOST-WAKEUP ARGUMENT: the park follows a cooperative driver's
        // protocol (register, THEN re-check the shared queues, THEN park; see
        // [`ParkedDrivers::wake_one`]). On timeout, `wake_one` may have popped
        // this parker and counted the wake as DELIVERED, so the producer
        // spawned no drainer, while its `unpark` is still in flight. That pop
        // precedes our `deregister` on the registry mutex, so the producer's
        // push (made BEFORE its wake) is visible to the permit/queue re-checks
        // after it, which RESUME draining. Only a truly empty re-check falls
        // through to `finish_draining`, whose own post-decrement re-check is
        // the final net for pushes that race the exit.
        let Some(budget) = linger_budget else {
          break 'frame;
        };
        if self.stop.is_stopping() {
          break 'frame;
        }
        let now = Instant::now();
        // FRAME RESIDENCE BOUND: exiting here (or after the capped park below)
        // goes through `finish_draining`, which re-arms a FIFO drain when work
        // remains. That re-entry through rayon's queue is the interleaving
        // point that lets pending raw rayon work run.
        let frame = *frame_deadline.get_or_insert_with(|| {
          now
            + budget
              .saturating_mul(DRAIN_LINGER_FRAME_FACTOR)
              .min(MAX_DRAIN_LINGER_FRAME_RESIDENCE)
        });
        let deadline = (*idle_deadline.get_or_insert_with(|| now + budget)).min(frame);
        if now >= deadline {
          // Either a wake consumed the rest of the episode's idle budget, or
          // the frame residence bound elapsed while work kept re-arming the
          // episode deadline. The linger parker of the previous episode, if one
          // registered, was deregistered after its park.
          #[cfg(test)]
          self.drain_linger_expiries.fetch_add(1, Ordering::SeqCst);
          break 'frame;
        }
        let state = match &linger {
          Some(state) => state,
          None => linger.insert(DrainLinger::new(&self)),
        };
        self
          .parked_drivers
          .register_with_role(&state.parker, true, None);
        #[cfg(test)]
        self
          .drain_linger_registrations
          .fetch_add(1, Ordering::SeqCst);
        if self.has_queued_work_for_role(true) {
          self.parked_drivers.deregister(&state.parker);
          continue 'frame;
        }
        // Stop re-check AFTER registering: `begin_shutdown` unparks every
        // parker registered with the generation stop (`DrainLinger` registers
        // ours), so a stop published after this check still cuts the park short
        // instead of waiting out the budget.
        if self.stop.is_stopping() {
          self.parked_drivers.deregister(&state.parker);
          break 'frame;
        }
        let woken = state.parker.park_timeout(deadline - now);
        self.parked_drivers.deregister(&state.parker);
        if woken || state.parker.consume_permit() || self.has_queued_work_for_role(true) {
          continue 'frame;
        }
        // Idle-budget EXPIRY: no wake, no permit and no queued work. Counted
        // AFTER the deregister above; tests rely on that order.
        #[cfg(test)]
        self.drain_linger_expiries.fetch_add(1, Ordering::SeqCst);
        break 'frame;
      }
      // Budget exhausted: yield this worker back to rayon. `finish_draining`
      // re-arms a FIFO drain job BEHIND any pending rayon work (par_iter
      // splits, nested jobs), which is the pool-fairness property the budget
      // exists for.
      break 'frame;
    }

    // MANDATORY flush before `finish_draining`, so its re-check sees a slot
    // runnable on the shared FIFO and re-arms a drainer.
    self.flush_lifo_slot();
    self.finish_draining();
  }

  /// Pop this worker's LIFO slot if it holds a runnable of THIS executor.
  /// A foreign executor's entry is left untouched (see the scoping note at
  /// `LIFO_SLOT`).
  pub(super) fn pop_lifo_slot(&self) -> Option<Runnable> {
    LIFO_SLOT.with(|slot| match slot.take() {
      Some((id, runnable)) if id == self.id => Some(runnable),
      other => {
        slot.set(other);
        None
      }
    })
  }

  /// Move this worker's slot entry (same-executor only) to the shared FIFO,
  /// with a wake so any worker can pick it up. MANDATORY on every path where
  /// this thread stops draining this executor; see the stranding invariant at
  /// `LIFO_SLOT`.
  pub(super) fn flush_lifo_slot(self: &Arc<Self>) {
    let mut admission = self.begin_deadlock_admission();
    if let Some(runnable) = self.pop_lifo_slot() {
      self.push_to_queue_and_wake(runnable);
      if let Some(admission) = admission.as_mut() {
        admission.mark_published();
      }
    }
  }

  /// Mint a fresh owner token for a counted blocking closure entering on this
  /// executor. Each entry gets a unique `frame` so nested owners on the same
  /// thread can never run each other's queued jobs over the cap.
  pub(super) fn fresh_owner_token(&self) -> BlockingOwnerToken {
    BlockingOwnerToken {
      executor_id: self.id,
      frame: next_unique_id(
        &NEXT_BLOCKING_FRAME,
        "blocking owner frame id space exhausted",
      ),
    }
  }

  fn finish_draining(self: &Arc<Self>) {
    // This re-check reads only the SHARED queues. That is sound: the owning
    // thread runs its slot entry or flushes it to the shared FIFO BEFORE it
    // stops draining (see the stranding invariant at `LIFO_SLOT`), so the
    // exit-then-respawn window below cannot hide slot work from
    // `ensure_drainer`.
    self.active_drainers.fetch_sub(1, Ordering::AcqRel);
    let has_runnable = self.has_queued_runnable();
    let has_blocking = self.has_admissible_blocking_work();
    if has_runnable || has_blocking {
      self.ensure_drainer();
    }
    // Take the lock even when nobody waits: it is the release edge that
    // publishes the `active_drainers` decrement above to a waiter that is about
    // to evaluate the predicate. The waiter count is read under the very mutex
    // a waiter must hold to register, so a waiter is never missed. See
    // `wait_until_scheduler_idle`.
    let idle = self.scheduler_idle_lock.lock_unpoisoned();
    if *idle > 0 {
      self.scheduler_idle.notify_all();
    }
  }

  fn run_runnable(
    self: &Arc<Self>,
    runnable: Runnable,
    admission: Option<MultiThreadDeadlockAdmissionGuard>,
  ) {
    on_thread_handoff();
    // Ownership is lexical to a blocking closure. A runnable driven from that
    // closure must not borrow its over-cap privilege.
    let _non_owner = BlockingOwnerGuard::enter(None);
    let _active = self.metrics.runnable_started();
    #[cfg(test)]
    run_multi_thread_work_started_test_hook();
    // The queue/slot removal is invisible to the deadline verdict until start
    // accounting advances. Keep the detector gate open across exactly that gap,
    // but never across a user poll.
    drop(admission);
    let _ = catch_unwind_contained(|| runnable.run());
  }

  fn cancel_runnable(
    &self,
    runnable: Runnable,
    admission: Option<MultiThreadDeadlockAdmissionGuard>,
  ) {
    self.metrics.runnable_cancelled();
    // Cancellation accounting closes the dequeue gap just as start accounting
    // does for a runnable that will be polled.
    drop(admission);
    let _generation = RuntimeGenerationGuard::enter(self.generation);
    let _ = catch_unwind_contained(|| drop(runnable));
  }

  fn finish_runnable_claim(
    self: &Arc<Self>,
    claim: RunnableClaim,
    admission: Option<MultiThreadDeadlockAdmissionGuard>,
  ) -> bool {
    match claim {
      RunnableClaim::Empty => {
        drop(admission);
        false
      }
      RunnableClaim::Run(runnable) => {
        #[cfg(test)]
        run_multi_thread_work_claimed_test_hook();
        self.run_runnable(runnable, admission);
        true
      }
      RunnableClaim::Cancel(runnable) => {
        #[cfg(test)]
        run_multi_thread_work_claimed_test_hook();
        self.cancel_runnable(runnable, admission);
        true
      }
    }
  }

  fn runnable_claim(stopping: bool, runnable: Option<Runnable>) -> RunnableClaim {
    match runnable {
      Some(runnable) if stopping => RunnableClaim::Cancel(runnable),
      Some(runnable) => RunnableClaim::Run(runnable),
      None => RunnableClaim::Empty,
    }
  }

  /// Lock-free single-item steal from the shared injector, in FIFO order,
  /// retrying the transient `Steal::Retry` contention state.
  pub(super) fn steal_one(&self) -> Option<Runnable> {
    loop {
      match self.injector.steal() {
        Steal::Success(runnable) => return Some(runnable),
        Steal::Empty => return None,
        Steal::Retry => continue,
      }
    }
  }

  /// Test-only raw FIFO enqueue WITHOUT the accompanying wake, so that no
  /// drainer races a manual `run_one`/`drain` call. It keeps the post-push
  /// SeqCst fence of `push_to_queue_and_wake`, so any wake/park interaction the
  /// test performs afterwards still has both halves of the pairing.
  #[cfg(test)]
  pub(super) fn push_fifo_raw(&self, runnable: Runnable) {
    self.injector.push(runnable);
    std::sync::atomic::fence(Ordering::SeqCst);
  }

  fn claim_fifo_runnable(&self) -> RunnableClaim {
    let stop_publication = self.stop.runnable_claim_guard();
    let runnable = self.steal_one();
    let stopping = stop_publication.is_stopping();
    drop(stop_publication);
    Self::runnable_claim(stopping, runnable)
  }

  fn claim_runnable(&self) -> RunnableClaim {
    let stop_publication = self.stop.runnable_claim_guard();
    let runnable = self.pop_lifo_slot().or_else(|| self.steal_one());
    let stopping = stop_publication.is_stopping();
    drop(stop_publication);
    Self::runnable_claim(stopping, runnable)
  }

  pub(super) fn run_one_fifo_runnable(self: &Arc<Self>) -> bool {
    let admission = self.begin_deadlock_admission();
    let claim = self.claim_fifo_runnable();
    self.finish_runnable_claim(claim, admission)
  }

  /// Run one runnable, preferring this worker's LIFO slot over the shared FIFO.
  pub(super) fn run_one_runnable(self: &Arc<Self>) -> bool {
    let admission = self.begin_deadlock_admission();
    // Same owner-clear as the FIFO-only path: a runnable from the slot must
    // not smuggle an owner frame's over-cap privilege.
    let claim = self.claim_runnable();
    self.finish_runnable_claim(claim, admission)
  }

  pub(super) fn run_one_blocking(self: &Arc<Self>) -> bool {
    if let Some((blocking, admission)) = self.take_blocking() {
      let _generation = RuntimeGenerationGuard::enter(self.generation);
      {
        let _task = self.metrics.blocking_started(true);
        #[cfg(test)]
        run_multi_thread_work_started_test_hook();
        // Publish start before the dequeue admission retires. The detector can
        // then observe either the queued job, the active admission, or progress.
        drop(admission);
        let owner = self.fresh_owner_token();
        let _active_owner = ActiveBlockingOwnerGuard::enter(&self.active_blocking_owners, owner);
        let _owner = BlockingOwnerGuard::enter(Some(owner));
        // The queued wrapper contains panics from the user function, but
        // delivering its result can still drop user-owned state when the
        // receiver is gone. Contain that destructor boundary as well so an
        // unwind cannot bypass blocking-slot and drainer retirement.
        let _ = catch_unwind_contained(blocking);
      }
      self.active_blocking.fetch_sub(1, Ordering::Release);
      return true;
    }
    false
  }

  /// Run one fair scheduler unit. Runnable locality remains the normal
  /// priority, but a continuously hot runnable stream must yield one quantum
  /// to the blocking FIFO.
  pub(super) fn run_one_fair(self: &Arc<Self>, runnable_streak: &mut usize) -> bool {
    self.run_one_fair_with_exact(runnable_streak, None)
  }

  /// Cooperative variant of [`Self::run_one_fair`]. Once runnable priority has
  /// been satisfied, a live exact dependency must claim its owner's lane before
  /// unrelated FIFO blocking work can consume the last ordinary slot.
  fn run_one_fair_with_exact(
    self: &Arc<Self>,
    runnable_streak: &mut usize,
    exact_dependency: Option<&TaskDependency>,
  ) -> bool {
    let mut exact_attempted = false;
    if *runnable_streak >= Self::RUNNABLE_FAIRNESS_QUANTUM {
      *runnable_streak = 0;
      if let Some(dependency) = exact_dependency {
        exact_attempted = true;
        if self.try_owned_blocking_over_cap(dependency) {
          return true;
        }
      }
      if self.run_one_blocking() {
        return true;
      }
    }
    if self.run_one_runnable() {
      *runnable_streak += 1;
      return true;
    }
    if !exact_attempted
      && exact_dependency.is_some_and(|dependency| self.try_owned_blocking_over_cap(dependency))
    {
      *runnable_streak = 0;
      return true;
    }
    if self.run_one_blocking() {
      *runnable_streak = 0;
      return true;
    }
    false
  }

  #[cfg(test)]
  pub(super) fn run_one(self: &Arc<Self>) -> bool {
    let mut runnable_streak = 0;
    self.run_one_fair(&mut runnable_streak)
  }

  pub(super) fn compensate_queued_work_wake(self: &Arc<Self>, can_run_blocking: bool) {
    if self.has_queued_runnable() {
      self.wake_for_new_work();
    }
    // Shutdown-aborted runnables still need a driver so their generators can
    // retire, but queued blocking closures are cancelled by begin_shutdown and
    // must never be admitted by exit compensation after stop is observable.
    if self.stop.is_stopping() {
      return;
    }
    if self.has_admissible_blocking_work() {
      // This driver may have absorbed the queue wake that made its awaited
      // future ready. Runnable and blocking residue are independent. If no
      // other blocking-capable driver is available, merely spawning a Rayon
      // job is insufficient: this worker may return into arbitrary
      // synchronous user code while every other Rayon lane is busy.
      // Consume one admitted job before exit, then hand any residue to another
      // blocking-capable driver.
      let consumed = can_run_blocking && self.run_one_blocking();
      let has_residue = self.has_admissible_blocking_work();
      if !self.stop.is_stopping() && (!consumed || has_residue) {
        self.wake_for_blocking_work();
      }
    }
  }

  pub(super) fn has_queued_runnable(&self) -> bool {
    // Waiter-side mirror of the `push_to_queue_and_wake` fence: a parking
    // driver's re-check and the drainer-exit re-check in `finish_draining` must
    // see any push whose wake did not see them. Only on park/quiesce decision
    // paths, never the per-task hot path.
    std::sync::atomic::fence(Ordering::SeqCst);
    !self.injector.is_empty()
  }

  #[inline]
  fn has_admissible_blocking_work(&self) -> bool {
    self.active_blocking.load(Ordering::Acquire) < self.max_blocking
      && !self.blocking_queue.lock_unpoisoned().is_empty()
  }

  /// Pop the next queued blocking job FIFO within the cap. Any blocking-capable
  /// driver may run any job within `max_blocking`; only the over-cap escape is
  /// restricted to an exact dependency id.
  fn take_blocking(&self) -> Option<(BlockingClosure, Option<MultiThreadDeadlockAdmissionGuard>)> {
    let admission = self.begin_deadlock_admission();
    loop {
      let active = self.active_blocking.load(Ordering::Acquire);
      if active >= self.max_blocking {
        return None;
      }
      let mut queue = self.blocking_queue.lock_unpoisoned();
      if queue.closed || self.stop.is_stopping() || queue.is_empty() {
        return None;
      }
      if self
        .active_blocking
        .compare_exchange_weak(active, active + 1, Ordering::AcqRel, Ordering::Relaxed)
        .is_ok()
      {
        let blocking = queue
          .pop_front()
          .expect("a non-empty blocking queue must have a FIFO head");
        drop(queue);
        #[cfg(test)]
        run_multi_thread_work_claimed_test_hook();
        return Some((blocking, admission));
      }
    }
  }

  pub(super) fn begin_shutdown(&self) {
    let _generation = RuntimeGenerationGuard::enter(self.generation);
    // Publish stop before taking the blocking queue. The final deadlock verdict
    // holds stop publication while rechecking that queue, so queue -> stop
    // would invert its lock order. A concurrent taker either claims while stop
    // is still false or observes stop after this publication.
    self.stop.begin_shutdown();
    let queued = {
      let mut queue = self.blocking_queue.lock_unpoisoned();
      // The blocking FIFO mutex closes queue admission. `take_blocking` either
      // claimed a job before stop publication or observes stop/closure.
      queue.closed = true;
      queue.take_all()
    };
    // Captured values belong to user code and may panic in Drop. Retire each
    // rejected closure independently so one destructor cannot strand the
    // runtime in `Stopping` or prevent the remaining queued jobs from being
    // cancelled.
    for queued in queued {
      let _ = catch_unwind_contained(|| drop(queued));
    }
    self.shutdown_timers();
  }

  /// Non-blocking read of the predicate `wait_until_scheduler_idle` sleeps on.
  /// The timer join is deliberately excluded: it is a thread lifetime, not
  /// work a host can let finish by yielding.
  pub(super) fn scheduler_work_pending(&self) -> bool {
    self.active_drainers.load(Ordering::Acquire) != 0
  }

  pub(super) fn wait_until_scheduler_idle(&self) {
    self.timers.join();
    let mut idle = self.scheduler_idle_lock.lock_unpoisoned();
    // Register BEFORE the first predicate evaluation and stay registered for
    // the whole wait. `finish_draining` reads this count under the same mutex,
    // so any drainer that retires after this increment is published either
    // sees `> 0` and wakes us, or had already decremented `active_drainers`
    // before we read the predicate -- in which case we never sleep.
    *idle += 1;
    while self.active_drainers.load(Ordering::Acquire) != 0 {
      idle = self
        .scheduler_idle
        .wait(idle)
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    }
    *idle -= 1;
  }
}

/// Unwind backstop for `drain`: flushes the worker's LIFO slot on drop, so an
/// unwinding drain can never strand a runnable in the thread-local slot of a
/// thread that is about to return to rayon. After a normal exit the slot is
/// already empty and this is a no-op.
struct LifoSlotFlushGuard<'a>(&'a Arc<MultiThreadExecutor>);

impl Drop for LifoSlotFlushGuard<'_> {
  fn drop(&mut self) {
    self.0.flush_lifo_slot();
  }
}

/// Idle-linger state of one drain frame, created on its first idle episode: the
/// parker that queue wakes reach while the drainer lingers, plus its
/// generation-stop registration, so that `begin_shutdown` cuts a linger short
/// instead of `wait_until_scheduler_idle` waiting out the idle budget. The
/// registration ends when the drain frame exits.
struct DrainLinger {
  parker: Arc<DriverParker>,
  _stop_registration: GenerationStopGuard,
}

impl DrainLinger {
  fn new(executor: &MultiThreadExecutor) -> Self {
    let parker = Arc::new(DriverParker::default());
    let stop_registration = executor.stop.register(&parker);
    Self {
      parker,
      _stop_registration: stop_registration,
    }
  }
}
