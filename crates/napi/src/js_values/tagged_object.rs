use std::any::{type_name, TypeId};
use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::ptr;
use std::sync::{LazyLock, Mutex};

use crate::{check_status, sys, Error, Result, Status};

#[repr(C)]
pub struct TaggedObject<T> {
  type_id: TypeId,
  pub(crate) object: Option<T>,
}

impl<T: 'static> TaggedObject<T> {
  pub fn new(object: T) -> Self {
    TaggedObject {
      type_id: TypeId::of::<T>(),
      object: Some(object),
    }
  }
}

/// Live payloads wrapped by `Object::wrap`/`Env::wrap`. `napi_unwrap` and
/// `napi_remove_wrap` hand back an untyped payload pointer, so before reading
/// a wrapped object's payload as `TaggedObject<T>` the pointer must be in this
/// set: `#[napi]` class instances wrap a bare `*mut T` instead, and their
/// first bytes are not a `TaggedObject` header. Pure-JS code has no way to
/// insert into the set, so the check holds on every N-API version and on wasm.
/// Entries are inserted after a successful `napi_wrap` and removed by
/// `remove_wrapped`/`drop_wrapped` and by the wrap finalizer.
static WRAPPED_OBJECT_PAYLOADS: LazyLock<Mutex<HashSet<usize>>> =
  LazyLock::new(|| Mutex::new(HashSet::new()));

fn register_payload(ptr: *mut c_void) {
  WRAPPED_OBJECT_PAYLOADS.lock().unwrap().insert(ptr as usize);
}

fn unregister_payload(ptr: *mut c_void) {
  WRAPPED_OBJECT_PAYLOADS
    .lock()
    .unwrap()
    .remove(&(ptr as usize));
}

fn is_registered_payload(ptr: *const c_void) -> bool {
  WRAPPED_OBJECT_PAYLOADS
    .lock()
    .unwrap()
    .contains(&(ptr as usize))
}

/// Live payloads this binary handed to napi as untyped `data` pointers through
/// `napi_create_external` or `napi_set_instance_data`. `napi_get_value_external`
/// and `napi_get_instance_data` hand such a pointer back untyped, and the value
/// it hangs off can come from foreign native code — another addon, or a sibling
/// copy of this crate — carrying an arbitrary `data` pointer that may be
/// misaligned, dangling, or point into an allocation too small for the expected
/// payload header. Before a returned pointer may be cast to `Payload`, an entry
/// for it must exist here carrying `TypeId::of::<Payload>()`; pure-JS code has
/// no way to insert into the map, so a hit proves the pointer is a live
/// allocation of exactly `Payload` owned by this binary, and no in-memory
/// header read is needed. Entries are inserted after the napi call succeeds and
/// removed by the payload's finalizer (`finalize_external_payload` /
/// `set_instance_finalize_callback`), so the registry never outlives the
/// allocation; instance-data payloads overwritten by a later
/// `napi_set_instance_data` stay registered, mirroring the leaked payload box.
static NATIVE_PAYLOADS: LazyLock<Mutex<HashMap<usize, TypeId>>> =
  LazyLock::new(|| Mutex::new(HashMap::new()));

pub(crate) fn register_native_payload<Payload: 'static>(ptr: *mut c_void) {
  NATIVE_PAYLOADS
    .lock()
    .unwrap()
    .insert(ptr as usize, TypeId::of::<Payload>());
}

pub(crate) fn unregister_native_payload(ptr: *mut c_void) {
  NATIVE_PAYLOADS.lock().unwrap().remove(&(ptr as usize));
}

/// `true` only while `ptr` is a live payload this binary registered as
/// `Payload` — so casting it to `*mut Payload` stays inside a live allocation.
pub(crate) fn is_registered_native_payload<Payload: 'static>(ptr: *const c_void) -> bool {
  NATIVE_PAYLOADS
    .lock()
    .unwrap()
    .get(&(ptr as usize))
    .is_some_and(|type_id| *type_id == TypeId::of::<Payload>())
}

