use std::ffi::c_void;
use std::ptr;
use std::sync::Arc;

pub use callback_info::*;
pub use class_accessor::*;
pub(crate) use class_identity::{
  check_class_identity, check_class_identity_strict, class_id_of, ClassId,
};
pub(crate) use conversion_depth::conversion_limit_exceeded;
pub use conversion_depth::{enter_conversion, ConversionGuard};
pub use env::*;
pub use env_registration::{
  env_teardown_class_refs_deleted, env_teardown_custom_gc_released,
  env_teardown_reflect_refs_deleted,
};
pub use inheritance::unwrap_inherited_receiver;
pub use iterator::Generator;
pub use js_values::*;
pub use module_register::*;
pub use native_borrow::*;
pub use type_tag::*;

use super::sys;
use crate::{check_status, Error, JsError, Result, Status};

#[cfg(any(feature = "tokio_rt", feature = "async-runtime"))]
pub mod async_iterator;
#[cfg(any(feature = "tokio_rt", feature = "async-runtime"))]
pub use async_iterator::AsyncGenerator;
mod callback_info;
mod class_accessor;
mod class_identity;
mod conversion_depth;
mod env;
pub(crate) mod env_registration;
mod error;
mod inheritance;
pub mod iterator;
pub(crate) mod js_values;
pub(crate) mod lent_memory;
mod module_register;
mod native_borrow;
mod type_tag;

pub trait ObjectFinalize: Sized {
  #[allow(unused)]
  fn finalize(self, env: Env) -> Result<()> {
    Ok(())
  }
}

#[doc(hidden)]
pub fn panic_to_error(e: Box<dyn std::any::Any + Send>) -> Error {
  let message = {
    if let Some(string) = e.downcast_ref::<String>() {
      string.clone()
    } else if let Some(string) = e.downcast_ref::<&str>() {
      string.to_string()
    } else {
      format!("panic from Rust code: {:?}", e)
    }
  };
  Error::new(Status::GenericFailure, message)
}

pub(crate) fn catch_unwind_safely(f: impl FnOnce()) {
  if let Err(payload) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)) {
    // A malicious panic payload may panic again from Drop. Leaking only that exceptional
    // payload is preferable to a double panic crossing an FFI or teardown boundary.
    std::mem::forget(payload);
  }
}

/// Shared teardown for a wrapped `#[napi]` class instance, used by both the GC
/// finalizer (`raw_finalize_unchecked`) and explicit disposal (`dispose_class_instance`).
///
/// Removes the `REFERENCE_MAP` entry, runs `finalize_callbacks` (dropping any
/// `SharedReference` child views `S` while `T` is still alive), runs
/// `ObjectFinalize::finalize(self, env)` (dropping `T`), deletes `object_ref`,
/// and frees any ZST placeholder last.
///
/// # Safety
///
/// `finalize_data` must be a live wrapped class pointer for `T` that will not be
/// finalized again, and `env` must be its live owning `napi_env` on the JS thread.
pub(crate) unsafe fn finalize_class_instance<T: ObjectFinalize>(
  env: sys::napi_env,
  finalize_data: *mut c_void,
) -> Result<()> {
  let ref_val = release_class_instance_entry(finalize_data);
  unsafe { finish_class_instance::<T>(env, finalize_data, ref_val) }
}

/// The rest of [`finalize_class_instance`] once the entry was released: drops `T`,
/// deletes `object_ref` and frees any ZST placeholder.
///
/// # Safety
///
/// As [`finalize_class_instance`], after `release_class_instance_entry` returned
/// `ref_val` for `finalize_data`.
unsafe fn finish_class_instance<T: ObjectFinalize>(
  env: sys::napi_env,
  finalize_data: *mut c_void,
  ref_val: Option<sys::napi_ref>,
) -> Result<()> {
  let data: Box<T> = unsafe { Box::from_raw(finalize_data.cast()) };
  let finalize_result = data.finalize(Env::from_raw(env));

  if let Some(ref_val) = ref_val {
    delete_class_object_ref(env, ref_val);
  }

  // Released last so the address cannot be reused while the `REFERENCE_MAP`
  // entry keyed on it is still being torn down.
  unsafe { free_empty_class_placeholder::<T>(finalize_data) };

  finalize_result
}

