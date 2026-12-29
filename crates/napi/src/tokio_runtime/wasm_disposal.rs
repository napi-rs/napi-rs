//! What keeps a wasm environment sound between `napi_prepare_wasm_env_cleanup` and
//! `Context.destroy()`: the disposal latch and the cancel mailbox.
//!
//! The loader shuts the async runtime down while the environment is still fully alive, because
//! `Context.destroy()` disables JavaScript calls first:
//!
//! 1. *Begin* (`napi_prepare_wasm_env_cleanup_begin`): open the mailbox, set the latch, raise the
//!    cleanup barrier (`js_values::enter_wasm_env_cleanup_barrier`), and start the shutdown.
//! 2. The loader turns its event loop until `napi_wasm_runtime_work_pending` reads zero.
//! 3. *Finish* (`napi_prepare_wasm_env_cleanup_finish`): join the backend, drain the mailbox, and
//!    lower the barrier. The latch stays set.
//! 4. The loader turns its event loop until `napi_wasm_env_cleanup_pending` reads zero, so that
//!    the host dispatches the threadsafe-function queue, and then calls `Context.destroy()`.
//!
//! `napi_prepare_wasm_env_cleanup` is *begin* and *finish* back to back, for a loader that cannot
//! turn its event loop in between.
//!
//! # Why a latch is needed
//!
//! The shutdown rejects promises whose handlers are ordinary JavaScript, and that JavaScript runs
//! in the event-loop turns of steps 2 and 4. Without the latch, an addon export called from it
//! would bring a runtime back up:
//!
//! - The dispatch path would restart a custom backend: [`AsyncRuntimeRegistry::ensure_started`]
//!   finds the `LifecyclePhase::Idle` the teardown left behind, after `shutdown` already reported
//!   quiescence. The new work is not in the threadsafe-function queue, so
//!   `napi_wasm_env_cleanup_pending` does not see it, and `Context.destroy()` strands its promise.
//! - On the built-in Tokio path the same call would find the [`RT`] slot the teardown drained and
//!   panic on it, which on WASI traps the whole instance.
//! - The Tokio compatibility helpers ([`spawn`], [`block_on`], [`spawn_blocking`]) reach [`RT`]
//!   directly. In a combined build a custom backend owns the lifecycle, so [`RT`]'s `LazyLock` is
//!   typically never forced and the teardown has nothing to drain: a helper would construct a
//!   brand-new Tokio runtime and run work on it, invisibly to the loader.
//!
//! With the latch set, a runtime-backed call returns a promise rejected with `Status::Cancelled`,
//! the Tokio helpers panic (see [`refuse_tokio_helper_during_wasm_env_disposal`]), a synchronous
//! export runs without a runtime context, and `start_async_runtime` and `shutdown_async_runtime`
//! are no-ops.
//!
//! # Scope of the latch
//!
//! It holds until a *new* environment registers this addon image. Rust statics live in the
//! instance's linear memory, so a second environment in the same process (another Worker, a
//! re-`require` after a fresh `WebAssembly.Memory`, a browser page reload) has its own, unset one.
//! Only the worker threads of `wasm32-wasip1-threads` share it, and emnapi runs module registration
//! on the main thread only (`if (!napiModule.childThread)`), so no worker can release the latch in
//! the middle of a disposal. Registration is the one event that unambiguously means "a live
//! environment needs this addon again".
//!
//! # Why a cancel mailbox is needed
//!
//! `AsyncRuntime::shutdown` may drop a task on one of its own worker threads. The MultiThread
//! flavor of `napi-async-runtime` routinely does, and its shutdown joins those workers, so the drop
//! happens before the shutdown returns (see "`shutdown` joins, without a bound" in
//! `crates/async-runtime/README.md`). A rejection made on a worker can only go into the
//! threadsafe-function queue, which `@emnapi/core` dispatches from a macrotask two turns later. A
//! host that calls the raw, synchronous `Context.destroy()` never gets there: `destroy()` disables
//! JavaScript calls and then runs the threadsafe function's cleanup hook, which drains the queue
//! with a null env and discards the item. The promise would never settle.
//!
//! So the worker parks the cancellation, and *finish* invokes it on the JavaScript thread while the
//! barrier is still raised. There the rejection settles its promise directly
//! (`js_values::deferred::wasm_barrier::settles_synchronously`), as on the threadless
//! `wasm32-wasip1`. Moving the callback across threads is sound: `AsyncRuntimeTaskCancelCallback`
//! and `Error` are both `Send`.
//!
//! [`AsyncRuntimeRegistry::ensure_started`]: super::registry::AsyncRuntimeRegistry::ensure_started
//! [`RT`]: super::built_in_tokio::RT
//! [`block_on`]: super::block_on
//! [`refuse_tokio_helper_during_wasm_env_disposal`]: super::built_in_tokio::refuse_tokio_helper_during_wasm_env_disposal
//! [`spawn`]: super::spawn
//! [`spawn_blocking`]: super::spawn_blocking

use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(feature = "async-runtime")]
use std::sync::{Mutex, PoisonError};

#[cfg(feature = "async-runtime")]
use super::runtime_task::{invoke_cancel_callback_now, AsyncRuntimeTaskCancelCallback};
#[cfg(feature = "async-runtime")]
use crate::Error;

pub(super) const WASM_ENV_DISPOSING_ERROR: &str = "the wasm environment is being disposed: its async runtime was shut down by napi_prepare_wasm_env_cleanup and cannot accept new work";

