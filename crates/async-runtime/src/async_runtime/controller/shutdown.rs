use super::*;

impl RuntimeController {
  /// Phase 1 of the two-phase shutdown: publish `Stopping`, close admission,
  /// abort registered tasks, drop queued work, drain-fire timers and wake
  /// parkers -- then return WITHOUT waiting for work that is already running.
  ///
  /// `Ok(true)` = the announced stop still owes a wait, so the caller should
  /// let its host loop turn and poll [`Self::runtime_work_pending`] before
  /// phase 2. That is registered work of a generation with a backend, and --
  /// on a zero-backend stop -- a rejected submission still being destroyed on
  /// another thread, which phase 1 parks as `ShutdownDrain::ZeroBackend`
  /// rather than wait out. `Ok(false)` = there is nothing left and
  /// `finish_shutdown` will not block.
  ///
  /// This exists for a host that cannot yield inside a single-call
  /// `shutdown`: the threaded WASI artifact enters shutdown from the JS
  /// thread, so a blocking closure that still needs a JS turn could never get
  /// one while that thread sat in `wait_until_idle`.
  ///
  /// A `begin_shutdown` while one is outstanding opens no second phase and
  /// never waits: it answers with the current work-pending verdict, so the
  /// thread that owns the shutdown may re-enter it from a host turn. That
  /// holds for the whole of an outstanding stop, including the window in
  /// which another thread is already inside the join -- the handoff slot
  /// carries `ShutdownDrain::Joining` there rather than going empty, so this
  /// call answers from it instead of parking on the published `Stopping`.
  /// Phase 1s and phase 2s do not have to balance -- `finish_shutdown`
  /// completes the most recently announced stop and is idempotent.
  ///
  /// `start()` between the phases is NOT allowed -- it waits in `Stopping`
  /// until phase 2 publishes `Stopped`, and is rejected outright when it comes
  /// from work in the generation being stopped. Admission needs no guard of
  /// its own: `backend_locked` already rejects every submission under
  /// `Stopping`. The same holds for a zero-backend stop that still owes a
  /// rejected destruction: it publishes `StoppingWithoutBackend` for the whole
  /// window, and `start` waits there until phase 2 publishes the target. Only
  /// a zero-backend phase 1 that settled outright (`ShutdownDrain::Settled`,
  /// nothing published to wait in) lets a `start` through -- it drops the
  /// handoff, and the `finish_shutdown` that follows finds the fresh
  /// generation running and is a no-op `Ok(())`.
  pub(in crate::async_runtime) fn begin_shutdown(&self) -> Result<bool, RuntimeConfigError> {
    // See `finish_shutdown`: the same waits, the same reason.
    let _bounded_waits = BoundedWaits::enter();
    let backend = {
      let mut state = self
        .state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
      // Before the outstanding-handoff arm, not only inside the loop below:
      // that arm returns early, and work of a RETIRED generation must be told
      // so rather than be handed the current stop's verdict. The window it
      // covers is the whole of an outstanding stop, join included, so the
      // guard cannot sit behind it.
      Self::ensure_active_generation_current(&state)?;
      if let Some(drain) = &state.draining {
        let outstanding = match drain {
          // `Joining` answers exactly like `Backend`: the stop it carries has
          // been announced and is being completed right now, so this call has
          // nothing to open and nothing to wait for -- only a verdict to give.
          ShutdownDrain::Backend(backend) => Some(backend.clone()),
          ShutdownDrain::Joining(backend) => backend.clone(),
          // A zero-backend stop that still owes a rejected destruction. The
          // verdict lives in `state`, not in a backend, so it is answered
          // here -- under this lock, before the `drop(state)` below -- and,
          // like every other arm of this re-entry, it never waits. The
          // drop-context error keeps the surface identical to the
          // `StoppingWithoutBackend` and `Stopped` arms below: a destructor
          // can never drive the shutdown of the state it is blocking.
          ShutdownDrain::ZeroBackend(_) => {
            if RejectedSubmissionDropContext::is_current() {
              return Err(RuntimeConfigError(
                "cannot shut down the async runtime while a rejected submission is being destroyed"
                  .to_string(),
              ));
            }
            return Ok(state.rejected_drops != 0);
          }
          ShutdownDrain::Settled => None,
        };
        // A second phase 1 opens nothing: the stop this handoff carries has
        // already been announced, and one `finish_shutdown` completes it for
        // every caller. Answering from the handoff can never skip stopping a
        // live generation: the handoff belongs to the generation it was opened
        // against, and `forget_shutdown_handoff` drops it at every `start`.
        //
        // Answer off the lifecycle lock: probing a backend takes the
        // generation and executor locks, and the same re-entry must not
        // nest them under this one.
        drop(state);
        return Ok(outstanding.is_some_and(|backend| backend.work_pending(PendingRead::Locked)));
      }
      loop {
        Self::ensure_active_generation_current(&state)?;
        match &state.lifecycle {
          RuntimeLifecycle::Initial => {
            if state.rejected_drops != 0 && RejectedSubmissionDropContext::is_current() {
              return Err(RuntimeConfigError(
                "cannot shut down the async runtime while a rejected submission is being destroyed"
                  .to_string(),
              ));
            }
            let target = ZeroBackendShutdownTarget::StoppedBeforeFirstUse;
            state.lifecycle = RuntimeLifecycle::StoppingWithoutBackend(target);
            if state.rejected_drops != 0 {
              // Phase 1 NEVER waits. The outstanding retirement is another
              // thread's user `Drop`, and that thread may be waiting for a
              // host turn this one can only give by returning. Park the
              // announced stop for phase 2 and report it as pending work, so
              // the host keeps turning its loop -- the turn that destructor
              // may be waiting for.
              state.open_phase_one(ShutdownDrain::ZeroBackend(target));
              self.lifecycle_changed.notify_all();
              return Ok(true);
            }
            state.lifecycle = target.into_lifecycle();
            state.open_phase_one(ShutdownDrain::Settled);
            self.lifecycle_changed.notify_all();
            return Ok(false);
          }
          RuntimeLifecycle::Running(backend) => {
            if backend.is_current() {
              return Err(RuntimeConfigError(
                "cannot shut down the async runtime from work running on that runtime".to_string(),
              ));
            }
            let identity = backend.stop_identity();
            let stop = backend.generation_stop();
            // Lock order is lifecycle -> stop publication. Publish before
            // mutating the lifecycle so a gated verdict that acquired the
            // publication mutex first wins while this state remains Running;
            // otherwise the verdict must observe the published stop.
            let stop_publication = stop.publication_guard();
            stop_publication.publish_stopping();
            let RuntimeLifecycle::Running(backend) =
              std::mem::replace(&mut state.lifecycle, RuntimeLifecycle::Stopping(identity))
            else {
              unreachable!();
            };
            self.current_backend.store(None);
            // Park the backend for phase 2. `Stopping` carries only an
            // identity, so without this slot the backend would live on this
            // stack and phase 1 could not return.
            state.open_phase_one(ShutdownDrain::Backend(backend.clone()));
            // Release before aborting tasks or running any user destruction.
            // Neither path may retain the publication mutex across scheduler
            // admission, lifecycle reentry, or a panic boundary.
            drop(stop_publication);
            break backend;
          }
          RuntimeLifecycle::Stopping(identity) => {
            if identity.is_current() {
              return Err(RuntimeConfigError(
                "cannot wait for async runtime shutdown from work in the generation being stopped"
                  .to_string(),
              ));
            }
            state = self
              .lifecycle_changed
              .wait(state)
              .unwrap_or_else(std::sync::PoisonError::into_inner);
          }
          RuntimeLifecycle::StoppingWithoutBackend(_) => {
            if RejectedSubmissionDropContext::is_current() {
              return Err(RuntimeConfigError(
                "cannot shut down the async runtime while a rejected submission is being destroyed"
                  .to_string(),
              ));
            }
            state = self
              .lifecycle_changed
              .wait(state)
              .unwrap_or_else(std::sync::PoisonError::into_inner);
          }
          RuntimeLifecycle::StoppedBeforeFirstUse | RuntimeLifecycle::Stopped => {
            if state.rejected_drops == 0 {
              state.open_phase_one(ShutdownDrain::Settled);
              return Ok(false);
            }
            if RejectedSubmissionDropContext::is_current() {
              return Err(RuntimeConfigError(
                "cannot shut down the async runtime while a rejected submission is being destroyed"
                  .to_string(),
              ));
            }
            let target = if matches!(&state.lifecycle, RuntimeLifecycle::StoppedBeforeFirstUse) {
              ZeroBackendShutdownTarget::StoppedBeforeFirstUse
            } else {
              ZeroBackendShutdownTarget::Stopped
            };
            // Same rule as the `Initial` arm: announce the stop, hand the
            // wait to phase 2, and return without waiting on another thread's
            // destructor.
            state.lifecycle = RuntimeLifecycle::StoppingWithoutBackend(target);
            state.open_phase_one(ShutdownDrain::ZeroBackend(target));
            self.lifecycle_changed.notify_all();
            return Ok(true);
          }
        }
      }
    };

    #[cfg(test)]
    run_after_generation_stop_publication_test_hook();
    backend.begin_shutdown();
    Ok(backend.work_pending(PendingRead::Locked))
  }