/// Removes the `REFERENCE_MAP` entry of a wrapped class instance, runs its
/// `finalize_callbacks` (dropping any `SharedReference` child views `S`, which
/// borrow `&T`, while `T` is still alive), and drops the map's own
/// `finalize_callbacks` `Arc`. Returns the instance's `object_ref` for the
/// caller to delete. On the instance's JS thread.
fn release_class_instance_entry(finalize_data: *mut c_void) -> Option<sys::napi_ref> {
  // Remove the `REFERENCE_MAP` entry first so neither child finalizers nor
  // `ObjectFinalize::finalize` can observe a stale entry keyed on `finalize_data`.
  let ref_entry = REFERENCE_MAP
    .with(|cell| cell.borrow_mut(|reference_map| reference_map.remove(&finalize_data)));

  let RefEntry {
    info: (_, ref_val, finalize_callbacks_ptr),
    ..
  } = ref_entry?;
  let finalize_callbacks_rc = unsafe { Arc::from_raw(finalize_callbacks_ptr) };

  #[cfg(all(debug_assertions, not(target_family = "wasm")))]
  {
    let rc_strong_count = Arc::strong_count(&finalize_callbacks_rc);
    // If `Arc` strong count is 2, either the finalize of a referenced `Object`
    // ran before `Reference::drop` (process exit), or `Reference::drop` is
    // completing a deferred disposal and its own `Arc` field drops next.
    if rc_strong_count != 1 && rc_strong_count != 2 {
      eprintln!("Arc strong count is: {rc_strong_count}, it should be 1 or 2");
    }
  }
  // Drop `SharedReference` child views `S` (which borrow `&T`) BEFORE
  // reconstructing `Box<T>` and dropping `T`.
  let finalize = unsafe { Box::from_raw(finalize_callbacks_rc.get()) };
  finalize();
  drop(finalize_callbacks_rc);
  Some(ref_val)
}

fn delete_class_object_ref(env: sys::napi_env, ref_val: sys::napi_ref) {
  let delete_reference_status = unsafe { sys::napi_delete_reference(env, ref_val) };
  debug_assert!(
    delete_reference_status == sys::Status::napi_ok,
    "Delete reference in finalize callback failed {}",
    Status::from(delete_reference_status)
  );
}

/// The deferred half of a wrap finalizer that found the instance still borrowed
/// (see `raw_finalize_unchecked`), which already ran `release_class_instance_entry`
/// and deleted `object_ref`: only `T` is left. Runs
/// `ObjectFinalize::finalize(self, env)` (dropping `T`) and frees any ZST
/// placeholder.
///
/// # Safety
///
/// As [`finalize_class_instance`], after the instance's entry was released.
unsafe fn finalize_detached_class_value<T: ObjectFinalize>(
  env: sys::napi_env,
  finalize_data: *mut c_void,
) -> Result<()> {
  let data: Box<T> = unsafe { Box::from_raw(finalize_data.cast()) };
  let finalize_result = data.finalize(Env::from_raw(env));
  unsafe { free_empty_class_placeholder::<T>(finalize_data) };
  finalize_result
}

/// Throws `err` from a deferred `ObjectFinalize::finalize` call only when `env`
/// does not already have a pending exception, so a method's own error is never
/// clobbered.
pub(crate) fn throw_deferred_finalize_error(env: sys::napi_env, err: Error) {
  if env.is_null() {
    return;
  }
  let mut is_pending = false;
  let check = unsafe { sys::napi_is_exception_pending(env, &mut is_pending) };
  if check == sys::Status::napi_ok && !is_pending {
    unsafe { JsError::from(err).throw_into(env) };
  }
}

pub(crate) enum DeferredBatchError {
  JsException(sys::napi_env, sys::napi_value),
  RustError(sys::napi_env, Error),
}

