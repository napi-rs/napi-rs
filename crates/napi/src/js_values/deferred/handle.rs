use std::os::raw::c_void;
use std::ptr;
#[cfg(not(target_family = "wasm"))]
use std::sync::atomic::{AtomicU8, AtomicUsize};
use std::sync::{
  atomic::{AtomicBool, Ordering},
  Arc, Mutex,
};

#[cfg(all(doc, not(target_family = "wasm")))]
use super::abandon::{ORIGIN_TASK_RETURNED, ORIGIN_USER};
use super::settle::SettleTarget;
#[cfg(not(target_family = "wasm"))]
use super::DeferredHandleScope;
#[cfg(doc)]
use super::DeferredInner;
use crate::{bindgen_runtime::Object, check_status, sys, Env, Error, Result};

/// Shared between the deferred (and its clones) and the threadsafe function's env teardown hook
/// and finalize callback. Owns the pending threadsafe function: a settle or the `Drop` of the last
/// clone's [`DeferredInner`] takes it (moving the release duty into the queued `DeferredData`),
/// the env teardown hook abort-releases it, whichever locks first. The lock is held across those
/// calls so env teardown cannot finalize the threadsafe function while a call on a foreign thread
/// is inside it.
///
/// `Some(t)` under the lock means: this side still owns `t`'s single thread count, and `t`'s
/// finalize callback has not run, so `t` is alive. Only these take it, always under the lock: a
/// settle, the `Drop`, the teardown hook, the finalize callback, and the error paths of `new`. The
/// lock is always taken before the host's own threadsafe-function mutex, never the other way.
pub(super) struct DeferredHandle {
  pub(super) pending_tsfn: Mutex<Option<sys::napi_threadsafe_function>>,
  /// How many `JsDeferred` values (the first one and its clones) are alive. The last one dropped
  /// abandons the promise. Not the `Arc` count: [`DeferredHookData`] holds one too.
  #[cfg(not(target_family = "wasm"))]
  pub(super) owners: AtomicUsize,
  /// The env that made the deferred. The `Drop` reads it only after it took the threadsafe
  /// function out of `pending_tsfn` under the lock: that proves the env teardown hook has not
  /// run, so the env is alive (the hook is newer than everything that frees the env and its
  /// promise slots).
  #[cfg(not(target_family = "wasm"))]
  pub(super) env: sys::napi_env,
  /// The thread that made the deferred: the env's JavaScript thread.
  #[cfg(not(target_family = "wasm"))]
  pub(super) owner_thread: std::thread::ThreadId,
  /// [`ORIGIN_USER`], `ORIGIN_TASK` or [`ORIGIN_TASK_RETURNED`]. Read only by an abandon on the
  /// owner thread, which is program-ordered after the store: `Relaxed` is enough.
  #[cfg(not(target_family = "wasm"))]
  pub(super) origin: AtomicU8,
  /// The task a generated `#[napi] async fn` call runs, cancelled by the env teardown hook
  /// (see [`CancelOnTeardown`]). Set once, on the JavaScript thread, right after the deferred
  /// is made, so before the hook can run.
  ///
  /// In `AssertUnwindSafe` so `JsDeferred` stays `UnwindSafe` and `RefUnwindSafe`, as it was
  /// before this field: the task (`TaskSlot`) holds `UnsafeCell`s. Only the env teardown hook
  /// reads the slot; no `catch_unwind` caller can see a half-updated task through it.
  #[cfg(not(target_family = "wasm"))]
  pub(super) teardown_cancel:
    std::sync::OnceLock<std::panic::AssertUnwindSafe<Arc<dyn CancelOnTeardown>>>,
}

/// A task cancelled synchronously by its deferred's env teardown hook, on the env's JavaScript
/// thread, while the env is alive (napi-rs#3748).
///
/// Node runs env cleanup hooks before it finalizes the env's wrapped objects, so a task that
/// borrows a `#[napi]` class instance (`&self`, `&mut self`, a `&T` argument) drops its future
/// and releases its borrows here, and the instance's finalizer then frees it as usual.
///
/// The future's `Drop` (and the `Drop` of everything it holds) therefore runs synchronously on
/// the terminating worker's JavaScript thread, inside its env teardown. A `Drop` that blocks
/// delays `worker.terminate()` by as long as it blocks (summed over the pending calls), and one
/// that waits on the terminating worker itself (its `exit` event, its JavaScript thread, a
/// threadsafe function of its env) never returns. Only the hook's waits (for a poll that runs on
/// another thread, for the hand-off of an output) are bounded (see `TEARDOWN_CANCEL_BUDGET` in
/// `tokio_runtime/task_slot.rs`), not the drop.
#[cfg(not(target_family = "wasm"))]
pub(crate) trait CancelOnTeardown: Send + Sync {
  fn cancel_on_teardown(&self, env: sys::napi_env);
}

