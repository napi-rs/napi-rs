#[cfg(all(
  not(feature = "noop"),
  any(
    all(feature = "async-runtime", feature = "tokio_rt"),
    target_family = "wasm"
  )
))]
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(not(feature = "noop"))]
use std::sync::OnceLock;
#[cfg(all(feature = "tokio_rt", not(feature = "noop")))]
use std::sync::{LazyLock, RwLock};
#[cfg(all(feature = "async-runtime", not(feature = "noop")))]
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::{future::Future, marker::PhantomData};
#[cfg(feature = "async-runtime")]
use std::{
  panic::{catch_unwind, AssertUnwindSafe},
  pin::Pin,
  task::{Context, Poll},
};

#[cfg(feature = "tokio_rt")]
use tokio::runtime::Runtime;

use crate::{bindgen_runtime::ToNapiValue, js_values::FinalizeCallback, sys, Env, Error, Result};
#[cfg(not(feature = "noop"))]
use crate::{JsDeferred, SendableResolver, Unknown};

#[cfg(all(feature = "async-runtime", not(feature = "noop")))]
const DUPLICATE_RUNTIME_ERROR: &str =
  "register_async_runtime was called more than once for the same addon image";
#[cfg(all(feature = "async-runtime", not(feature = "noop")))]
const LATE_RUNTIME_REGISTRATION_ERROR: &str = "register_async_runtime must be called before the first Node-API environment begins activation or an earlier runtime-backed operation commits a backend choice";
#[cfg(all(
  feature = "async-runtime",
  not(feature = "tokio_rt"),
  not(feature = "noop")
))]
const MISSING_RUNTIME_BACKEND_ERROR: &str = "no AsyncRuntime backend is registered; call `register_async_runtime` from `#[module_init]` before invoking runtime-backed operations";
#[cfg(all(feature = "async-runtime", not(feature = "noop")))]
use crate::js_values::TASK_CANCELLED_ERROR;

#[cfg(all(target_family = "wasm", not(feature = "noop")))]
const WASM_ENV_DISPOSING_ERROR: &str = "the wasm environment is being disposed: its async runtime was shut down by napi_prepare_wasm_env_cleanup and cannot accept new work";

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
/// [`LifecyclePhase::Idle`] the teardown left behind and starts the backend again — after its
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
#[cfg(all(target_family = "wasm", not(feature = "noop")))]
static WASM_ENV_DISPOSING: AtomicBool = AtomicBool::new(false);

/// Latch the runtime against restart for the remainder of this environment's disposal.
#[cfg(all(target_family = "wasm", not(feature = "noop")))]
pub(crate) fn latch_wasm_env_disposal() {
  WASM_ENV_DISPOSING.store(true, Ordering::SeqCst);
}

/// Release the latch because a new environment registered this addon image. See
/// [`WASM_ENV_DISPOSING`] for why registration is the only safe release point.
#[cfg(all(target_family = "wasm", not(feature = "noop")))]
pub(crate) fn release_wasm_env_disposal_latch() {
  WASM_ENV_DISPOSING.store(false, Ordering::SeqCst);
}

/// Whether the current environment is past its cleanup barrier. Every caller is wasm-gated: the
/// barrier is a wasm-only export, and native teardown runs after JavaScript is already disabled,
/// so there is no window for a reentrant call to restart anything and nothing on the native
/// paths changes.
#[cfg(all(target_family = "wasm", not(feature = "noop")))]
#[inline]
fn wasm_env_disposing() -> bool {
  WASM_ENV_DISPOSING.load(Ordering::SeqCst)
}

/// Marker trait for the guard returned by [`AsyncRuntime::enter`].
///
/// The type-erased guard is deliberately not `Send`, so the entered runtime context cannot
/// migrate to another thread. The unit type `()` implements it as the no-op guard used by the
/// default [`AsyncRuntime::enter`] implementation.
#[cfg(feature = "async-runtime")]
pub trait AsyncRuntimeGuard {}

#[cfg(feature = "async-runtime")]
impl AsyncRuntimeGuard for () {}

/// Carrier for work an [`AsyncRuntime`] backend declined to accept.
///
/// The backend must hand the work back **untouched** together with a diagnostic [`Error`]; napi
/// then drops the recovered work through its cancellation path (settling the associated
/// JavaScript promise) instead of leaving it pending forever.
#[cfg(feature = "async-runtime")]
pub struct AsyncRuntimeRejection<T> {
  work: T,
  error: Error,
}

#[cfg(feature = "async-runtime")]
impl<T> AsyncRuntimeRejection<T> {
  /// Create a rejection from the declined work and a diagnostic error.
  pub fn new(work: T, error: Error) -> Self {
    Self { work, error }
  }

  /// The diagnostic error describing why the work was declined.
  pub fn error(&self) -> &Error {
    &self.error
  }

  /// Recover the declined work and the diagnostic error.
  pub fn into_parts(self) -> (T, Error) {
    (self.work, self.error)
  }
}

#[cfg(all(feature = "async-runtime", not(feature = "noop")))]
type AsyncRuntimeTaskCancelCallback = Box<dyn FnOnce(Error) + Send + 'static>;

/// Invoke a task's cancellation callback with panic containment.
///
/// Cancellation rejections are best-effort: during environment teardown the promise machinery
/// may already be closing, and the rejection path can then panic (a debug assertion on
/// `napi_closing` from `napi_call_threadsafe_function`). This regularly runs inside
/// [`AsyncRuntimeTask`]'s `Drop` on a backend worker thread — possibly while that thread is
/// already unwinding, where a second panic aborts the process. Contain the panic and drop the
/// rejection instead of unwinding into backend code.
#[cfg(all(feature = "async-runtime", not(feature = "noop")))]
fn invoke_cancel_callback(on_cancel: AsyncRuntimeTaskCancelCallback, error: Error) {
  // On wasm the environment cleanup barrier may want this rejection settled on the JavaScript
  // thread instead of here; see [`WASM_CANCEL_MAILBOX`]. Everywhere else — and whenever the
  // mailbox is closed — this is the unchanged direct invocation.
  #[cfg(target_family = "wasm")]
  let (on_cancel, error) = match park_cancel_for_js_thread(on_cancel, error) {
    Ok(()) => return,
    Err(returned) => returned,
  };
  invoke_cancel_callback_now(on_cancel, error);
}

/// Invoke a cancellation callback on *this* thread, with panic containment.
///
/// Runs on: whichever thread dropped the task — a backend worker in the ordinary case, the
/// JavaScript thread when [`drain_wasm_cancel_mailbox`] replays a parked cancellation.
#[cfg(all(feature = "async-runtime", not(feature = "noop")))]
fn invoke_cancel_callback_now(on_cancel: AsyncRuntimeTaskCancelCallback, error: Error) {
  if let Err(payload) = catch_unwind(AssertUnwindSafe(move || on_cancel(error))) {
    drop_contained(payload);
  }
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
/// (`js_values::deferred::settles_synchronously`), which is exactly how the threadless
/// `wasm32-wasip1` artifact has always behaved.
///
/// Moving the callback across threads is sound by its own bound:
/// [`AsyncRuntimeTaskCancelCallback`] is `Send + 'static`, and so is [`Error`].
///
/// See `crates/async-runtime/README.md` ("`shutdown` joins, without a bound") for the shutdown
/// contract this relies on.
#[cfg(all(
  target_family = "wasm",
  feature = "async-runtime",
  not(feature = "noop")
))]
static WASM_CANCEL_MAILBOX: Mutex<Option<Vec<(AsyncRuntimeTaskCancelCallback, Error)>>> =
  Mutex::new(None);

/// Open the mailbox so cancellations raised off the JavaScript thread are parked instead of
/// queued.
///
/// Runs on: the JavaScript thread, from `napi_prepare_wasm_env_cleanup`, before the backend
/// shutdown that produces those cancellations.
#[cfg(all(
  target_family = "wasm",
  feature = "async-runtime",
  not(feature = "noop")
))]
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
#[cfg(all(
  target_family = "wasm",
  feature = "async-runtime",
  not(feature = "noop")
))]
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
/// (`bindgen_runtime::module_register::unwind_abandoned_wasm_env_cleanup`). Every parked callback
/// rejects a `JsDeferred` created by the environment that went away, so replaying them the way
/// [`drain_wasm_cancel_mailbox`] does would call into an environment that may be destroyed.
///
/// # Why it leaks instead of dropping
///
/// A parked entry is a callback *and* an [`Error`], and neither is inert. `Error` carries
/// `maybe_ref: Option<Arc<ErrorRef>>`, whose `Drop` calls `napi_delete_reference` on the owning
/// thread (`error.rs`) — this thread — against exactly the environment that must not be touched.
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
#[cfg(all(
  target_family = "wasm",
  feature = "async-runtime",
  not(feature = "noop")
))]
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
#[cfg(all(
  target_family = "wasm",
  feature = "async-runtime",
  not(feature = "noop")
))]
fn park_cancel_for_js_thread(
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

/// An opaque unit of work napi submits to a custom [`AsyncRuntime`] backend.
///
/// There is no public constructor: tasks are built only inside napi (wrapping the future behind
/// a generated `#[napi] async fn`, [`crate::Env::spawn_future`], and friends together with the
/// promise-settling machinery).
///
/// Behavioral contract for backends:
/// - it is `Future<Output = ()> + Send + 'static`; poll it to completion,
/// - or drop it: dropping a task before completion fires its cancellation callback exactly once,
///   rejecting the associated JavaScript promise instead of leaving it pending,
/// - or hand it back untouched in an [`AsyncRuntimeRejection`] when declining the submission.
///
/// Dropping a task destroys its captured promise/resolver state on the dropping thread —
/// exactly as the built-in Tokio path does for `Err`-completing futures and for futures dropped
/// at shutdown, so the hazard is not specific to custom backends. The built-in Tokio path rejects
/// the promise of a task dropped at shutdown too, with the same message and code (on native; see
/// `JsDeferred`).
///
/// A cancelled task (dropped, declined, or panicked in `poll`) drops its future before the
/// cancellation callback runs. The callback rejects the promise, and for a generated `async fn`
/// the JavaScript thread then releases the `&self`/`&T` alias guards and deletes the roots of
/// those arguments; the future holds those references, so it must be gone first. A panic from
/// the future's `Drop` is contained and the callback still runs.
///
/// The first poll commits ownership and may run user code immediately. napi wraps every poll in
/// `catch_unwind` on unwind-enabled builds, so a panicking future settles its promise as rejected
/// instead of tearing down the backend's worker; do not add another panic-containment layer.
#[cfg(all(feature = "async-runtime", not(feature = "noop")))]
pub struct AsyncRuntimeTask {
  /// `None` only after a cancellation, which also took `on_cancel`.
  fut: Option<Pin<Box<dyn Future<Output = ()> + Send + 'static>>>,
  on_cancel: Option<AsyncRuntimeTaskCancelCallback>,
}

#[cfg(all(feature = "async-runtime", not(feature = "noop")))]
impl AsyncRuntimeTask {
  fn new(
    fut: Pin<Box<dyn Future<Output = ()> + Send + 'static>>,
    on_cancel: AsyncRuntimeTaskCancelCallback,
  ) -> Self {
    Self {
      fut: Some(fut),
      on_cancel: Some(on_cancel),
    }
  }

  /// Settle the task's promise with the given diagnostic (used when a backend declines the
  /// submission), consuming the task without running its future. The regular cancellation
  /// callback is disarmed, so the subsequent drop is a no-op.
  fn reject_with(mut self, error: Error) {
    if let Some(on_cancel) = self.on_cancel.take() {
      self.cancel_after_dropping_future(on_cancel, error);
    }
  }

  /// Drop the future, then invoke `on_cancel` (see the type docs for why in this order).
  ///
  /// The future's `Drop` is user code. A panic from it is caught and its payload disposed of
  /// with [`drop_contained`], like a panic from the callback itself: an unwind here would skip
  /// the callback and leave the promise pending, and this often runs inside `Drop`, where a
  /// second unwind aborts.
  fn cancel_after_dropping_future(
    &mut self,
    on_cancel: AsyncRuntimeTaskCancelCallback,
    error: Error,
  ) {
    if let Some(fut) = self.fut.take() {
      if let Err(payload) = catch_unwind(AssertUnwindSafe(move || drop(fut))) {
        drop_contained(payload);
      }
    }
    invoke_cancel_callback(on_cancel, error);
  }
}

#[cfg(all(feature = "async-runtime", not(feature = "noop")))]
impl Future for AsyncRuntimeTask {
  type Output = ();

  fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
    // A backend's worker polls a future another thread built and may hold a stale memory size.
    crate::on_thread_handoff();
    let this = self.get_mut();
    if this.on_cancel.is_none() {
      // Already completed, panicked, or rejected — never touch the inner future again.
      return Poll::Ready(());
    }
    let Some(fut) = this.fut.as_mut() else {
      return Poll::Ready(());
    };
    match catch_unwind(AssertUnwindSafe(|| fut.as_mut().poll(cx))) {
      Ok(Poll::Pending) => Poll::Pending,
      Ok(Poll::Ready(())) => {
        // Completed: disarm the cancellation callback without invoking it.
        this.on_cancel = None;
        Poll::Ready(())
      }
      Err(panic_payload) => {
        // A panicking future settles its promise as rejected rather than aborting the
        // backend's worker thread. Exactly-once is guaranteed by taking the callback.
        if let Some(on_cancel) = this.on_cancel.take() {
          this.cancel_after_dropping_future(on_cancel, async_task_panic_error(panic_payload));
        }
        Poll::Ready(())
      }
    }
  }
}

#[cfg(all(feature = "async-runtime", not(feature = "noop")))]
impl Drop for AsyncRuntimeTask {
  fn drop(&mut self) {
    // Dropping an accepted task before completion (backend shutdown, queue teardown, …)
    // cancels it: the callback fires exactly once and rejects the associated promise.
    if let Some(on_cancel) = self.on_cancel.take() {
      self.cancel_after_dropping_future(
        on_cancel,
        Error::new(crate::Status::GenericFailure, TASK_CANCELLED_ERROR),
      );
    }
  }
}

/// `noop` builds still need the type so the [`AsyncRuntime`] trait compiles; it is inert.
#[cfg(all(feature = "async-runtime", feature = "noop"))]
pub struct AsyncRuntimeTask {
  _private: (),
}

#[cfg(all(feature = "async-runtime", feature = "noop"))]
impl Future for AsyncRuntimeTask {
  type Output = ();

  fn poll(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Self::Output> {
    Poll::Ready(())
  }
}

#[cfg(all(feature = "async-runtime", not(feature = "noop")))]
fn async_task_panic_error(panic_payload: Box<dyn std::any::Any + Send>) -> Error {
  let reason = if let Some(reason) = panic_payload.downcast_ref::<&str>() {
    (*reason).to_string()
  } else if let Some(reason) = panic_payload.downcast_ref::<String>() {
    reason.clone()
  } else {
    "Panic in async function".to_owned()
  };
  // This runs outside poll's `catch_unwind`; a payload whose own `Drop` panics must not
  // unwind into the backend executor.
  drop_contained(panic_payload);
  Error::new(crate::Status::GenericFailure, reason)
}

/// Service-provider interface for plugging a custom async runtime into NAPI-RS.
///
/// The `async-runtime` feature exposes this SPI without by itself imposing a module-load
/// requirement. Implement this trait to back napi with your own scheduler (for example, a
/// single-threaded or WASI-friendly runtime) and register exactly one instance from
/// `#[module_init]`. A pure `async-runtime` addon with no registration can still load and expose
/// synchronous APIs; runtime-backed operations reject with a missing-backend error.
///
/// If no custom backend has been registered, the registration window closes when napi begins
/// activating the first Node-API environment, or earlier when a runtime-backed operation commits
/// a backend choice. In a combined `async-runtime` + `tokio_rt` build, that choice defaults
/// generated `#[napi]` futures to the built-in Tokio runtime. The established free `spawn`,
/// `spawn_blocking`, `block_on`, and `within_runtime_if_available` names remain Tokio
/// compatibility APIs whenever `tokio_rt` is enabled, so Cargo feature unification cannot
/// silently change their signatures or routing; generated `#[napi] async fn` futures follow the
/// *selection* (the custom backend if one was registered before the window closed, otherwise
/// Tokio). Selecting and starting a custom backend does not construct Tokio; the first Tokio
/// compatibility helper call constructs it lazily. In a pure `async-runtime` build there is no
/// Tokio at all, and a missing-backend error before any environment is activated leaves the
/// selection undecided and does not prevent later registration.
///
/// Under the `noop` feature this SPI cannot be installed: [`try_register_async_runtime`] safely
/// retires the supplied backend and reports [`crate::Status::InvalidArg`], while the infallible
/// [`register_async_runtime`] wrapper retires it and preserves its no-op result.
///
/// The implementation is stored once per linked addon image and shared across its threads, hence
/// the `Send + Sync + 'static` bound. The backend's [`Drop`] implementation is not guaranteed to
/// run; [`shutdown`](AsyncRuntime::shutdown) is the sole resource-release and quiescence hook.
/// Keep a newly constructed backend dormant, create active resources in
/// [`start`](AsyncRuntime::start), and release them in `shutdown`. See
/// [`register_async_runtime`] for duplicate registration behavior.
///
/// Panic containment described by this API requires a `panic = "unwind"` build. With
/// `panic = "abort"`, including Rust's currently shipped `wasm32-wasip1` and
/// `wasm32-wasip1-threads` targets, `catch_unwind` cannot intercept a panic: generated async
/// functions may trap or abort before their JavaScript promise is settled.
///
/// # Safety
///
/// Node may unload an addon's native image immediately after its last environment cleanup
/// returns. Implementations must ensure that, after [`shutdown`](AsyncRuntime::shutdown) returns,
/// no backend-owned thread, task, closure, destructor, cancellation callback, or future Node-API
/// callback can execute code or access data from that image. This includes externally retained
/// [`Waker`](std::task::Waker) or [`RawWaker`](std::task::RawWaker) clones and any other
/// task-owned callback, function pointer, or vtable reference whose later wake, clone, or drop
/// path could enter addon code. This requirement applies to both `Ok` and `Err` returns. A
/// backend that cannot prove those references inert must keep the native image loaded itself or
/// terminate the process rather than return.
#[cfg(feature = "async-runtime")]
pub unsafe trait AsyncRuntime: Send + Sync + 'static {
  /// Submit a task to run to completion in the background.
  ///
  /// Return `Ok(())` only after taking ownership of the task. Return
  /// `Err(AsyncRuntimeRejection::new(task, error))` when the runtime is stopped, saturated, or
  /// otherwise unable to accept it. The error is surfaced through the generated promise
  /// rejection. Dropping an accepted task invokes its cancellation callback, so shutdown
  /// implementations may cancel queued work by dropping it without leaving JavaScript promises
  /// pending forever; cleanup-driven cancellation rejections are best-effort and are dropped
  /// when the promise machinery is already closing. Never forget an accepted task: retain it
  /// until completion or drop it on cancellation.
  ///
  /// Submissions can arrive before the first [`start`](AsyncRuntime::start) of an environment
  /// cycle completes, or after a `start` that failed: module-init and module-export hooks may
  /// invoke runtime-backed APIs during first-env registration (napi runs the
  /// start-with-rollback sequence before its first dispatch, but a `start` failure does not
  /// gate dispatch). A dormant or not-ready backend must decline such work with an
  /// [`AsyncRuntimeRejection`] or accept it and defer execution.
  ///
  /// A backend may poll the task synchronously before this hook returns. The first poll commits
  /// ownership and may run user work immediately; after that point returning the task in an
  /// [`AsyncRuntimeRejection`] or panicking cannot roll back effects that already occurred. On
  /// unwind-enabled builds, napi already catches task panics. Poll the task directly and do not
  /// bypass its `Drop` implementation.
  fn spawn(
    &self,
    task: AsyncRuntimeTask,
  ) -> std::result::Result<(), AsyncRuntimeRejection<AsyncRuntimeTask>>;

  /// Block the current thread, fully driving the pinned future to completion before
  /// returning.
  ///
  /// Return a backend-specific error if the drive cannot be started or completed. Run the future
  /// to completion rather than returning on the first pending poll. The borrowed future must not
  /// be retained, moved to another thread, or accessed after this method returns. On either `Ok`
  /// or `Err`, the backend must stop accessing the borrowed future before returning.
  fn block_on(&self, future: Pin<&mut dyn Future<Output = ()>>) -> Result<()>;

