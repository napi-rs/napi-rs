use super::*;

// ---- Timer facility: heap driver + timekeeper (MT), host delegation (CT) --
// The tests cover both deadlock-detection interactions. All tests build
// executors LOCALLY (never the global RUNTIME or the process-global host
// driver) and run hang-prone workloads on a child thread bounded by
// `recv_timeout`, so a regression fails loudly instead of wedging the suite.

#[cfg(napi_runtime_os_threads)]
#[test]
fn multi_thread_timer_registration_holds_deadlock_admission_until_heap_publication() {
  use std::sync::mpsc;

  let executor = multi_thread_executor(
    1,
    Some(Duration::from_secs(1)),
    "timer-registration-admission",
  );
  let (entered_tx, entered_rx) = mpsc::channel();
  let (release_tx, release_rx) = mpsc::channel();
  let registration_executor = Arc::clone(&executor);
  let registration = std::thread::spawn(move || {
    TIMER_REGISTRATION_ADMISSION_TEST_HOOK.with(|slot| {
      *slot.borrow_mut() = Some(Box::new(move || {
        entered_tx.send(()).unwrap();
        release_rx.recv().unwrap();
      }));
    });
    registration_executor.register_timer(
      1,
      Instant::now() + Duration::from_secs(60),
      futures::task::noop_waker(),
      &Arc::new(AtomicBool::new(false)),
    );
  });

  entered_rx
    .recv_timeout(Duration::from_secs(2))
    .expect("timer registration must pause after entering verdict admission");
  let verdict = executor.try_begin_deadlock_verdict();
  let admission_blocked_verdict = verdict.is_none();
  drop(verdict);
  release_tx.send(()).unwrap();
  registration.join().unwrap();

  assert!(
    admission_blocked_verdict,
    "a timer registration must remain announced until its heap entry is visible"
  );
  assert!(
    executor.next_timer_deadline().is_some(),
    "the admitted registration must publish its timer after release"
  );
  executor.begin_shutdown();
  executor.wait_until_scheduler_idle();
}

#[cfg(napi_runtime_os_threads)]
#[derive(Clone, Copy, Debug)]
enum TimerFireAdmissionPath {
  Timekeeper,
  Cooperative,
  Shutdown,
}

#[cfg(napi_runtime_os_threads)]
struct ScheduleAfterTimerWakeRelease {
  executor: Arc<MultiThreadExecutor>,
  runnable: Mutex<Option<Runnable>>,
  entered: std::sync::mpsc::Sender<()>,
  release: Mutex<std::sync::mpsc::Receiver<()>>,
  scheduled: std::sync::mpsc::Sender<()>,
}

#[cfg(napi_runtime_os_threads)]
impl ScheduleAfterTimerWakeRelease {
  fn publish(&self) {
    self.entered.send(()).unwrap();
    self
      .release
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner)
      .recv()
      .unwrap();
    let runnable = self
      .runnable
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner)
      .take();
    if let Some(runnable) = runnable {
      self.executor.schedule(runnable);
    }
    self.scheduled.send(()).unwrap();
  }
}

#[cfg(napi_runtime_os_threads)]
impl std::task::Wake for ScheduleAfterTimerWakeRelease {
  fn wake(self: Arc<Self>) {
    self.publish();
  }

  fn wake_by_ref(self: &Arc<Self>) {
    self.publish();
  }
}

#[cfg(napi_runtime_os_threads)]
fn insert_timer_for_fire_admission_test(
  executor: &MultiThreadExecutor,
  id: TimerId,
  deadline: Instant,
  waker: Waker,
  fired: Arc<AtomicBool>,
) {
  let mut inner = executor
    .timers
    .inner
    .lock()
    .unwrap_or_else(std::sync::PoisonError::into_inner);
  inner.entries.insert(id, HeapTimerEntry { waker, fired });
  inner.queue.push(deadline, id);
}

