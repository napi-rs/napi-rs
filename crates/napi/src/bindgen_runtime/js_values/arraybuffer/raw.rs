use std::ffi::c_void;
use std::ptr::{self, NonNull};

use crate::{check_status, sys, Error, Result, Status};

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

pub(super) unsafe extern "C" fn finalize_slice<Data>(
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
