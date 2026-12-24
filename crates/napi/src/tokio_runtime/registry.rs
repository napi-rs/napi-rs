use std::{
  panic::{catch_unwind, AssertUnwindSafe},
  sync::{Mutex, MutexGuard, OnceLock, PoisonError},
};

#[cfg(feature = "tokio_rt")]
use super::built_in_tokio::refill_drained_tokio_runtime;
#[cfg(any(not(feature = "tokio_rt"), not(target_family = "wasm")))]
use super::spi::AsyncRuntimeGuard;
use super::spi::{drop_contained, retire_rejected_async_runtime, AsyncRuntime};
#[cfg(target_family = "wasm")]
use super::wasm_disposal::wasm_env_disposing;
#[cfg(doc)]
use super::AsyncRuntimeRejection;
use crate::{Error, Result};

const DUPLICATE_RUNTIME_ERROR: &str =
  "register_async_runtime was called more than once for the same addon image";
const LATE_RUNTIME_REGISTRATION_ERROR: &str = "register_async_runtime must be called before the first Node-API environment begins activation or an earlier runtime-backed operation commits a backend choice";
#[cfg(not(feature = "tokio_rt"))]
pub(super) const MISSING_RUNTIME_BACKEND_ERROR: &str = "no AsyncRuntime backend is registered; call `register_async_runtime` from `#[module_init]` before invoking runtime-backed operations";

/// Process-global (per addon image) registry holding the custom [`AsyncRuntime`] selection.
pub(super) struct AsyncRuntimeRegistry {
  backend: OnceLock<Box<dyn AsyncRuntime>>,
  /// Registration-window and lifecycle state. Every check-then-act transition (the duplicate
  /// check, window check, and publication in [`Self::try_register`]; the backend read and
  /// freeze in [`Self::commit_selection`] and [`Self::activate`]; every
  /// [`RegistryState::phase`] transition) runs under this single lock, so the transitions are
  /// linearized: a freeze can no longer slip between registration's checks and its
  /// publication, and a commit cannot interleave with a late registration.
  /// Backend hooks (`start`/`spawn`/`shutdown`) are never called while the lock is held.
  state: Mutex<RegistryState>,
  /// Serializes the backend's lifecycle hooks: the start-with-rollback sequence
  /// ([`Self::run_claimed_start`]) and the teardown `shutdown` ([`Self::deactivate`]) run under
  /// this lock, so a teardown waits out an in-flight start and never reports quiescence while
  /// `start` may still be creating backend resources.
  ///
  /// Lock ordering: `lifecycle` before `state`, NEVER the reverse (a thread holding `state`
  /// must not acquire `lifecycle`). Dispatch (`backend.spawn`) happens outside both locks.
  /// Holding `lifecycle` across the hooks cannot deadlock because the [`AsyncRuntime`]
  /// contract forbids `start`/`shutdown` from re-entering napi's runtime registration or
  /// lifecycle functions.
  lifecycle: Mutex<()>,
  /// A duplicate/late registration error recorded by the infallible [`register_async_runtime`];
  /// surfaced by every later runtime-backed call.
  deferred_registration_error: Mutex<Option<&'static str>>,
}

/// Lifecycle phase of the selected custom backend for the current zero-to-live environment
/// cycle. Transitions happen under the registry's `state` lock; the `Starting → Started/Idle`
/// completion additionally runs under the `lifecycle` lock.
#[derive(Clone, Copy, PartialEq, Eq)]
enum LifecyclePhase {
  /// No start-with-rollback sequence ran for this cycle, the last one was rolled back, or a
  /// teardown completed. The next dispatch or activation claims a fresh start.
  Idle,
  /// A dispatch or activation claimed the start; its start-with-rollback sequence has not
  /// completed yet. Further dispatches proceed without waiting — submissions may arrive before
  /// `start` completes, which the [`AsyncRuntime::spawn`] contract requires backends to
  /// tolerate.
  Starting,
  /// The start-with-rollback sequence completed successfully for this cycle.
  Started,
}