/// Runs a batch of deferred `#[napi(disposable)]` finalizers so that each one
/// starts with no JS exception pending on `env`. A pending exception fails the
/// finalizers' Node-API calls with `Status::PendingException`: the exception of
/// the callback whose borrows held the values (its glue throws before the
/// deferred finalizers run), or one an earlier finalizer threw.
///
/// The batch opens a handle scope of its own. A release can come from an env
/// cleanup hook, where Node has none open and aborts the process on the first
/// handle made: by a finalizer, or by `finish` for the error one returned.
pub(crate) struct DeferredDisposeBatch {
  throw_on_err: bool,
  /// The first non-null env the batch ran on, and the exception that was
  /// pending on it then. That exception is taken off `env` before the first
  /// finalizer runs and thrown again by `finish`, over any finalizer error.
  first_env: Option<(sys::napi_env, Option<sys::napi_value>)>,
  first_err: Option<DeferredBatchError>,
  /// Opened on the first non-null env, before the first finalizer runs, and
  /// closed after `finish` threw: the exceptions above are handles in it. One
  /// scope serves the envs of a batch: they share a thread, and so an isolate.
  /// `None` too when it could not be opened: the finalizers still run.
  scope: Option<HandleScopeGuard>,
}

fn is_exception_pending(env: sys::napi_env) -> bool {
  let mut is_pending = false;
  let status = unsafe { sys::napi_is_exception_pending(env, &mut is_pending) };
  status == sys::Status::napi_ok && is_pending
}

impl DeferredDisposeBatch {
  pub(crate) fn new(throw_on_err: bool) -> Self {
    Self {
      throw_on_err,
      first_env: None,
      first_err: None,
      scope: None,
    }
  }

  /// On the first non-null env, takes the exception pending on it, if any, off
  /// `env` and keeps it for `finish`. Probes once per batch, and only when a
  /// deferred finalizer runs, so a call without a deferred disposal never does.
  fn take_pending_exception(&mut self, env: sys::napi_env) {
    if env.is_null() || self.first_env.is_some() {
      return;
    }
    let mut saved = None;
    if is_exception_pending(env) {
      let mut exc = ptr::null_mut();
      if unsafe { sys::napi_get_and_clear_last_exception(env, &mut exc) } != sys::Status::napi_ok {
        // Left in place: `env_keeps_pending_exception` reports it.
        return;
      }
      saved = Some(exc);
    }
    self.first_env = Some((env, saved));
  }

  /// Whether `env` has a pending exception the batch did not take, which the
  /// isolation below must leave alone: the first env's was taken (or there was
  /// none), so only another env, or one whose exception could not be taken.
  fn env_keeps_pending_exception(&self, env: sys::napi_env) -> bool {
    if env.is_null() {
      return false;
    }
    if matches!(self.first_env, Some((first, _)) if first == env) {
      return false;
    }
    is_exception_pending(env)
  }

  pub(crate) unsafe fn run(
    &mut self,
    env: sys::napi_env,
    ptr: *mut c_void,
    finalize: unsafe fn(sys::napi_env, *mut c_void) -> Result<()>,
    has_more: bool,
  ) {
    if self.scope.is_none() && !env.is_null() {
      self.scope = HandleScopeGuard::open(env);
    }
    self.take_pending_exception(env);
    let has_saved_exception = matches!(self.first_env, Some((_, Some(_))));
    // Clear what a finalizer throws when a later finalizer still has to run, at
    // teardown, after an earlier error, or when `finish` has to throw the saved
    // exception again.
    let need_js_exception_isolation =
      has_more || !self.throw_on_err || self.first_err.is_some() || has_saved_exception;
    let had_preexisting = if need_js_exception_isolation {
      self.env_keeps_pending_exception(env)
    } else {
      false
    };

    let result = unsafe { finalize(env, ptr) };

    if need_js_exception_isolation
      && !had_preexisting
      && !env.is_null()
      && is_exception_pending(env)
    {
      let mut exc = ptr::null_mut();
      if unsafe { sys::napi_get_and_clear_last_exception(env, &mut exc) } == sys::Status::napi_ok {
        if self.throw_on_err && self.first_err.is_none() {
          self.first_err = Some(DeferredBatchError::JsException(env, exc));
        }
        return;
      }
    }

    if self.throw_on_err && self.first_err.is_none() {
      if let Err(err) = result {
        self.first_err = Some(DeferredBatchError::RustError(env, err));
      }
    }
  }

  pub(crate) fn finish(self) {
    // Dropped on return, after the throw below.
    let _scope = self.scope;
    if let Some((env, Some(exc))) = self.first_env {
      // The exception that was pending before the batch wins over the
      // finalizers' errors, as it did when it was left in place.
      unsafe { sys::napi_throw(env, exc) };
      return;
    }
    match self.first_err {
      Some(DeferredBatchError::JsException(env, exc)) => {
        if !env.is_null() && !is_exception_pending(env) {
          unsafe { sys::napi_throw(env, exc) };
        }
      }
      Some(DeferredBatchError::RustError(env, err)) => {
        throw_deferred_finalize_error(env, err);
      }
      None => {}
    }
  }
}