  /// Enter the runtime context and return a guard that establishes it for the calling
  /// thread.
  ///
  /// In pure `async-runtime` builds `within_runtime_if_available` delegates here; combined
  /// `tokio_rt` builds retain its established Tokio routing. napi also calls it on native, combined
  /// `tokio_rt` builds included, when an env teardown drops a pending `#[napi] async fn` task
  /// that this backend owns: on that env's JavaScript thread, possibly after
  /// [`shutdown`](AsyncRuntime::shutdown). An error or a panic there is contained, and the task's
  /// future is then dropped without the context. The returned guard MUST keep the
  /// runtime context active for the whole duration of the closure and tear it down on drop.
  /// Return a backend-specific error if the context cannot be entered. The default
  /// implementation returns a no-op guard, which is correct for backends that do not need an
  /// ambient context.
  fn enter(&self) -> Result<Box<dyn AsyncRuntimeGuard + '_>> {
    Ok(Box::new(()))
  }

  /// Start (or restart) the runtime.
  ///
  /// napi calls this when the first live Node environment for the addon starts, or earlier
  /// when a module-init or module-export hook triggers the first runtime-backed dispatch of
  /// the cycle. Worker isolates and Electron renderer reloads can take the live environment
  /// count from zero to one repeatedly, so this may run more than once over the backend's
  /// lifetime. Implement it idempotently. Return success only after the backend can accept tasks. Do not
  /// call napi's runtime registration or lifecycle functions recursively from this hook. If this
  /// returns an error, or panics on an unwind-enabled build, napi calls
  /// [`shutdown`](AsyncRuntime::shutdown) to roll back resources created by the partial start.
  /// With `panic = "abort"`, a panic traps or aborts before rollback can run. The default is a
  /// no-op.
  fn start(&self) -> Result<()> {
    Ok(())
  }

  /// Shut the runtime down.
  ///
  /// napi installs its environment-cleanup ownership once per addon image — on the **first**
  /// Node environment that loads the addon — and calls this hook when that accounting observes
  /// the last live environment exit. In processes with additional environments (for example
  /// `worker_threads`) or with environment re-creation, the automatic call is therefore not
  /// guaranteed to fire; embedders can call `shutdown_async_runtime` explicitly, including
  /// while environments remain live. Stop accepting work before returning
  /// and drop queued [`AsyncRuntimeTask`] values and queued
  /// [`spawn_blocking`](AsyncRuntime::spawn_blocking) closures so their promises are cancelled.
  /// Those cancellation-driven promise rejections are best-effort: when the promise machinery
  /// is already closing during environment teardown, napi drops the rejection.
  /// Return `Ok(())` only after backend-owned worker threads, running tasks, and running
  /// blocking closures have fully quiesced: Node may unload a worker's addon image as soon as
  /// its environment cleanup returns. Do not wait for JavaScript callbacks triggered by
  /// cancellation, and do not call napi's runtime registration or lifecycle functions
  /// recursively from this hook. The hook must be idempotent and tolerate being called before
  /// `start`, after a partial failed `start`, and repeatedly without an intervening `start`. If
  /// this returns an error, the same quiescence guarantee still applies.
  fn shutdown(&self) -> Result<()>;

  /// Optional hook: phase 1 of a two-phase [`shutdown`](AsyncRuntime::shutdown).
  ///
  /// **Never wait here.** Publish the stop, close admission, cancel and drop everything that is
  /// merely queued, wake whatever is parked — and return. `Ok(true)` reports that the announced
  /// stop still owes a wait: backend work that is still live, or a rejected submission whose
  /// destructor is still running on another thread. The host should then let its event loop turn
  /// and poll [`shutdown_work_pending`](AsyncRuntime::shutdown_work_pending) before calling
  /// [`finish_shutdown`](AsyncRuntime::finish_shutdown); `Ok(false)` reports that
  /// `finish_shutdown` has nothing to wait for.
  ///
  /// # The contract across the two phases
  ///
  /// Between the phases the host may run arbitrary event-loop turns — that is the entire point:
  /// on the threaded WASI artifact the shutdown is entered from the JavaScript thread, which is
  /// also the only thread that can give a running blocking closure the JavaScript turn it is
  /// waiting for, so a single-call `shutdown` there waits for work that can never finish. The
  /// backend must therefore keep rejecting submissions for the whole window, and must tolerate
  /// its own cancellation callbacks running JavaScript in it. napi does not call
  /// [`start`](AsyncRuntime::start) between the phases and a backend need not support it.
  ///
  /// Only `finish_shutdown` joins, so only it may block; the quiescence guarantee
  /// [`shutdown`](AsyncRuntime::shutdown) documents is owed by `finish_shutdown`, not by this
  /// hook. A second `begin_shutdown` before the matching `finish_shutdown` must neither start a
  /// second shutdown nor wait — re-reporting `shutdown_work_pending` is the expected answer.
  ///
  /// # Not splitting is a valid implementation
  ///
  /// The default performs the whole of [`shutdown`](AsyncRuntime::shutdown) here and reports no
  /// pending work, which makes `finish_shutdown` a no-op — so a backend that does not opt in
  /// behaves exactly as it does today: the host's `begin` blocks for the full teardown and its
  /// `finish` returns immediately.
  fn begin_shutdown(&self) -> Result<bool> {
    self.shutdown().map(|()| false)
  }

  /// Optional hook: non-blocking poll for the window between
  /// [`begin_shutdown`](AsyncRuntime::begin_shutdown) and
  /// [`finish_shutdown`](AsyncRuntime::finish_shutdown).
  ///
  /// `true` means the announced stop still owes a wait: backend work, or a rejected submission
  /// whose destructor is still running on another thread. `false` means `finish_shutdown` will
  /// not wait. Must never block and must be safe to call at any time, including with no shutdown
  /// outstanding. The default answers `false`, which is correct for a backend whose
  /// `begin_shutdown` already finished the teardown.
  ///
  /// Never blocking includes locks: when a lock the answer is read under is held by another
  /// thread, answer `true` instead of waiting for it, and the host simply polls again. On
  /// `wasm32-wasip1-threads` a thread that traps while holding a lock unwinds nothing, so that
  /// lock never comes back, and a poll waiting for it would park the JavaScript thread for good.
  fn shutdown_work_pending(&self) -> bool {
    false
  }

  /// Optional hook: phase 2 of a two-phase [`shutdown`](AsyncRuntime::shutdown).
  ///
  /// Wait for the work [`begin_shutdown`](AsyncRuntime::begin_shutdown) reported, join
  /// backend-owned threads, release resources. This is the call that owes the quiescence
  /// guarantee in [`shutdown`](AsyncRuntime::shutdown): return `Ok(())` only once every
  /// backend-owned thread, task and blocking closure has quiesced, and deliver that guarantee
  /// even when returning an error. napi calls it exactly once per `begin_shutdown`, on the same
  /// thread. The default is a no-op, because the default `begin_shutdown` already did all of it.
  fn finish_shutdown(&self) -> Result<()> {
    Ok(())
  }

  /// Optional hook: run `work` on the backend's blocking-capable lane.
  ///
  /// Return `Ok(())` once the work is accepted; the backend should run the closure exactly once
  /// on a thread where blocking is acceptable. Dropping accepted work, for example while
  /// shutting down, safely cancels the caller's pending operation. Return
  /// `Err(AsyncRuntimeRejection::new(work, error))` to decline; napi surfaces that diagnostic
  /// and does not create an unbounded fallback thread. Never forget accepted work: run it
  /// exactly once or drop it during cancellation. The default implementation declines with
  /// [`crate::Status::GenericFailure`].
  ///
  /// The backend may invoke the closure synchronously before this hook returns. Invocation
  /// commits ownership, so a later hook panic cannot replace the closure's result.
  fn spawn_blocking(
    &self,
    work: Box<dyn FnOnce() + Send + 'static>,
  ) -> std::result::Result<(), AsyncRuntimeRejection<Box<dyn FnOnce() + Send + 'static>>> {
    Err(AsyncRuntimeRejection::new(
      work,
      Error::new(
        crate::Status::GenericFailure,
        "The AsyncRuntime backend does not support blocking work",
      ),
    ))
  }
}

/// Process-global (per addon image) registry holding the custom [`AsyncRuntime`] selection.
#[cfg(all(feature = "async-runtime", not(feature = "noop")))]
struct AsyncRuntimeRegistry {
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
#[cfg(all(feature = "async-runtime", not(feature = "noop")))]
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

#[cfg(all(feature = "async-runtime", not(feature = "noop")))]
struct RegistryState {
  /// Once `true`, the registration window is closed: either an environment began activation or
  /// a runtime-backed operation committed a backend choice.
  selection_frozen: bool,
  /// Where the selected custom backend stands in the current zero-to-live environment cycle.
  /// [`AsyncRuntimeRegistry::deactivate`] resets it to [`LifecyclePhase::Idle`], so restart
  /// cycles start the backend again.
  phase: LifecyclePhase,
}

#[cfg(all(feature = "async-runtime", not(feature = "noop")))]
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

  fn deferred_registration_error(&self) -> Option<&'static str> {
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
  fn commit_selection(&self, fallback_commits: bool) -> Option<&dyn AsyncRuntime> {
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
  /// can never stop (see [`WASM_ENV_DISPOSING`]). The dispatch then proceeds against the
  /// stopped backend, exactly like a dispatch that races a teardown.
  fn ensure_started(&self, backend: &dyn AsyncRuntime) {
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
  fn activate(&self) -> bool {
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
  fn deactivate(&self) -> bool {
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

#[cfg(all(
  target_family = "wasm",
  feature = "async-runtime",
  not(feature = "noop")
))]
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
  /// [`WASM_ENV_DISPOSING`].
  ///
  /// Whether a phase 1 is outstanding is tracked by the caller (the cleanup exports in
  /// `bindgen_runtime::module_register`), which is the one latch for it; this function does not
  /// second-guess it.
  fn begin_deactivate(&self) -> Option<bool> {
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
  fn deactivate_work_pending(&self) -> bool {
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
  fn finish_deactivate(&self) -> bool {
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

/// Dispose of a value recovered from a backend hook — a caught panic payload or a returned
/// [`Error`] — without letting a panicking `Drop` escape containment. A panic payload is
/// arbitrary user data, and an [`Error`] can own a JS reference whose release asserts; if the
/// drop panics, the second payload is leaked (`mem::forget`) rather than allowed to unwind out
/// of the lifecycle and dispatch paths that promised containment.
#[cfg(feature = "async-runtime")]
fn drop_contained<T>(value: T) {
  if let Err(second_payload) = catch_unwind(AssertUnwindSafe(move || drop(value))) {
    // Leak rather than unwind again: an unwind here would escape into extern "C" frames or
    // dodge a mandated abort.
    std::mem::forget(second_payload);
  }
}

/// Wraps a backend-provided [`AsyncRuntimeGuard`] so its `Drop` is disposed through
/// [`drop_contained`]. A panicking guard teardown — including one that fires while `f()` is
/// already unwinding, which would otherwise double-panic and abort — is contained instead of
/// crossing the sync `extern "C"` trampoline. Used on the pure `async-runtime` sync path, and by
/// the env teardown cancel of a task spawned on the custom backend (see
/// [`enter_backend_for_teardown`]), on native, in combined `tokio_rt` builds too.
#[cfg(all(
  feature = "async-runtime",
  not(feature = "noop"),
  any(not(feature = "tokio_rt"), not(target_family = "wasm"))
))]
struct ContainedGuard<'a>(Option<Box<dyn AsyncRuntimeGuard + 'a>>);

#[cfg(all(
  feature = "async-runtime",
  not(feature = "noop"),
  any(not(feature = "tokio_rt"), not(target_family = "wasm"))
))]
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
#[cfg(all(feature = "async-runtime", not(feature = "noop")))]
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

#[cfg(all(feature = "async-runtime", not(feature = "noop")))]
static ASYNC_RUNTIME_REGISTRY: AsyncRuntimeRegistry = AsyncRuntimeRegistry::new();

/// Retire a backend that was rejected (duplicate/late registration or `noop` build): the unsafe
/// [`AsyncRuntime`] contract does not permit assuming that `Drop` quiesces backend work, so
/// [`AsyncRuntime::shutdown`] runs first. If shutdown or the destructor panics the process
/// aborts, because a half-torn-down backend cannot be proven quiescent.
#[cfg(feature = "async-runtime")]
fn retire_rejected_async_runtime(runtime: Box<dyn AsyncRuntime>) {
  match catch_unwind(AssertUnwindSafe(|| runtime.shutdown())) {
    Ok(shutdown_result) => drop_contained(shutdown_result),
    Err(payload) => {
      // Nothing may drop before the mandated abort: a panicking payload `Drop` would unwind
      // first and could dodge it under a caller's `catch_unwind`. Leak both the payload and
      // the half-torn-down backend.
      std::mem::forget(payload);
      std::mem::forget(runtime);
      std::process::abort();
    }
  }
  if let Err(payload) = catch_unwind(AssertUnwindSafe(move || drop(runtime))) {
    std::mem::forget(payload);
    std::process::abort();
  }
}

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
#[cfg(all(feature = "async-runtime", not(feature = "noop")))]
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
#[cfg(all(feature = "async-runtime", not(feature = "noop")))]
pub fn try_register_async_runtime<R: AsyncRuntime>(runtime: R) -> Result<()> {
  match ASYNC_RUNTIME_REGISTRY.try_register(Box::new(runtime)) {
    Ok(()) => Ok(()),
    Err((reason, rejected)) => {
      retire_rejected_async_runtime(rejected);
      Err(Error::new(crate::Status::GenericFailure, reason))
    }
  }
}

/// `noop` builds cannot install an async runtime backend; the supplied backend is retired
/// (shut down, then dropped) and the error is swallowed to preserve the no-op result.
#[cfg(all(feature = "async-runtime", feature = "noop"))]
pub fn register_async_runtime<R: AsyncRuntime>(runtime: R) {
  retire_rejected_async_runtime(Box::new(runtime));
}

/// `noop` builds cannot install an async runtime backend; the supplied backend is retired
/// (shut down, then dropped) and [`crate::Status::InvalidArg`] is reported.
#[cfg(all(feature = "async-runtime", feature = "noop"))]
pub fn try_register_async_runtime<R: AsyncRuntime>(runtime: R) -> Result<()> {
  retire_rejected_async_runtime(Box::new(runtime));
  Err(Error::new(
    crate::Status::InvalidArg,
    "The `noop` feature is enabled; no AsyncRuntime backend can be registered",
  ))
}

#[cfg(all(feature = "tokio_rt", not(feature = "noop")))]
#[cfg_attr(napi_emscripten_hosted_tokio, allow(dead_code))]
fn create_runtime() -> Runtime {
  // `RT` is process-global and environment teardown joins its worker threads
  // only for a bounded time (see `shutdown_tokio_runtime`), so a worker that is
  // still busy outlives the teardown and its task wakers keep vtable pointers
  // into this addon's image after Node may have unloaded it. Pin the image first.
  #[cfg(not(target_family = "wasm"))]
  crate::bindgen_runtime::retain_current_module_for_unload_safety();

  // Check if we're supposed to use a user-defined runtime
  if IS_USER_DEFINED_RT.get().copied().unwrap_or(false) {
    // Try to take the user-defined runtime if it's still available
    if let Some(user_defined_rt) = USER_DEFINED_RT
      .get()
      .and_then(|rt| rt.write().ok().and_then(|mut rt| rt.take()))
    {
      return user_defined_rt;
    }
    // If the user-defined runtime was already taken, fall back to creating a default runtime
    // This handles the case where the runtime was shutdown and needs to be restarted
  }

  #[cfg(any(
    all(target_family = "wasm", not(target_os = "emscripten"), tokio_unstable),
    not(target_family = "wasm")
  ))]
  {
    let mut builder = tokio::runtime::Builder::new_multi_thread();
    builder.enable_all();
    // A Tokio worker polls tasks other threads spawned or woke and may hold a stale memory size.
    #[cfg(all(tokio_unstable, napi_wasi_threads, not(napi_wasi_no_heap_sync)))]
    builder.on_before_task_poll(|_| crate::on_thread_handoff());
    builder.build().expect("Create tokio runtime failed")
  }
  #[cfg(any(
    all(target_family = "wasm", not(tokio_unstable)),
    target_os = "emscripten"
  ))]
  {
    tokio::runtime::Builder::new_current_thread()
      .enable_all()
      .build()
      .expect("Create tokio runtime failed")
  }
}

/// Hosted Tokio `LocalEventLoop` integration for single-threaded
/// `wasm32-unknown-emscripten` builds compiled with
/// `--cfg=tokio_unstable --cfg=napi_unstable_emscripten_tokio`.
///
/// Experimental: needs `Builder::build_local_event_loop` from
/// tokio-rs/tokio#8479, which is merged but not released yet.
///
/// The adapter attaches Tokio's host-driven `LocalEventLoop` directly to
/// Emscripten's JavaScript host loop (`emscripten_epoll_listener_add`,
/// `emscripten_set_timeout`, and `emscripten_set_immediate`), so Tokio
/// tasks, timers, and `tokio::net` I/O make progress on Node.js, browsers,
/// and serverless runtimes without worker threads or JSPI. Ticks only run from
/// host callbacks, never on the caller's stack, so a spawned task never runs
/// before `spawn` returns. Shutting down or dropping a loop from inside a tick
/// finishes once the tick returns.
#[cfg(all(
  feature = "tokio_rt",
  not(feature = "noop"),
  napi_emscripten_hosted_tokio
))]
mod emscripten_hosted_tokio {
  use std::cell::{Cell, RefCell};
  use std::ffi::c_void;
  use std::future::Future;
  use std::io;
  use std::os::fd::RawFd;
  use std::rc::{Rc, Weak};
  use std::sync::atomic::{AtomicPtr, Ordering::Relaxed};
  use std::sync::Arc;
  use std::time::{Duration, Instant};

  use tokio::runtime::event_loop::LocalEventLoop;
  use tokio::runtime::{Builder, Handle, Id};
  use tokio::task::JoinHandle;

  type Callback = extern "C" fn(*mut c_void);
  type EpollCallback = extern "C" fn(i32, *mut c_void);

  extern "C" {
    fn emscripten_set_timeout(cb: Callback, msecs: f64, user_data: *mut c_void) -> i32;
    fn emscripten_clear_timeout(id: i32);
    fn emscripten_set_immediate(cb: Callback, user_data: *mut c_void) -> i32;
    fn emscripten_clear_immediate(id: i32);
    fn emscripten_epoll_listener_add(epfd: i32, cb: EpollCallback, user_data: *mut c_void) -> i32;
    fn emscripten_epoll_listener_remove(
      epfd: i32,
      cb: EpollCallback,
      user_data: *mut c_void,
    ) -> i32;
  }

  /// Tasks polled per tick: matches Tokio's default `event_interval`.
  const BATCH: usize = 61;

  /// JS `setTimeout` clamps delays above 32-bit signed milliseconds; cap here
  /// and let the early wakeup re-arm the remainder.
  const MAX_TIMEOUT_MS: f64 = i32::MAX as f64;

  /// Avoid churning host timers when the wheel deadline has not meaningfully moved.
  const DEADLINE_SLACK: Duration = Duration::from_micros(500);

  thread_local! {
    /// This thread's lazily-created ambient hosted event loop.
    static AMBIENT: RefCell<Option<EmscriptenEventLoop>> = const { RefCell::new(None) };
    /// Live loops indexed by Tokio runtime [`Id`] so [`EmscriptenEventLoop::current`]
    /// resolves back to the calling task's own loop. Dead entries are pruned on insert.
    static LOOPS: RefCell<Vec<(Id, Weak<Host>)>> = const { RefCell::new(Vec::new()) };
    /// Active ticks on this thread.
    static DRIVING: Cell<usize> = const { Cell::new(0) };
    /// Loops whose host callback fired during another tick; they tick once it
    /// ends. Emscripten delivers host callbacks from a microtask or an
    /// immediate, so this needs a tick that yields to the JavaScript event loop.
    static DEFERRED: RefCell<Vec<Weak<Host>>> = const { RefCell::new(Vec::new()) };
  }

  struct Driving;

  impl Driving {
    fn enter() -> Self {
      DRIVING.set(DRIVING.get() + 1);
      Self
    }

    fn any() -> bool {
      DRIVING.get() > 0
    }
  }

  impl Drop for Driving {
    fn drop(&mut self) {
      DRIVING.set(DRIVING.get() - 1);
      resume_deferred();
    }
  }

  fn resume_deferred() {
    if Driving::any() || DEFERRED.with(|deferred| deferred.borrow().is_empty()) {
      return;
    }
    for host in DEFERRED.take() {
      if let Some(host) = host.upgrade() {
        let _ = host.listen(true);
        host.schedule();
      }
    }
  }

  /// The `Host` that Tokio's `on_work_available` schedules a tick on, or null
  /// once it shuts down. Set only when there is no I/O driver: with one, Tokio
  /// makes the epoll descriptor readable instead.
  #[derive(Default)]
  struct Wake(AtomicPtr<Host>);

  impl Wake {
    fn work_available(&self) {
      let host = self.0.load(Relaxed);
      if !host.is_null() {
        // SAFETY: set in `Host::attach` to the `Host` inside its `Rc` and cleared
        // in `Host::shutdown`, which its `Drop` runs. Single-threaded Emscripten
        // ensures this runs on the loop's thread.
        unsafe { &*host }.schedule();
      }
    }
  }

  struct Host {
    this: Weak<Host>,
    id: Id,
    handle: Handle,
    rt: RefCell<Option<LocalEventLoop>>,
    epfd: Option<RawFd>,
    listening: Cell<bool>,
    closed: Cell<bool>,
    deadline: Cell<Option<(i32, Instant)>>,
    immediate: Cell<Option<i32>>,
    wake: Arc<Wake>,
  }

  impl Host {
    fn attach(builder: &mut Builder) -> io::Result<Rc<Self>> {
      let wake = Arc::new(Wake::default());
      let rt = builder
        .on_work_available({
          let wake = wake.clone();
          move || wake.work_available()
        })
        .build_local_event_loop(Default::default())?;
      let handle = rt.handle().clone();
      let id = handle.id();
      let epfd = rt.event_fd();
      let host = Rc::new_cyclic(|this| Self {
        this: this.clone(),
        id,
        handle,
        rt: RefCell::new(Some(rt)),
        epfd,
        listening: Cell::new(false),
        closed: Cell::new(false),
        deadline: Cell::new(None),
        immediate: Cell::new(None),
        wake,
      });
      if epfd.is_none() {
        host.wake.0.store(Rc::as_ptr(&host).cast_mut(), Relaxed);
      }
      host.listen(true)?;
      Ok(host)
    }

    fn turn(&self) {
      let _driving = Driving::enter();
      if self.closed.get() {
        return;
      }
      if let Ok(mut slot) = self.rt.try_borrow_mut() {
        if let Some(rt) = slot.as_mut() {
          rt.tick(BATCH);
          if self.closed.get() {
            let rt = slot.take();
            drop(slot);
            if let Some(rt) = rt {
              rt.shutdown_background();
            }
          } else {
            self.after_turn(rt);
          }
        }
      }
    }

    fn shutdown(&self) {
      self.closed.set(true);
      self.disarm();
      if let Some(id) = self.immediate.take() {
        // SAFETY: pending immediate id created by `schedule()`.
        unsafe { emscripten_clear_immediate(id) };
      }
      let _ = self.listen(false);
      self.wake.0.store(std::ptr::null_mut(), Relaxed);
      // If `turn()` currently holds `self.rt`, it observes `self.closed` as
      // soon as `rt.tick(BATCH)` returns and runs `shutdown_background()` then.
      if let Ok(mut slot) = self.rt.try_borrow_mut() {
        if let Some(rt) = slot.take() {
          drop(slot);
          rt.shutdown_background();
        }
      }
    }

    fn after_turn(&self, rt: &LocalEventLoop) {
      match rt.next_sleep() {
        Some(Duration::ZERO) => self.schedule(),
        Some(sleep) => self.arm(sleep),
        None => self.disarm(),
      }
    }

    fn arm(&self, sleep: Duration) {
      let Some(at) = Instant::now().checked_add(sleep) else {
        return self.disarm();
      };
      if let Some((_, armed)) = self.deadline.get() {
        let moved = if at > armed { at - armed } else { armed - at };
        if moved < DEADLINE_SLACK {
          return;
        }
      }
      self.disarm();
      let ms = (sleep.as_secs_f64() * 1000.0).ceil().min(MAX_TIMEOUT_MS);
      // SAFETY: `user_data` points to `self`; cleared in `Drop`.
      let id = unsafe { emscripten_set_timeout(deadline_cb, ms, self.user_data()) };
      self.deadline.set(Some((id, at)));
    }

    fn disarm(&self) {
      if let Some((id, _)) = self.deadline.take() {
        // SAFETY: pending timeout id created by `arm()`.
        unsafe { emscripten_clear_timeout(id) };
      }
    }

    fn listen(&self, on: bool) -> io::Result<()> {
      if on && self.closed.get() {
        return Ok(());
      }
      let Some(epfd) = self.epfd else {
        return Ok(());
      };
      if self.listening.get() == on {
        return Ok(());
      }
      // SAFETY: `epfd` belongs to the live `LocalEventLoop`; removed in `shutdown()`
      // before `LocalEventLoop` is shut down.
      let rc = unsafe {
        if on {
          emscripten_epoll_listener_add(epfd, ready_cb, self.user_data())
        } else {
          emscripten_epoll_listener_remove(epfd, ready_cb, self.user_data())
        }
      };
      if rc != 0 {
        return Err(io::Error::from_raw_os_error(rc));
      }
      self.listening.set(on);
      Ok(())
    }

    fn schedule(&self) {
      if self.closed.get() || self.immediate.get().is_some() {
        return;
      }
      // SAFETY: `user_data` points to `self`; cleared in `shutdown()`.
      self.immediate.set(Some(unsafe {
        emscripten_set_immediate(immediate_cb, self.user_data())
      }));
    }

    fn user_data(&self) -> *mut c_void {
      self as *const Self as *mut c_void
    }

    /// Recover a strong `Rc<Host>` for the duration of a host callback.
    ///
    /// # Safety
    ///
    /// `user_data` must have been registered by a live `Host` whose `Drop`
    /// removes every callback before deallocation.
    unsafe fn from_callback(user_data: *mut c_void) -> Rc<Self> {
      let host = unsafe { &*(user_data as *const Self) };
      host
        .this
        .upgrade()
        .expect("registered Emscripten host callback outlived its LocalEventLoop")
    }

    fn host_tick(self: Rc<Self>) {
      if Driving::any() {
        let _ = self.listen(false);
        DEFERRED.with(|deferred| deferred.borrow_mut().push(self.this.clone()));
        return;
      }
      self.turn();
    }
  }

  impl Drop for Host {
    fn drop(&mut self) {
      self.shutdown();
    }
  }

  extern "C" fn ready_cb(_epfd: i32, user_data: *mut c_void) {
    // SAFETY: registered by `Host::listen(true)`, removed in `Host::drop`.
    let host = unsafe { Host::from_callback(user_data) };
    host.host_tick();
  }

  extern "C" fn deadline_cb(user_data: *mut c_void) {
    // SAFETY: registered by `Host::arm()`, cleared in `Host::drop`.
    let host = unsafe { Host::from_callback(user_data) };
    host.deadline.set(None);
    host.host_tick();
  }

