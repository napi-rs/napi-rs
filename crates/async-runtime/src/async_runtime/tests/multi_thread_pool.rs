use super::*;

#[test]
fn every_rayon_worker_is_classified_without_enabling_the_lifo_slot() {
  use std::{sync::mpsc, time::Duration};

  let executor = multi_thread_executor("worker-classification", 2, 1);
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

#[test]
fn lingering_drainer_periodic_work_does_not_starve_rayon_jobs() {
  // A lingering drainer must still give its thread back to rayon. With two
  // workers, B runs a blocking closure that spawns a raw rayon job R onto the
  // same pool (into B's rayon deque) and calls `block_on` for R's completion,
  // so B never returns to rayon's scheduler. Worker A runs the queues empty and
  // lingers. A producer publishes a trivial runnable about every 200 us, below
  // the 500 us idle budget, until R has run. Every wake pops the lingering
  // drainer, the most recently registered parker, and every task clears its
  // idle deadline, so without a bound on the frame's total lingering time A
  // never leaves its drain frame, and R, which only an idle rayon worker can
  // steal, starves. The bound must force A out through `finish_draining`:
  // respawning through rayon's queue is what lets R run.
  use std::sync::mpsc;

  for round in 0..3 {
    let executor = multi_thread_executor(&format!("linger-starve-{round}"), 2, 1);

    let r_done = Arc::new(AtomicBool::new(false));
    let give_up = Arc::new(AtomicBool::new(false));
    let (done_tx, done_rx) = mpsc::channel::<Duration>();

    // T1 pins worker A until worker B has parked in the blocking closure's
    // `block_on`. A's drain frame then starts to linger after the cooperative
    // driver has registered, which makes it the parker that wakes prefer.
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
    let t1_task = spawn_on(&executor, t1_body);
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

    // Wait until the cooperative driver and the lingering drainer are both
    // registered. If the linger expired first, R has already run and this round
    // never reached the interleaving.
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

    // One trivial runnable about every 200 us until R has completed, spin-paced
    // to stay below the 500 us idle budget.
    let producer_executor = Arc::clone(&executor);
    let producer_r_done = Arc::clone(&r_done);
    let producer_give_up = Arc::clone(&give_up);
    let producer = std::thread::spawn(move || {
      let cadence = Duration::from_micros(200);
      let mut next_tick = Instant::now();
      while !producer_r_done.load(Ordering::SeqCst) && !producer_give_up.load(Ordering::SeqCst) {
        let task = spawn_on(&producer_executor, async {});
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

#[test]
fn multi_thread_blocking_active_never_exceeds_max_blocking() {
  // `take_blocking` must not run a queued blocking job while `active_blocking
  // >= max_blocking`. Exactly `max_blocking_tasks` holders occupy every counted
  // slot (`active_blocking` is incremented before the closure runs) and wait at
  // a barrier. The extra jobs queued behind them must not start, although two
  // workers are idle: without the guard they would start on every run and push
  // the recorded peak above the cap. After the release every job completes with
  // its own result. The barrier has `holder_count + 1` parties, so extra jobs
  // over the cap cannot deadlock it.
  use std::sync::{Barrier, mpsc};
  use std::time::Duration;

  let peak = run_within(Duration::from_secs(10), move || {
    let executor = multi_thread_executor("rd9-blk-cap", 4, 2);
    let metrics = Arc::clone(&executor.metrics);

    let holder_count = 2usize; // saturates the cap exactly
    let extra_count = 4usize; // beyond-cap jobs that must NOT run while held

    // Holders signal once they hold a counted slot, then wait for their
    // release.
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
    // Wait until every slot is occupied.
    for _ in 0..holder_count {
      held_rx.recv().unwrap();
    }

    // Queue the extra jobs. Each signals as soon as it runs.
    let (extra_started_tx, extra_started_rx) = mpsc::channel();
    let mut extra_handles = Vec::new();
    for i in 0..extra_count {
      let extra_started_tx = extra_started_tx.clone();
      extra_handles.push(executor.schedule_blocking(move || {
        extra_started_tx.send(i).unwrap();
        i * 2
      }));
    }

    // No extra job can have started while the holders fill the cap.
    assert!(
      matches!(extra_started_rx.try_recv(), Err(mpsc::TryRecvError::Empty)),
      "a beyond-cap blocking job ran before the cap was released (cap check broken)"
    );

    release.wait();

    for handle in holder_handles {
      assert_eq!(futures::executor::block_on(handle).unwrap(), 0usize);
    }
    // Each handle has its own receiver, so the order in which the pool ran them
    // does not matter.
    for (i, handle) in extra_handles.into_iter().enumerate() {
      assert_eq!(futures::executor::block_on(handle).unwrap(), i * 2);
    }

    // `blocking_tasks_started` is incremented at job entry, so by now it counts
    // every job.
    assert_eq!(
      metrics.blocking_tasks_started.load(Ordering::Relaxed),
      (holder_count + extra_count) as u64
    );

    metrics.max_active_blocking_tasks.load(Ordering::Relaxed)
  })
  .expect("blocking-cap test did not complete");
  assert!(
    peak >= 1,
    "at least one blocking job must have run (peak {peak})"
  );
  assert!(
    peak <= 2,
    "peak active blocking tasks {peak} exceeded max_blocking_tasks 2"
  );
}

#[test]
fn multi_thread_drain_budget_completes_large_runnable_batch() {
  // `drain` runs at most RUNNABLE_BUDGET (64) runnables, then yields and drains
  // again through `finish_draining` and `ensure_drainer`. A larger batch must
  // survive that yield, complete every task, and return the runnable counters
  // to 0.
  use std::time::{Duration, Instant};

  run_within(Duration::from_secs(15), move || {
    let executor = multi_thread_executor("rd9-budget", 2, 2);
    let metrics = Arc::clone(&executor.metrics);

    let task_count = 200usize; // > RUNNABLE_BUDGET (64): forces budget re-drain
    let completed = Arc::new(AtomicU64::new(0));
    let mut tasks = Vec::new();
    for _ in 0..task_count {
      let completed = Arc::clone(&completed);
      let task = spawn_on(&executor, async move {
        completed.fetch_add(1, Ordering::Relaxed);
      });
      tasks.push(task);
    }
    for task in tasks {
      futures::executor::block_on(task);
    }

    // Every future is ready at once, so it is polled exactly once, and
    // `runnable_polls` is incremented at poll entry: the count is exact here.
    assert_eq!(completed.load(Ordering::Relaxed), task_count as u64);
    assert_eq!(
      metrics.runnable_polls.load(Ordering::Relaxed),
      task_count as u64
    );

    // The guard of the last task drops just after its Task resolves, so give
    // the counters a moment to settle.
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
  })
  .expect("drain-budget test did not complete");
}

#[cfg(all(napi_runtime_os_threads, panic = "unwind"))]
#[test]
fn multi_thread_spawned_panic_surfaces_as_join_error() {
  // `JoinError` keeps the `&str` payload, so the message round-trips as "x".
  use std::time::Duration;

  let result = run_within(Duration::from_secs(10), move || {
    let controller = multi_thread_controller("rd9-panic", 2, 2);
    let result: Result<(), JoinError> =
      futures::executor::block_on(controller.spawn(async { panic!("x") }));
    controller.shutdown().expect("the runtime must stop");
    result
  })
  .expect("panic-to-JoinError test did not complete");
  let error = result.expect_err("a panicking spawned future must surface as Err(JoinError)");
  assert_eq!(error.to_string(), "x");
}

#[test]
fn multi_thread_pool_starts_and_joins_every_worker() {
  // The WASI loader depends on this order: every worker is joined before the
  // environment is torn down, so that no thread still runs over memory that is
  // about to disappear.
  let executor = multi_thread_executor("rd-os-threads-join", 3, 2);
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
  // A drainer's Rayon job decrements `active_drainers` before its closure is
  // dropped, so the last reference can lag the idle barrier. Taking the value
  // out proves that the pool goes away here, and the deadline turns a leaked
  // reference into a failure, not a hang in the join below.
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
