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
  /// Handoff between the two shutdown phases, `None` unless a
  /// `begin_shutdown` is outstanding. `RuntimeLifecycle::Stopping` carries no
  /// backend, so the single-call `shutdown` keeps it on its own stack; the
  /// split needs somewhere to park it across the host's yield window.
  ///
  /// Scoped to the generation the phase 1 was opened against: a successful
  /// `start` publishes a fresh one and drops it
  /// (`forget_shutdown_handoff`).
  ///
  /// A `ShutdownDrain::Backend` handoff is taken: whoever finds it takes it,
  /// drains it and publishes the stop; everybody else answers off the
  /// lifecycle. A `ShutdownDrain::ZeroBackend` handoff is not -- there is no
  /// backend to own. Nobody takes it. Every `finish_shutdown` that finds it
  /// waits on `rejected_drops`, and the one that observes zero clears the
  /// slot together with the publication, under one lock hold. Either way the
  /// handoff carries no owner and no credit -- see `phase_ever_opened`.
  ///
  /// The slot never goes empty while a stop is still owed. For `Backend` the
  /// taker swaps the handoff for `ShutdownDrain::Joining`, which stays until
  /// `Stopped` is published under this same lock. For `ZeroBackend` the
  /// handoff itself stays, untouched, until the target lifecycle is published
  /// under that lock. That keeps the non-blocking surfaces
  /// (`begin_shutdown`'s re-entry arm, `runtime_work_pending`) truthful for
  /// the whole wait instead of reading like a runtime with nothing pending.
  pub(in crate::async_runtime) draining: Option<ShutdownDrain>,
  /// Sticky: `true` once any `begin_shutdown` has OPENED a phase (any arm that
  /// parks a handoff, `Backend` or `Settled`). Never cleared -- not by a
  /// finish, not by a `start`, not by a restart.
  ///
  /// It answers the one question `finish_shutdown` cannot answer from
  /// `draining` and the lifecycle alone. An empty handoff slot on a runtime
  /// that has never announced a stop is a host bug (phase 2 called on its
  /// own); an empty slot on a runtime that has announced one only means
  /// somebody else already completed, dropped or superseded it, which phase 2
  /// reports as `Ok(())`.
  ///
  /// A counter was tried here and is wrong by construction: the credit is
  /// spent by whichever thread performs the join, NOT by the thread that
  /// opened the phase. A concurrent in-protocol `finish_shutdown` therefore
  /// pairs off a single-call `shutdown`'s own phase, and that `shutdown` is
  /// then told its stop was never started -- 8.2% of the time on
  /// CurrentThread, after it had already published the stop. `(begin, start)`
  /// pairs leak credits on top of that, turning later orphan finishes into
  /// `Ok`. A bool can neither race nor leak.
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

  /// Drop any parked handoff. Called by every path that publishes a
  /// generation (`start`, and `backend_locked`'s lazy first backend): a fresh
  /// generation owes nothing to a handoff opened against an earlier one.
  ///
  /// Dropping `draining` here is what keeps a stale handoff from answering
  /// for the new generation -- a surviving `Settled` would make the next
  /// `begin_shutdown` return from its outstanding-handoff arm without
  /// stopping anything, let `finish_shutdown` consume it and report `Ok(())`,
  /// and pin `runtime_work_pending` to `false`, so a `shutdown` would claim
  /// success while this generation kept running, kept accepting work and kept
  /// its MultiThread workers unjoined.
  ///
  /// It does NOT clear `phase_ever_opened`. Dropping the handoff answers the
  /// stale-handoff question completely; whether phase 2 may be called at all
  /// is a different question, and a `start` does not turn an outstanding phase
  /// 2 into a host bug -- it turns it into a no-op.
  pub(super) fn forget_shutdown_handoff(&mut self) {
    // Only a settled handoff can ever reach here: `ShutdownDrain::Backend` is
    // parked together with the published `Stopping` and `Joining` replaces it
    // until `Stopped` is published, and every `start` arm waits out
    // `Stopping` instead of publishing over it. `ZeroBackend` is the same
    // argument one lifecycle over: it is parked together with the published
    // `StoppingWithoutBackend`, every `start` arm waits that out, and
    // `backend_locked` refuses to build a backend under it.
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
  /// drained and joined. Nobody owns it yet, so it is still up for grabs.
  Backend(RuntimeBackend),
  /// A `finish_shutdown` has TAKEN the handoff above and is inside the join.
  /// The marker stays until that thread publishes `Stopped`: the lifecycle
  /// reads `Stopping` for the whole window, so an empty slot would make a
  /// re-entering phase 1 park on `lifecycle_changed` and
  /// `runtime_work_pending` answer `false` about work the finisher is
  /// demonstrably still waiting for.
  ///
  /// The backend rides along only for the FIRST half of that window
  /// (`wait_until_idle`), which is the half that can still report work. The
  /// drainer clears it to `None` before releasing its own last reference,
  /// because that release is what drops the executor and lets the workers
  /// exit -- a marker that kept a clone alive would wedge the worker join
  /// forever (observed: `wait_for_all_workers` never returning). By then
  /// `wait_until_idle` has returned, so `None` is the truthful verdict for
  /// the remaining half.
  ///
  /// It is NOT up for grabs -- a second `finish_shutdown` that finds it waits
  /// for the publication and reports it, exactly as it does for an empty slot
  /// on a runtime that has announced a stop.
  Joining(Option<RuntimeBackend>),
  /// Phase 1 completed a zero-backend transition (`Initial`, or an already
  /// stopped runtime): phase 2 has nothing left to drain.
  Settled,
  /// Phase 1 announced a zero-backend stop (`Initial`, or an already stopped
  /// runtime) that still owes the retirement of one or more
  /// rejected-submission destructors before `target` may be published.
  ///
  /// Those destructors are arbitrary user `Drop` code running on the
  /// REJECTING thread, so waiting for them is exactly what phase 1 must not
  /// do: on the threaded WASI artifact that thread can be waiting for a
  /// JavaScript turn the phase-1 caller can only give by returning. The
  /// lifecycle reads `StoppingWithoutBackend(target)` for the whole window,
  /// exactly as `Stopping` + `Backend` do for a generation with a backend, and
  /// phase 2 does the wait and publishes the target.
  ///
  /// It is NOT taken out of the slot the way `Backend` is -- there is nothing
  /// to own -- so every `finish_shutdown` that finds it re-reads the slot
  /// after each wake and only the one that observes `rejected_drops == 0`
  /// under the published target publishes it.
  ZeroBackend(ZeroBackendShutdownTarget),
}
