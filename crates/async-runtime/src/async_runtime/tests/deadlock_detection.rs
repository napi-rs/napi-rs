use super::*;

// ---- Self-detecting block_on deadlocks -------------------------------------
// Five deadlock-detection shapes are pinned here: (1) a threadless CurrentThread
// park decision with no pending wake panics with the typed diagnostic; (2) a
// self-waking future (the PendThenReady shape) must NOT panic -- the panic
// lives at the PARK DECISION, not at Pending-return; (3) an
// armed deadline fires on a genuinely dead cooperative MT park; (4) runtime
// progress RESETS the deadline instead of firing; (5) the
// foreign/napi whole-build park is excluded from the deadline entirely.

#[cfg(napi_runtime_os_threads)]
struct ReadyAfterOwnerLanePublication {
  dependency: BlockingDependency,
  ready: Arc<AtomicBool>,
}

#[cfg(napi_runtime_os_threads)]
impl Future for ReadyAfterOwnerLanePublication {
  type Output = ();

  fn poll(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<()> {
    if self.ready.load(Ordering::SeqCst) {
      Poll::Ready(())
    } else {
      // This shape publishes on every pending poll and never retires; the
      // owner-lane assertions read the state, not the token.
      let mut published = PublishedBlockingDependencies::default();
      record_blocking_dependency(&mut published, self.dependency);
      Poll::Pending
    }
  }
}

#[cfg(panic = "unwind")]
#[test]
fn current_thread_threadless_park_with_no_pending_wake_panics_with_typed_diagnostic() {
  // Shape (1): on a threadless build a CT park decision with an empty queue
  // and no wake token pending is a PROVABLE deadlock (no other thread exists
  // to deliver the wake) -- `block_on` must panic immediately with the typed
  // `BlockOnDeadlock` diagnostic instead of parking forever. The workload
  // runs on a child thread bounded by recv_timeout so a missing detection
  // (a hang) fails the test rather than wedging the suite.
  use std::sync::mpsc;

  let (done_tx, done_rx) = mpsc::channel();
  let runner = std::thread::spawn(move || {
    let metrics = Arc::new(RuntimeMetrics::default());
    // Native stand-in for the threadless wasm build; no deadline because the
    // certain case is not timing-based.
    let executor = Arc::new(CurrentThreadExecutor::with_detection(metrics, true, None));

    let payload = catch_unwind(AssertUnwindSafe(|| {
      let mut future = std::pin::pin!(NeverReady);
      executor.block_on(future.as_mut());
    }))
    .expect_err("a threadless park with an empty queue and no pending wake must panic");
    let diagnostic = payload
      .downcast_ref::<BlockOnDeadlock>()
      .expect("the panic payload must be the typed BlockOnDeadlock diagnostic");
    assert_eq!(diagnostic.kind, BlockOnDeadlockKind::CurrentThreadCertain);
    assert_eq!(
      diagnostic.park_deadline, None,
      "the certain case carries no deadline"
    );
    let message = diagnostic.to_string();
    assert!(
      message.contains("block_on") && message.contains("JS"),
      "the diagnostic must name the block_on-awaiting-JS hazard, got: {message}"
    );
    let _ = done_tx.send(());
  });

  match done_rx.recv_timeout(Duration::from_secs(10)) {
    Ok(()) => runner.join().unwrap(),
    Err(error) => panic!(
      "threadless CurrentThread park did not self-detect ({error}): block_on parked (or failed) instead of panicking with the diagnostic"
    ),
  }
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn current_thread_threadless_self_waking_pending_future_does_not_panic() {
  // Shape (2), pinning panic-at-PARK-DECISION: a future that returns
  // `Pending` but wakes itself synchronously during the poll leaves
  // a wake token pending, so the loop must consume the token and re-poll --
  // NOT panic -- even on a threadless build. "Pending returned" alone is
  // never a deadlock.
  use std::sync::mpsc;

  struct PendThenReady {
    polls: usize,
  }
  impl Future for PendThenReady {
    type Output = ();
    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
      self.polls += 1;
      if self.polls >= 2 {
        Poll::Ready(())
      } else {
        cx.waker().wake_by_ref();
        Poll::Pending
      }
    }
  }

  let (done_tx, done_rx) = mpsc::channel();
  let runner = std::thread::spawn(move || {
    let metrics = Arc::new(RuntimeMetrics::default());
    let executor = Arc::new(CurrentThreadExecutor::with_detection(metrics, true, None));
    let mut future = std::pin::pin!(PendThenReady { polls: 0 });
    executor.block_on(future.as_mut());
    assert_eq!(
      future.polls, 2,
      "the self-woken future must have been re-polled to completion"
    );
    let _ = done_tx.send(());
  });

  match done_rx.recv_timeout(Duration::from_secs(10)) {
    Ok(()) => runner.join().unwrap(),
    Err(error) => panic!(
      "a self-waking Pending future must complete without panicking on a threadless build ({error})"
    ),
  }
}

#[cfg(all(napi_runtime_os_threads, panic = "unwind"))]
#[test]
fn current_thread_native_park_deadline_fires_with_typed_diagnostic() {
  // Threaded CT is NOT provably dead at the park decision (another OS thread
  // could deliver a wake later), so detection there is deadline-based and
  // opt-in. A park that outlives the armed deadline with ZERO runtime
  // progress must panic with the typed diagnostic.
  use std::sync::mpsc;

  let (done_tx, done_rx) = mpsc::channel();
  let runner = std::thread::spawn(move || {
    let metrics = Arc::new(RuntimeMetrics::default());
    let executor = Arc::new(CurrentThreadExecutor::with_detection(
      metrics,
      false,
      Some(Duration::from_millis(50)),
    ));

    let payload = catch_unwind(AssertUnwindSafe(|| {
      let mut future = std::pin::pin!(NeverReady);
      executor.block_on(future.as_mut());
    }))
    .expect_err("a dead native CT park must fire the armed deadline");
    let diagnostic = payload
      .downcast_ref::<BlockOnDeadlock>()
      .expect("typed payload");
    assert_eq!(diagnostic.kind, BlockOnDeadlockKind::CurrentThreadDeadline);
    assert_eq!(diagnostic.park_deadline, Some(Duration::from_millis(50)));
    // Teardown inside the bounded window: a wedged executor drop must fail
    // the recv below loudly, not hang the final join silently.
    drop(executor);
    let _ = done_tx.send(());
  });

  match done_rx.recv_timeout(Duration::from_secs(10)) {
    Ok(()) => join_within(
      "the CT deadline-fire runner exits after teardown",
      runner,
      Duration::from_secs(30),
    ),
    Err(error) => panic!("native CurrentThread park deadline did not fire ({error})"),
  }
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn current_thread_native_park_deadline_resets_on_runtime_progress() {
  // PROGRESS-BASED RESET, CT side: metrics advancing while parked means the
  // runtime is alive (e.g. a slow JS plugin with other
  // work proceeding), so the deadline must re-arm instead of firing.
  // Progress is injected by advancing the very counter the reset reads --
  // the exact seam, isolated from wake delivery (production advances it via
  // real runnable polls).
  //
  // Deadline/cadence ratio: the reset is only exercised when at least one
  // tick lands inside EVERY armed window, so the window must dwarf the
  // injector thread's worst-case scheduling stall. On starved CI hosts
  // (GitHub macOS runners: ~3 heavily oversubscribed cores) a 30ms sleep
  // can overshoot past a 60ms window, leaving one window with zero
  // progress -- which IS a deadline fire by design. Ticks every ~25ms
  // against a 1s window tolerate a ~975ms stall while the park is still
  // held across multiple full windows, so the repeated RE-ARM (not merely
  // the first arm) is what keeps the park alive.
  use std::sync::mpsc;

  let deadline = Duration::from_millis(1000);
  let metrics = Arc::new(RuntimeMetrics::default());
  let executor = Arc::new(CurrentThreadExecutor::with_detection(
    Arc::clone(&metrics),
    false,
    Some(deadline),
  ));

  let (value_tx, value_rx) = oneshot::channel::<usize>();
  let (done_tx, done_rx) = mpsc::channel();
  let runner = std::thread::spawn(move || {
    let mut output = None;
    {
      let mut future = std::pin::pin!(async {
        output = Some(value_rx.await.unwrap());
      });
      executor.block_on(future.as_mut());
    }
    assert_eq!(output, Some(9));
    // Teardown inside the bounded window (see `join_within`).
    drop(executor);
    let _ = done_tx.send(());
  });

  // Hold the park across several full deadline windows, every one
  // containing many injected progress ticks, then deliver the (legitimately
  // late) wake. The loop is elapsed-based so an oversleeping iteration
  // extends the hold (more windows) instead of thinning the tick supply,
  // and the final tick lands at most one iteration before the wake.
  let hold_until = Instant::now() + deadline * 5 / 2;
  while Instant::now() < hold_until {
    std::thread::sleep(Duration::from_millis(25));
    metrics.runnable_polls.fetch_add(1, Ordering::Relaxed);
  }
  value_tx.send(9).unwrap();

  match done_rx.recv_timeout(Duration::from_secs(30)) {
    Ok(()) => join_within(
      "the CT deadline-reset runner exits after teardown",
      runner,
      Duration::from_secs(30),
    ),
    Err(error) => panic!(
      "a CT park with ongoing runtime progress fired its deadline or lost its wake ({error})"
    ),
  }
}

#[cfg(all(napi_runtime_os_threads, panic = "unwind"))]
#[test]
fn multi_thread_cooperative_park_past_deadline_with_no_progress_panics_with_typed_diagnostic() {
  // Shape (3): the MT deadline applies to the DriverParker inside
  // `cooperative_block_on`. Run the cooperative branch directly on this
  // thread with the test-only on-pool marker so the panic is observable as
  // a typed payload without rayon in between.
  use std::sync::mpsc;

  let (done_tx, done_rx) = mpsc::channel();
  let runner = std::thread::spawn(move || {
    let options = RuntimeOptions {
      flavor: RuntimeFlavor::MultiThread,
      worker_threads: 1,
      max_blocking_tasks: 1,
      thread_name_prefix: "deadline-fire".to_string(),
      park_deadline: Some(Duration::from_millis(50)),
      drain_linger: DEFAULT_DRAIN_LINGER,
    };
    let executor =
      Arc::new(MultiThreadExecutor::new(&options, Arc::new(RuntimeMetrics::default())).unwrap());

    let payload = {
      let _on_pool = OnPoolWorkerGuard::enter(executor.id);
      catch_unwind(AssertUnwindSafe(|| {
        let mut future = std::pin::pin!(NeverReady);
        executor.block_on(future.as_mut());
      }))
      .expect_err("a dead cooperative park must fire the armed deadline")
    };
    let diagnostic = payload
      .downcast_ref::<BlockOnDeadlock>()
      .expect("typed payload");
    assert_eq!(
      diagnostic.kind,
      BlockOnDeadlockKind::MultiThreadCooperativeDeadline
    );
    assert_eq!(diagnostic.park_deadline, Some(Duration::from_millis(50)));
    let message = diagnostic.to_string();
    assert!(
      message.contains("block_on"),
      "diagnostic must name the hazard, got: {message}"
    );
    assert_eq!(
      executor.parked_drivers.count.load(Ordering::SeqCst),
      0,
      "the firing driver must deregister itself before panicking"
    );
    // Teardown inside the bounded window (see `join_within`).
    drop(executor);
    let _ = done_tx.send(());
  });

  match done_rx.recv_timeout(Duration::from_secs(10)) {
    Ok(()) => join_within(
      "the MT deadline-fire runner exits after executor teardown",
      runner,
      Duration::from_secs(30),
    ),
    Err(error) => panic!("MT cooperative park deadline did not fire ({error})"),
  }
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn multi_thread_cooperative_park_deadline_resets_on_executor_progress() {
  // Shape (4), MT side of the progress reset: a legitimately slow wake under
  // an armed deadline must NOT fire while the executor's
  // metrics keep advancing. Topology: the sole worker is parked as a
  // cooperative driver (real pool thread, real DriverParker park); the test
  // injects progress ticks across several full deadline windows, then
  // delivers the late wake.
  //
  // Deadline/cadence ratio: one tick must land inside EVERY armed window,
  // so the window must dwarf the injector thread's worst-case scheduling
  // stall -- on starved CI hosts (GitHub macOS runners: ~3 heavily
  // oversubscribed cores) a 30ms sleep can overshoot past a 60ms window,
  // and a full window with zero progress IS a deadline fire by design.
  // Ticks every ~25ms against a 1s window tolerate a ~975ms stall while
  // still holding the park across multiple full windows, proving the
  // repeated RE-ARM rather than a single lucky first window.
  use std::sync::mpsc;

  let (done_tx, done_rx) = mpsc::channel();
  let runner = std::thread::spawn(move || {
    let deadline = Duration::from_millis(1000);
    let metrics = Arc::new(RuntimeMetrics::default());
    let options = RuntimeOptions {
      flavor: RuntimeFlavor::MultiThread,
      worker_threads: 1,
      max_blocking_tasks: 1,
      thread_name_prefix: "deadline-reset".to_string(),
      park_deadline: Some(deadline),
      drain_linger: DEFAULT_DRAIN_LINGER,
    };
    let executor = Arc::new(MultiThreadExecutor::new(&options, Arc::clone(&metrics)).unwrap());

    // Park the sole worker as a cooperative driver awaiting a gate (same
    // topology as the miss-compensation test).
    let (gate_tx, gate_rx) = oneshot::channel::<usize>();
    let td_exec = Arc::clone(&executor);
    let completed = Arc::new(AtomicBool::new(false));
    let td_flag = Arc::clone(&completed);
    let td_body = async move {
      let mut inner = std::pin::pin!(async move {
        assert_eq!(gate_rx.await.unwrap(), 9);
      });
      td_exec.block_on(inner.as_mut());
      td_flag.store(true, Ordering::SeqCst);
    };
    let sched = Arc::clone(&executor);
    let (td_runnable, td_task) = async_task::spawn(td_body, move |r| sched.schedule(r));
    executor.schedule(td_runnable);
    wait_until("the sole driver parked", || {
      executor.parked_drivers.count.load(Ordering::SeqCst) == 1
    });

    // Outlive the armed deadline several times over, with every window
    // containing many injected progress ticks (the counter the reset
    // reads). Elapsed-based so an oversleeping iteration extends the hold
    // instead of thinning the tick supply, and the final tick lands at
    // most one iteration before the late wake below.
    let hold_until = Instant::now() + deadline * 5 / 2;
    while Instant::now() < hold_until {
      std::thread::sleep(Duration::from_millis(25));
      metrics.runnable_polls.fetch_add(1, Ordering::Relaxed);
    }
    assert!(
      !completed.load(Ordering::SeqCst),
      "the driver must still be parked awaiting its late wake"
    );
    gate_tx.send(9).unwrap();
    futures::executor::block_on(td_task);
    assert!(
      completed.load(Ordering::SeqCst),
      "the late wake must complete the parked driver"
    );
    // Teardown inside the bounded window (see `join_within`).
    drop(executor);
    let _ = done_tx.send(());
  });

  match done_rx.recv_timeout(Duration::from_secs(30)) {
    Ok(()) => join_within(
      "the MT deadline-reset runner exits after executor teardown",
      runner,
      Duration::from_secs(30),
    ),
    Err(error) => panic!(
      "an MT cooperative park with ongoing executor progress fired its deadline or lost its wake ({error})"
    ),
  }
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn multi_thread_foreign_block_on_long_park_is_excluded_from_deadline() {
  // Shape (5): the foreign/napi caller thread parks in
  // `futures::executor::block_on` for the ENTIRE build -- the normal
  // production shape. Even with an aggressively short deadline armed and
  // ZERO executor progress for many windows, that park must never fire.
  use std::sync::mpsc;

  let (done_tx, done_rx) = mpsc::channel();
  let runner = std::thread::spawn(move || {
    let options = RuntimeOptions {
      flavor: RuntimeFlavor::MultiThread,
      worker_threads: 2,
      max_blocking_tasks: 2,
      thread_name_prefix: "foreign-exempt".to_string(),
      park_deadline: Some(Duration::from_millis(40)),
      drain_linger: DEFAULT_DRAIN_LINGER,
    };
    let executor =
      Arc::new(MultiThreadExecutor::new(&options, Arc::new(RuntimeMetrics::default())).unwrap());

    let (value_tx, value_rx) = oneshot::channel::<usize>();
    let waker_thread = std::thread::spawn(move || {
      // Well past several deadline windows, with zero executor progress.
      std::thread::sleep(Duration::from_millis(300));
      let _ = value_tx.send(7);
    });

    let started = Instant::now();
    let mut output = None;
    {
      let mut future = std::pin::pin!(async {
        output = Some(value_rx.await.unwrap());
      });
      // This (non-pool) thread takes the parking branch: exempt by design.
      executor.block_on(future.as_mut());
    }
    assert_eq!(output, Some(7));
    assert!(
      started.elapsed() >= Duration::from_millis(250),
      "the park must genuinely have outlived the 40ms deadline many times over"
    );
    waker_thread.join().unwrap();
    // Teardown inside the bounded window: this test was one of the silent
    // wedges on the Windows CI runners -- every assertion above had
    // passed, so the hang lived in the unbounded residue (executor drop /
    // thread teardown). Keep that phase inside the loud bounds.
    drop(executor);
    let _ = done_tx.send(());
  });

  match done_rx.recv_timeout(Duration::from_secs(10)) {
    Ok(()) => join_within(
      "the exempt foreign-park runner exits after executor teardown",
      runner,
      Duration::from_secs(30),
    ),
    Err(error) => {
      panic!("the exempt foreign-thread whole-build park fired or lost its wake ({error})")
    }
  }
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn multi_thread_wake_delivered_at_deadline_expiry_edge_is_not_reported_as_deadlock() {
  // Deadline-expiry wake race, pinned DETERMINISTICALLY via the expiry test
  // hook instead of a wall-clock lottery. Interleaving:
  //   (1) the cooperative park's deadline expires with genuinely zero
  //       progress (nothing else touches the executor before the park);
  //   (2) BEFORE the driver's expiry decision runs -- parker STILL
  //       REGISTERED -- a scheduler queues a blocking job; its `wake_one`
  //       pops this parker, stores the permit and reports the wake as
  //       DELIVERED (so no drainer is spawned). The wake was counted as
  //       delivered TO US, so the post-deregister permit re-check is the
  //       first-line catch; queued work and the enqueue counters in the
  //       fingerprint are further backstops;
  //   (3) the expiry decision runs. It must treat the permit as a wake, run
  //       the job (which sends the gate), and complete the awaited future
  //       instead of reporting `BlockOnDeadlock`.
  use std::sync::mpsc;

  let (done_tx, done_rx) = mpsc::channel();
  let runner = std::thread::spawn(move || {
    let options = RuntimeOptions {
      flavor: RuntimeFlavor::MultiThread,
      worker_threads: 1,
      max_blocking_tasks: 1,
      thread_name_prefix: "edge-wake".to_string(),
      park_deadline: Some(Duration::from_millis(40)),
      drain_linger: DEFAULT_DRAIN_LINGER,
    };
    let executor =
      Arc::new(MultiThreadExecutor::new(&options, Arc::new(RuntimeMetrics::default())).unwrap());

    // Until the racing job sends this gate, the awaited future is Pending.
    let (gate_tx, gate_rx) = oneshot::channel::<usize>();
    // (registered_before_wake, registered_after_wake) observed by the hook.
    let (hook_saw_tx, hook_saw_rx) = mpsc::channel::<(usize, usize)>();

    let hook_exec = Arc::clone(&executor);
    DEADLINE_EXPIRY_TEST_HOOK.with(|slot| {
      *slot.borrow_mut() = Some(Box::new(move || {
        let before = hook_exec.parked_drivers.count.load(Ordering::SeqCst);
        // The racing schedule: pushes the job, then `wake_one` pops the
        // still-registered parker (permit stored, wake counted as
        // delivered, no drainer).
        let handle = hook_exec.schedule_blocking(move || {
          let _ = gate_tx.send(5usize);
          0usize
        });
        drop(handle); // result unobserved; the gate send is the signal
        let after = hook_exec.parked_drivers.count.load(Ordering::SeqCst);
        hook_saw_tx.send((before, after)).unwrap();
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
    // Clear the hook slot BEFORE any assert can panic: a hook left
    // installed captures an executor Arc, and dropping the last executor
    // Arc from a TLS destructor at thread exit is loader-lock hostile on
    // Windows (see the LOADER-LOCK RULE at `WorkerTlsDropAction`).
    DEADLINE_EXPIRY_TEST_HOOK.with(|slot| drop(slot.borrow_mut().take()));
    assert_eq!(
      output,
      Some(5),
      "the edge-delivered wake's job must have run and completed the future"
    );

    let (before, after) = hook_saw_rx.recv().expect("the expiry hook must have fired");
    assert_eq!(
      before, 1,
      "the hook must observe the parker STILL registered (race window)"
    );
    assert_eq!(
      after, 0,
      "the racing wake_one must have popped the parker (wake DELIVERED)"
    );
    // Teardown inside the bounded window (see `join_within`).
    drop(executor);
    let _ = done_tx.send(());
  });

  match done_rx.recv_timeout(Duration::from_secs(10)) {
    Ok(()) => join_within(
      "the expiry-edge-wake runner exits after executor teardown",
      runner,
      Duration::from_secs(30),
    ),
    Err(error) => panic!(
      "a wake delivered at the deadline-expiry edge was reported as a deadlock or lost ({error})"
    ),
  }
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn multi_thread_blocking_enqueue_between_queue_recheck_and_verdict_is_not_reported_as_deadlock() {
  // Enqueue/fingerprint invariant: both runnable and blocking submissions
  // must advance the progress fingerprint at ENQUEUE. A blocking submission
  // landing after `has_queued_work()` but before the final fingerprint read
  // has already pushed deliverable work, while its wake targets an EMPTY
  // parked-driver registry. Only `blocking_tasks_scheduled` makes that work
  // visible to the verdict. DEADLINE_VERDICT_TEST_HOOK deterministically
  // fires in this window on the driver thread:
  //   * `active_drainers` is saturated so `ensure_drainer` cannot start the
  //     job on the real worker -- `blocking_tasks_started` provably cannot
  //     advance behind our back;
  //   * the enqueue counter must therefore save the healthy park.
  use std::sync::mpsc;

  let (done_tx, done_rx) = mpsc::channel();
  let runner = std::thread::spawn(move || {
    let options = RuntimeOptions {
      flavor: RuntimeFlavor::MultiThread,
      worker_threads: 1,
      max_blocking_tasks: 1,
      thread_name_prefix: "verdict-blocking".to_string(),
      park_deadline: Some(Duration::from_millis(40)),
      drain_linger: DEFAULT_DRAIN_LINGER,
    };
    let executor =
      Arc::new(MultiThreadExecutor::new(&options, Arc::new(RuntimeMetrics::default())).unwrap());
    executor
      .active_drainers
      .store(executor.max_drainers, Ordering::SeqCst);

    // Until the racing job sends this gate, the awaited future is Pending.
    let (gate_tx, gate_rx) = oneshot::channel::<usize>();
    // Registry size observed by the hook (must be 0: already deregistered,
    // so no permit can possibly be delivered for this enqueue).
    let (hook_saw_tx, hook_saw_rx) = mpsc::channel::<usize>();

    let hook_exec = Arc::clone(&executor);
    DEADLINE_VERDICT_TEST_HOOK.with(|slot| {
      *slot.borrow_mut() = Some(Box::new(move || {
        let handle = hook_exec.schedule_blocking(move || {
          let _ = gate_tx.send(11usize);
          0usize
        });
        drop(handle); // result unobserved; the gate send is the signal
        hook_saw_tx
          .send(hook_exec.parked_drivers.count.load(Ordering::SeqCst))
          .unwrap();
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
    assert_eq!(
      output,
      Some(11),
      "the enqueued job must have been run by the surviving driver via run_one"
    );

    let registered_at_hook = hook_saw_rx
      .recv()
      .expect("the verdict hook must have fired");
    assert_eq!(
      registered_at_hook, 0,
      "the hook fires post-deregister: no permit can be delivered, only the fingerprint's          enqueue counter can catch this submission"
    );
    executor.active_drainers.store(0, Ordering::SeqCst);
    let _ = done_tx.send(());
  });

  match done_rx.recv_timeout(Duration::from_secs(10)) {
    Ok(()) => runner.join().unwrap(),
    Err(error) => panic!(
      "a blocking enqueue landing between the queue re-check and the verdict was reported as a deadlock or lost ({error})"
    ),
  }
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn multi_thread_cross_thread_publication_epoch_at_final_verdict_prevents_deadlock() {
  // Publish only through the deadlock-admission protocol after every legacy
  // final check. No runnable, blocking job, permit, timer, or metrics
  // fingerprint changes, so only the synchronized publication epoch can
  // prevent the false verdict. The future observes a separate test flag on
  // its next poll; that flag is deliberately not a scheduler wake source.
  use std::sync::mpsc;

  struct ReadyAfterPublication(Arc<AtomicBool>);

  impl Future for ReadyAfterPublication {
    type Output = ();

    fn poll(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<()> {
      if self.0.load(Ordering::SeqCst) {
        Poll::Ready(())
      } else {
        Poll::Pending
      }
    }
  }

  let (done_tx, done_rx) = mpsc::channel();
  let runner = std::thread::spawn(move || {
    let options = RuntimeOptions {
      flavor: RuntimeFlavor::MultiThread,
      worker_threads: 1,
      max_blocking_tasks: 1,
      thread_name_prefix: "final-verdict-publication".to_string(),
      park_deadline: Some(Duration::from_millis(40)),
      drain_linger: DEFAULT_DRAIN_LINGER,
    };
    let executor =
      Arc::new(MultiThreadExecutor::new(&options, Arc::new(RuntimeMetrics::default())).unwrap());

    let ready = Arc::new(AtomicBool::new(false));
    let baseline_fingerprint = executor.metrics.progress_fingerprint();
    let baseline_publications = executor.deadlock_state.publications();
    let (hook_saw_tx, hook_saw_rx) = mpsc::channel::<(u64, bool, bool, bool, bool, usize)>();
    let hook_exec = Arc::clone(&executor);
    let hook_ready = Arc::clone(&ready);
    DEADLINE_FINAL_VERDICT_TEST_HOOK.with(|slot| {
      *slot.borrow_mut() = Some(Box::new(move || {
        let publication_executor = Arc::clone(&hook_exec);
        std::thread::spawn(move || {
          let mut admission = publication_executor
            .begin_deadlock_admission()
            .expect("the deadline detector must enable admission accounting");
          hook_ready.store(true, Ordering::SeqCst);
          admission.mark_published();
        })
        .join()
        .unwrap();
        hook_saw_tx
          .send((
            hook_exec.deadlock_state.publications(),
            !hook_exec.has_queued_runnable(),
            hook_exec
              .blocking_queue
              .lock()
              .unwrap_or_else(std::sync::PoisonError::into_inner)
              .is_empty(),
            hook_exec.next_timer_deadline().is_none(),
            hook_exec.metrics.progress_fingerprint() == baseline_fingerprint,
            hook_exec.parked_drivers.count.load(Ordering::SeqCst),
          ))
          .unwrap();
      }));
    });

    let _on_pool = OnPoolWorkerGuard::enter(executor.id);
    let mut future = std::pin::pin!(ReadyAfterPublication(ready));
    assert_eq!(
      executor.block_on(future.as_mut()),
      BlockOnOutcome::Completed,
      "the publication epoch must veto the first verdict and permit the next poll"
    );
    let (
      publications,
      runnable_queue_empty,
      blocking_queue_empty,
      timer_heap_empty,
      fingerprint_unchanged,
      parked_drivers,
    ) = hook_saw_rx
      .recv()
      .expect("the final-verdict hook must have fired");
    assert_eq!(
      publications,
      baseline_publications
        .checked_add(1)
        .expect("test publication epoch must not overflow"),
      "the cross-thread admission must publish exactly one epoch"
    );
    assert!(
      runnable_queue_empty,
      "the publication test must not queue a runnable"
    );
    assert!(
      blocking_queue_empty,
      "the publication test must not queue blocking work"
    );
    assert!(
      timer_heap_empty,
      "the publication test must not register a timer"
    );
    assert!(
      fingerprint_unchanged,
      "ordinary metrics progress must not veto the publication-only verdict"
    );
    assert_eq!(
      parked_drivers, 0,
      "the publication must land after the cooperative parker was deregistered"
    );
    let _ = done_tx.send(());
  });

  match done_rx.recv_timeout(Duration::from_secs(10)) {
    Ok(()) => runner.join().unwrap(),
    Err(error) => panic!(
      "a publication-only cross-thread admission was not observed by the final verdict ({error})"
    ),
  }
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn multi_thread_selected_owner_handoff_before_unpark_vetoes_gated_deadlock() {
  // The exact owner lane is saturated and reserved while the cooperative
  // driver parks. At expiry, release selects that driver and publishes its
  // handoff, then pauses before unpark. The driver reaches the gated verdict
  // with no queue, timer, metric, or ordinary publication change. The
  // exact-owner publication boundary must serialize the final check. The
  // hook then consumes the ordinary permit and renews the lane reservation,
  // leaving only the pending-handoff predicate to veto the false deadlock.
  use std::sync::mpsc;

  let executor = multi_thread_executor(
    1,
    Some(Duration::from_millis(40)),
    "deadline-selected-handoff",
  );
  let owner = executor.fresh_owner_token();
  executor.active_blocking_owners.register(owner);
  executor
    .active_blocking
    .store(executor.max_blocking, Ordering::SeqCst);

  let ready = Arc::new(AtomicBool::new(false));
  let (reservation_ready_tx, reservation_ready_rx) = mpsc::channel();
  let (release_reservation_tx, release_reservation_rx) = mpsc::channel();
  let (selected_tx, selected_rx) = mpsc::channel();
  let (allow_unpark_tx, allow_unpark_rx) = mpsc::channel();
  let (released_tx, released_rx) = mpsc::channel();
  let (renewed_tx, renewed_rx) = mpsc::channel();
  let release_executor = Arc::clone(&executor);
  let renewal_executor = Arc::clone(&executor);
  let release_ready = Arc::clone(&ready);
  let releaser = std::thread::spawn(move || {
    let reservation =
      OwnerLaneReservation::try_acquire(&release_executor.active_blocking_owners, owner)
        .expect("the synthetic exact-owner lane must start reserved");
    reservation_ready_tx.send(()).unwrap();
    OWNER_HANDOFF_SELECTED_TEST_HOOK.with(|slot| {
      *slot.borrow_mut() = Some(Box::new(move || {
        selected_tx.send(()).unwrap();
        allow_unpark_rx.recv().unwrap();
        let renewed = renewal_executor
          .active_blocking_owners
          .reserve(owner)
          .expect("the released exact-owner lane must be reservable before unpark");
        release_ready.store(true, Ordering::SeqCst);
        renewed_tx.send(renewed).unwrap();
      }));
    });
    release_reservation_rx.recv().unwrap();
    released_tx
      .send(release_executor.release_owner_lane_and_wake(reservation))
      .unwrap();
  });
  reservation_ready_rx
    .recv_timeout(Duration::from_secs(2))
    .expect("the exact-owner reservation must be established before the park");

  let baseline_fingerprint = executor.metrics.progress_fingerprint();
  let baseline_publications = executor.deadlock_state.publications();
  let expiry_executor = Arc::clone(&executor);
  DEADLINE_EXPIRY_TEST_HOOK.with(|slot| {
    *slot.borrow_mut() = Some(Box::new(move || {
      release_reservation_tx.send(()).unwrap();
      selected_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("reservation release must select the still-registered exact-owner driver");
      assert_eq!(
        expiry_executor.parked_drivers.count.load(Ordering::SeqCst),
        0,
        "handoff selection must remove the driver before pausing ahead of unpark"
      );
    }));
  });

  let verdict_executor = Arc::clone(&executor);
  let verdict_ready = Arc::clone(&ready);
  DEADLINE_SYNCHRONIZED_STOP_TEST_HOOK.with(|slot| {
    *slot.borrow_mut() = Some(Box::new(move || {
      assert!(
        verdict_executor.active_blocking_owners.is_available(owner),
        "reservation release must publish lane availability before handoff selection"
      );
      assert!(!verdict_executor.has_queued_runnable());
      assert!(
        verdict_executor
          .blocking_queue
          .lock()
          .unwrap_or_else(std::sync::PoisonError::into_inner)
          .is_empty()
      );
      assert!(verdict_executor.next_timer_deadline().is_none());
      assert!(
        verdict_executor.metrics.progress_fingerprint() == baseline_fingerprint,
        "ordinary metrics progress must not save the selected-handoff verdict"
      );
      assert_eq!(
        verdict_executor.deadlock_state.publications(),
        baseline_publications
      );
      assert!(
        !verdict_ready.load(Ordering::SeqCst),
        "the selected handoff must still be paused before unpark at the gated verdict"
      );
      allow_unpark_tx.send(()).unwrap();
    }));
  });
  let exact_owner_executor = Arc::clone(&executor);
  DEADLINE_EXACT_OWNER_VERDICT_TEST_HOOK.with(|slot| {
    *slot.borrow_mut() = Some(Box::new(move |parker| {
      assert!(
        parker.consume_permit(),
        "the selected handoff must unpark before exact-owner final predicates run"
      );
      assert!(
        parker.has_owner_handoff(),
        "consuming the ordinary permit must leave the exact-owner handoff pending"
      );
      assert!(
        !exact_owner_executor
          .active_blocking_owners
          .is_available(owner),
        "the renewed reservation must prevent lane availability from saving the verdict"
      );
    }));
  });

  {
    let _on_pool = OnPoolWorkerGuard::enter(executor.id);
    let _owner = BlockingOwnerGuard::enter(Some(owner));
    let mut future = std::pin::pin!(ReadyAfterOwnerLanePublication {
      dependency: BlockingDependency {
        job: BlockingJobId(u64::MAX - 80),
        owner: Some(owner)
      },
      ready: Arc::clone(&ready),
    });
    assert_eq!(
      executor.block_on(future.as_mut()),
      BlockOnOutcome::Completed
    );
  }
  assert!(
    released_rx
      .recv_timeout(Duration::from_secs(2))
      .expect("the selected handoff publication must finish"),
    "reservation release must have selected the cooperative driver"
  );
  let renewed = renewed_rx
    .recv_timeout(Duration::from_secs(2))
    .expect("the selected handoff must renew the owner reservation before unpark");
  releaser.join().unwrap();

  executor.active_blocking_owners.release(owner, renewed);
  executor.active_blocking.store(0, Ordering::SeqCst);
  executor.active_blocking_owners.unregister(owner);
  executor.begin_shutdown();
  executor.wait_until_scheduler_idle();
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn multi_thread_owner_release_after_parker_deregistration_vetoes_gated_deadlock() {
  // Release begins only after the deadline path has deregistered its parker
  // and completed every legacy final check. No targeted wake or ordinary
  // scheduler publication can save the verdict; the synchronized exact-owner
  // availability predicate must observe the released lane.
  use std::sync::mpsc;

  let executor = multi_thread_executor(
    1,
    Some(Duration::from_millis(40)),
    "deadline-owner-no-parker",
  );
  let owner = executor.fresh_owner_token();
  executor.active_blocking_owners.register(owner);
  executor
    .active_blocking
    .store(executor.max_blocking, Ordering::SeqCst);

  let ready = Arc::new(AtomicBool::new(false));
  let (reservation_ready_tx, reservation_ready_rx) = mpsc::channel();
  let (release_reservation_tx, release_reservation_rx) = mpsc::channel();
  let (released_tx, released_rx) = mpsc::channel();
  let release_executor = Arc::clone(&executor);
  let release_ready = Arc::clone(&ready);
  let releaser = std::thread::spawn(move || {
    let reservation =
      OwnerLaneReservation::try_acquire(&release_executor.active_blocking_owners, owner)
        .expect("the synthetic exact-owner lane must start reserved");
    reservation_ready_tx.send(()).unwrap();
    release_reservation_rx.recv().unwrap();
    let woke = release_executor.release_owner_lane_and_wake(reservation);
    release_ready.store(true, Ordering::SeqCst);
    released_tx.send(woke).unwrap();
  });
  reservation_ready_rx
    .recv_timeout(Duration::from_secs(2))
    .expect("the exact-owner reservation must be established before the park");

  let baseline_fingerprint = executor.metrics.progress_fingerprint();
  let baseline_publications = executor.deadlock_state.publications();
  let verdict_executor = Arc::clone(&executor);
  DEADLINE_FINAL_VERDICT_TEST_HOOK.with(|slot| {
    *slot.borrow_mut() = Some(Box::new(move || {
      assert_eq!(
        verdict_executor.parked_drivers.count.load(Ordering::SeqCst),
        0,
        "the release must begin only after deadline deregistration"
      );
      release_reservation_tx.send(()).unwrap();
      assert!(
        !released_rx
          .recv_timeout(Duration::from_secs(2))
          .expect("the no-parker owner release must finish"),
        "no registered parker may receive the released owner lane"
      );
      assert!(verdict_executor.active_blocking_owners.is_available(owner));
      assert!(!verdict_executor.has_queued_runnable());
      assert!(
        verdict_executor
          .blocking_queue
          .lock()
          .unwrap_or_else(std::sync::PoisonError::into_inner)
          .is_empty()
      );
      assert!(verdict_executor.next_timer_deadline().is_none());
      assert!(
        verdict_executor.metrics.progress_fingerprint() == baseline_fingerprint,
        "ordinary metrics progress must not save the no-parker release verdict"
      );
      assert_eq!(
        verdict_executor.deadlock_state.publications(),
        baseline_publications
      );
    }));
  });

  {
    let _on_pool = OnPoolWorkerGuard::enter(executor.id);
    let _owner = BlockingOwnerGuard::enter(Some(owner));
    let mut future = std::pin::pin!(ReadyAfterOwnerLanePublication {
      dependency: BlockingDependency {
        job: BlockingJobId(u64::MAX - 81),
        owner: Some(owner)
      },
      ready: Arc::clone(&ready),
    });
    assert_eq!(
      executor.block_on(future.as_mut()),
      BlockOnOutcome::Completed
    );
  }
  releaser.join().unwrap();

  executor.active_blocking.store(0, Ordering::SeqCst);
  executor.active_blocking_owners.unregister(owner);
  executor.begin_shutdown();
  executor.wait_until_scheduler_idle();
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn multi_thread_shutdown_stop_precedes_abort_wake_at_gated_deadlock_verdict() {
  // Pin the shutdown race after the final verdict gate has closed:
  //   1. an accepted task is pending, so shutdown abort must wake it;
  //   2. a cooperative block_on reaches its deadline and pauses while
  //      holding the closed verdict gate;
  //   3. shutdown publishes generation stop, transitions
  //      Running -> Stopping, then its abort wake blocks entering scheduler
  //      admission behind that gate;
  //   4. the gated final verdict must observe stop and return Stopped,
  //      reopening the gate so the abort wake and shutdown can finish.
  //
  // Before stop was published by the controller transition, step 3 blocked
  // inside abort before executor shutdown could set it. The driver then saw
  // empty queues and emitted a false BlockOnDeadlock.
  use std::sync::mpsc;

  let controller = Arc::new(RuntimeController::new());
  controller
    .configure(RuntimeOptions {
      flavor: RuntimeFlavor::MultiThread,
      worker_threads: 2,
      max_blocking_tasks: 1,
      thread_name_prefix: "shutdown-gated-verdict".to_string(),
      park_deadline: Some(Duration::from_millis(40)),
      drain_linger: DEFAULT_DRAIN_LINGER,
    })
    .expect("the shutdown race test configuration must be accepted");

  let backend = controller.backend();
  let RuntimeExecutor::MultiThread(executor) = &backend.executor else {
    panic!("the configured backend must be MultiThread");
  };
  let executor_id = executor.id;
  let weak_executor = Arc::downgrade(executor);
  drop(backend);

  let (task_polled_tx, task_polled_rx) = mpsc::channel();
  let task = controller
    .try_spawn(async move {
      task_polled_tx.send(()).unwrap();
      std::future::pending::<()>().await;
    })
    .unwrap_or_else(|_| panic!("the pending task must be accepted before shutdown"));
  task_polled_rx
    .recv_timeout(Duration::from_secs(2))
    .expect("the accepted task must publish an abortable pending waker");

  let (gate_closed_tx, gate_closed_rx) = mpsc::channel();
  let (release_verdict_tx, release_verdict_rx) = mpsc::channel();
  let (driver_result_tx, driver_result_rx) = mpsc::channel();
  let driver_controller = Arc::clone(&controller);
  let driver = std::thread::spawn(move || {
    DEADLINE_GATED_VERDICT_TEST_HOOK.with(|slot| {
      *slot.borrow_mut() = Some(Box::new(move || {
        gate_closed_tx.send(()).unwrap();
        release_verdict_rx.recv().unwrap();
      }));
    });

    let _on_pool = OnPoolWorkerGuard::enter(executor_id);
    let mut pending = std::pin::pin!(NeverReady);
    let result = catch_unwind(AssertUnwindSafe(|| {
      driver_controller.block_on(pending.as_mut())
    }));
    let result = match result {
      Ok(outcome) => Ok(outcome),
      Err(payload) => {
        let was_deadlock = payload.downcast_ref::<BlockOnDeadlock>().is_some();
        discard_panic_payload(payload);
        Err(was_deadlock)
      }
    };
    driver_result_tx.send(result).unwrap();
  });

  gate_closed_rx
    .recv_timeout(Duration::from_secs(2))
    .expect("the cooperative driver must pause with the verdict gate closed");

  let (abort_blocked_tx, abort_blocked_rx) = mpsc::channel();
  let (shutdown_result_tx, shutdown_result_rx) = mpsc::channel();
  let shutdown_controller = Arc::clone(&controller);
  let shutdown = std::thread::spawn(move || {
    DEADLOCK_CLOSED_GATE_ADMISSION_TEST_HOOK.with(|slot| {
      *slot.borrow_mut() = Some(Box::new(move || {
        abort_blocked_tx.send(()).unwrap();
      }));
    });
    shutdown_result_tx
      .send(shutdown_controller.shutdown())
      .unwrap();
  });

  abort_blocked_rx
    .recv_timeout(Duration::from_secs(2))
    .expect("the accepted task's abort wake must reach the closed verdict gate");
  let lifecycle_is_stopping = {
    let state = controller
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    matches!(&state.lifecycle, RuntimeLifecycle::Stopping(_))
  };
  let stop_was_published = weak_executor
    .upgrade()
    .is_some_and(|executor| executor.stop.publication_guard().is_stopping());

  release_verdict_tx.send(()).unwrap();

  let driver_result = driver_result_rx
    .recv_timeout(Duration::from_secs(2))
    .expect("the gated driver must resolve after observing shutdown");
  let shutdown_result = shutdown_result_rx
    .recv_timeout(Duration::from_secs(5))
    .expect("shutdown must finish after the verdict gate reopens");
  // Both threads have sent their results; what remains is teardown (and on
  // the shutdown thread, the controller's `wait_for_all_workers` already
  // completed inside `shutdown()`). This test was one of the silent wedges
  // on the Windows CI runners -- bound the residue loudly.
  join_within(
    "the gated cooperative driver exits after teardown",
    driver,
    Duration::from_secs(30),
  );
  join_within(
    "the shutdown thread exits after teardown",
    shutdown,
    Duration::from_secs(30),
  );

  assert!(
    lifecycle_is_stopping,
    "the abort wake must occur after Running -> Stopping"
  );
  assert!(
    stop_was_published,
    "generation stop must be visible before shutdown invokes accepted-task aborts"
  );
  assert_eq!(
    driver_result,
    Ok(BlockOnOutcome::Stopped),
    "shutdown must not be reported as a gated BlockOnDeadlock"
  );
  shutdown_result.unwrap();
  assert!(
    futures::executor::block_on(task).is_err(),
    "the accepted pending task must resolve as cancelled"
  );
}

#[cfg(all(napi_runtime_os_threads, panic = "unwind"))]
#[test]
fn multi_thread_gated_verdict_linearizes_before_shutdown_publication() {
  // Complement the publication-wins race above. The verdict owns both its
  // admission gate and the stop-publication mutex before shutdown starts.
  // Shutdown reaches the lifecycle -> publication edge but cannot mutate
  // Running -> Stopping until the verdict finishes its synchronized checks.
  use std::sync::mpsc;

  let controller = Arc::new(RuntimeController::new());
  controller
    .configure(RuntimeOptions {
      flavor: RuntimeFlavor::MultiThread,
      worker_threads: 2,
      max_blocking_tasks: 1,
      thread_name_prefix: "verdict-before-shutdown".to_string(),
      park_deadline: Some(Duration::from_millis(40)),
      drain_linger: DEFAULT_DRAIN_LINGER,
    })
    .expect("the verdict-first test configuration must be accepted");

  let backend = controller.backend();
  let RuntimeExecutor::MultiThread(executor) = &backend.executor else {
    panic!("the configured backend must be MultiThread");
  };
  let executor_id = executor.id;
  drop(backend);

  let (verdict_locked_tx, verdict_locked_rx) = mpsc::channel();
  let (release_verdict_tx, release_verdict_rx) = mpsc::channel();
  let (driver_result_tx, driver_result_rx) = mpsc::channel();
  let driver_controller = Arc::clone(&controller);
  let driver = std::thread::spawn(move || {
    DEADLINE_SYNCHRONIZED_STOP_TEST_HOOK.with(|slot| {
      *slot.borrow_mut() = Some(Box::new(move || {
        verdict_locked_tx.send(()).unwrap();
        release_verdict_rx.recv().unwrap();
      }));
    });

    let _on_pool = OnPoolWorkerGuard::enter(executor_id);
    let mut pending = std::pin::pin!(NeverReady);
    let result = catch_unwind(AssertUnwindSafe(|| {
      driver_controller.block_on(pending.as_mut())
    }));
    let result = match result {
      Ok(outcome) => Ok(outcome),
      Err(payload) => {
        let was_deadlock = payload.downcast_ref::<BlockOnDeadlock>().is_some();
        discard_panic_payload(payload);
        Err(was_deadlock)
      }
    };
    driver_result_tx.send(result).unwrap();
  });

  verdict_locked_rx
    .recv_timeout(Duration::from_secs(2))
    .expect("the verdict must hold the synchronized stop-publication guard");

  let (shutdown_waiting_tx, shutdown_waiting_rx) = mpsc::channel();
  let (shutdown_result_tx, shutdown_result_rx) = mpsc::channel();
  let shutdown_controller = Arc::clone(&controller);
  let shutdown = std::thread::spawn(move || {
    BEFORE_GENERATION_STOP_PUBLICATION_LOCK_TEST_HOOK.with(|slot| {
      *slot.borrow_mut() = Some(Box::new(move || {
        shutdown_waiting_tx.send(()).unwrap();
      }));
    });
    shutdown_result_tx
      .send(shutdown_controller.shutdown())
      .unwrap();
  });

  shutdown_waiting_rx
    .recv_timeout(Duration::from_secs(2))
    .expect("shutdown must reach the lifecycle-to-publication lock edge");
  let early_shutdown = shutdown_result_rx
    .recv_timeout(Duration::from_millis(100))
    .ok();
  let shutdown_was_blocked = early_shutdown.is_none();
  release_verdict_tx.send(()).unwrap();

  let driver_result = driver_result_rx
    .recv_timeout(Duration::from_secs(2))
    .expect("the verdict-first driver must finish after release");
  let shutdown_result = early_shutdown.unwrap_or_else(|| {
    shutdown_result_rx
      .recv_timeout(Duration::from_secs(5))
      .expect("shutdown must finish after the verdict releases publication")
  });
  driver.join().unwrap();
  shutdown.join().unwrap();

  assert!(
    shutdown_was_blocked,
    "shutdown must not mutate and retire the Running lifecycle while the verdict owns publication"
  );
  assert_eq!(
    driver_result,
    Err(true),
    "a verdict that linearizes before shutdown must retain the typed deadlock"
  );
  shutdown_result.unwrap();
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn multi_thread_deadlock_panic_hook_can_submit_scheduler_work() {
  if run_in_subprocess(
    multi_thread_deadlock_panic_hook_can_submit_scheduler_work,
    "a panic-hook scheduler submission must not deadlock the verdict gate",
  ) {
    let executor = multi_thread_executor(1, Some(Duration::from_millis(40)), "deadlock-panic-hook");
    // Keep the synthetic cooperative driver from arming a Rayon drainer. The
    // hook only needs to prove that scheduler admission returns.
    executor
      .active_drainers
      .store(executor.max_drainers, Ordering::SeqCst);

    let hook_returned = Arc::new(AtomicBool::new(false));
    let hook_flag = Arc::clone(&hook_returned);
    let hook_executor = Arc::clone(&executor);
    let previous_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |_| {
      let handle = hook_executor.schedule_blocking(|| ());
      drop(handle);
      hook_flag.store(true, Ordering::SeqCst);
    }));

    let _on_pool = OnPoolWorkerGuard::enter(executor.id);
    let result = catch_unwind(AssertUnwindSafe(|| {
      let mut pending = std::pin::pin!(std::future::pending::<()>());
      executor.block_on(pending.as_mut());
    }));
    std::panic::set_hook(previous_hook);

    let payload = result.expect_err("the synthetic cooperative park must reach its deadline");
    assert!(
      payload.downcast_ref::<BlockOnDeadlock>().is_some(),
      "the deadline must retain its structured diagnostic"
    );
    assert!(
      hook_returned.load(Ordering::SeqCst),
      "the panic hook's scheduler submission must return before unwind"
    );

    executor.active_drainers.store(0, Ordering::SeqCst);
    executor.begin_shutdown();
    executor.wait_until_scheduler_idle();
  }
}

// The PARK_DEADLINE_ENV parse (unset/zero/garbage => disabled) lives in
// the embedding host's env-resolution pipeline together with the read
// itself; its tests live there.

// `BlockOnDeadlock::multi_thread_cooperative` only exists where the
// MultiThread machinery is compiled in.
#[cfg(napi_runtime_os_threads)]
#[test]
fn block_on_deadlock_panic_payload_surfaces_through_join_error() {
  // A deadline firing inside a spawned task's poll unwinds into the spawn
  // wrapper's catch_unwind and becomes a JoinError; the typed diagnostic's
  // message must survive that trip (JoinError::from_panic downcasts it), or
  // the build error would read "async runtime task panicked" with no clue.
  let diagnostic = BlockOnDeadlock::multi_thread_cooperative(Duration::from_millis(75));
  let expected = diagnostic.to_string();
  let payload: Box<dyn Any + Send> = Box::new(diagnostic);
  assert_eq!(JoinError::from_panic(&*payload).to_string(), expected);
}