/// `napi_create_external` finalizer for payloads registered in
/// `NATIVE_PAYLOADS` (`External<T>` and `Env::create_external`): deregisters the
/// payload before freeing it, so the registry never outlives the allocation.
///
/// Env teardown (a terminated worker) finalizes an external even while a native
/// borrow still holds its payload (#3748): an `async fn` taking `&External<T>`
/// whose poll did not return within the teardown wait, or an `ExternalRef<T>`
/// that a `#[napi]` class instance finalized later still holds. Then only the
/// payload drop waits for the last borrow (see `defer_finalize_while_held`); the
/// rest is released now, while the env is alive. When the last borrow is
/// released on another thread or after the env's teardown on its thread ended,
/// the payload is leaked, never dropped there or freed under the borrow. The one
/// exception is an `ExternalRef<T>` that outlives its env on the env's thread (a
/// `thread_local` dropped at thread exit): its drop cannot know that Node freed
/// the env, so it drops the payload and calls Node-API on the freed env, as its
/// `napi_delete_reference` did before #3748. That use is not supported.
///
/// While the env runs, a borrowed external is never finalized: the borrow keeps
/// its JS value alive. So a GC finalize, the common case, skips the borrow lookup
/// when `env` still has its live registration record on this thread. Env teardown
/// removes the record in its cleanup hook, which Node runs before it finalizes the
/// env's externals; an env without a record does the lookup.
pub(crate) unsafe extern "C" fn finalize_external_payload<Payload>(
  env: sys::napi_env,
  finalize_data: *mut c_void,
  finalize_hint: *mut c_void,
) {
  unregister_native_payload(finalize_data);
  if !env_is_live(env)
    && crate::bindgen_runtime::defer_finalize_while_held(
      env,
      finalize_data,
      drop_detached_external_payload::<Payload>,
    )
  {
    unsafe { crate::release_size_hint(env, finalize_hint) };
    return;
  }
  unsafe { crate::raw_finalize::<Payload>(env, finalize_data, finalize_hint) }
}

/// Whether `env` has a live registration record on this thread: it is not being
/// torn down.
fn env_is_live(env: sys::napi_env) -> bool {
  #[cfg(not(feature = "noop"))]
  {
    use crate::bindgen_runtime::env_registration::{env_state, EnvState};
    matches!(env_state(env), EnvState::Live(_))
  }
  #[cfg(feature = "noop")]
  {
    let _ = env;
    false
  }
}

/// The deferred half of [`finalize_external_payload`] for a payload that was
/// still borrowed: drops it. Runs only on the payload's JS thread (see
/// `defer_finalize_while_held`), so a `!Send` payload stays on its thread.
///
/// # Safety
///
/// `finalize_data` is the `Box<Payload>` of an external whose finalizer deferred
/// its drop, called once.
unsafe fn drop_detached_external_payload<Payload>(
  _env: sys::napi_env,
  finalize_data: *mut c_void,
) -> Result<()> {
  drop(unsafe { Box::from_raw(finalize_data.cast::<Payload>()) });
  Ok(())
}

/// Wrap finalizer for `Object::wrap`/`Env::wrap` payloads: deregister the
/// payload before freeing it, so the registry never outlives the allocation.
unsafe extern "C" fn finalize_tagged_object<T>(
  env: sys::napi_env,
  finalize_data: *mut c_void,
  finalize_hint: *mut c_void,
) {
  unregister_payload(finalize_data);
  unsafe { crate::raw_finalize::<TaggedObject<T>>(env, finalize_data, finalize_hint) }
}

/// Shared validation for `Object::unwrap`/`remove_wrapped` and their
/// compat-mode `Env` twins: peek the payload wrapped in `obj` and confirm it
/// is a live `TaggedObject<T>` produced by `Object::wrap`/`Env::wrap` before
/// any in-memory `TypeId` read on the payload pointer.
///
/// Registry membership proves this binary wrapped the payload and that it was
/// not detached or finalized since, so the header read below stays within the
/// allocation. The `TypeId` comparison then pins down `T`: the registry keys
/// on the pointer alone, which cannot tell apart payloads of different types;
/// `TypeId` can (including same-named types from different crate versions).
///
/// Returns the validated payload pointer. Callers either borrow it (`unwrap`)
/// or detach it with `napi_remove_wrap` and free it (`remove_wrapped`).
///
/// # Safety
///
/// `env` must be a valid napi env pointer and `obj` a valid js object. The
/// returned pointer is owned by the wrap; it must not be freed except after a
/// successful `napi_remove_wrap`.
pub(crate) unsafe fn unwrap_tagged_object<T: 'static>(
  env: sys::napi_env,
  obj: sys::napi_value,
) -> Result<*mut TaggedObject<T>> {
  let mut payload: *mut c_void = ptr::null_mut();
  check_status!(
    unsafe { sys::napi_unwrap(env, obj, &mut payload) },
    "Failed to unwrap value of the Object"
  )?;
  let invalid_arg = || {
    Error::new(
      Status::InvalidArg,
      format!(
        "Invalid argument, {} on unwrap is not the type of wrapped object",
        type_name::<T>()
      ),
    )
  };
  if payload.is_null() {
    return Err(invalid_arg());
  }
  if !is_registered_payload(payload) {
    return Err(invalid_arg());
  }
  let type_id = payload as *const TypeId;
  if unsafe { *type_id } == TypeId::of::<T>() {
    Ok(payload as *mut TaggedObject<T>)
  } else {
    Err(invalid_arg())
  }
}

