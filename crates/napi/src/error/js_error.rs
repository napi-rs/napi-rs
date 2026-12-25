use std::ptr;

use super::{Error, Result};
use crate::{
  bindgen_runtime::ToNapiValue,
  raw::{data_property, exception_pending},
  sys, Env, Status, Unknown,
};

/// Whether `value` is a JavaScript `Error`.
///
/// An [`Error`] may retain an *arbitrary* JavaScript value — see
/// [`Error::from_unknown_without_coercion`], which retains whatever a promise
/// rejected with or a callback threw, primitives included. Handing that value
/// back is what every *conversion* has to do, so the value JavaScript supplied
/// comes back as itself. The two APIs that instead **construct** an error object
/// — `JsError::into_value`, which feeds `napi_throw`, and [`Env::create_error`] —
/// cannot: a primitive there would break their own contract and silently no-op
/// every object operation the caller then performs. They gate reuse on this.
///
/// A failed check reads as "not an error": the caller then synthesizes one,
/// which is always a valid answer.
///
/// [`Env::create_error`]: crate::Env::create_error
///
/// # Safety
///
/// `env` must be valid for the current thread and `value` must belong to it.
pub(crate) unsafe fn is_js_error(env: sys::napi_env, value: sys::napi_value) -> bool {
  let mut is_error = false;
  let status = unsafe { sys::napi_is_error(env, value, &mut is_error) };
  debug_assert!(status == sys::Status::napi_ok, "Check Error failed");
  status == sys::Status::napi_ok && is_error
}

/// Gives `error` the property that an assignment of `code` would create.
unsafe fn define_error_code(
  env: sys::napi_env,
  error: sys::napi_value,
  code: sys::napi_value,
) -> sys::napi_status {
  // emnapi defines a property through a descriptor object, which a polluted `Object.prototype`
  // (`get`, `set`) makes invalid. Its assignment catches what a setter throws.
  if cfg!(target_family = "wasm") {
    return unsafe { sys::napi_set_named_property(env, error, c"code".as_ptr(), code) };
  }
  let attributes = sys::PropertyAttributes::writable
    | sys::PropertyAttributes::enumerable
    | sys::PropertyAttributes::configurable;
  unsafe { sys::napi_define_properties(env, error, 1, &data_property(c"code", code, attributes)) }
}

pub struct JsError<S: AsRef<str> = Status>(Error<S>);

#[cfg(feature = "anyhow")]
impl From<anyhow::Error> for JsError {
  fn from(value: anyhow::Error) -> Self {
    JsError(Error::from(value))
  }
}

pub struct JsTypeError<S: AsRef<str> = Status>(Error<S>);

pub struct JsRangeError<S: AsRef<str> = Status>(Error<S>);

#[cfg(feature = "napi9")]
pub struct JsSyntaxError<S: AsRef<str> = Status>(Error<S>);

