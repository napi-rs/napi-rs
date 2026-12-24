use super::*;

// ---- two-phase shutdown handshake ----------------------------------------
// `shutdown` is `begin_shutdown` + `finish_shutdown`, so every existing
// shutdown test above also covers the composition. These cover the window
// the split opens: phase 1 must return while work is still running, the
// poll must eventually answer `false`, a re-entered phase 1 must never
// wait, and every OPENED phase 1 must pair with exactly one
// `finish_shutdown` -- no more (the extra one is the orphan error) and no
// fewer (a racing `start` in the window must not turn a completed shutdown
// into an error).

#[cfg(napi_runtime_os_threads)]
#[test]
fn two_phase_shutdown_matches_single_call() {
  // The threaded WASI artifact enters shutdown from the JS thread, so phase
  // 1 has to come back while a blocking closure is still running; phase 2
  // then does exactly what the single call does once the closure retires.
  let controller = multi_thread_controller("two-phase-shutdown", 2, 1);
  let entered = Arc::new(AtomicBool::new(false));
  let release = Arc::new(AtomicBool::new(false));
  let job_entered = Arc::clone(&entered);
  let job_release = Arc::clone(&release);
  let handle = controller
    .try_spawn_blocking(move || {
      job_entered.store(true, Ordering::SeqCst);
      while !job_release.load(Ordering::SeqCst) {
        std::hint::spin_loop();
      }
      7usize
    })
    .unwrap_or_else(|_| panic!("running runtime must accept the blocking job"));
  while !entered.load(Ordering::SeqCst) {
    std::thread::yield_now();
  }

  assert!(
    controller
      .begin_shutdown()
      .expect("phase 1 on a running generation must be accepted"),
    "phase 1 must report the still-running blocking closure instead of waiting for it"
  );
  assert!(
    controller.runtime_work_pending(),
    "the parked closure holds its generation guard"
  );
  // Admission is closed by `backend_locked` the moment `Stopping` is
  // published; phase 1 adds no admission code of its own.
  let Err((error, _work)) = controller.try_spawn_blocking(|| 0usize) else {
    panic!("a submission between the phases must be rejected");
  };
  assert_eq!(
    error.to_string(),
    "the async runtime is stopped; call start before submitting work"
  );

  release.store(true, Ordering::SeqCst);
  let deadline = Instant::now() + Duration::from_secs(5);
  while controller.runtime_work_pending() {
    assert!(
      Instant::now() < deadline,
      "the released closure must retire and the poll must answer false"
    );
    std::thread::yield_now();
  }
  assert_eq!(
    futures::executor::block_on(handle).unwrap(),
    7usize,
    "the closure that phase 1 refused to wait for still delivers its result"
  );

  controller
    .finish_shutdown()
    .expect("phase 2 must complete the outstanding phase 1");
  {
    let state = controller
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    assert!(matches!(&state.lifecycle, RuntimeLifecycle::Stopped));
    assert!(
      state.draining.is_none(),
      "phase 2 must consume the phase-1 handoff"
    );
  }

  // The split leaves the restart path exactly as the single call does.
  controller.start().expect("a stopped runtime must restart");
  drop(controller.backend());
  controller
    .shutdown()
    .expect("the single call must still shut the restarted runtime down");
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn concurrent_shutdown_during_two_phase_still_reports_success() {
  // A `shutdown` from a second thread must still answer `Ok(())` while a
  // handshake is in flight, and neither thread may wedge the other. THIS
  // test pins the interleaving where the phase-1 OWNER drains: the
  // concurrent call is started from the owner's own
  // `AFTER_SHUTDOWN_DRAIN_TAKEN_TEST_HOOK`, i.e. after the handoff is out
  // of the state and before the owner waits, so the second thread provably
  // arrives at an already-taken handshake and must report the owner's
  // publication. The mirror image (the concurrent call drains, the owner
  // finishes afterwards) is
  // `phase_one_owner_finishes_after_a_concurrent_shutdown_drains`.
  let controller = Arc::new(multi_thread_controller("two-phase-concurrent", 2, 1));
  let entered = Arc::new(AtomicBool::new(false));
  let committed = Arc::new(AtomicBool::new(false));
  let job_entered = Arc::clone(&entered);
  let job_committed = Arc::clone(&committed);
  // The closure retires only once the concurrent call has committed, so the
  // owner's drain cannot run to completion before the second thread is in
  // flight: both are always overlapped, as before.
  let handle = controller
    .try_spawn_blocking(move || {
      job_entered.store(true, Ordering::SeqCst);
      while !job_committed.load(Ordering::SeqCst) {
        std::hint::spin_loop();
      }
      3usize
    })
    .unwrap_or_else(|_| panic!("running runtime must accept the blocking job"));
  wait_until("the blocking closure to park", || {
    entered.load(Ordering::SeqCst)
  });
  assert!(
    controller
      .begin_shutdown()
      .expect("phase 1 must be accepted")
  );

  let (concurrent_tx, concurrent_rx) = std::sync::mpsc::channel();
  let hook_controller = Arc::clone(&controller);
  let hook_committed = Arc::clone(&committed);
  let owner_took_the_drain = Arc::new(AtomicBool::new(false));
  let hook_took_the_drain = Arc::clone(&owner_took_the_drain);
  AFTER_SHUTDOWN_DRAIN_TAKEN_TEST_HOOK.with(|slot| {
    *slot.borrow_mut() = Some(Box::new(move || {
      hook_took_the_drain.store(true, Ordering::SeqCst);
      let concurrent = std::thread::spawn(move || {
        hook_committed.store(true, Ordering::SeqCst);
        hook_controller.shutdown()
      });
      concurrent_tx
        .send(concurrent)
        .expect("the test thread must still be waiting for the concurrent handle");
    }));
  });

  controller
    .finish_shutdown()
    .expect("phase 2 must complete the handshake");
  assert!(
    owner_took_the_drain.load(Ordering::SeqCst),
    "the phase-1 owner must be the thread that took the handoff"
  );
  concurrent_rx
    .recv()
    .expect("the hook must have started the concurrent shutdown")
    .join()
    .expect("the concurrent shutdown thread must not panic")
    .expect("a concurrent single-call shutdown must still succeed");

  assert_eq!(futures::executor::block_on(handle).unwrap(), 3usize);
  let state = controller
    .state
    .lock()
    .unwrap_or_else(std::sync::PoisonError::into_inner);
  assert!(matches!(&state.lifecycle, RuntimeLifecycle::Stopped));
  assert!(state.draining.is_none());
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn a_phase_one_during_the_in_flight_drain_answers_without_waiting() {
  // The handoff slot must never go empty while the join is still running.
  // `finish_shutdown` takes the backend out of the state and only then
  // waits; for the whole of that window the lifecycle still reads
  // `Stopping`. If the slot were left `None` there, a re-entering phase 1
  // would fall through to the lifecycle loop and PARK on `lifecycle_changed`
  // until the join it is racing publishes `Stopped` -- breaking the
  // documented "a `begin_shutdown` while one is outstanding never waits"
  // contract -- and `runtime_work_pending` would answer `false` about work
  // that is demonstrably still parked. On a host that drives both calls from
  // the same thread pool that the drained work needs, that park is a
  // deadlock.
  //
  // The probe is started from `AFTER_SHUTDOWN_DRAIN_TAKEN_TEST_HOOK`, i.e.
  // provably after the handoff has left the slot and before the finisher
  // waits, and the closure it must see is released only once the probe has
  // answered (or a bounded watchdog gives up), so a parking probe FAILS the
  // test instead of hanging it.
  let controller = Arc::new(multi_thread_controller("two-phase-inflight-drain", 2, 1));
  let entered = Arc::new(AtomicBool::new(false));
  let release = Arc::new(AtomicBool::new(false));
  let job_entered = Arc::clone(&entered);
  let job_release = Arc::clone(&release);
  let handle = controller
    .try_spawn_blocking(move || {
      job_entered.store(true, Ordering::SeqCst);
      while !job_release.load(Ordering::SeqCst) {
        std::hint::spin_loop();
      }
      11usize
    })
    .unwrap_or_else(|_| panic!("running runtime must accept the blocking job"));
  wait_until("the blocking closure to park", || {
    entered.load(Ordering::SeqCst)
  });
  assert!(
    controller
      .begin_shutdown()
      .expect("phase 1 must be accepted"),
    "the parked closure must be reported as live"
  );

  let (probe_tx, probe_rx) = std::sync::mpsc::channel();
  let hook_controller = Arc::clone(&controller);
  let hook_release = Arc::clone(&release);
  AFTER_SHUTDOWN_DRAIN_TAKEN_TEST_HOOK.with(|slot| {
    *slot.borrow_mut() = Some(Box::new(move || {
      let probe_controller = Arc::clone(&hook_controller);
      let probe = std::thread::spawn(move || {
        let pending = probe_controller.runtime_work_pending();
        (pending, probe_controller.begin_shutdown())
      });
      let watchdog = std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !probe.is_finished() && Instant::now() < deadline {
          std::thread::yield_now();
        }
        // Whether the probe answered BEFORE the drained closure retired is
        // the whole verdict: releasing afterwards would let a parked probe
        // be woken by the `Stopped` publication and look healthy.
        let answered_during_the_drain = probe.is_finished();
        hook_release.store(true, Ordering::SeqCst);
        (answered_during_the_drain, probe.join())
      });
      probe_tx
        .send(watchdog)
        .expect("the test thread must still be waiting for the probe handle");
    }));
  });

  controller
    .finish_shutdown()
    .expect("phase 2 must complete the outstanding phase 1");
  let (answered_during_the_drain, probe) = probe_rx
    .recv()
    .expect("the hook must have started the probe")
    .join()
    .expect("the watchdog thread must not panic");
  let (pending, verdict) = probe.expect("the probe thread must not panic");
  assert!(
    answered_during_the_drain,
    "a phase 1 re-entered during the in-flight drain must answer without waiting for the join"
  );
  assert!(
    pending,
    "the poll must still see the parked closure while the drain that is waiting for it runs"
  );
  assert!(
    verdict.expect("a phase 1 during the in-flight drain must be accepted"),
    "the re-entering phase 1 must report the parked closure as live"
  );

  assert_eq!(futures::executor::block_on(handle).unwrap(), 11usize);
  {
    let state = controller
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    assert!(matches!(&state.lifecycle, RuntimeLifecycle::Stopped));
    assert!(
      state.draining.is_none(),
      "publishing `Stopped` must retire the in-flight drain marker too"
    );
  }
  assert!(
    !controller.runtime_work_pending(),
    "a stopped runtime has no pending work"
  );

  controller.start().expect("a stopped runtime must restart");
  drop(controller.backend());
  controller
    .shutdown()
    .expect("the single call must still shut the restarted runtime down");
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn phase_one_owner_finishes_after_a_concurrent_shutdown_drains() {
  // The other half of the race above, hand-sequenced by a join: a
  // concurrent single-call `shutdown` takes the outstanding handoff AND
  // completes the whole shutdown, and only then does the thread that opened
  // phase 1 call its own phase 2. The runtime is already `Stopped`, so the
  // join that caller is owed has happened -- phase 2 owes it `Ok(())`, not
  // "shutdown was not started", whoever performed that join.
  let controller = Arc::new(multi_thread_controller("two-phase-owner-finish", 2, 1));
  let entered = Arc::new(AtomicBool::new(false));
  let release = Arc::new(AtomicBool::new(false));
  let job_entered = Arc::clone(&entered);
  let job_release = Arc::clone(&release);
  let handle = controller
    .try_spawn_blocking(move || {
      job_entered.store(true, Ordering::SeqCst);
      while !job_release.load(Ordering::SeqCst) {
        std::hint::spin_loop();
      }
      3usize
    })
    .unwrap_or_else(|_| panic!("running runtime must accept the blocking job"));
  wait_until("the blocking closure to park", || {
    entered.load(Ordering::SeqCst)
  });
  assert!(
    controller
      .begin_shutdown()
      .expect("phase 1 must be accepted"),
    "the parked closure must be reported as live"
  );

  let single_call = Arc::clone(&controller);
  let concurrent = std::thread::spawn(move || single_call.shutdown());
  release.store(true, Ordering::SeqCst);
  concurrent
    .join()
    .expect("the concurrent shutdown thread must not panic")
    .expect("a concurrent single-call shutdown must still succeed");
  {
    let state = controller
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    assert!(
      matches!(&state.lifecycle, RuntimeLifecycle::Stopped),
      "the concurrent call must have published the stop"
    );
    assert!(
      state.draining.is_none(),
      "the concurrent call must have consumed the phase-1 handoff"
    );
  }

  controller
    .finish_shutdown()
    .expect("the thread that began phase 1 must still be told its shutdown completed");
  assert_eq!(futures::executor::block_on(handle).unwrap(), 3usize);

  // Flipped with the idempotent model (it used to expect the orphan error
  // here): a phase 2 after a restart finds nothing outstanding, so it is a
  // no-op `Ok(())` -- and it must NOT adopt the generation the restart
  // published.
  controller.start().expect("a stopped runtime must restart");
  drop(controller.backend());
  controller
    .finish_shutdown()
    .expect("phase 2 after a restart is a no-op, not an error");
  {
    let state = controller
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    assert!(
      matches!(&state.lifecycle, RuntimeLifecycle::Running(_)),
      "the no-op phase 2 must not stop the restarted generation"
    );
  }
  controller
    .shutdown()
    .expect("the single call must still shut the restarted runtime down");
}

#[test]
fn begin_shutdown_twice_does_not_block() {
  // The host thread may re-enter the handshake from a turn it took between
  // the phases. A second phase 1 must answer from the outstanding one --
  // taking the `Stopping` arm instead would park this thread on the condvar
  // forever, so a regression hangs this test rather than failing it. It
  // also OPENS nothing -- and, flipped with the idempotent model, the second
  // phase 2 is no longer an orphan error: the stop it was asked to complete
  // has been completed, so it answers `Ok(())`.
  let controller = current_thread_controller("two-phase-reentrant-begin");
  drop(controller.backend());

  assert!(
    !controller
      .begin_shutdown()
      .expect("phase 1 on an idle generation must be accepted"),
    "an idle generation has nothing for the host to wait for"
  );
  {
    let state = controller
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    assert!(matches!(&state.lifecycle, RuntimeLifecycle::Stopping(_)));
  }
  assert!(
    !controller
      .begin_shutdown()
      .expect("a second phase 1 must answer immediately"),
    "the second phase 1 must report the same verdict"
  );

  controller
    .finish_shutdown()
    .expect("one phase 2 completes the single outstanding phase 1");
  {
    let state = controller
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    assert!(matches!(&state.lifecycle, RuntimeLifecycle::Stopped));
    assert!(state.draining.is_none());
  }

  controller
    .finish_shutdown()
    .expect("a second phase 2 repeats the completed stop instead of erroring");
  {
    let state = controller
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    assert!(
      matches!(&state.lifecycle, RuntimeLifecycle::Stopped),
      "the repeated phase 2 must change nothing"
    );
  }
}

#[test]
fn current_thread_two_phase_is_idle_immediately() {
  // No cfg gate: this is the threadless `wasm32-wasip1` shape, where the
  // handshake must degrade to two cheap calls.
  let controller = current_thread_controller("two-phase-current-thread");
  drop(controller.backend());
  assert!(
    !controller.runtime_work_pending(),
    "an idle running generation has no pending work"
  );

  assert!(
    !controller
      .begin_shutdown()
      .expect("phase 1 must be accepted"),
    "phase 1 on an idle generation must report nothing to wait for"
  );
  assert!(
    !controller.runtime_work_pending(),
    "the poll must stay false across the window"
  );
  controller.finish_shutdown().expect("phase 2 must complete");
  {
    let state = controller
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    assert!(matches!(&state.lifecycle, RuntimeLifecycle::Stopped));
  }

  controller.start().expect("a stopped runtime must restart");
  drop(controller.backend());
  controller
    .shutdown()
    .expect("the single call must still work");
}

#[test]
fn finish_shutdown_without_begin_is_an_error() {
  let controller = current_thread_controller("two-phase-orphan-finish");
  drop(controller.backend());
  let error = controller
    .finish_shutdown()
    .expect_err("phase 2 without an outstanding phase 1 must be rejected");
  assert_eq!(
    error.to_string(),
    "the async runtime shutdown was not started; call begin_shutdown before finish_shutdown"
  );
  controller
    .shutdown()
    .expect("the rejected phase 2 must leave the runtime shuttable");
}

#[test]
fn a_restart_does_not_inherit_a_settled_shutdown_handoff() {
  // A phase 1 on an already stopped runtime settles with no backend. The
  // `start` that follows publishes a FRESH generation, which owes nothing
  // to a handshake opened against the previous one. If the settled handoff
  // survived that `start`, the next `shutdown` would short-circuit on it --
  // phase 1 answering from the stale handoff, phase 2 consuming it -- and
  // report success while this generation was still `Running`, still holding
  // its backend and still accepting work.
  let controller = current_thread_controller("two-phase-stale-settled");
  drop(controller.backend());
  controller
    .shutdown()
    .expect("the first shutdown must complete");

  assert!(
    !controller
      .begin_shutdown()
      .expect("phase 1 on a stopped runtime must be accepted"),
    "a stopped runtime has no work for the host to wait for"
  );
  controller.start().expect("a stopped runtime must restart");
  {
    let state = controller
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    assert!(
      state.draining.is_none(),
      "a fresh generation must not inherit the settled handoff"
    );
  }
  drop(controller.backend());

  controller
    .shutdown()
    .expect("the second shutdown must stop the restarted generation");
  {
    let state = controller
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    assert!(
      matches!(&state.lifecycle, RuntimeLifecycle::Stopped),
      "the restarted generation must really be stopped, not reported stopped"
    );
    assert!(state.draining.is_none());
  }
  assert!(
    controller.current_backend.load().is_none(),
    "the stopped generation's backend must be gone"
  );
  assert!(
    !controller.runtime_work_pending(),
    "a stopped runtime has no pending work"
  );
  let Err((error, _work)) = controller.try_spawn_blocking(|| 0usize) else {
    panic!("a submission after the second shutdown must be rejected");
  };
  assert_eq!(
    error.to_string(),
    "the async runtime is stopped; call start before submitting work"
  );
}

#[test]
fn a_settled_phase_one_is_reported_by_every_finish_across_a_restart() {
  // Renamed and flipped again with the idempotent model (it counted phases
  // before, and errored before that): a `start` between the phases DROPS the
  // settled handoff -- so it can never answer for the new generation -- but
  // the stop that was announced still happened, so EVERY phase 2 that
  // follows reports it, and none of them touches the restarted generation.
  // Without this, a single-call `shutdown` racing a `start` reports `Err`
  // for a shutdown it performed.
  let controller = current_thread_controller("two-phase-settled-idempotent");
  drop(controller.backend());
  controller
    .shutdown()
    .expect("the first shutdown must complete");
  assert!(
    !controller
      .begin_shutdown()
      .expect("phase 1 on a stopped runtime must be accepted")
  );
  controller.start().expect("a stopped runtime must restart");
  {
    let state = controller
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    assert!(
      state.draining.is_none(),
      "the restart must drop the settled handoff"
    );
    assert!(
      state.phase_ever_opened,
      "the restart must not erase the fact that a stop was announced"
    );
  }

  controller
    .finish_shutdown()
    .expect("the announced stop must be reported to the caller that opened it");
  controller
    .finish_shutdown()
    .expect("and to every phase 2 after it -- the call is idempotent");
  {
    let state = controller
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    assert!(
      matches!(&state.lifecycle, RuntimeLifecycle::Running(_)),
      "neither phase 2 may stop the generation the restart published"
    );
  }
  drop(controller.backend());
  controller
    .shutdown()
    .expect("the no-op phase 2s must leave the runtime shuttable");
}

#[test]
fn shutdown_racing_a_start_still_reports_ok() {
  // The defect this whole rule exists for. The single call takes
  // the lifecycle lock twice; on an already stopped runtime phase 1 settles
  // with no backend and publishes no `Stopping` for a `start` to wait in,
  // so a `start` can land in the window and drop the parked handoff. Phase 2
  // then finds an empty slot and a `Running` lifecycle. `phase_ever_opened`
  // is what lets it answer `Ok(())` for the shutdown this call really did
  // perform, instead of "shutdown was not started".
  //
  // Deterministic, not stressed: the hook runs the `start` inside the window
  // itself. In the wild the same interleaving shows up as a flaky
  // `NO_PHASE_ERROR` from a `shutdown` racing a restart on another thread.
  let controller = Arc::new(current_thread_controller("shutdown-racing-start"));
  drop(controller.backend());
  controller
    .shutdown()
    .expect("the first shutdown must complete");

  let start_controller = Arc::clone(&controller);
  let started = Arc::new(AtomicBool::new(false));
  let hook_started = Arc::clone(&started);
  BETWEEN_SHUTDOWN_PHASES_TEST_HOOK.with(|slot| {
    *slot.borrow_mut() = Some(Box::new(move || {
      start_controller
        .start()
        .expect("a stopped runtime must restart");
      hook_started.store(true, Ordering::SeqCst);
    }));
  });
  controller
    .shutdown()
    .expect("a shutdown must report the phase it opened, even across a racing start");
  assert!(
    started.load(Ordering::SeqCst),
    "the hook must have run the start inside the window"
  );

  {
    let state = controller
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    assert!(
      matches!(&state.lifecycle, RuntimeLifecycle::Running(_)),
      "the racing start wins the window: its generation is live, not stopped"
    );
    assert!(
      state.draining.is_none(),
      "the start must have dropped the settled handoff"
    );
  }

  // The generation the start published is a real one: it accepts work, and
  // the next shutdown really stops it.
  let ran = Arc::new(AtomicBool::new(false));
  let ran_task = Arc::clone(&ran);
  controller
    .try_spawn_detached(async move {
      ran_task.store(true, Ordering::SeqCst);
    })
    .unwrap_or_else(|_| panic!("the generation the start published must accept work"));
  let dispatch = controller_current_thread_dispatch(&controller);
  controller.drive_current_thread_dispatch(dispatch, false);
  assert!(ran.load(Ordering::SeqCst));
  controller
    .shutdown()
    .expect("the restarted generation must still shut down");
  let state = controller
    .state
    .lock()
    .unwrap_or_else(std::sync::PoisonError::into_inner);
  assert!(matches!(&state.lifecycle, RuntimeLifecycle::Stopped));
  assert!(state.draining.is_none());
}

// The runtime FLAVOR under test is CurrentThread -- that is where the race
// this pins was 8.2% -- but the probe itself needs a second OS thread, so it
// cannot run on the threadless `wasm32-wasip1` lane.
#[cfg(napi_runtime_os_threads)]
#[test]
fn concurrent_split_finish_racing_a_single_call_shutdown() {
  // The interleaving the counting model got wrong (8.2% on CurrentThread in
  // a 100k-iteration probe, and the reason phases are no longer counted): a
  // single call opens the phase and a SECOND thread, using the documented
  // split pair, completes it. With a count, the split thread's finish spent
  // the opener's credit and the single call was then told "shutdown was not
  // started" -- for a stop it had already published.
  //
  // Deterministic, not stressed: the hook parks the single call between its
  // halves and runs the split pair to completion there.
  let controller = Arc::new(current_thread_controller("split-finish-vs-single"));
  drop(controller.backend());

  let split_controller = Arc::clone(&controller);
  let (tx, rx) = std::sync::mpsc::channel();
  BETWEEN_SHUTDOWN_PHASES_TEST_HOOK.with(|slot| {
    *slot.borrow_mut() = Some(Box::new(move || {
      let split = std::thread::spawn(move || {
        let pending = split_controller
          .begin_shutdown()
          .expect("a second phase 1 must re-report the outstanding handoff");
        split_controller
          .finish_shutdown()
          .expect("an in-protocol phase 2 must complete the outstanding stop");
        pending
      });
      tx.send(
        split
          .join()
          .expect("the split shutdown thread must not panic"),
      )
      .expect("the test thread must still be waiting for the split result");
    }));
  });

  controller
    .shutdown()
    .expect("the single call must report the stop it announced, whoever joined it");
  assert!(
    !rx
      .try_recv()
      .expect("the hook must have run the split pair inside the window"),
    "an idle generation has nothing for the host to wait for"
  );

  let state = controller
    .state
    .lock()
    .unwrap_or_else(std::sync::PoisonError::into_inner);
  assert!(
    matches!(&state.lifecycle, RuntimeLifecycle::Stopped),
    "the generation must really be stopped, not reported stopped"
  );
  assert!(state.draining.is_none());
}

#[test]
fn repeated_begin_start_pairs_leave_no_residue() {
  // The other half of what the count got wrong: `k x (begin, start)` parked
  // `k` credits that nothing ever drained, so the next `k` stray phase 2s
  // reported success off a leaked count. A sticky bool cannot accumulate --
  // the behaviour is the same at every `k`.
  const PAIRS: usize = 50;
  let controller = current_thread_controller("begin-start-residue");
  drop(controller.backend());
  for _ in 0..PAIRS {
    controller
      .shutdown()
      .expect("each shutdown must stop the live generation");
    assert!(
      !controller
        .begin_shutdown()
        .expect("phase 1 on a stopped runtime must be accepted"),
      "a stopped runtime has no work for the host to wait for"
    );
    controller
      .start()
      .expect("a zero-backend window must let a restart through");
    let state = controller
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    assert!(
      state.draining.is_none(),
      "the restart must drop the settled handoff"
    );
    assert!(matches!(&state.lifecycle, RuntimeLifecycle::Running(_)));
  }

  controller
    .finish_shutdown()
    .expect("a phase 2 with nothing outstanding is a no-op Ok");
  {
    let state = controller
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    assert!(
      matches!(&state.lifecycle, RuntimeLifecycle::Running(_)),
      "the no-op phase 2 must not stop the generation the last restart published"
    );
  }

  controller
    .shutdown()
    .expect("a full shutdown after the begin/start pairs must still work");
  let state = controller
    .state
    .lock()
    .unwrap_or_else(std::sync::PoisonError::into_inner);
  assert!(matches!(&state.lifecycle, RuntimeLifecycle::Stopped));
  assert!(state.draining.is_none());
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn a_restart_after_a_settled_phase_one_still_joins_its_workers() {
  // The MultiThread half of the same rule: the worker join lives in phase
  // 2, so a stale settled handoff would let `shutdown` return while this
  // generation's workers were still alive.
  let controller = multi_thread_controller("two-phase-stale-settled-mt", 2, 1);
  drop(controller.backend());
  controller
    .shutdown()
    .expect("the first shutdown must complete");
  assert!(
    !controller
      .begin_shutdown()
      .expect("phase 1 on a stopped runtime must be accepted")
  );
  controller.start().expect("a stopped runtime must restart");

  let backend = controller.backend();
  let RuntimeExecutor::MultiThread(executor) = &backend.executor else {
    panic!("configured MultiThread backend must create a Rayon executor");
  };
  let workers = Arc::clone(&executor.worker_lifecycle);
  drop(backend);
  let handle = controller
    .try_spawn_blocking(|| 5usize)
    .unwrap_or_else(|_| panic!("the restarted generation must accept work"));
  assert_eq!(futures::executor::block_on(handle).unwrap(), 5usize);

  controller
    .shutdown()
    .expect("the second shutdown must stop the restarted generation");
  assert_eq!(
    workers.remaining(),
    0,
    "phase 2 must join the restarted generation's workers"
  );
  {
    let state = controller
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    assert!(matches!(&state.lifecycle, RuntimeLifecycle::Stopped));
    assert!(state.draining.is_none());
  }
  let Err((error, _work)) = controller.try_spawn_blocking(|| 0usize) else {
    panic!("a submission after the second shutdown must be rejected");
  };
  assert_eq!(
    error.to_string(),
    "the async runtime is stopped; call start before submitting work"
  );
}

/// A rejected submission whose destructor is parked until `release` is sent.
/// The counted window (`rejected_drops`) stays open for the whole of that
/// `Drop`, which is the state phase 1 must refuse to wait on.
#[cfg(napi_runtime_os_threads)]
struct ParkedRejectedDropFuture {
  entered: std::sync::mpsc::Sender<()>,
  release: std::sync::mpsc::Receiver<()>,
}

#[cfg(napi_runtime_os_threads)]
impl Future for ParkedRejectedDropFuture {
  type Output = ();

  fn poll(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<()> {
    Poll::Pending
  }
}

#[cfg(napi_runtime_os_threads)]
impl Drop for ParkedRejectedDropFuture {
  fn drop(&mut self) {
    self.entered.send(()).unwrap();
    self.release.recv().unwrap();
  }
}

/// Reject one submission on a spawned thread and return once its destructor
/// has been entered, so the caller runs with `rejected_drops != 0` held open
/// by a thread that is not it.
#[cfg(napi_runtime_os_threads)]
fn park_a_rejected_destructor(
  controller: &Arc<RuntimeController>,
  fail_backend_creation: bool,
) -> (std::thread::JoinHandle<()>, std::sync::mpsc::Sender<()>) {
  use std::sync::mpsc;

  let (drop_entered_tx, drop_entered_rx) = mpsc::channel();
  let (release_drop_tx, release_drop_rx) = mpsc::channel();
  let submit_controller = Arc::clone(controller);
  let submitter = std::thread::spawn(move || {
    if fail_backend_creation {
      FAIL_NEXT_RUNTIME_BACKEND_CREATION.with(|fail| fail.set(true));
    }
    let result = futures::executor::block_on(submit_controller.spawn(ParkedRejectedDropFuture {
      entered: drop_entered_tx,
      release: release_drop_rx,
    }));
    assert!(
      result.is_err(),
      "the submission must be rejected, not accepted"
    );
  });
  drop_entered_rx
    .recv_timeout(Duration::from_secs(2))
    .expect("the rejected future destructor must start");
  (submitter, release_drop_tx)
}

/// Run phase 1 on a spawned thread and answer within `timeout`.
///
/// A regression HANGS inside `begin_shutdown` instead of returning a wrong
/// value, so the call cannot be made inline: the `recv_timeout` is what
/// turns the hang into a failure.
#[cfg(napi_runtime_os_threads)]
fn begin_shutdown_within(
  controller: &Arc<RuntimeController>,
  what: &str,
  timeout: Duration,
) -> Result<bool, RuntimeConfigError> {
  use std::sync::mpsc;

  let (tx, rx) = mpsc::channel();
  let begin_controller = Arc::clone(controller);
  let beginner = std::thread::spawn(move || {
    tx.send(begin_controller.begin_shutdown()).unwrap();
  });
  let answer = rx
    .recv_timeout(timeout)
    .unwrap_or_else(|_| panic!("phase 1 must not wait: {what}"));
  join_within(what, beginner, Duration::from_secs(2));
  answer
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn begin_shutdown_does_not_wait_for_rejected_destruction_on_a_stopped_runtime() {
  // Phase 1 never waits -- including for a rejected submission whose
  // destructor is running on ANOTHER thread. That destructor is arbitrary
  // user `Drop` code; on the threaded WASI artifact the thread running it
  // may be waiting for the very host turn the phase-1 caller can only give
  // by returning, so waiting here is the deadlock the split API exists to
  // avoid. The wait belongs to phase 2, and the window must report itself
  // as pending work so the host keeps turning its loop.
  use std::sync::mpsc;

  let controller = Arc::new(current_thread_controller("two-phase-zero-backend-stopped"));
  drop(controller.backend());
  controller
    .shutdown()
    .expect("the first shutdown must complete");

  let (submitter, release_drop_tx) = park_a_rejected_destructor(&controller, false);

  assert!(
    begin_shutdown_within(
      &controller,
      "phase 1 on a stopped runtime with a rejected destructor outstanding",
      Duration::from_secs(2),
    )
    .expect("phase 1 on a stopped runtime must be accepted"),
    "the outstanding rejected destruction is a wait phase 2 still owes"
  );
  assert!(
    controller.runtime_work_pending(),
    "the poll must report the destruction, or the host stops turning the loop that frees it"
  );
  {
    let state = controller
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    assert!(matches!(
      &state.lifecycle,
      RuntimeLifecycle::StoppingWithoutBackend(ZeroBackendShutdownTarget::Stopped)
    ));
    assert!(matches!(
      &state.draining,
      Some(ShutdownDrain::ZeroBackend(
        ZeroBackendShutdownTarget::Stopped
      ))
    ));
  }

  assert!(
    begin_shutdown_within(
      &controller,
      "a second phase 1 inside the zero-backend window",
      Duration::from_secs(2),
    )
    .expect("a second phase 1 must answer from the outstanding handoff"),
    "the second phase 1 must repeat the same verdict"
  );

  let (finish_tx, finish_rx) = mpsc::channel();
  let finish_controller = Arc::clone(&controller);
  let finisher = std::thread::spawn(move || {
    finish_tx.send(finish_controller.finish_shutdown()).unwrap();
  });
  assert!(
    finish_rx.recv_timeout(Duration::from_millis(200)).is_err(),
    "phase 2 owns the wait phase 1 refused"
  );

  release_drop_tx.send(()).unwrap();
  join_within("the rejected submitter", submitter, Duration::from_secs(2));
  finish_rx
    .recv_timeout(Duration::from_secs(2))
    .expect("phase 2 must return once the destructor retires")
    .expect("phase 2 must complete the announced stop");
  join_within("the phase 2 thread", finisher, Duration::from_secs(2));

  {
    let state = controller
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    assert!(matches!(&state.lifecycle, RuntimeLifecycle::Stopped));
    assert!(state.draining.is_none());
  }
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn begin_shutdown_does_not_wait_for_rejected_destruction_on_an_initial_runtime() {
  // The `Initial` twin of the test above: a backend creation that fails
  // leaves the lifecycle `Initial` with the destructor of the rejected
  // submission still running, and phase 1 must publish and return there
  // too. The target it parks is `StoppedBeforeFirstUse`, and phase 2 is
  // what publishes it.
  use std::sync::mpsc;

  let controller = Arc::new(current_thread_controller("two-phase-zero-backend-initial"));
  let (submitter, release_drop_tx) = park_a_rejected_destructor(&controller, true);

  assert!(
    begin_shutdown_within(
      &controller,
      "phase 1 on an initial runtime with a rejected destructor outstanding",
      Duration::from_secs(2),
    )
    .expect("phase 1 on an initial runtime must be accepted"),
    "the outstanding rejected destruction is a wait phase 2 still owes"
  );
  assert!(controller.runtime_work_pending());
  {
    let state = controller
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    assert!(matches!(
      &state.lifecycle,
      RuntimeLifecycle::StoppingWithoutBackend(ZeroBackendShutdownTarget::StoppedBeforeFirstUse)
    ));
    assert!(matches!(
      &state.draining,
      Some(ShutdownDrain::ZeroBackend(
        ZeroBackendShutdownTarget::StoppedBeforeFirstUse
      ))
    ));
  }
  assert!(
    controller.try_spawn_detached(async {}).is_err(),
    "the announced stop must keep first-generation admission closed"
  );

  let (finish_tx, finish_rx) = mpsc::channel();
  let finish_controller = Arc::clone(&controller);
  let finisher = std::thread::spawn(move || {
    finish_tx.send(finish_controller.finish_shutdown()).unwrap();
  });
  assert!(
    finish_rx.recv_timeout(Duration::from_millis(200)).is_err(),
    "phase 2 owns the wait phase 1 refused"
  );

  release_drop_tx.send(()).unwrap();
  join_within("the rejected submitter", submitter, Duration::from_secs(2));
  finish_rx
    .recv_timeout(Duration::from_secs(2))
    .expect("phase 2 must return once the destructor retires")
    .expect("phase 2 must complete the announced stop");
  join_within("the phase 2 thread", finisher, Duration::from_secs(2));

  {
    let state = controller
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    assert!(
      matches!(&state.lifecycle, RuntimeLifecycle::StoppedBeforeFirstUse),
      "a generation that never had a backend must stop before first use"
    );
    assert!(state.draining.is_none());
  }
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn start_waits_out_a_zero_backend_phase_one() {
  // Phase 1 no longer waits, so the `StoppingWithoutBackend` window now
  // lasts until phase 2 publishes instead of only for the length of phase
  // 1's internal wait. `start` must wait that whole window out: the
  // destructor still runs under the RETIRED generation's guard, so a
  // restart admitted before phase 2 would publish a fresh backend on top of
  // it. The existing coverage only drives the single-call `shutdown`; this
  // pins the invariant on the split API.
  use std::sync::mpsc;

  let controller = Arc::new(current_thread_controller("two-phase-zero-backend-start"));
  let old_generation = controller.backend().generation();
  controller
    .shutdown()
    .expect("the first shutdown must complete");

  let (submitter, release_drop_tx) = park_a_rejected_destructor(&controller, false);
  assert!(
    begin_shutdown_within(
      &controller,
      "phase 1 before the restart",
      Duration::from_secs(2),
    )
    .expect("phase 1 on a stopped runtime must be accepted")
  );

  let (start_tx, start_rx) = mpsc::channel();
  let start_controller = Arc::clone(&controller);
  let starter = std::thread::spawn(move || {
    start_tx.send(start_controller.start()).unwrap();
  });
  assert!(
    start_rx.recv_timeout(Duration::from_millis(200)).is_err(),
    "a restart must wait for the announced zero-backend stop to be published"
  );

  let (finish_tx, finish_rx) = mpsc::channel();
  let finish_controller = Arc::clone(&controller);
  let finisher = std::thread::spawn(move || {
    finish_tx.send(finish_controller.finish_shutdown()).unwrap();
  });
  assert!(
    finish_rx.recv_timeout(Duration::from_millis(200)).is_err(),
    "phase 2 must still be waiting on the destructor"
  );

  release_drop_tx.send(()).unwrap();
  join_within("the rejected submitter", submitter, Duration::from_secs(2));
  finish_rx
    .recv_timeout(Duration::from_secs(2))
    .expect("phase 2 must return once the destructor retires")
    .expect("phase 2 must complete the announced stop");
  join_within("the phase 2 thread", finisher, Duration::from_secs(2));
  start_rx
    .recv_timeout(Duration::from_secs(2))
    .expect("the restart must be admitted once phase 2 has published")
    .expect("a stopped runtime must restart after phase 2");
  join_within("the restart thread", starter, Duration::from_secs(2));

  let new_generation = controller.backend().generation();
  assert_ne!(
    new_generation, old_generation,
    "the restart must publish a fresh generation"
  );
  controller
    .shutdown()
    .expect("the restarted generation must still shut down");
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn zero_backend_phase_one_settles_through_the_poll_before_finish() {
  // The order the production WASI loader actually runs, which the three
  // tests above never do: `begin` -> turn the host loop, polling
  // `runtime_work_pending` until it answers `false` -> only THEN call
  // `finish`. They park phase 2 on a thread BEFORE releasing the
  // destructor, so they prove the wait; this proves the way out of it. The
  // poll must stop reporting work once the rejected destructor retires, and
  // the `finish` entered after that must not block -- a loader that polled
  // to zero and then found phase 2 parked would wedge the disposal on the
  // JavaScript thread, which is the whole failure the split API avoids.
  use std::sync::mpsc;

  let controller = Arc::new(current_thread_controller("two-phase-zero-backend-poll"));
  drop(controller.backend());
  controller
    .shutdown()
    .expect("the first shutdown must complete");

  let (submitter, release_drop_tx) = park_a_rejected_destructor(&controller, false);
  assert!(
    begin_shutdown_within(
      &controller,
      "phase 1 before the loader's poll loop",
      Duration::from_secs(2),
    )
    .expect("phase 1 on a stopped runtime must be accepted"),
    "the outstanding rejected destruction is a wait phase 2 still owes"
  );
  assert!(
    controller.runtime_work_pending(),
    "the loader gates its poll loop on this, so it must report the destruction first"
  );

  release_drop_tx.send(()).unwrap();
  join_within("the rejected submitter", submitter, Duration::from_secs(2));

  // The host's turns, bounded: a handoff that never clears fails here
  // instead of spinning for the length of the CI step.
  let deadline = std::time::Instant::now() + Duration::from_secs(5);
  while controller.runtime_work_pending() {
    assert!(
      std::time::Instant::now() < deadline,
      "the poll must stop reporting work once the rejected destructor retires"
    );
    std::thread::sleep(Duration::from_millis(1));
  }

  let (finish_tx, finish_rx) = mpsc::channel();
  let finish_controller = Arc::clone(&controller);
  let finisher = std::thread::spawn(move || {
    finish_tx.send(finish_controller.finish_shutdown()).unwrap();
  });
  finish_rx
    .recv_timeout(Duration::from_millis(200))
    .expect("phase 2 entered after the poll cleared must not block")
    .expect("phase 2 must complete the announced stop");
  join_within("the phase 2 thread", finisher, Duration::from_secs(2));

  {
    let state = controller
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    assert!(matches!(&state.lifecycle, RuntimeLifecycle::Stopped));
    assert!(state.draining.is_none());
  }
}

/// Poll `runtime_work_pending` between the phases of an idle generation's
/// shutdown while `hold` keeps a lock the poll reads under held for good,
/// and require the answer "pending" -- an exact read would say idle.
///
/// `hold` forgets the guard: that is the pool thread that trapped while
/// holding the lock on `wasm32-wasip1-threads`, where a trap unwinds
/// nothing, so the lock never comes back. The loader polls from the
/// JavaScript thread, so the poll runs on another thread here too, and a
/// regression HANGS in it: the `recv_timeout` turns that into a failure.
/// Nothing can take the lock again, so the runtime is leaked, not shut down.
#[cfg(napi_runtime_os_threads)]
fn assert_poll_reports_pending_while_held(
  controller: RuntimeController,
  what: &str,
  hold: impl FnOnce(&RuntimeController, &RuntimeBackend),
) {
  use std::sync::mpsc;

  let controller = Arc::new(controller);
  let backend = controller.backend();
  assert!(
    !controller
      .begin_shutdown()
      .expect("phase 1 on an idle generation must be accepted"),
    "an idle generation has nothing for the host to wait for"
  );
  assert!(
    !controller.runtime_work_pending(),
    "with every lock free the poll must read the idle generation"
  );

  hold(&controller, &backend);
  let (pending_tx, pending_rx) = mpsc::channel();
  let poll_controller = Arc::clone(&controller);
  let poller = std::thread::spawn(move || {
    pending_tx
      .send(poll_controller.runtime_work_pending())
      .unwrap();
  });
  let pending = pending_rx
    .recv_timeout(Duration::from_secs(5))
    .unwrap_or_else(|_| panic!("the work-pending poll must not wait for {what}"));
  join_within(what, poller, Duration::from_secs(2));
  assert!(
    pending,
    "a poll that cannot read {what} must answer pending, not idle"
  );

  std::mem::forget(backend);
  std::mem::forget(controller);
}

#[cfg(napi_runtime_os_threads)]
fn current_thread_executor(backend: &RuntimeBackend) -> &CurrentThreadExecutor {
  match &backend.executor {
    RuntimeExecutor::CurrentThread(executor) => executor,
    RuntimeExecutor::MultiThread(_) => panic!("expected a CurrentThread backend"),
  }
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn work_pending_poll_does_not_wait_for_a_held_controller_lock() {
  for controller in [
    current_thread_controller("poll-held-controller-lock-ct"),
    multi_thread_controller("poll-held-controller-lock-mt", 2, 1),
  ] {
    assert_poll_reports_pending_while_held(
      controller,
      "the controller state lock",
      |controller, _| {
        std::mem::forget(controller.state.lock().unwrap());
      },
    );
  }
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn work_pending_poll_does_not_wait_for_a_held_generation_lock() {
  for controller in [
    current_thread_controller("poll-held-generation-lock-ct"),
    multi_thread_controller("poll-held-generation-lock-mt", 2, 1),
  ] {
    assert_poll_reports_pending_while_held(
      controller,
      "the generation state lock",
      |_, backend| {
        std::mem::forget(backend.work.state.lock().unwrap());
      },
    );
  }
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn current_thread_work_pending_poll_does_not_wait_for_a_held_queue_lock() {
  assert_poll_reports_pending_while_held(
    current_thread_controller("poll-held-queue-lock"),
    "the CurrentThread queue lock",
    |_, backend| {
      std::mem::forget(current_thread_executor(backend).queue.lock().unwrap());
    },
  );
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn current_thread_work_pending_poll_does_not_wait_for_a_held_scheduler_lock() {
  assert_poll_reports_pending_while_held(
    current_thread_controller("poll-held-scheduler-lock"),
    "the CurrentThread scheduler lock",
    |_, backend| {
      std::mem::forget(
        current_thread_executor(backend)
          .scheduler_idle_lock
          .lock()
          .unwrap(),
      );
    },
  );
}

/// Run a shutdown phase on a thread standing in for the host's JavaScript
/// thread, after the caller left the runtime the way a pool thread that
/// trapped on `wasm32-wasip1-threads` leaves it: a lock held for good (a
/// forgotten guard), or work that never retires. The phase must keep
/// waiting while no thread has crashed, and must give up once the host's
/// crash flag is up -- a trap on wasm, `GaveUpAfterThreadCrash` here. A
/// regression HANGS in the phase: the `recv_timeout` turns that into a
/// failure. Nothing can release what the caller left behind, so the runtime
/// is leaked, not shut down.
#[cfg(all(napi_runtime_os_threads, panic = "unwind"))]
fn assert_shutdown_phase_gives_up_after_a_thread_crash(
  what: &str,
  controller: Arc<RuntimeController>,
  phase: impl FnOnce(&RuntimeController) + Send + 'static,
) {
  use std::sync::mpsc;

  let crashed = Arc::new(AtomicBool::new(false));
  let (outcome_tx, outcome_rx) = mpsc::channel();
  let js_thread = {
    let controller = Arc::clone(&controller);
    let crashed = Arc::clone(&crashed);
    std::thread::spawn(move || {
      crate::sync::watch_crash_flag_for_test(crashed);
      let outcome = match catch_unwind(AssertUnwindSafe(|| phase(&controller))) {
        Ok(()) => "returned",
        Err(payload) if payload.is::<crate::sync::GaveUpAfterThreadCrash>() => "gave up",
        Err(_) => "panicked",
      };
      outcome_tx.send(outcome).unwrap();
    })
  };
  assert!(
    outcome_rx.recv_timeout(Duration::from_millis(200)).is_err(),
    "{what}: with no thread crashed, the phase must keep waiting"
  );
  crashed.store(true, Ordering::SeqCst);
  let outcome = outcome_rx
    .recv_timeout(Duration::from_secs(5))
    .unwrap_or_else(|_| panic!("{what}: the phase must stop waiting once a thread crashed"));
  join_within(what, js_thread, Duration::from_secs(2));
  assert_eq!(outcome, "gave up", "{what}");
  std::mem::forget(controller);
}

#[cfg(all(napi_runtime_os_threads, panic = "unwind"))]
#[test]
fn begin_shutdown_gives_up_on_a_held_lock_after_a_thread_crash() {
  type Hold = fn(&RuntimeController, &RuntimeBackend);
  let holds: [(&str, Hold); 2] = [
    ("the controller state lock", |controller, _| {
      std::mem::forget(controller.state.lock().unwrap());
    }),
    // `close_and_abort` takes it first thing.
    ("the generation state lock", |_, backend| {
      std::mem::forget(backend.work.state.lock().unwrap());
    }),
  ];
  for (what, hold) in holds {
    for controller in [
      current_thread_controller("crash-begin-ct"),
      multi_thread_controller("crash-begin-mt", 2, 1),
    ] {
      let controller = Arc::new(controller);
      let backend = controller.backend();
      hold(&controller, &backend);
      assert_shutdown_phase_gives_up_after_a_thread_crash(
        &format!("begin_shutdown on {what}"),
        controller,
        |controller| {
          let _ = controller.begin_shutdown();
        },
      );
      std::mem::forget(backend);
    }
  }
}

#[cfg(all(napi_runtime_os_threads, panic = "unwind"))]
#[test]
fn finish_shutdown_gives_up_after_a_thread_crash() {
  for controller in [
    current_thread_controller("crash-finish-work-ct"),
    multi_thread_controller("crash-finish-work-mt", 2, 1),
  ] {
    // A task on the thread that trapped: its guard never drops, so the
    // generation never goes idle and `wait_until_idle` never wakes.
    let controller = Arc::new(controller);
    let backend = controller.backend();
    let work = backend
      .work
      .try_register_work()
      .expect("an open generation must accept work");
    assert!(
      controller
        .begin_shutdown()
        .expect("phase 1 must be accepted"),
      "phase 1 must report the registered work"
    );
    std::mem::forget(work);
    assert_shutdown_phase_gives_up_after_a_thread_crash(
      "finish_shutdown on work that never retires",
      controller,
      |controller| {
        let _ = controller.finish_shutdown();
      },
    );
    std::mem::forget(backend);
  }
  for controller in [
    current_thread_controller("crash-finish-lock-ct"),
    multi_thread_controller("crash-finish-lock-mt", 2, 1),
  ] {
    let controller = Arc::new(controller);
    let backend = controller.backend();
    assert!(
      !controller
        .begin_shutdown()
        .expect("phase 1 on an idle generation must be accepted"),
      "an idle generation has nothing for the host to wait for"
    );
    std::mem::forget(backend.work.state.lock().unwrap());
    assert_shutdown_phase_gives_up_after_a_thread_crash(
      "finish_shutdown on the generation state lock",
      controller,
      |controller| {
        let _ = controller.finish_shutdown();
      },
    );
    std::mem::forget(backend);
  }
}
