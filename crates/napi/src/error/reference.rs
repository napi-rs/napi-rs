use std::ffi::CStr;
use std::ptr;

use super::Error;
use crate::sys;
#[cfg(not(feature = "noop"))]
use crate::Status;

/// Property key of the private holder object used to retain a JS value that
/// `napi_create_reference` cannot reference directly. See
/// [`Error::from_unknown_without_coercion`].
pub(super) const ERROR_VALUE_KEY: &CStr = c"[[ErrorValue]]";

/// Shared owner of a JS error object's thread-affine `napi_ref`.
///
/// One `ErrorRef` backs an `Error` derived from a JS exception and every
/// `try_clone` of it. The `napi_ref` is created once at refcount 1 and is never
/// ref/unref'd for cloning — the number of live `Error` clones is tracked by the
/// `Arc<ErrorRef>` strong count instead (a pure atomic, safe from any thread).
/// The reference itself is released exactly once, when the last `Arc` drops,
/// from `ErrorRef::drop` (directly on the owning JS thread, or routed there via
/// the env's custom-GC TSFN when the last drop happens elsewhere).
pub(crate) struct ErrorRef {
  raw: sys::napi_ref,
  // `true` when `raw` references a private holder object carrying the retained
  // value under [`ERROR_VALUE_KEY`] instead of the value itself. Reads unwrap
  // the holder, so the distinction never escapes `Error`.
  indirect: bool,
  env: sys::napi_env,
  // The thread `raw` was created on, i.e. the only thread whose napi
  // implementation can resolve `env`. Every access to `raw` is gated on it, so a
  // reference that reaches a foreign thread is read as absent and, when no
  // custom-GC handle is available to route the release, deliberately leaked
  // rather than freed off-thread. This is the last line of defence behind
  // `custom_gc`; it is what makes the reference safe on `wasm32-wasip1-threads`,
  // where each agent owns a private `napi_env` table and an off-thread call
  // resolves `env` to `undefined` instead of merely racing.
  owner_thread: std::thread::ThreadId,
  // The owning env's custom-GC handle, captured on the owning JS thread when
  // `raw` is created. Lets the release run safely from any thread: the
  // `napi_ref` is thread-affine, so `napi_reference_unref`/`napi_delete_reference`
  // must run on the owning JS thread (releasing elsewhere mutates V8's
  // `GlobalHandles` concurrently with the JS thread and corrupts it).
  #[cfg(all(feature = "napi4", not(feature = "noop")))]
  pub(super) custom_gc: Option<std::sync::Arc<crate::bindgen_prelude::CustomGcHandle>>,
}

// SAFETY: the raw `napi_ref`/`napi_env` are only ever dereferenced via napi FFI
// on the owning JS thread — `Error::referenced_value` gates reads on `env`
// identity, `owner_thread` and `current_thread_owns_custom_gc`, and
// `ErrorRef::drop` releases on the owning thread directly, hands the reference
// to the env's custom-GC handle, or leaks. Moving or sharing an `ErrorRef`
// (and cloning its `Arc`) only copies/reads the pointer values; it never touches
// V8 off-thread. The captured `Arc<CustomGcHandle>` is itself `Send + Sync`.
// Mirrors the `unsafe impl Send/Sync for Error`.
unsafe impl Send for ErrorRef {}
unsafe impl Sync for ErrorRef {}

impl ErrorRef {
  /// Wraps a freshly created (`refcount == 1`) JS error `napi_ref`, capturing
  /// the current thread's identity and custom-GC handle. Must be called on the
  /// owning JS thread with a non-null `raw`. Every construction site builds an
  /// `ErrorRef` only after `napi_create_reference` succeeds, so `ErrorRef::drop`
  /// can release without a null check.
  pub(crate) fn new(raw: sys::napi_ref, env: sys::napi_env) -> Self {
    debug_assert!(!raw.is_null(), "ErrorRef must wrap a non-null napi_ref");
    // An `Error` is `Send`, so the `Arc<ErrorRef>` inside it can make its last
    // drop on a detached thread after the environment that created it — and the
    // worker that hosted that environment — are gone. Node then unloads a
    // worker-only addon, and `ErrorRef::drop` is code in that image: it crashes
    // on entry, before it could ever observe the aborted custom-GC handle. Pin
    // the image here, at construction, on the environment's own thread — the
    // same reasoning as `ThreadsafeFunctionHandle::new`: environment teardown
    // marks the custom-GC handle aborted and the drop path then no-ops, so a
    // pin placed anywhere on the drop path is skipped in exactly the
    // worker-teardown case it exists for. The pin happens at most once per
    // process; repeats are a single atomic increment. wasm has no loader and no
    // image to unmap.
    #[cfg(all(not(feature = "noop"), not(target_family = "wasm")))]
    crate::bindgen_runtime::retain_current_module_for_unload_safety();
    Self {
      raw,
      indirect: false,
      env,
      owner_thread: std::thread::current().id(),
      #[cfg(all(feature = "napi4", not(feature = "noop")))]
      custom_gc: crate::bindgen_prelude::custom_gc_handle_for_env(env),
    }
  }

