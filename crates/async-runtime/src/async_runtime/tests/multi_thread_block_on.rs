use super::*;

#[cfg(napi_runtime_os_threads)]
#[test]
fn multi_thread_block_on_does_not_park_pool_worker() {
  // Pool-worker reentrancy invariant: a task that calls `block_on` on an inner
  // future depending on pool-scheduled blocking work must not park its worker.
  // If every worker parks this way, no worker remains to pick up the blocking
  // jobs they await.
  use std::sync::{Barrier, mpsc};
  use std::time::Duration;

  let (done_tx, done_rx) = mpsc::channel();
  let runner = std::thread::spawn(move || {
    let metrics = Arc::new(RuntimeMetrics::default());
    let options = RuntimeOptions {
      flavor: RuntimeFlavor::MultiThread,
      worker_threads: 2,
      max_blocking_tasks: 2,
      thread_name_prefix: "rd1-test".to_string(),
      park_deadline: None,
      drain_linger: DEFAULT_DRAIN_LINGER,
    };
    let executor = Arc::new(MultiThreadExecutor::new(&options, metrics).unwrap());

    let task_count = 2usize;
    // Guarantees every task is being polled on its own pool worker *before*
    // any of them parks in `block_on`, so the deadlock is deterministic.
    let barrier = Arc::new(Barrier::new(task_count));

    let mut tasks = Vec::new();
    for _ in 0..task_count {
      let exec = Arc::clone(&executor);
      let barrier = Arc::clone(&barrier);
      let body = async move {
        barrier.wait();
        let inner_exec = Arc::clone(&exec);
        let mut inner = std::pin::pin!(async move {
          let value = inner_exec.schedule_blocking(|| 7usize).await.unwrap();
          assert_eq!(value, 7);
        });
        // Synchronous `block_on` from inside a pool-worker task: the vector.
        exec.block_on(inner.as_mut());
      };
      let scheduler = Arc::clone(&executor);
      let (runnable, task) = async_task::spawn(body, move |runnable| scheduler.schedule(runnable));
      executor.schedule(runnable);
      tasks.push(task);
    }

    for task in tasks {
      futures::executor::block_on(task);
    }
    let _ = done_tx.send(());
  });

  match done_rx.recv_timeout(Duration::from_secs(10)) {
    Ok(()) => runner.join().unwrap(),
    Err(error) => panic!(
      "MultiThread block_on deadlocked ({error}): pool workers parked waiting on pool-scheduled work"
    ),
  }
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn multi_thread_block_on_from_caller_thread_still_parks() {
  // The non-pool (napi caller) path must keep using the plain parking
  // `block_on`; here we just assert it drives a ready future to completion.
  let metrics = Arc::new(RuntimeMetrics::default());
  let options = RuntimeOptions {
    flavor: RuntimeFlavor::MultiThread,
    worker_threads: 3,
    max_blocking_tasks: 2,
    thread_name_prefix: "rd1-caller".to_string(),
    park_deadline: None,
    drain_linger: DEFAULT_DRAIN_LINGER,
  };
  let executor = Arc::new(MultiThreadExecutor::new(&options, metrics).unwrap());

  let mut output = None;
  let mut future = std::pin::pin!(async {
    output = Some(41usize + 1);
  });
  executor.block_on(future.as_mut());
  assert_eq!(output, Some(42));
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn multi_thread_block_on_from_caller_thread_receives_pool_produced_value() {
  // Cross-thread liveness guard for the NON-pool (napi-caller) path of
  // `MultiThreadExecutor::block_on`. The caller thread is not a pool worker, so
  // `block_on` takes the parking branch (`futures::executor::block_on`) while a
  // SEPARATELY spawned task runs on a pool worker and produces the awaited value.
  // This pins ONLY the cross-thread wake path: the pool task completing must wake
  // the parked caller's waker so `block_on` returns the pool-computed value.
  //
  // HONEST ORDERING (no sleeps): the awaited pool task is GATED on a oneshot and
  // therefore returns `Pending` on its first poll. A `CallerProbe` future wraps the
  // task and, ONLY after the task poll returns `Pending` (i.e. AFTER `block_on`'s
  // parking waker is registered on the task), signals "caller parked" to a releaser
  // thread. The releaser then -- and only then -- releases the gate, so the pool
  // task completes strictly AFTER the caller registered its waker. This forecloses
  // the "already-ready before await" interleaving: the task cannot be `Ready` on the
  // caller's first poll, because its gate is opened only in response to that first
  // `Pending` poll. The completion is thus forced to travel the real cross-thread
  // wake (pool worker completes task -> wakes parked caller -> `block_on` returns);
  // if that wake is broken the caller parks forever and the bounded recv_timeout
  // below fails loudly instead of hanging the suite.
  //
  // SCOPE: this is the cross-thread liveness guard only. It does NOT exercise the
  // caller-is-pool-worker case, which has dedicated reentrancy tests.
  use std::sync::mpsc;
  use std::time::Duration;

  // Wraps the pool task so the caller's FIRST poll registers `block_on`'s waker on
  // the task and, only when that poll is `Pending`, hands the "caller parked" signal
  // to the releaser. Sending strictly after the `Pending` poll guarantees the waker
  // is already registered before the gate can open.
  struct CallerProbe {
    task: Task<usize>,
    parked_tx: Option<mpsc::Sender<()>>,
  }
  impl Future for CallerProbe {
    type Output = usize;
    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<usize> {
      // `Task` is `Unpin`; poll it through a fresh `Pin`.
      let poll = Pin::new(&mut self.task).poll(cx);
      if poll.is_pending()
        && let Some(tx) = self.parked_tx.take()
      {
        // Waker is now registered on `task`; release the gate is safe.
        let _ = tx.send(());
      }
      poll
    }
  }

  let (done_tx, done_rx) = mpsc::channel();
  let runner = std::thread::spawn(move || {
    let metrics = Arc::new(RuntimeMetrics::default());
    let options = RuntimeOptions {
      flavor: RuntimeFlavor::MultiThread,
      worker_threads: 2,
      max_blocking_tasks: 2,
      thread_name_prefix: "rd10-caller".to_string(),
      park_deadline: None,
      drain_linger: DEFAULT_DRAIN_LINGER,
    };
    let executor = Arc::new(MultiThreadExecutor::new(&options, metrics).unwrap());

    // The pool task's inner future is GATED on a oneshot: its first poll on a pool
    // worker registers the gate waker and returns `Pending`. When the releaser sends
    // on `gate_tx`, the gate's wake reschedules the task (via `schedule` ->
    // `ensure_drainer`) onto a pool worker, where it resolves to 42.
    let (gate_tx, gate_rx) = oneshot::channel::<usize>();
    let scheduler = Arc::clone(&executor);
    let (runnable, task) = async_task::spawn(
      async move { gate_rx.await.expect("gate sender dropped") },
      move |r| {
        scheduler.schedule(r);
      },
    );
    executor.schedule(runnable);

    // Releaser thread: opens the gate ONLY after the caller has parked (registered
    // its waker on the task). This enforces caller-parked HAPPENS-BEFORE pool-task
    // completes, so completion must travel the cross-thread wake path.
    let (parked_tx, parked_rx) = mpsc::channel::<()>();
    let releaser = std::thread::spawn(move || {
      if parked_rx.recv().is_ok() {
        let _ = gate_tx.send(42usize);
      }
    });

    // The caller (this child) thread is NOT a pool worker, so `block_on` parks via
    // `futures::executor::block_on` rather than driving the queue cooperatively.
    let mut output = None;
    {
      let mut future = std::pin::pin!(async {
        output = Some(
          CallerProbe {
            task,
            parked_tx: Some(parked_tx),
          }
          .await,
        );
      });
      executor.block_on(future.as_mut());
    }

    releaser.join().unwrap();
    assert_eq!(
      output,
      Some(42usize),
      "block_on must return the pool-computed value"
    );
    let _ = done_tx.send(());
  });

  match done_rx.recv_timeout(Duration::from_secs(10)) {
    Ok(()) => runner.join().unwrap(),
    Err(error) => panic!(
      "non-pool block_on did not receive the pool-produced value ({error}): the cross-thread wake path stalled"
    ),
  }
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn multi_thread_block_on_wakes_parked_driver_after_workers_park() {
  // Parked-driver wake invariant: a pool-worker task may park in `block_on`
  // before the work that will wake it is scheduled. Once every pool worker
  // is parked this way, `ensure_drainer` cannot spawn a replacement because
  // the parked workers are still counted as active drainers. A later
  // `schedule()` must wake a parked driver directly so the runnable can run.
  use std::sync::{Barrier, mpsc};
  use std::time::Duration;

  let (done_tx, done_rx) = mpsc::channel();
  let runner = std::thread::spawn(move || {
    let metrics = Arc::new(RuntimeMetrics::default());
    let options = RuntimeOptions {
      flavor: RuntimeFlavor::MultiThread,
      worker_threads: 2,
      max_blocking_tasks: 2,
      thread_name_prefix: "rd1-park".to_string(),
      park_deadline: None,
      drain_linger: DEFAULT_DRAIN_LINGER,
    };
    let executor = Arc::new(MultiThreadExecutor::new(&options, metrics).unwrap());

    let task_count = 2usize;
    let barrier = Arc::new(Barrier::new(task_count));

    let mut senders = Vec::new();
    let mut tasks = Vec::new();
    for _ in 0..task_count {
      let (tx, rx) = oneshot::channel::<usize>();
      senders.push(tx);
      let exec = Arc::clone(&executor);
      let barrier = Arc::clone(&barrier);
      let body = async move {
        // Make sure both pool workers are occupied before either parks.
        barrier.wait();
        // Child task whose wake routes through `schedule()`: the oneshot
        // receiver's waker -> child runnable -> `schedule` -> `ensure_drainer`.
        let child_exec = Arc::clone(&exec);
        let (child_runnable, child_task) =
          async_task::spawn(async move { rx.await.unwrap() }, move |r| {
            child_exec.schedule(r)
          });
        exec.schedule(child_runnable);
        let mut inner = std::pin::pin!(async move {
          assert_eq!(child_task.await, 9usize);
        });
        exec.block_on(inner.as_mut());
      };
      let scheduler = Arc::clone(&executor);
      let (runnable, task) = async_task::spawn(body, move |r| scheduler.schedule(r));
      executor.schedule(runnable);
      tasks.push(task);
    }

    // Give both workers time to poll their child Pending and park in block_on.
    std::thread::sleep(Duration::from_millis(200));
    for tx in senders {
      let _ = tx.send(9usize);
    }

    for task in tasks {
      futures::executor::block_on(task);
    }
    let _ = done_tx.send(());
  });

  match done_rx.recv_timeout(Duration::from_secs(10)) {
    Ok(()) => runner.join().unwrap(),
    Err(error) => panic!("parked pool drivers missed a post-park schedule wake ({error})"),
  }
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn multi_thread_future_wake_targets_its_own_parked_driver() {
  // Future-wake targeting invariant: a future-wake must reach the driver that
  // AWAITS that future, not "some parked driver". D1 parks first awaiting
  // rx1; D2 parks after it awaiting rx2. Completing rx1 must wake D1 even
  // though D2 parked more recently -- a future-wake misrouted through the
  // registry (which pops most-recently-parked) would wake D2, leave D1
  // parked forever, and trip the bounded timeout. The old notify_all
  // broadcast never distinguished drivers, so this pins the new obligation.
  use std::sync::mpsc;
  use std::time::Duration;

  let (done_tx, done_rx) = mpsc::channel();
  let runner = std::thread::spawn(move || {
    let metrics = Arc::new(RuntimeMetrics::default());
    let options = RuntimeOptions {
      flavor: RuntimeFlavor::MultiThread,
      worker_threads: 2,
      max_blocking_tasks: 2,
      thread_name_prefix: "wake-target".to_string(),
      park_deadline: None,
      drain_linger: DEFAULT_DRAIN_LINGER,
    };
    let executor = Arc::new(MultiThreadExecutor::new(&options, metrics).unwrap());

    let (tx1, rx1) = oneshot::channel::<usize>();
    let (tx2, rx2) = oneshot::channel::<usize>();
    let t1_done = Arc::new(AtomicBool::new(false));
    let t2_done = Arc::new(AtomicBool::new(false));

    // T1: parks FIRST, awaiting rx1.
    let t1_exec = Arc::clone(&executor);
    let t1_flag = Arc::clone(&t1_done);
    let t1_body = async move {
      let mut inner = std::pin::pin!(async move {
        assert_eq!(rx1.await.unwrap(), 7usize);
      });
      t1_exec.block_on(inner.as_mut());
      t1_flag.store(true, Ordering::SeqCst);
    };
    let sched1 = Arc::clone(&executor);
    let (runnable1, task1) = async_task::spawn(t1_body, move |r| sched1.schedule(r));
    executor.schedule(runnable1);
    wait_until("driver 1 parked", || {
      executor.parked_drivers.count.load(Ordering::SeqCst) == 1
    });

    // T2: parks SECOND (most recently). Its runnable is pushed RAW (no
    // `schedule`, so no wake_one can pop the already-parked D1) and a
    // drainer is spawned for it on the free second worker.
    let t2_exec = Arc::clone(&executor);
    let t2_flag = Arc::clone(&t2_done);
    let t2_body = async move {
      let mut inner = std::pin::pin!(async move {
        assert_eq!(rx2.await.unwrap(), 9usize);
      });
      t2_exec.block_on(inner.as_mut());
      t2_flag.store(true, Ordering::SeqCst);
    };
    let sched2 = Arc::clone(&executor);
    let (runnable2, task2) = async_task::spawn(t2_body, move |r| sched2.schedule(r));
    executor.metrics.runnable_scheduled(); // keep the raw push's accounting balanced
    executor.push_fifo_raw(runnable2);
    executor.ensure_drainer();
    wait_until("driver 2 parked", || {
      executor.parked_drivers.count.load(Ordering::SeqCst) == 2
    });

    // Complete D1's future. The wake must land on D1 (first-parked), the
    // driver that owns rx1's waker -- not on the more recently parked D2.
    tx1.send(7usize).unwrap();
    wait_until("T1 completed via its own driver's wake", || {
      t1_done.load(Ordering::SeqCst)
    });
    futures::executor::block_on(task1);
    assert!(
      !t2_done.load(Ordering::SeqCst),
      "D2 must still be parked: its future was never completed"
    );
    // D1's drain frame LINGERS after T1 retires (see `drain`'s idle
    // linger): its linger parker joins the registry alongside D2 for the
    // idle budget. The registry count is NON-MONOTONIC here -- it reads 1
    // in the window between the cooperative parker's wake-deregistration
    // and the drain frame's linger registration, then 2 while lingering,
    // then 1 again after expiry -- so a `count == 1` wait can return
    // during the transient window and prove nothing about the linger.
    // Observe the lifecycle itself instead, via the test counters that
    // `drain` maintains: the linger parker must REGISTER, and its idle
    // budget must EXPIRE (`drain_linger_expiries` is incremented only
    // after the expiry path deregistered the parker, and no further work
    // exists to start another episode), after which the registry has
    // deterministically settled: EXACTLY the untargeted driver D2 remains
    // (a misrouted wake would have left D1 cooperatively parked instead,
    // already excluded by the `t1_done` wait above, and a linger parker
    // stranded in the registry would read 2 here).
    wait_until(
      "the retiring drain frame registered its linger parker",
      || executor.drain_linger_registrations.load(Ordering::SeqCst) >= 1,
    );
    wait_until("the lingering drainer's idle budget expired", || {
      executor.drain_linger_expiries.load(Ordering::SeqCst) >= 1
    });
    assert_eq!(
      executor.parked_drivers.count.load(Ordering::SeqCst),
      1,
      "exactly the untargeted driver must remain parked after the linger expired"
    );
    assert!(
      !t2_done.load(Ordering::SeqCst),
      "D2 must still be parked after the lingering drainer expired"
    );

    // Teardown: release D2 as well.
    tx2.send(9usize).unwrap();
    futures::executor::block_on(task2);
    assert!(t2_done.load(Ordering::SeqCst));
    let _ = done_tx.send(());
  });

  match done_rx.recv_timeout(Duration::from_secs(10)) {
    Ok(()) => runner.join().unwrap(),
    Err(error) => panic!(
      "future-wake did not reach its own parked driver ({error}): the wake was misdirected or lost"
    ),
  }
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn multi_thread_cooperative_exit_hands_absorbed_wake_to_parked_driver() {
  // Miss-compensation invariant: a driver that exits `cooperative_block_on`
  // with queue work remaining must hand the wake on because it may have
  // absorbed a `wake_one` permit meant for that work. The SOLE pool worker
  // is parked as a cooperative driver, a runnable is pushed without a wake,
  // and the test thread forces a ready future through the cooperative branch.
  // Exit compensation is the ONLY mechanism left that can wake the parked
  // worker to drain the runnable.
  use std::sync::mpsc;
  use std::time::Duration;

  let (done_tx, done_rx) = mpsc::channel();
  let runner = std::thread::spawn(move || {
    let metrics = Arc::new(RuntimeMetrics::default());
    let options = RuntimeOptions {
      flavor: RuntimeFlavor::MultiThread,
      worker_threads: 1,
      max_blocking_tasks: 1,
      thread_name_prefix: "wake-compensate".to_string(),
      park_deadline: None,
      drain_linger: DEFAULT_DRAIN_LINGER,
    };
    let executor = Arc::new(MultiThreadExecutor::new(&options, metrics).unwrap());

    // Park the sole worker as a cooperative driver awaiting a gate.
    let (gate_tx, gate_rx) = oneshot::channel::<()>();
    let td_exec = Arc::clone(&executor);
    let td_body = async move {
      let mut inner = std::pin::pin!(async move {
        gate_rx.await.unwrap();
      });
      td_exec.block_on(inner.as_mut());
    };
    let sched = Arc::clone(&executor);
    let (td_runnable, td_task) = async_task::spawn(td_body, move |r| sched.schedule(r));
    executor.schedule(td_runnable);
    wait_until("the sole driver parked", || {
      executor.parked_drivers.count.load(Ordering::SeqCst) == 1
    });

    // Strand a runnable: pushed RAW, so no wake accompanies it, and the
    // sole worker is parked-as-drainer, so `ensure_drainer` cannot help.
    let (ran_tx, ran_rx) = mpsc::channel::<()>();
    let sched_stranded = Arc::clone(&executor);
    let (stranded_runnable, stranded_task) = async_task::spawn(
      async move {
        ran_tx.send(()).unwrap();
      },
      move |r| sched_stranded.schedule(r),
    );
    executor.metrics.runnable_scheduled(); // keep the raw push's accounting balanced
    executor.push_fifo_raw(stranded_runnable);
    stranded_task.detach();

    // Drive a ready future through the cooperative branch on THIS thread
    // (fake on-pool marker, as in the executor-scoping test). Its first
    // poll is Ready, so the loop performs no work itself -- only the exit
    // compensation can hand the queued runnable to the parked driver.
    {
      let _on_pool = OnPoolWorkerGuard::enter(executor.id);
      let mut ready = std::pin::pin!(async {});
      executor.block_on(ready.as_mut());
    }

    ran_rx
      .recv_timeout(Duration::from_secs(5))
      .expect("exit compensation must wake the parked driver to run the stranded queued runnable");

    // Teardown: release the parked driver.
    gate_tx.send(()).unwrap();
    futures::executor::block_on(td_task);
    let _ = done_tx.send(());
  });

  match done_rx.recv_timeout(Duration::from_secs(10)) {
    Ok(()) => runner.join().unwrap(),
    Err(error) => panic!("cooperative-exit miss compensation failed ({error})"),
  }
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn cooperative_exit_compensates_blocking_only_residue() {
  use std::sync::mpsc;

  struct Controlled {
    ready: Arc<AtomicBool>,
    entered: Option<mpsc::Sender<()>>,
  }

  impl Future for Controlled {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<()> {
      if let Some(entered) = self.entered.take() {
        entered.send(()).unwrap();
      }
      if self.ready.load(Ordering::SeqCst) {
        Poll::Ready(())
      } else {
        Poll::Pending
      }
    }
  }

  let options = RuntimeOptions {
    flavor: RuntimeFlavor::MultiThread,
    worker_threads: 2,
    max_blocking_tasks: 1,
    thread_name_prefix: "blocking-exit-compensation".to_string(),
    park_deadline: None,
    drain_linger: DEFAULT_DRAIN_LINGER,
  };
  let executor =
    Arc::new(MultiThreadExecutor::new(&options, Arc::new(RuntimeMetrics::default())).unwrap());
  let ready = Arc::new(AtomicBool::new(false));
  let (entered_tx, entered_rx) = mpsc::channel();
  let (returned_tx, returned_rx) = mpsc::channel();
  let (release_tx, release_rx) = mpsc::channel();
  let task_exec = Arc::clone(&executor);
  let task_ready = Arc::clone(&ready);
  let scheduler = Arc::clone(&executor);
  let (runnable, task) = async_task::spawn(
    async move {
      let mut future = std::pin::pin!(Controlled {
        ready: task_ready,
        entered: Some(entered_tx)
      });
      task_exec.block_on(future.as_mut());
      returned_tx.send(()).unwrap();
      release_rx.recv().unwrap();
    },
    move |runnable| scheduler.schedule(runnable),
  );
  executor.schedule(runnable);
  entered_rx.recv_timeout(Duration::from_secs(10)).unwrap();

  // The cooperative frame must be PARKED (registered) before the timer task
  // is scheduled, so that schedule's wake targets the frame instead of
  // spawning a second drainer. A second drainer would later LINGER as a
  // registered blocking-capable parker, and `wake_one_blocking` prefers the
  // most recently parked candidate: on a starved runner (observed on the
  // Windows CI) the linger parker absorbs the blocking wake below, the
  // drainer services the job, and the frame -- whose exit compensation is
  // the subject under test -- sleeps in its timer-bounded park until the
  // 120s heap timer, far past any sane recv bound.
  wait_until("the cooperative frame parked", || {
    executor.parked_drivers.count.load(Ordering::SeqCst) == 1
  });

  let timer_exec = Arc::clone(&executor);
  let timer_scheduler = Arc::clone(&executor);
  let (timer_runnable, timer_task) = async_task::spawn(
    async move {
      heap_sleep(&timer_exec, Instant::now() + Duration::from_secs(120)).await;
    },
    move |runnable| timer_scheduler.schedule(runnable),
  );
  executor.schedule(timer_runnable);
  wait_until("the dedicated timekeeper parked", || {
    executor
      .timers
      .inner
      .lock()
      .unwrap()
      .timekeeper_parker
      .is_some()
  });
  // Re-parked after running the timer runnable: the blocking wake below
  // must find the frame registered (the sole candidate), so the frame
  // absorbs the wake, observes its ready future, and its EXIT COMPENSATION
  // services the blocking-only residue.
  wait_until(
    "the cooperative frame re-parked in its timer-bounded park",
    || executor.parked_drivers.count.load(Ordering::SeqCst) == 1,
  );

  ready.store(true, Ordering::SeqCst);
  let (blocking_tx, blocking_rx) = mpsc::channel();
  let blocking = executor.schedule_blocking(move || {
    blocking_tx.send(()).unwrap();
  });
  // Generous hang-detector bounds, not latency assertions: starved CI
  // runners (msys2 CLANG64) can stall a woken thread for whole seconds.
  blocking_rx
    .recv_timeout(Duration::from_secs(10))
    .expect("blocking-only residue must be serviced by a Rayon worker");
  returned_rx
    .recv_timeout(Duration::from_secs(10))
    .expect("the cooperative frame must observe its ready future and return after the absorbed blocking wake");
  release_tx.send(()).unwrap();
  futures::executor::block_on(task);
  futures::executor::block_on(blocking).unwrap();
  executor.shutdown_timers();
  futures::executor::block_on(timer_task);
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn cooperative_exit_compensation_does_not_start_blocking_after_stop() {
  let options = RuntimeOptions {
    flavor: RuntimeFlavor::MultiThread,
    worker_threads: 2,
    max_blocking_tasks: 1,
    thread_name_prefix: "stopped-exit-compensation".to_string(),
    park_deadline: None,
    drain_linger: DEFAULT_DRAIN_LINGER,
  };
  let executor =
    Arc::new(MultiThreadExecutor::new(&options, Arc::new(RuntimeMetrics::default())).unwrap());
  let ran = Arc::new(AtomicBool::new(false));
  let blocking_ran = Arc::clone(&ran);

  // Keep schedule_blocking from starting a Rayon drainer so the stop flag can
  // become observable while this job remains queued, matching the original
  // begin_shutdown ordering window exactly.
  executor
    .active_drainers
    .store(executor.max_drainers, Ordering::SeqCst);
  let blocking = executor.schedule_blocking(move || {
    blocking_ran.store(true, Ordering::SeqCst);
  });
  assert!(!executor.blocking_queue.lock().unwrap().is_empty());

  executor.stop.begin_shutdown();
  executor.compensate_queued_work_wake(true);
  let ran_after_stop = ran.load(Ordering::SeqCst);

  executor.active_drainers.store(0, Ordering::SeqCst);
  executor.begin_shutdown();
  let blocking_result = futures::executor::block_on(blocking);

  assert!(
    !ran_after_stop,
    "exit compensation started queued blocking work after stop"
  );
  assert!(
    blocking_result.is_err(),
    "shutdown must cancel the queued blocking job"
  );
}
