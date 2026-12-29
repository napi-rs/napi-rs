use super::*;

#[test]
fn multi_thread_block_on_does_not_park_pool_worker() {
  // A task that calls `block_on` on a future that needs pool-scheduled blocking
  // work must not park its worker: once every worker parks this way, none is
  // left to run the blocking jobs that they await.
  use std::sync::Barrier;
  use std::time::Duration;

  run_within(Duration::from_secs(10), move || {
    let executor = multi_thread_executor("rd1-test", 2, 2);

    let task_count = 2usize;
    // Every task must be polled on its own pool worker before any of them parks
    // in `block_on`, so that a regression deadlocks every time.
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
        exec.block_on(inner.as_mut());
      };
      let task = spawn_on(&executor, body);
      tasks.push(task);
    }

    for task in tasks {
      futures::executor::block_on(task);
    }
  })
  .expect("MultiThread block_on deadlocked: pool workers parked waiting on pool-scheduled work");
}

#[test]
fn multi_thread_block_on_from_caller_thread_receives_pool_produced_value() {
  // The caller is not a pool worker, so `block_on` takes the parking branch
  // while a pool worker produces the awaited value. That task is gated on a
  // oneshot, and the gate opens only after the caller's first poll has returned
  // `Pending`, so the completion has to reach the parked caller through the
  // cross-thread wake.
  use std::sync::mpsc;
  use std::time::Duration;

  // Reports that the caller is parked, but only after a `Pending` poll: by then
  // `block_on`'s waker is registered on the task, so the gate may open.
  struct CallerProbe {
    task: Task<usize>,
    parked_tx: Option<mpsc::Sender<()>>,
  }
  impl Future for CallerProbe {
    type Output = usize;
    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<usize> {
      let poll = Pin::new(&mut self.task).poll(cx);
      if poll.is_pending()
        && let Some(tx) = self.parked_tx.take()
      {
        let _ = tx.send(());
      }
      poll
    }
  }

  run_within(Duration::from_secs(10), move || {
    let executor = multi_thread_executor("rd10-caller", 2, 2);

    // Its first poll on a pool worker registers the gate's waker and returns
    // `Pending`. Opening the gate reschedules it through `schedule` and
    // `ensure_drainer`.
    let (gate_tx, gate_rx) = oneshot::channel::<usize>();
    let task = spawn_on(&executor, async move {
      gate_rx.await.expect("gate sender dropped")
    });

    // Opens the gate only after the caller has parked.
    let (parked_tx, parked_rx) = mpsc::channel::<()>();
    let releaser = std::thread::spawn(move || {
      if parked_rx.recv().is_ok() {
        let _ = gate_tx.send(42usize);
      }
    });

    // This thread is not a pool worker, so `block_on` parks it and does not
    // drive the queue.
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
  })
  .expect(
    "non-pool block_on did not receive the pool-produced value: the cross-thread wake path stalled",
  );
}

#[test]
fn multi_thread_block_on_wakes_parked_driver_after_workers_park() {
  // A pool-worker task may park in `block_on` before the work that will wake it
  // is scheduled. Once every pool worker is parked this way, `ensure_drainer`
  // cannot spawn a replacement, because the parked workers still count as
  // active drainers. A later `schedule()` must therefore wake a parked driver
  // to run the runnable.
  use std::sync::Barrier;
  use std::time::Duration;

  run_within(Duration::from_secs(10), move || {
    let executor = multi_thread_executor("rd1-park", 2, 2);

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
        // A child whose wake goes through `schedule()`: oneshot waker, child
        // runnable, `schedule`, `ensure_drainer`.
        let child_task = spawn_on(&exec, async move { rx.await.unwrap() });
        let mut inner = std::pin::pin!(async move {
          assert_eq!(child_task.await, 9usize);
        });
        exec.block_on(inner.as_mut());
      };
      let task = spawn_on(&executor, body);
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
  })
  .expect("parked pool drivers missed a post-park schedule wake");
}

