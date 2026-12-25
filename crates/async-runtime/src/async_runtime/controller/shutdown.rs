use super::*;

const STOPPING_WAIT_ERROR: &str =
  "cannot wait for async runtime shutdown from work in the generation being stopped";
const REJECTED_DROP_ERROR: &str =
  "cannot shut down the async runtime while a rejected submission is being destroyed";

impl RuntimeController {
  /// Phase 1 of the two-phase shutdown: publish `Stopping`, close admission,
  /// abort registered tasks, drop queued work, drain-fire timers and wake
  /// parkers -- then return WITHOUT waiting for work that is already running.
  ///
  /// This exists for a host that cannot yield inside a single-call `shutdown`:
  /// the threaded WASI artifact enters shutdown from the JS thread, so a
  /// blocking closure that still needs a JS turn could never get one while that
  /// thread waited.
  ///
  /// `Ok(true)` = the announced stop still owes a wait, so the caller should
  /// let its host loop turn and poll [`Self::runtime_work_pending`] before
  /// phase 2. That wait is for registered work of a generation with a backend
  /// or, on a zero-backend stop, for a rejected submission still being
  /// destroyed on another thread (`ShutdownDrain::ZeroBackend`). `Ok(false)` =
  /// there is nothing left and `finish_shutdown` will not block.
  ///
  /// A `begin_shutdown` while one is outstanding opens no second phase and
  /// never waits, not even while another thread is inside the join: it answers
  /// with the current verdict, so the thread that owns the shutdown may
  /// re-enter it from a host turn. The phases do not have to balance; see
  /// `finish_shutdown`.
  ///
  /// `start()` between the phases waits until phase 2 publishes the stop, and
  /// is rejected when it comes from work in the generation being stopped;
  /// `backend_locked` rejects every submission meanwhile. Only a zero-backend
  /// phase 1 that settled outright (`ShutdownDrain::Settled`, nothing published
  /// to wait in) lets a `start` through. It drops the handoff, and the
  /// `finish_shutdown` that follows is a no-op `Ok(())`.
  pub(in crate::async_runtime) fn begin_shutdown(&self) -> Result<bool, RuntimeConfigError> {
    // See `finish_shutdown`: the same waits, the same reason.
    let _bounded_waits = BoundedWaits::enter();
    let backend = {
      let mut state = self.state.lock_unpoisoned();
      // The handoff arm below returns early, so check here as well as inside
      // the loop: work of a RETIRED generation must be told so rather than be
      // handed the current stop's verdict.
      Self::ensure_active_generation_current(&state)?;
      if let Some(drain) = &state.draining {
        let outstanding = match drain {
          // `Joining` answers exactly like `Backend`: the stop has been
          // announced and is being completed, so there is only a verdict to
          // give.
          ShutdownDrain::Backend(backend) => Some(backend.clone()),
          ShutdownDrain::Joining(backend) => backend.clone(),
          // The verdict of a zero-backend stop lives in `state`, so it is
          // answered under this lock. The error is the one the
          // `StoppingWithoutBackend` and `Stopped` arms below give: a
          // destructor can never drive the shutdown of the state it is
          // blocking.
          ShutdownDrain::ZeroBackend(_) => {
            if RejectedSubmissionDropContext::is_current() {
              return Err(RuntimeConfigError(REJECTED_DROP_ERROR.to_string()));
            }
            return Ok(state.rejected_drops != 0);
          }
          ShutdownDrain::Settled => None,
        };
        // Answering from the handoff can never skip stopping a live generation:
        // it belongs to the generation it was opened against, and
        // `forget_shutdown_handoff` drops it at every `start`.
        //
        // Answer off the lifecycle lock: probing a backend waits for the
        // generation and executor locks, and nothing here needs the lifecycle
        // lock any more.
        drop(state);
        return Ok(outstanding.is_some_and(|backend| backend.work_pending(PendingRead::Locked)));
      }
      loop {
        Self::ensure_active_generation_current(&state)?;
        match &state.lifecycle {
          RuntimeLifecycle::Initial => {
            if state.rejected_drops != 0 && RejectedSubmissionDropContext::is_current() {
              return Err(RuntimeConfigError(REJECTED_DROP_ERROR.to_string()));
            }
            let target = ZeroBackendShutdownTarget::StoppedBeforeFirstUse;
            state.lifecycle = RuntimeLifecycle::StoppingWithoutBackend(target);
            if state.rejected_drops != 0 {
              // Phase 1 NEVER waits. The outstanding retirement is another
              // thread's user `Drop`, and that thread may be waiting for a host
              // turn this one can only give by returning. Park the announced
              // stop for phase 2 and report it as pending work, so the host
              // keeps turning its loop.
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
            // Park the backend for phase 2: `Stopping` carries only an
            // identity.
            state.open_phase_one(ShutdownDrain::Backend(backend.clone()));
            // Release before aborting tasks or running any user destruction.
            // Neither path may retain the publication mutex across scheduler
            // admission, lifecycle reentry, or a panic boundary.
            drop(stop_publication);
            break backend;
          }
          RuntimeLifecycle::Stopping(identity) => {
            if identity.is_current() {
              return Err(RuntimeConfigError(STOPPING_WAIT_ERROR.to_string()));
            }
            state = self
              .lifecycle_changed
              .wait(state)
              .unwrap_or_else(std::sync::PoisonError::into_inner);
          }
          RuntimeLifecycle::StoppingWithoutBackend(_) => {
            if RejectedSubmissionDropContext::is_current() {
              return Err(RuntimeConfigError(REJECTED_DROP_ERROR.to_string()));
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
              return Err(RuntimeConfigError(REJECTED_DROP_ERROR.to_string()));
            }
            let target = if matches!(&state.lifecycle, RuntimeLifecycle::StoppedBeforeFirstUse) {
              ZeroBackendShutdownTarget::StoppedBeforeFirstUse
            } else {
              ZeroBackendShutdownTarget::Stopped
            };
            // Same rule as the `Initial` arm: announce the stop, hand the wait
            // to phase 2, and return.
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
  /// decide whether a shutdown would block at all. While a `finish_shutdown` is
  /// inside the join it reports the very work that join is waiting for
  /// (`ShutdownDrain::Joining`).
  ///
  /// Never blocks, not even on a lock: every lock it reads under is only tried
  /// ([`PendingRead::NonBlocking`]), and one held by another thread answers
  /// `true`, so the host takes one more turn and asks again. A held lock is not
  /// always about to come back: on `wasm32-wasip1-threads` a pool thread that
  /// traps while holding one unwinds nothing, and waiting for it here would
  /// park the JavaScript thread in `memory.atomic.wait32` for good -- before
  /// the loader can see that thread's crash.
  pub(in crate::async_runtime) fn runtime_work_pending(&self) -> bool {
    let backend = {
      let state = match self.state.try_lock() {
        Ok(state) => state,
        Err(std::sync::TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => return true,
      };
      match (&state.draining, &state.lifecycle) {
        // While `Joining` still carries the backend, report the work the
        // finisher is waiting for, not `false`.
        (Some(ShutdownDrain::Backend(backend) | ShutdownDrain::Joining(Some(backend))), _) => {
          backend.clone()
        }
        // A zero-backend stop that still owes a rejected destruction: that
        // destruction IS the pending work, and it may be waiting for the very
        // host turn this answer asks for. `false` would send the loader
        // straight into the phase-2 join in the same synchronous turn.
        (Some(ShutdownDrain::ZeroBackend(_)), _) => return state.rejected_drops != 0,
        (None, RuntimeLifecycle::Running(backend)) => backend.clone(),
        // `Settled` never shadows a running generation:
        // `forget_shutdown_handoff` drops it at every `start`. A backend-less
        // `Joining` is a drain past `wait_until_idle`: no user work can be left
        // to report.
        (Some(ShutdownDrain::Joining(None) | ShutdownDrain::Settled), _) | (None, _) => {
          return false;
        }
      }
    };
    backend.work_pending(PendingRead::NonBlocking)
  }

  /// Phase 2 of the two-phase shutdown: wait for the generation to go idle,
  /// join the workers and publish `Stopped`.
  ///
  /// It completes the most recently announced stop, and it is IDEMPOTENT: the
  /// phases do not have to balance, and two threads completing the same
  /// shutdown both get `Ok(())`. Whoever finds a `ShutdownDrain::Backend`
  /// handoff takes it, swaps it for `ShutdownDrain::Joining`, drains it and
  /// publishes the stop. A `ShutdownDrain::ZeroBackend` handoff is never taken:
  /// every caller that finds it waits on the outstanding rejected destruction,
  /// and the one that observes it retired publishes the target. Every other
  /// caller waits out that publication and reports it.
  ///
  /// It never stops a generation it did not begin: after a `start` it is a
  /// no-op `Ok(())` and does NOT adopt the fresh generation. The only
  /// missing-phase error is phase 2 on a runtime that has never begun a
  /// shutdown at all (`phase_ever_opened == false`): the host called the second
  /// half without the first. Like `shutdown`, it also rejects a caller that is
  /// work of the generation being stopped, which could only wait for itself.
  ///
  /// On `wasm32-wasip1-threads` every lock, condvar wait and join this thread
  /// makes in here (and in `begin_shutdown`) stops with a trap once the host
  /// reports a crashed thread: a pool thread that trapped holds its locks and
  /// its work for good, and waiting for either would park the host's JavaScript
  /// thread before the loader could see the crash. See `crate::sync`.
  pub(in crate::async_runtime) fn finish_shutdown(&self) -> Result<(), RuntimeConfigError> {
    let _bounded_waits = BoundedWaits::enter();
    const NO_PHASE_ERROR: &str =
      "the async runtime shutdown was not started; call begin_shutdown before finish_shutdown";

    let backend = {
      let mut state = self.state.lock_unpoisoned();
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
        // This is the wait phase 1 refused to do. The marker is NOT taken --
        // there is nothing to own -- so the slot is re-read after every wake:
        // only the caller that observes `rejected_drops == 0` while the slot
        // still carries this target publishes it.
        Some(ShutdownDrain::ZeroBackend(_)) => loop {
          let target = match (&state.draining, &state.lifecycle) {
            (
              Some(ShutdownDrain::ZeroBackend(parked)),
              RuntimeLifecycle::StoppingWithoutBackend(published),
            ) if published == parked => *parked,
            // Another finisher published it, or a `start` superseded it. Either
            // way the stop this call was asked to complete has been delivered.
            _ => return Ok(()),
          };
          if state.rejected_drops == 0 {
            // Retire the marker and publish the stop under the ONE lock
            // acquisition: no observer may ever see `StoppingWithoutBackend`
            // without a drain, or the terminal lifecycle with one.
            state.draining = None;
            state.lifecycle = target.into_lifecycle();
            self.lifecycle_changed.notify_all();
            return Ok(());
          }
          if RejectedSubmissionDropContext::is_current() {
            return Err(RuntimeConfigError(REJECTED_DROP_ERROR.to_string()));
          }
          // `rejected_drops` can flicker 1 -> 0 -> 1 across the host's turns: a
          // fresh submission under `StoppingWithoutBackend` is rejected and
          // increments it again. Re-observe.
          state = self
            .lifecycle_changed
            .wait(state)
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        },
        // `Joining`: another caller took the handoff and is inside the join.
        // Same answer as an empty slot on a runtime that announced a stop;
        // `phase_ever_opened` is necessarily set.
        Some(ShutdownDrain::Joining(_)) | None => {
          if !state.phase_ever_opened {
            // The host called the second half without the first.
            return Err(RuntimeConfigError(NO_PHASE_ERROR.to_string()));
          }
          // A stop WAS announced. Its join is still in flight, has published
          // already, or a `start` dropped the handoff. Wait out a join in
          // flight and report its publication. Waiting inside this arm, instead
          // of re-entering the match, keeps this caller from adopting a phase 1
          // that was opened after it woke.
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
      // Take the backend so the slot can never be taken twice -- but leave an
      // explicit in-flight marker behind, so the non-blocking surfaces keep
      // telling the truth until `Stopped` is published below. Nothing can
      // overwrite it in between: `open_phase_one` is only reached with an empty
      // slot, and every `start` arm waits out the `Stopping` this marker is
      // published alongside.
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
    // Take the backend out of the marker BEFORE dropping this thread's own
    // reference: `drop(backend)` below has to be the LAST one, because
    // releasing the executor is what lets the workers exit and
    // `wait_for_all_workers` joins them. The marker itself stays, so phase 1
    // and the poll keep answering during the rest of the join;
    // `wait_until_idle` has returned, so "no work left" is the truthful answer.
    {
      let mut state = self.state.lock_unpoisoned();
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

    let mut state = self.state.lock_unpoisoned();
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

  /// Single-call shutdown: the two phases back to back, with nothing in
  /// between.
  ///
  /// It takes the lifecycle lock twice, so a `start` (or another shutdown) can
  /// land between the halves. Phase 2 being idempotent makes that window free:
  /// whether the stop this call announced is published by this thread, by a
  /// concurrent `finish_shutdown` that took the handoff first, or superseded by
  /// a racing `start`, this call reports `Ok(())` for it.
  pub(in crate::async_runtime) fn shutdown(&self) -> Result<(), RuntimeConfigError> {
    self.begin_shutdown()?;
    #[cfg(test)]
    run_between_shutdown_phases_test_hook();
    self.finish_shutdown()
  }
}
