//! napi adapter: registers the shared scheduler as the addon's
//! [`AsyncRuntime`] backend and exports optional JavaScript-facing host
//! protocol surfaces (CurrentThread task host, JS timer host or record-only
//! timer host stub, and JS config/metrics).
//!
//! Hosts call [`install`] or [`install_exact`] from their own
//! `#[napi_derive::module_init]` hook. This module deliberately ships no
//! `module_init` of its own: the host must resolve its runtime configuration
//! (environment variables, defaults) first and stay in charge of that
//! resolution order.

use std::{future::Future, pin::Pin};

use napi::bindgen_prelude::{
  AsyncRuntime, AsyncRuntimeRejection, AsyncRuntimeTask, register_async_runtime,
};
use napi_derive::napi;

use crate::async_runtime::{
  RuntimeFlavor, RuntimeOptions, begin_shutdown, configure, finish_shutdown, runtime_work_pending,
  shutdown, start, try_block_on_dyn, try_spawn, try_spawn_blocking,
};
use crate::env_config::resolve_drain_linger;

struct SharedAsyncRuntime;

// SAFETY: See the implementation notes in this crate's README. Shutdown closes
// admission, waits for the scheduler generation to quiesce, joins native
// workers, and releases active resources. Independently, napi-rs permanently
// retains the native image after a module that registered this backend exports
// successfully, so externally cloned wakers cannot call into unmapped code.
unsafe impl AsyncRuntime for SharedAsyncRuntime {
  fn spawn(
    &self,
    task: AsyncRuntimeTask,
  ) -> std::result::Result<(), AsyncRuntimeRejection<AsyncRuntimeTask>> {
    match try_spawn(task) {
      Ok(handle) => {
        handle.detach();
        Ok(())
      }
      Err((error, task)) => Err(AsyncRuntimeRejection::new(
        task,
        napi::Error::from_reason(error.to_string()),
      )),
    }
  }

  fn block_on(&self, future: Pin<&mut dyn Future<Output = ()>>) -> napi::Result<()> {
    try_block_on_dyn(future).map_err(|error| napi::Error::from_reason(error.to_string()))
  }

  fn spawn_blocking(
    &self,
    work: Box<dyn FnOnce() + Send + 'static>,
  ) -> std::result::Result<(), AsyncRuntimeRejection<Box<dyn FnOnce() + Send + 'static>>> {
    // Route blocking work submitted through this SPI to the same bounded lane
    // as the scheduler's spawn_blocking facade. See the implementation notes in this crate's README.
    match try_spawn_blocking(work) {
      Ok(handle) => {
        handle.detach();
        Ok(())
      }
      Err((error, work)) => Err(AsyncRuntimeRejection::new(
        work,
        napi::Error::from_reason(error.to_string()),
      )),
    }
  }

  fn start(&self) -> napi::Result<()> {
    start().map_err(|error| napi::Error::from_reason(error.to_string()))
  }

  fn shutdown(&self) -> napi::Result<()> {
    shutdown().map_err(|error| napi::Error::from_reason(error.to_string()))
  }

  // Two-phase teardown. `shutdown` above is still `begin_shutdown` followed by
  // `finish_shutdown`, so a host that calls it gets the same ordering it always did; these
  // three let a host that can turn its event loop put those turns between the phases. That
  // matters on the threaded WASI artifact, where the teardown is entered from the JavaScript
  // thread -- the only thread that can give a running blocking closure the turn it is waiting
  // for, so joining inside one call waits for work that can never finish.
  fn begin_shutdown(&self) -> napi::Result<bool> {
    begin_shutdown().map_err(|error| napi::Error::from_reason(error.to_string()))
  }

  fn shutdown_work_pending(&self) -> bool {
    runtime_work_pending()
  }

  fn finish_shutdown(&self) -> napi::Result<()> {
    finish_shutdown().map_err(|error| napi::Error::from_reason(error.to_string()))
  }
}

#[napi(string_enum)]
#[derive(Clone, Copy)]
pub enum BindingRuntimeFlavor {
  CurrentThread,
  MultiThread,
}