#[test]
fn multi_thread_future_wake_targets_its_own_parked_driver() {
  // A future's wake must reach the driver that awaits it, not some parked
  // driver. D1 parks first, on rx1, and D2 after it, on rx2. Completing rx1
  // must wake D1: a wake routed through the registry, which pops the most
  // recently parked driver, would wake D2 and leave D1 parked for good.
  use std::time::Duration;

  run_within(Duration::from_secs(10), move || {
    let executor = multi_thread_executor("wake-target", 2, 2);

    let (tx1, rx1) = oneshot::channel::<usize>();
    let (tx2, rx2) = oneshot::channel::<usize>();
    let t1_done = Arc::new(AtomicBool::new(false));
    let t2_done = Arc::new(AtomicBool::new(false));

    // T1 parks first, awaiting rx1.
    let t1_exec = Arc::clone(&executor);
    let t1_flag = Arc::clone(&t1_done);
    let t1_body = async move {
      let mut inner = std::pin::pin!(async move {
        assert_eq!(rx1.await.unwrap(), 7usize);
      });
      t1_exec.block_on(inner.as_mut());
      t1_flag.store(true, Ordering::SeqCst);
    };
    let task1 = spawn_on(&executor, t1_body);
    wait_until("driver 1 parked", || {
      executor.parked_drivers.count.load(Ordering::SeqCst) == 1
    });

    // T2 parks second. Its runnable is pushed straight onto the queue, because
    // the `wake_one` in `schedule` could pop the parked D1, and a drainer is
    // spawned for it on the free second worker.
    let t2_exec = Arc::clone(&executor);
    let t2_flag = Arc::clone(&t2_done);
    let t2_body = async move {
      let mut inner = std::pin::pin!(async move {
        assert_eq!(rx2.await.unwrap(), 9usize);
      });
      t2_exec.block_on(inner.as_mut());
      t2_flag.store(true, Ordering::SeqCst);
    };
    let (runnable2, task2) = task_on(&executor, t2_body);
    executor.metrics.runnable_scheduled(); // keep the raw push's accounting balanced
    executor.push_fifo_raw(runnable2);
    executor.ensure_drainer();
    wait_until("driver 2 parked", || {
      executor.parked_drivers.count.load(Ordering::SeqCst) == 2
    });

    // Complete D1's future. The wake must land on D1, which owns rx1's waker,
    // not on the more recently parked D2.
    tx1.send(7usize).unwrap();
    wait_until("T1 completed via its own driver's wake", || {
      t1_done.load(Ordering::SeqCst)
    });
    futures::executor::block_on(task1);
    assert!(
      !t2_done.load(Ordering::SeqCst),
      "D2 must still be parked: its future was never completed"
    );
    // After T1 retires, D1's drain frame lingers, and its linger parker joins
    // D2 in the registry for the idle budget. The count is not monotonic: it
    // reads 1 between the deregistration of the cooperative parker and the
    // registration of the linger parker, then 2, then 1 again. So waiting for
    // `count == 1` proves nothing. Wait for the test counters of `drain`
    // instead: the linger parker must register, and its budget must expire.
    // `drain_linger_expiries` is incremented only after it has deregistered,
    // and no work is left to start another episode, so exactly D2 remains. A
    // stranded linger parker would read 2 here.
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

    // Release D2 as well.
    tx2.send(9usize).unwrap();
    futures::executor::block_on(task2);
    assert!(t2_done.load(Ordering::SeqCst));
  })
  .expect("future-wake did not reach its own parked driver: the wake was misdirected or lost");
}

