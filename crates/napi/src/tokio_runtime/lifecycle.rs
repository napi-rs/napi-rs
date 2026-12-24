#[cfg(all(feature = "async-runtime", feature = "tokio_rt"))]
use std::sync::atomic::Ordering;

#[cfg(all(feature = "tokio_rt", not(target_os = "emscripten")))]
use super::built_in_tokio::fill_empty_tokio_runtime;
#[cfg(all(
  feature = "tokio_rt",
  any(
    feature = "async-runtime",
    all(target_os = "emscripten", not(napi_emscripten_hosted_tokio))
  )
))]
use super::built_in_tokio::refill_drained_tokio_runtime;
#[cfg(all(
  feature = "tokio_rt",
  any(feature = "async-runtime", not(napi_emscripten_hosted_tokio))
))]
use super::built_in_tokio::shutdown_tokio_runtime;
#[cfg(all(feature = "tokio_rt", not(napi_emscripten_hosted_tokio)))]
use super::built_in_tokio::take_built_in_runtime;
#[cfg(all(feature = "async-runtime", feature = "tokio_rt"))]
use super::built_in_tokio::{RT, RT_CONSTRUCTED, USER_DEFINED_RT};
#[cfg(all(feature = "tokio_rt", napi_emscripten_hosted_tokio))]
use super::emscripten_hosted_tokio;
#[cfg(feature = "async-runtime")]
use super::registry::ASYNC_RUNTIME_REGISTRY;
#[cfg(target_family = "wasm")]
use super::wasm_disposal::wasm_env_disposing;
#[cfg(all(doc, feature = "async-runtime"))]
use super::{register_async_runtime, AsyncRuntime};

/// Start the async runtime.
///
/// When the `async-runtime` feature is enabled and a custom [`AsyncRuntime`] backend has been
/// registered through [`register_async_runtime`], this closes the registration window and calls
/// the backend's [`AsyncRuntime::start`] hook. If that hook returns an error or panics,
/// [`AsyncRuntime::shutdown`] is called to roll back the partial start. Selecting a custom
/// backend never constructs the built-in Tokio runtime.
///
/// Otherwise (the `tokio_rt` path):
///
/// In Node.js native targets the async runtime will be dropped when Node env exits.
/// But in Electron renderer process, the Node env will exits and recreate when the window reloads.
/// So we need to ensure that the async runtime is initialized when the Node env is created.
///
/// In wasm targets, the async runtime will not been shutdown automatically due to the limitation of the wasm runtime.
/// So, you need to call `shutdown_async_runtime` function to manually shutdown the async runtime.
/// In some scenarios, you may want to start the async runtime again like in tests.
pub fn start_async_runtime() {
  // Past the wasm environment cleanup barrier this is a no-op, so an addon export called from a
  // JavaScript callback that runs during disposal cannot bring the runtime back up behind the
  // loader's back — neither the custom backend (through `activate`) nor the built-in Tokio
  // runtime the teardown drained. See [`WASM_ENV_DISPOSING`]. Module registration releases the
  // latch before calling this, so a new environment still starts normally.
  // On the hosted loop without `async-runtime` nothing follows it.
  #[cfg(all(target_family = "wasm", not(feature = "noop")))]
  #[allow(clippy::needless_return)]
  if wasm_env_disposing() {
    return;
  }
  #[cfg(feature = "async-runtime")]
  if ASYNC_RUNTIME_REGISTRY.activate() {
    // A custom backend owns the runtime lifecycle; do not construct Tokio. But in combined
    // builds the Tokio compatibility helpers (`spawn`, `block_on`, `spawn_blocking`,
    // `within_runtime_if_available`) stay Tokio-backed and may have constructed the built-in
    // runtime lazily; a previous `shutdown_async_runtime` then drained it. Refill it on
    // re-activation (worker restart, Electron renderer reload) — otherwise every later helper
    // call panics on the drained slot until the next dispatch-driven self-heal.
    // `run_claimed_start` already refills on any successful start, but `activate` can return
    // with the phase already `Starting`/`Started` without running it; the direct call keeps
    // the guarantee that the helpers work as soon as this function returns.
    #[cfg(feature = "tokio_rt")]
    refill_drained_tokio_runtime();
    // The return only exists to skip the built-in Tokio (re)construction below, which is
    // `tokio_rt`-only; in a pure `async-runtime` build there is nothing to skip.
    #[cfg(feature = "tokio_rt")]
    return;
  }
  // On Emscripten, Tokio starts on first use instead (`RT`, or
  // `EmscriptenEventLoop::current` for the hosted loop): its `Builder` reads
  // random bytes for its seed, and workerd forbids random values in a Worker's
  // global scope, so starting it here would stop the module from loading at
  // module scope. A runtime that a shutdown drained is still refilled here, as
  // on the other targets.
  #[cfg(all(feature = "tokio_rt", not(target_os = "emscripten")))]
  fill_empty_tokio_runtime();
  #[cfg(all(
    feature = "tokio_rt",
    target_os = "emscripten",
    not(napi_emscripten_hosted_tokio)
  ))]
  refill_drained_tokio_runtime();
}