/// Shared by the env teardown hook and the threadsafe function's finalize callback; boxed, and
/// freed exactly once, by the finalize callback (which during an env teardown runs after the
/// LIFO-ordered cleanup hooks).
pub(super) struct DeferredHookData {
  /// Strong, so the teardown hook and the finalize callback always reach the lock, also while the
  /// last `JsDeferred` is inside its `Drop`. A `Weak` would fail to upgrade there, and nothing
  /// would order that `Drop` against the host freeing the threadsafe function.
  pub(super) handle: Arc<DeferredHandle>,
  /// Whether the env cleanup hook is currently registered: set once registration succeeds,
  /// cleared when the teardown hook runs (Node's teardown drain consumes hooks as it runs them).
  /// The finalize callback only unregisters the hook while this is set — Node-API requires the
  /// removed pair to still be registered, otherwise the process may abort (Bun ≤ 1.2.20 aborts via
  /// `NAPI_PERISH`; fixed in 1.2.21 to match Node's silent no-op).
  pub(super) hook_registered: AtomicBool,
}

// The raw threadsafe-function pointer makes the handle neither `Send` nor `Sync`, but calling a
// threadsafe function from any thread is its documented purpose, and the mutex hands it to
// exactly one consumer.
unsafe impl Send for DeferredHandle {}
unsafe impl Sync for DeferredHandle {}

impl DeferredHandle {
  /// Aborts the threadsafe function this side still owns, on an error path of `new`.
  #[cfg(any(not(target_family = "wasm"), feature = "deferred_trace"))]
  pub(super) fn abort_pending(&self) {
    if let Some(tsfn) = self
      .pending_tsfn
      .lock()
      .expect("JsDeferred pending lock failed")
      .take()
    {
      unsafe {
        sys::napi_release_threadsafe_function(tsfn, sys::ThreadsafeFunctionReleaseMode::abort)
      };
    }
  }
}

/// Aborts the deferred's threadsafe function when its environment starts tearing down, before
/// Node finalizes it. Runs on the environment's thread; the `pending_tsfn` lock serializes it
/// against settles on foreign threads.
#[cfg(not(target_family = "wasm"))]
pub(super) unsafe extern "C" fn deferred_env_teardown_cb(data: *mut c_void) {
  let hook_data = unsafe { &*data.cast::<DeferredHookData>() };
  // The teardown drain consumes this hook as it runs it; the threadsafe function's finalize
  // callback, which runs later in the teardown, must not unregister it a second time.
  hook_data.hook_registered.store(false, Ordering::Release);
  // Taken before the abort below, which lets the threadsafe function's finalize callback free
  // `hook_data`.
  let cancel = hook_data
    .handle
    .teardown_cancel
    .get()
    .map(|task| Arc::clone(&task.0));
  let env = hook_data.handle.env;

  {
    let mut pending = hook_data
      .handle
      .pending_tsfn
      .lock()
      .expect("JsDeferred pending lock failed");
    if let Some(tsfn) = pending.take() {
      let status = unsafe {
        sys::napi_release_threadsafe_function(tsfn, sys::ThreadsafeFunctionReleaseMode::abort)
      };
      debug_assert!(
        status == sys::Status::napi_ok,
        "Abort deferred threadsafe function on env teardown failed"
      );
    }
  }

  // The promise can no longer settle. Drop the task's future now, on this thread with the env
  // alive, so it releases its borrows before Node finalizes the env's wrapped objects. The drop
  // runs user code here, unbounded in time (see `CancelOnTeardown`).
  if let Some(cancel) = cancel {
    // Node runs env cleanup hooks under a `SealHandleScope`, and aborts the process on the first
    // handle made without a scope of its own. The cancel runs code that makes handles: the
    // release of the borrows runs the `ObjectFinalize::finalize` of a class instance disposed
    // while borrowed (`[Symbol.dispose]()` during the call), and throws the error it returns.
    // One scope for the whole cancel: the future's drop, the release and the waker.
    let _scope = DeferredHandleScope::open(env);
    cancel.cancel_on_teardown(env);
  }
}

