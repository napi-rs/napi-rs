use std::ptr;

use crate::{
  bindgen_prelude::{JsObjectValue, Unknown},
  sys, Error, JsValue, Result, Status, ValueType,
};

/// Takes the exception pending on `env`, if there is one, and returns its message. Runs on
/// the JavaScript thread and keeps no reference to the exception.
pub(super) fn take_exception_message(env: sys::napi_env) -> Option<String> {
  let mut pending = false;
  if unsafe { sys::napi_is_exception_pending(env, &mut pending) } != sys::Status::napi_ok
    || !pending
  {
    return None;
  }
  let mut exception = ptr::null_mut();
  if unsafe { sys::napi_get_and_clear_last_exception(env, &mut exception) } != sys::Status::napi_ok
    || exception.is_null()
  {
    return None;
  }
  Some(rejection_message(unsafe {
    Unknown::from_raw_unchecked(env, exception)
  }))
}

/// Turns an error caught on the JavaScript thread into one that holds no `napi_ref`.
///
/// It clears any exception left pending (a throwing `then`/`catch` getter, for example),
/// which would otherwise wedge later napi calls on this thread. `err` may own a reference
/// to a JavaScript exception; it is dropped here, on the JavaScript thread, because
/// releasing that reference on another thread aborts the process.
pub(super) fn into_owned_error(env: sys::napi_env, err: Error, context: &str) -> Error {
  let mut pending_exception = ptr::null_mut();
  unsafe {
    sys::napi_get_and_clear_last_exception(env, &mut pending_exception);
  }
  let reason = if err.reason.is_empty() {
    format!("{context}: {}", err.status)
  } else {
    err.reason.clone()
  };
  drop(err);
  Error::new(Status::GenericFailure, reason)
}

/// Build an owned error message from a rejected JS value **without** retaining a napi
/// reference. Runs on the JS thread (inside the promise `catch` callback), so the
/// coercions below are valid here; the returned `String` becomes part of an owned
/// `Error` that is then safe to move to — and drop on — any thread.
pub(super) fn rejection_message(value: Unknown) -> String {
  fn from_message_property(value: Unknown) -> Result<String> {
    let object = value.coerce_to_object()?;
    let message = object.get_named_property::<Unknown>("message")?;
    message.coerce_to_string()?.into_utf8()?.into_owned()
  }

  let message = if matches!(value.get_type(), Ok(ValueType::Object)) {
    from_message_property(value).ok()
  } else {
    None
  }
  .unwrap_or_else(|| {
    value
      .coerce_to_string()
      .and_then(|s| s.into_utf8())
      .and_then(|s| s.into_owned())
      .unwrap_or_else(|_| "ReadableStream read error".to_owned())
  });

  // A throwing `message` getter or `toString` above leaves a pending JS exception on
  // the env even though the failed probe was swallowed. Clear it here (on the JS
  // thread) so the caller does not return to JS with an exception still pending — that
  // would let the promise chain throw/reject independently of the error we report.
  let mut pending_exception = ptr::null_mut();
  unsafe {
    sys::napi_get_and_clear_last_exception(value.0.env, &mut pending_exception);
  }
  message
}