#[cfg(napi_runtime_os_threads)]
fn assert_timer_fire_path_holds_deadlock_admission(path: TimerFireAdmissionPath) {
  use std::sync::mpsc;

  let executor = multi_thread_executor(1, Some(Duration::from_secs(1)), "timer-fire-admission");
  let (runnable, task) = async_task::spawn(async {}, |_| {});
  task.detach();
  let (entered_tx, entered_rx) = mpsc::channel();
  let (release_tx, release_rx) = mpsc::channel();
  let (scheduled_tx, scheduled_rx) = mpsc::channel();
  let fired = Arc::new(AtomicBool::new(false));
  let waker = Waker::from(Arc::new(ScheduleAfterTimerWakeRelease {
    executor: Arc::clone(&executor),
    runnable: Mutex::new(Some(runnable)),
    entered: entered_tx,
    release: Mutex::new(release_rx),
    scheduled: scheduled_tx,
  }));

  let fire_thread = match path {
    TimerFireAdmissionPath::Timekeeper => {
      executor.register_timer(1, Instant::now() + Duration::from_millis(20), waker, &fired);
      None
    }
    TimerFireAdmissionPath::Cooperative => {
      insert_timer_for_fire_admission_test(&executor, 1, Instant::now(), waker, Arc::clone(&fired));
      let fire_executor = Arc::clone(&executor);
      Some(std::thread::spawn(move || fire_executor.fire_due_timers()))
    }
    TimerFireAdmissionPath::Shutdown => {
      insert_timer_for_fire_admission_test(
        &executor,
        1,
        Instant::now() + Duration::from_secs(60),
        waker,
        Arc::clone(&fired),
      );
      let fire_executor = Arc::clone(&executor);
      Some(std::thread::spawn(move || fire_executor.shutdown_timers()))
    }
  };

  // Hang detector on a guaranteed event that needs a freshly spawned
  // thread (timekeeper / fire thread) to get CPU -- generous for starved
  // CI runners.
  entered_rx
    .recv_timeout(Duration::from_secs(10))
    .unwrap_or_else(|error| panic!("{path:?} timer waker was not invoked: {error}"));
  assert!(
    executor.next_timer_deadline().is_none(),
    "{path:?} must exercise the remove-before-wake window"
  );
  assert!(
    executor.deadlock_state.admissions.load(Ordering::SeqCst) != 0,
    "{path:?} must retain admission while its waker is publishing"
  );
  let verdict = executor.try_begin_deadlock_verdict();
  let admission_blocked_verdict = verdict.is_none();
  drop(verdict);

  release_tx.send(()).unwrap();
  scheduled_rx
    .recv_timeout(Duration::from_secs(10))
    .unwrap_or_else(|error| panic!("{path:?} timer wake did not publish its runnable: {error}"));
  if let Some(fire_thread) = fire_thread {
    fire_thread.join().unwrap();
  }
  assert!(
    admission_blocked_verdict,
    "{path:?} allowed a final verdict while the timer was invisible and its wake unpublished"
  );

  executor.begin_shutdown();
  executor.wait_until_scheduler_idle();
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn multi_thread_timer_fire_paths_hold_deadlock_admission_through_wake_publication() {
  for path in [
    TimerFireAdmissionPath::Timekeeper,
    TimerFireAdmissionPath::Cooperative,
    TimerFireAdmissionPath::Shutdown,
  ] {
    assert_timer_fire_path_holds_deadlock_admission(path);
  }
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn multi_thread_sleep_fires_from_foreign_block_on() {
  // The napi-caller shape: a NON-pool thread parks in
  // `futures::executor::block_on` awaiting a sleep. Nothing else runs on
  // the executor, so ONLY the dedicated timekeeper can fire the timer --
  // this is the timekeeper's existence test.
  use std::sync::mpsc;

  let (done_tx, done_rx) = mpsc::channel();
  let runner = std::thread::spawn(move || {
    let executor = multi_thread_executor(2, None, "timer-foreign");
    let started = Instant::now();
    let mut future = std::pin::pin!(async {
      heap_sleep(&executor, Instant::now() + Duration::from_millis(80)).await;
    });
    executor.block_on(future.as_mut());
    assert!(
      started.elapsed() >= Duration::from_millis(80),
      "the sleep must not resolve before its deadline"
    );
    let _ = done_tx.send(());
  });

  match done_rx.recv_timeout(Duration::from_secs(10)) {
    Ok(()) => runner.join().unwrap(),
    Err(error) => {
      panic!("a sleep awaited from a foreign block_on never fired ({error}): no timekeeper")
    }
  }
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn pending_timer_does_not_reduce_single_worker_scheduler_capacity() {
  // A long timer waits on the dedicated timer thread, leaving the sole
  // low-level test worker available for ordinary scheduler work.
  use std::sync::mpsc;

  let (done_tx, done_rx) = mpsc::channel();
  let runner = std::thread::spawn(move || {
    let executor = multi_thread_executor(1, None, "timer-drainer");

    // Arm a long timer through a real spawned task so the sole worker
    // returns to rayon afterwards (the watch-idle Debouncing shape).
    let sleep_exec = Arc::clone(&executor);
    let sleep_done = Arc::new(AtomicBool::new(false));
    let sleep_flag = Arc::clone(&sleep_done);
    let sched = Arc::clone(&executor);
    let (sleep_runnable, sleep_task) = async_task::spawn(
      async move {
        heap_sleep(&sleep_exec, Instant::now() + Duration::from_secs(60)).await;
        sleep_flag.store(true, Ordering::SeqCst);
      },
      move |r| sched.schedule(r),
    );
    executor.schedule(sleep_runnable);
    wait_until("the timekeeper parked on the 60s deadline", || {
      executor
        .timers
        .inner
        .lock()
        .unwrap()
        .timekeeper_parker
        .is_some()
    });

    // Queued work must run NOW, not in 60s.
    let counter = Arc::new(AtomicUsize::new(0));
    let mut tasks = Vec::new();
    for _ in 0..32 {
      let counter = Arc::clone(&counter);
      let sched = Arc::clone(&executor);
      let (runnable, task) = async_task::spawn(
        async move {
          counter.fetch_add(1, Ordering::SeqCst);
        },
        move |r| sched.schedule(r),
      );
      executor.schedule(runnable);
      tasks.push(task);
    }
    for task in tasks {
      futures::executor::block_on(task);
    }
    assert_eq!(counter.load(Ordering::SeqCst), 32);
    assert!(
      !sleep_done.load(Ordering::SeqCst),
      "the 60s timer must still be pending: the work ran DURING the timer wait"
    );
    // Cancel the long sleep so the executor tears down promptly.
    executor.shutdown_timers();
    futures::executor::block_on(sleep_task);
    let _ = done_tx.send(());
  });

  match done_rx.recv_timeout(Duration::from_secs(15)) {
    Ok(()) => runner.join().unwrap(),
    Err(error) => {
      panic!("queued work lost the only Rayon worker while a timer was pending ({error})")
    }
  }
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn multi_thread_timekeeper_starts_only_after_a_timer_is_polled() {
  let executor = multi_thread_executor(2, None, "timer-lazy-start");
  assert!(
    executor.timers.thread.lock().unwrap().is_none(),
    "constructing a runtime without timers must not create an extra OS thread"
  );

  let mut sleep = heap_sleep(&executor, Instant::now() + Duration::from_secs(60));
  assert!(
    executor.timers.thread.lock().unwrap().is_none(),
    "an unpolled sleep has not registered a deadline"
  );
  let waker = futures::task::noop_waker();
  let mut cx = Context::from_waker(&waker);
  assert!(Pin::new(&mut sleep).poll(&mut cx).is_pending());
  assert!(
    executor.timers.thread.lock().unwrap().is_some(),
    "the first timer registration must start the dedicated service"
  );
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn closed_timer_heap_does_not_wait_for_the_thread_handle_mutex() {
  use std::sync::mpsc;

  let executor = multi_thread_executor(1, None, "timer-closed-start");
  executor.shutdown_timers();
  let handle_guard = executor.timers.thread.lock().unwrap();
  let ensure_executor = Arc::clone(&executor);
  let (completed_tx, completed_rx) = mpsc::channel();
  let ensure = std::thread::spawn(move || {
    ensure_executor.timers.ensure_started().unwrap();
    completed_tx.send(()).unwrap();
  });

  // Hang detector on a freshly spawned thread getting CPU -- generous for
  // starved CI runners (a real regression blocks forever on the held lock).
  completed_rx
    .recv_timeout(Duration::from_secs(10))
    .expect("ensure_started consulted or joined the timer handle before observing the closed heap");
  drop(handle_guard);
  ensure.join().unwrap();
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn cancelling_non_earliest_timers_keeps_the_deadline_heap_bounded() {
  const TIMERS: u64 = 4096;

  let executor = multi_thread_executor(1, None, "timer-indexed-cancel");
  let base = Instant::now() + Duration::from_secs(3600);
  for id in 0..TIMERS {
    executor.register_timer(
      id,
      base + Duration::from_secs(id),
      futures::task::noop_waker(),
      &Arc::new(AtomicBool::new(false)),
    );
  }
  {
    let inner = executor.timers.inner.lock().unwrap();
    assert_eq!(inner.queue.len(), usize::try_from(TIMERS).unwrap());
    assert_eq!(inner.queue.len(), inner.entries.len());
  }

  // Preserve the earliest node while removing every later node. A lazy
  // BinaryHeap would retain all 4095 tombstones until that first deadline.
  for id in 1..TIMERS {
    executor.cancel_timer(id);
  }
  {
    let inner = executor.timers.inner.lock().unwrap();
    assert_eq!(inner.entries.len(), 1);
    assert_eq!(inner.queue.len(), 1);
    assert_eq!(inner.queue.peek().map(|(_, id)| id), Some(0));
  }

  executor.cancel_timer(0);
  {
    let inner = executor.timers.inner.lock().unwrap();
    assert!(inner.entries.is_empty());
    assert!(inner.queue.is_empty());
  }
  executor.shutdown_timers();
  executor.timers.join();
}

#[cfg(all(napi_runtime_os_threads, panic = "unwind"))]
#[test]
fn timer_registration_is_transactional_when_timekeeper_start_fails() {
  let executor = multi_thread_executor(2, None, "timer-start-failure");
  executor
    .timers
    .fail_next_start
    .store(true, Ordering::SeqCst);

  let wake_count = Arc::new(CountingWake(AtomicUsize::new(0)));
  let waker = Waker::from(Arc::clone(&wake_count));
  let baseline_waker_refs = Arc::strong_count(&wake_count);
  let mut cx = Context::from_waker(&waker);
  let mut sleep = heap_sleep(&executor, Instant::now() + Duration::from_secs(60));

  let failure = catch_unwind(AssertUnwindSafe(|| Pin::new(&mut sleep).poll(&mut cx)));
  assert!(
    failure.is_err(),
    "the injected timer-thread start failure must panic the poll"
  );
  {
    let inner = executor.timers.inner.lock().unwrap();
    assert!(
      inner.entries.is_empty(),
      "a failed start must not retain a timer entry"
    );
    assert!(
      inner.queue.is_empty(),
      "a failed start must not retain a stale heap node"
    );
    assert!(
      inner.timekeeper_parker.is_none(),
      "a failed start must not publish a timekeeper parker"
    );
  }
  assert!(
    executor.timers.thread.lock().unwrap().is_none(),
    "a failed start must not retain a thread handle"
  );
  assert_eq!(
    Arc::strong_count(&wake_count),
    baseline_waker_refs,
    "a failed start must release the cloned timer waker"
  );

  assert!(
    Pin::new(&mut sleep).poll(&mut cx).is_pending(),
    "the same Sleep must be safely retryable after a transient start failure"
  );
  {
    let inner = executor.timers.inner.lock().unwrap();
    assert_eq!(
      inner.entries.len(),
      1,
      "the retry must publish exactly one timer entry"
    );
    assert_eq!(
      inner.queue.len(),
      1,
      "the retry must publish exactly one heap node"
    );
  }
  assert!(
    executor.timers.thread.lock().unwrap().is_some(),
    "the retry must start the dedicated timekeeper"
  );

  drop(sleep);
  assert!(
    executor.timers.inner.lock().unwrap().entries.is_empty(),
    "dropping the retried Sleep must cancel its registration"
  );
  executor.shutdown_timers();
  executor.wait_until_scheduler_idle();
  assert!(
    executor.timers.thread.lock().unwrap().is_none(),
    "shutdown after a recovered start failure must join the timekeeper"
  );
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn pending_timer_preserves_every_configured_rayon_worker() {
  use std::sync::mpsc;

  let executor = multi_thread_executor(2, None, "timer-rayon-capacity");
  let waker = futures::task::noop_waker();
  let mut cx = Context::from_waker(&waker);
  let mut sleep = heap_sleep(&executor, Instant::now() + Duration::from_secs(60));
  assert!(Pin::new(&mut sleep).poll(&mut cx).is_pending());
  wait_until("the dedicated timer thread to park", || {
    executor
      .timers
      .inner
      .lock()
      .unwrap()
      .timekeeper_parker
      .is_some()
  });

  let released = Arc::new((Mutex::new(false), Condvar::new()));
  let (started_tx, started_rx) = mpsc::channel();
  let (completed_tx, completed_rx) = mpsc::channel();
  for _ in 0..2 {
    let released = Arc::clone(&released);
    let started_tx = started_tx.clone();
    let completed_tx = completed_tx.clone();
    executor.pool.spawn(move || {
      started_tx.send(()).unwrap();
      let (lock, changed) = &*released;
      let mut released = lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
      while !*released {
        released = changed
          .wait(released)
          .unwrap_or_else(std::sync::PoisonError::into_inner);
      }
      completed_tx.send(()).unwrap();
    });
  }
  drop(started_tx);
  drop(completed_tx);

  let first = started_rx.recv_timeout(Duration::from_secs(2));
  let second = started_rx.recv_timeout(Duration::from_secs(2));
  {
    let (lock, changed) = &*released;
    *lock
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner) = true;
    changed.notify_all();
  }
  drop(sleep);
  for _ in 0..2 {
    completed_rx.recv_timeout(Duration::from_secs(2)).unwrap();
  }

  assert!(
    first.is_ok(),
    "the first configured Rayon worker did not start"
  );
  assert!(
    second.is_ok(),
    "a pending timer consumed one of the two configured Rayon workers"
  );
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn timekeeper_never_enters_a_blocking_closure() {
  use std::{
    sync::{Barrier, mpsc},
    time::Duration,
  };

  let executor = multi_thread_executor(1, None, "timer-blocking-isolation");
  let wake_count = Arc::new(CountingWake(AtomicUsize::new(0)));
  let waker = Waker::from(Arc::clone(&wake_count));
  let mut cx = Context::from_waker(&waker);
  let mut sleep = heap_sleep(&executor, Instant::now() + Duration::from_millis(100));
  assert!(Pin::new(&mut sleep).poll(&mut cx).is_pending());
  wait_until(
    "the timekeeper parked before blocking work was submitted",
    || {
      executor
        .timers
        .inner
        .lock()
        .unwrap()
        .timekeeper_parker
        .is_some()
    },
  );

  let release = Arc::new(Barrier::new(2));
  let blocker_release = Arc::clone(&release);
  let (started_tx, started_rx) = mpsc::sync_channel(1);
  let blocking = executor.schedule_blocking(move || {
    started_tx.send(()).unwrap();
    blocker_release.wait();
  });
  // Hang detector (the closure start needs a worker to get CPU) --
  // generous for starved CI runners.
  started_rx.recv_timeout(Duration::from_secs(10)).unwrap();

  wait_until(
    "the timer waker to fire while the Rayon worker is blocked",
    || wake_count.0.load(Ordering::SeqCst) != 0,
  );
  release.wait();
  futures::executor::block_on(blocking).unwrap();
  assert!(Pin::new(&mut sleep).poll(&mut cx).is_ready());
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn nested_block_on_services_timer_wake_while_other_worker_is_blocked() {
  use std::sync::mpsc;

  struct PendingEntered(Option<mpsc::Sender<()>>);

  impl Future for PendingEntered {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<()> {
      if let Some(entered) = self.0.take() {
        entered.send(()).unwrap();
      }
      Poll::Pending
    }
  }

  let options = RuntimeOptions {
    flavor: RuntimeFlavor::MultiThread,
    worker_threads: 2,
    max_blocking_tasks: 1,
    thread_name_prefix: "nested-timer-wake".to_string(),
    park_deadline: None,
    drain_linger: DEFAULT_DRAIN_LINGER,
  };
  let executor =
    Arc::new(MultiThreadExecutor::new(&options, Arc::new(RuntimeMetrics::default())).unwrap());

  let timer_exec = Arc::clone(&executor);
  let (timer_tx, timer_rx) = mpsc::channel();
  let timer_scheduler = Arc::clone(&executor);
  let (timer_runnable, timer_task) = async_task::spawn(
    async move {
      heap_sleep(&timer_exec, Instant::now() + Duration::from_millis(150)).await;
      timer_tx.send(()).unwrap();
    },
    move |runnable| timer_scheduler.schedule(runnable),
  );
  executor.schedule(timer_runnable);
  wait_until(
    "the dedicated timekeeper parked before nested block_on",
    || {
      executor
        .timers
        .inner
        .lock()
        .unwrap()
        .timekeeper_parker
        .is_some()
    },
  );

  let (entered_tx, entered_rx) = mpsc::channel();
  let nested_exec = Arc::clone(&executor);
  let nested_scheduler = Arc::clone(&executor);
  let (nested_runnable, nested_task) = async_task::spawn(
    async move {
      let mut pending = Box::pin(PendingEntered(Some(entered_tx)));
      let outcome = nested_exec.block_on(pending.as_mut());
      drop(pending);
      assert_eq!(
        outcome,
        BlockOnOutcome::Stopped,
        "shutdown must stop the raw nested block_on driver"
      );
    },
    move |runnable| nested_scheduler.schedule(runnable),
  );
  executor.schedule(nested_runnable);
  entered_rx.recv_timeout(Duration::from_secs(2)).unwrap();

  let (blocking_started_tx, blocking_started_rx) = mpsc::channel();
  let (release_tx, release_rx) = mpsc::channel();
  let blocking = executor.schedule_blocking(move || {
    blocking_started_tx.send(()).unwrap();
    release_rx.recv().unwrap();
  });
  blocking_started_rx
    .recv_timeout(Duration::from_secs(2))
    .expect("a general worker must service blocking work");
  timer_rx
    .recv_timeout(Duration::from_secs(2))
    .expect("the timer wake must reach the nested cooperative driver");

  release_tx.send(()).unwrap();
  futures::executor::block_on(blocking).unwrap();
  executor.begin_shutdown();
  assert_eq!(
    futures::executor::block_on(nested_task.fallible()),
    Some(())
  );
  futures::executor::block_on(timer_task);
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn multi_thread_rearming_to_earlier_deadline_rewakes_timekeeper() {
  // Task requirement: a NEW earliest deadline (heap peek changes) must
  // re-arm the already-parked timekeeper. The 60s sentinel timer parks the
  // timekeeper far in the future; the 60ms timer must still fire on time.
  use std::sync::mpsc;

  let (done_tx, done_rx) = mpsc::channel();
  let runner = std::thread::spawn(move || {
    let executor = multi_thread_executor(2, None, "timer-rearm");

    let long_exec = Arc::clone(&executor);
    let long_done = Arc::new(AtomicBool::new(false));
    let long_flag = Arc::clone(&long_done);
    let sched = Arc::clone(&executor);
    let (long_runnable, long_task) = async_task::spawn(
      async move {
        heap_sleep(&long_exec, Instant::now() + Duration::from_secs(60)).await;
        long_flag.store(true, Ordering::SeqCst);
      },
      move |r| sched.schedule(r),
    );
    executor.schedule(long_runnable);
    wait_until("the timekeeper parked on the 60s sentinel", || {
      executor
        .timers
        .inner
        .lock()
        .unwrap()
        .timekeeper_parker
        .is_some()
    });

    let started = Instant::now();
    let mut future = std::pin::pin!(async {
      heap_sleep(&executor, Instant::now() + Duration::from_millis(60)).await;
    });
    executor.block_on(future.as_mut());
    let elapsed = started.elapsed();
    assert!(
      elapsed >= Duration::from_millis(60),
      "fired before its deadline: {elapsed:?}"
    );
    assert!(
      !long_done.load(Ordering::SeqCst),
      "the 60s sentinel must still be pending: the short timer was fired by a re-armed \
       timekeeper, not by the sentinel expiring"
    );
    executor.shutdown_timers();
    futures::executor::block_on(long_task);
    let _ = done_tx.send(());
  });

  match done_rx.recv_timeout(Duration::from_secs(15)) {
    Ok(()) => runner.join().unwrap(),
    Err(error) => panic!(
      "a timer earlier than the parked timekeeper's deadline never fired ({error}): re-arm-to-earlier is broken"
    ),
  }
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn multi_thread_sleep_cancels_registration_on_drop() {
  // `tokio::select!` losing-arm semantics: dropping the Sleep must retire
  // its heap registration (no waker fired later, heap drains empty).
  let executor = multi_thread_executor(1, None, "timer-cancel");
  let wake_count = Arc::new(CountingWake(AtomicUsize::new(0)));
  let waker = Waker::from(Arc::clone(&wake_count));
  let mut cx = Context::from_waker(&waker);

  // The deadline's pre-poll budget is one statement; 250ms dwarfs it on a
  // starved runner (a past-due Sleep would resolve inline instead of
  // registering, failing the assert below for the wrong reason).
  let deadline = Instant::now() + Duration::from_millis(250);
  let mut sleep = heap_sleep(&executor, deadline);
  assert!(
    Pin::new(&mut sleep).poll(&mut cx).is_pending(),
    "must register, not resolve"
  );
  assert!(
    executor.next_timer_deadline().is_some(),
    "the registration must be in the heap"
  );
  drop(sleep);
  assert!(
    executor.next_timer_deadline().is_none(),
    "cancel-on-drop must retire the heap registration"
  );
  // Outlive the would-be deadline (event-exact, not a fixed sleep): the
  // cancelled timer must not wake. The negative assert is structural once
  // the heap is empty; waiting until the wall clock is genuinely past the
  // deadline keeps the ghost-fire probe honest.
  while Instant::now() < deadline + Duration::from_millis(25) {
    std::thread::sleep(Duration::from_millis(10));
  }
  executor.fire_due_timers();
  assert_eq!(
    wake_count.0.load(Ordering::SeqCst),
    0,
    "a dropped Sleep's waker must never fire"
  );
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn cancelling_last_timer_rearms_timekeeper_to_idle_immediately() {
  let executor = multi_thread_executor(2, None, "timer-cancel-retire");
  let waker = futures::task::noop_waker();
  let mut cx = Context::from_waker(&waker);
  let mut sleep = heap_sleep(&executor, Instant::now() + Duration::from_secs(60));

  assert!(Pin::new(&mut sleep).poll(&mut cx).is_pending());
  wait_until(
    "the timekeeper parked on the timer that will be cancelled",
    || {
      executor
        .timers
        .inner
        .lock()
        .unwrap()
        .timekeeper_parker
        .is_some()
    },
  );

  drop(sleep);
  wait_until(
    "the cancelled timer's timekeeper returned to its idle wait",
    || {
      executor.next_timer_deadline().is_none()
        && executor
          .timers
          .inner
          .lock()
          .unwrap()
          .timekeeper_parker
          .is_none()
    },
  );
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn timer_waker_replacement_drops_outside_heap_lock() {
  use std::sync::mpsc;

  struct DropOtherTimer(Mutex<Option<Sleep>>);

  #[expect(
    clippy::manual_noop_waker,
    reason = "the no-op wake type has a reentrant Drop used by this regression"
  )]
  impl std::task::Wake for DropOtherTimer {
    fn wake(self: Arc<Self>) {}
  }

  impl Drop for DropOtherTimer {
    fn drop(&mut self) {
      drop(self.0.lock().unwrap().take());
    }
  }

  let (done_tx, done_rx) = mpsc::channel();
  let runner = std::thread::spawn(move || {
    let executor = multi_thread_executor(1, None, "timer-waker-drop-lock");
    let deadline = Instant::now() + Duration::from_secs(120);
    let mut other = heap_sleep(&executor, deadline);
    let noop = futures::task::noop_waker();
    let mut noop_cx = Context::from_waker(&noop);
    assert!(Pin::new(&mut other).poll(&mut noop_cx).is_pending());

    let old = Waker::from(Arc::new(DropOtherTimer(Mutex::new(Some(other)))));
    let mut primary = heap_sleep(&executor, deadline);
    let mut old_cx = Context::from_waker(&old);
    assert!(Pin::new(&mut primary).poll(&mut old_cx).is_pending());
    drop(old);

    let replacement = futures::task::noop_waker();
    let mut replacement_cx = Context::from_waker(&replacement);
    assert!(
      Pin::new(&mut primary)
        .poll(&mut replacement_cx)
        .is_pending()
    );
    drop(primary);
    executor.shutdown_timers();
    done_tx.send(()).unwrap();
  });
  // Hang detector on a freshly spawned runner thread -- generous for
  // starved CI runners (a real regression deadlocks forever).
  done_rx
    .recv_timeout(Duration::from_secs(10))
    .expect("RawWaker destruction re-entered cancellation while the heap lock was held");
  runner.join().unwrap();
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn timer_thread_can_drop_the_final_executor_arc_from_a_waker() {
  use std::sync::mpsc;

  struct DropFinalExecutorOnWake {
    executor: Mutex<Option<Arc<MultiThreadExecutor>>>,
    completed: mpsc::Sender<()>,
  }

  impl std::task::Wake for DropFinalExecutorOnWake {
    fn wake(self: Arc<Self>) {
      let executor = self
        .executor
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .take()
        .expect("the timer waker must own the final executor reference");
      assert_eq!(
        ON_TIMER_THREAD.with(std::cell::Cell::get),
        Some(executor.id),
        "the dedicated timer thread must deliver the timer wake"
      );
      drop(executor);
      self
        .completed
        .send(())
        .expect("the test receiver must outlive the timer-thread callback");
    }
  }

  let executor = multi_thread_executor(1, None, "timer-final-arc");
  let (completed_tx, completed_rx) = mpsc::channel();
  // The deadline must not pass before this thread has dropped its Arc: a
  // timer that fires first (a starved runner, or a timekeeper that starts
  // late) leaves `timekeeper_parker` at None for good, and the wait below
  // could never succeed. Arm it far out and pull it in by hand once the
  // timekeeper is asleep on it.
  let mut sleep = heap_sleep(&executor, Instant::now() + Duration::from_secs(3600));
  {
    let waker = Waker::from(Arc::new(DropFinalExecutorOnWake {
      executor: Mutex::new(Some(Arc::clone(&executor))),
      completed: completed_tx,
    }));
    let mut cx = Context::from_waker(&waker);
    assert!(Pin::new(&mut sleep).poll(&mut cx).is_pending());
  }
  // SLEEPING, not just published: a registration permit left over from
  // `poll` would otherwise let the timekeeper loop once more and fire the
  // pulled-in deadline while this thread still holds an Arc.
  wait_until(
    "the timer thread parked before owning the final executor Arc",
    || {
      executor
        .timers
        .inner
        .lock()
        .unwrap()
        .timekeeper_parker
        .as_ref()
        .is_some_and(|parker| parker.state.load(Ordering::SeqCst) == PARKER_SLEEPING)
    },
  );
  let parker = {
    let mut inner = executor.timers.inner.lock().unwrap();
    let (_, id) = inner.queue.peek().expect("the sleep's timer must be armed");
    inner.queue.remove(id);
    inner.queue.push(Instant::now(), id);
    Arc::clone(inner.timekeeper_parker.as_ref().unwrap())
  };

  // `Sleep` retains only a Weak reference. Once this local Arc is gone, the
  // heap waker owns the final direct executor Arc and releases it from the
  // timer thread while `TimerHeap::drop` still owns that thread's handle.
  drop(executor);
  parker.unpark();
  // Hang detector: the fire needs only the unparked timer thread to run --
  // generous for starved CI runners.
  completed_rx
    .recv_timeout(Duration::from_secs(10))
    .expect("dropping the final executor Arc on the timer thread attempted to join itself");
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn multi_thread_shutdown_with_pending_timers_drain_fires() {
  // Shutdown invariant: `shutdown()` with armed timers must drain-fire the
  // pending wakers -- a `watcher.close()` awaiting a
  // debounce sleep must complete, not hang. Also pins fire-on-register for
  // a Sleep polled after shutdown.
  use std::sync::mpsc;

  let (done_tx, done_rx) = mpsc::channel();
  let runner = std::thread::spawn(move || {
    let controller = Arc::new(RuntimeController::new());
    // Default options: MultiThread on native.
    let backend = controller.backend();
    let RuntimeExecutor::MultiThread(executor) = &backend.executor else {
      panic!("default native backend must be MultiThread");
    };
    let executor = Arc::downgrade(executor);
    let mut late = heap_sleep(
      &executor
        .upgrade()
        .expect("the initial executor must be live"),
      Instant::now() + Duration::from_secs(120),
    );
    drop(backend);

    let (parked_tx, parked_rx) = mpsc::channel();
    let block_controller = Arc::clone(&controller);
    let block_exec = Weak::clone(&executor);
    let blocker = std::thread::spawn(move || {
      let mut future = std::pin::pin!(async {
        let executor = block_exec
          .upgrade()
          .expect("the runtime must remain live while blocking");
        let sleep = heap_sleep(&executor, Instant::now() + Duration::from_secs(120));
        drop(executor);
        parked_tx.send(()).unwrap();
        sleep.await;
      });
      block_controller.block_on(future.as_mut());
    });
    parked_rx.recv().unwrap();
    wait_until("the 120s sleep registered in the heap", || {
      executor
        .upgrade()
        .is_some_and(|executor| executor.next_timer_deadline().is_some())
    });

    // The acceptance surface: controller shutdown while a sleep is armed.
    controller
      .shutdown()
      .expect("runtime shutdown must succeed");
    blocker
      .join()
      .expect("the blocked sleep must be drain-fired by shutdown, not hang");

    // A Sleep polled AFTER shutdown resolves immediately instead of
    // registering with a dead heap.
    let waker = Waker::from(Arc::new(CountingWake(AtomicUsize::new(0))));
    let mut cx = Context::from_waker(&waker);
    assert!(
      Pin::new(&mut late).poll(&mut cx).is_ready(),
      "a Sleep polled after shutdown must fire early, never park a closing runtime"
    );
    let _ = done_tx.send(());
  });

  match done_rx.recv_timeout(Duration::from_secs(10)) {
    Ok(()) => runner.join().unwrap(),
    Err(error) => {
      panic!("shutdown with pending timers hung a blocked close ({error}): drain-fire missing")
    }
  }
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn multi_thread_pending_timer_longer_than_park_deadline_does_not_panic() {
  // Timer-wait/deadline invariant: the park deadline is armed
  // SHORTER than the next timer deadline. The cooperative driver awaiting
  // the sleep sits with ZERO
  // executor progress for several full deadline windows -- a timer wait is
  // a legitimate park (guaranteed wall-clock wake), so it must NOT be
  // declared a BlockOnDeadlock; the timer must still fire. worker_threads=1
  // also allows the parked driver to race the dedicated timekeeper and fire
  // the timer itself, pinning the cooperative timer-bounded park.
  use std::sync::mpsc;

  let (done_tx, done_rx) = mpsc::channel();
  let runner = std::thread::spawn(move || {
    let executor = multi_thread_executor(1, Some(Duration::from_millis(40)), "timer-vs-deadline");

    let task_exec = Arc::clone(&executor);
    let body = async move {
      let started = Instant::now();
      let mut inner = std::pin::pin!(async {
        heap_sleep(&task_exec, Instant::now() + Duration::from_millis(250)).await;
      });
      // Re-entrant block_on from the pool worker: the cooperative park.
      task_exec.block_on(inner.as_mut());
      assert!(started.elapsed() >= Duration::from_millis(250));
    };
    let sched = Arc::clone(&executor);
    let (runnable, task) = async_task::spawn(body, move |r| sched.schedule(r));
    executor.schedule(runnable);

    // A spurious BlockOnDeadlock panic would unwind the task body (swallowed
    // by run_runnable's catch_unwind), so the task would never complete and
    // the bounded harness below would report the failure.
    futures::executor::block_on(task);
    // Teardown inside the bounded window: this test was one of the silent
    // wedges on the Windows CI runners with every assertion already
    // passed. Its teardown includes `TimerHeap::drop`'s timekeeper JOIN
    // (a timer was polled, so the timekeeper thread is live) -- exactly
    // the kind of phase that must fail loudly rather than hang.
    drop(executor);
    let _ = done_tx.send(());
  });

  match done_rx.recv_timeout(Duration::from_secs(10)) {
    Ok(()) => join_within(
      "the timer-vs-deadline runner exits after executor (and timekeeper) teardown",
      runner,
      Duration::from_secs(30),
    ),
    Err(error) => {
      panic!("the deadline-armed timer wait neither completed nor failed cleanly ({error})")
    }
  }
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn multi_thread_timer_registered_at_verdict_edge_is_not_reported_as_deadlock() {
  // Timer-registration/verdict race, deterministic via the verdict hook: a
  // timer registered AFTER a deadline park was committed bumps no progress
  // counter by design, lands after the permit and queued-work re-checks, and
  // is invisible to the fingerprint. The heap re-check must recognize that
  // guaranteed future wake, veto the panic, and let the driver re-park
  // timer-bounded until the fire's task-wake completes the future.
  use std::sync::mpsc;

  // A raw Sleep the hook registers is woken by this waker, which releases
  // the awaited future's gate.
  struct GateWake {
    gate: Arc<Mutex<Option<oneshot::Sender<usize>>>>,
  }
  impl std::task::Wake for GateWake {
    fn wake(self: Arc<Self>) {
      let gate = self.gate.lock().unwrap().take();
      if let Some(gate) = gate {
        let _ = gate.send(23);
      }
    }
  }

  let (done_tx, done_rx) = mpsc::channel();
  let runner = std::thread::spawn(move || {
    let executor = multi_thread_executor(1, Some(Duration::from_millis(40)), "timer-verdict");
    // Saturate drainer accounting so `wake_one` fallbacks cannot start a
    // replacement drainer behind our back; only the verdict's heap re-check
    // can save this park.
    executor
      .active_drainers
      .store(executor.max_drainers, Ordering::SeqCst);

    // Completion condition: the timer registered inside the hook fires and
    // its waker (the gate) releases the awaited future.
    let (gate_tx, gate_rx) = oneshot::channel::<usize>();
    let gate_tx = Arc::new(Mutex::new(Some(gate_tx)));

    let hook_exec = Arc::clone(&executor);
    let hook_gate = Arc::clone(&gate_tx);
    // The Sleep must outlive the hook (drop cancels): park it in a slot the
    // runner thread later cleans up.
    let parked_sleep: Arc<Mutex<Option<Sleep>>> = Arc::new(Mutex::new(None));
    let hook_sleep_slot = Arc::clone(&parked_sleep);
    DEADLINE_VERDICT_TEST_HOOK.with(|slot| {
      *slot.borrow_mut() = Some(Box::new(move || {
        let mut sleep = heap_sleep(&hook_exec, Instant::now() + Duration::from_millis(120));
        let waker = Waker::from(Arc::new(GateWake { gate: hook_gate }));
        let mut cx = Context::from_waker(&waker);
        assert!(Pin::new(&mut sleep).poll(&mut cx).is_pending());
        *hook_sleep_slot.lock().unwrap() = Some(sleep);
      }));
    });

    // The test-only on-pool marker runs the cooperative branch and its
    // thread-local hook on THIS thread.
    let _on_pool = OnPoolWorkerGuard::enter(executor.id);
    let mut output = None;
    {
      let mut future = std::pin::pin!(async {
        output = Some(gate_rx.await.unwrap());
      });
      executor.block_on(future.as_mut());
    }
    // Clear the hook slot BEFORE any assert can panic: this hook captures
    // an executor Arc and THIS executor's timekeeper is live (a timer was
    // polled), so a leftover hook dropped by a TLS destructor would join
    // the timekeeper under the Windows loader lock (see the LOADER-LOCK
    // RULE at `WorkerTlsDropAction`).
    DEADLINE_VERDICT_TEST_HOOK.with(|slot| drop(slot.borrow_mut().take()));
    assert_eq!(
      output,
      Some(23),
      "the edge-registered timer must have fired and released the gate"
    );
    executor.active_drainers.store(0, Ordering::SeqCst);
    // Teardown inside the bounded window; includes the timekeeper join
    // (a timer was polled). See `join_within`.
    drop(executor);
    let _ = done_tx.send(());
  });

  match done_rx.recv_timeout(Duration::from_secs(10)) {
    Ok(()) => join_within(
      "the timer-verdict-edge runner exits after executor (and timekeeper) teardown",
      runner,
      Duration::from_secs(30),
    ),
    Err(error) => panic!(
      "a timer registered between the queued-work re-check and the verdict was reported as a deadlock or its fire was lost ({error})"
    ),
  }
}