  /// Non-blocking poll for the window between the phases: `false` means
  /// `finish_shutdown` will not have to wait for user work. Reads the running
  /// generation when no phase 1 is outstanding, so a host may also use it to
  /// decide whether a shutdown would block at all.
  ///
  /// It stays truthful while a `finish_shutdown` is inside the join: that
  /// thread leaves `ShutdownDrain::Joining` in the slot, so this poll reports
  /// the very work the join is waiting for instead of `false`.
  ///
  /// Never blocks, not even on a lock: every lock it reads under is only
  /// tried ([`PendingRead::NonBlocking`]), and one held by another thread
  /// answers `true`, so the host takes one more turn and asks again. A held
  /// lock is not always about to come back: on `wasm32-wasip1-threads` a pool
  /// thread that traps while holding one unwinds nothing, and waiting for it
  /// here would park the JavaScript thread in `memory.atomic.wait32` for good
  /// -- before the loader can see that thread's crash.
  pub(in crate::async_runtime) fn runtime_work_pending(&self) -> bool {
    let backend = {
      let state = match self.state.try_lock() {
        Ok(state) => state,
        Err(std::sync::TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => return true,
      };
      match (&state.draining, &state.lifecycle) {
        // `Joining` is the in-flight drain: while it still carries the
        // backend, report the work the finisher is waiting for, not `false`.
        (Some(ShutdownDrain::Backend(backend) | ShutdownDrain::Joining(Some(backend))), _) => {
          backend.clone()
        }
        // A zero-backend stop that still owes a rejected destruction: that
        // destruction IS the pending work, and reporting it is what makes the
        // host keep turning its event loop -- the turn the destructor may be
        // waiting for. `false` here would send the loader straight into the
        // phase-2 join in the same synchronous turn.
        (Some(ShutdownDrain::ZeroBackend(_)), _) => return state.rejected_drops != 0,
        (None, RuntimeLifecycle::Running(backend)) => backend.clone(),
        // `Settled` is a handoff for a generation that had no backend, and
        // `forget_shutdown_handoff` drops it at every `start`, so it never
        // shadows a running generation. A backend-less `Joining` is a drain
        // past `wait_until_idle`: no user work can be left to report.
        (Some(ShutdownDrain::Joining(None) | ShutdownDrain::Settled), _) | (None, _) => {
          return false;
        }
      }
    };
    backend.work_pending(PendingRead::NonBlocking)
  }

  /// Phase 2 of the two-phase shutdown: wait for the generation to go idle,
  /// join the workers and publish `Stopped`. Everything after
  /// `begin_shutdown`, in the same order the single call runs it.
  ///
  /// It completes the most recently announced stop, and it is IDEMPOTENT. It
  /// owns no phase and counts none: whoever finds a `ShutdownDrain::Backend`
  /// handoff takes it, swaps it for `ShutdownDrain::Joining`, drains it and
  /// publishes the stop while retiring that marker, and every other caller
  /// answers off the lifecycle -- waiting out a join that is still in flight,
  /// then reporting `Ok(())` for the stop that was delivered. A
  /// `ShutdownDrain::ZeroBackend` handoff is never taken and never swapped:
  /// every caller that finds it waits on the outstanding rejected
  /// destruction, the one that observes it retired publishes the target and
  /// clears the slot, and the rest wake to that published stop and report it
  /// the same way. Phase 1s and phase 2s therefore do not have to balance,
  /// and two threads completing the same shutdown both get `Ok(())` instead
  /// of one of them being told its own stop never happened.
  ///
  /// It never stops a generation it did not begin. A `start` between the
  /// phases -- or any later restart -- drops a handoff that published nothing
  /// to wait in (`ShutdownDrain::Settled`) and publishes a fresh generation; a
  /// `finish_shutdown` that arrives afterwards with nothing outstanding is a
  /// no-op `Ok(())` and does NOT adopt that generation. A `ZeroBackend`
  /// handoff is never dropped that way: it publishes `StoppingWithoutBackend`
  /// for its whole window, so a `start` waits there until phase 2 publishes
  /// the target.
  ///
  /// The only missing-phase error left is phase 2 on a runtime that has never
  /// begun a shutdown at all (`phase_ever_opened == false`): the host called
  /// the second half without ever calling the first. Like `shutdown`, it also
  /// rejects a caller that is work of the generation being stopped, which could
  /// only wait for itself.
  ///
  /// On `wasm32-wasip1-threads` every lock, condvar wait and join this thread
  /// makes in here (and in `begin_shutdown`) stops once the host reports a
  /// crashed thread, with a trap: a pool thread that trapped holds its locks
  /// and its work for good, and waiting for either would park the host's
  /// JavaScript thread before the loader could see the crash. See
  /// `crate::sync`.
  pub(in crate::async_runtime) fn finish_shutdown(&self) -> Result<(), RuntimeConfigError> {
    let _bounded_waits = BoundedWaits::enter();
    const STOPPING_WAIT_ERROR: &str =
      "cannot wait for async runtime shutdown from work in the generation being stopped";
    const REJECTED_DROP_ERROR: &str =
      "cannot shut down the async runtime while a rejected submission is being destroyed";
    const NO_PHASE_ERROR: &str =
      "the async runtime shutdown was not started; call begin_shutdown before finish_shutdown";

    let backend = {
      let mut state = self
        .state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
      // Every arm but `Backend` leaves this function; only that one falls
      // through to the take below.
      match &state.draining {
        Some(ShutdownDrain::Settled) => {
          // Phase 1 completed a zero-backend transition; nothing to drain.
          state.draining = None;
          return Ok(());
        }
        Some(ShutdownDrain::Backend(backend)) => {
          if backend.is_current() {
            return Err(RuntimeConfigError(STOPPING_WAIT_ERROR.to_string()));
          }
        }
        // Phase 1 announced a zero-backend stop that still owed the
        // retirement of a rejected submission's destructor. This is the wait
        // phase 1 refused to do. The marker is NOT taken -- there is nothing
        // to own -- so the slot is re-read after every wake: only the caller
        // that observes `rejected_drops == 0` while the slot still carries
        // this target publishes it, and a second finisher that wakes to an
        // already-published stop reports it like any other completed phase 2.
        Some(ShutdownDrain::ZeroBackend(_)) => loop {
          let target = match (&state.draining, &state.lifecycle) {
            (
              Some(ShutdownDrain::ZeroBackend(parked)),
              RuntimeLifecycle::StoppingWithoutBackend(published),
            ) if published == parked => *parked,
            // Another finisher published it, or a `start` superseded it.
            // Either way the stop this call was asked to complete has been
            // delivered.
            _ => return Ok(()),
          };
          if state.rejected_drops == 0 {
            // Retire the marker and publish the stop under the ONE lock
            // acquisition, exactly as the backend path does below: no
            // observer may ever see `StoppingWithoutBackend` without a drain,
            // or the terminal lifecycle with one.
            state.draining = None;
            state.lifecycle = target.into_lifecycle();
            self.lifecycle_changed.notify_all();
            return Ok(());
          }
          if RejectedSubmissionDropContext::is_current() {
            return Err(RuntimeConfigError(REJECTED_DROP_ERROR.to_string()));
          }
          // `rejected_drops` can flicker 1 -> 0 -> 1 across the host's turns:
          // a fresh submission under `StoppingWithoutBackend` is rejected and
          // increments it again. Re-observe, exactly as the backend path's
          // tail wait does.
          state = self
            .lifecycle_changed
            .wait(state)
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        },
        // `Joining`: another caller took the handoff and is inside the join.
        // Same answer as an empty slot on a runtime that announced a stop --
        // wait out the publication and report it. `phase_ever_opened` is
        // necessarily set here, so the orphan check below never fires.
        Some(ShutdownDrain::Joining(_)) | None => {
          if !state.phase_ever_opened {
            // No shutdown has ever been announced on this runtime, so there is
            // nothing for this call to complete: the host called the second
            // half without the first.
            return Err(RuntimeConfigError(NO_PHASE_ERROR.to_string()));
          }
          // A stop WAS announced. The slot holds an in-flight drain, or is
          // empty because a `start` dropped the handoff or the joining thread
          // has already published and retired its marker. Wait out a
          // join still in flight and report its publication -- a concurrent
          // `shutdown` waits in exactly this place today. Waiting inside this
          // arm, instead of re-entering the match, also keeps this caller from
          // adopting a phase 1 that was opened after it woke.
          loop {
            match &state.lifecycle {
              RuntimeLifecycle::Stopping(identity) => {
                if identity.is_current() {
                  return Err(RuntimeConfigError(STOPPING_WAIT_ERROR.to_string()));
                }
              }
              RuntimeLifecycle::StoppingWithoutBackend(_) => {
                if RejectedSubmissionDropContext::is_current() {
                  return Err(RuntimeConfigError(REJECTED_DROP_ERROR.to_string()));
                }
              }
              // Stopped/StoppedBeforeFirstUse: the publication an announced
              // stop was owed has happened, whichever thread performed the
              // join. Initial/Running: a `start` superseded that generation --
              // this call must report the stop, not stop the new generation.
              RuntimeLifecycle::StoppedBeforeFirstUse
              | RuntimeLifecycle::Stopped
              | RuntimeLifecycle::Initial
              | RuntimeLifecycle::Running(_) => return Ok(()),
            }
            state = self
              .lifecycle_changed
              .wait(state)
              .unwrap_or_else(std::sync::PoisonError::into_inner);
          }
        }
      }
      // Take the backend so this thread owns the drain and the slot can
      // never be taken twice -- but leave an explicit in-flight marker behind
      // instead of emptying the slot, so the non-blocking surfaces keep
      // telling the truth until `Stopped` is published below. Nothing can
      // overwrite it in between: `open_phase_one` is only reached with an
      // empty slot, and every `start` arm waits out the `Stopping` this
      // marker is published alongside.
      let Some(ShutdownDrain::Backend(backend)) = state.draining.take() else {
        unreachable!();
      };
      state.draining = Some(ShutdownDrain::Joining(Some(backend.clone())));
      backend
    };

    #[cfg(test)]
    run_after_shutdown_drain_taken_test_hook();
    backend.wait_until_idle();

    #[cfg(napi_runtime_os_threads)]
    let worker_lifecycle = backend.worker_lifecycle();
    // Hand the backend back out of the marker BEFORE dropping this thread's
    // own reference: `drop(backend)` below has to be the LAST one, because
    // releasing the executor is what lets the workers exit and what
    // `wait_for_all_workers` then joins. The marker itself stays -- phase 1
    // and the poll must keep answering without waiting for the rest of the
    // join -- it just stops carrying a backend, which `wait_until_idle`
    // having returned already makes the truthful answer.
    {
      let mut state = self
        .state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
      debug_assert!(
        matches!(state.draining, Some(ShutdownDrain::Joining(Some(_)))),
        "nothing may disturb an in-flight drain marker before its publication"
      );
      state.draining = Some(ShutdownDrain::Joining(None));
    }
    drop(backend);

    #[cfg(napi_runtime_os_threads)]
    if let Some(worker_lifecycle) = worker_lifecycle {
      worker_lifecycle.wait_for_all_workers();
    }

    let mut state = self
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    while state.rejected_drops != 0 {
      state = self
        .lifecycle_changed
        .wait(state)
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    }
    debug_assert!(matches!(state.lifecycle, RuntimeLifecycle::Stopping(_)));
    debug_assert!(
      matches!(state.draining, Some(ShutdownDrain::Joining(None))),
      "nothing may retire an in-flight drain marker but its own publication"
    );
    // Retire the marker and publish the stop under the ONE lock acquisition:
    // no observer may ever see `Stopping` without a drain, or `Stopped` with
    // one.
    state.draining = None;
    state.lifecycle = RuntimeLifecycle::Stopped;
    self.lifecycle_changed.notify_all();
    Ok(())
  }

  /// Single-call shutdown: the two phases back to back. Ordering and
  /// semantics are exactly what this function has always done -- phase 1 ends
  /// at `RuntimeBackend::begin_shutdown` and phase 2 resumes at
  /// `wait_until_idle`, with nothing in between.
  ///
  /// It takes the lifecycle lock twice, so a `start` (or another shutdown) can
  /// land between the halves. Phase 2 being idempotent is what makes that
  /// window free: whether the stop this call announced is published by this
  /// thread, by a concurrent `finish_shutdown` that took the handoff first, or
  /// superseded by a racing `start`, this call reports `Ok(())` for the stop it
  /// performed -- it never has to be told that its own shutdown was never
  /// started.
  pub(in crate::async_runtime) fn shutdown(&self) -> Result<(), RuntimeConfigError> {
    self.begin_shutdown()?;
    #[cfg(test)]
    run_between_shutdown_phases_test_hook();
    self.finish_shutdown()
  }
}