  extern "C" fn immediate_cb(user_data: *mut c_void) {
    // SAFETY: registered by `Host::schedule()`, cleared in `Host::drop`.
    let host = unsafe { Host::from_callback(user_data) };
    host.immediate.set(None);
    host.host_tick();
  }

  /// A single-threaded Tokio [`LocalEventLoop`] hosted on Emscripten's
  /// JavaScript event loop, shared by its clones.
  ///
  /// Experimental: needs tokio-rs/tokio#8479, which is merged but not released yet.
  ///
  /// Every `#[napi] async fn` root and every task started with
  /// [`EmscriptenEventLoop::spawn_local`], `napi::spawn`, or
  /// `napi::spawn_blocking` holds a clone of its loop, so an isolated loop
  /// created with [`EmscriptenEventLoop::new`] stays alive until its work
  /// settles and then detaches cleanly. Multiplexed hosts (such as concurrent
  /// requests or per-instance contexts sharing one isolate) can isolate each
  /// context by calling exports inside [`EmscriptenEventLoop::enter`].
  ///
  /// Unlike native builds, a pending Tokio timer uses a normal host
  /// `setTimeout`, so a background task that keeps sleeping (for example an
  /// interval loop started with `napi::spawn`) keeps Node.js alive until it
  /// ends or the runtime shuts down.
  #[doc(hidden)]
  #[derive(Clone)]
  pub struct EmscriptenEventLoop(Rc<Host>);

  impl EmscriptenEventLoop {
    /// Create a fresh isolated event loop with all enabled Tokio drivers.
    #[allow(clippy::new_without_default)]
    pub fn new() -> Self {
      let mut builder = Builder::new_current_thread();
      builder.enable_all();
      Self::from_builder(&mut builder)
        .expect("Create hosted Emscripten tokio LocalEventLoop failed")
    }

    /// Create an event loop from a custom `Builder::new_current_thread()`.
    /// This installs `on_work_available` on the builder so Tokio wakes the host,
    /// so do not call `build()` or `build_local()` on it afterwards: Tokio panics there.
    pub fn from_builder(builder: &mut Builder) -> io::Result<Self> {
      let host = Host::attach(builder)?;
      LOOPS.with(|loops| {
        let mut loops = loops.borrow_mut();
        loops.retain(|(_, weak)| weak.strong_count() > 0);
        loops.push((host.id, Rc::downgrade(&host)));
      });
      Ok(Self(host))
    }

    /// Return this thread's ambient event loop, initializing it lazily.
    pub fn ambient() -> Self {
      AMBIENT.with(|slot| {
        if let Some(loop_ref) = slot.borrow().as_ref().filter(|l| !l.0.closed.get()) {
          return loop_ref.clone();
        }
        let created = Self::new();
        *slot.borrow_mut() = Some(created.clone());
        created
      })
    }

    /// Return the active event loop: the loop whose Tokio context is entered
    /// (inside [`Self::enter`], or the calling task's own loop inside a hosted
    /// task), else [`Self::ambient`].
    pub fn current() -> Self {
      if let Ok(handle) = Handle::try_current() {
        let id = handle.id();
        let task_loop = LOOPS.with(|loops| {
          loops
            .borrow()
            .iter()
            .find(|(loop_id, _)| *loop_id == id)
            .and_then(|(_, weak)| weak.upgrade())
            .filter(|host| !host.closed.get())
        });
        if let Some(host) = task_loop {
          return Self(host);
        }
      }
      Self::ambient()
    }

    /// Run `f` with `self` as the current event loop and Tokio context, so
    /// `#[napi] async fn`, `napi::spawn`, Tokio calls in `f`, and
    /// [`Self::current`] target `self`. Restores the previous loop when `f`
    /// returns or unwinds.
    pub fn enter<R>(&self, f: impl FnOnce() -> R) -> R {
      let _context = self.0.handle.enter();
      f()
    }

    /// Spawn a `!Send` future on this event loop, holding a clone of the loop
    /// alive until the future finishes (suitable for background / `waitUntil`
    /// work on an isolated loop). The future first runs on a later host tick.
    pub fn spawn_local<F>(&self, future: F) -> JoinHandle<F::Output>
    where
      F: Future + 'static,
      F::Output: 'static,
    {
      assert!(
        !self.0.closed.get(),
        "Cannot spawn on a shut-down EmscriptenEventLoop"
      );
      let hold = self.clone();
      let _context = self.0.handle.enter();
      tokio::task::spawn_local(async move {
        let out = future.await;
        drop(hold);
        out
      })
    }

    /// Return a Tokio [`Handle`] to this event loop.
    pub fn handle(&self) -> Handle {
      self.0.handle.clone()
    }
  }

  /// Tokio's `Handle::block_on` parks the thread and never drives this loop's
  /// timers or I/O, so a pending future would hang (or trap without JSPI).
  /// Only a future that is ready on its first poll is supported.
  pub(super) fn block_on<F: Future>(fut: F) -> F::Output {
    let handle = EmscriptenEventLoop::current().handle();
    let _enter = handle.enter();
    let mut fut = std::pin::pin!(fut);
    let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
    match fut.as_mut().poll(&mut cx) {
      std::task::Poll::Ready(out) => out,
      std::task::Poll::Pending => panic!(
        "napi::block_on is not supported with the hosted Tokio event loop on wasm32-unknown-emscripten: the future is not ready. Use a #[napi] async fn or napi::spawn instead."
      ),
    }
  }

  pub(super) fn shutdown() {
    drop(AMBIENT.with(|slot| slot.borrow_mut().take()));
    let live_loops: Vec<Rc<Host>> = LOOPS.with(|loops| {
      loops
        .borrow_mut()
        .drain(..)
        .filter_map(|(_, weak)| weak.upgrade())
        .collect()
    });
    for host in live_loops {
      host.shutdown();
    }
  }
}

#[cfg(all(
  feature = "tokio_rt",
  not(feature = "noop"),
  napi_emscripten_hosted_tokio
))]
#[doc(hidden)]
pub use emscripten_hosted_tokio::EmscriptenEventLoop;

/// Whether `RT`'s construction has been observed (set at the top of its initializer, so a
/// `true` here means dereferencing `RT` either finds the runtime or blocks on an in-flight
/// construction — it can never trigger a fresh one). Lets the shutdown paths drain a
/// lazily-created runtime without forcing `RT`'s construction. (`LazyLock::get` would
/// express this directly, but it is stable only since Rust 1.89 and MSRV is 1.88.)
#[cfg(all(
  feature = "tokio_rt",
  not(feature = "noop"),
  any(feature = "async-runtime", target_os = "emscripten")
))]
static RT_CONSTRUCTED: AtomicBool = AtomicBool::new(false);

#[cfg(all(feature = "tokio_rt", not(feature = "noop")))]
#[cfg_attr(napi_emscripten_hosted_tokio, allow(dead_code))]
static RT: LazyLock<RwLock<Option<Runtime>>> = LazyLock::new(|| {
  #[cfg(any(feature = "async-runtime", target_os = "emscripten"))]
  RT_CONSTRUCTED.store(true, Ordering::SeqCst);
  RwLock::new(Some(create_runtime()))
});

/// Create the built-in Tokio runtime if `RT` is empty.
///
/// Check with the read lock first, and take the write lock only when `RT` is empty. Otherwise a
/// module registration in a new `worker_threads` env deadlocks: [`block_on`] holds the read lock
/// while its future waits for that env, and the write lock waits for [`block_on`].
#[cfg(all(feature = "tokio_rt", not(feature = "noop")))]
#[cfg_attr(napi_emscripten_hosted_tokio, allow(dead_code))]
fn fill_empty_tokio_runtime() {
  if RT.read().map_or(true, |rt| rt.is_none()) {
    if let Ok(mut rt) = RT.write() {
      if rt.is_none() {
        *rt = Some(create_runtime());
      }
    }
  }
}

/// Refill the built-in Tokio runtime's slot after a drain: when a custom backend owns the
/// runtime lifecycle, or on Emscripten where Tokio starts on first use, `shutdown_async_runtime`
/// takes a lazily-created runtime out of `RT`, and every Tokio compatibility helper (`spawn`,
/// `block_on`, `spawn_blocking`, `within_runtime_if_available`) panics on the empty slot until
/// it is refilled. Gated on `RT_CONSTRUCTED` so this never forces a first `LazyLock`
/// construction, preserving the "selecting a custom backend never constructs Tokio" promise.
#[cfg(all(
  feature = "tokio_rt",
  not(feature = "noop"),
  any(
    feature = "async-runtime",
    all(target_os = "emscripten", not(napi_emscripten_hosted_tokio))
  )
))]
fn refill_drained_tokio_runtime() {
  if RT_CONSTRUCTED.load(Ordering::SeqCst) {
    fill_empty_tokio_runtime();
  }
}

#[cfg(all(feature = "tokio_rt", not(feature = "noop")))]
static USER_DEFINED_RT: OnceLock<RwLock<Option<Runtime>>> = OnceLock::new();

#[cfg(all(feature = "tokio_rt", not(feature = "noop")))]
static IS_USER_DEFINED_RT: OnceLock<bool> = OnceLock::new();

#[cfg(all(feature = "tokio_rt", not(feature = "noop")))]
/// Create a custom Tokio runtime used by the NAPI-RS.
/// You can control the tokio runtime configuration by yourself.
/// ### Example
/// ```no_run
/// use tokio::runtime::Builder;
/// use napi::create_custom_tokio_runtime;
///
/// #[napi_derive::module_init]
/// fn init() {
///    let rt = Builder::new_multi_thread().enable_all().thread_stack_size(32 * 1024 * 1024).build().unwrap();
///    create_custom_tokio_runtime(rt);
/// }
pub fn create_custom_tokio_runtime(rt: Runtime) {
  // A supplied runtime already owns worker threads by the time it gets here, so
  // pin the image before storing it rather than at first use.
  #[cfg(not(target_family = "wasm"))]
  crate::bindgen_runtime::retain_current_module_for_unload_safety();

  // The experimental hosted loop never uses `RT`, so a custom runtime has no
  // effect there.
  #[cfg(napi_emscripten_hosted_tokio)]
  {
    eprintln!(
      "napi: create_custom_tokio_runtime has no effect with the hosted Tokio event loop on wasm32-unknown-emscripten; use EmscriptenEventLoop::from_builder instead"
    );
    shutdown_tokio_runtime(rt);
  }

  #[cfg(not(napi_emscripten_hosted_tokio))]
  {
    USER_DEFINED_RT.get_or_init(move || RwLock::new(Some(rt)));
    IS_USER_DEFINED_RT.get_or_init(|| true);
  }
}

#[cfg(all(feature = "tokio_rt", feature = "noop"))]
pub fn create_custom_tokio_runtime(_: Runtime) {}

#[cfg(not(feature = "noop"))]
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

#[cfg(not(feature = "noop"))]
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

/// Take the built-in Tokio runtime out of `RT` to shut it down. On Emscripten, Tokio starts on
/// first use, so a runtime that nothing used is not built here only to be shut down; a runtime
/// that `create_custom_tokio_runtime` parked is still taken.
#[cfg(all(
  feature = "tokio_rt",
  not(feature = "noop"),
  not(napi_emscripten_hosted_tokio)
))]
fn take_built_in_runtime() -> Option<Runtime> {
  #[cfg(target_os = "emscripten")]
  if !RT_CONSTRUCTED.load(Ordering::SeqCst) {
    return USER_DEFINED_RT
      .get()
      .and_then(|rt| rt.write().ok().and_then(|mut rt| rt.take()));
  }
  RT.write().ok().and_then(|mut rt| rt.take())
}

/// How long [`shutdown_tokio_runtime`] waits for the built-in Tokio runtime's threads to exit
/// before it detaches the ones still running.
///
/// Woken idle threads exit right away, so this only has to absorb scheduler latency on a loaded
/// host; it is the worst-case delay a busy `spawn_blocking` closure adds to environment teardown.
/// 100 ms is the value Tokio's own `shutdown_timeout` documentation uses.
#[cfg(all(
  feature = "tokio_rt",
  not(feature = "noop"),
  not(target_family = "wasm")
))]
const TOKIO_SHUTDOWN_JOIN_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(100);

/// Shut a built-in Tokio runtime down, joining its threads for a bounded time.
///
/// `Runtime::shutdown_background` is `shutdown_timeout(0)`: Tokio's blocking pool then drops every
/// thread's `JoinHandle` without joining it, and each drop calls `pthread_detach` on a thread
/// that was just woken to exit. glibc before 2.43 races `pthread_detach` against the exit of its
/// target (Sourceware BZ #19951): the exiting thread can free and unmap its own descriptor
/// after `pthread_detach` has claimed it but before it reads it again, and that read segfaults.
/// That crashed processes at exit from the env cleanup hook (#3591).
///
/// Waiting lets the pool *join* every thread when they all exit within
/// [`TOKIO_SHUTDOWN_JOIN_TIMEOUT`], so none of them is detached. Past the timeout the pool still
/// detaches the rest, which is only racy for a thread exiting at that very moment, not for one
/// that already exited or is still busy. The wait is bounded because the thread running this is
/// the JavaScript thread at environment teardown, which a blocking closure may be waiting on (a
/// threadsafe-function call that is never going to be answered).
///
/// Tokio panics when a runtime is shut down with a non-zero timeout from inside a runtime context
/// (a `block_on` future or a Tokio worker, e.g. an explicit [`shutdown_async_runtime`] made from
/// async code), so that case keeps the non-blocking `shutdown_background`. So does wasm, where
/// the JavaScript thread must not block (see `napi_prepare_wasm_env_cleanup`).
#[cfg(all(feature = "tokio_rt", not(feature = "noop")))]
fn shutdown_tokio_runtime(rt: Runtime) {
  #[cfg(not(target_family = "wasm"))]
  if tokio::runtime::Handle::try_current().is_err() {
    rt.shutdown_timeout(TOKIO_SHUTDOWN_JOIN_TIMEOUT);
    return;
  }
  rt.shutdown_background();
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
#[cfg(all(feature = "async-runtime", not(feature = "noop")))]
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
#[cfg(all(target_family = "wasm", not(feature = "noop")))]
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
#[cfg(all(target_family = "wasm", not(feature = "noop")))]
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
#[cfg(all(target_family = "wasm", not(feature = "noop")))]
pub(crate) fn finish_shutdown_async_runtime() {
  #[cfg(feature = "async-runtime")]
  if ASYNC_RUNTIME_REGISTRY.finish_deactivate() {
    drain_tokio_peer_after_backend_shutdown();
  }
}

/// Refuse a built-in Tokio compatibility helper for the remainder of a wasm environment's
/// disposal.
///
/// [`spawn`], [`block_on`] and [`spawn_blocking`] hand back a `JoinHandle` or the future's own
/// output. Neither can express "declined": a `JoinHandle` cannot be built without a runtime to
/// build it on, and `F::Output` cannot be conjured at all. So unlike an async export — which
/// [`execute_future_impl`] degrades to a promise rejected with [`crate::Status::Cancelled`] — a call
/// made past the barrier has only three possible answers: accept the work, drop it, or panic.
///
/// Accepting it is the bug this exists to close: in a combined `async-runtime` + `tokio_rt`
/// build a custom backend owns the runtime lifecycle, so [`RT`]'s `LazyLock` is typically never
/// forced and `shutdown_async_runtime` has nothing to drain — a helper called after the barrier
/// would *construct a brand-new Tokio runtime* and run work on it, work no threadsafe-function
/// queue entry represents, so `napi_wasm_env_cleanup_pending` reads zero, the drain stops, and
/// `Context.destroy()` arrives with the work still live. Dropping it would silently lose work
/// the caller is holding a handle to. That leaves the panic.
///
/// It is not a new failure mode. Every *other* configuration already panics here: once the
/// barrier's `shutdown_async_runtime` has taken the runtime out of [`RT`], the `.expect` below
/// fires on the empty slot, which is the documented post-`shutdown_async_runtime` behaviour of
/// these helpers. This only makes the one configuration that silently deviated behave like the
/// rest, and replaces "Access tokio runtime failed in spawn" with a message that says what
/// actually happened.
///
/// On WASI a panic aborts to an `unreachable` trap. On Emscripten it unwinds to a thrown error
/// under `#[napi(catch_unwind)]`, and aborts at the `extern "C"` boundary without it. Either way
/// JavaScript sees a thrown error from the offending call — loud, attributable, and
/// exactly what a call that cannot be answered deserves.
#[cfg(all(target_family = "wasm", feature = "tokio_rt", not(feature = "noop")))]
#[cold]
#[inline(never)]
fn refuse_tokio_helper_during_wasm_env_disposal(helper: &'static str) -> ! {
  panic!("napi::{helper} cannot run: {WASM_ENV_DISPOSING_ERROR}");
}

#[cfg(all(feature = "tokio_rt", not(feature = "noop")))]
/// Spawns a future onto the Tokio runtime.
///
/// Depending on where you use it, you should await or abort the future in your drop function.
/// To avoid undefined behavior and memory corruptions.
///
/// On wasm this panics when called after `napi_prepare_wasm_env_cleanup` rather than accept
/// work the environment is about to destroy.
pub fn spawn<F>(fut: F) -> tokio::task::JoinHandle<F::Output>
where
  F: 'static + Send + Future<Output = ()>,
{
  // Checked before `RT` is touched, because touching it is the problem: reading it forces the
  // `LazyLock`, and in a combined build that has never used a Tokio helper that construction
  // happens *after* the cleanup barrier declared the environment quiescent. See
  // [`WASM_ENV_DISPOSING`].
  #[cfg(all(target_family = "wasm", not(feature = "noop")))]
  if wasm_env_disposing() {
    refuse_tokio_helper_during_wasm_env_disposal("spawn");
  }
  #[cfg(napi_emscripten_hosted_tokio)]
  {
    // `spawn_local` keeps the loop alive until the task ends, so work spawned
    // inside `EmscriptenEventLoop::enter` is not cancelled when the caller
    // drops the loop.
    EmscriptenEventLoop::current().spawn_local(fut)
  }
  #[cfg(not(napi_emscripten_hosted_tokio))]
  RT.read()
    .ok()
    .and_then(|rt| rt.as_ref().map(|rt| rt.spawn(fut)))
    .expect("Access tokio runtime failed in spawn")
}

#[cfg(all(feature = "tokio_rt", not(feature = "noop")))]
/// Runs a future to completion
/// This is blocking, meaning that it pauses other execution until the future is complete,
/// only use it when it is absolutely necessary, in other places use async functions instead.
///
/// On wasm this panics when called after `napi_prepare_wasm_env_cleanup` rather than accept
/// work the environment is about to destroy.
pub fn block_on<F: Future>(fut: F) -> F::Output {
  // See the note in [`spawn`]: the check has to precede the first `RT` access.
  #[cfg(all(target_family = "wasm", not(feature = "noop")))]
  if wasm_env_disposing() {
    refuse_tokio_helper_during_wasm_env_disposal("block_on");
  }
  #[cfg(napi_emscripten_hosted_tokio)]
  {
    emscripten_hosted_tokio::block_on(fut)
  }
  #[cfg(not(napi_emscripten_hosted_tokio))]
  RT.read()
    .ok()
    .and_then(|rt| rt.as_ref().map(|rt| rt.block_on(fut)))
    .expect("Access tokio runtime failed in block_on")
}

#[cfg(all(feature = "tokio_rt", feature = "noop"))]
/// Runs a future to completion
/// This is blocking, meaning that it pauses other execution until the future is complete,
/// only use it when it is absolutely necessary, in other places use async functions instead.
pub fn block_on<F: Future>(_: F) -> F::Output {
  unreachable!("noop feature is enabled, block_on is not available")
}

#[cfg(all(feature = "tokio_rt", not(feature = "noop")))]
/// spawn_blocking on the current Tokio runtime.
///
/// On wasm this panics when called after `napi_prepare_wasm_env_cleanup` rather than accept
/// work the environment is about to destroy.
pub fn spawn_blocking<F, R>(func: F) -> tokio::task::JoinHandle<R>
where
  F: FnOnce() -> R + Send + 'static,
  R: Send + 'static,
{
  // See the note in [`spawn`]: the check has to precede the first `RT` access.
  #[cfg(all(target_family = "wasm", not(feature = "noop")))]
  if wasm_env_disposing() {
    refuse_tokio_helper_during_wasm_env_disposal("spawn_blocking");
  }
  // A blocking-pool thread runs a closure another thread built and may hold a stale memory size.
  #[cfg(all(napi_wasi_threads, not(napi_wasi_no_heap_sync)))]
  let func = move || {
    crate::on_thread_handoff();
    func()
  };
  #[cfg(napi_emscripten_hosted_tokio)]
  {
    // Tokio's blocking pool needs threads, which single-threaded Emscripten
    // does not have. Run the closure as a task instead: it blocks the loop
    // while it runs, the same trade-off Tokio makes for its own fs work there.
    EmscriptenEventLoop::current().spawn_local(async move { func() })
  }
  #[cfg(not(napi_emscripten_hosted_tokio))]
  RT.read()
    .ok()
    .and_then(|rt| rt.as_ref().map(|rt| rt.spawn_blocking(func)))
    .expect("Access tokio runtime failed in spawn_blocking")
}

// This function's signature must be kept in sync with the one in lib.rs, otherwise napi
// will fail to compile with the `tokio_rt` feature.
#[cfg(all(feature = "tokio_rt", not(feature = "noop")))]
/// If the feature `tokio_rt` has been enabled this will enter the runtime context and
/// then call the provided closure. Otherwise it will just call the provided closure.
///
/// In combined `tokio_rt` + `async-runtime` builds this established helper stays Tokio-backed,
/// so Cargo feature unification cannot silently change its routing.
pub fn within_runtime_if_available<F: FnOnce() -> T, T>(f: F) -> T {
  // Past the wasm environment cleanup barrier the built-in runtime has been drained, and the
  // `.expect` below would abort on the empty slot — a wasm trap that poisons the whole instance,
  // from a synchronous export a disposal-time JavaScript callback is free to call. Run the
  // closure without a runtime context instead; it is the same thing this helper does when no
  // runtime is available at all. See [`WASM_ENV_DISPOSING`].
  #[cfg(all(target_family = "wasm", not(feature = "noop")))]
  if wasm_env_disposing() {
    return f();
  }
  #[cfg(napi_emscripten_hosted_tokio)]
  {
    EmscriptenEventLoop::current().enter(f)
  }
  #[cfg(not(napi_emscripten_hosted_tokio))]
  RT.read()
    .ok()
    .and_then(|rt| {
      rt.as_ref().map(|rt| {
        let rt_guard = rt.enter();
        let ret = f();
        drop(rt_guard);
        ret
      })
    })
    .expect("Access tokio runtime failed in within_runtime_if_available")
}

// This function's signature must be kept in sync with the one in lib.rs, otherwise napi
// will fail to compile with the `async-runtime` feature.
#[cfg(all(
  feature = "async-runtime",
  not(feature = "tokio_rt"),
  not(feature = "noop")
))]
/// Enter the registered [`AsyncRuntime`] backend's context (via [`AsyncRuntime::enter`]) around
/// the provided closure. When no backend is registered, or entering the context fails, the
/// closure is called directly.
pub fn within_runtime_if_available<F: FnOnce() -> T, T>(f: F) -> T {
  ASYNC_RUNTIME_REGISTRY.within_runtime(f)
}

#[cfg(feature = "noop")]
pub fn within_runtime_if_available<F: FnOnce() -> T, T>(f: F) -> T {
  f()
}

#[cfg(feature = "noop")]
#[allow(unused)]
pub fn execute_tokio_future<
  Data: 'static + Send,
  Fut: 'static + Send + Future<Output = std::result::Result<Data, impl Into<Error>>>,
  Resolver: 'static + FnOnce(sys::napi_env, Data) -> Result<sys::napi_value>,
>(
  env: sys::napi_env,
  fut: Fut,
  resolver: Resolver,
) -> Result<sys::napi_value> {
  Ok(std::ptr::null_mut())
}