/// `[Symbol.dispose]()` implementation generated for `#[napi(disposable)]` classes.
///
/// Detaches the JS wrapper immediately via `napi_remove_wrap` (so GC never runs
/// the finalizer), then wraps the object again with a disposed sentinel and no
/// finalizer (see `class_identity.rs`). The sentinel marks the instance as
/// disposed for every later unwrap and `[Symbol.dispose]()` call, and it stops
/// any other `napi_wrap` from attaching a payload that would then be read as `T`.
/// If no Rust borrows, `ClassInstance` pins, or `Reference<T>` handles are live,
/// runs `ObjectFinalize::finalize` and drops `T` synchronously; otherwise marks
/// the `REFERENCE_MAP` entry disposed and defers finalization until the last
/// active hold releases.
///
/// # Safety
///
/// Must only be registered as the `[Symbol.dispose]` method of the `#[napi(disposable)]`
/// class `T`.
#[doc(hidden)]
pub unsafe fn dispose_class_instance<T: ObjectFinalize + MaybeTypeTag + 'static>(
  env: sys::napi_env,
  cb: sys::napi_callback_info,
  js_name_nul: &'static str,
) -> sys::napi_value {
  let _napi_native_borrow_barrier = NativeBorrowBarrier::new();
  match unsafe { dispose_class_instance_inner::<T>(env, cb, js_name_nul) } {
    Ok(val) => val,
    Err(err) => {
      unsafe { JsError::from(err).throw_into(env) };
      ptr::null_mut()
    }
  }
}

unsafe fn dispose_class_instance_inner<T: ObjectFinalize + MaybeTypeTag + 'static>(
  env: sys::napi_env,
  cb: sys::napi_callback_info,
  js_name_nul: &'static str,
) -> Result<sys::napi_value> {
  let mut this = ptr::null_mut();
  check_status!(
    unsafe { sys::napi_get_cb_info(env, cb, &mut 0, ptr::null_mut(), &mut this, ptr::null_mut()) },
    "Failed to initialize [Symbol.dispose] call"
  )?;

  let js_name = js_name_nul.trim_end_matches('\0');
  let mut wrapped_val: *mut c_void = ptr::null_mut();
  let unwrap_status = unsafe { sys::napi_unwrap(env, this, &mut wrapped_val) };
  if unwrap_status != sys::Status::napi_ok {
    if unwrap_status == sys::Status::napi_pending_exception {
      return Ok(ptr::null_mut());
    }
    // A disposed instance is still wrapped (with its sentinel).
    return Err(class_identity::wrong_class_error(js_name));
  }

  if class_identity::is_disposed_sentinel(wrapped_val) {
    // Disposed already. Check the class first, so a disposed instance of another
    // class is still rejected as the wrong receiver.
    #[cfg(all(feature = "napi8", not(target_family = "wasm")))]
    unsafe {
      validate_type_tag(env, this, &T::type_tag(), js_name)?;
    }
    #[cfg(not(all(feature = "napi8", not(target_family = "wasm"))))]
    if !class_identity::is_disposed_sentinel_of::<T>(wrapped_val) {
      return Err(class_identity::wrong_class_error(js_name));
    }
    // `[Symbol.dispose]()` is idempotent.
    let mut undef = ptr::null_mut();
    check_status!(
      unsafe { sys::napi_get_undefined(env, &mut undef) },
      "Failed to get undefined"
    )?;
    return Ok(undef);
  }

  // Validate class identity before detaching so a spoofed receiver of another
  // class or an untracked `env.wrap` object can never be removed or finalized as `T`.
  #[cfg(all(feature = "napi8", not(target_family = "wasm")))]
  let sentinel = unsafe {
    validate_type_tag(env, this, &T::type_tag(), js_name)?;
    class_identity::disposed_sentinel()
  };
  #[cfg(not(all(feature = "napi8", not(target_family = "wasm"))))]
  let sentinel = class_identity::disposed_sentinel(
    class_identity::check_class_identity_for_dispose::<T>(wrapped_val, js_name)?,
  );

  // Detach wrapper and reset the GC finalizer so GC will never run
  // `raw_finalize_unchecked` later, while preserving `object_ref` if any
  // `Reference<T>` still exists.
  let mut detached: *mut c_void = ptr::null_mut();
  check_status!(
    unsafe { sys::napi_remove_wrap(env, this, &mut detached) },
    "Failed to detach disposed instance of class `{}`",
    js_name
  )?;

  // Wrap the sentinel at once, before any JS can run (re-entrant calls inside
  // `ObjectFinalize::finalize` must see the instance as disposed too). No
  // finalizer: the sentinel owns nothing. Right after a successful
  // `napi_remove_wrap` this cannot fail (no pending exception, not wrapped); if
  // it does, the disposal still finishes so `T` is not leaked, and the error is
  // reported after it.
  let sentinel_status =
    unsafe { sys::napi_wrap(env, this, sentinel, None, ptr::null_mut(), ptr::null_mut()) };

  let has_live_refs = REFERENCE_MAP.with(|cell| {
    cell.borrow_mut(|map| {
      map.get(&wrapped_val).is_some_and(|entry| {
        let arc = std::mem::ManuallyDrop::new(unsafe { Arc::from_raw(entry.info.2) });
        Arc::strong_count(&arc) > 1
      })
    })
  });

  if native_borrow::schedule_or_defer_dispose(
    env,
    wrapped_val,
    has_live_refs,
    finalize_class_instance::<T>,
  ) {
    // Prevent `WeakReference<T>` from resurrecting the dying instance while
    // active borrows, `ClassInstance` pins, or `Reference<T>` handles remain.
    REFERENCE_MAP.with(|cell| {
      cell.borrow_mut(|map| {
        if let Some(entry) = map.get_mut(&wrapped_val) {
          entry.disposed = true;
        }
      })
    });
  } else {
    unsafe { finalize_class_instance::<T>(env, wrapped_val) }?;
  }

  check_status!(
    sentinel_status,
    "Failed to mark disposed instance of class `{}`",
    js_name
  )?;

  let mut undef = ptr::null_mut();
  check_status!(
    unsafe { sys::napi_get_undefined(env, &mut undef) },
    "Failed to get undefined"
  )?;
  Ok(undef)
}