#[test]
fn multi_thread_cooperative_exit_hands_absorbed_wake_to_parked_driver() {
  // A driver that leaves `cooperative_block_on` with work still queued must
  // pass the wake on, because it may have absorbed a `wake_one` permit meant
  // for that work. The sole pool worker is parked as a cooperative driver, a
  // runnable is pushed without a wake, and this thread drives a ready future
  // through the cooperative branch, so only the exit compensation can wake the
  // worker for the runnable.
  use std::sync::mpsc;
  use std::time::Duration;

  run_within(Duration::from_secs(10), move || {
    let executor = multi_thread_executor("wake-compensate", 1, 1);

    // Park the sole worker as a cooperative driver awaiting a gate.
    let (gate_tx, gate_rx) = oneshot::channel::<()>();
    let td_exec = Arc::clone(&executor);
    let td_body = async move {
      let mut inner = std::pin::pin!(async move {
        gate_rx.await.unwrap();
      });
      td_exec.block_on(inner.as_mut());
    };
    let td_task = spawn_on(&executor, td_body);
    wait_until("the sole driver parked", || {
      executor.parked_drivers.count.load(Ordering::SeqCst) == 1
    });

    // Strand a runnable: pushed straight onto the queue it has no wake, and the
    // parked sole worker counts as a drainer, so `ensure_drainer` cannot help.
    let (ran_tx, ran_rx) = mpsc::channel::<()>();
    let (stranded_runnable, stranded_task) = task_on(&executor, async move {
      ran_tx.send(()).unwrap();
    });
    executor.metrics.runnable_scheduled(); // keep the raw push's accounting balanced
    executor.push_fifo_raw(stranded_runnable);
    stranded_task.detach();

    // The first poll of this future is Ready, so the loop does no work itself,
    // and only the exit compensation can pass the queued runnable to the parked
    // driver.
    {
      let _on_pool = OnPoolWorkerGuard::enter(executor.id);
      let mut ready = std::pin::pin!(async {});
      executor.block_on(ready.as_mut());
    }

    ran_rx
      .recv_timeout(Duration::from_secs(5))
      .expect("exit compensation must wake the parked driver to run the stranded queued runnable");

    // Release the parked driver.
    gate_tx.send(()).unwrap();
    futures::executor::block_on(td_task);
  })
  .expect("cooperative-exit miss compensation failed");
}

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

  let executor = multi_thread_executor("blocking-exit-compensation", 2, 1);
  let ready = Arc::new(AtomicBool::new(false));
  let (entered_tx, entered_rx) = mpsc::channel();
  let (returned_tx, returned_rx) = mpsc::channel();
  let (release_tx, release_rx) = mpsc::channel();
  let task_exec = Arc::clone(&executor);
  let task_ready = Arc::clone(&ready);
  let task = spawn_on(&executor, async move {
    let mut future = std::pin::pin!(Controlled {
      ready: task_ready,
      entered: Some(entered_tx)
    });
    task_exec.block_on(future.as_mut());
    returned_tx.send(()).unwrap();
    release_rx.recv().unwrap();
  });
  entered_rx.recv_timeout(Duration::from_secs(10)).unwrap();

  // The cooperative frame must be parked before the timer task is scheduled, so
  // that the wake goes to it and starts no second drainer. A second drainer
  // would linger as a blocking-capable parker, and `wake_one_blocking` prefers
  // the most recently parked one: on a starved runner (seen on Windows CI) it
  // then absorbs the blocking wake below and services the job, and the frame,
  // whose exit compensation is under test, sleeps until the 120 s heap timer.
  wait_until("the cooperative frame parked", || {
    executor.parked_drivers.count.load(Ordering::SeqCst) == 1
  });

  let timer_exec = Arc::clone(&executor);
  let timer_task = spawn_on(&executor, async move {
    heap_sleep(&timer_exec, Instant::now() + Duration::from_secs(120)).await;
  });
  wait_until("the dedicated timekeeper parked", || {
    executor
      .timers
      .inner
      .lock()
      .unwrap()
      .timekeeper_parker
      .is_some()
  });
  // The frame parks again after the timer runnable. The blocking wake below
  // must find it registered, as the only candidate: it absorbs the wake, sees
  // its future ready, and its exit compensation services the blocking job that
  // is left.
  wait_until(
    "the cooperative frame re-parked in its timer-bounded park",
    || executor.parked_drivers.count.load(Ordering::SeqCst) == 1,
  );

  ready.store(true, Ordering::SeqCst);
  let (blocking_tx, blocking_rx) = mpsc::channel();
  let blocking = executor.schedule_blocking(move || {
    blocking_tx.send(()).unwrap();
  });
  // Hang detectors, not latency assertions: a starved CI runner can stall a
  // woken thread for whole seconds.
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

#[test]
fn cooperative_exit_compensation_does_not_start_blocking_after_stop() {
  let executor = multi_thread_executor("stopped-exit-compensation", 2, 1);
  let ran = Arc::new(AtomicBool::new(false));
  let blocking_ran = Arc::clone(&ran);

  // Keep `schedule_blocking` from starting a Rayon drainer, so that the stop
  // flag becomes observable while this job is still queued, as it does in
  // `begin_shutdown`.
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