/// The disposal latch (see the module docs).
static WASM_ENV_DISPOSING: AtomicBool = AtomicBool::new(false);

/// Latch the runtime against restart for the remainder of this environment's disposal.
pub(crate) fn latch_wasm_env_disposal() {
  WASM_ENV_DISPOSING.store(true, Ordering::SeqCst);
}

/// Release the latch because a new environment registered this addon image, the only safe release
/// point (see the module docs).
pub(crate) fn release_wasm_env_disposal_latch() {
  WASM_ENV_DISPOSING.store(false, Ordering::SeqCst);
}

/// Whether the current environment is past its cleanup barrier. Every caller is wasm-gated: the
/// barrier is a wasm-only export, and native teardown runs after JavaScript is already disabled,
/// so there is no window for a reentrant call to restart anything and nothing on the native
/// paths changes.
#[inline]
pub(super) fn wasm_env_disposing() -> bool {
  WASM_ENV_DISPOSING.load(Ordering::SeqCst)
}

/// Cancellations raised off the JavaScript thread while the wasm environment cleanup barrier is
/// raised, waiting for that thread to invoke them (see the module docs).
///
/// Runs on: written by backend worker threads (`wasm32-wasip1-threads`), opened and drained by
/// the JavaScript thread. `None` means closed, which is every moment outside that barrier, so
/// nothing is ever parked that the barrier will not replay.
#[cfg(feature = "async-runtime")]
static WASM_CANCEL_MAILBOX: Mutex<Option<Vec<(AsyncRuntimeTaskCancelCallback, Error)>>> =
  Mutex::new(None);

/// Open the mailbox so cancellations raised off the JavaScript thread are parked instead of
/// queued.
///
/// Runs on: the JavaScript thread, from `napi_prepare_wasm_env_cleanup`, before the backend
/// shutdown that produces those cancellations.
#[cfg(feature = "async-runtime")]
pub(crate) fn open_wasm_cancel_mailbox() {
  let mut mailbox = WASM_CANCEL_MAILBOX
    .lock()
    .unwrap_or_else(PoisonError::into_inner);
  if mailbox.is_none() {
    *mailbox = Some(Vec::new());
  }
}

/// Close the mailbox and invoke everything parked in it here and now.
///
/// Runs on: the JavaScript thread, from the `finish` half of the wasm environment cleanup,
/// after the backend shutdown returned and while the cleanup barrier is still raised: that is
/// what makes each replayed rejection settle its promise directly instead of queueing it again.
/// It also replays a cancellation raised while the host turned its event loop between the phases.
///
/// Taking the `Vec` out under the lock is also the close, so a cancellation that races this
/// (a worker the backend's shutdown did not join) finds the mailbox closed and goes to the queue.
#[cfg(feature = "async-runtime")]
pub(crate) fn drain_wasm_cancel_mailbox() {
  let parked = WASM_CANCEL_MAILBOX
    .lock()
    .unwrap_or_else(PoisonError::into_inner)
    .take();
  for (on_cancel, error) in parked.into_iter().flatten() {
    invoke_cancel_callback_now(on_cancel, error);
  }
}

/// Close the mailbox and put everything parked in it beyond reach, without invoking any of it —
/// and without dropping it either.
///
/// Runs on: the JavaScript thread, from module registration, when a new environment takes over
/// an image whose two-phase cleanup was begun and never finished
/// (`bindgen_runtime::module_register::wasm_exports::unwind_abandoned_wasm_env_cleanup`). Every parked callback
/// rejects a `JsDeferred` created by the environment that went away, so replaying them the way
/// [`drain_wasm_cancel_mailbox`] does would call into an environment that may be destroyed.
///
/// # Why it leaks instead of dropping
///
/// An [`Error`] carries `maybe_ref: Option<Arc<ErrorRef>>`, whose `Drop` calls
/// `napi_delete_reference` on the owning thread (`error/reference.rs`), which is this thread,
/// against exactly the environment that must not be touched. The callback owns the task's
/// `JsDeferred`, which has no `Drop` on wasm; forgetting it too stays right should it ever get one.
/// The leak is bounded by the cancellations of one abandoned teardown. The promises those entries
/// would have rejected stay pending, as they would if the entries were dropped.
#[cfg(feature = "async-runtime")]
pub(crate) fn discard_wasm_cancel_mailbox() {
  let parked = WASM_CANCEL_MAILBOX
    .lock()
    .unwrap_or_else(PoisonError::into_inner)
    .take();
  for entry in parked.into_iter().flatten() {
    std::mem::forget(entry);
  }
}

/// Park a cancellation for the barrier thread, or hand it back to be invoked here.
///
/// Runs on: the thread that dropped the task. Returns `Err` — meaning "invoke it yourself" —
/// when the mailbox is closed (every moment outside the barrier) and when this *is* the barrier
/// thread, whose cancellations already settle synchronously.
#[cfg(feature = "async-runtime")]
pub(super) fn park_cancel_for_js_thread(
  on_cancel: AsyncRuntimeTaskCancelCallback,
  error: Error,
) -> std::result::Result<(), (AsyncRuntimeTaskCancelCallback, Error)> {
  if crate::js_values::in_wasm_env_cleanup() {
    return Err((on_cancel, error));
  }
  let mut mailbox = WASM_CANCEL_MAILBOX
    .lock()
    .unwrap_or_else(PoisonError::into_inner);
  match mailbox.as_mut() {
    Some(parked) => {
      parked.push((on_cancel, error));
      Ok(())
    }
    None => Err((on_cancel, error)),
  }
}
