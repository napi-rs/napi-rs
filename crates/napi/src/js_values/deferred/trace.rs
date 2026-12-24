use std::ptr;

use crate::{check_status, sys, Env, Error, JsValue, Result};

/// A javascript error which keeps a stack trace
/// to the original caller in an asynchronous context.
/// This is required as the stack trace is lost when
/// an error is created in a different thread.
///
/// See this issue for more details:
/// https://github.com/nodejs/node-addon-api/issues/595
#[repr(transparent)]
#[derive(Clone)]
pub(super) struct DeferredTrace(pub(super) sys::napi_ref);

impl DeferredTrace {
  pub(super) fn new(raw_env: sys::napi_env) -> Result<Self> {
    let env = Env::from_raw(raw_env);
    let reason = env.create_string("none")?;

    let mut js_error = ptr::null_mut();
    check_status!(
      unsafe { sys::napi_create_error(raw_env, ptr::null_mut(), reason.raw(), &mut js_error) },
      "Create error in DeferredTrace failed"
    )?;

    let mut result = ptr::null_mut();
    check_status!(
      unsafe { sys::napi_create_reference(raw_env, js_error, 1, &mut result) },
      "Create reference in DeferredTrace failed"
    )?;

    Ok(Self(result))
  }

  pub(super) fn into_rejected(self, raw_env: sys::napi_env, err: Error) -> Result<sys::napi_value> {
    let env = Env::from_raw(raw_env);
    let mut raw = ptr::null_mut();
    check_status!(
      unsafe { sys::napi_get_reference_value(raw_env, self.0, &mut raw) },
      "Failed to get referenced value in DeferredTrace"
    )?;

    // Reject with the exact value the error retained. JavaScript may reject with
    // *anything*, and a value that reached Rust has to come back as itself — not
    // as a synthetic `Error` built around whatever message could be scraped off
    // it. Probing the retained value for a `message` used to decide this, which
    // both replaced every non-`Error` rejection and, for `null`/`undefined`, left
    // the `napi_has_named_property` type error pending so the promise never
    // settled at all. Only an error carrying no retained value — created in Rust,
    // or converted off the owning thread — falls back to the trace object. The
    // shared `napi_ref` is released when `err` drops at the end of the call.
    let err_value = (|| -> Result<sys::napi_value> {
      if let Some(err_raw_value) = unsafe { err.referenced_value(raw_env) } {
        return Ok(err_raw_value);
      }
      // Own data properties, never an assignment. An assignment of `code` runs a setter that
      // JavaScript put on `Error.prototype` or `Object.prototype`, and one that throws left the
      // rejection unbuilt: the promise stayed pending for ever, and the exception was reported
      // as uncaught. `message` keeps the attributes `napi_create_error` gave it (not
      // enumerable); `code` gets the attributes an assignment gave it.
      let message = env.create_string(&err.reason)?;
      let code = env.create_string_from_std(format!("{}", err.status))?;
      let own_data_property =
        |name: &'static std::ffi::CStr, value: sys::napi_value, attributes| {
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
        };
      let properties = [
        own_data_property(
          c"message",
          message.raw(),
          sys::PropertyAttributes::writable | sys::PropertyAttributes::configurable,
        ),
        own_data_property(
          c"code",
          code.raw(),
          sys::PropertyAttributes::writable
            | sys::PropertyAttributes::enumerable
            | sys::PropertyAttributes::configurable,
        ),
      ];
      check_status!(
        unsafe { sys::napi_define_properties(raw_env, raw, properties.len(), properties.as_ptr()) },
        "Failed to define the message and the code in DeferredTrace"
      )?;
      Ok(raw)
    })();
    // Delete the trace reference unconditionally. `self` is consumed here and
    // `DeferredTrace` has no `Drop`, so an early `?` out of the fallback above
    // used to be the last chance to release it — and leaked it instead.
    let delete_status = unsafe { sys::napi_delete_reference(raw_env, self.0) };
    // A failure building the rejection value is the more informative one, so it
    // wins over a failure to delete the reference.
    let err_value = err_value?;
    check_status!(
      delete_status,
      "Failed to delete the reference in DeferredTrace"
    )?;
    Ok(err_value)
  }
}
