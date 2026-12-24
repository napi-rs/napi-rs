use super::*;

#[cfg(napi_runtime_os_threads)]
#[test]
fn concurrent_runtime_metrics_reset_preserves_live_and_high_water_gauges() {
  use std::sync::mpsc;

  let metrics = Arc::new(RuntimeMetrics::default());
  metrics.tasks_spawned.store(1, Ordering::Relaxed);
  metrics.tasks_completed.store(2, Ordering::Relaxed);
  metrics.tasks_panicked.store(3, Ordering::Relaxed);
  metrics.runnable_schedules.store(4, Ordering::Relaxed);
  metrics.runnable_polls.store(5, Ordering::Relaxed);
  metrics
    .blocking_tasks_scheduled
    .store(14, Ordering::Relaxed);
  metrics.blocking_tasks_started.store(10, Ordering::Relaxed);
  metrics
    .blocking_tasks_completed
    .store(11, Ordering::Relaxed);
  metrics.runnable_scheduled();
  let (guards_live_tx, guards_live_rx) = mpsc::channel();
  let (release_tx, release_rx) = mpsc::channel();
  let guard_metrics = Arc::clone(&metrics);
  let guard_thread = std::thread::spawn(move || {
    let runnable_guard = guard_metrics.runnable_started();
    let blocking_guard = guard_metrics.blocking_started(true);
    guards_live_tx.send(()).unwrap();
    release_rx.recv().unwrap();
    drop(runnable_guard);
    drop(blocking_guard);
  });
  guards_live_rx.recv().unwrap();
  let fingerprint_before_reset = metrics.progress_fingerprint();

  metrics.reset();

  assert!(
    metrics.progress_fingerprint() != fingerprint_before_reset,
    "a reset must advance the deadlock detector generation even if counters later repeat"
  );
  assert_eq!(
    metrics.tasks_spawned.load(Ordering::Relaxed),
    0,
    "tasks_spawned"
  );
  assert_eq!(
    metrics.tasks_completed.load(Ordering::Relaxed),
    0,
    "tasks_completed"
  );
  assert_eq!(
    metrics.tasks_panicked.load(Ordering::Relaxed),
    0,
    "tasks_panicked"
  );
  assert_eq!(
    metrics.runnable_schedules.load(Ordering::Relaxed),
    0,
    "runnable_schedules"
  );
  assert_eq!(
    metrics.runnable_polls.load(Ordering::Relaxed),
    0,
    "runnable_polls"
  );
  assert_eq!(metrics.queued_runnables.load(Ordering::Relaxed), 0);
  assert_eq!(metrics.max_queued_runnables.load(Ordering::Relaxed), 1);
  assert_eq!(metrics.active_runnables.load(Ordering::Relaxed), 1);
  assert_eq!(metrics.max_active_runnables.load(Ordering::Relaxed), 1);
  assert_eq!(
    metrics.blocking_tasks_scheduled.load(Ordering::Relaxed),
    0,
    "blocking_tasks_scheduled"
  );
  assert_eq!(
    metrics.blocking_tasks_started.load(Ordering::Relaxed),
    0,
    "blocking_tasks_started"
  );
  assert_eq!(
    metrics.blocking_tasks_completed.load(Ordering::Relaxed),
    0,
    "blocking_tasks_completed"
  );
  assert_eq!(metrics.active_blocking_tasks.load(Ordering::Relaxed), 1);
  assert_eq!(metrics.max_active_blocking_tasks.load(Ordering::Relaxed), 1);

  release_tx.send(()).unwrap();
  guard_thread.join().unwrap();
  assert_eq!(metrics.active_runnables.load(Ordering::Relaxed), 0);
  assert_eq!(
    metrics.active_blocking_tasks.load(Ordering::Relaxed),
    0,
    "a live blocking guard completed after reset without unsigned underflow"
  );
  assert_eq!(metrics.blocking_tasks_completed.load(Ordering::Relaxed), 1);
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn runtime_metrics_snapshot_clamps_high_water_marks_to_loaded_live_gauges() {
  use std::sync::mpsc;

  fn pause_next_high_water_update(entered: mpsc::Sender<()>, release: mpsc::Receiver<()>) {
    RUNTIME_METRICS_HIGH_WATER_TEST_HOOK.with(|slot| {
      *slot.borrow_mut() = Some(Box::new(move || {
        entered.send(()).unwrap();
        release.recv().unwrap();
      }));
    });
  }

  let options = RuntimeOptions {
    flavor: RuntimeFlavor::CurrentThread,
    worker_threads: 1,
    max_blocking_tasks: 1,
    thread_name_prefix: "metrics-snapshot".to_string(),
    park_deadline: None,
    drain_linger: DEFAULT_DRAIN_LINGER,
  };

  let queued_metrics = Arc::new(RuntimeMetrics::default());
  let (queued_entered_tx, queued_entered_rx) = mpsc::channel();
  let (queued_release_tx, queued_release_rx) = mpsc::channel();
  let queued_writer_metrics = Arc::clone(&queued_metrics);
  let queued_writer = std::thread::spawn(move || {
    pause_next_high_water_update(queued_entered_tx, queued_release_rx);
    queued_writer_metrics.runnable_scheduled();
  });
  queued_entered_rx.recv().unwrap();
  assert_eq!(
    queued_metrics.max_queued_runnables.load(Ordering::Relaxed),
    0
  );
  let snapshot = queued_metrics.snapshot(&options);
  assert_eq!(snapshot.queued_runnables, 1);
  assert_eq!(snapshot.max_queued_runnables, 1);
  queued_release_tx.send(()).unwrap();
  queued_writer.join().unwrap();
  queued_metrics.runnable_cancelled();

  let active_metrics = Arc::new(RuntimeMetrics::default());
  active_metrics.queued_runnables.store(1, Ordering::Relaxed);
  let (active_entered_tx, active_entered_rx) = mpsc::channel();
  let (active_release_tx, active_release_rx) = mpsc::channel();
  let active_writer_metrics = Arc::clone(&active_metrics);
  let active_writer = std::thread::spawn(move || {
    pause_next_high_water_update(active_entered_tx, active_release_rx);
    let _active = active_writer_metrics.runnable_started();
  });
  active_entered_rx.recv().unwrap();
  assert_eq!(
    active_metrics.max_active_runnables.load(Ordering::Relaxed),
    0
  );
  let snapshot = active_metrics.snapshot(&options);
  assert_eq!(snapshot.active_runnables, 1);
  assert_eq!(snapshot.max_active_runnables, 1);
  active_release_tx.send(()).unwrap();
  active_writer.join().unwrap();

  let blocking_metrics = Arc::new(RuntimeMetrics::default());
  let (blocking_entered_tx, blocking_entered_rx) = mpsc::channel();
  let (blocking_release_tx, blocking_release_rx) = mpsc::channel();
  let blocking_writer_metrics = Arc::clone(&blocking_metrics);
  let blocking_writer = std::thread::spawn(move || {
    pause_next_high_water_update(blocking_entered_tx, blocking_release_rx);
    let _active = blocking_writer_metrics.blocking_started(true);
  });
  blocking_entered_rx.recv().unwrap();
  assert_eq!(
    blocking_metrics
      .max_active_blocking_tasks
      .load(Ordering::Relaxed),
    0
  );
  let snapshot = blocking_metrics.snapshot(&options);
  assert_eq!(snapshot.active_blocking_tasks, 1);
  assert_eq!(snapshot.max_active_blocking_tasks, 1);
  blocking_release_tx.send(()).unwrap();
  blocking_writer.join().unwrap();
}

#[cfg(panic = "unwind")]
#[test]
fn runtime_metrics_reset_fails_before_generation_wraparound() {
  let metrics = RuntimeMetrics::default();
  metrics
    .reset_generation
    .store(u64::MAX - 1, Ordering::SeqCst);
  metrics.tasks_spawned.store(7, Ordering::Relaxed);

  let exhausted = catch_unwind(AssertUnwindSafe(|| metrics.reset()));
  assert!(exhausted.is_err());
  assert!(!metrics.reset_lock.is_poisoned());
  assert_eq!(
    metrics.reset_generation.load(Ordering::SeqCst),
    u64::MAX - 1
  );
  assert_eq!(metrics.tasks_spawned.load(Ordering::Relaxed), 7);
}
