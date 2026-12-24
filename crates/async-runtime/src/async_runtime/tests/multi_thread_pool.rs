use super::*;

#[cfg(napi_runtime_os_threads)]
#[test]
fn every_rayon_worker_is_classified_without_enabling_the_lifo_slot() {
  use std::{sync::mpsc, time::Duration};

  let options = RuntimeOptions {
    flavor: RuntimeFlavor::MultiThread,
    worker_threads: 2,
    max_blocking_tasks: 1,
    thread_name_prefix: "worker-classification".to_string(),
    park_deadline: None,
    drain_linger: DEFAULT_DRAIN_LINGER,
  };
  let executor =
    Arc::new(MultiThreadExecutor::new(&options, Arc::new(RuntimeMetrics::default())).unwrap());
  let id = executor.id;
  let (tx, rx) = mpsc::sync_channel(1);

  executor.pool.spawn(move || {
    tx.send((
      ON_POOL_WORKER.with(std::cell::Cell::get),
      IN_SCHEDULER_DRIVER.with(std::cell::Cell::get),
    ))
    .unwrap();
  });

  let (worker, driver) = rx.recv_timeout(Duration::from_secs(1)).unwrap();
  assert_eq!(
    worker,
    Some(id),
    "nested Rayon work must use cooperative block_on"
  );
  assert_eq!(
    driver, None,
    "arbitrary Rayon work must not use a LIFO slot that no scheduler frame will drain"
  );
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn lingering_drainer_periodic_work_does_not_starve_rayon_jobs() {
  // Idle-linger residence bound (adversarial rayon-starvation shape).
  //
  // W=2 pool. Worker B runs a blocking closure that spawns a raw rayon job
  // R onto the SAME pool (it lands in worker B's rayon deque) and then
  // cooperatively block_on's R's completion -- so worker B never returns to
  // rayon's scheduler. Worker A's drain frame runs the queues empty and
  // lingers on its own parker. A producer then publishes one trivial
  // runnable every ~200us (< the 500us idle budget), stopping only after R
  // ran. Every wake pops the MOST recently registered parker -- the
  // lingering drainer, which re-registers on top after each task -- and
  // every executed task clears the idle deadline, so without a bound on the
  // frame's TOTAL lingering residence worker A never exits its drain frame,
  // never returns its thread to rayon, and R (which only an idle rayon
  // worker can steal) starves indefinitely: producer never stops, worker B
  // never unparks. The frame residence bound must force the drainer out
  // through `finish_draining` (exit-and-respawn through rayon's queue is
  // exactly the interleaving point that lets R run), well inside the
  // watchdog below.
  use std::sync::mpsc;

  for round in 0..3 {
    let metrics = Arc::new(RuntimeMetrics::default());
    let options = RuntimeOptions {
      flavor: RuntimeFlavor::MultiThread,
      worker_threads: 2,
      max_blocking_tasks: 1,
      thread_name_prefix: format!("linger-starve-{round}"),
      park_deadline: None,
      drain_linger: DEFAULT_DRAIN_LINGER,
    };
    let executor = Arc::new(MultiThreadExecutor::new(&options, metrics).unwrap());

    let r_done = Arc::new(AtomicBool::new(false));
    let give_up = Arc::new(AtomicBool::new(false));
    let (done_tx, done_rx) = mpsc::channel::<Duration>();

    // T1 pins worker A until the cooperative driver (worker B, inside the
    // blocking closure's re-entrant block_on) has parked. Worker A's drain
    // frame then observes empty queues and starts lingering AFTER the
    // cooperative driver registered, making the lingering drainer the
    // most-recently-registered (i.e. wake-preferred) parker.
    let t1_executor = Arc::clone(&executor);
    let t1_started = Arc::new(AtomicBool::new(false));
    let t1_started_setter = Arc::clone(&t1_started);
    let t1_body = async move {
      t1_started_setter.store(true, Ordering::SeqCst);
      let deadline = Instant::now() + Duration::from_secs(10);
      while t1_executor.parked_drivers.count.load(Ordering::SeqCst) == 0 {
        if Instant::now() >= deadline {
          // Give the worker back; the watchdog below reports the failure.
          return;
        }
        std::hint::spin_loop();
      }
    };
    let t1_scheduler = Arc::clone(&executor);
    let (t1_runnable, t1_task) = async_task::spawn(t1_body, move |r| t1_scheduler.schedule(r));
    executor.schedule(t1_runnable);
    wait_until("the worker-pinning task to start", || {
      t1_started.load(Ordering::SeqCst)
    });

    // The blocking closure on worker B: spawn R, then block_on its result.
    let blocking_executor = Arc::clone(&executor);
    let r_done_setter = Arc::clone(&r_done);
    let started = Instant::now();
    let handle = executor.schedule_blocking(move || {
      let (r_tx, r_rx) = oneshot::channel::<()>();
      blocking_executor.pool.spawn(move || {
        r_done_setter.store(true, Ordering::SeqCst);
        let _ = r_tx.send(());
      });
      let mut wait_for_r = std::pin::pin!(async move {
        let _ = r_rx.await;
      });
      blocking_executor.block_on(wait_for_r.as_mut());
      let _ = done_tx.send(started.elapsed());
    });

    // Wait until both the cooperative driver and the lingering drainer are
    // registered; if the linger expired first (R already ran), that round
    // completed without ever reaching the adversarial interleaving.
    let arm_deadline = Instant::now() + Duration::from_secs(15);
    while executor.parked_drivers.count.load(Ordering::SeqCst) != 2
      && !r_done.load(Ordering::SeqCst)
    {
      assert!(
        Instant::now() < arm_deadline,
        "timed out arming the linger-starvation interleaving"
      );
      std::thread::yield_now();
    }

    // Producer: one trivial runnable every ~200us (spin-paced, so cadence
    // stays far below the 500us idle budget), until R completed.
    let producer_executor = Arc::clone(&executor);
    let producer_r_done = Arc::clone(&r_done);
    let producer_give_up = Arc::clone(&give_up);
    let producer = std::thread::spawn(move || {
      let cadence = Duration::from_micros(200);
      let mut next_tick = Instant::now();
      while !producer_r_done.load(Ordering::SeqCst) && !producer_give_up.load(Ordering::SeqCst) {
        let scheduler = Arc::clone(&producer_executor);
        let (runnable, task) = async_task::spawn(async {}, move |r| scheduler.schedule(r));
        producer_executor.schedule(runnable);
        task.detach();
        next_tick += cadence;
        while Instant::now() < next_tick {
          std::hint::spin_loop();
        }
      }
    });

    let outcome = done_rx.recv_timeout(Duration::from_secs(5));
    give_up.store(true, Ordering::SeqCst);
    producer.join().unwrap();
    match outcome {
      Ok(elapsed) => {
        futures::executor::block_on(handle).expect("blocking closure join");
        drop(t1_task);
        eprintln!("round {round}: completed in {elapsed:?}");
      }
      Err(error) => panic!(
        "round {round}: lingering drainer starved the rayon job for 5s ({error}): \
         sub-budget periodic work must not keep a drain frame resident forever"
      ),
    }
  }
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn multi_thread_controller_reports_its_exact_physical_worker_count() {
  let controller = multi_thread_controller("lifecycle-physical", 1, 8);
  let options = controller.options();
  assert_eq!((options.worker_threads, options.max_blocking_tasks), (2, 1));

  let backend = controller.backend();
  let RuntimeExecutor::MultiThread(executor) = &backend.executor else {
    panic!("configured MultiThread backend must create a Rayon executor");
  };
  assert_eq!(executor.pool.current_num_threads(), options.worker_threads);
  let lifecycle = Arc::clone(&executor.worker_lifecycle);
  drop(backend);

  controller.shutdown().expect("runtime must stop");
  assert_eq!(
    lifecycle.remaining(),
    0,
    "shutdown must observe every physical worker exit"
  );
}

// ---- MultiThread blocking cap, drain budget, and panic propagation ---------
// All three construct a `MultiThreadExecutor`/`RuntimeMetrics` LOCALLY (never the
// global `RUNTIME`) and run the workload on a child thread guarded by a
// `recv_timeout`, so a regression that hangs is reported as a failure instead of
// wedging the whole suite.

#[cfg(napi_runtime_os_threads)]
#[test]
fn multi_thread_blocking_active_never_exceeds_max_blocking() {
  // Blocking-cap invariant: `take_blocking` refuses to pop or run a queued
  // blocking job while `active_blocking >= max_blocking`. The guard is
  // exercised deterministically (no sleeps, no incidental worker overlap):
  //
  //   1. EXACTLY `max_blocking_tasks` HELD holders saturate the cap. Each holder
  //      occupies a counted slot (`take_blocking` increments `active_blocking`
  //      BEFORE running the closure), signals `held`, then parks on a release
  //      barrier -- so all slots are provably occupied before we proceed.
  //   2. While the cap is saturated, we queue MORE blocking jobs ("extras").
  //      With the cap intact `take_blocking` returns `None` for them, so the
  //      idle workers cannot pop them: no extra may signal `extra_started`.
  //   3. We release the holders, then assert EVERY job (holders + extras)
  //      completes with the right result and the recorded peak never exceeded
  //      the cap.
  //
  // Decisive property: if the `active >= self.max_blocking` guard were removed,
  // the two idle workers would pop the extras while both holders are still
  // parked, driving the recorded peak (`max_active_blocking_tasks`, a monotonic
  // fetch_max set at job entry) above the cap -- so this test fails on EVERY run.
  // The release barrier is sized `holder_count + 1` (<= max_blocking + 1), so it
  // can never self-deadlock on the over-cap extras.
  use std::sync::{Barrier, mpsc};
  use std::time::Duration;

  let (done_tx, done_rx) = mpsc::channel();
  let peak_out = Arc::new(Mutex::new(None));
  let peak_slot = Arc::clone(&peak_out);
  let runner = std::thread::spawn(move || {
    let metrics = Arc::new(RuntimeMetrics::default());
    let options = RuntimeOptions {
      flavor: RuntimeFlavor::MultiThread,
      worker_threads: 4,
      max_blocking_tasks: 2,
      thread_name_prefix: "rd9-blk-cap".to_string(),
      park_deadline: None,
      drain_linger: DEFAULT_DRAIN_LINGER,
    };
    let executor = Arc::new(MultiThreadExecutor::new(&options, Arc::clone(&metrics)).unwrap());

    let holder_count = options.max_blocking_tasks; // saturates the cap exactly
    let extra_count = 4usize; // beyond-cap jobs that must NOT run while held

    // Holders: signal once they hold a counted slot, then park until released.
    let (held_tx, held_rx) = mpsc::channel();
    let release = Arc::new(Barrier::new(holder_count + 1));
    let mut holder_handles = Vec::new();
    for _ in 0..holder_count {
      let held_tx = held_tx.clone();
      let release = Arc::clone(&release);
      holder_handles.push(executor.schedule_blocking(move || {
        held_tx.send(()).unwrap();
        release.wait();
        0usize
      }));
    }
    // Wait until every slot is provably occupied (cap fully saturated).
    for _ in 0..holder_count {
      held_rx.recv().unwrap();
    }

    // Queue the beyond-cap extras. Each signals the instant it begins running.
    let (extra_started_tx, extra_started_rx) = mpsc::channel();
    let mut extra_handles = Vec::new();
    for i in 0..extra_count {
      let extra_started_tx = extra_started_tx.clone();
      extra_handles.push(executor.schedule_blocking(move || {
        extra_started_tx.send(i).unwrap();
        i * 2
      }));
    }

    // With the cap intact, `take_blocking` returns `None` while both slots are
    // held, so no extra can have started running yet.
    assert!(
      matches!(extra_started_rx.try_recv(), Err(mpsc::TryRecvError::Empty)),
      "a beyond-cap blocking job ran before the cap was released (cap check broken)"
    );

    // Release the holders so the queued extras can run within the cap.
    release.wait();

    for handle in holder_handles {
      assert_eq!(futures::executor::block_on(handle).unwrap(), 0usize);
    }
    // Each handle owns its own oneshot receiver, so awaiting in order returns
    // each extra's own result regardless of the order the pool ran them.
    for (i, handle) in extra_handles.into_iter().enumerate() {
      assert_eq!(futures::executor::block_on(handle).unwrap(), i * 2);
    }

    // `blocking_tasks_started` is incremented at job entry, so once every result
    // is in, all holder + extra starts are recorded.
    assert_eq!(
      metrics.blocking_tasks_started.load(Ordering::Relaxed),
      (holder_count + extra_count) as u64
    );

    *peak_slot
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner) =
      Some(metrics.max_active_blocking_tasks.load(Ordering::Relaxed));
    let _ = done_tx.send(());
  });

  match done_rx.recv_timeout(Duration::from_secs(10)) {
    Ok(()) => runner.join().unwrap(),
    Err(error) => panic!("blocking-cap test did not complete ({error})"),
  }
  let peak = peak_out
    .lock()
    .unwrap_or_else(std::sync::PoisonError::into_inner)
    .expect("peak captured");
  assert!(
    peak >= 1,
    "at least one blocking job must have run (peak {peak})"
  );
  assert!(
    peak <= 2,
    "peak active blocking tasks {peak} exceeded max_blocking_tasks 2"
  );
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn multi_thread_drain_budget_completes_large_runnable_batch() {
  // `drain` processes at most `RUNNABLE_BUDGET` (64) runnables per pass, then
  // yields and re-drains via `finish_draining` -> `ensure_drainer`. A batch of
  // MORE than 64 runnables must therefore exercise the budget yield/re-drain and
  // still complete every task, with the runnable counters settling back to 0.
  use std::sync::mpsc;
  use std::time::{Duration, Instant};

  let (done_tx, done_rx) = mpsc::channel();
  let runner = std::thread::spawn(move || {
    let metrics = Arc::new(RuntimeMetrics::default());
    let options = RuntimeOptions {
      flavor: RuntimeFlavor::MultiThread,
      worker_threads: 2,
      max_blocking_tasks: 2,
      thread_name_prefix: "rd9-budget".to_string(),
      park_deadline: None,
      drain_linger: DEFAULT_DRAIN_LINGER,
    };
    let executor = Arc::new(MultiThreadExecutor::new(&options, Arc::clone(&metrics)).unwrap());

    let task_count = 200usize; // > RUNNABLE_BUDGET (64): forces budget re-drain
    let completed = Arc::new(AtomicU64::new(0));
    let mut tasks = Vec::new();
    for _ in 0..task_count {
      let completed = Arc::clone(&completed);
      let scheduler = Arc::clone(&executor);
      let (runnable, task) = async_task::spawn(
        async move {
          completed.fetch_add(1, Ordering::Relaxed);
        },
        move |r| scheduler.schedule(r),
      );
      executor.schedule(runnable);
      tasks.push(task);
    }
    for task in tasks {
      futures::executor::block_on(task);
    }

    // Every immediately-ready future is polled exactly once; `runnable_polls`
    // (incremented at poll entry, before completion) is therefore exact here.
    assert_eq!(completed.load(Ordering::Relaxed), task_count as u64);
    assert_eq!(
      metrics.runnable_polls.load(Ordering::Relaxed),
      task_count as u64
    );

    // The active-runnable guard for the LAST task drops just after its Task
    // resolves (i.e. just after `block_on` returns), so give the counters a
    // brief, bounded moment to settle to 0 rather than asserting them racily.
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
      let active = metrics.active_runnables.load(Ordering::Relaxed);
      let queued = metrics.queued_runnables.load(Ordering::Relaxed);
      if active == 0 && queued == 0 {
        break;
      }
      assert!(
        Instant::now() < deadline,
        "runnable counters did not settle to 0: active={active} queued={queued}"
      );
      std::thread::yield_now();
    }
    let _ = done_tx.send(());
  });

  match done_rx.recv_timeout(Duration::from_secs(15)) {
    Ok(()) => runner.join().unwrap(),
    Err(error) => panic!("drain-budget test did not complete ({error})"),
  }
}

#[cfg(all(napi_runtime_os_threads, panic = "unwind"))]
#[test]
fn multi_thread_spawned_panic_surfaces_as_join_error() {
  // A panicking spawned future must surface as `Err(JoinError)` carrying the
  // panic payload's message. We mirror the production `spawn` wrapper LOCALLY
  // (catch_unwind the future, map the panic via `JoinError::from_panic`) and
  // drive the resulting `JoinHandle` on this executor -- without touching the
  // global `RUNTIME`. `JoinError::from_panic` downcasts a `&str` payload, so the
  // `panic!("x")` message round-trips as `"x"`.
  use std::sync::mpsc;
  use std::time::Duration;

  let (done_tx, done_rx) = mpsc::channel();
  let runner = std::thread::spawn(move || {
    let metrics = Arc::new(RuntimeMetrics::default());
    let options = RuntimeOptions {
      flavor: RuntimeFlavor::MultiThread,
      worker_threads: 2,
      max_blocking_tasks: 2,
      thread_name_prefix: "rd9-panic".to_string(),
      park_deadline: None,
      drain_linger: DEFAULT_DRAIN_LINGER,
    };
    let executor = Arc::new(MultiThreadExecutor::new(&options, metrics).unwrap());

    let scheduler = Arc::clone(&executor);
    let wrapped = async {
      AssertUnwindSafe(async { panic!("x") })
        .catch_unwind()
        .await
        .map(|()| ContainedTaskOutput::new((), u64::MAX))
        .map_err(panic_payload_to_join_error)
    };
    let (runnable, task) = async_task::spawn(wrapped, move |r| scheduler.schedule(r));
    executor.schedule(runnable);

    let result: Result<(), JoinError> =
      futures::executor::block_on(JoinHandle(JoinHandleInner::Task {
        task: task.fallible(),
        awaiter: None,
        dependency: Arc::new(TaskDependency::default()),
      }));
    let _ = done_tx.send(result);
  });

  let result = match done_rx.recv_timeout(Duration::from_secs(10)) {
    Ok(result) => {
      runner.join().unwrap();
      result
    }
    Err(error) => panic!("panic-to-JoinError test did not complete ({error})"),
  };
  let error = result.expect_err("a panicking spawned future must surface as Err(JoinError)");
  assert_eq!(error.to_string(), "x");
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn multi_thread_pool_starts_and_joins_every_worker() {
  // The disposal order the WASI loader depends on, as a unit test: every
  // worker is joined BEFORE anything tears the environment down, so no
  // thread can still be running over memory that is about to disappear.
  let options = RuntimeOptions {
    flavor: RuntimeFlavor::MultiThread,
    worker_threads: 3,
    max_blocking_tasks: 2,
    thread_name_prefix: "rd-os-threads-join".to_string(),
    park_deadline: None,
    drain_linger: DEFAULT_DRAIN_LINGER,
  };
  let executor = Arc::new(
    MultiThreadExecutor::new(&options, Arc::new(RuntimeMetrics::default()))
      .expect("a three-worker pool must build"),
  );
  assert_eq!(executor.pool.current_num_threads(), 3);

  let ran = Arc::new(AtomicBool::new(false));
  let task_ran = Arc::clone(&ran);
  let (runnable, task) = async_task::spawn(
    async move {
      task_ran.store(true, Ordering::SeqCst);
    },
    |_| {},
  );
  executor.schedule(runnable);
  futures::executor::block_on(task);
  assert!(
    ran.load(Ordering::SeqCst),
    "the pool must run scheduled work"
  );

  let lifecycle = Arc::clone(&executor.worker_lifecycle);
  executor.begin_shutdown();
  executor.wait_until_scheduler_idle();
  // A drainer's Rayon job decrements `active_drainers` before its closure
  // is dropped, so the last reference can lag the idle barrier by a moment.
  // Spin for it under a deadline: taking the value out is what proves the
  // pool really goes away here, and turns a leaked reference into a
  // failure rather than a hang in the join below.
  let deadline = Instant::now() + Duration::from_secs(10);
  while Arc::strong_count(&executor) > 1 && Instant::now() < deadline {
    std::thread::yield_now();
  }
  let executor =
    Arc::into_inner(executor).expect("no drainer may outlive `wait_until_scheduler_idle` for long");
  drop(executor);
  lifecycle.wait_for_all_workers();
  assert_eq!(
    lifecycle.remaining(),
    0,
    "every physical worker must have exited before the join returns"
  );
}
