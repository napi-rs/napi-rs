use super::*;

#[derive(Debug, Clone, Copy)]
pub struct RuntimeMetricsSnapshot {
  pub flavor: RuntimeFlavor,
  pub worker_threads: usize,
  pub max_blocking_tasks: usize,
  pub tasks_spawned: u64,
  pub tasks_completed: u64,
  pub tasks_panicked: u64,
  pub runnable_schedules: u64,
  pub runnable_polls: u64,
  pub queued_runnables: u64,
  pub max_queued_runnables: u64,
  pub active_runnables: u64,
  pub max_active_runnables: u64,
  pub blocking_tasks_started: u64,
  pub blocking_tasks_completed: u64,
  pub active_blocking_tasks: u64,
  pub max_active_blocking_tasks: u64,
}

#[derive(Default)]
pub(super) struct RuntimeMetrics {
  pub(super) tasks_spawned: AtomicU64,
  pub(super) tasks_completed: AtomicU64,
  pub(super) tasks_panicked: AtomicU64,
  pub(super) runnable_schedules: AtomicU64,
  pub(super) runnable_polls: AtomicU64,
  pub(super) queued_runnables: AtomicU64,
  pub(super) max_queued_runnables: AtomicU64,
  pub(super) active_runnables: AtomicU64,
  pub(super) max_active_runnables: AtomicU64,
  // Bumped at ENQUEUE time (before the queue push), the blocking-side twin of
  // `runnable_schedules`. Internal-only (not exported in the public snapshot):
  // it exists so the deadlock detector's progress fingerprint can observe a
  // blocking submission the moment it is made -- `blocking_tasks_started`
  // only advances once a worker RUNS the job, which may be arbitrarily later.
  pub(super) blocking_tasks_scheduled: AtomicU64,
  pub(super) blocking_tasks_started: AtomicU64,
  pub(super) blocking_tasks_completed: AtomicU64,
  pub(super) active_blocking_tasks: AtomicU64,
  pub(super) max_active_blocking_tasks: AtomicU64,
  // Seqlock generation around resets. The deadlock detector snapshots
  // resettable counters, so it must distinguish identical counter values from
  // different reset generations instead of mistaking that ABA for no progress.
  pub(super) reset_generation: AtomicU64,
  pub(super) reset_lock: Mutex<()>,
}

impl RuntimeMetrics {
  pub(super) fn runnable_scheduled(&self) {
    self.runnable_schedules.fetch_add(1, Ordering::Relaxed);
    let queued = self.queued_runnables.fetch_add(1, Ordering::Relaxed) + 1;
    #[cfg(test)]
    run_runtime_metrics_high_water_test_hook();
    self
      .max_queued_runnables
      .fetch_max(queued, Ordering::Relaxed);
  }

