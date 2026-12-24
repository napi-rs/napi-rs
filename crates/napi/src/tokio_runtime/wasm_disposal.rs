use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(feature = "async-runtime")]
use std::sync::{Mutex, PoisonError};

#[cfg(feature = "async-runtime")]
use super::runtime_task::{invoke_cancel_callback_now, AsyncRuntimeTaskCancelCallback};
#[cfg(feature = "async-runtime")]
use crate::Error;

pub(super) const WASM_ENV_DISPOSING_ERROR: &str = "the wasm environment is being disposed: its async runtime was shut down by napi_prepare_wasm_env_cleanup and cannot accept new work";

/// Latched by the `napi_prepare_wasm_env_cleanup` export before it shuts the async runtime down,
/// and released only when a *new* environment registers this addon image.
///
/// # Why a latch is needed at all
///
/// The barrier is not the last thing that happens to the environment. It shuts the runtime down
/// while the environment is still fully alive, and the settlements it produces reject promises
/// whose handlers are ordinary JavaScript. Those handlers run before the environment is
/// destroyed — the generated loaders' drain deliberately yields real event-loop turns so the
/// threadsafe-function queue can be dispatched, and every one of those turns is a turn in which
/// arbitrary JavaScript runs.
///
/// Without a latch, an addon export called from one of those handlers walks straight back into
/// the dispatch path, where [`AsyncRuntimeRegistry::ensure_started`] finds the
/// `LifecyclePhase::Idle` the teardown left behind and starts the backend again — after its
/// `shutdown` already reported quiescence. The restarted work is not in the
/// threadsafe-function queue, so `napi_wasm_env_cleanup_pending` does not see it, the drain
/// reads zero, and `Context.destroy()` runs with that work still live: its promise is stranded,
/// which is the exact failure the barrier exists to prevent. On the built-in Tokio path the
/// same call instead reaches an `RT` slot the teardown drained and panics on it, which on wasm
/// traps the whole instance.
///
/// The Tokio compatibility helpers ([`spawn`], [`block_on`], [`spawn_blocking`]) reach [`RT`]
/// directly rather than through the dispatch path, so they need the latch too — and in a
/// combined build they need it *most*: a custom backend owns the runtime lifecycle, [`RT`]'s
/// `LazyLock` is typically never forced, so the teardown has nothing to drain and there is no
/// empty slot to panic on. A helper called after the barrier would construct a brand-new Tokio
/// runtime and run work on it, invisibly to the drain. They are refused instead; see
/// [`refuse_tokio_helper_during_wasm_env_disposal`] for why a panic is the only answer their
/// signatures can give.
///
/// # Scope
///
/// "The remainder of environment disposal" is the lifetime of this wasm instance's linear
/// memory, which is where this static lives. Rust statics are per-instance; a second
/// environment in the same process (another Worker, a re-`require` after a fresh
/// `WebAssembly.Memory`, a browser page reload) gets a fresh instance and a fresh, unlatched
/// static, so latching here can never poison an environment that legitimately follows this one.
///
/// The one case that *does* share this static is `wasm32-wasip1-threads`, whose worker threads
/// instantiate the same module over the same shared memory — but emnapi only runs module
/// registration on the main thread (`if (!napiModule.childThread)`), so a worker never releases
/// the latch mid-disposal. Registration is therefore the single event that unambiguously means
/// "a live environment needs this addon again", and it is where the latch is released.
///
/// [`AsyncRuntimeRegistry::ensure_started`]: super::registry::AsyncRuntimeRegistry::ensure_started
/// [`RT`]: super::built_in_tokio::RT
/// [`block_on`]: super::block_on
/// [`refuse_tokio_helper_during_wasm_env_disposal`]: super::built_in_tokio::refuse_tokio_helper_during_wasm_env_disposal
/// [`spawn`]: super::spawn
/// [`spawn_blocking`]: super::spawn_blocking
static WASM_ENV_DISPOSING: AtomicBool = AtomicBool::new(false);

/// Latch the runtime against restart for the remainder of this environment's disposal.
pub(crate) fn latch_wasm_env_disposal() {
  WASM_ENV_DISPOSING.store(true, Ordering::SeqCst);
}

/// Release the latch because a new environment registered this addon image. See
/// [`WASM_ENV_DISPOSING`] for why registration is the only safe release point.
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
/// running, waiting for that thread to invoke them.
///
/// Runs on: written by backend worker threads (`wasm32-wasip1-threads`), opened and drained by
/// the JavaScript thread inside `napi_prepare_wasm_env_cleanup`. `None` means closed, which is
/// every moment outside that barrier — so nothing is ever parked that the barrier will not
/// immediately replay.
///
/// # Why it exists
///
/// `AsyncRuntime::shutdown` may drop a task on one of its own worker threads (with the
/// `napi-async-runtime` crate's MultiThread flavor it routinely does, and that crate's shutdown
/// joins those workers, so the drop strictly precedes the shutdown call's return). The task's
/// `Drop` rejects its `JsDeferred` from that worker, where
/// [`crate::js_values::in_wasm_env_cleanup`] is false and the deferred's owner thread is
/// somebody else — so the rejection goes into the threadsafe-function queue, which
/// `@emnapi/core` dispatches from a macrotask two turns later. A host that calls the raw,
/// synchronous `Context.destroy()` never reaches that dispatch: `destroy()` disables JavaScript
/// calls and then runs the threadsafe function's cleanup hook, which drains the queue with a
/// null env and discards the item. The promise never settles.
///
/// Parking the callback and invoking it on the JavaScript thread while the barrier is still
/// raised turns that queued settle into a synchronous one
/// (`js_values::deferred::wasm_barrier::settles_synchronously`), which is exactly how the threadless
/// `wasm32-wasip1` artifact has always behaved.
///
/// Moving the callback across threads is sound by its own bound:
/// [`AsyncRuntimeTaskCancelCallback`] is `Send + 'static`, and so is [`Error`].
///
/// See `crates/async-runtime/README.md` ("`shutdown` joins, without a bound") for the shutdown
/// contract this relies on.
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
/// after the backend shutdown returned and while the cleanup barrier is still raised
/// (`js_values::enter_wasm_env_cleanup_barrier`) — that raised barrier is what makes each
/// replayed rejection settle its promise directly instead of queueing it again. The barrier
/// spans both phases of the split teardown, so a cancellation raised while the host was turning
/// its event loop between them is replayed here too.
///
/// Taking the `Vec` out under the lock is also the close, so a cancellation that races this
/// (a worker the backend's shutdown did not join) finds the mailbox closed and falls through to
/// the queue, which is exactly today's behaviour.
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
/// A parked entry is a callback *and* an [`Error`], and neither is inert. `Error` carries
/// `maybe_ref: Option<Arc<ErrorRef>>`, whose `Drop` calls `napi_delete_reference` on the owning
/// thread (`error/reference.rs`) — this thread — against exactly the environment that must not be touched.
/// The callback owns the task's `JsDeferred`. On native its `Drop` cleans the promise up or
/// rejects it (see `JsDeferred`); on wasm, the only target of this function, it has no `Drop`, so
/// dropping it would not settle or release anything anyway. The `mem::forget` stays load-bearing
/// for the `Error`, and for the `JsDeferred` should wasm ever get a `Drop`. So each entry is
/// `mem::forget`ed:
/// the leak is bounded by the cancellations of one abandoned teardown, it happens only on this
/// path, and it buys the guarantee that unwinding an abandoned cleanup makes no napi call.
///
/// The promises those entries would have rejected stay pending. That is the same outcome the
/// entry's own `Drop` would produce, without the napi call.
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