struct RegistryState {
  /// Once `true`, the registration window is closed: either an environment began activation or
  /// a runtime-backed operation committed a backend choice.
  selection_frozen: bool,
  /// Where the selected custom backend stands in the current zero-to-live environment cycle.
  /// [`AsyncRuntimeRegistry::deactivate`] resets it to [`LifecyclePhase::Idle`], so restart
  /// cycles start the backend again.
  phase: LifecyclePhase,
}

impl AsyncRuntimeRegistry {
  const fn new() -> Self {
    Self {
      backend: OnceLock::new(),
      state: Mutex::new(RegistryState {
        selection_frozen: false,
        phase: LifecyclePhase::Idle,
      }),
      lifecycle: Mutex::new(()),
      deferred_registration_error: Mutex::new(None),
    }
  }

  fn lock_state(&self) -> MutexGuard<'_, RegistryState> {
    // The lock only ever guards plain flag reads/writes, so a poisoned guard (impossible in
    // practice: no code below can panic while holding it) is still consistent to reuse.
    self.state.lock().unwrap_or_else(PoisonError::into_inner)
  }

  fn lock_lifecycle(&self) -> MutexGuard<'_, ()> {
    // The guarded data is `()` and the hooks that run under this lock are unwind-contained
    // (`start_backend_with_rollback` catches, `deactivate` aborts), so a poisoned guard is
    // still consistent to reuse.
    self
      .lifecycle
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
  }

  /// First-writer-wins registration. On rejection the backend is handed back to the caller for
  /// retirement together with the reason.
  fn try_register(
    &self,
    runtime: Box<dyn AsyncRuntime>,
  ) -> std::result::Result<(), (&'static str, Box<dyn AsyncRuntime>)> {
    let state = self.lock_state();
    if self.backend.get().is_some() {
      return Err((DUPLICATE_RUNTIME_ERROR, runtime));
    }
    if state.selection_frozen {
      return Err((LATE_RUNTIME_REGISTRATION_ERROR, runtime));
    }
    match self.backend.set(runtime) {
      Ok(()) => {
        // A published backend is reachable for the rest of the process: `backend` is a
        // `OnceLock` that is never cleared, and its trait object's vtable — plus every
        // thread, waker, and destructor the backend creates in `start` — lives in this
        // addon's image. Node unloads an addon as soon as the environment that loaded it
        // goes away, so without pinning, `shutdown` at a later teardown (or any backend
        // thread that outlives its environment) would run unmapped code. The built-in Tokio
        // paths pin for the same reason in `create_runtime` and `create_custom_tokio_runtime`;
        // pinning here is what gives a pure `async-runtime` build (no `tokio_rt`) the same
        // protection. Publication is the earliest safe point: it happens once, and it happens
        // before `start` can be called.
        #[cfg(not(target_family = "wasm"))]
        crate::bindgen_runtime::retain_current_module_for_unload_safety();
        Ok(())
      }
      // Unreachable while every publication goes through the state lock; kept for robustness.
      Err(rejected) => Err((DUPLICATE_RUNTIME_ERROR, rejected)),
    }
  }

  fn record_registration_error(&self, reason: &'static str) {
    if let Ok(mut slot) = self.deferred_registration_error.lock() {
      if slot.is_none() {
        *slot = Some(reason);
      }
    }
  }

  pub(super) fn deferred_registration_error(&self) -> Option<&'static str> {
    self
      .deferred_registration_error
      .lock()
      .ok()
      .and_then(|slot| *slot)
  }

  /// Commit the backend selection for a runtime-backed operation and return the custom backend
  /// if one is selected. `fallback_commits` is `true` when a built-in Tokio fallback exists
  /// (combined builds): taking the fallback also commits a choice and closes the registration
  /// window. In pure `async-runtime` builds a missing backend leaves the selection undecided.
  pub(super) fn commit_selection(&self, fallback_commits: bool) -> Option<&dyn AsyncRuntime> {
    let mut state = self.lock_state();
    let backend = self.backend.get().map(|backend| backend.as_ref());
    if backend.is_some() || fallback_commits {
      state.selection_frozen = true;
    }
    backend
  }

  /// Make sure the selected backend received its `start()` before a dispatch.
  ///
  /// Module-export hooks (`#[napi(module_exports)]` and the compat callbacks) run with a live
  /// `Env` before `start_async_runtime`, so a runtime-backed call (for example
  /// [`crate::Env::spawn_future`]) can dispatch to the backend before environment activation.
  /// The start-with-rollback sequence runs at most once per zero-to-live cycle: the
  /// `Idle → Starting` claim happens under the state lock, and the claim is completed under
  /// the lifecycle lock in [`Self::run_claimed_start`]. A dispatch that observes an in-flight
  /// `Starting` proceeds without waiting; spawning before `start` completes is
  /// contract-legal (see [`AsyncRuntime::spawn`]).
  ///
  /// Past the wasm environment cleanup barrier this claims nothing: the `Idle` phase there is
  /// the one the barrier's teardown left behind, and restarting the backend from a JavaScript
  /// callback that runs during disposal would create resources the already-returned `shutdown`
  /// can never stop (see `WASM_ENV_DISPOSING`). The dispatch then proceeds against the
  /// stopped backend, exactly like a dispatch that races a teardown.
  pub(super) fn ensure_started(&self, backend: &dyn AsyncRuntime) {
    #[cfg(all(target_family = "wasm", not(feature = "noop")))]
    if wasm_env_disposing() {
      return;
    }
    {
      let mut state = self.lock_state();
      match state.phase {
        LifecyclePhase::Starting | LifecyclePhase::Started => return,
        LifecyclePhase::Idle => state.phase = LifecyclePhase::Starting,
      }
    }
    self.run_claimed_start(backend);
  }

  /// Run `f` inside the registered backend's context — the pure `async-runtime` sync path behind
  /// [`within_runtime_if_available`]. Mirrors the async dispatch path in `execute_future_impl`:
  ///
  /// 1. `ensure_started` before entering, because a sync `#[napi(async_runtime)]` wrapper can
  ///    reach here from a module-export hook before `start_async_runtime` runs, or after an
  ///    explicit `shutdown_async_runtime` while the env stays live (the backend is then dormant).
  /// 2. A panicking `enter()` hook is contained like every other custom-backend hook: the
  ///    generated sync trampoline only wraps the body in `catch_unwind` when the user opts into
  ///    `#[napi(catch_unwind)]`, so an uncontained `enter()` panic would unwind across the
  ///    `extern "C"` boundary and abort the process. Containment also extends to what `enter()`
  ///    returns: a backend `Error` (whose `Drop` can panic when it owns a JS reference) and the
  ///    guard (whose `Drop` runs after `f`, possibly while `f` is unwinding) are both disposed
  ///    through [`drop_contained`].
  ///
  /// With no backend registered, `f` runs directly (no selection is frozen).
  #[cfg(all(
    feature = "async-runtime",
    not(feature = "tokio_rt"),
    not(feature = "noop")
  ))]
  fn within_runtime<F: FnOnce() -> T, T>(&self, f: F) -> T {
    // Past the wasm environment cleanup barrier the backend has been shut down and must not be
    // brought back up or entered again (see [`WASM_ENV_DISPOSING`]). A synchronous export still
    // has to run — it has a value to return — so it runs without the runtime context, exactly
    // like it would on a build with no backend registered.
    #[cfg(all(target_family = "wasm", not(feature = "noop")))]
    if wasm_env_disposing() {
      return f();
    }
    if let Some(backend) = self.commit_selection(false) {
      self.ensure_started(backend);
      let _guard = match catch_unwind(AssertUnwindSafe(|| backend.enter())) {
        // Hold the guard in a `ContainedGuard` so its own `Drop` (after `f`) is contained too.
        Ok(Ok(guard)) => Some(ContainedGuard(Some(guard))),
        // Dispose the returned error through `drop_contained` rather than letting `result.ok()`
        // drop it uncontained (a JS-reference-owning `Error` can panic on drop).
        Ok(Err(error)) => {
          drop_contained(error);
          None
        }
        Err(payload) => {
          drop_contained(payload);
          None
        }
      };
      return f();
    }
    f()
  }

  /// Complete a claimed `Idle → Starting` transition: under the lifecycle lock, re-validate
  /// the claim and run the start-with-rollback sequence, then record the outcome
  /// (`Started` on success, back to `Idle` on rollback, so a later cycle can try again).
  ///
  /// The claim is re-validated because it can be revoked between the claim and this call: a
  /// concurrently completing teardown resets the phase to `Idle` after its `shutdown`
  /// returned ([`Self::deactivate`]). Starting after that would create backend resources the
  /// already-returned environment cleanup can never stop — Node may have unloaded the addon
  /// image. A revoked claimant therefore skips the start; its dispatch proceeds against the
  /// stopped backend, which rejects the submission. The claim may also have been fulfilled by
  /// another claimant queued on the lifecycle lock (phase already `Started`); skipping is
  /// equally correct then.
  fn run_claimed_start(&self, backend: &dyn AsyncRuntime) {
    let _lifecycle = self.lock_lifecycle();
    if self.lock_state().phase != LifecyclePhase::Starting {
      return;
    }
    let phase = if start_backend_with_rollback(backend) {
      // The combined-build refill lives HERE rather than only in `ensure_started`, so that
      // "successful start ⇒ both halves live" is an invariant of every claim path: a
      // dispatch-driven self-heal after an explicit `shutdown_async_runtime` restores the
      // drained Tokio peer together with the custom backend (otherwise
      // `within_runtime_if_available` and friends panic on the empty slot until a NEW env
      // registers), and the env-activation claim reaches here too — its caller
      // (`start_async_runtime`) refills again, which is harmless because the refill is
      // guarded and idempotent. Runs before `Started` is published, so a dispatch that
      // observes `Started` (the `ensure_started` fast path) always finds the slot refilled.
      #[cfg(feature = "tokio_rt")]
      refill_drained_tokio_runtime();
      LifecyclePhase::Started
    } else {
      LifecyclePhase::Idle
    };
    self.lock_state().phase = phase;
  }

  /// First-env-activation hook: close the registration window and start the custom backend if
  /// one is selected and not already starting or started (by an earlier activation without an
  /// intervening [`Self::deactivate`], or by a pre-activation dispatch through
  /// [`Self::ensure_started`]). Returns `true` when a custom backend owns the runtime
  /// lifecycle.
  pub(super) fn activate(&self) -> bool {
    let backend = {
      let mut state = self.lock_state();
      state.selection_frozen = true;
      let Some(backend) = self.backend.get() else {
        return false;
      };
      match state.phase {
        LifecyclePhase::Starting | LifecyclePhase::Started => return true,
        LifecyclePhase::Idle => state.phase = LifecyclePhase::Starting,
      }
      backend
    };
    self.run_claimed_start(backend.as_ref());
    true
  }

  /// Last-env-teardown hook. Returns `true` when a custom backend owned the lifecycle.
  ///
  /// Takes the lifecycle lock first, so an in-flight start-with-rollback sequence completes
  /// (and, on this teardown's `shutdown`, is fully quiesced) before this returns — teardown
  /// never reports quiescence while `start` may still be creating backend resources. Resetting
  /// the phase to `Idle` only after `shutdown` returned also revokes any start claim made
  /// before this teardown completed (see [`Self::run_claimed_start`]), so a dispatch racing
  /// the teardown cannot start the backend afterwards — it spawns into the stopped backend and
  /// gets rejected instead. The next dispatch or activation begins a new cycle and starts the
  /// backend again.
  pub(super) fn deactivate(&self) -> bool {
    let Some(backend) = self.backend.get() else {
      return false;
    };
    let _lifecycle = self.lock_lifecycle();
    match catch_unwind(AssertUnwindSafe(|| backend.shutdown())) {
      // A `shutdown` that returned has delivered quiescence even when it reports an error;
      // dispose of that error with `Drop`-panic containment so nothing unwinds past here.
      Ok(shutdown_result) => drop_contained(shutdown_result),
      Err(payload) => {
        // Same rationale as the `start` rollback: quiescence is only guaranteed when
        // `shutdown` returns, and this runs at last-env teardown right before Node may unload
        // the image. Nothing may drop before the abort — a panicking payload `Drop` would
        // unwind first and could dodge the mandated abort under a caller's `catch_unwind` —
        // so the payload is leaked instead.
        std::mem::forget(payload);
        std::process::abort();
      }
    }
    self.lock_state().phase = LifecyclePhase::Idle;
    true
  }
}

