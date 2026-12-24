use std::sync::{atomic::Ordering, Arc, Once};

use napi::bindgen_prelude::{register_async_runtime, Env, Object, Result};
// Only the wasm-only registration-failure hook needs these; `JsObjectValue` is
// for `set_named_property` on the global object.
#[cfg(target_family = "wasm")]
use napi::bindgen_prelude::{Error, JsObjectValue, Status, Unknown};
use napi_derive::napi;

// Public because nothing references the exports under `cfg(test)`, where
// `#[napi]` emits no registration: a private module would make them dead code.
pub mod exports;
mod runtime;

#[cfg(all(feature = "tokio-rt", not(target_family = "wasm")))]
use runtime::DuplicateProbeRuntime;
use runtime::{backend_identity, RuntimeState, TestRuntime, BACKEND_IDENTITY, RUNTIME_STATE};

static RUNTIME_REGISTRATION: Once = Once::new();

#[napi_derive::module_init]
fn init() {
  let state = Arc::clone(RUNTIME_STATE.get_or_init(|| Arc::new(RuntimeState::default())));
  BACKEND_IDENTITY.get_or_init(|| backend_identity(&state));
  state.module_init_calls.fetch_add(1, Ordering::Relaxed);
  RUNTIME_REGISTRATION.call_once(|| {
    #[cfg(not(target_family = "wasm"))]
    if std::env::var_os("NAPI_CUSTOM_RUNTIME_TEST_MISSING").is_some() {
      return;
    }

    state
      .runtime_registration_calls
      .fetch_add(1, Ordering::Relaxed);
    register_async_runtime(TestRuntime {
      state: Arc::clone(&state),
    });

    #[cfg(not(target_family = "wasm"))]
    if std::env::var_os("NAPI_CUSTOM_RUNTIME_TEST_DUPLICATE").is_some() {
      #[cfg(feature = "tokio-rt")]
      {
        let duplicate = match (
          std::env::var("NAPI_CUSTOM_RUNTIME_TEST_DUPLICATE_PROBE_STARTED"),
          std::env::var("NAPI_CUSTOM_RUNTIME_TEST_DUPLICATE_PROBE_STOPPED"),
        ) {
          (Ok(started_path), Ok(stopped_path)) => {
            DuplicateProbeRuntime::with_probe(started_path, stopped_path)
              .expect("failed to start duplicate runtime probe")
          }
          _ => DuplicateProbeRuntime::default(),
        };
        register_async_runtime(duplicate);
      }
      #[cfg(not(feature = "tokio-rt"))]
      register_async_runtime(TestRuntime { state });
    }
  });
}

#[napi(module_exports)]
pub fn module_exports_hook(_exports: Object, _env: Env) -> Result<()> {
  // NOTE: the old SPI branch wrapped a marker value here to prove that napi
  // leaves the exports wrap slot to the addon. The minimal SPI base still
  // owns that slot for its wasm env-cleanup bookkeeping, so wrapping the
  // exports object would fail module registration on WASI targets.

  // Registration runs with a live `Env`, so an addon can start async work here
  // and *then* fail, leaving a task in flight while instantiation unwinds into
  // the loader's initialization-rollback path. The barrier cancels that task and
  // queues its rejection, so a rollback that destroys the context without
  // draining first strands the promise — which is what the WASI loaders are
  // asserted not to do.
  //
  // Driven by a global rather than an environment variable: the deferred loader
  // builds its `WASI` with no `env`, so `std::env` is empty there.
  #[cfg(target_family = "wasm")]
  {
    let mut global = _env.get_global()?;
    let flag: Unknown =
      global.get_named_property("__napiCustomRuntimeFailRegistrationAfterSpawn")?;
    if !matches!(
      flag.get_type()?,
      napi::ValueType::Undefined | napi::ValueType::Null
    ) {
      // A task that completes right now. `TestRuntime::spawn` drains inline, so
      // this settles before the barrier ever runs — outside it, which is what
      // sends the settle through the threadsafe-function queue and leaves
      // `napi_wasm_env_cleanup_pending` above zero when the rollback starts.
      // Without it the rollback's drain has nothing to wait for and never
      // schedules a macrotask at all, so the failure modes of that scheduling
      // are unreachable.
      let queued = _env.spawn_future(async { Ok(7u32) })?;
      global.set_named_property("__napiRegistrationQueuedPromise", queued)?;
      let promise = _env.spawn_future(std::future::pending::<Result<()>>())?;
      // Escapes into JavaScript before registration fails, so the test can watch
      // it settle even though instantiation never hands out any exports.
      global.set_named_property("__napiRegistrationSpawnedPromise", promise)?;
      return Err(Error::new(
        Status::GenericFailure,
        "module_exports_hook failed on purpose after spawning a task",
      ));
    }
  }
  Ok(())
}
