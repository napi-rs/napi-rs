use std::ffi::c_void;
use std::mem;
use std::ptr::{self, NonNull};

use super::TypedArrayType;
use crate::{check_status, sys, Env, Error, Result, Status};

#[cfg(target_family = "wasm")]
extern "C" {
  // Also used by the compat `JsArrayBufferValue` in js_values/arraybuffer.rs.
  pub(crate) fn emnapi_sync_memory(
    env: crate::sys::napi_env,
    js_to_wasm: bool,
    arraybuffer_or_view: *mut crate::sys::napi_value,
    byte_offset: usize,
    length: usize,
  ) -> crate::sys::napi_status;
}

#[cfg(target_family = "wasm")]
fn sync_copied_arraybuffer(
  env: sys::napi_env,
  arraybuffer: &mut sys::napi_value,
  byte_length: usize,
) -> Result<()> {
  check_status!(
    unsafe { emnapi_sync_memory(env, false, arraybuffer, 0, byte_length) },
    "Failed to sync ArrayBuffer memory"
  )
}

/// The data pointer of a view of `length` elements, as Node-API reported it.
///
/// For an empty view Node-API may report any pointer, null included, so a
/// dangling one stands in for it. A non-empty view needs a real address, but
/// emnapi reports the `byteOffset` of a view over the wasm instance's own
/// memory as its address, so such a view that starts at byte 0 comes back as
/// null. No slice can be built from that pointer, so it is an error.
#[inline]
pub(crate) fn view_data_ptr<T>(data: *mut c_void, length: usize, kind: &str) -> Result<NonNull<T>> {
  if length == 0 {
    return Ok(NonNull::dangling());
  }
  match NonNull::new(data.cast()) {
    Some(data) => Ok(data),
    None => Err(null_view_data_error(kind, length)),
  }
}

#[cold]
#[inline(never)]
fn null_view_data_error(kind: &str, length: usize) -> Error {
  Error::new(
    Status::InvalidArg,
    format!(
      "{kind} of length {length} has a null data pointer (on wasm: a view that starts at byte 0 of the module's own memory)"
    ),
  )
}

/// Create an engine-owned `ArrayBuffer` that holds a copy of `bytes`, and
/// return it with its data pointer.
pub(super) fn create_arraybuffer_copy(
  env: sys::napi_env,
  bytes: &[u8],
) -> Result<(sys::napi_value, *mut c_void)> {
  let len = bytes.len();
  let mut arraybuffer_value = ptr::null_mut();
  let mut underlying_data = ptr::null_mut();
  check_status!(
    unsafe { sys::napi_create_arraybuffer(env, len, &mut underlying_data, &mut arraybuffer_value) },
    "Failed to create ArrayBuffer"
  )?;
  // Skip empty input: the data pointer is null then, and emnapi throws
  // "Unknown ArrayBuffer address" when asked to sync an empty buffer.
  if len > 0 {
    unsafe { ptr::copy_nonoverlapping(bytes.as_ptr(), underlying_data.cast(), len) };
    // Under emnapi the data pointer is a separate wasm-side copy of the new JS
    // buffer, so the bytes written there must be pushed to JS.
    #[cfg(target_family = "wasm")]
    sync_copied_arraybuffer(env, &mut arraybuffer_value, len)?;
  }
  Ok((arraybuffer_value, underlying_data))
}

/// Hand `data` over to an external `ArrayBuffer`, and return it with its data
/// pointer. Where the runtime does not support external buffers, the
/// `ArrayBuffer` holds a copy instead and `data` keeps its elements.
///
/// `T` must be a plain number: its elements are copied as bytes.
#[inline]
pub(super) fn external_arraybuffer_from_vec<T>(
  env: sys::napi_env,
  data: &mut Vec<T>,
  err_msg: &str,
) -> Result<(sys::napi_value, *mut T)> {
  let mut arraybuffer_value = ptr::null_mut();
  let mut data_ptr = data.as_mut_ptr();
  let byte_length = data.len() * mem::size_of::<T>();
  let finalize_hint = Box::into_raw(Box::new((data.len(), data.capacity())));
  let mut status = unsafe {
    sys::napi_create_external_arraybuffer(
      env,
      data_ptr.cast(),
      byte_length,
      Some(finalize_slice::<T>),
      finalize_hint.cast(),
      &mut arraybuffer_value,
    )
  };
  if status == sys::Status::napi_no_external_buffers_allowed {
    unsafe {
      let _ = Box::from_raw(finalize_hint);
    }
    let mut underlying_data = ptr::null_mut();
    status = unsafe {
      sys::napi_create_arraybuffer(
        env,
        byte_length,
        &mut underlying_data,
        &mut arraybuffer_value,
      )
    };
    check_status!(status, "{err_msg}")?;
    if byte_length > 0 {
      unsafe {
        ptr::copy_nonoverlapping(data_ptr.cast::<u8>(), underlying_data.cast(), byte_length)
      };
    }
    data_ptr = underlying_data.cast();
  } else {
    check_status!(status, "{err_msg}")?;
    mem::forget(mem::take(data));
  }
  Ok((arraybuffer_value, data_ptr))
}