#[cfg(not(feature = "noop"))]
#[allow(clippy::not_unsafe_ptr_arg_deref)]
pub fn execute_tokio_future<
  Data: 'static + Send,
  Fut: 'static + Send + Future<Output = std::result::Result<Data, impl Into<Error>>>,
  Resolver: 'static + FnOnce(sys::napi_env, Data) -> Result<sys::napi_value>,
>(
  env: sys::napi_env,
  fut: Fut,
  resolver: Resolver,
) -> Result<sys::napi_value> {
  execute_future_impl(env, fut, resolver, None).map(|(promise, _)| promise)
}

/// A future and the `JsDeferred` it settles, in the order they must drop. Struct fields drop in
/// declaration order; the captures of a closure or an async block have no specified order.
#[cfg(not(feature = "noop"))]
struct FutThenDeferred<F, D> {
  fut: F,
  deferred: D,
}

/// Awaits `fut`, then hands its output and `deferred` to `settle`.
///
/// A task dropped before it finished (runtime shutdown, a backend dropping it) must drop `fut`
/// before `deferred`. This wrapper gives that order to the built-in tokio path; a custom
/// `AsyncRuntime` backend that cancels a task gets it from `AsyncRuntimeTask`, which drops this
/// future before its cancellation callback rejects the promise through the last `JsDeferred`
/// clone (the rejection runs the settle-time callback on the JavaScript thread, which releases
/// the same guards and roots). On the built-in path the last `JsDeferred` clone drops the
/// settle-time callback unrun, also when its drop rejects the promise (see `JsDeferred`),
/// and for a generated `async fn` that drops its `NativeBorrowScopeRelease`: the alias guards are
/// released and the roots of the `&T` arguments go to the custom-GC handle, which deletes them on
/// the JavaScript thread. Those roots are the only roots of the arguments, so this must not happen
/// while `fut` still holds the references (the value could be collected under it). Dropped before
/// its first poll, the returned future drops `parts` (so `fut`, then `deferred`); dropped while
/// suspended, it drops the awaited `fut` (a temporary of the last expression) before the local
/// `deferred`. The unit test `fut_then_settle_drop_order` checks both.
#[cfg(not(feature = "noop"))]
fn fut_then_settle<F: Future, D, S: FnOnce(F::Output, D)>(
  fut: F,
  deferred: D,
  settle: S,
) -> impl Future<Output = ()> {
  let parts = FutThenDeferred { fut, deferred };
  async move {
    // Moved as a whole, so the unpolled future holds `parts` and not its fields one by one.
    let parts = { parts };
    let deferred = parts.deferred;
    let fut = parts.fut;
    settle(fut.await, deferred)
  }
}

#[cfg(all(test, not(feature = "noop")))]
mod fut_then_settle_tests {
  use std::{
    pin::pin,
    sync::{Arc, Mutex},
    task::{Context, Poll, Waker},
  };

  use super::*;

  struct Record(&'static str, Arc<Mutex<Vec<&'static str>>>);

  impl Drop for Record {
    fn drop(&mut self) {
      self.1.lock().unwrap().push(self.0);
    }
  }

  /// Pending for ever, and records its drop.
  struct PendingFut {
    _record: Record,
  }

  impl Future for PendingFut {
    type Output = ();
    fn poll(self: std::pin::Pin<&mut Self>, _: &mut Context<'_>) -> Poll<()> {
      Poll::Pending
    }
  }

  fn task(log: &Arc<Mutex<Vec<&'static str>>>) -> impl Future<Output = ()> {
    fut_then_settle(
      PendingFut {
        _record: Record("fut", log.clone()),
      },
      Record("deferred", log.clone()),
      |(), _deferred| unreachable!("the future never completes"),
    )
  }

  #[test]
  fn fut_then_settle_drop_order() {
    // Dropped before its first poll.
    let log = Arc::new(Mutex::new(Vec::new()));
    drop(task(&log));
    assert_eq!(*log.lock().unwrap(), ["fut", "deferred"]);

    // Dropped while suspended on `fut`.
    let log = Arc::new(Mutex::new(Vec::new()));
    {
      let mut fut = Box::pin(task(&log));
      let mut cx = Context::from_waker(Waker::noop());
      assert!(fut.as_mut().poll(&mut cx).is_pending());
      assert!(log.lock().unwrap().is_empty());
      drop(fut);
    }
    assert_eq!(*log.lock().unwrap(), ["fut", "deferred"]);

    // Completed: `settle` gets the output and the deferred.
    let log = Arc::new(Mutex::new(Vec::new()));
    let done = fut_then_settle(
      std::future::ready(()),
      Record("deferred", log.clone()),
      |(), deferred| {
        log.lock().unwrap().push("settle");
        drop(deferred);
      },
    );
    let mut cx = Context::from_waker(Waker::noop());
    assert!(pin!(done).poll(&mut cx).is_ready());
    assert_eq!(*log.lock().unwrap(), ["settle", "deferred"]);
  }
}

/// The second half of a settle: runs on the JavaScript thread and converts the output a future
/// produced into the value its promise resolves with.
#[cfg(not(feature = "noop"))]
type ErasedSettle = Box<dyn FnOnce(sys::napi_env) -> Result<sys::napi_value> + Send>;

/// The resolver of a future that resolved to an error, uncalled. It travels next to the error so
/// that the bridge drops it after it queued the rejection, as it did before the erasure: a
/// resolver whose drop panics does not replace the error the promise rejects with. `None` when the
/// resolver needs no drop glue, avoiding both a heap allocation and a `dyn Send` vtable.
#[cfg(not(feature = "noop"))]
type UnusedResolver = Option<Box<dyn Send>>;

/// What an [`ErasedFuture`] resolves to.
#[cfg(not(feature = "noop"))]
type ErasedOutput = std::result::Result<ErasedSettle, (Error, UnusedResolver)>;

/// A future with its own type, its output type and its resolver erased.
#[cfg(not(feature = "noop"))]
type ErasedFuture = std::pin::Pin<Box<dyn Future<Output = ErasedOutput> + Send>>;

/// Awaits `fut` and boxes the call of `resolver` on its output. This is the only part of the
/// future → Promise bridge that is instantiated per future type.
///
/// [`execute_erased_future`] takes the result and is compiled once. That matters for compile
/// times: the built-in Tokio path spawns two tasks per call, and Tokio instantiates its task
/// machinery (cell, vtable, harness, one set per scheduler flavor) for every future type it is
/// given. Spawning the caller's future type directly makes an addon pay that for each of its
/// `async fn` exports.
///
/// The cost is at most two allocations per call: the boxed future, and the boxed settle closure
/// or, on the error path when the resolver needs drop glue, the boxed resolver.
///
/// The erased future owns `fut` for its whole life, and `resolver` until it completes. It is the
/// `fut` of [`fut_then_settle`], so `fut` drops before the task's `JsDeferred` however the task
/// ends, and so does `resolver` when the task is dropped before it completes.
///
/// A future that completes hands `resolver` over in its output, and from there its life is not
/// tied to that `JsDeferred`:
/// - on success it is inside the [`ErasedSettle`], which the `JsDeferred` queues for the
///   JavaScript thread as its resolve callback. It can outlive the `JsDeferred`.
/// - on error it comes back uncalled as the [`UnusedResolver`] (when it needs drop glue), and the
///   bridge drops it once the rejection is queued.
///
/// `resolver` is not `Send`. It is called on the JavaScript thread only, and dropped uncalled on
/// the thread that drops the future or completes it with an error, as it was before the erasure.
#[cfg(not(feature = "noop"))]
fn erase_future<
  Data: 'static + Send,
  Fut: 'static + Send + Future<Output = std::result::Result<Data, impl Into<Error>>>,
  Resolver: 'static + FnOnce(sys::napi_env, Data) -> Result<sys::napi_value>,
>(
  fut: Fut,
  resolver: Resolver,
) -> ErasedFuture {
  let sendable_resolver = SendableResolver::new(resolver);
  Box::pin(async move {
    match fut.await {
      Ok(v) => Ok(Box::new(move |env| sendable_resolver.resolve(env, v)) as ErasedSettle),
      Err(e) => {
        let unused_resolver = if std::mem::needs_drop::<SendableResolver<Data, Resolver>>() {
          Some(Box::new(sendable_resolver) as Box<dyn Send>)
        } else {
          None
        };
        Err((e.into(), unused_resolver))
      }
    }
  })
}

#[cfg(all(test, not(feature = "noop")))]
mod erase_future_tests {
  use std::{
    rc::Rc,
    sync::{Arc, Mutex},
    task::{Context, Poll, Waker},
  };

  use super::*;

  type Log = Arc<Mutex<Vec<&'static str>>>;

  struct Record(&'static str, Log);

  impl Drop for Record {
    fn drop(&mut self) {
      self.1.lock().unwrap().push(self.0);
    }
  }

  /// Pending for ever, and records its drop.
  struct PendingFut {
    _record: Record,
  }

  impl Future for PendingFut {
    type Output = Result<u32>;
    fn poll(self: std::pin::Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Self::Output> {
      Poll::Pending
    }
  }

  /// A `!Send` resolver that records its call and its drop.
  fn resolver(log: &Log) -> impl FnOnce(sys::napi_env, u32) -> Result<sys::napi_value> + 'static {
    let (log, record, not_send) = (
      log.clone(),
      Record("resolver dropped", log.clone()),
      Rc::new(()),
    );
    move |_env, v| {
      let _not_send = not_send;
      let _record = record;
      assert_eq!(v, 7);
      log.lock().unwrap().push("resolver called");
      Ok(std::ptr::null_mut())
    }
  }

  fn poll(fut: &mut ErasedFuture) -> Poll<ErasedOutput> {
    fut.as_mut().poll(&mut Context::from_waker(Waker::noop()))
  }

  #[test]
  fn resolver_runs_only_when_the_settle_is_called() {
    let log = Log::default();
    let mut fut = erase_future(async { Ok::<_, Error>(7) }, resolver(&log));
    let Poll::Ready(Ok(settle)) = poll(&mut fut) else {
      panic!("the future resolves on its first poll");
    };
    drop(fut);
    assert!(log.lock().unwrap().is_empty());
    assert!(settle(std::ptr::null_mut()).unwrap().is_null());
    assert_eq!(
      *log.lock().unwrap(),
      ["resolver called", "resolver dropped"]
    );
  }

  #[test]
  fn uncalled_settle_drops_the_resolver() {
    let log = Log::default();
    let mut fut = erase_future(async { Ok::<_, Error>(7) }, resolver(&log));
    let Poll::Ready(Ok(settle)) = poll(&mut fut) else {
      panic!("the future resolves on its first poll");
    };
    drop(settle);
    assert_eq!(*log.lock().unwrap(), ["resolver dropped"]);
  }

  #[test]
  fn error_is_converted_and_carries_the_resolver_uncalled() {
    struct Boom;
    impl From<Boom> for Error {
      fn from(_: Boom) -> Self {
        Error::new(crate::Status::InvalidArg, "boom")
      }
    }

    let log = Log::default();
    let mut fut = erase_future(async { Err::<u32, _>(Boom) }, resolver(&log));
    let Poll::Ready(Err((error, unused_resolver))) = poll(&mut fut) else {
      panic!("the future fails on its first poll");
    };
    drop(fut);
    assert_eq!(error.status, crate::Status::InvalidArg);
    assert_eq!(error.reason, "boom");
    assert!(unused_resolver.is_some());
    // Still alive: the bridge queues the rejection before it drops the resolver.
    assert!(log.lock().unwrap().is_empty());
    drop(unused_resolver);
    assert_eq!(*log.lock().unwrap(), ["resolver dropped"]);

    // A resolver that needs no drop glue skips boxing on the error path.
    let dispose: Option<fn(Env) -> Result<()>> = None;
    let mut fut = erase_future(async { Err::<u32, _>(Boom) }, move |_env, _v| {
      let _ = dispose;
      Ok(std::ptr::null_mut())
    });
    let Poll::Ready(Err((error, unused_resolver))) = poll(&mut fut) else {
      panic!("the future fails on its first poll");
    };
    assert_eq!(error.status, crate::Status::InvalidArg);
    assert_eq!(error.reason, "boom");
    assert!(unused_resolver.is_none());
  }

  #[test]
  fn dropped_future_drops_the_resolver_uncalled() {
    // Dropped before its first poll.
    let log = Log::default();
    let pending = PendingFut {
      _record: Record("fut dropped", log.clone()),
    };
    drop(erase_future(pending, resolver(&log)));
    {
      let entries = log.lock().unwrap();
      assert_eq!(entries.len(), 2);
      assert!(entries.contains(&"fut dropped"));
      assert!(entries.contains(&"resolver dropped"));
      assert!(!entries.contains(&"resolver called"));
    }

    // Dropped while suspended on `fut`.
    let log = Log::default();
    let pending = PendingFut {
      _record: Record("fut dropped", log.clone()),
    };
    let mut fut = erase_future(pending, resolver(&log));
    assert!(poll(&mut fut).is_pending());
    assert!(log.lock().unwrap().is_empty());
    drop(fut);
    {
      let entries = log.lock().unwrap();
      assert_eq!(entries.len(), 2);
      assert!(entries.contains(&"fut dropped"));
      assert!(entries.contains(&"resolver dropped"));
      assert!(!entries.contains(&"resolver called"));
    }
  }
}

/// How long the env teardown hooks of one env wait, in total, for polls of their tasks' futures
/// that run on other threads right now, before they give up cancelling those tasks (see
/// [`TaskSlot`]). A poll normally returns in microseconds; one that blocks on the JavaScript
/// thread (a blocking threadsafe function call, a channel the JavaScript thread would feed)
/// never returns while a hook waits.
///
/// One budget per env teardown, not per hook: the first hook that finds a poll running starts
/// it, and later hooks of the same env only wait for what is left. So any number of stuck polls
/// add at most this much to a worker teardown. Once it is spent, a hook still takes every task
/// whose future is idle, and gives up at once on one whose poll runs. The start is kept in the
/// env's registration record, which the env's teardown removes after these hooks ran.
///
/// When the env is the last one, the runtime shutdown (`shutdown_tokio_runtime`) runs after these
/// hooks and waits up to its own 100 ms for the threads of polls that still run. So with a stuck
/// poll, the teardown of the last env can take up to 200 ms: this budget, then that wait.
#[cfg(all(not(feature = "noop"), not(target_family = "wasm")))]
const TEARDOWN_CANCEL_BUDGET: std::time::Duration = std::time::Duration::from_millis(100);

/// [`TaskSlot::state`]: no bit set means the future is in the slot and nobody touches it.
/// A thread polls or drops the future in the slot.
#[cfg(all(not(feature = "noop"), not(target_family = "wasm")))]
const SLOT_BUSY: u8 = 1;
/// The teardown hook stopped waiting for the poll that runs now: that poll drops the future.
#[cfg(all(not(feature = "noop"), not(target_family = "wasm")))]
const SLOT_GAVE_UP: u8 = 2;
/// The future is gone (finished, dropped) or the hook owns it. Never cleared.
#[cfg(all(not(feature = "noop"), not(target_family = "wasm")))]
const SLOT_DONE: u8 = 4;
/// The future returned ready: its output is on its way to the settle. Set before `SLOT_DONE`.
#[cfg(all(not(feature = "noop"), not(target_family = "wasm")))]
const SLOT_READY: u8 = 8;
/// The settle handed the output off: queued it to JavaScript (it is in [`TaskSlot::output`] until
/// that call runs), or dropped it. Set after `SLOT_READY`, by the task, once
/// `JsDeferred::resolve` / `reject` returned.
#[cfg(all(not(feature = "noop"), not(target_family = "wasm")))]
const SLOT_HANDED_OFF: u8 = 16;

/// A [`FinalizeCallback`] slot that does not keep the callback alive.
#[cfg(all(not(feature = "noop"), not(target_family = "wasm")))]
type WeakFinalizeCallback =
  std::sync::Weak<std::sync::RwLock<Option<Box<dyn FnOnce(sys::napi_env)>>>>;

/// The future of a generated `#[napi] async fn` call, shared with its deferred's env teardown
/// hook (napi-rs#3748).
///
/// Env teardown (a terminated worker) finalizes every wrapped object, also a `#[napi]` class
/// instance the future still borrows through `&self`, `&mut self` or a `&T` argument. The hook
/// runs before that, on the JavaScript thread with the env alive: it takes the future and drops
/// it there, then releases the call's borrow scope (the settle-time callback) against the live
/// env. The finalizer then frees the instance as usual. A poll that runs on another thread at
/// that moment owns the future (`SLOT_BUSY`); the hook waits for it, within the env's
/// [`TEARDOWN_CANCEL_BUDGET`], and then leaves the drop to that poll (`SLOT_GAVE_UP`).
///
/// A future that returned ready is gone, but its output may still borrow the instance (the
/// output of an `async fn(&self)` may hold `&self`) until the settle hands it off
/// (`SLOT_READY`, then `SLOT_HANDED_OFF`): the hook releases the borrows only after that, waiting
/// within the same budget. When the budget runs out first, it leaves them held (the instance is
/// kept, leaked), as for a poll it gave up on.
///
/// Handed off does not mean gone: an output queued to JavaScript that the env teardown overtakes
/// is never converted, and the host drops the queued call after every hook ran. The release can
/// free the instance at once (a `dispose()` stored while the call borrowed it), so the output
/// stays in the slot (`output`) while it is queued, and the hook drops it before the release.
///
/// The budget bounds only those waits, not the drop of an idle future: its `Drop` runs on the
/// terminating worker's JavaScript thread for as long as it takes, and must not wait on that
/// worker (see `CancelOnTeardown`).
///
/// No lock around a poll: it is one compare-exchange and one store around the inner poll. `output`
/// has a lock, held only to store or take it.
#[cfg(all(not(feature = "noop"), not(target_family = "wasm")))]
struct TaskSlot {
  state: std::sync::atomic::AtomicU8,
  /// Read and written only by the thread that set `SLOT_BUSY`, or that moved the state from
  /// empty to `SLOT_DONE`.
  fut: std::cell::UnsafeCell<Option<ErasedFuture>>,
  /// The waker of the last poll that returned pending, to finish the task once the hook dropped
  /// its future. Guarded like `fut`.
  waker: std::cell::UnsafeCell<Option<std::task::Waker>>,
  /// The output of the finished future (with its conversion) while it is queued to JavaScript.
  /// The queued call takes it when it runs or drops (see [`QueuedOutput`]), the teardown hook
  /// when it runs first.
  output: std::sync::Mutex<Option<ErasedSettle>>,
  /// The settle-time callback slot of the call's deferred: the release of its borrow scope.
  /// Weak: the deferred's clones own it, so when they all drop unsettled (a runtime shutdown
  /// drops the task) the callback drops with the last one, at once, as without this slot. A
  /// strong `Arc` here kept it, and the borrows, until the env teardown.
  finalize: WeakFinalizeCallback,
  /// The task was spawned on the built-in Tokio runtime, not on a custom `AsyncRuntime`
  /// backend: the hook drops its future inside that runtime. Set on the JavaScript thread
  /// before the spawn, read there by the hook.
  #[cfg(feature = "tokio_rt")]
  on_built_in_runtime: std::sync::atomic::AtomicBool,
}

// SAFETY: `fut` and `waker` are only touched by the thread that owns them through `state` (see
// the field docs), and both are `Send`, as is what the lock of `output` guards. `finalize` points
// to a `!Send` boxed callback: it is taken and called only by `cancel_claimed`, on the env's
// JavaScript thread; anywhere else only the `Weak` is dropped, as every `JsDeferred` clone already
// drops its `Arc` of the same slot on any thread.
#[cfg(all(not(feature = "noop"), not(target_family = "wasm")))]
unsafe impl Send for TaskSlot {}
#[cfg(all(not(feature = "noop"), not(target_family = "wasm")))]
unsafe impl Sync for TaskSlot {}

#[cfg(all(not(feature = "noop"), not(target_family = "wasm")))]
impl TaskSlot {
  /// Takes the future (and the waker) out of the slot. The caller owns the slot.
  unsafe fn take(&self) -> (Option<ErasedFuture>, Option<std::task::Waker>) {
    unsafe { ((*self.fut.get()).take(), (*self.waker.get()).take()) }
  }

  /// Keeps the output in the slot until the returned settle runs or drops, or the teardown hook
  /// takes it.
  fn queue_output(self: &std::sync::Arc<Self>, output: ErasedSettle) -> ErasedSettle {
    *self
      .output
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(output);
    let queued = QueuedOutput(self.clone());
    Box::new(move |env| match queued.0.take_output() {
      Some(settle) => settle(env),
      // The teardown hook dropped it.
      None => Err(Error::new(
        crate::Status::Cancelled,
        TASK_CANCELLED_BY_TEARDOWN_ERROR,
      )),
    })
  }

  fn take_output(&self) -> Option<ErasedSettle> {
    self
      .output
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner)
      .take()
  }

  /// Waits for the slot to be free and takes it for the hook (`SLOT_DONE`). `false` when the
  /// hook gave up instead: the poll that runs now drops the future. Waits only within `env`'s
  /// teardown budget (see [`TEARDOWN_CANCEL_BUDGET`]), which the first wait starts.
  fn claim_for_teardown(&self, env: sys::napi_env) -> bool {
    self.claim_until(
      || {
        crate::bindgen_runtime::env_registration::teardown_cancel_deadline(
          env,
          TEARDOWN_CANCEL_BUDGET,
        )
      },
      || {},
    )
  }

  /// [`Self::claim_for_teardown`] with its deadline, asked for only when a poll runs, and
  /// `on_busy`, called each time it finds a poll running (a test waits for it).
  fn claim_until(
    &self,
    deadline: impl FnOnce() -> std::time::Instant,
    mut on_busy: impl FnMut(),
  ) -> bool {
    use std::sync::atomic::Ordering;
    let mut deadline = Some(deadline);
    let mut until = None;
    loop {
      match self
        .state
        .compare_exchange(0, SLOT_DONE, Ordering::AcqRel, Ordering::Acquire)
      {
        Ok(_) => return true,
        // Finished or dropped: the slot is empty, take it anyway.
        Err(state) if state & SLOT_DONE != 0 => return true,
        Err(_) => on_busy(),
      }
      let until = *until.get_or_insert_with(|| {
        deadline
          .take()
          .map_or_else(std::time::Instant::now, |f| f())
      });
      if std::time::Instant::now() >= until {
        return self.stop_waiting();
      }
      std::thread::sleep(std::time::Duration::from_micros(50));
    }
  }

  /// The wait is over: gives the future to the poll that runs now (`false`), unless the slot is
  /// free or done after all, then takes it for the hook (`true`).
  fn stop_waiting(&self) -> bool {
    use std::sync::atomic::Ordering;
    let previous = self.state.fetch_or(SLOT_GAVE_UP, Ordering::AcqRel);
    // A poll that finished leaves `SLOT_BUSY | SLOT_DONE`: the future is gone, the slot is the
    // hook's. Checked before `SLOT_BUSY`, or the hook would skip the release for nothing.
    if previous & SLOT_DONE != 0 {
      return true;
    }
    if previous & SLOT_BUSY != 0 {
      return false;
    }
    // The poll returned pending meanwhile: the slot is free after all.
    self.state.fetch_or(SLOT_DONE, Ordering::AcqRel);
    true
  }

  /// Once the hook holds the slot: waits until no output of the future can still borrow the
  /// instance, that is, the future never returned ready, or the settle handed its output off.
  /// `false` when `deadline` (asked for only when it has to wait) passed first. `on_wait` is
  /// called each time it finds the output in flight (a test sets the hand-off from it).
  fn wait_for_hand_off(
    &self,
    deadline: impl FnOnce() -> std::time::Instant,
    mut on_wait: impl FnMut(),
  ) -> bool {
    use std::sync::atomic::Ordering;
    let mut deadline = Some(deadline);
    let mut until = None;
    loop {
      let state = self.state.load(Ordering::Acquire);
      if state & SLOT_READY == 0 || state & SLOT_HANDED_OFF != 0 {
        return true;
      }
      on_wait();
      let until = *until.get_or_insert_with(|| {
        deadline
          .take()
          .map_or_else(std::time::Instant::now, |f| f())
      });
      if std::time::Instant::now() >= until {
        return false;
      }
      std::thread::sleep(std::time::Duration::from_micros(50));
    }
  }
}

