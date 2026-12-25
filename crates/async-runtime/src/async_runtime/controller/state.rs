use super::*;

pub(in crate::async_runtime) enum RuntimeLifecycle {
  Initial,
  StoppedBeforeFirstUse,
  Running(RuntimeBackend),
  Stopping(RuntimeStopIdentity),
  StoppingWithoutBackend(ZeroBackendShutdownTarget),
  Stopped,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::async_runtime) enum ZeroBackendShutdownTarget {
  StoppedBeforeFirstUse,
  Stopped,
}

impl ZeroBackendShutdownTarget {
  pub(super) fn into_lifecycle(self) -> RuntimeLifecycle {
    match self {
      Self::StoppedBeforeFirstUse => RuntimeLifecycle::StoppedBeforeFirstUse,
      Self::Stopped => RuntimeLifecycle::Stopped,
    }
  }
}

pub(in crate::async_runtime) struct RuntimeState {
  pub(super) options: RuntimeOptions,
  pub(in crate::async_runtime) lifecycle: RuntimeLifecycle,
  pub(in crate::async_runtime) rejected_drops: usize,
  /// Handoff between the two shutdown phases, `None` unless a `begin_shutdown`
  /// is outstanding. `RuntimeLifecycle::Stopping` carries no backend, so it
  /// needs somewhere to stay across the host's yield window. Who completes a
  /// handoff depends on its [`ShutdownDrain`] variant.
  ///
  /// Scoped to the generation the phase 1 was opened against: a successful
  /// `start` publishes a fresh one and drops it (`forget_shutdown_handoff`).
  ///
  /// The slot never goes empty while a stop is still owed: it is cleared under
  /// the same lock hold that publishes the stop. That keeps the non-blocking
  /// surfaces (`begin_shutdown`'s re-entry arm, `runtime_work_pending`)
  /// truthful for the whole wait instead of reading like a runtime with nothing
  /// pending.
  pub(in crate::async_runtime) draining: Option<ShutdownDrain>,
  /// Sticky: `true` once any `begin_shutdown` has OPENED a phase (any arm that
  /// parks a handoff). Never cleared -- not by a finish, not by a `start`, not
  /// by a restart.
  ///
  /// It tells `finish_shutdown` what an empty handoff slot means. On a runtime
  /// that has never announced a stop it is a host bug (phase 2 called on its
  /// own); otherwise somebody else already completed, dropped or superseded the
  /// stop, which phase 2 reports as `Ok(())`. A count of open phases cannot
  /// tell the two apart: it is spent by whichever thread performs the join, NOT
  /// by the thread that opened the phase.
  pub(in crate::async_runtime) phase_ever_opened: bool,
}

impl RuntimeState {
  /// Park an accepted phase 1's handoff and record that a stop has been
  /// announced. Both halves are set under the one lock every opening arm
  /// already holds, so no phase can be open without the flag.
  pub(super) fn open_phase_one(&mut self, drain: ShutdownDrain) {
    self.phase_ever_opened = true;
    self.draining = Some(drain);
  }

  /// Drop any parked handoff. Called by every path that publishes a generation
  /// (`start`, and `backend_locked`'s lazy first backend): a fresh generation
  /// owes nothing to a handoff opened against an earlier one. A surviving
  /// `Settled` would make the next `begin_shutdown` return without stopping
  /// anything, let `finish_shutdown` report `Ok(())`, and pin
  /// `runtime_work_pending` to `false`, so a `shutdown` would claim success
  /// while this generation kept running, kept accepting work and kept its
  /// MultiThread workers unjoined.
  ///
  /// It does NOT clear `phase_ever_opened`: a `start` does not turn an
  /// outstanding phase 2 into a host bug, it turns it into a no-op.
  pub(super) fn forget_shutdown_handoff(&mut self) {
    // Only a settled handoff can ever reach here. `Backend`, `Joining` and
    // `ZeroBackend` are parked for exactly as long as `Stopping` or
    // `StoppingWithoutBackend` is published; every `start` arm waits those out,
    // and `backend_locked` refuses to build a backend under them.
    debug_assert!(
      !matches!(
        self.draining,
        Some(ShutdownDrain::Backend(_) | ShutdownDrain::Joining(_) | ShutdownDrain::ZeroBackend(_))
      ),
      "a start must never publish over an outstanding backend drain"
    );
    self.draining = None;
  }
}

/// What `RuntimeController::finish_shutdown` still owes an outstanding
/// `begin_shutdown`.
pub(in crate::async_runtime) enum ShutdownDrain {
  /// `Stopping(identity)` is published and this backend is waiting to be
  /// drained and joined. The first `finish_shutdown` that finds it takes it.
  Backend(RuntimeBackend),
  /// A `finish_shutdown` has TAKEN the `Backend` handoff and is inside the
  /// join. The marker stays until that thread publishes `Stopped`: an empty
  /// slot would make a re-entering phase 1 park on `lifecycle_changed` and
  /// `runtime_work_pending` answer `false` about work the finisher is still
  /// waiting for.
  ///
  /// The backend rides along only for the FIRST half of that window
  /// (`wait_until_idle`), the half that can still report work. The drainer
  /// clears it before releasing its own last reference, because that release is
  /// what drops the executor and lets the workers exit: a marker that kept a
  /// clone alive would wedge the worker join forever.
  ///
  /// It is NOT up for grabs -- a second `finish_shutdown` that finds it waits
  /// for the publication and reports it.
  Joining(Option<RuntimeBackend>),
  /// Phase 1 completed a zero-backend transition (`Initial`, or an already
  /// stopped runtime): phase 2 has nothing left to drain.
  Settled,
  /// Phase 1 announced a zero-backend stop (`Initial`, or an already stopped
  /// runtime) that still owes the retirement of one or more rejected-submission
  /// destructors before `target` may be published. The lifecycle reads
  /// `StoppingWithoutBackend(target)` for the whole window.
  ///
  /// Those destructors are arbitrary user `Drop` code running on the REJECTING
  /// thread, so waiting for them is exactly what phase 1 must not do: on the
  /// threaded WASI artifact that thread can be waiting for a JavaScript turn
  /// the phase-1 caller can only give by returning. Phase 2 does the wait.
  ///
  /// It is NOT taken out of the slot -- there is nothing to own -- so every
  /// `finish_shutdown` that finds it re-reads the slot after each wake, and
  /// only the one that observes `rejected_drops == 0` publishes the target.
  ZeroBackend(ZeroBackendShutdownTarget),
}