#[cfg(target_family = "wasm")]
impl AsyncRuntimeRegistry {
  /// Phase 1 of [`Self::deactivate`]: everything up to and including the backend's
  /// [`AsyncRuntime::begin_shutdown`], which never waits.
  ///
  /// `None` means no custom backend owns the lifecycle, so the caller falls through to the
  /// built-in Tokio teardown exactly as [`shutdown_async_runtime`] does. `Some(pending)` means
  /// phase 1 ran and `pending` reports whether [`Self::finish_deactivate`] still has work to
  /// wait for.
  ///
  /// # Why the lifecycle lock is released between the phases
  ///
  /// [`Self::deactivate`] holds it across its single call so a teardown never reports quiescence
  /// while a `start` may still be creating resources. Each phase takes it for itself instead of
  /// one phase parking it for the other, because the window between them is a *host event loop*:
  /// arbitrary JavaScript runs in it, and an addon export reaching `shutdown_async_runtime` while
  /// this thread held a non-reentrant lock would hang the instance rather than merely misbehave.
  /// Nothing is lost by releasing it — the exclusion is against `run_claimed_start`, whose two
  /// callers (`start_async_runtime` and [`Self::ensure_started`]) both return early on wasm for
  /// the whole window, because phase 1 sets the disposal latch before it takes the lock. See
  /// `WASM_ENV_DISPOSING`.
  ///
  /// Whether a phase 1 is outstanding is tracked by the caller (the cleanup exports in
  /// `bindgen_runtime::module_register::wasm_exports`), which is the one latch for it; this function does not
  /// second-guess it.
  ///
  /// [`shutdown_async_runtime`]: super::shutdown_async_runtime
  pub(super) fn begin_deactivate(&self) -> Option<bool> {
    let backend = self.backend.get()?;
    let _lifecycle = self.lock_lifecycle();
    match catch_unwind(AssertUnwindSafe(|| backend.begin_shutdown())) {
      Ok(Ok(pending)) => Some(pending),
      // Phase 1 owes no quiescence — phase 2 does — so a reported error is not fatal here: it
      // is disposed of with `Drop`-panic containment and the poll answers for the backend
      // instead. Phase 2 still runs, and still has to deliver the guarantee.
      Ok(Err(error)) => {
        drop_contained(error);
        Some(backend.shutdown_work_pending())
      }
      // Same rationale as [`Self::deactivate`]: an unwinding lifecycle hook leaves the backend
      // unprovably live while Node may unload the addon image, and nothing may drop before the
      // mandated abort, so the payload is leaked instead.
      Err(payload) => {
        std::mem::forget(payload);
        std::process::abort();
      }
    }
  }