/// Held by the call that settles the promise with [`TaskSlot::output`]: drops the output with that
/// call when it never runs, on the same thread as without the slot.
#[cfg(all(not(feature = "noop"), not(target_family = "wasm")))]
struct QueuedOutput(std::sync::Arc<TaskSlot>);

#[cfg(all(not(feature = "noop"), not(target_family = "wasm")))]
impl Drop for QueuedOutput {
  fn drop(&mut self) {
    drop(self.0.take_output());
  }
}

/// A handle to the built-in Tokio runtime, if it is up. The read guard is released before this
/// returns: a drop run inside the runtime may need the write lock (`shutdown_async_runtime`).
/// In a build that also has `async-runtime`, it never constructs the runtime.
///
/// It never waits for the lock: it runs in an env teardown hook, and a `block_on` on another
/// thread holds a read guard for as long as its future runs, which can wait for a later step of
/// this same teardown. A `shutdown_async_runtime` queued for the write lock behind that guard
/// makes a new reader wait (std's `RwLock` lets a queued writer go first), so a blocking read
/// here deadlocks the worker's teardown and the process. While a writer holds or waits for the
/// lock, the runtime is being shut down: this returns `None`, and the future is dropped with no
/// runtime entered.
#[cfg(all(
  feature = "tokio_rt",
  not(feature = "noop"),
  not(target_family = "wasm")
))]
fn built_in_runtime_handle() -> Option<tokio::runtime::Handle> {
  #[cfg(feature = "async-runtime")]
  if !RT_CONSTRUCTED.load(Ordering::SeqCst) {
    return None;
  }
  handle_without_waiting(&RT)
}

/// The handle of the runtime in `rt`, or `None` when there is none or a reader cannot take the
/// lock now. It never waits for the lock (see [`built_in_runtime_handle`]).
#[cfg(all(
  feature = "tokio_rt",
  not(feature = "noop"),
  not(target_family = "wasm")
))]
fn handle_without_waiting(rt: &RwLock<Option<Runtime>>) -> Option<tokio::runtime::Handle> {
  let guard = rt.try_read().ok()?;
  let handle = guard.as_ref().map(|rt| rt.handle().clone());
  drop(guard);
  handle
}

/// Enters the registered custom [`AsyncRuntime`] backend for the env teardown cancel of a task
/// spawned on it ([`TaskSlot::cancel_claimed`]), which drops the task's future on the JavaScript
/// thread. The backend is read without committing a selection: the task was spawned on it, so it
/// is registered. `enter` runs here on the JavaScript thread during the env teardown, possibly
/// while the backend is shut down, which the contract lets it answer with an error. A failing or
/// panicking `enter` is contained, and the future is then dropped with no context; so is a
/// panicking guard drop. In combined `tokio_rt` builds this is the only call of `enter`.
#[cfg(all(
  feature = "async-runtime",
  not(feature = "noop"),
  not(target_family = "wasm")
))]
fn enter_backend_for_teardown() -> Option<ContainedGuard<'static>> {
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

#[cfg(all(not(feature = "noop"), not(target_family = "wasm")))]
impl crate::js_values::CancelOnTeardown for TaskSlot {
  fn cancel_on_teardown(&self, env: sys::napi_env) {
    if self.claim_for_teardown(env) {
      self.cancel_claimed(env);
    }
  }
}

#[cfg(all(not(feature = "noop"), not(target_family = "wasm")))]
impl TaskSlot {
  /// The hook's part once it holds the slot: drop the future, release the borrows, wake the
  /// task. Nothing here may unwind into the hook, an `extern "C"` callback.
  fn cancel_claimed(&self, env: sys::napi_env) {
    self.cancel_claimed_until(
      env,
      || {
        crate::bindgen_runtime::env_registration::teardown_cancel_deadline(
          env,
          TEARDOWN_CANCEL_BUDGET,
        )
      },
      || {},
    )
  }

  /// [`Self::cancel_claimed`] with the deadline and `on_wait` of its wait for the hand-off of
  /// an output (see [`Self::wait_for_hand_off`]).
  fn cancel_claimed_until(
    &self,
    env: sys::napi_env,
    deadline: impl FnOnce() -> std::time::Instant,
    on_wait: impl FnMut(),
  ) {
    // SAFETY: the caller claimed the slot.
    let (fut, waker) = unsafe { self.take() };
    // The future is Send: dropping it here is fine.
    // The drop runs synchronously on the terminating worker's JavaScript thread, and nothing
    // bounds it: a `Drop` that blocks delays `worker.terminate()` by as long as it blocks, and one
    // that waits on the terminating worker itself never returns (see `CancelOnTeardown`). The
    // teardown budget bounds only the hook's waits (for a poll on another thread, for the hand-off
    // of an output).
    // It is dropped inside the runtime it was spawned on: a drop may spawn a task (a pooled
    // connection that returns to its pool), which panics with no runtime entered. A task on the
    // built-in Tokio runtime enters it; if the runtime is already shut down, it is dropped
    // without one. A task on a custom `AsyncRuntime` backend enters it through
    // `AsyncRuntime::enter` (see `enter_backend_for_teardown`).
    crate::bindgen_runtime::catch_unwind_safely(move || {
      #[cfg(feature = "tokio_rt")]
      let on_built_in_runtime = self
        .on_built_in_runtime
        .load(std::sync::atomic::Ordering::Relaxed);
      #[cfg(feature = "tokio_rt")]
      let handle = (on_built_in_runtime && fut.is_some())
        .then(built_in_runtime_handle)
        .flatten();
      #[cfg(feature = "tokio_rt")]
      let _entered = handle.as_ref().map(|handle| handle.enter());
      // Declared after `_entered`: dropped before it, right after the future.
      #[cfg(feature = "async-runtime")]
      let _backend_entered = {
        #[cfg(feature = "tokio_rt")]
        let on_backend = !on_built_in_runtime;
        #[cfg(not(feature = "tokio_rt"))]
        let on_backend = true;
        (on_backend && fut.is_some())
          .then(enter_backend_for_teardown)
          .flatten()
      };
      drop(fut);
    });
    // A future that returned ready left its output to the task, which settles it on its thread:
    // the output may still borrow the instance (`&self` in the output of an `async fn(&self)`)
    // until the settle hands it off. Wait for that, within the env's teardown budget.
    // When the budget runs out first, the borrows stay held: the callback drops unrun with the
    // last clone of the deferred (its borrows are abandoned, the instance is kept, leaked), as for
    // a poll the hook gave up on.
    if self.wait_for_hand_off(deadline, on_wait) {
      // A queued output is still in the slot: the env is going away, so its call never runs. Drop
      // it first, because the release below can free the instance it borrows.
      let output = self.take_output();
      crate::bindgen_runtime::catch_unwind_safely(move || drop(output));
      // Nothing holds the borrows now: release them with the live env, as a settle would. Gone
      // when every clone of the deferred dropped: the callback dropped with the last one.
      let finalize = self.finalize.upgrade().and_then(|slot| {
        slot
          .write()
          .unwrap_or_else(std::sync::PoisonError::into_inner)
          .take()
      });
      if let Some(finalize) = finalize {
        crate::bindgen_runtime::catch_unwind_safely(move || finalize(env));
      }
    }
    // Lets the task finish (its next poll finds the slot done) instead of staying parked. The
    // waker comes from the executor, a custom one too, and may panic.
    if let Some(waker) = waker {
      crate::bindgen_runtime::catch_unwind_safely(move || waker.wake());
    }
  }
}

/// The future a task polls: the erased future itself, or, for a generated `#[napi] async fn`
/// call, its [`TaskSlot`].
#[cfg(not(feature = "noop"))]
struct TaskFuture {
  fut: Option<ErasedFuture>,
  #[cfg(not(target_family = "wasm"))]
  slot: Option<std::sync::Arc<TaskSlot>>,
}

#[cfg(not(feature = "noop"))]
const TASK_CANCELLED_BY_TEARDOWN_ERROR: &str = "task was cancelled by env teardown";

#[cfg(not(feature = "noop"))]
fn task_cancelled_output() -> ErasedOutput {
  Err((
    Error::new(crate::Status::Cancelled, TASK_CANCELLED_BY_TEARDOWN_ERROR),
    None,
  ))
}

#[cfg(not(feature = "noop"))]
impl Future for TaskFuture {
  type Output = ErasedOutput;

  fn poll(
    mut self: std::pin::Pin<&mut Self>,
    cx: &mut std::task::Context<'_>,
  ) -> std::task::Poll<ErasedOutput> {
    #[cfg(not(target_family = "wasm"))]
    if let Some(slot) = self.slot.as_deref() {
      return poll_task_slot(slot, cx);
    }
    match self.fut.as_mut() {
      Some(fut) => fut.as_mut().poll(cx),
      None => std::task::Poll::Ready(task_cancelled_output()),
    }
  }
}

/// Drops the future in the slot and marks it done if a poll or a drop of it unwinds.
#[cfg(all(not(feature = "noop"), not(target_family = "wasm")))]
struct BusyGuard<'a>(Option<&'a TaskSlot>);

#[cfg(all(not(feature = "noop"), not(target_family = "wasm")))]
impl Drop for BusyGuard<'_> {
  fn drop(&mut self) {
    if let Some(slot) = self.0.take() {
      // SAFETY: this thread set `SLOT_BUSY`.
      let (fut, waker) = unsafe { slot.take() };
      // Both drops are contained, so the slot is always marked done, also while a poll panic
      // unwinds through this guard.
      crate::bindgen_runtime::catch_unwind_safely(move || drop(fut));
      crate::bindgen_runtime::catch_unwind_safely(move || drop(waker));
      slot
        .state
        .fetch_or(SLOT_DONE, std::sync::atomic::Ordering::AcqRel);
    }
  }
}

#[cfg(all(not(feature = "noop"), not(target_family = "wasm")))]
fn poll_task_slot(
  slot: &TaskSlot,
  cx: &mut std::task::Context<'_>,
) -> std::task::Poll<ErasedOutput> {
  use std::sync::atomic::Ordering;
  if slot
    .state
    .compare_exchange(0, SLOT_BUSY, Ordering::AcqRel, Ordering::Acquire)
    .is_err()
  {
    // Done, or taken by the teardown hook.
    return std::task::Poll::Ready(task_cancelled_output());
  }
  let mut guard = BusyGuard(Some(slot));
  // SAFETY: this thread set `SLOT_BUSY`.
  let fut = unsafe { &mut *slot.fut.get() };
  let Some(inner) = fut.as_mut() else {
    return std::task::Poll::Ready(task_cancelled_output());
  };
  let poll = inner.as_mut().poll(cx);
  if poll.is_ready() {
    // Before the slot is done: a hook that finds it done then waits for the hand-off of the
    // output (see `TaskSlot::wait_for_hand_off`).
    slot.state.fetch_or(SLOT_READY, Ordering::AcqRel);
    // The guard drops the finished future, then marks the slot done.
    drop(guard);
    return poll;
  }
  // SAFETY: this thread set `SLOT_BUSY`.
  let waker = unsafe { &mut *slot.waker.get() };
  if !waker.as_ref().is_some_and(|w| w.will_wake(cx.waker())) {
    *waker = Some(cx.waker().clone());
  }
  if slot
    .state
    .compare_exchange(SLOT_BUSY, 0, Ordering::AcqRel, Ordering::Acquire)
    .is_ok()
  {
    guard.0 = None;
    return std::task::Poll::Pending;
  }
  // The teardown hook stopped waiting for this poll: the guard drops the future here.
  drop(guard);
  std::task::Poll::Ready(task_cancelled_output())
}

#[cfg(not(feature = "noop"))]
impl Drop for TaskFuture {
  fn drop(&mut self) {
    // The task is dropped unfinished (a runtime shutdown): drop its future now, before the
    // deferred, as `fut_then_settle` requires, and not when the hook drops its `Arc`.
    #[cfg(not(target_family = "wasm"))]
    if let Some(slot) = self.slot.take() {
      if slot
        .state
        .compare_exchange(
          0,
          SLOT_BUSY,
          std::sync::atomic::Ordering::AcqRel,
          std::sync::atomic::Ordering::Acquire,
        )
        .is_ok()
      {
        drop(BusyGuard(Some(&slot)));
      }
    }
  }
}

#[cfg(all(
  test,
  feature = "tokio_rt",
  not(feature = "noop"),
  not(target_family = "wasm")
))]
mod teardown_runtime_handle_tests {
  use std::sync::{mpsc, Arc, RwLock};
  use std::time::Duration;

  use super::*;

  /// The env teardown hook reads the runtime handle while a `block_on` on another thread holds a
  /// read guard and a `shutdown_async_runtime` waits for the write lock behind it. The `block_on`
  /// can wait for a later step of that teardown, so a read that queues behind the writer would
  /// deadlock the worker's teardown and the process.
  #[test]
  fn does_not_wait_behind_a_queued_writer() {
    let rt = Arc::new(RwLock::new(Some(
      tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap(),
    )));
    // The `block_on`: it holds a read guard until the test releases it, or for 10 s, so a
    // regression fails the test instead of hanging it.
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let (held_tx, held_rx) = mpsc::channel::<()>();
    let reader = {
      let rt = Arc::clone(&rt);
      std::thread::spawn(move || {
        let _guard = rt.read().unwrap();
        held_tx.send(()).unwrap();
        let _ = release_rx.recv_timeout(Duration::from_secs(10));
      })
    };
    held_rx.recv().unwrap();
    // The `shutdown_async_runtime`: queued for the write lock behind the reader.
    let writer = {
      let rt = Arc::clone(&rt);
      std::thread::spawn(move || drop(rt.write().unwrap().take()))
    };
    let queued_by = std::time::Instant::now() + Duration::from_secs(10);
    while rt.try_read().is_ok() {
      assert!(
        std::time::Instant::now() < queued_by,
        "the writer never queued"
      );
      std::thread::sleep(Duration::from_millis(1));
    }
    // The teardown hook.
    let (done_tx, done_rx) = mpsc::channel();
    let hook = {
      let rt = Arc::clone(&rt);
      std::thread::spawn(move || done_tx.send(handle_without_waiting(&rt).is_some()).unwrap())
    };
    let result = done_rx.recv_timeout(Duration::from_secs(2));
    release_tx.send(()).unwrap();
    reader.join().unwrap();
    writer.join().unwrap();
    hook.join().unwrap();
    assert_eq!(
      result,
      Ok(false),
      "the handle read waited behind the queued writer"
    );
  }
}

#[cfg(all(test, not(feature = "noop"), not(target_family = "wasm")))]
mod task_slot_tests {
  use std::pin::Pin;
  use std::ptr;
  use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
  use std::sync::{mpsc, Arc, Mutex, RwLock};
  use std::task::{Context, Poll, Wake, Waker};
  use std::time::Duration;

  use super::*;
  use crate::js_values::CancelOnTeardown;

  /// Counts its drops and the thread it was dropped on.
  struct DropLog(Arc<Mutex<Vec<std::thread::ThreadId>>>);

  impl Drop for DropLog {
    fn drop(&mut self) {
      self.0.lock().unwrap().push(std::thread::current().id());
    }
  }

  struct CountWake(AtomicUsize);

  impl Wake for CountWake {
    fn wake(self: Arc<Self>) {
      self.0.fetch_add(1, Ordering::SeqCst);
    }
  }

  /// A slot whose future stays pending, with a settle-time callback that counts its runs. The
  /// slot only points to the callback: like the deferred, `Slot` owns it.
  struct Slot {
    slot: Arc<TaskSlot>,
    _finalize: FinalizeCallback,
  }

  impl std::ops::Deref for Slot {
    type Target = Arc<TaskSlot>;
    fn deref(&self) -> &Arc<TaskSlot> {
      &self.slot
    }
  }

  fn slot_with(fut: impl Future<Output = ()> + Send + 'static) -> (Slot, Arc<AtomicUsize>) {
    let finalized = Arc::new(AtomicUsize::new(0));
    let counter = finalized.clone();
    let callback: Box<dyn FnOnce(sys::napi_env)> = Box::new(move |_| {
      counter.fetch_add(1, Ordering::SeqCst);
    });
    #[allow(clippy::arc_with_non_send_sync)]
    let finalize: FinalizeCallback = Arc::new(RwLock::new(Some(callback)));
    let erased: ErasedFuture = Box::pin(async move {
      fut.await;
      Err((Error::from_reason("unreachable"), None))
    });
    let slot = Arc::new(TaskSlot {
      state: std::sync::atomic::AtomicU8::new(0),
      fut: std::cell::UnsafeCell::new(Some(erased)),
      waker: std::cell::UnsafeCell::new(None),
      output: std::sync::Mutex::new(None),
      finalize: Arc::downgrade(&finalize),
      #[cfg(feature = "tokio_rt")]
      on_built_in_runtime: std::sync::atomic::AtomicBool::new(true),
    });
    (
      Slot {
        slot,
        _finalize: finalize,
      },
      finalized,
    )
  }

  fn task(slot: &Arc<TaskSlot>) -> TaskFuture {
    TaskFuture {
      fut: None,
      slot: Some(slot.clone()),
    }
  }

  #[test]
  fn teardown_drops_an_idle_future_then_releases_and_wakes() {
    let drops = Arc::new(Mutex::new(Vec::new()));
    let log = DropLog(drops.clone());
    let (slot, finalized) = slot_with(async move {
      let _log = log;
      std::future::pending::<()>().await
    });
    let mut task = task(&slot);
    let wakes = Arc::new(CountWake(AtomicUsize::new(0)));
    let waker = Waker::from(wakes.clone());
    let mut cx = Context::from_waker(&waker);
    assert!(Pin::new(&mut task).poll(&mut cx).is_pending());

    slot.cancel_on_teardown(ptr::null_mut());
    assert_eq!(*drops.lock().unwrap(), [std::thread::current().id()]);
    assert_eq!(finalized.load(Ordering::SeqCst), 1);
    assert_eq!(wakes.0.load(Ordering::SeqCst), 1);
    // The woken task finishes as cancelled; the future is not touched again.
    assert!(matches!(
      Pin::new(&mut task).poll(&mut cx),
      Poll::Ready(Err(_))
    ));
    drop(task);
    assert_eq!(drops.lock().unwrap().len(), 1);
  }

  #[test]
  fn teardown_takes_a_slot_whose_poll_finished_at_the_deadline() {
    let (slot, _) = slot_with(std::future::pending::<()>());
    // A poll that returned ready leaves `SLOT_BUSY | SLOT_DONE`: the future is gone.
    slot.state.store(SLOT_BUSY | SLOT_DONE, Ordering::SeqCst);
    assert!(slot.stop_waiting());
    // A poll that still runs keeps the future.
    let (slot, _) = slot_with(std::future::pending::<()>());
    slot.state.store(SLOT_BUSY, Ordering::SeqCst);
    assert!(!slot.stop_waiting());
    assert_eq!(slot.state.load(Ordering::SeqCst), SLOT_BUSY | SLOT_GAVE_UP);
    // A free slot is taken.
    let (slot, _) = slot_with(std::future::pending::<()>());
    assert!(slot.stop_waiting());
    assert_eq!(slot.state.load(Ordering::SeqCst), SLOT_GAVE_UP | SLOT_DONE);
  }

  #[test]
  fn teardown_waits_for_a_poll_on_another_thread() {
    let drops = Arc::new(Mutex::new(Vec::new()));
    let log = DropLog(drops.clone());
    let (entered_tx, entered_rx) = mpsc::channel();
    let release = Arc::new(AtomicBool::new(false));
    let release_in_poll = release.clone();
    let (slot, finalized) = slot_with(async move {
      let _log = log;
      std::future::poll_fn(move |_| {
        let _ = entered_tx.send(());
        while !release_in_poll.load(Ordering::SeqCst) {
          std::thread::sleep(Duration::from_millis(1));
        }
        Poll::<()>::Pending
      })
      .await
    });
    let mut task = task(&slot);
    let poller = std::thread::spawn(move || {
      let mut cx = Context::from_waker(Waker::noop());
      let first = Pin::new(&mut task).poll(&mut cx).is_pending();
      (first, task)
    });
    entered_rx.recv().unwrap();
    // The poll returns only once the hook found it running. The long wait stands for "until the
    // poll returns": a slow machine must not turn this into the give-up case.
    let mut saw_busy = false;
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    assert!(slot.claim_until(
      || deadline,
      || {
        if !saw_busy {
          saw_busy = true;
          release.store(true, Ordering::SeqCst);
        }
      }
    ));
    assert!(saw_busy);
    slot.cancel_claimed(ptr::null_mut());
    // The poll returned the future to the slot, and the hook dropped it here.
    assert_eq!(*drops.lock().unwrap(), [std::thread::current().id()]);
    assert_eq!(finalized.load(Ordering::SeqCst), 1);
    let (first, task) = poller.join().unwrap();
    assert!(first);
    drop(task);
    assert_eq!(drops.lock().unwrap().len(), 1);
  }

  #[test]
  fn teardown_gives_up_on_a_poll_that_does_not_return() {
    let drops = Arc::new(Mutex::new(Vec::new()));
    let log = DropLog(drops.clone());
    let (entered_tx, entered_rx) = mpsc::channel();
    let release = Arc::new(AtomicBool::new(false));
    let release_in_poll = release.clone();
    let (slot, finalized) = slot_with(async move {
      let _log = log;
      std::future::poll_fn(move |_| {
        let _ = entered_tx.send(());
        while !release_in_poll.load(Ordering::SeqCst) {
          std::thread::sleep(Duration::from_millis(1));
        }
        Poll::<()>::Pending
      })
      .await
    });
    let mut task = task(&slot);
    let poller = std::thread::spawn(move || {
      let mut cx = Context::from_waker(Waker::noop());
      let poll = Pin::new(&mut task).poll(&mut cx);
      (
        matches!(poll, Poll::Ready(Err(_))),
        std::thread::current().id(),
      )
    });
    entered_rx.recv().unwrap();
    slot.cancel_on_teardown(ptr::null_mut());
    // Gave up: the borrows stay held, the future alive.
    assert!(drops.lock().unwrap().is_empty());
    assert_eq!(finalized.load(Ordering::SeqCst), 0);
    release.store(true, Ordering::SeqCst);
    let (cancelled, poller_thread) = poller.join().unwrap();
    // The poll dropped the future when it returned, on its thread.
    assert!(cancelled);
    assert_eq!(*drops.lock().unwrap(), [poller_thread]);
    assert_eq!(finalized.load(Ordering::SeqCst), 0);
  }

  /// A waker whose `wake` panics, or whose drop panics when it is the last one.
  struct PanickingWake {
    on_wake: bool,
  }

  impl Wake for PanickingWake {
    fn wake(self: Arc<Self>) {
      if self.on_wake {
        panic!("executor wake panicked");
      }
    }
  }

  impl Drop for PanickingWake {
    fn drop(&mut self) {
      if !self.on_wake {
        panic!("executor waker drop panicked");
      }
    }
  }