impl From<BindingRuntimeFlavor> for RuntimeFlavor {
  fn from(value: BindingRuntimeFlavor) -> Self {
    match value {
      BindingRuntimeFlavor::CurrentThread => Self::CurrentThread,
      BindingRuntimeFlavor::MultiThread => Self::MultiThread,
    }
  }
}

impl From<RuntimeFlavor> for BindingRuntimeFlavor {
  fn from(value: RuntimeFlavor) -> Self {
    match value {
      RuntimeFlavor::CurrentThread => Self::CurrentThread,
      RuntimeFlavor::MultiThread => Self::MultiThread,
    }
  }
}

// The wasm export name of each `#[napi]` item ends in its position in the
// crate, so these stay after `BindingRuntimeFlavor` and in this order.
#[cfg(feature = "napi-js-config")]
mod js_config;
#[cfg(feature = "napi-task-host")]
mod registration;
#[cfg(feature = "napi-task-host")]
mod task_host;
#[cfg(feature = "napi-timer-host")]
mod timer_host;
#[cfg(all(feature = "napi-timer-host-stub", not(feature = "napi-timer-host")))]
mod timer_host_stub;

#[cfg(feature = "napi-js-config")]
pub use js_config::*;
#[cfg(feature = "napi-task-host")]
pub use registration::*;
#[cfg(feature = "napi-task-host")]
pub use task_host::*;
#[cfg(feature = "napi-timer-host")]
pub use timer_host::*;

/// Configure the shared scheduler with `options` verbatim (without reading any
/// environment variable) and register it as this addon's napi [`AsyncRuntime`]
/// backend.
///
/// Prefer this over [`install`] when the host owns its entire configuration
/// resolution (for example, keeping `drain_linger` at the host-resolved value
/// without consulting [`crate::DRAIN_LINGER_ENV`]).
pub fn install_exact(options: RuntimeOptions) -> napi::Result<()> {
  configure(options).map_err(|error| napi::Error::from_reason(error.to_string()))?;
  register_async_runtime(SharedAsyncRuntime);
  Ok(())
}

/// Configure the shared scheduler and register it as this addon's napi
/// [`AsyncRuntime`] backend.
///
/// Call this from the host's own `#[napi_derive::module_init]` hook, after
/// resolving the process configuration (environment variables, defaults) into
/// [`RuntimeOptions`]. The scheduler never reads the environment itself; the
/// host owns that resolution -- with ONE adapter-owned convenience: `install`
/// resolves the conventional [`crate::DRAIN_LINGER_ENV`] override into
/// [`RuntimeOptions::drain_linger`] here, at the same addon-load boundary
/// where the host resolves its variables (a present numeric value wins over
/// the passed field; absent or non-numeric keeps it -- see
/// [`resolve_drain_linger`]). Hosts that want zero adapter-side environment
/// reads can call [`install_exact`] instead. `configure` validates and
/// normalizes the options (clamping `drain_linger` to its ceiling), and the
/// runtime controller's options remain the reporting authority for
/// `getAsyncRuntimeConfig`.
pub fn install(mut options: RuntimeOptions) -> napi::Result<()> {
  if let Ok(raw) = std::env::var(crate::async_runtime::DRAIN_LINGER_ENV) {
    options.drain_linger = resolve_drain_linger(Some(raw), options.drain_linger);
  }
  install_exact(options)
}

#[cfg(test)]
mod tests {
  use super::SharedAsyncRuntime;
  #[cfg(not(target_family = "wasm"))]
  use crate::test_support::run_cases_in_subprocesses;

  #[test]
  fn shared_runtime_rejects_after_shutdown_and_accepts_after_restart() {
    use std::{
      sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
      },
      time::Duration,
    };

    napi::bindgen_prelude::AsyncRuntime::start(&SharedAsyncRuntime)
      .expect("the adapter runtime must start");
    crate::async_runtime::reset_metrics();
    let (first_tx, first_rx) = mpsc::channel();
    napi::bindgen_prelude::AsyncRuntime::spawn_blocking(
      &SharedAsyncRuntime,
      Box::new(move || {
        first_tx
          .send(())
          .expect("test receiver must still be listening");
      }),
    )
    .unwrap_or_else(|_| panic!("the shared blocking lane must accept napi work"));
    first_rx
      .recv_timeout(Duration::from_secs(5))
      .expect("the shared blocking lane must execute accepted napi work");