  pub(super) fn runnable_started(&self) -> ActiveRunnableGuard<'_> {
    self.queued_runnables.fetch_sub(1, Ordering::Relaxed);
    self.runnable_polls.fetch_add(1, Ordering::Relaxed);
    let active = self.active_runnables.fetch_add(1, Ordering::Relaxed) + 1;
    #[cfg(test)]
    run_runtime_metrics_high_water_test_hook();
    self
      .max_active_runnables
      .fetch_max(active, Ordering::Relaxed);
    ActiveRunnableGuard { metrics: self }
  }

  #[cfg(any(napi_runtime_os_threads, test))]
  pub(super) fn runnable_cancelled(&self) {
    self.queued_runnables.fetch_sub(1, Ordering::Relaxed);
  }

  /// Enqueue-time twin of [`Self::runnable_scheduled`] for blocking work:
  /// called BEFORE the blocking-queue push, so the deadlock detector's
  /// fingerprint sees a submission even when no worker has started the job.
  pub(super) fn blocking_scheduled(&self) {
    self
      .blocking_tasks_scheduled
      .fetch_add(1, Ordering::Relaxed);
  }

  pub(super) fn blocking_started(self: &Arc<Self>, count_active_lane: bool) -> BlockingTaskGuard {
    self.blocking_tasks_started.fetch_add(1, Ordering::Relaxed);
    if count_active_lane {
      let active = self.active_blocking_tasks.fetch_add(1, Ordering::Relaxed) + 1;
      #[cfg(test)]
      run_runtime_metrics_high_water_test_hook();
      self
        .max_active_blocking_tasks
        .fetch_max(active, Ordering::Relaxed);
    }
    BlockingTaskGuard {
      metrics: Arc::clone(self),
      count_active_lane,
    }
  }

  pub(super) fn snapshot(&self, options: &RuntimeOptions) -> RuntimeMetricsSnapshot {
    let queued_runnables = self.queued_runnables.load(Ordering::Relaxed);
    let active_runnables = self.active_runnables.load(Ordering::Relaxed);
    let active_blocking_tasks = self.active_blocking_tasks.load(Ordering::Relaxed);
    RuntimeMetricsSnapshot {
      flavor: options.flavor,
      worker_threads: options.worker_threads,
      max_blocking_tasks: options.max_blocking_tasks,
      tasks_spawned: self.tasks_spawned.load(Ordering::Relaxed),
      tasks_completed: self.tasks_completed.load(Ordering::Relaxed),
      tasks_panicked: self.tasks_panicked.load(Ordering::Relaxed),
      runnable_schedules: self.runnable_schedules.load(Ordering::Relaxed),
      runnable_polls: self.runnable_polls.load(Ordering::Relaxed),
      queued_runnables,
      max_queued_runnables: self
        .max_queued_runnables
        .load(Ordering::Relaxed)
        .max(queued_runnables),
      active_runnables,
      max_active_runnables: self
        .max_active_runnables
        .load(Ordering::Relaxed)
        .max(active_runnables),
      blocking_tasks_started: self.blocking_tasks_started.load(Ordering::Relaxed),
      blocking_tasks_completed: self.blocking_tasks_completed.load(Ordering::Relaxed),
      active_blocking_tasks,
      max_active_blocking_tasks: self
        .max_active_blocking_tasks
        .load(Ordering::Relaxed)
        .max(active_blocking_tasks),
    }
  }

  /// Coarse liveness fingerprint for deadline-based deadlock detection (wake
  /// -path §8.5): any of these counters advancing between two reads means the
  /// runtime did SOMETHING (scheduled or polled a runnable, completed a task,
  /// scheduled, started or finished a blocking job), so a parked driver
  /// observing an advance re-arms its deadline instead of firing. Both ENQUEUE
  /// counters (`runnable_schedules`, `blocking_tasks_scheduled`) are included
  /// so a submission is progress the moment it is made -- not only once a
  /// worker gets to run it.
  pub(super) fn progress_fingerprint(&self) -> ProgressFingerprint {
    loop {
      let reset_generation = self.reset_generation.load(Ordering::SeqCst);
      if !reset_generation.is_multiple_of(2) {
        std::hint::spin_loop();
        continue;
      }
      let fingerprint = ProgressFingerprint {
        reset_generation,
        runnable_schedules: self.runnable_schedules.load(Ordering::Relaxed),
        runnable_polls: self.runnable_polls.load(Ordering::Relaxed),
        tasks_completed: self.tasks_completed.load(Ordering::Relaxed),
        blocking_tasks_scheduled: self.blocking_tasks_scheduled.load(Ordering::Relaxed),
        blocking_tasks_started: self.blocking_tasks_started.load(Ordering::Relaxed),
        blocking_tasks_completed: self.blocking_tasks_completed.load(Ordering::Relaxed),
      };
      if self.reset_generation.load(Ordering::SeqCst) == reset_generation {
        return fingerprint;
      }
    }
  }

  pub(super) fn reset(&self) {
    let reset_guard = self
      .reset_lock
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    // Event counters are safe to reset independently. Live gauges are not:
    // queued/active guards may still hold a future decrement, and zeroing a
    // gauge underneath them wraps the unsigned counter on completion.
    //
    // High-water gauges remain lifetime values. Resetting them concurrently
    // with fetch_max would either lose a real peak or require synchronization
    // on every hot-path metric update.
    let reset_generation = self.reset_generation.load(Ordering::SeqCst);
    let Some(resetting_generation) = reset_generation.checked_add(1) else {
      drop(reset_guard);
      panic!("runtime metrics reset generation space exhausted");
    };
    let Some(settled_generation) = resetting_generation.checked_add(1) else {
      drop(reset_guard);
      panic!("runtime metrics reset generation space exhausted");
    };
    self
      .reset_generation
      .store(resetting_generation, Ordering::SeqCst);
    self.tasks_spawned.store(0, Ordering::Relaxed);
    self.tasks_completed.store(0, Ordering::Relaxed);
    self.tasks_panicked.store(0, Ordering::Relaxed);
    self.runnable_schedules.store(0, Ordering::Relaxed);
    self.runnable_polls.store(0, Ordering::Relaxed);
    self.blocking_tasks_scheduled.store(0, Ordering::Relaxed);
    self.blocking_tasks_started.store(0, Ordering::Relaxed);
    self.blocking_tasks_completed.store(0, Ordering::Relaxed);
    self
      .reset_generation
      .store(settled_generation, Ordering::SeqCst);
  }
}

/// See [`RuntimeMetrics::progress_fingerprint`].
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct ProgressFingerprint {
  reset_generation: u64,
  runnable_schedules: u64,
  runnable_polls: u64,
  tasks_completed: u64,
  blocking_tasks_scheduled: u64,
  blocking_tasks_started: u64,
  blocking_tasks_completed: u64,
}

pub(super) struct ActiveRunnableGuard<'a> {
  metrics: &'a RuntimeMetrics,
}

impl Drop for ActiveRunnableGuard<'_> {
  fn drop(&mut self) {
    self
      .metrics
      .active_runnables
      .fetch_sub(1, Ordering::Relaxed);
  }
}

pub(super) struct BlockingTaskGuard {
  metrics: Arc<RuntimeMetrics>,
  count_active_lane: bool,
}

impl Drop for BlockingTaskGuard {
  fn drop(&mut self) {
    if self.count_active_lane {
      self
        .metrics
        .active_blocking_tasks
        .fetch_sub(1, Ordering::Relaxed);
    }
    self
      .metrics
      .blocking_tasks_completed
      .fetch_add(1, Ordering::Relaxed);
  }
}