  /// Non-blocking poll for the window between the phases: `true` means
  /// [`Self::finish_deactivate`] still has backend work to wait for.
  pub(super) fn deactivate_work_pending(&self) -> bool {
    self
      .backend
      .get()
      .is_some_and(|backend| backend.shutdown_work_pending())
  }

  /// Phase 2 of [`Self::deactivate`]: the backend's [`AsyncRuntime::finish_shutdown`] — the call
  /// that owes quiescence — and then the `Idle` phase reset, under the lifecycle lock and in the
  /// order [`Self::deactivate`] does them.
  ///
  /// Returns `true` when a custom backend owned the lifecycle, like [`Self::deactivate`]. The
  /// caller only calls this for a phase 1 it started.
  pub(super) fn finish_deactivate(&self) -> bool {
    let Some(backend) = self.backend.get() else {
      return false;
    };
    let _lifecycle = self.lock_lifecycle();
    match catch_unwind(AssertUnwindSafe(|| backend.finish_shutdown())) {
      // Like [`Self::deactivate`]: a hook that returned has delivered quiescence even when it
      // reports an error; dispose of that error with `Drop`-panic containment.
      Ok(finish_result) => drop_contained(finish_result),
      Err(payload) => {
        std::mem::forget(payload);
        std::process::abort();
      }
    }
    self.lock_state().phase = LifecyclePhase::Idle;
    true
  }
}