/// # Safety
///
/// called when node wrapper objects destroyed
#[doc(hidden)]
pub(crate) unsafe extern "C" fn raw_finalize_unchecked<T: ObjectFinalize>(
  env: sys::napi_env,
  finalize_data: *mut c_void,
  _finalize_hint: *mut c_void,
) {
  // Env teardown finalizes an instance even while a pending `async fn` still
  // borrows it (#3748): keep `T` until the last borrow is released. Zero-sized
  // classes wrapped by older `napi-derive` at the shared dangling address are
  // skipped: every such instance shares one borrow state, and there is no memory
  // to keep.
  let shared_zst_address =
    std::mem::size_of::<T>() == 0 && finalize_data == ptr::NonNull::<T>::dangling().as_ptr().cast();
  // Child views first, with `T` alive, as `finalize_class_instance` does. Before the
  // borrows are checked: a view may hold the last one, and its release must not
  // free `T` while later views still run.
  let ref_val = release_class_instance_entry(finalize_data);
  if !shared_zst_address
    && native_borrow::defer_finalize_while_held(
      env,
      finalize_data,
      finalize_detached_class_value::<T>,
    )
  {
    // Everything but `T` is released now, as a plain finalize would: this is the
    // last point where the env is known to be alive. The instance left
    // `REFERENCE_MAP` (a `WeakReference<T>` sees it as dead), its `object_ref` is
    // deleted, and the map's `finalize_callbacks` `Arc` is dropped, so a
    // `Reference<T>` that outlives the env (in a thread local) finds itself the
    // last owner and makes no Node-API call, as before the deferral existed.
    if let Some(ref_val) = ref_val {
      delete_class_object_ref(env, ref_val);
    }
    return;
  }
  if let Err(err) = unsafe { finish_class_instance::<T>(env, finalize_data, ref_val) } {
    let e: JsError = err.into();
    unsafe { e.throw_into(env) };
  }
}