/// Shutdown the async runtime.
///
/// When a custom [`AsyncRuntime`] backend has been registered, this calls the backend's
/// [`AsyncRuntime::shutdown`] hook — the backend's sole resource-release and quiescence hook.
/// In combined `async-runtime` + `tokio_rt` builds a built-in Tokio runtime that a Tokio
/// compatibility helper constructed lazily is also drained, on a best-effort basis: a helper's
/// very first Tokio construction racing this teardown can leave the built-in runtime running,
/// the same teardown-race window the plain `tokio_rt` path has (whose bounded shutdown does not
/// guarantee Tokio quiescence either). The drained pair is restored together: the next
/// [`start_async_runtime`] *or* the next runtime-backed dispatch (which self-heals the idle
/// custom backend) refills the drained Tokio runtime alongside the backend restart. Tokio
/// compatibility helpers called after this shutdown but before either of those still panic on
/// the empty slot, exactly as they do after a `tokio_rt`-only shutdown. Otherwise the built-in
/// Tokio runtime is shut down, waiting up to 100 ms for its threads to exit; threads still busy
/// after that keep running in the background. Called from inside a Tokio runtime context, or on
/// wasm, it does not wait at all.
///
/// On wasm targets this is a no-op past the environment cleanup barrier, mirroring
/// [`start_async_runtime`]: from the moment `napi_prepare_wasm_env_cleanup`(`_begin`) latches the
/// disposal, the loader owns the teardown and its `…_finish` call is the one that joins.
///
/// # Warning
///
/// You do not need to call this: napi-rs shuts the runtime down when the last environment that
/// loaded the addon is torn down. Do not call it while a `#[napi] async fn`, `Env::spawn_future`
/// or `AsyncBlock` promise is still pending. The shutdown drops the tasks that did not complete,
/// and on native targets each of their promises is rejected with
/// `Error("task was cancelled before completion")` (`code` `GenericFailure`). JavaScript that
/// awaits such a promise gets that error. A promise that nothing handles (a call whose result
/// JavaScript ignored) becomes an unhandled rejection: Node ends the process with exit code 1 on
/// the main thread, and a worker emits `'error'`. The shutdown at environment teardown delivers
/// no rejection, because that environment can no longer run JavaScript. On wasm the promises of
/// dropped tasks stay pending.
pub fn shutdown_async_runtime() {
  // Past the wasm environment cleanup barrier the loader owns the teardown, so this must not
  // perform the join itself. The two-phase handshake yields real event-loop turns between
  // `napi_prepare_wasm_env_cleanup_begin` and `…_finish`, and an addon export called from one of
  // those turns would otherwise wait for backend work on the JavaScript thread — the same thread
  // a parked blocking closure needs a turn from — wedging the disposal that was split apart to
  // avoid exactly that. Returning here loses nothing: phase 1 already published the stop, and the
  // `finish` the loader still owes performs the join. The cleanup exports never reach this
  // function (they call `begin_shutdown_async_runtime` / `finish_shutdown_async_runtime`
  // directly), so the guard cannot disarm the teardown it protects. See `WASM_ENV_DISPOSING`.
  #[cfg(all(target_family = "wasm", not(feature = "noop")))]
  if wasm_env_disposing() {
    return;
  }
  #[cfg(feature = "async-runtime")]
  if ASYNC_RUNTIME_REGISTRY.deactivate() {
    drain_tokio_peer_after_backend_shutdown();
    // The return only exists to skip the built-in Tokio teardown below, which is
    // `tokio_rt`-only; in a pure `async-runtime` build there is nothing to skip.
    #[cfg(feature = "tokio_rt")]
    return;
  }
  #[cfg(all(feature = "tokio_rt", napi_emscripten_hosted_tokio))]
  emscripten_hosted_tokio::shutdown();
  #[cfg(all(feature = "tokio_rt", not(napi_emscripten_hosted_tokio)))]
  if let Some(rt) = take_built_in_runtime() {
    shutdown_tokio_runtime(rt);
  }
}