/// Wraps a backend-provided [`AsyncRuntimeGuard`] so its `Drop` is disposed through
/// [`drop_contained`]. A panicking guard teardown — including one that fires while `f()` is
/// already unwinding, which would otherwise double-panic and abort — is contained instead of
/// crossing the sync `extern "C"` trampoline. Used on the pure `async-runtime` sync path, and by
/// the env teardown cancel of a task spawned on the custom backend (see
/// [`enter_backend_for_teardown`]), on native, in combined `tokio_rt` builds too.
#[cfg(any(not(feature = "tokio_rt"), not(target_family = "wasm")))]
pub(super) struct ContainedGuard<'a>(Option<Box<dyn AsyncRuntimeGuard + 'a>>);

#[cfg(any(not(feature = "tokio_rt"), not(target_family = "wasm")))]
impl Drop for ContainedGuard<'_> {
  fn drop(&mut self) {
    if let Some(guard) = self.0.take() {
      drop_contained(guard);
    }
  }
}

/// Run a backend's `start` hook; a failed or panicking start is rolled back through `shutdown`.
/// If the rollback `shutdown` itself unwinds, the process aborts (like
/// [`retire_rejected_async_runtime`]): the safety contract only guarantees quiescence when
/// `shutdown` *returns*, so an unwinding rollback leaves the backend unprovably live while Node
/// may unload the addon image. Returns `true` when `start` succeeded, `false` when it was
/// rolled back. Whatever the failed `start` returned or threw is disposed of through
/// [`drop_contained`], so a panicking payload `Drop` cannot unwind out and skip the caller's
/// `Starting → Idle` phase bookkeeping.
fn start_backend_with_rollback(backend: &dyn AsyncRuntime) -> bool {
  match catch_unwind(AssertUnwindSafe(|| backend.start())) {
    Ok(Ok(())) => return true,
    // Bind and dispose of the failure value BEFORE the rollback: left unbound in the match
    // scrutinee, the caught panic payload would drop only after this function computed its
    // value — a panicking payload `Drop` would then unwind out, skip the caller's phase write
    // (phase stuck `Starting`), and escape into the extern "C" registration path despite the
    // documented rollback.
    Ok(Err(start_error)) => drop_contained(start_error),
    Err(payload) => drop_contained(payload),
  }
  match catch_unwind(AssertUnwindSafe(|| backend.shutdown())) {
    Ok(shutdown_result) => drop_contained(shutdown_result),
    Err(payload) => {
      // Nothing may drop before the mandated abort (see [`AsyncRuntimeRegistry::deactivate`]):
      // leak the payload instead.
      std::mem::forget(payload);
      std::process::abort();
    }
  }
  false
}