  #[test]
  fn teardown_contains_a_panicking_wake() {
    let (slot, finalized) = slot_with(std::future::pending::<()>());
    let mut task = task(&slot);
    let waker = Waker::from(Arc::new(PanickingWake { on_wake: true }));
    assert!(Pin::new(&mut task)
      .poll(&mut Context::from_waker(&waker))
      .is_pending());
    // Would unwind into the `extern "C"` hook, and abort.
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
      slot.cancel_on_teardown(ptr::null_mut())
    }));
    assert!(result.is_ok());
    assert_eq!(finalized.load(Ordering::SeqCst), 1);
  }

  #[test]
  fn a_panicking_waker_drop_still_marks_the_slot_done() {
    let drops = Arc::new(Mutex::new(Vec::new()));
    let log = DropLog(drops.clone());
    let (slot, _) = slot_with(async move {
      let _log = log;
      std::future::pending::<()>().await
    });
    let mut task = task(&slot);
    let waker = Waker::from(Arc::new(PanickingWake { on_wake: false }));
    assert!(Pin::new(&mut task)
      .poll(&mut Context::from_waker(&waker))
      .is_pending());
    // The slot now holds the last waker.
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || drop(waker)));
    assert!(result.is_ok());
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || drop(task)));
    assert!(result.is_ok());
    assert_eq!(drops.lock().unwrap().len(), 1);
    assert_ne!(slot.state.load(Ordering::SeqCst) & SLOT_DONE, 0);
  }

  /// The hooks of one env teardown share one budget: 8 stuck polls make it wait about one
  /// budget, not 8. Every hook gives up, and the stuck polls keep their futures.
  #[test]
  fn stuck_polls_of_one_env_share_one_budget() {
    const K: usize = 8;
    let env = 0x6000usize as sys::napi_env;
    let registration = crate::bindgen_runtime::env_registration::register_for_test(env);
    let release = Arc::new(AtomicBool::new(false));
    let mut slots = Vec::new();
    let mut pollers = Vec::new();
    for _ in 0..K {
      let (entered_tx, entered_rx) = mpsc::channel();
      let release_in_poll = release.clone();
      let (slot, finalized) = slot_with(async move {
        std::future::poll_fn(move |_| {
          let _ = entered_tx.send(());
          while !release_in_poll.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(1));
          }
          Poll::<()>::Pending
        })
        .await
      });
      let mut task = task(&slot);
      pollers.push(std::thread::spawn(move || {
        let mut cx = Context::from_waker(Waker::noop());
        matches!(Pin::new(&mut task).poll(&mut cx), Poll::Ready(Err(_)))
      }));
      entered_rx.recv().unwrap();
      slots.push((slot, finalized));
    }
    let start = std::time::Instant::now();
    for (slot, _) in &slots {
      slot.cancel_on_teardown(env);
    }
    let waited = start.elapsed();
    release.store(true, Ordering::SeqCst);
    for poller in pollers {
      // Each poll found the hook gone and dropped its future.
      assert!(poller.join().unwrap());
    }
    crate::bindgen_runtime::env_registration::unregister_for_test(registration);
    for (_, finalized) in &slots {
      assert_eq!(finalized.load(Ordering::SeqCst), 0);
    }
    assert!(waited >= TEARDOWN_CANCEL_BUDGET, "{waited:?}");
    // K budgets would be 800 ms.
    assert!(waited < TEARDOWN_CANCEL_BUDGET * 4, "{waited:?}");
  }

  #[test]
  fn a_dropped_task_drops_its_future_at_once() {
    let drops = Arc::new(Mutex::new(Vec::new()));
    let log = DropLog(drops.clone());
    let (slot, finalized) = slot_with(async move {
      let _log = log;
      std::future::pending::<()>().await
    });
    let mut task = task(&slot);
    let mut cx = Context::from_waker(Waker::noop());
    assert!(Pin::new(&mut task).poll(&mut cx).is_pending());
    drop(task);
    // Not when the hook's `Arc` goes: the deferred drops after the task.
    assert_eq!(drops.lock().unwrap().len(), 1);
    // A later teardown finds the slot empty, and releases the borrows.
    slot.cancel_on_teardown(ptr::null_mut());
    assert_eq!(drops.lock().unwrap().len(), 1);
    assert_eq!(finalized.load(Ordering::SeqCst), 1);
  }

  /// A slot whose future returned ready, and that output, which the settle has not handed off
  /// yet: the hook finds the slot done.
  fn ready_slot() -> (Slot, Arc<AtomicUsize>, Poll<ErasedOutput>) {
    let (slot, finalized) = slot_with(std::future::ready(()));
    let mut task = task(&slot);
    let output = Pin::new(&mut task).poll(&mut Context::from_waker(Waker::noop()));
    assert!(output.is_ready());
    assert_eq!(
      slot.state.load(Ordering::SeqCst),
      SLOT_BUSY | SLOT_READY | SLOT_DONE
    );
    let no_deadline = || -> std::time::Instant { unreachable!("the slot is done: no wait") };
    assert!(slot.claim_until(no_deadline, || unreachable!("no poll runs")));
    (slot, finalized, output)
  }

  #[test]
  fn teardown_releases_after_the_output_of_a_ready_future_is_handed_off() {
    let (slot, finalized, output) = ready_slot();
    let mut waits = 0;
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    slot.cancel_claimed_until(
      ptr::null_mut(),
      || deadline,
      || {
        waits += 1;
        // The output may still borrow the instance: nothing is released yet.
        assert_eq!(finalized.load(Ordering::SeqCst), 0);
        // The settle queues (or drops) the output.
        slot.state.fetch_or(SLOT_HANDED_OFF, Ordering::SeqCst);
      },
    );
    assert_eq!(waits, 1);
    assert_eq!(finalized.load(Ordering::SeqCst), 1);
    drop(output);

    // Handed off before the hook came: released at once.
    let (slot, finalized, output) = ready_slot();
    drop(output);
    slot.state.fetch_or(SLOT_HANDED_OFF, Ordering::SeqCst);
    slot.cancel_claimed_until(
      ptr::null_mut(),
      || -> std::time::Instant { unreachable!("handed off: no wait") },
      || unreachable!("handed off: no wait"),
    );
    assert_eq!(finalized.load(Ordering::SeqCst), 1);
  }

  #[test]
  fn teardown_leaves_the_borrows_held_when_the_hand_off_misses_the_budget() {
    let (slot, finalized, output) = ready_slot();
    let mut waits = 0;
    // The budget is spent: the hook does not wait, and does not release.
    slot.cancel_claimed_until(ptr::null_mut(), std::time::Instant::now, || waits += 1);
    assert_eq!(waits, 1);
    assert_eq!(finalized.load(Ordering::SeqCst), 0);
    drop(output);
  }

  /// A finished slot whose output is queued to JavaScript: the settle handed it off.
  struct Queued {
    slot: Slot,
    finalized: Arc<AtomicUsize>,
    /// What the threadsafe function would call.
    call: ErasedSettle,
    converted: Arc<AtomicUsize>,
    /// The thread of each drop of the output, and how often the borrows were released before it.
    drops: Arc<Mutex<Vec<(std::thread::ThreadId, usize)>>>,
  }

  impl Queued {
    fn drops(&self) -> Vec<(std::thread::ThreadId, usize)> {
      self.drops.lock().unwrap().clone()
    }
  }

  fn queued_slot() -> Queued {
    struct Output {
      finalized: Arc<AtomicUsize>,
      drops: Arc<Mutex<Vec<(std::thread::ThreadId, usize)>>>,
    }
    impl Drop for Output {
      fn drop(&mut self) {
        let released = self.finalized.load(Ordering::SeqCst);
        let mut drops = self.drops.lock().unwrap();
        drops.push((std::thread::current().id(), released));
      }
    }
    let (slot, finalized, _) = ready_slot();
    let converted = Arc::new(AtomicUsize::new(0));
    let drops = Arc::new(Mutex::new(Vec::new()));
    let output = Output {
      finalized: finalized.clone(),
      drops: drops.clone(),
    };
    let conversions = converted.clone();
    let call = slot.queue_output(Box::new(move |_| {
      let _output = output;
      conversions.fetch_add(1, Ordering::SeqCst);
      Ok(ptr::null_mut())
    }));
    slot.state.fetch_or(SLOT_HANDED_OFF, Ordering::SeqCst);
    Queued {
      slot,
      finalized,
      call,
      converted,
      drops,
    }
  }

  #[test]
  fn teardown_drops_a_queued_output_before_it_releases() {
    let queued = queued_slot();
    assert!(queued.drops().is_empty());
    queued.slot.cancel_on_teardown(ptr::null_mut());
    // The release can free the instance the output borrows: the output goes first.
    let this_thread = std::thread::current().id();
    assert_eq!(queued.drops(), [(this_thread, 0)]);
    assert_eq!(queued.finalized.load(Ordering::SeqCst), 1);
    // The queued call finds nothing left to convert.
    assert!((queued.call)(ptr::null_mut()).is_err());
    assert_eq!(queued.converted.load(Ordering::SeqCst), 0);
    assert_eq!(queued.drops.lock().unwrap().len(), 1);
  }

  #[test]
  fn teardown_releases_after_a_panicking_drop_of_a_queued_output() {
    struct PanickingDrop;
    impl Drop for PanickingDrop {
      fn drop(&mut self) {
        panic!("output drop");
      }
    }
    let (slot, finalized, _) = ready_slot();
    let output = PanickingDrop;
    let call = slot.queue_output(Box::new(move |_| {
      let _output = output;
      Ok(ptr::null_mut())
    }));
    slot.state.fetch_or(SLOT_HANDED_OFF, Ordering::SeqCst);
    slot.cancel_on_teardown(ptr::null_mut());
    assert_eq!(finalized.load(Ordering::SeqCst), 1);
    drop(call);
  }

  #[test]
  fn a_queued_output_goes_with_its_call() {
    // The call runs: it converts the output, and leaves nothing for the hook.
    let queued = queued_slot();
    assert!((queued.call)(ptr::null_mut()).is_ok());
    assert_eq!(queued.converted.load(Ordering::SeqCst), 1);
    assert_eq!(queued.drops.lock().unwrap().len(), 1);
    queued.slot.cancel_on_teardown(ptr::null_mut());
    assert_eq!(queued.finalized.load(Ordering::SeqCst), 1);
    assert_eq!(queued.drops.lock().unwrap().len(), 1);

    // The call drops without running (the env already refused it): the output drops with it, on
    // the same thread, and not when the slot goes.
    let Queued {
      slot: _slot,
      call,
      converted,
      drops,
      ..
    } = queued_slot();
    let dropper = std::thread::spawn(move || {
      drop(call);
      std::thread::current().id()
    });
    let dropper = dropper.join().unwrap();
    assert_eq!(drops.lock().unwrap().as_slice(), [(dropper, 0)]);
    assert_eq!(converted.load(Ordering::SeqCst), 0);
  }
}

/// Shared future → Promise bridge behind [`execute_tokio_future`] and
/// [`execute_tokio_future_with_finalize_callback`]: erases the future (see [`erase_future`]) and
/// hands it to [`execute_erased_future`].
#[cfg(not(feature = "noop"))]
pub(crate) fn execute_future_impl<
  Data: 'static + Send,
  Fut: 'static + Send + Future<Output = std::result::Result<Data, impl Into<Error>>>,
  Resolver: 'static + FnOnce(sys::napi_env, Data) -> Result<sys::napi_value>,
>(
  env: sys::napi_env,
  fut: Fut,
  resolver: Resolver,
  finalize_callback: Option<Box<dyn FnOnce(sys::napi_env)>>,
) -> Result<(sys::napi_value, FinalizeCallback)> {
  execute_erased_future(env, erase_future(fut, resolver), finalize_callback)
}

/// The non-generic body of [`execute_future_impl`].
///
/// Routing:
/// 1. a deferred duplicate/late registration error rejects the promise (loud misconfiguration),
/// 2. a registered custom [`AsyncRuntime`] backend receives the work as an [`AsyncRuntimeTask`],
/// 3. otherwise the built-in Tokio runtime is used (combined and `tokio_rt`-only builds); in a
///    pure `async-runtime` build the promise rejects with a missing-backend error instead.
#[cfg(not(feature = "noop"))]
fn execute_erased_future(
  env: sys::napi_env,
  fut: ErasedFuture,
  finalize_callback: Option<Box<dyn FnOnce(sys::napi_env)>>,
) -> Result<(sys::napi_value, FinalizeCallback)> {
  let env = Env::from_raw(env);
  // A task's deferred: dropped unsettled once its promise was handed to JavaScript, the promise
  // is rejected (see `JsDeferred`).
  let (mut deferred, promise) = JsDeferred::new_task(&env)?;
  // Generated `async fn` callbacks already pass a finalize callback that releases their
  // borrow scope. A synchronous callback returning an `AsyncBlock` defers its borrow scope
  // around the return-value conversion instead: `AsyncBlock::to_napi_value` claims it and
  // writes the release into the returned slot, so unrelated futures spawned inside the
  // callback body can never claim a scope that is not theirs.
  #[cfg(not(target_family = "wasm"))]
  let cancel_on_teardown = finalize_callback.is_some();
  deferred.set_finalize_callback(finalize_callback);
  let promise_value = promise.0.value;
  let finalize_slot = deferred.finalize_callback_handle();

  // Only a generated `async fn` call passes a settle-time callback: its future may borrow
  // `#[napi]` class instances, so env teardown cancels it before their finalizers run (#3748).
  #[cfg(all(feature = "tokio_rt", not(target_family = "wasm")))]
  let mut task_slot: Option<std::sync::Arc<TaskSlot>> = None;
  // The settle below marks the hand-off of the output in it (see `TaskSlot::wait_for_hand_off`).
  #[cfg(not(target_family = "wasm"))]
  let mut hand_off_slot: Option<std::sync::Arc<TaskSlot>> = None;
  #[cfg(not(target_family = "wasm"))]
  let fut = if cancel_on_teardown {
    let slot = std::sync::Arc::new(TaskSlot {
      state: std::sync::atomic::AtomicU8::new(0),
      fut: std::cell::UnsafeCell::new(Some(fut)),
      waker: std::cell::UnsafeCell::new(None),
      output: std::sync::Mutex::new(None),
      finalize: std::sync::Arc::downgrade(&finalize_slot),
      #[cfg(feature = "tokio_rt")]
      on_built_in_runtime: std::sync::atomic::AtomicBool::new(false),
    });
    deferred.cancel_on_teardown(slot.clone());
    hand_off_slot = Some(slot.clone());
    #[cfg(feature = "tokio_rt")]
    {
      task_slot = Some(slot.clone());
    }
    TaskFuture {
      fut: None,
      slot: Some(slot),
    }
  } else {
    TaskFuture {
      fut: Some(fut),
      slot: None,
    }
  };
  #[cfg(target_family = "wasm")]
  let fut = TaskFuture { fut: Some(fut) };

  // Past the wasm environment cleanup barrier the runtime is gone for good: the custom backend
  // has been shut down and, on the built-in Tokio path, `RT` has been drained (where `spawn`
  // would `.expect` on the empty slot and trap the instance). Reject rather than dispatch, so a
  // call made from a JavaScript callback that runs during disposal gets a defined, settled
  // promise instead of one that is stranded when `Context.destroy()` arrives. The rejection goes
  // through the ordinary settle path: made on this thread outside the barrier it is queued and
  // therefore counted, so the loader's drain waits for it and it reaches JavaScript before the
  // environment is destroyed.
  #[cfg(all(target_family = "wasm", not(feature = "noop")))]
  if wasm_env_disposing() {
    deferred.reject(Error::new(
      crate::Status::Cancelled,
      WASM_ENV_DISPOSING_ERROR,
    ));
    return Ok((promise_value, finalize_slot.clone()));
  }

  #[cfg(feature = "async-runtime")]
  if let Some(reason) = ASYNC_RUNTIME_REGISTRY.deferred_registration_error() {
    deferred.reject(Error::new(crate::Status::GenericFailure, reason));
    return Ok((promise_value, finalize_slot.clone()));
  }

  #[cfg(all(feature = "async-runtime", not(feature = "tokio_rt")))]
  if ASYNC_RUNTIME_REGISTRY.commit_selection(false).is_none() {
    // Pure `async-runtime` build with no registered backend: reject rather than hang. The
    // selection is deliberately NOT frozen, so a later registration can still succeed.
    deferred.reject(Error::new(
      crate::Status::GenericFailure,
      MISSING_RUNTIME_BACKEND_ERROR,
    ));
    return Ok((promise_value, finalize_slot.clone()));
  }

  #[cfg(feature = "async-runtime")]
  let deferred_for_cancel = deferred.clone();
  #[cfg(all(
    feature = "tokio_rt",
    any(
      all(target_family = "wasm", not(target_os = "emscripten"), tokio_unstable),
      napi_emscripten_hosted_tokio,
      not(target_family = "wasm")
    )
  ))]
  let deferred_for_panic = deferred.clone();
  #[cfg(all(
    feature = "tokio_rt",
    target_family = "wasm",
    not(any(
      all(not(target_os = "emscripten"), tokio_unstable),
      napi_emscripten_hosted_tokio
    ))
  ))]
  let deferred_for_threadless = deferred.clone();

  // `fut` drops before `deferred` however the task ends (see `fut_then_settle`).
  let inner = fut_then_settle(fut, deferred, move |output, deferred| {
    match output {
      Ok(settle) => {
        // While it is queued, the env teardown hook can still reach it.
        #[cfg(not(target_family = "wasm"))]
        let settle = match &hand_off_slot {
          Some(slot) => slot.queue_output(settle),
          None => settle,
        };
        deferred.resolve(move |env| {
          settle(env.raw()).map(|v| unsafe { Unknown::from_raw_unchecked(env.raw(), v) })
        })
      }
      Err((e, unused_resolver)) => {
        deferred.reject(e);
        // After the rejection is queued, so that a panic in its drop does not replace the error.
        drop(unused_resolver);
      }
    }
    // The output is queued to JavaScript or dropped: the env teardown hook may drop it, if it is
    // still queued, and release the borrows it could hold.
    #[cfg(not(target_family = "wasm"))]
    if let Some(slot) = hand_off_slot {
      slot
        .state
        .fetch_or(SLOT_HANDED_OFF, std::sync::atomic::Ordering::AcqRel);
    }
  });

  #[cfg(feature = "async-runtime")]
  if let Some(backend) = ASYNC_RUNTIME_REGISTRY.commit_selection(cfg!(feature = "tokio_rt")) {
    // Module-export hooks can dispatch here before `start_async_runtime` runs; make sure the
    // backend received its `start()` before its first task.
    ASYNC_RUNTIME_REGISTRY.ensure_started(backend);
    let task = AsyncRuntimeTask::new(
      Box::pin(inner),
      Box::new(move |error| deferred_for_cancel.reject(error)),
    );
    match catch_unwind(AssertUnwindSafe(|| backend.spawn(task))) {
      Ok(Ok(())) => {}
      Ok(Err(rejection)) => {
        // The backend declined and handed the task back untouched: settle the promise
        // with the diagnostic instead of leaving it pending.
        let (task, error) = rejection.into_parts();
        task.reject_with(error);
      }
      // The hook panicked. The task's `Drop` during unwinding already fired the
      // cancellation path unless the future had settled first (first poll commits
      // ownership), so there is nothing left to settle here — only the payload to dispose
      // of without letting a panicking payload `Drop` unwind into the extern "C" trampoline.
      Err(payload) => drop_contained(payload),
    }
    return Ok((promise_value, finalize_slot.clone()));
  }

  #[cfg(feature = "tokio_rt")]
  {
    #[cfg(any(
      all(target_family = "wasm", not(target_os = "emscripten"), tokio_unstable),
      napi_emscripten_hosted_tokio,
      not(target_family = "wasm")
    ))]
    async fn forward_join_panic<
      Data: crate::bindgen_prelude::ToNapiValue,
      Resolver: FnOnce(Env) -> Result<Data>,
    >(
      jh: tokio::task::JoinHandle<()>,
      deferred: JsDeferred<Data, Resolver>,
    ) {
      if let Err(err) = jh.await {
        if let Ok(reason) = err.try_into_panic() {
          if let Some(s) = reason.downcast_ref::<&str>() {
            deferred.reject(Error::new(crate::Status::GenericFailure, s));
          } else {
            deferred.reject(Error::new(
              crate::Status::GenericFailure,
              "Panic in async function",
            ));
          }
        }
      }
    }

    #[cfg(any(
      all(target_family = "wasm", not(target_os = "emscripten"), tokio_unstable),
      not(target_family = "wasm")
    ))]
    {
      // The same refusal as `spawn`, before `RT` is touched (see there).
      #[cfg(target_family = "wasm")]
      if wasm_env_disposing() {
        refuse_tokio_helper_during_wasm_env_disposal("spawn");
      }
      // Both spawns under ONE read guard: `shutdown_async_runtime` takes the runtime under the
      // write lock, so once `inner` is accepted the watcher spawn cannot fail. With two guards a
      // shutdown on another thread could slip between them: the watcher spawn panicked,
      // JavaScript got an exception instead of the promise, and `inner`, dropped later on a
      // worker, rejected the promise no one held (an unhandled rejection).
      let guard = RT.read().ok();
      let rt = guard
        .as_ref()
        .and_then(|rt| rt.as_ref())
        .expect("Access tokio runtime failed in spawn");
      #[cfg(not(target_family = "wasm"))]
      if let Some(slot) = &task_slot {
        slot
          .on_built_in_runtime
          .store(true, std::sync::atomic::Ordering::Relaxed);
      }
      let jh = rt.spawn(inner);
      // Accepted: the promise is returned to JavaScript below, so a drop of the task now rejects
      // it, even one on this thread (a `current_thread` runtime shut down on the JavaScript
      // thread drops its tasks there). Not before: when the spawn panics (no runtime), the
      // deferred is dropped on this thread unmarked, and cleaned up without a rejection no one
      // could handle.
      deferred_for_panic.mark_returned();
      rt.spawn(forward_join_panic(jh, deferred_for_panic));
      drop(guard);
    }

    #[cfg(napi_emscripten_hosted_tokio)]
    {
      let event_loop = EmscriptenEventLoop::current();
      let handle = event_loop.handle();
      let jh = handle.spawn(inner);
      deferred_for_panic.mark_returned();
      // `spawn_local` keeps a clone of the loop alive until the root settles,
      // so an isolated `EmscriptenEventLoop::new().enter(|| ...)` stays alive
      // for the Promise. Both tasks run on a later host tick.
      event_loop.spawn_local(forward_join_panic(jh, deferred_for_panic));
    }

    #[cfg(all(
      target_family = "wasm",
      not(any(
        all(not(target_os = "emscripten"), tokio_unstable),
        napi_emscripten_hosted_tokio
      ))
    ))]
    {
      // Plain single-threaded wasm targets have no background Tokio worker threads, so the old
      // `std::thread::spawn(|| block_on(inner))` fallback would trap. Instead drop the future
      // without running it and reject the deferred with a friendly diagnostic. A registered
      // custom `AsyncRuntime` backend (`async-runtime` builds) is selected above and returns
      // before reaching here.
      drop(inner);
      #[cfg(target_os = "emscripten")]
      let message = "Built-in Tokio async tasks on wasm32-unknown-emscripten require the experimental hosted Tokio LocalEventLoop (needs a Tokio with tokio-rs/tokio#8479, plus --cfg=tokio_unstable --cfg=napi_unstable_emscripten_tokio), or enable async-runtime and register a custom AsyncRuntime backend.";
      #[cfg(not(target_os = "emscripten"))]
      let message = "Built-in Tokio async tasks require a threaded WASI target. Use wasm32-wasip1-threads, or enable async-runtime and register a custom AsyncRuntime backend for wasm32-wasip1.";
      deferred_for_threadless.reject(Error::new(crate::Status::GenericFailure, message));
    }

    Ok((promise_value, finalize_slot))
  }

  // Pure `async-runtime` build: unreachable in practice — the missing-backend check above
  // already returned, and a published backend cannot be unregistered. Kept for type checking.
  #[cfg(all(feature = "async-runtime", not(feature = "tokio_rt")))]
  {
    drop(inner);
    Ok((promise_value, finalize_slot))
  }
}

#[cfg(feature = "noop")]
#[allow(clippy::not_unsafe_ptr_arg_deref)]
pub(crate) fn execute_future_impl<
  Data: 'static + Send,
  Fut: 'static + Send + Future<Output = std::result::Result<Data, impl Into<Error>>>,
  Resolver: 'static + FnOnce(sys::napi_env, Data) -> Result<sys::napi_value>,