/// Create an external `ArrayBuffer` over the `len` elements at `data`, and
/// return it with its data pointer. Where the runtime does not support external
/// buffers, the `ArrayBuffer` holds a copy instead, and `finalize_callback` has
/// already run when this returns.
///
/// # Safety
///
/// `data` must be valid for `len` elements until `finalize_callback` runs. `T`
/// must be a plain number: its elements are copied as bytes.
#[inline]
pub(super) unsafe fn external_arraybuffer_from_raw<T, Hint, F: FnOnce(Env, Hint)>(
  env: &Env,
  data: *mut T,
  len: usize,
  finalize_hint: Hint,
  finalize_callback: F,
) -> Result<(sys::napi_value, *mut T)> {
  if data.is_null() || data as *const u8 == crate::EMPTY_VEC.as_ptr() {
    return Err(Error::new(
      Status::InvalidArg,
      "Borrowed data should not be null".to_owned(),
    ));
  }
  let hint_ptr = Box::into_raw(Box::new((finalize_hint, finalize_callback)));
  let mut arraybuffer_value = ptr::null_mut();
  let byte_length = len * mem::size_of::<T>();
  let mut status = unsafe {
    sys::napi_create_external_arraybuffer(
      env.0,
      data.cast(),
      byte_length,
      Some(crate::env::raw_finalize_with_custom_callback::<Hint, F>),
      hint_ptr.cast(),
      &mut arraybuffer_value,
    )
  };
  if status != sys::Status::napi_no_external_buffers_allowed {
    check_status!(status, "Failed to create arraybuffer from data")?;
    return Ok((arraybuffer_value, data));
  }
  let (hint, finalize) = *unsafe { Box::from_raw(hint_ptr) };
  let mut underlying_data = ptr::null_mut();
  status = unsafe {
    sys::napi_create_arraybuffer(
      env.0,
      byte_length,
      &mut underlying_data,
      &mut arraybuffer_value,
    )
  };
  // Copy data before calling finalize, since finalize may free the source data
  if status == sys::Status::napi_ok && byte_length > 0 {
    unsafe { ptr::copy_nonoverlapping(data.cast::<u8>(), underlying_data.cast(), byte_length) };
  }
  // Always call finalize to clean up caller's resources, even on error
  finalize(*env, hint);
  check_status!(status, "Failed to create arraybuffer from data")?;
  // `finalize` reclaimed `data`, so return the engine-owned copy instead.
  Ok((arraybuffer_value, underlying_data.cast()))
}

/// Create a typed array over the first `length` elements of `arraybuffer`.
#[inline]
pub(super) fn create_typedarray(
  env: sys::napi_env,
  typed_array_type: TypedArrayType,
  length: usize,
  arraybuffer: sys::napi_value,
) -> Result<sys::napi_value> {
  let mut napi_val = ptr::null_mut();
  check_status!(
    unsafe {
      sys::napi_create_typedarray(
        env,
        typed_array_type as i32,
        length,
        arraybuffer,
        0,
        &mut napi_val,
      )
    },
    "Create TypedArray failed"
  )?;
  Ok(napi_val)
}

/// The data pointer and length of `napi_val`, which must be a typed array of the
/// `expected` type.
#[inline]
pub(super) fn typed_array_view<T>(
  env: sys::napi_env,
  napi_val: sys::napi_value,
  expected: TypedArrayType,
  kind: &str,
) -> Result<(NonNull<T>, usize)> {
  let mut typed_array_type = 0;
  let mut length = 0;
  let mut data = ptr::null_mut();
  let mut array_buffer = ptr::null_mut();
  let mut byte_offset = 0;
  check_status!(
    unsafe {
      sys::napi_get_typedarray_info(
        env,
        napi_val,
        &mut typed_array_type,
        &mut length,
        &mut data,
        &mut array_buffer,
        &mut byte_offset,
      )
    },
    "Get TypedArray info failed"
  )?;
  if typed_array_type != expected as i32 {
    return Err(Error::new(
      Status::InvalidArg,
      format!("Expected $name, got {typed_array_type}"),
    ));
  }
  // From the docs of `napi_get_typedarray_info`:
  // > [out] data: The underlying data buffer of the node::Buffer. If length is 0, this may be
  // > NULL or any other pointer value.
  //
  // In order to guarantee that `slice::from_raw_parts` is sound, the pointer must be non-null, so
  // let's make sure it always is, even in the case of `napi_get_typedarray_info` returning a null
  // ptr. A non-empty view with a null pointer is an error, see `view_data_ptr`.
  Ok((view_data_ptr(data, length, kind)?, length))
}

#[inline]
pub(super) fn validate_typed_array(
  env: sys::napi_env,
  napi_val: sys::napi_value,
  err_msg: &str,
) -> Result<sys::napi_value> {
  let mut is_typed_array = false;
  check_status!(
    unsafe { sys::napi_is_typedarray(env, napi_val, &mut is_typed_array) },
    "{err_msg}"
  )?;
  if !is_typed_array {
    return Err(Error::new(
      Status::InvalidArg,
      "Expected a TypedArray value".to_owned(),
    ));
  }
  Ok(ptr::null_mut())
}

unsafe extern "C" fn finalize_slice<Data>(
  _env: sys::napi_env,
  finalize_data: *mut c_void,
  finalize_hint: *mut c_void,
) {
  let (length, capacity): (usize, usize) =
    *unsafe { Box::from_raw(finalize_hint as *mut (usize, usize)) };
  if finalize_data.is_null() {
    return;
  }
  unsafe { Vec::from_raw_parts(finalize_data as *mut Data, length, capacity) };
}