/// `Object::wrap` and `Env::wrap`: `native_object` is dropped when `obj` is
/// finalized, or at once when wrapping fails.
///
/// # Safety
///
/// `env` must be a valid napi env pointer and `obj` a valid js object.
pub(crate) unsafe fn wrap_tagged_object<T: 'static>(
  env: sys::napi_env,
  obj: sys::napi_value,
  native_object: T,
  size_hint: Option<usize>,
) -> Result<()> {
  let tagged_object = Box::into_raw(Box::new(TaggedObject::new(native_object)));
  let size_hint_ptr = Box::into_raw(Box::new(size_hint.unwrap_or(0) as i64));
  if let Err(err) = check_status!(unsafe {
    sys::napi_wrap(
      env,
      obj,
      tagged_object.cast(),
      Some(finalize_tagged_object::<T>),
      size_hint_ptr.cast(),
      ptr::null_mut(),
    )
  }) {
    drop(unsafe { Box::from_raw(tagged_object) });
    drop(unsafe { Box::from_raw(size_hint_ptr) });
    return Err(err);
  }
  // Register the payload so `unwrap`/`remove_wrapped` can confirm it is a
  // live `TaggedObject` produced by this API before dereferencing it.
  register_payload(tagged_object.cast());
  Ok(())
}

/// `Object::remove_wrapped` and `Env::drop_wrapped`: detaches the payload of
/// `obj` and drops it.
///
/// # Safety
///
/// `env` must be a valid napi env pointer and `obj` a valid js object.
pub(crate) unsafe fn remove_wrapped_tagged_object<T: 'static>(
  env: sys::napi_env,
  obj: sys::napi_value,
) -> Result<()> {
  unsafe {
    // Validate before detaching: on mismatch the wrap and its finalizer must
    // stay intact.
    unwrap_tagged_object::<T>(env, obj)?;
    let mut detached = ptr::null_mut();
    check_status!(sys::napi_remove_wrap(env, obj, &mut detached))?;
    unregister_payload(detached);
    drop(Box::from_raw(detached as *mut TaggedObject<T>));
    Ok(())
  }
}

#[cfg(test)]
mod tests {
  use std::ffi::c_void;
  use std::sync::atomic::{AtomicUsize, Ordering};

  use super::{finalize_external_payload, is_registered_native_payload, register_native_payload};
  use crate::bindgen_runtime::{acquire_native_borrow, acquire_native_borrow_with_env, External};
  use crate::sys;

  static PAYLOAD_DROPS: AtomicUsize = AtomicUsize::new(0);

  struct Payload(#[allow(dead_code)] u64);

  impl Drop for Payload {
    fn drop(&mut self) {
      PAYLOAD_DROPS.fetch_add(1, Ordering::SeqCst);
    }
  }

  fn new_external() -> (*mut c_void, *mut c_void) {
    let ptr = Box::into_raw(Box::new(External::new(Payload(7)))).cast::<c_void>();
    register_native_payload::<External<Payload>>(ptr);
    // A zero hint: freed without a Node-API call.
    let hint = Box::into_raw(Box::new(0i64)).cast::<c_void>();
    (ptr, hint)
  }

  /// #3748: env teardown finalizes an external that an `async fn` or an
  /// `ExternalRef` still borrows. The payload drop waits for the last borrow;
  /// the registry entry and the size hint are released at once.
  #[test]
  fn external_finalizer_waits_for_the_last_borrow() {
    let env = 0x6000usize as sys::napi_env;

    // Nothing borrows it: freed now.
    let (ptr, hint) = new_external();
    unsafe { finalize_external_payload::<External<Payload>>(env, ptr, hint) };
    assert_eq!(PAYLOAD_DROPS.load(Ordering::SeqCst), 1);
    assert!(!is_registered_native_payload::<External<Payload>>(ptr));

    // Borrowed: the payload stays until the last borrow, released on this thread
    // with the env, drops it.
    let (ptr, hint) = new_external();
    let first = acquire_native_borrow_with_env(env, ptr, false).unwrap();
    let second = acquire_native_borrow_with_env(env, ptr, false).unwrap();
    unsafe { finalize_external_payload::<External<Payload>>(env, ptr, hint) };
    assert_eq!(PAYLOAD_DROPS.load(Ordering::SeqCst), 1);
    assert!(!is_registered_native_payload::<External<Payload>>(ptr));
    // Still borrowed: a mutable borrow conflicts.
    assert!(acquire_native_borrow(ptr, true).is_err());
    drop(first);
    assert_eq!(PAYLOAD_DROPS.load(Ordering::SeqCst), 1);
    drop(second);
    assert_eq!(PAYLOAD_DROPS.load(Ordering::SeqCst), 2);
    // The borrow state went with the last release.
    drop(acquire_native_borrow(ptr, true).unwrap());

    // The last borrow is released without a live env (a future dropped on a
    // runtime thread after the env is gone): the payload is leaked, never dropped.
    let (ptr, hint) = new_external();
    let borrow = acquire_native_borrow(ptr, false).unwrap();
    unsafe { finalize_external_payload::<External<Payload>>(env, ptr, hint) };
    drop(borrow);
    assert_eq!(PAYLOAD_DROPS.load(Ordering::SeqCst), 2);
    drop(acquire_native_borrow(ptr, true).unwrap());
  }
}