/// Finalize callback of the deferred's threadsafe function: unregisters the teardown hook (when
/// it is still registered — during an env teardown the drain already consumed it) and frees the
/// shared hook data exactly once.
unsafe extern "C" fn deferred_finalize_cb(
  env: sys::napi_env,
  finalize_data: *mut c_void,
  _finalize_hint: *mut c_void,
) {
  let hook_registered = unsafe { &*finalize_data.cast::<DeferredHookData>() }
    .hook_registered
    .load(Ordering::Acquire);
  #[cfg(not(target_family = "wasm"))]
  if !env.is_null() && hook_registered {
    unsafe {
      sys::napi_remove_env_cleanup_hook(env, Some(deferred_env_teardown_cb), finalize_data)
    };
  }
  #[cfg(target_family = "wasm")]
  {
    let _ = env;
    let _ = hook_registered;
  }

  let hook_data = unsafe { Box::from_raw(finalize_data.cast::<DeferredHookData>()) };
  hook_data
    .handle
    .pending_tsfn
    .lock()
    .expect("JsDeferred pending lock failed")
    .take();
}

pub(super) fn js_deferred_new_raw(
  env: &Env,
  resolve_deferred: sys::napi_threadsafe_function_call_js,
  finalize_data: *mut c_void,
) -> Result<(sys::napi_threadsafe_function, SettleTarget, Object<'_>)> {
  // Same reasoning as `ThreadsafeFunction::create`: a `JsDeferred` is `Send`
  // precisely so a foreign thread can settle it, so this addon's code becomes
  // reachable from a thread that can outlive the environment. `Env::create_deferred`
  // needs only `napi4`, so this path is reachable in a build where no runtime
  // pins the image. Pin on the environment's own thread, at creation.
  #[cfg(all(not(feature = "noop"), not(target_family = "wasm")))]
  crate::bindgen_runtime::retain_current_module_for_unload_safety();

  // Thenable mode: a promise without a `napi_deferred`, so an env torn down before the settle
  // comes back leaks nothing (see `crate::async_work::promise`). Else, as before.
  let (raw_promise, target) = match crate::async_work::create_detached(env.0)? {
    Some((promise, detached)) => (promise, SettleTarget::Thenable(detached)),
    None => {
      let mut raw_promise = ptr::null_mut();
      let mut raw_deferred = ptr::null_mut();
      check_status!(
        unsafe { sys::napi_create_promise(env.0, &mut raw_deferred, &mut raw_promise) },
        "Create promise in JsDeferred failed"
      )?;
      (raw_promise, SettleTarget::Deferred(raw_deferred))
    }
  };
  // The promise is never handed out on an error below: free its slot (thenable mode).
  let fail = |err: Error| {
    target.release(env.0);
    err
  };

  // Create a threadsafe function so we can call back into the JS thread when we are done.
  let mut async_resource_name = ptr::null_mut();
  check_status!(
    unsafe {
      sys::napi_create_string_utf8(
        env.0,
        c"napi_resolve_deferred".as_ptr().cast(),
        22,
        &mut async_resource_name,
      )
    },
    "Create async resource name in JsDeferred failed"
  )
  .map_err(fail)?;

  let mut tsfn = ptr::null_mut();
  check_status!(
    unsafe {
      sys::napi_create_threadsafe_function(
        env.0,
        ptr::null_mut(),
        ptr::null_mut(),
        async_resource_name,
        0,
        1,
        finalize_data,
        Some(deferred_finalize_cb),
        // The settle target travels in each queued `DeferredData`.
        ptr::null_mut(),
        resolve_deferred,
        &mut tsfn,
      )
    },
    "Create threadsafe function in JsDeferred failed"
  )
  .map_err(fail)?;

  let promise = Object::from_raw(env.0, raw_promise);

  Ok((tsfn, target, promise))
}