pub(super) static ASYNC_RUNTIME_REGISTRY: AsyncRuntimeRegistry = AsyncRuntimeRegistry::new();

/// Register the custom [`AsyncRuntime`] backend for this linked addon image.
///
/// Call this once from `#[module_init]`. That hook is a library constructor and runs before napi
/// owns a Node-API environment, so registration only publishes a dormant backend; napi calls
/// [`AsyncRuntime::start`] before the backend's first dispatch — normally during environment
/// activation, or earlier when a module-init or module-export hook invokes a runtime-backed API
/// during first-env registration. A `start` failure does not gate dispatch, so a backend that is
/// not ready must decline submissions via [`AsyncRuntimeRejection`] or accept and defer them.
///
/// Registration is once per linked addon image and first-writer-wins. `#[module_init]` runs as a
/// library constructor where panicking would abort the process before Node can see an exception,
/// so this infallible wrapper never panics: a duplicate or late registration records the error,
/// and every later runtime-backed operation (for example a generated `#[napi] async fn`)
/// surfaces it by rejecting its promise. The fallible [`try_register_async_runtime`] form
/// returns the error directly. napi invokes [`AsyncRuntime::shutdown`] before dropping a
/// rejected backend, because the unsafe [`AsyncRuntime`] contract does not permit assuming that
/// `Drop` quiesces backend work.
///
/// A successfully registered backend remains reusable across zero-environment shutdown/start
/// cycles, and its `Drop` implementation is not guaranteed to run. Construct it without starting
/// threads or other active resources; acquire those in [`AsyncRuntime::start`] and release them
/// in [`AsyncRuntime::shutdown`].
pub fn register_async_runtime<R: AsyncRuntime>(runtime: R) {
  if let Err((reason, rejected)) = ASYNC_RUNTIME_REGISTRY.try_register(Box::new(runtime)) {
    retire_rejected_async_runtime(rejected);
    ASYNC_RUNTIME_REGISTRY.record_registration_error(reason);
  }
}