    napi::bindgen_prelude::AsyncRuntime::shutdown(&SharedAsyncRuntime)
      .expect("the adapter runtime must shut down");
    let block_on_ran = Arc::new(AtomicBool::new(false));
    let block_on_ran_future = Arc::clone(&block_on_ran);
    let mut block_on_future = std::pin::pin!(async move {
      block_on_ran_future.store(true, Ordering::SeqCst);
    });
    let block_on_error =
      napi::bindgen_prelude::AsyncRuntime::block_on(&SharedAsyncRuntime, block_on_future.as_mut())
        .expect_err("the adapter must reject block_on while stopped");
    assert_eq!(
      block_on_error.reason,
      "the async runtime is stopped; call start before submitting work"
    );
    assert!(
      !block_on_ran.load(Ordering::SeqCst),
      "rejected block_on must not poll its future"
    );

    let rejected_ran = Arc::new(AtomicBool::new(false));
    let rejected_ran_work = Arc::clone(&rejected_ran);
    let (rejected_retry_tx, rejected_retry_rx) = mpsc::channel();
    let rejected = napi::bindgen_prelude::AsyncRuntime::spawn_blocking(
      &SharedAsyncRuntime,
      Box::new(move || {
        rejected_ran_work.store(true, Ordering::SeqCst);
        rejected_retry_tx
          .send(())
          .expect("test receiver must still be listening");
      }),
    )
    .expect_err("the adapter must reject work while stopped");
    assert!(!rejected_ran.load(Ordering::SeqCst));
    let (rejected, error) = rejected.into_parts();
    assert_eq!(
      error.reason,
      "the async runtime is stopped; call start before submitting work"
    );

    napi::bindgen_prelude::AsyncRuntime::start(&SharedAsyncRuntime)
      .expect("the adapter runtime must restart");
    napi::bindgen_prelude::AsyncRuntime::block_on(&SharedAsyncRuntime, block_on_future.as_mut())
      .expect("the restarted adapter runtime must accept the retained future");
    assert!(block_on_ran.load(Ordering::SeqCst));

    napi::bindgen_prelude::AsyncRuntime::spawn_blocking(&SharedAsyncRuntime, rejected)
      .unwrap_or_else(|_| panic!("the restarted runtime must accept the retained napi work"));
    rejected_retry_rx
      .recv_timeout(Duration::from_secs(5))
      .expect("the restarted runtime must execute the retained napi work");
    assert!(
      rejected_ran.load(Ordering::SeqCst),
      "rejected work must be returned intact"
    );
    assert!(
      crate::async_runtime::metrics().blocking_tasks_started >= 2,
      "both accepted adapter submissions should reach the shared blocking scheduler"
    );
  }

  #[cfg(not(target_family = "wasm"))]
  #[test]
  fn install_exact_ignores_drain_linger_env_while_install_applies_it() {
    if let Some(mode) = run_cases_in_subprocesses(
      install_exact_ignores_drain_linger_env_while_install_applies_it,
      &[
        ("exact", "install mode `exact` failed"),
        ("env", "install mode `env` failed"),
      ],
      &[(crate::async_runtime::DRAIN_LINGER_ENV, "777")],
    ) {
      use std::time::Duration;

      use crate::async_runtime::{RuntimeOptions, configured_options};

      let options = RuntimeOptions {
        drain_linger: Duration::from_micros(321),
        ..RuntimeOptions::default()
      };
      if mode == "exact" {
        super::install_exact(options).expect("install_exact must configure the scheduler");
        assert_eq!(
          configured_options().drain_linger,
          Duration::from_micros(321),
          "install_exact must not consult DRAIN_LINGER_ENV"
        );
      } else {
        super::install(options).expect("install must configure the scheduler");
        assert_eq!(
          configured_options().drain_linger,
          Duration::from_micros(777),
          "install must apply DRAIN_LINGER_ENV when present"
        );
      }
    }
  }
}