/// # Safety
///
/// called when node buffer is ready for gc
#[doc(hidden)]
pub unsafe extern "C" fn drop_buffer(
  _env: sys::napi_env,
  finalize_data: *mut c_void,
  finalize_hint: *mut c_void,
) {
  #[cfg(all(debug_assertions, not(windows), not(target_family = "wasm")))]
  {
    js_values::BUFFER_DATA.with(|buffer_data| {
      let mut buffer = buffer_data.lock().expect("Unlock Buffer data failed");
      buffer.remove(&(finalize_data as *mut u8));
    });
  }
  let buffer = unsafe { *Box::from_raw(finalize_hint as *mut Buffer) };
  lent_memory::finalize(finalize_data, buffer);
}

/// # Safety
///
/// called when node buffer slice is ready for gc
#[doc(hidden)]
pub unsafe extern "C" fn drop_buffer_slice(
  _env: sys::napi_env,
  finalize_data: *mut c_void,
  finalize_hint: *mut c_void,
) {
  let (len, cap): (usize, usize) = *unsafe { Box::from_raw(finalize_hint.cast()) };
  #[cfg(all(debug_assertions, not(windows), not(target_family = "wasm")))]
  {
    js_values::BUFFER_DATA.with(|buffer_data| {
      let mut buffer = buffer_data.lock().expect("Unlock Buffer data failed");
      buffer.remove(&(finalize_data as *mut u8));
    });
  }
  if finalize_data.is_null() {
    return;
  }
  let data = unsafe { Vec::from_raw_parts(finalize_data.cast::<u8>(), len, cap) };
  lent_memory::finalize(finalize_data, data);
}

/// Create an object with properties
///
/// Uses `napi_create_object` + `napi_define_properties`, which gives a plain object
/// (`Object.prototype`, fast properties, one shared map per shape).
/// `node_api_create_object_with_properties` is not used: V8 builds its objects in
/// dictionary mode, which makes every property read much slower (nodejs/node#66441).
#[doc(hidden)]
#[cfg(not(feature = "noop"))]
#[inline]
pub unsafe fn create_object_with_properties(
  env: sys::napi_env,
  properties: &[sys::napi_property_descriptor],
) -> Result<sys::napi_value> {
  use crate::check_status;

  let mut obj_ptr = std::ptr::null_mut();
  check_status!(
    sys::napi_create_object(env, &mut obj_ptr),
    "Failed to create object",
  )?;

  if !properties.is_empty() {
    check_status!(
      sys::napi_define_properties(env, obj_ptr, properties.len(), properties.as_ptr()),
      "Failed to define properties",
    )?;
  }

  Ok(obj_ptr)
}

#[doc(hidden)]
#[cfg(feature = "noop")]
pub unsafe fn create_object_with_properties(
  _env: sys::napi_env,
  _properties: &[sys::napi_property_descriptor],
) -> Result<sys::napi_value> {
  Ok(std::ptr::null_mut())
}

#[cfg(test)]
mod tests {
  use std::panic::panic_any;

  use super::catch_unwind_safely;

  struct PanickingPanicPayload;

  impl Drop for PanickingPanicPayload {
    fn drop(&mut self) {
      panic!("nested panic payload destructor");
    }
  }

  #[test]
  fn catch_unwind_safely_forgets_panicking_panic_payloads() {
    catch_unwind_safely(|| panic_any(PanickingPanicPayload));
  }