/// Drain a built-in Tokio runtime that lives *beside* a custom backend, after that backend's
/// teardown has run.
///
/// The custom backend owns the runtime lifecycle, but the Tokio compatibility helpers
/// (`spawn`, `block_on`, `spawn_blocking`, `within_runtime_if_available`) stay Tokio-backed in
/// combined builds and may have constructed the built-in runtime lazily AFTER the backend was
/// selected.
///
/// Called from [`shutdown_async_runtime`] and, on wasm, from the second phase of the split
/// teardown — the same position in the sequence either way: after the backend's shutdown
/// returned.
#[cfg(feature = "async-runtime")]
fn drain_tokio_peer_after_backend_shutdown() {
  #[cfg(all(feature = "tokio_rt", napi_emscripten_hosted_tokio))]
  emscripten_hosted_tokio::shutdown();
  // Gated on `RT_CONSTRUCTED` so this never forces a construction, preserving the "selecting a
  // custom backend never constructs Tokio" promise.
  #[cfg(feature = "tokio_rt")]
  if let Some(rt) = RT_CONSTRUCTED
    .load(Ordering::SeqCst)
    .then(|| RT.write().ok().and_then(|mut rt| rt.take()))
    .flatten()
  {
    shutdown_tokio_runtime(rt);
  }
  // Also drain a user-supplied runtime that `create_custom_tokio_runtime` parked in
  // `USER_DEFINED_RT` but no Tokio helper ever forced into `RT` (so `RT_CONSTRUCTED` is
  // false and the drain above was a no-op). Unlike the `tokio_rt`-only fall-through in
  // [`shutdown_async_runtime`], this path is reached without ever constructing `RT`, so that
  // runtime's worker threads would otherwise outlive the env. Idempotent: once `RT` was built,
  // `create_runtime` already took `USER_DEFINED_RT`, so this is `None`; and like the drain
  // above it never forces `RT`, preserving the "never constructs Tokio" promise.
  #[cfg(feature = "tokio_rt")]
  if let Some(user_rt) = USER_DEFINED_RT
    .get()
    .and_then(|rt| rt.write().ok().and_then(|mut rt| rt.take()))
  {
    shutdown_tokio_runtime(user_rt);
  }
}

/// Phase 1 of [`shutdown_async_runtime`], for the wasm environment cleanup exports: everything
/// that never waits.
///
/// Answers whether the announced stop still owes a wait — backend work that is still live, or a
/// rejected submission whose destructor is still running on another thread — so the
/// `napi_prepare_wasm_env_cleanup_begin` export can tell its loader to turn the event loop before
/// calling [`finish_shutdown_async_runtime`].
///
/// Call it once per teardown: the cleanup exports hold the latch that makes a repeated `begin`
/// re-report the poll instead of reaching this.
///
/// With no custom backend the built-in Tokio teardown is `shutdown_background`, which never
/// waits either, so it belongs entirely to this phase and phase 2 has nothing left to do — the
/// `tokio_rt`-only path keeps its exact current behaviour.
#[cfg(target_family = "wasm")]
pub(crate) fn begin_shutdown_async_runtime() -> bool {
  #[cfg(feature = "async-runtime")]
  if let Some(pending) = ASYNC_RUNTIME_REGISTRY.begin_deactivate() {
    // The Tokio peer is drained in phase 2, which is where `shutdown_async_runtime` drains it:
    // after the backend's teardown.
    return pending;
  }
  #[cfg(all(feature = "tokio_rt", napi_emscripten_hosted_tokio))]
  emscripten_hosted_tokio::shutdown();
  #[cfg(all(feature = "tokio_rt", not(napi_emscripten_hosted_tokio)))]
  if let Some(rt) = take_built_in_runtime() {
    rt.shutdown_background();
  }
  false
}

/// Non-blocking poll for the window between the two phases: `true` means the announced stop still
/// owes a wait — backend work, or a rejected submission whose destructor is still running on
/// another thread — and `false` means [`finish_shutdown_async_runtime`] will not wait.
///
/// Safe to call at any time, including with no teardown outstanding.
#[cfg(target_family = "wasm")]
pub(crate) fn async_runtime_work_pending() -> bool {
  #[cfg(feature = "async-runtime")]
  {
    ASYNC_RUNTIME_REGISTRY.deactivate_work_pending()
  }
  #[cfg(not(feature = "async-runtime"))]
  {
    false
  }
}

/// Phase 2 of [`shutdown_async_runtime`], for the wasm environment cleanup exports: the part
/// that waits and joins, plus the Tokio peer drain that follows it.
///
/// Only for a phase 1 the caller started — the cleanup exports hold that latch, and an unpaired
/// `finish` never reaches here.
#[cfg(target_family = "wasm")]
pub(crate) fn finish_shutdown_async_runtime() {
  #[cfg(feature = "async-runtime")]
  if ASYNC_RUNTIME_REGISTRY.finish_deactivate() {
    drain_tokio_peer_after_backend_shutdown();
  }
}