>(
  _env: sys::napi_env,
  _fut: Fut,
  _resolver: Resolver,
  _finalize_callback: Option<Box<dyn FnOnce(sys::napi_env)>>,
) -> Result<(sys::napi_value, FinalizeCallback)> {
  Ok((std::ptr::null_mut(), FinalizeCallback::default()))
}

#[doc(hidden)]
#[cfg(not(feature = "noop"))]
#[allow(clippy::not_unsafe_ptr_arg_deref)]
pub fn execute_tokio_future_with_finalize_callback<
  Data: 'static + Send,
  Fut: 'static + Send + Future<Output = std::result::Result<Data, impl Into<Error>>>,
  Resolver: 'static + FnOnce(sys::napi_env, Data) -> Result<sys::napi_value>,
>(
  env: sys::napi_env,
  fut: Fut,
  resolver: Resolver,
  finalize_callback: Option<Box<dyn FnOnce(sys::napi_env)>>,
) -> Result<sys::napi_value> {
  execute_future_impl(env, fut, resolver, finalize_callback).map(|(promise, _)| promise)
}

#[cfg(feature = "noop")]
#[doc(hidden)]
pub fn execute_tokio_future_with_finalize_callback<
  Data: 'static + Send,
  Fut: 'static + Send + Future<Output = std::result::Result<Data, impl Into<Error>>>,
  Resolver: 'static + FnOnce(sys::napi_env, Data) -> Result<sys::napi_value>,
>(
  _env: sys::napi_env,
  _fut: Fut,
  _resolver: Resolver,
  _finalize_callback: Option<Box<dyn FnOnce(sys::napi_env)>>,
) -> Result<sys::napi_value> {
  Ok(std::ptr::null_mut())
}

pub struct AsyncBlockBuilder<
  V: Send + 'static,
  F: Future<Output = Result<V>> + Send + 'static,
  Dispose: FnOnce(Env) -> Result<()> + 'static = fn(Env) -> Result<()>,
> {
  inner: F,
  dispose: Option<Dispose>,
}

impl<V: ToNapiValue + Send + 'static, F: Future<Output = Result<V>> + Send + 'static>
  AsyncBlockBuilder<V, F>
{
  /// Create a new `AsyncBlockBuilder` with the given future, without dispose
  pub fn new(inner: F) -> Self {
    Self {
      inner,
      dispose: None,
    }
  }
}

impl<
    V: ToNapiValue + Send + 'static,
    F: Future<Output = Result<V>> + Send + 'static,
    Dispose: FnOnce(Env) -> Result<()> + 'static,
  > AsyncBlockBuilder<V, F, Dispose>
{
  pub fn with(inner: F) -> Self {
    Self {
      inner,
      dispose: None,
    }
  }

  pub fn with_dispose(mut self, dispose: Dispose) -> Self {
    self.dispose = Some(dispose);
    self
  }

  /// Spawns the future. On native targets the promise of the returned [`AsyncBlock`] is rejected
  /// with `Error("task was cancelled before completion")` (`code` `GenericFailure`) when the task
  /// is dropped before it completed, for example by a runtime shutdown. Return the `AsyncBlock`
  /// to JavaScript: one dropped in Rust leaves a promise with no handler, so that rejection is
  /// an unhandled rejection.
  pub fn build(self, env: &Env) -> Result<AsyncBlock<V>> {
    let (promise, finalize_callback) = execute_future_impl(
      env.0,
      self.inner,
      |env, v| unsafe {
        if let Some(dispose) = self.dispose {
          let env = Env::from_raw(env);
          dispose(env)?;
        }
        V::to_napi_value(env, v)
      },
      None,
    )?;
    Ok(AsyncBlock {
      inner: promise,
      finalize_callback,
      _phantom: PhantomData,
    })
  }
}

impl<V: Send + 'static, F: Future<Output = Result<V>> + Send + 'static> AsyncBlockBuilder<V, F> {
  /// Create a new `AsyncBlockBuilder` with the given future, without dispose
  pub fn build_with_map<T: ToNapiValue, Map: FnOnce(Env, V) -> Result<T> + 'static>(
    env: &Env,
    inner: F,
    map: Map,
  ) -> Result<AsyncBlock<T>> {
    let (promise, finalize_callback) = execute_future_impl(
      env.0,
      inner,
      |env, v| unsafe {
        let v = map(Env::from_raw(env), v)?;
        T::to_napi_value(env, v)
      },
      None,
    )?;
    Ok(AsyncBlock {
      inner: promise,
      finalize_callback,
      _phantom: PhantomData,
    })
  }
}

pub struct AsyncBlock<T: ToNapiValue + 'static> {
  inner: sys::napi_value,
  /// Settle-time callback slot shared with this block's `JsDeferred`. The borrow scope
  /// generated glue deferred for `&T`/`&self` arguments is leased here — while the
  /// returned value is converted — so futures spawned earlier in the callback body can
  /// never claim it. The deferred settles after conversion, on the owner thread, and
  /// releases the lease there; the scope's guards and roots go out with the last lease.
  finalize_callback: FinalizeCallback,
  _phantom: PhantomData<T>,
}

impl<T: ToNapiValue + 'static> ToNapiValue for AsyncBlock<T> {
  unsafe fn to_napi_value(_: napi_sys::napi_env, val: Self) -> Result<napi_sys::napi_value> {
    if let Some(lease) = crate::bindgen_runtime::claim_deferred_native_borrow_lease()? {
      // The bare lease (not a `release`d scope) travels in the settle slot: if the
      // deferred never settles — env teardown aborts the threadsafe function, or the
      // queued settle drains with a null env — the closure is dropped uninvoked,
      // possibly on a foreign thread, and the lease's `Drop` delegates the roots
      // through the env's custom-GC threadsafe function rather than calling napi.
      *val.finalize_callback.write().expect("RwLock Poison") =
        Some(Box::new(move |env| lease.release(env)));
    }
    Ok(val.inner)
  }
}

#[cfg(all(test, feature = "async-runtime", not(feature = "noop")))]
mod spi_tests {
  use std::{
    sync::{
      atomic::{AtomicBool as TestAtomicBool, AtomicUsize, Ordering as AtomicOrdering},
      mpsc, Arc, Mutex,
    },
    time::Duration,
  };

  use super::*;

  const BACKEND_STOPPED_ERROR: &str = "mock backend is stopped";
  /// Hang protection only — the tests below never rely on timing for their assertions.
  const HANG_PROTECTION: Duration = Duration::from_secs(30);

  /// Observations shared between a test and its mock backend, surviving backend retirement.
  #[derive(Default)]
  struct BackendProbe {
    start_calls: AtomicUsize,
    shutdown_calls: AtomicUsize,
    spawn_calls: AtomicUsize,
    /// Spawns observed while the backend had never received a `start()`.
    spawns_before_start: AtomicUsize,
    /// `true` between a successful `start()` and the next `shutdown()`.
    running: TestAtomicBool,
  }

  struct MockRuntime {
    probe: Arc<BackendProbe>,
    fail_start: bool,
  }

  impl MockRuntime {
    fn new(probe: &Arc<BackendProbe>) -> Self {
      Self {
        probe: probe.clone(),
        fail_start: false,
      }
    }

    fn failing_start(probe: &Arc<BackendProbe>) -> Self {
      Self {
        probe: probe.clone(),
        fail_start: true,
      }
    }
  }

  unsafe impl AsyncRuntime for MockRuntime {
    fn spawn(
      &self,
      task: AsyncRuntimeTask,
    ) -> std::result::Result<(), AsyncRuntimeRejection<AsyncRuntimeTask>> {
      if self.probe.start_calls.load(AtomicOrdering::SeqCst) == 0 {
        self
          .probe
          .spawns_before_start
          .fetch_add(1, AtomicOrdering::SeqCst);
      }
      self.probe.spawn_calls.fetch_add(1, AtomicOrdering::SeqCst);
      if !self.probe.running.load(AtomicOrdering::SeqCst) {
        // A conforming stopped backend stops accepting work (see `AsyncRuntime::shutdown`).
        return Err(AsyncRuntimeRejection::new(
          task,
          Error::new(crate::Status::GenericFailure, BACKEND_STOPPED_ERROR),
        ));
      }
      futures::executor::block_on(task);
      Ok(())
    }

    fn block_on(&self, future: Pin<&mut dyn Future<Output = ()>>) -> Result<()> {
      futures::executor::block_on(future);
      Ok(())
    }

    fn start(&self) -> Result<()> {
      self.probe.start_calls.fetch_add(1, AtomicOrdering::SeqCst);
      if self.fail_start {
        return Err(Error::new(crate::Status::GenericFailure, "start failed"));
      }
      self.probe.running.store(true, AtomicOrdering::SeqCst);
      Ok(())
    }

    fn shutdown(&self) -> Result<()> {
      self.probe.running.store(false, AtomicOrdering::SeqCst);
      self
        .probe
        .shutdown_calls
        .fetch_add(1, AtomicOrdering::SeqCst);
      Ok(())
    }
  }

  /// A cancellation callback recording how often it fired and with which error message.
  fn recording_cancel_callback() -> (
    Arc<AtomicUsize>,
    Arc<Mutex<Option<String>>>,
    AsyncRuntimeTaskCancelCallback,
  ) {
    let fired = Arc::new(AtomicUsize::new(0));
    let message = Arc::new(Mutex::new(None));
    let fired_in_callback = fired.clone();
    let message_in_callback = message.clone();
    let callback: AsyncRuntimeTaskCancelCallback = Box::new(move |error: Error| {
      fired_in_callback.fetch_add(1, AtomicOrdering::SeqCst);
      *message_in_callback.lock().unwrap() = Some(error.reason.to_string());
    });
    (fired, message, callback)
  }

  /// A backend whose `enter()` hook panics, to prove the sync `within_runtime` path contains it.
  #[cfg(not(feature = "tokio_rt"))]
  struct PanicOnEnterRuntime {
    probe: Arc<BackendProbe>,
  }

  #[cfg(not(feature = "tokio_rt"))]
  unsafe impl AsyncRuntime for PanicOnEnterRuntime {
    fn spawn(
      &self,
      task: AsyncRuntimeTask,
    ) -> std::result::Result<(), AsyncRuntimeRejection<AsyncRuntimeTask>> {
      futures::executor::block_on(task);
      Ok(())
    }

    fn block_on(&self, future: Pin<&mut dyn Future<Output = ()>>) -> Result<()> {
      futures::executor::block_on(future);
      Ok(())
    }

    fn start(&self) -> Result<()> {
      self.probe.start_calls.fetch_add(1, AtomicOrdering::SeqCst);
      self.probe.running.store(true, AtomicOrdering::SeqCst);
      Ok(())
    }

    fn enter(&self) -> Result<Box<dyn AsyncRuntimeGuard + '_>> {
      panic!("enter hook panic");
    }