/// Try to register a custom async runtime without deferring errors.
///
/// Library constructors should normally use [`register_async_runtime`], which defers reporting
/// until Node provides an environment where napi can surface the failure. Registration after
/// napi begins activating an environment, or after an earlier runtime-backed operation commits a
/// backend choice, returns an error and safely retires the rejected backend through its own
/// [`AsyncRuntime::shutdown`]. A missing-backend error before any environment is activated does
/// not freeze registration.
pub fn try_register_async_runtime<R: AsyncRuntime>(runtime: R) -> Result<()> {
  match ASYNC_RUNTIME_REGISTRY.try_register(Box::new(runtime)) {
    Ok(()) => Ok(()),
    Err((reason, rejected)) => {
      retire_rejected_async_runtime(rejected);
      Err(Error::new(crate::Status::GenericFailure, reason))
    }
  }
}

// This function's signature must be kept in sync with the one in lib.rs, otherwise napi
// will fail to compile with the `async-runtime` feature.
#[cfg(not(feature = "tokio_rt"))]
/// Enter the registered [`AsyncRuntime`] backend's context (via [`AsyncRuntime::enter`]) around
/// the provided closure. When no backend is registered, or entering the context fails, the
/// closure is called directly.
pub fn within_runtime_if_available<F: FnOnce() -> T, T>(f: F) -> T {
  ASYNC_RUNTIME_REGISTRY.within_runtime(f)
}

/// Enters the registered custom [`AsyncRuntime`] backend for the env teardown cancel of a task
/// spawned on it ([`TaskSlot::cancel_claimed`]), which drops the task's future on the JavaScript
/// thread. The backend is read without committing a selection: the task was spawned on it, so it
/// is registered. `enter` runs here on the JavaScript thread during the env teardown, possibly
/// while the backend is shut down, which the contract lets it answer with an error. A failing or
/// panicking `enter` is contained, and the future is then dropped with no context; so is a
/// panicking guard drop. In combined `tokio_rt` builds this is the only call of `enter`.
///
/// [`TaskSlot::cancel_claimed`]: super::task_slot::TaskSlot::cancel_claimed
#[cfg(not(target_family = "wasm"))]
pub(super) fn enter_backend_for_teardown() -> Option<ContainedGuard<'static>> {
  let backend = ASYNC_RUNTIME_REGISTRY.backend.get()?;
  match catch_unwind(AssertUnwindSafe(|| backend.enter())) {
    Ok(Ok(guard)) => Some(ContainedGuard(Some(guard))),
    // Disposed with `Drop`-panic containment, like every value a backend hook hands back.
    Ok(Err(error)) => {
      drop_contained(error);
      None
    }
    Err(payload) => {
      drop_contained(payload);
      None
    }
  }
}

#[cfg(test)]
mod tests;