macro_rules! impl_object_methods {
  ($js_value:ident, $kind:expr) => {
    impl<S: AsRef<str>> $js_value<S> {
      /// # Safety
      ///
      /// This function is safety if env is not null ptr.
      pub unsafe fn into_value(mut self, env: sys::napi_env) -> sys::napi_value {
        // Reuse the original JS error object when it is safe to read on this
        // thread (owning JS thread). The shared `napi_ref` is released when
        // `self`'s `Arc` drops at the end of this function — never here.
        if let Some(err) = unsafe { self.0.referenced_value(env) } {
          // make sure ref_value is a valid error at first and avoid throw error failed.
          if unsafe { is_js_error(env, err) } {
            return err;
          }
        }

        let error_status = self.0.status.as_ref();
        let status_len = error_status.len();
        let reason_len = self.0.reason.len();
        let mut error_code = ptr::null_mut();
        let mut reason_string = ptr::null_mut();
        let mut js_error = ptr::null_mut();
        // Every step below can fail while the environment is tearing down —
        // e.g. the async-work `complete` callback runs during Worker exit, when
        // the isolate can no longer serve these calls. Bail out with null
        // instead of asserting: `throw_into` reads null as "the env could not
        // build an error object" and skips the throw, because there is nothing
        // left that could receive one.
        if unsafe {
          sys::napi_create_string_utf8(
            env,
            error_status.as_ptr().cast(),
            status_len as isize,
            &mut error_code,
          )
        } != sys::Status::napi_ok
        {
          return ptr::null_mut();
        }
        if unsafe {
          sys::napi_create_string_utf8(
            env,
            self.0.reason.as_ptr().cast(),
            reason_len as isize,
            &mut reason_string,
          )
        } != sys::Status::napi_ok
        {
          return ptr::null_mut();
        }
        // `$kind` would assign `code`, and not catch what a setter on `Error.prototype` throws: that
        // ends up as uncaught, and on wasm it unwinds this function, so a promise stays pending.
        // With an exception pending, `$kind` works but `define_error_code` does not.
        let define_code = !exception_pending(env);
        let created_code = if define_code {
          ptr::null_mut()
        } else {
          error_code
        };
        if unsafe { $kind(env, created_code, reason_string, &mut js_error) } != sys::Status::napi_ok
        {
          return ptr::null_mut();
        }
        if define_code
          && unsafe { define_error_code(env, js_error, error_code) } != sys::Status::napi_ok
          && exception_pending(env)
        {
          return ptr::null_mut();
        }
        if let Some(cause_error) = self.0.cause.take() {
          // Best-effort for the same reason: a failing conversion or property
          // write leaves the error standing without its `cause`.
          if let Ok(cause) = unsafe { ToNapiValue::to_napi_value(env, *cause_error) } {
            if !cause.is_null() {
              unsafe {
                sys::napi_set_named_property(env, js_error, c"cause".as_ptr().cast(), cause)
              };
            }
          }
        }
        js_error
      }

      pub fn into_unknown<'env>(self, env: Env) -> Unknown<'env> {
        let value = unsafe { self.into_value(env.raw()) };
        unsafe { Unknown::from_raw_unchecked(env.raw(), value) }
      }

      /// # Safety
      ///
      /// This function is safety if env is not null ptr.
      pub unsafe fn throw_into(self, env: sys::napi_env) {
        #[cfg(debug_assertions)]
        let reason = self.0.reason.clone();
        let status = self.0.status.as_ref().to_string();
        // Detect whether the env actually has a pending exception before
        // deciding how to surface this error.
        let mut is_pending_exception = false;
        if unsafe { $crate::sys::napi_is_exception_pending(env, &mut is_pending_exception) }
          != $crate::sys::Status::napi_ok
        {
          // The env cannot even report its exception state — it is tearing
          // down — so there is nothing that could receive this error.
          return;
        }
        // Skip re-throwing only when the exception is genuinely pending. An
        // error tagged `PendingException` can be a detached (reference-less)
        // clone — e.g. one produced by `try_clone` off the owning JS thread —
        // whose original JS exception was already cleared, so nothing is
        // pending. Such an error must still be surfaced from `reason` instead of
        // being silently dropped.
        if is_pending_exception && status == Status::PendingException.as_ref() {
          return;
        }
        let js_error = match is_pending_exception {
          true => {
            let mut error_result = std::ptr::null_mut();
            if unsafe { $crate::sys::napi_get_and_clear_last_exception(env, &mut error_result) }
              != $crate::sys::Status::napi_ok
            {
              return;
            }
            error_result
          }
          false => unsafe { self.into_value(env) },
        };
        // `into_value` returns null when the tearing-down env could not build
        // an error object; throwing null would fail the same way.
        if js_error.is_null() {
          return;
        }
        // `napi_throw` refuses to run while the environment is tearing down
        // (Worker exit): `napi_pending_exception` for module API < 10,
        // `napi_cannot_run_js` for API >= 10. Neither is deliverable, so both
        // are tolerated here, and only debug builds assert on any other status.
        #[cfg(debug_assertions)]
        let throw_status = unsafe { sys::napi_throw(env, js_error) };
        #[cfg(not(debug_assertions))]
        unsafe {
          sys::napi_throw(env, js_error)
        };
        #[cfg(debug_assertions)]
        assert!(
          throw_status == sys::Status::napi_ok
            || throw_status == sys::Status::napi_pending_exception
            || throw_status == sys::Status::napi_cannot_run_js,
          "Throw error failed, status: [{}], raw message: \"{}\", raw status: [{}]",
          Status::from(throw_status),
          reason,
          status
        );
      }
    }

    impl<S: AsRef<str>> From<Error<S>> for $js_value<S> {
      fn from(err: Error<S>) -> Self {
        Self(err)
      }
    }

    impl crate::bindgen_prelude::ToNapiValue for $js_value {
      unsafe fn to_napi_value(env: sys::napi_env, val: Self) -> Result<sys::napi_value> {
        // A retained value comes back *verbatim*, with no `napi_is_error` gate.
        // This is a conversion, not a constructor: it is what the promise and
        // async-generator settlement paths run through, and JavaScript may
        // reject with anything — a string, a number, `null` — and must get the
        // same value back. `into_value` cannot be used for this half: it gates
        // reuse on `napi_is_error`, which would replace every non-`Error`
        // rejection with a synthesized one.
        if let Some(retained) = unsafe { val.0.referenced_value(env) } {
          return Ok(retained);
        }
        // Nothing to reuse — the error was built in Rust, or is being converted
        // off the thread that captured it. Synthesize through `into_value`,
        // which uses `$kind`, deliberately NOT `ToNapiValue for Error`: its
        // fallback is `JsError::into_value`, so a `JsTypeError` with no retained
        // value would come back as a plain `Error`.
        Ok(unsafe { val.into_value(env) })
      }
    }
  };
}

impl_object_methods!(JsError, sys::napi_create_error);
impl_object_methods!(JsTypeError, sys::napi_create_type_error);
impl_object_methods!(JsRangeError, sys::napi_create_range_error);
#[cfg(feature = "napi9")]
impl_object_methods!(JsSyntaxError, sys::node_api_create_syntax_error);