    fn shutdown(&self) -> Result<()> {
      self.probe.running.store(false, AtomicOrdering::SeqCst);
      self
        .probe
        .shutdown_calls
        .fetch_add(1, AtomicOrdering::SeqCst);
      Ok(())
    }
  }

  /// The sync `within_runtime` path (pure `async-runtime`) starts a dormant backend before
  /// entering it, mirroring the async dispatch path — a backend that builds its ambient context
  /// in `start()` must not be `enter()`ed while it has never been started.
  #[cfg(not(feature = "tokio_rt"))]
  #[test]
  fn within_runtime_starts_dormant_backend_before_enter() {
    let registry = AsyncRuntimeRegistry::new();
    let probe = Arc::new(BackendProbe::default());
    assert!(registry
      .try_register(Box::new(MockRuntime::new(&probe)))
      .is_ok());
    // Registered but never activated/started.
    assert_eq!(probe.start_calls.load(AtomicOrdering::SeqCst), 0);

    let ran = registry.within_runtime(|| true);

    assert!(ran, "the wrapped closure must run");
    assert_eq!(
      probe.start_calls.load(AtomicOrdering::SeqCst),
      1,
      "within_runtime must start the backend before entering its context"
    );
  }

  /// A panicking `enter()` hook is contained on the sync path: the closure still runs and the
  /// process does not abort across the `extern \"C\"` trampoline (this test surviving is the
  /// assertion). Matches the containment the async `spawn` path already provides.
  #[cfg(not(feature = "tokio_rt"))]
  #[test]
  fn within_runtime_contains_panicking_enter_hook() {
    let registry = AsyncRuntimeRegistry::new();
    let probe = Arc::new(BackendProbe::default());
    assert!(registry
      .try_register(Box::new(PanicOnEnterRuntime {
        probe: probe.clone()
      }))
      .is_ok());

    let ran = registry.within_runtime(|| true);

    assert!(
      ran,
      "the wrapped closure must still run after a contained enter() panic"
    );
    assert_eq!(
      probe.start_calls.load(AtomicOrdering::SeqCst),
      1,
      "the backend is still started before the (panicking) enter()"
    );
  }

  /// A guard whose `Drop` panics. The sync path drops it *after* the wrapped closure — on a normal
  /// return or while the closure is unwinding — so `ContainedGuard` must route it through
  /// `drop_contained`. Counts its own drops so a test can prove the destructor actually ran.
  #[cfg(not(feature = "tokio_rt"))]
  struct PanicOnDropGuard {
    dropped: Arc<AtomicUsize>,
  }

  #[cfg(not(feature = "tokio_rt"))]
  impl AsyncRuntimeGuard for PanicOnDropGuard {}

  #[cfg(not(feature = "tokio_rt"))]
  impl Drop for PanicOnDropGuard {
    fn drop(&mut self) {
      self.dropped.fetch_add(1, AtomicOrdering::SeqCst);
      panic!("guard drop panic");
    }
  }

  /// A backend whose `enter()` succeeds but hands back a guard that panics on drop.
  #[cfg(not(feature = "tokio_rt"))]
  struct GuardDropPanicRuntime {
    guard_dropped: Arc<AtomicUsize>,
  }

  #[cfg(not(feature = "tokio_rt"))]
  unsafe impl AsyncRuntime for GuardDropPanicRuntime {
    fn spawn(
      &self,
      task: AsyncRuntimeTask,
    ) -> std::result::Result<(), AsyncRuntimeRejection<AsyncRuntimeTask>> {
      futures::executor::block_on(task);
      Ok(())
    }

    fn block_on(&self, future: Pin<&mut dyn Future<Output = ()>>) -> Result<()> {
      futures::executor::block_on(future);
      Ok(())
    }

    fn start(&self) -> Result<()> {
      Ok(())
    }

    fn enter(&self) -> Result<Box<dyn AsyncRuntimeGuard + '_>> {
      Ok(Box::new(PanicOnDropGuard {
        dropped: self.guard_dropped.clone(),
      }))
    }

    fn shutdown(&self) -> Result<()> {
      Ok(())
    }
  }

  /// Registers a backend whose `enter()` returns a guard that panics on drop; returns the counter
  /// the guard bumps when its destructor runs.
  #[cfg(not(feature = "tokio_rt"))]
  fn register_guard_drop_panic_backend(registry: &AsyncRuntimeRegistry) -> Arc<AtomicUsize> {
    let guard_dropped = Arc::new(AtomicUsize::new(0));
    assert!(registry
      .try_register(Box::new(GuardDropPanicRuntime {
        guard_dropped: guard_dropped.clone(),
      }))
      .is_ok());
    guard_dropped
  }

  /// After a normally-returning closure, a successful `enter()`'s guard is dropped by
  /// `ContainedGuard`; a panicking guard destructor is contained rather than unwinding across the
  /// sync `extern "C"` trampoline, and the closure's value still flows out. (Fails cleanly — as a
  /// propagating panic, not an abort — if the guard is dropped uncontained.)
  #[cfg(not(feature = "tokio_rt"))]
  #[test]
  fn within_runtime_contains_panicking_guard_drop() {
    let registry = AsyncRuntimeRegistry::new();
    let guard_dropped = register_guard_drop_panic_backend(&registry);

    let value = registry.within_runtime(|| 7);

    assert_eq!(
      value, 7,
      "the closure's return value must flow out unaffected"
    );
    assert_eq!(
      guard_dropped.load(AtomicOrdering::SeqCst),
      1,
      "the panicking guard destructor must run (and be contained)"
    );
  }

  /// The guard drops *while the closure is unwinding*: without `ContainedGuard`, a guard destructor
  /// panicking during that unwind is a second panic in flight and aborts the process (uncatchable).
  /// With it, only the closure's own panic escapes — caught here — and the guard panic is contained.
  /// This test aborting the whole binary is the failure signal; surviving with `is_err()` is the pass.
  #[cfg(not(feature = "tokio_rt"))]
  #[test]
  fn within_runtime_contains_guard_drop_panic_during_closure_unwind() {
    let registry = AsyncRuntimeRegistry::new();
    let guard_dropped = register_guard_drop_panic_backend(&registry);

    let escaped = catch_unwind(AssertUnwindSafe(|| {
      registry.within_runtime(|| panic!("closure panic"));
    }));

    assert!(
      escaped.is_err(),
      "the closure's own panic must still propagate (only the guard panic is contained)"
    );
    assert_eq!(
      guard_dropped.load(AtomicOrdering::SeqCst),
      1,
      "the guard destructor ran during the unwind and was contained (no double-panic abort)"
    );
  }

  #[test]
  fn duplicate_registration_defers_error_and_retires_backend() {
    let registry = AsyncRuntimeRegistry::new();
    let first_probe = Arc::new(BackendProbe::default());
    let second_probe = Arc::new(BackendProbe::default());

    assert!(registry
      .try_register(Box::new(MockRuntime::new(&first_probe)))
      .is_ok());

    let (reason, rejected) = registry
      .try_register(Box::new(MockRuntime::new(&second_probe)))
      .expect_err("second registration must be rejected");
    assert_eq!(reason, DUPLICATE_RUNTIME_ERROR);

    // The rejected backend is retired through its own shutdown, never bare-dropped.
    retire_rejected_async_runtime(rejected);
    assert_eq!(second_probe.shutdown_calls.load(AtomicOrdering::SeqCst), 1);
    // The first backend stays selected and untouched.
    assert!(registry.commit_selection(false).is_some());
    assert_eq!(first_probe.shutdown_calls.load(AtomicOrdering::SeqCst), 0);

    // The infallible wrapper records the error for later runtime-backed calls to surface.
    registry.record_registration_error(reason);
    assert_eq!(
      registry.deferred_registration_error(),
      Some(DUPLICATE_RUNTIME_ERROR)
    );
  }

  #[test]
  fn late_registration_after_env_activation_rejected() {
    let registry = AsyncRuntimeRegistry::new();
    // First env activation with no backend registered: freezes the (empty) selection.
    assert!(!registry.activate());

    let probe = Arc::new(BackendProbe::default());
    let (reason, _rejected) = registry
      .try_register(Box::new(MockRuntime::new(&probe)))
      .expect_err("registration after env activation must be rejected");
    assert_eq!(reason, LATE_RUNTIME_REGISTRATION_ERROR);
  }

  #[test]
  fn tokio_fallback_selection_commits_and_closes_registration() {
    let registry = AsyncRuntimeRegistry::new();
    // A runtime-backed operation in a combined build takes the Tokio fallback: that commits
    // a backend choice and closes the registration window.
    assert!(registry.commit_selection(true).is_none());

    let probe = Arc::new(BackendProbe::default());
    let (reason, _rejected) = registry
      .try_register(Box::new(MockRuntime::new(&probe)))
      .expect_err("registration after a committed fallback choice must be rejected");
    assert_eq!(reason, LATE_RUNTIME_REGISTRATION_ERROR);
  }

  #[test]
  fn missing_backend_does_not_freeze_selection() {
    let registry = AsyncRuntimeRegistry::new();
    // A runtime-backed operation in a pure build with no backend errors but does NOT commit:
    assert!(registry.commit_selection(false).is_none());

    // …so a later registration still succeeds.
    let probe = Arc::new(BackendProbe::default());
    assert!(registry
      .try_register(Box::new(MockRuntime::new(&probe)))
      .is_ok());
    assert!(registry.commit_selection(false).is_some());
  }

  #[test]
  fn task_drop_fires_cancellation_exactly_once() {
    let (fired, message, callback) = recording_cancel_callback();
    let task = AsyncRuntimeTask::new(Box::pin(async {}), callback);
    drop(task);
    assert_eq!(fired.load(AtomicOrdering::SeqCst), 1);
    assert_eq!(
      message.lock().unwrap().as_deref(),
      Some(TASK_CANCELLED_ERROR)
    );
  }

  #[test]
  fn task_completion_disarms_cancellation() {
    let (fired, _message, callback) = recording_cancel_callback();
    let task = AsyncRuntimeTask::new(Box::pin(async {}), callback);
    // Polling to completion consumes and then drops the task…
    futures::executor::block_on(task);
    // …without firing the cancellation callback.
    assert_eq!(fired.load(AtomicOrdering::SeqCst), 0);
  }

  #[test]
  fn rejection_returns_task_untouched() {
    let (fired, message, callback) = recording_cancel_callback();
    let task = AsyncRuntimeTask::new(Box::pin(async {}), callback);

    let rejection = AsyncRuntimeRejection::new(
      task,
      Error::new(crate::Status::GenericFailure, "queue is full"),
    );
    assert_eq!(rejection.error().reason, "queue is full");

    // napi recovers the task and settles its promise with the diagnostic; the cancellation
    // path still fires exactly once and the subsequent drop is a no-op.
    let (task, error) = rejection.into_parts();
    assert_eq!(fired.load(AtomicOrdering::SeqCst), 0);
    task.reject_with(error);
    assert_eq!(fired.load(AtomicOrdering::SeqCst), 1);
    assert_eq!(message.lock().unwrap().as_deref(), Some("queue is full"));
  }

  #[test]
  fn spawn_blocking_default_declines_with_work_returned() {
    struct SpawnOnlyRuntime;
    unsafe impl AsyncRuntime for SpawnOnlyRuntime {
      fn spawn(
        &self,
        task: AsyncRuntimeTask,
      ) -> std::result::Result<(), AsyncRuntimeRejection<AsyncRuntimeTask>> {
        futures::executor::block_on(task);
        Ok(())
      }
      fn block_on(&self, future: Pin<&mut dyn Future<Output = ()>>) -> Result<()> {
        futures::executor::block_on(future);
        Ok(())
      }
      fn shutdown(&self) -> Result<()> {
        Ok(())
      }
    }

    let ran = Arc::new(AtomicUsize::new(0));
    let ran_in_work = ran.clone();
    let rejection = SpawnOnlyRuntime
      .spawn_blocking(Box::new(move || {
        ran_in_work.fetch_add(1, AtomicOrdering::SeqCst);
      }))
      .expect_err("the default spawn_blocking implementation must decline");
    assert_eq!(rejection.error().status, crate::Status::GenericFailure);

    // The closure comes back untouched and still runnable.
    let (work, _error) = rejection.into_parts();
    assert_eq!(ran.load(AtomicOrdering::SeqCst), 0);
    work();
    assert_eq!(ran.load(AtomicOrdering::SeqCst), 1);
  }

  #[test]
  fn panic_in_task_fires_cancellation_with_panic_message() {
    let (fired, message, callback) = recording_cancel_callback();
    let task = AsyncRuntimeTask::new(
      Box::pin(async {
        panic!("boom in async task");
      }),
      callback,
    );
    // The per-poll catch_unwind converts the panic into the cancellation/rejection path
    // instead of unwinding into (and aborting) the backend's executor.
    futures::executor::block_on(task);
    assert_eq!(fired.load(AtomicOrdering::SeqCst), 1);
    assert_eq!(
      message.lock().unwrap().as_deref(),
      Some("boom in async task")
    );
  }

  /// Pushes its label into the shared log when dropped.
  struct OrderRecord(&'static str, Arc<Mutex<Vec<&'static str>>>);

  impl Drop for OrderRecord {
    fn drop(&mut self) {
      self.1.lock().unwrap().push(self.0);
    }
  }

  /// A cancellation callback that only pushes "callback fired" into the log.
  fn ordering_cancel_callback(
    log: &Arc<Mutex<Vec<&'static str>>>,
  ) -> AsyncRuntimeTaskCancelCallback {
    let log = log.clone();
    Box::new(move |_error: Error| log.lock().unwrap().push("callback fired"))
  }

  /// The cancellation callback rejects the promise; for a generated `async fn` the JS thread then
  /// runs the settle-time callback, which releases the `&self`/`&T` alias guards and deletes the
  /// roots of those arguments. So the future (which still holds those references) must be gone
  /// before the callback fires. Path: an accepted task, polled once (suspended), then dropped by
  /// the backend.
  #[test]
  fn cancel_order_drop_of_suspended_task_drops_future_before_callback() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let record = OrderRecord("future dropped", log.clone());
    let mut task = AsyncRuntimeTask::new(
      Box::pin(async move {
        let _local_guard = record;
        std::future::pending::<()>().await;
      }),
      ordering_cancel_callback(&log),
    );
    let mut cx = Context::from_waker(std::task::Waker::noop());
    assert!(Pin::new(&mut task).poll(&mut cx).is_pending());
    assert!(log.lock().unwrap().is_empty());
    drop(task);
    assert_eq!(*log.lock().unwrap(), ["future dropped", "callback fired"]);
  }

  /// Same question for `reject_with` (the backend declined the task and handed it back unpolled).
  #[test]
  fn cancel_order_reject_with_drops_future_before_callback() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let record = OrderRecord("future dropped", log.clone());
    let task = AsyncRuntimeTask::new(
      Box::pin(async move {
        let _local_guard = record;
        std::future::pending::<()>().await;
      }),
      ordering_cancel_callback(&log),
    );
    task.reject_with(Error::new(crate::Status::GenericFailure, "declined"));
    assert_eq!(*log.lock().unwrap(), ["future dropped", "callback fired"]);
  }

  /// Same question for a future that panics inside `poll` while it holds a local guard.
  #[test]
  fn cancel_order_panic_in_poll_drops_future_before_callback() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let record = OrderRecord("future dropped", log.clone());
    let mut task = AsyncRuntimeTask::new(
      Box::pin(async move {
        let _local_guard = record;
        panic!("boom while holding a guard");
      }),
      ordering_cancel_callback(&log),
    );
    let mut cx = Context::from_waker(std::task::Waker::noop());
    assert!(Pin::new(&mut task).poll(&mut cx).is_ready());
    let after_poll = log.lock().unwrap().clone();
    drop(task);
    assert_eq!(after_poll, ["future dropped", "callback fired"]);
    assert_eq!(*log.lock().unwrap(), ["future dropped", "callback fired"]);
  }

  /// Panics in `poll` and keeps its fields: the unwind of a hand-written future does not drop
  /// them, unlike the locals of an async block.
  struct PanickingPoll {
    _record: OrderRecord,
  }

  impl Future for PanickingPoll {
    type Output = ();
    fn poll(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<()> {
      panic!("boom in a hand-written poll");
    }
  }

  /// The panic branch drops the future itself before it fires the callback, whatever future
  /// was boxed.
  #[test]
  fn cancel_order_panic_in_hand_written_poll_drops_future_before_callback() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let mut task = AsyncRuntimeTask::new(
      Box::pin(PanickingPoll {
        _record: OrderRecord("future dropped", log.clone()),
      }),
      ordering_cancel_callback(&log),
    );
    let mut cx = Context::from_waker(std::task::Waker::noop());
    assert!(Pin::new(&mut task).poll(&mut cx).is_ready());
    assert_eq!(*log.lock().unwrap(), ["future dropped", "callback fired"]);
    drop(task);
    assert_eq!(*log.lock().unwrap(), ["future dropped", "callback fired"]);
  }

  /// Pending for ever; its `Drop` logs and then panics.
  struct PanickingDrop(Arc<Mutex<Vec<&'static str>>>);

  impl Future for PanickingDrop {
    type Output = ();
    fn poll(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<()> {
      Poll::Pending
    }
  }

  impl Drop for PanickingDrop {
    fn drop(&mut self) {
      self.0.lock().unwrap().push("future dropped");
      panic!("boom in the future's Drop");
    }
  }

  /// A panic from the future's `Drop` neither escapes the cancellation nor skips the callback,
  /// on every cancel path, and also when the task drops during an unrelated unwind (where an
  /// escaping second panic would abort the test binary).
  #[test]
  fn cancel_contains_a_panicking_future_drop_and_still_fires_callback() {
    let mut cx = Context::from_waker(std::task::Waker::noop());

    // Drop of a suspended task.
    let log = Arc::new(Mutex::new(Vec::new()));
    let mut task = AsyncRuntimeTask::new(
      Box::pin(PanickingDrop(log.clone())),
      ordering_cancel_callback(&log),
    );
    assert!(Pin::new(&mut task).poll(&mut cx).is_pending());
    assert!(catch_unwind(AssertUnwindSafe(move || drop(task))).is_ok());
    assert_eq!(*log.lock().unwrap(), ["future dropped", "callback fired"]);

    // reject_with.
    let log = Arc::new(Mutex::new(Vec::new()));
    let task = AsyncRuntimeTask::new(
      Box::pin(PanickingDrop(log.clone())),
      ordering_cancel_callback(&log),
    );
    let declined = Error::new(crate::Status::GenericFailure, "declined");
    assert!(catch_unwind(AssertUnwindSafe(move || task.reject_with(declined))).is_ok());
    assert_eq!(*log.lock().unwrap(), ["future dropped", "callback fired"]);

    // Dropped while the thread is already unwinding.
    let log = Arc::new(Mutex::new(Vec::new()));
    let mut task = AsyncRuntimeTask::new(
      Box::pin(PanickingDrop(log.clone())),
      ordering_cancel_callback(&log),
    );
    assert!(Pin::new(&mut task).poll(&mut cx).is_pending());
    let outer = catch_unwind(AssertUnwindSafe(move || {
      let _task = task;
      panic!("outer unwind");
    }))
    .unwrap_err();
    assert_eq!(outer.downcast_ref::<&str>(), Some(&"outer unwind"));
    assert_eq!(*log.lock().unwrap(), ["future dropped", "callback fired"]);
  }

  #[test]
  fn pre_activation_dispatch_starts_backend_before_first_spawn() {
    let registry = AsyncRuntimeRegistry::new();
    let probe = Arc::new(BackendProbe::default());
    assert!(registry
      .try_register(Box::new(MockRuntime::new(&probe)))
      .is_ok());

    // Module-export hooks run with a live Env BEFORE `start_async_runtime`, so a runtime-backed
    // call (`Env::spawn_future`) dispatches before `activate`. The dispatch path
    // (`execute_future_impl`) commits the selection, then must run the start-with-rollback
    // sequence before handing the backend its first task.
    let backend = registry
      .commit_selection(cfg!(feature = "tokio_rt"))
      .expect("custom backend must be selected");
    registry.ensure_started(backend);
    let (_fired, _message, callback) = recording_cancel_callback();
    assert!(backend
      .spawn(AsyncRuntimeTask::new(Box::pin(async {}), callback))
      .is_ok());

    // The backend never observed a spawn without a preceding start …
    assert_eq!(probe.spawn_calls.load(AtomicOrdering::SeqCst), 1);
    assert_eq!(probe.spawns_before_start.load(AtomicOrdering::SeqCst), 0);
    assert_eq!(probe.start_calls.load(AtomicOrdering::SeqCst), 1);

    // … the later first-env activation does not start it a second time …
    assert!(registry.activate());
    assert_eq!(probe.start_calls.load(AtomicOrdering::SeqCst), 1);

    // … and a full teardown/reactivation cycle starts it again.
    assert!(registry.deactivate());
    assert!(registry.activate());
    assert_eq!(probe.start_calls.load(AtomicOrdering::SeqCst), 2);
  }

  #[test]
  fn deactivate_waits_out_inflight_start() {
    /// A backend whose `start()` blocks until the test driver releases it, logging every
    /// lifecycle event in order.
    struct GatedStartRuntime {
      events: Arc<Mutex<Vec<&'static str>>>,
      start_entered: mpsc::Sender<()>,
      release_start: Mutex<mpsc::Receiver<()>>,
    }

    unsafe impl AsyncRuntime for GatedStartRuntime {
      fn spawn(
        &self,
        task: AsyncRuntimeTask,
      ) -> std::result::Result<(), AsyncRuntimeRejection<AsyncRuntimeTask>> {
        futures::executor::block_on(task);
        Ok(())
      }

      fn block_on(&self, future: Pin<&mut dyn Future<Output = ()>>) -> Result<()> {
        futures::executor::block_on(future);
        Ok(())
      }

      fn start(&self) -> Result<()> {
        self.events.lock().unwrap().push("start:enter");
        self
          .start_entered
          .send(())
          .expect("test driver dropped the start-entered channel");
        self
          .release_start
          .lock()
          .unwrap()
          .recv_timeout(HANG_PROTECTION)
          .expect("test driver never released the gated start");
        self.events.lock().unwrap().push("start:exit");
        Ok(())
      }

      fn shutdown(&self) -> Result<()> {
        self.events.lock().unwrap().push("shutdown");
        Ok(())
      }
    }

    let events: Arc<Mutex<Vec<&'static str>>> = Arc::new(Mutex::new(Vec::new()));
    let (start_entered_tx, start_entered_rx) = mpsc::channel();
    let (release_start_tx, release_start_rx) = mpsc::channel();
    let (deactivate_called_tx, deactivate_called_rx) = mpsc::channel();

    let registry = AsyncRuntimeRegistry::new();
    assert!(registry
      .try_register(Box::new(GatedStartRuntime {
        events: events.clone(),
        start_entered: start_entered_tx,
        release_start: Mutex::new(release_start_rx),
      }))
      .is_ok());

    std::thread::scope(|scope| {
      let starter = scope.spawn(|| assert!(registry.activate()));
      // Once `start` signals, the starter holds the lifecycle lock with `start` in flight.
      start_entered_rx
        .recv_timeout(HANG_PROTECTION)
        .expect("start was never entered");

      let stopper = scope.spawn(|| {
        deactivate_called_tx
          .send(())
          .expect("test driver dropped the deactivate-called channel");
        assert!(registry.deactivate());
        events.lock().unwrap().push("deactivate:returned");
      });
      // Wait until the teardown is underway, then let the gated start finish. `deactivate`
      // must wait out the in-flight start: it may run `shutdown` (and return) only after
      // `start` completed.
      deactivate_called_rx
        .recv_timeout(HANG_PROTECTION)
        .expect("deactivate was never called");
      release_start_tx
        .send(())
        .expect("the gated start is no longer waiting for its release");

      starter.join().expect("starter thread panicked");
      stopper.join().expect("stopper thread panicked");
    });

    assert_eq!(
      *events.lock().unwrap(),
      [
        "start:enter",
        "start:exit",
        "shutdown",
        "deactivate:returned"
      ]
    );
  }

  #[test]
  fn completed_teardown_revokes_pending_start_claim() {
    let registry = AsyncRuntimeRegistry::new();
    let probe = Arc::new(BackendProbe::default());
    assert!(registry
      .try_register(Box::new(MockRuntime::new(&probe)))
      .is_ok());

    // A dispatch claimed the start (`Idle → Starting`) but has not taken the lifecycle lock
    // yet …
    registry.lock_state().phase = LifecyclePhase::Starting;
    // … when a teardown runs to completion: `shutdown` returns and the claim is revoked.
    assert!(registry.deactivate());
    assert_eq!(probe.shutdown_calls.load(AtomicOrdering::SeqCst), 1);

    // The claimant resumes. It must NOT start the backend now: `shutdown` already reported
    // quiescence to the (possibly last) environment cleanup, so a start here would create
    // backend resources nobody can stop before Node unloads the image.
    let backend = registry
      .commit_selection(cfg!(feature = "tokio_rt"))
      .expect("custom backend must stay selected");
    registry.run_claimed_start(backend);
    assert_eq!(probe.start_calls.load(AtomicOrdering::SeqCst), 0);

    // The claimant's dispatch then spawns into the stopped backend and gets rejected; the
    // promise settles through the cancellation diagnostic instead.
    let (fired, message, callback) = recording_cancel_callback();
    let rejection = backend
      .spawn(AsyncRuntimeTask::new(Box::pin(async {}), callback))
      .expect_err("a stopped conforming backend must reject the spawn");
    let (task, error) = rejection.into_parts();
    task.reject_with(error);
    assert_eq!(fired.load(AtomicOrdering::SeqCst), 1);
    assert_eq!(
      message.lock().unwrap().as_deref(),
      Some(BACKEND_STOPPED_ERROR)
    );

    // A fresh claim afterwards begins a new cycle and starts the backend again.
    registry.ensure_started(backend);
    assert_eq!(probe.start_calls.load(AtomicOrdering::SeqCst), 1);
  }

  #[test]
  fn start_error_triggers_shutdown_rollback() {
    let registry = AsyncRuntimeRegistry::new();
    let probe = Arc::new(BackendProbe::default());
    assert!(registry
      .try_register(Box::new(MockRuntime::failing_start(&probe)))
      .is_ok());

    // A failing `start` is rolled back through `shutdown`.
    assert!(registry.activate());
    assert_eq!(probe.start_calls.load(AtomicOrdering::SeqCst), 1);
    assert_eq!(probe.shutdown_calls.load(AtomicOrdering::SeqCst), 1);

    // Env teardown still routes to the backend's shutdown hook.
    assert!(registry.deactivate());
    assert_eq!(probe.shutdown_calls.load(AtomicOrdering::SeqCst), 2);
  }

  #[test]
  fn panicking_payload_drop_from_start_is_contained() {
    /// A panic payload whose own `Drop` panics, recording that it ran.
    struct PanickingDropPayload {
      drops: Arc<AtomicUsize>,
    }

    impl Drop for PanickingDropPayload {
      fn drop(&mut self) {
        self.drops.fetch_add(1, AtomicOrdering::SeqCst);
        panic!("panic payload drop");
      }
    }

    /// Panics with the payload above on its first `start()`; starts normally afterwards.
    struct PanicOnFirstStartRuntime {
      probe: Arc<BackendProbe>,
      payload_drops: Arc<AtomicUsize>,
    }

    unsafe impl AsyncRuntime for PanicOnFirstStartRuntime {
      fn spawn(
        &self,
        task: AsyncRuntimeTask,
      ) -> std::result::Result<(), AsyncRuntimeRejection<AsyncRuntimeTask>> {
        futures::executor::block_on(task);
        Ok(())
      }

      fn block_on(&self, future: Pin<&mut dyn Future<Output = ()>>) -> Result<()> {
        futures::executor::block_on(future);
        Ok(())
      }

      fn start(&self) -> Result<()> {
        if self.probe.start_calls.fetch_add(1, AtomicOrdering::SeqCst) == 0 {
          std::panic::panic_any(PanickingDropPayload {
            drops: self.payload_drops.clone(),
          });
        }
        self.probe.running.store(true, AtomicOrdering::SeqCst);
        Ok(())
      }

      fn shutdown(&self) -> Result<()> {
        self.probe.running.store(false, AtomicOrdering::SeqCst);
        self
          .probe
          .shutdown_calls
          .fetch_add(1, AtomicOrdering::SeqCst);
        Ok(())
      }
    }

    let registry = AsyncRuntimeRegistry::new();
    let probe = Arc::new(BackendProbe::default());
    let payload_drops = Arc::new(AtomicUsize::new(0));
    assert!(registry
      .try_register(Box::new(PanicOnFirstStartRuntime {
        probe: probe.clone(),
        payload_drops: payload_drops.clone(),
      }))
      .is_ok());

    // First activation: `start` panics with a payload whose own `Drop` panics. The activate
    // path must contain both panics instead of unwinding out (in production the unwind would
    // escape into extern "C" `napi_register_module_v1` and abort despite the documented
    // rollback).
    let activated = catch_unwind(AssertUnwindSafe(|| registry.activate()))
      .expect("a panicking payload Drop must not unwind out of the activate path");
    assert!(activated);

    // The payload was dropped inside the containment (not leaked wholesale): its panicking
    // `Drop` ran exactly once and the second panic was swallowed.
    assert_eq!(payload_drops.load(AtomicOrdering::SeqCst), 1);
    // The panicking start was rolled back through `shutdown` …
    assert_eq!(probe.start_calls.load(AtomicOrdering::SeqCst), 1);
    assert_eq!(probe.shutdown_calls.load(AtomicOrdering::SeqCst), 1);
    // … and the rollback was recorded: the phase is back to `Idle`, not stuck `Starting`.
    assert!(registry.lock_state().phase == LifecyclePhase::Idle);

    // The registry stays restartable: a fresh cycle claims and runs the start again.
    assert!(registry.activate());
    assert_eq!(probe.start_calls.load(AtomicOrdering::SeqCst), 2);
    assert!(probe.running.load(AtomicOrdering::SeqCst));
  }

  /// The only test touching the process-global registry (and, in combined builds, the global
  /// Tokio compatibility runtime): exercises the public `register_async_runtime` /
  /// `try_register_async_runtime` wiring end to end, then a full
  /// `start_async_runtime` / `shutdown_async_runtime` re-activation cycle.
  #[test]
  fn public_registration_flow_is_first_writer_wins() {
    let first_probe = Arc::new(BackendProbe::default());
    let second_probe = Arc::new(BackendProbe::default());

    register_async_runtime(MockRuntime::new(&first_probe));
    assert_eq!(first_probe.shutdown_calls.load(AtomicOrdering::SeqCst), 0);

    let error = try_register_async_runtime(MockRuntime::new(&second_probe))
      .expect_err("duplicate registration must error");
    assert_eq!(error.status, crate::Status::GenericFailure);
    assert_eq!(error.reason, DUPLICATE_RUNTIME_ERROR);
    // The rejected duplicate was retired through its own shutdown.
    assert_eq!(second_probe.shutdown_calls.load(AtomicOrdering::SeqCst), 1);

    // Combined builds: the Tokio compatibility helpers must survive a full environment
    // recreation cycle (shutdown + start) even though the custom backend owns the runtime
    // lifecycle — the drained built-in runtime has to be refilled on re-activation.
    #[cfg(all(
      feature = "tokio_rt",
      any(
        all(target_family = "wasm", tokio_unstable),
        not(target_family = "wasm")
      )
    ))]
    {
      start_async_runtime();
      assert_eq!(first_probe.start_calls.load(AtomicOrdering::SeqCst), 1);

      // A Tokio compatibility helper constructs the built-in runtime lazily, after the
      // custom backend was selected and started.
      let (first_tx, first_rx) = mpsc::channel();
      spawn(async move {
        first_tx.send(()).expect("deliver the first task signal");
      });
      first_rx
        .recv_timeout(HANG_PROTECTION)
        .expect("the first spawned task must run");

      // Last-env teardown: the backend shuts down and the lazily-created Tokio runtime is
      // drained as well.
      shutdown_async_runtime();
      assert_eq!(first_probe.shutdown_calls.load(AtomicOrdering::SeqCst), 1);

      // Environment recreation (worker restart, Electron renderer reload): re-activation
      // must refill the drained Tokio runtime, so the helpers keep working instead of
      // panicking on the empty slot forever.
      start_async_runtime();
      assert_eq!(first_probe.start_calls.load(AtomicOrdering::SeqCst), 2);

      let (second_tx, second_rx) = mpsc::channel();
      spawn(async move {
        second_tx.send(()).expect("deliver the second task signal");
      });
      second_rx
        .recv_timeout(HANG_PROTECTION)
        .expect("a spawn after re-activation must run instead of panicking");

      // Reproduced field failure: after an explicit shutdown drains both halves, the next
      // runtime-backed dispatch — NOT a new env registration — self-heals the idle custom
      // backend through `ensure_started`. The heal must restore the drained Tokio peer too,
      // or the very next Tokio compatibility helper call aborts on the empty slot
      // ("Access tokio runtime failed in within_runtime_if_available").
      shutdown_async_runtime();
      assert_eq!(first_probe.shutdown_calls.load(AtomicOrdering::SeqCst), 2);

      // Mimic the dispatch path (`execute_future_impl`): commit the selection, then
      // self-heal the backend before its first task of the new cycle.
      let backend = ASYNC_RUNTIME_REGISTRY
        .commit_selection(cfg!(feature = "tokio_rt"))
        .expect("custom backend must stay selected");
      ASYNC_RUNTIME_REGISTRY.ensure_started(backend);
      assert_eq!(first_probe.start_calls.load(AtomicOrdering::SeqCst), 3);

      // The healed state is coherent: the helper runs its closure inside a live Tokio
      // runtime context instead of panicking on the drained slot.
      assert!(within_runtime_if_available(|| {
        tokio::runtime::Handle::try_current().is_ok()
      }));
    }
  }
}

#[cfg(all(
  test,
  feature = "tokio_rt",
  not(feature = "noop"),
  not(target_family = "wasm")
))]
mod tokio_shutdown_tests {
  use std::{
    sync::{
      atomic::{AtomicUsize, Ordering as AtomicOrdering},
      mpsc, Arc,
    },
    time::{Duration, Instant},
  };

  use super::*;

  const WORKERS: usize = 4;

  fn counting_runtime(started: &Arc<AtomicUsize>, stopped: &Arc<AtomicUsize>) -> Runtime {
    let (started, stopped) = (Arc::clone(started), Arc::clone(stopped));
    tokio::runtime::Builder::new_multi_thread()
      .worker_threads(WORKERS)
      .enable_all()
      .on_thread_start(move || {
        started.fetch_add(1, AtomicOrdering::SeqCst);
      })
      .on_thread_stop(move || {
        stopped.fetch_add(1, AtomicOrdering::SeqCst);
      })
      .build()
      .unwrap()
  }

  /// #3591: threads that exit within the timeout are joined, never detached, so none of them can
  /// hit the glibc `pthread_detach`-vs-exit race.
  #[test]
  fn shutdown_joins_idle_runtime_threads() {
    let started = Arc::new(AtomicUsize::new(0));
    let stopped = Arc::new(AtomicUsize::new(0));
    let rt = counting_runtime(&started, &stopped);
    rt.block_on(async {});

    let begin = Instant::now();
    shutdown_tokio_runtime(rt);
    // Past the timeout the pool detaches whatever is left, so only a shutdown that returned
    // early proves the join. An overloaded host can miss the window; that is not a failure.
    if begin.elapsed() < TOKIO_SHUTDOWN_JOIN_TIMEOUT {
      assert_eq!(started.load(AtomicOrdering::SeqCst), WORKERS);
      assert_eq!(stopped.load(AtomicOrdering::SeqCst), WORKERS);
    }
  }

  /// A closure that never finishes must not hold environment teardown hostage.
  #[test]
  fn shutdown_is_bounded_by_busy_blocking_task() {
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let (entered_tx, entered_rx) = mpsc::channel::<()>();
    let rt = tokio::runtime::Builder::new_multi_thread()
      .worker_threads(1)
      .build()
      .unwrap();
    rt.spawn_blocking(move || {
      entered_tx.send(()).unwrap();
      let _ = release_rx.recv();
    });
    entered_rx.recv().unwrap();

    let begin = Instant::now();
    shutdown_tokio_runtime(rt);
    let elapsed = begin.elapsed();
    release_tx.send(()).unwrap();
    assert!(elapsed >= TOKIO_SHUTDOWN_JOIN_TIMEOUT, "{elapsed:?}");
    // Hang protection only: the bound is the timeout, plus scheduling slack.
    assert!(elapsed < Duration::from_secs(30), "{elapsed:?}");
  }

  /// Tokio panics on a waiting shutdown from inside a runtime context; that case must fall back
  /// to the non-blocking shutdown.
  #[test]
  fn shutdown_from_runtime_context_does_not_panic() {
    let rt = tokio::runtime::Builder::new_multi_thread()
      .worker_threads(1)
      .build()
      .unwrap();
    let outer = tokio::runtime::Builder::new_current_thread()
      .build()
      .unwrap();
    outer.block_on(async move { shutdown_tokio_runtime(rt) });
  }
}
