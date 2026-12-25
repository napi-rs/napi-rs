#[doc(hidden)]
#[macro_export]
macro_rules! check_status_or_throw {
  ($env:expr, $code:expr, $($msg:tt)*) => {
    if let Err(e) = $crate::check_status!($code, $($msg)*) {
      #[allow(unused_unsafe)]
      unsafe { $crate::JsError::from(e).throw_into($env) };
    }
  };
}

/// The value of `result`, or `None` after throwing its error. For a function that cannot return
/// the error to its caller.
pub(super) fn ok_or_throw<T>(env: crate::sys::napi_env, result: crate::Result<T>) -> Option<T> {
  result
    .map_err(|err| unsafe { crate::JsError::from(err).throw_into(env) })
    .ok()
}