  /// #3748: a wrap finalizer that finds the instance borrowed keeps `T`, but
  /// releases everything else at once: the `REFERENCE_MAP` entry, the child-view
  /// callbacks and the map's `finalize_callbacks` `Arc`, so a `Reference<T>` that
  /// outlives the env is the last owner and makes no Node-API call in its drop.
  #[test]
  fn borrowed_wrap_finalizer_keeps_only_the_value() {
    use std::cell::Cell;
    use std::ffi::c_void;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    use super::{
      acquire_native_borrow_with_env, raw_finalize_unchecked, sys, ObjectFinalize, RefEntry,
      REFERENCE_MAP,
    };

    static KEPT_DROPS: AtomicUsize = AtomicUsize::new(0);
    static VIEWS_DROPPED: AtomicUsize = AtomicUsize::new(0);

    struct Kept(#[allow(dead_code)] u64);
    impl Drop for Kept {
      fn drop(&mut self) {
        KEPT_DROPS.fetch_add(1, Ordering::SeqCst);
      }
    }
    impl ObjectFinalize for Kept {}

    let env = 0x2000usize as sys::napi_env;
    let ptr = Box::into_raw(Box::new(Kept(7)));
    let raw = ptr.cast::<c_void>();
    let views: Box<dyn FnOnce()> = Box::new(|| {
      VIEWS_DROPPED.fetch_add(1, Ordering::SeqCst);
    });
    // The same type the runtime stores in `REFERENCE_MAP`.
    #[allow(clippy::arc_with_non_send_sync)]
    let callbacks = Arc::new(Cell::new(Box::into_raw(views)));
    // The `Arc` a `Reference<T>` holds.
    let reference_arc = callbacks.clone();
    REFERENCE_MAP.with(|cell| {
      cell.borrow_mut(|map| {
        map.insert(
          raw,
          RefEntry {
            info: (raw, std::ptr::null_mut(), Arc::into_raw(callbacks)),
            class_id: Default::default(),
            disposed: false,
          },
        )
      })
    });

    let borrow = acquire_native_borrow_with_env(env, ptr, false).unwrap();
    unsafe { raw_finalize_unchecked::<Kept>(env, raw, std::ptr::null_mut()) };
    assert_eq!(KEPT_DROPS.load(Ordering::SeqCst), 0);
    assert_eq!(VIEWS_DROPPED.load(Ordering::SeqCst), 1);
    assert_eq!(Arc::strong_count(&reference_arc), 1);
    assert!(REFERENCE_MAP.with(|cell| cell.borrow_mut(|map| !map.contains_key(&raw))));

    // The last borrow, released on this thread with the live env, drops `T` once.
    drop(borrow);
    assert_eq!(KEPT_DROPS.load(Ordering::SeqCst), 1);
    assert_eq!(VIEWS_DROPPED.load(Ordering::SeqCst), 1);
  }

  /// #3748: when a child view holds the last borrow of its parent, dropping the
  /// views at finalize must not free `T` while later views still run: `T` goes
  /// after every view.
  #[test]
  fn child_view_releasing_the_last_borrow_keeps_t_until_views_finish() {
    use std::cell::Cell;
    use std::ffi::c_void;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    use super::{
      acquire_native_borrow_with_env, raw_finalize_unchecked, sys, ObjectFinalize, RefEntry,
      REFERENCE_MAP,
    };

    static PARENT_DROPS: AtomicUsize = AtomicUsize::new(0);
    static DROPS_SEEN_BY_LATER_VIEW: AtomicUsize = AtomicUsize::new(usize::MAX);

    struct Parent(#[allow(dead_code)] u64);
    impl Drop for Parent {
      fn drop(&mut self) {
        PARENT_DROPS.fetch_add(1, Ordering::SeqCst);
      }
    }
    impl ObjectFinalize for Parent {}

    let env = 0x3000usize as sys::napi_env;
    let ptr = Box::into_raw(Box::new(Parent(9)));
    let raw = ptr.cast::<c_void>();
    let borrow = acquire_native_borrow_with_env(env, ptr, false).unwrap();
    // Two child views in drop order: the first holds the only borrow, the second
    // still reads the parent when it drops.
    let views: Box<dyn FnOnce()> = Box::new(move || {
      drop(borrow);
      DROPS_SEEN_BY_LATER_VIEW.store(PARENT_DROPS.load(Ordering::SeqCst), Ordering::SeqCst);
    });
    #[allow(clippy::arc_with_non_send_sync)]
    let callbacks = Arc::new(Cell::new(Box::into_raw(views)));
    REFERENCE_MAP.with(|cell| {
      cell.borrow_mut(|map| {
        map.insert(
          raw,
          RefEntry {
            info: (raw, std::ptr::null_mut(), Arc::into_raw(callbacks)),
            class_id: Default::default(),
            disposed: false,
          },
        )
      })
    });

    unsafe { raw_finalize_unchecked::<Parent>(env, raw, std::ptr::null_mut()) };
    assert_eq!(DROPS_SEEN_BY_LATER_VIEW.load(Ordering::SeqCst), 0);
    assert_eq!(PARENT_DROPS.load(Ordering::SeqCst), 1);
  }
}
