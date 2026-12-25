//! Small Node-API call sequences that several modules need, on raw handles.

use std::ffi::CStr;
use std::ptr;

use crate::{sys, Error, Result, Status};

/// Whether an exception is pending on `env`. The call has no `NAPI_PREAMBLE`. `false` when it
/// cannot tell.
#[inline]
pub(crate) fn exception_pending(env: sys::napi_env) -> bool {
  let mut pending = false;
  let status = unsafe { sys::napi_is_exception_pending(env, &mut pending) };
  status == sys::Status::napi_ok && pending
}

/// Takes the exception pending on `env`, if any. Neither call has a `NAPI_PREAMBLE`.
pub(crate) fn take_pending_exception(env: sys::napi_env) -> Option<sys::napi_value> {
  if !exception_pending(env) {
    return None;
  }
  let mut exception = ptr::null_mut();
  (unsafe { sys::napi_get_and_clear_last_exception(env, &mut exception) } == sys::Status::napi_ok)
    .then_some(exception)
}

/// `value`, or an error when the handle is empty. A promise cannot be settled with an empty handle:
/// `napi_resolve_deferred` refuses it, and passing it to a function (thenable mode) crashes Node.
pub(crate) fn non_empty(value: sys::napi_value, reason: &str) -> Result<sys::napi_value> {
  if value.is_null() {
    Err(Error::new(Status::InvalidArg, reason))
  } else {
    Ok(value)
  }
}

/// An error when `text` is longer than a JavaScript string can be in 64-bit V8. Node refuses to
/// create such a string, but emnapi throws: that unwinds the wasm frames, and a promise that is
/// about to be rejected stays pending.
#[cfg(target_family = "wasm")]
pub(crate) fn check_string_length(text: &str) -> Result<()> {
  const MAX_LENGTH: usize = (1 << 29) - 24;
  if text.len() > MAX_LENGTH && text.encode_utf16().count() > MAX_LENGTH {
    return Err(Error::new(
      Status::InvalidArg,
      "The text is too long for a JavaScript string",
    ));
  }
  Ok(())
}

/// `new Error('Rejection failed')`, for a promise whose own rejection could not be built. `None`
/// when the env cannot make even that.
pub(crate) fn fallback_rejection(env: sys::napi_env) -> Option<sys::napi_value> {
  let message = "Rejection failed";
  let mut raw_message = ptr::null_mut();
  let mut error = ptr::null_mut();
  // An empty `raw_message` makes the second call fail, and `error` stays empty.
  unsafe {
    sys::napi_create_string_utf8(
      env,
      message.as_ptr().cast(),
      message.len() as isize,
      &mut raw_message,
    );
    sys::napi_create_error(env, ptr::null_mut(), raw_message, &mut error);
  }
  (!error.is_null()).then_some(error)
}

/// Whether the runtime owns the data that was passed to a `napi_create_external_*` call which
/// returned `status`. It also does after a `napi_generic_failure`, for example for data that is
/// too large: Node runs the finalizer then, during the call or later. Bun refuses data larger than
/// 4 GiB with the same status, but never runs the finalizer, so that data leaks.
#[inline]
pub(crate) fn external_data_taken(status: sys::napi_status) -> bool {
  status == sys::Status::napi_ok || status == sys::Status::napi_generic_failure
}

/// `object[key]`, or `None` when the read fails. A failed read may leave an exception pending.
#[inline]
pub(crate) fn named_property(
  env: sys::napi_env,
  object: sys::napi_value,
  key: &CStr,
) -> Option<sys::napi_value> {
  let mut value = ptr::null_mut();
  (unsafe { sys::napi_get_named_property(env, object, key.as_ptr(), &mut value) }
    == sys::Status::napi_ok
    && !value.is_null())
  .then_some(value)
}

/// Describes the data property `name: value` for `napi_define_properties`.
#[inline]
pub(crate) fn data_property(
  name: &'static CStr,
  value: sys::napi_value,
  attributes: sys::napi_property_attributes,
) -> sys::napi_property_descriptor {
  sys::napi_property_descriptor {
    utf8name: name.as_ptr(),
    name: ptr::null_mut(),
    method: None,
    getter: None,
    setter: None,
    value,
    attributes,
    data: ptr::null_mut(),
  }
}