  /// Same as [`ErrorRef::new`], but `raw` references a holder object whose
  /// [`ERROR_VALUE_KEY`] property is the retained value.
  pub(super) fn new_indirect(raw: sys::napi_ref, env: sys::napi_env) -> Self {
    let mut value = Self::new(raw, env);
    value.indirect = true;
    value
  }
}

/// Releases a JS error's `napi_ref` on the owning JS thread: unref to 0, then
/// delete. Called exactly once, from `ErrorRef::drop`.
#[cfg(not(feature = "noop"))]
fn release_error_reference(env: sys::napi_env, reference: sys::napi_ref) {
  let mut ref_count = 0;
  let status = unsafe { sys::napi_reference_unref(env, reference, &mut ref_count) };
  if status != sys::Status::napi_ok {
    eprintln!("unref error reference failed: {}", Status::from(status));
    // `ref_count` is meaningless when the unref failed, so deleting on the
    // strength of it would be a guess. Leave the reference to env teardown.
    return;
  }
  if ref_count == 0 {
    let status = unsafe { sys::napi_delete_reference(env, reference) };
    if status != sys::Status::napi_ok {
      eprintln!("delete error reference failed: {}", Status::from(status));
    }
  }
}

#[cfg(not(feature = "noop"))]
impl Drop for ErrorRef {
  fn drop(&mut self) {
    #[cfg(all(feature = "napi4", not(feature = "noop")))]
    if let Some(handle) = self.custom_gc.take() {
      let env = self.env;
      let raw = self.raw;
      // On the env's JS thread while the env runs: release now. Anywhere else, the handle
      // keeps the reference for the JS thread (or for env teardown) to release.
      crate::bindgen_prelude::CustomGcHandle::release_ref(&handle, raw, || {
        release_error_reference(env, raw)
      });
      return;
    }
    // No custom-GC handle captured (pre-napi4 build, or the reference was
    // created before module registration), so there is nothing to route the
    // release through. Releasing is only correct on the owning JS thread; from
    // anywhere else, leak instead. The leak is bounded — env teardown resets the
    // reference's V8 handle, though Node never frees the `napi_ref` box (48 bytes),
    // as it frees only references it owns — whereas an off-thread
    // `napi_reference_unref` corrupts V8's
    // `GlobalHandles` on native and, on `wasm32-wasip1-threads`, faults inside
    // the emnapi shim because the calling agent has no entry for `env`.
    if self.owner_thread != std::thread::current().id() {
      return;
    }
    release_error_reference(self.env, self.raw);
  }
}

impl<S: AsRef<str>> Error<S> {
  /// Reads the referenced JS error object, but only when it is safe to touch on
  /// the current thread. The `napi_ref` is thread-affine, so with a napi4
  /// custom-GC handle we read it only with proof we are on the owning JS thread;
  /// off the owning thread (a shared clone being converted on a foreign env) it
  /// returns `None`, so the caller rebuilds a fresh error from `reason` instead
  /// of dereferencing a foreign env's reference. The captured `env` and owner
  /// thread gate the read the same way when the build carries no custom-GC
  /// machinery (non-`napi4`, or a reference created before module registration),
  /// where there is no handle to compare.
  ///
  /// # Safety
  ///
  /// `env` must be a valid `napi_env` for the current thread.
  pub(crate) unsafe fn referenced_value(&self, env: sys::napi_env) -> Option<sys::napi_value> {
    let error_ref = self.maybe_ref.as_ref()?;
    // A reference belongs to the env it was created in and may only be resolved
    // from that env's thread. Both checks are pure Rust — no napi call is made
    // until the reference is known to be readable here.
    if error_ref.env != env || error_ref.owner_thread != std::thread::current().id() {
      return None;
    }
    #[cfg(all(feature = "napi4", not(feature = "noop")))]
    if let Some(handle) = &error_ref.custom_gc {
      if !crate::bindgen_prelude::current_thread_owns_custom_gc(handle) {
        return None;
      }
    }
    let mut result = ptr::null_mut();
    let status = unsafe { sys::napi_get_reference_value(env, error_ref.raw, &mut result) };
    if status != sys::Status::napi_ok {
      return None;
    }
    if error_ref.indirect {
      // `result` is the private holder object; the retained value is its
      // `ERROR_VALUE_KEY` property. It is a plain data property on an object we
      // created ourselves, so reading it runs no user code.
      let status = unsafe {
        sys::napi_get_named_property(env, result, ERROR_VALUE_KEY.as_ptr().cast(), &mut result)
      };
      if status != sys::Status::napi_ok {
        return None;
      }
    }
    Some(result)
  }
}
