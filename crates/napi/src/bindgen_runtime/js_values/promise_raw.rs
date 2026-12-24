use std::ffi::{c_void, CStr};
use std::marker::PhantomData;
use std::ptr;

use crate::bindgen_runtime::Promise;
use crate::{
  bindgen_prelude::{
    FromNapiValue, JsObjectValue, Result, ToNapiValue, TypeName, ValidateNapiValue,
  },
  check_status, sys, Env, Error, JsValue, Status, Value, ValueType,
};

#[derive(Clone, Copy)]
pub struct PromiseRaw<'env, T> {
  pub(crate) inner: sys::napi_value,
  env: sys::napi_env,
  _phantom: &'env PhantomData<T>,
}

impl<'env, T> JsValue<'env> for PromiseRaw<'env, T> {
  fn value(&self) -> Value {
    Value {
      env: self.env,
      value: self.inner,
      value_type: ValueType::Object,
    }
  }
}

impl<'env, T> JsObjectValue<'env> for PromiseRaw<'env, T> {}

impl<T> TypeName for PromiseRaw<'_, T> {
  fn type_name() -> &'static str {
    "Promise"
  }

  fn value_type() -> crate::ValueType {
    crate::ValueType::Object
  }
}

impl<T> ValidateNapiValue for PromiseRaw<'_, T> {
  unsafe fn validate(
    env: napi_sys::napi_env,
    napi_val: napi_sys::napi_value,
  ) -> Result<napi_sys::napi_value> {
    validate_promise(env, napi_val)
  }
}

impl<T> FromNapiValue for PromiseRaw<'_, T> {
  unsafe fn from_napi_value(env: napi_sys::napi_env, value: napi_sys::napi_value) -> Result<Self> {
    Ok(PromiseRaw::new(env, value))
  }
}

impl<T> PromiseRaw<'_, T> {
  pub fn new(env: sys::napi_env, inner: sys::napi_value) -> Self {
    Self {
      inner,
      env,
      _phantom: &PhantomData,
    }
  }
}

impl<'env, T> PromiseRaw<'env, T> {
  /// Calls the `method` property of the promise with a callback function that runs
  /// `trampoline` over the boxed `Option<Cb>`.
  #[inline]
  fn attach_callback<Cb, R>(
    &self,
    method: &CStr,
    trampoline: crate::Callback,
    cb: Cb,
    create_err: &str,
    call_err: &str,
  ) -> Result<PromiseRaw<'env, R>> {
    let mut method_fn = ptr::null_mut();
    check_status!(unsafe {
      sys::napi_get_named_property(self.env, self.inner, method.as_ptr(), &mut method_fn)
    })?;
    let mut callback = ptr::null_mut();
    let rust_cb = Box::into_raw(Box::new(Some(cb)));
    let create_status = unsafe {
      sys::napi_create_function(
        self.env,
        method.as_ptr(),
        method.to_bytes().len() as isize,
        Some(trampoline),
        rust_cb.cast(),
        &mut callback,
      )
    };
    if create_status != sys::Status::napi_ok {
      drop(unsafe { Box::from_raw(rust_cb) });
    }
    check_status!(create_status, "{create_err}")?;

    // Attach the finalizer to the callback function itself, so the boxed
    // callback lives exactly as long as the callback is callable. Wrapping
    // the returned promise instead would let a thenable that stashes the
    // callback invoke it after the box has been freed.
    // Note: we don't use `napi_add_finalizer` here because it requires `napi5`
    //
    // The finalizer is attached BEFORE `napi_call_function`, which runs user
    // JavaScript (the `method` property): if that call fails, the wrap owns
    // the box and the GC frees it once the callback function is collectable.
    let wrap_status = unsafe {
      sys::napi_wrap(
        self.env,
        callback,
        rust_cb.cast(),
        Some(promise_callback_finalizer::<Cb>),
        ptr::null_mut(),
        ptr::null_mut(),
      )
    };
    if wrap_status != sys::Status::napi_ok {
      drop(unsafe { Box::from_raw(rust_cb) });
    }
    check_status!(wrap_status, "Wrap finalizer for PromiseRaw failed")?;

    let mut new_promise = ptr::null_mut();
    check_status!(
      unsafe {
        sys::napi_call_function(
          self.env,
          self.inner,
          method_fn,
          1,
          [callback].as_ptr(),
          &mut new_promise,
        )
      },
      "{call_err}"
    )?;

    Ok(PromiseRaw::new(self.env, new_promise))
  }
}

impl<'env, T: ToNapiValue> PromiseRaw<'env, T> {
  /// Create a new promise and resolve it with the given value
  pub fn resolve(env: &Env, value: T) -> Result<Self> {
    let mut deferred = ptr::null_mut();
    let mut promise = ptr::null_mut();
    check_status!(
      unsafe { sys::napi_create_promise(env.0, &mut deferred, &mut promise) },
      "Failed to create promise"
    )?;
    check_status!(
      unsafe {
        sys::napi_resolve_deferred(env.0, deferred, ToNapiValue::to_napi_value(env.0, value)?)
      },
      "Failed to resolve promise"
    )?;
    Ok(PromiseRaw::new(env.0, promise))
  }

  /// Create a new promise and reject it with the given error
  pub fn reject<E: ToNapiValue>(env: &Env, error: E) -> Result<Self> {
    let mut deferred = ptr::null_mut();
    let mut promise = ptr::null_mut();
    check_status!(
      unsafe { sys::napi_create_promise(env.0, &mut deferred, &mut promise) },
      "Failed to create promise"
    )?;
    check_status!(
      unsafe {
        sys::napi_reject_deferred(env.0, deferred, ToNapiValue::to_napi_value(env.0, error)?)
      },
      "Failed to reject promise"
    )?;
    Ok(PromiseRaw::new(env.0, promise))
  }
}

impl<'env, T: FromNapiValue> PromiseRaw<'env, T> {
  /// Promise.then method
  pub fn then<'then, Callback, U>(&self, cb: Callback) -> Result<PromiseRaw<'env, U>>
  where
    U: ToNapiValue,
    Callback: 'then + FnOnce(CallbackContext<T>) -> Result<U>,
  {
    self.attach_callback(
      c"then",
      raw_promise_then_callback::<T, U, Callback>,
      cb,
      "Create then function for PromiseRaw failed",
      "Call the PromiseRaw::then failed",
    )
  }

  /// Promise.catch method
  pub fn catch<'catch, E, U, Callback>(&self, cb: Callback) -> Result<PromiseRaw<'env, U>>
  where
    E: FromNapiValue,
    U: ToNapiValue,
    Callback: 'catch + FnOnce(CallbackContext<E>) -> Result<U>,
  {
    self.attach_callback(
      c"catch",
      raw_promise_catch_callback::<E, U, Callback>,
      cb,
      "Create catch function for PromiseRaw failed",
      "Call the PromiseRaw::catch failed",
    )
  }

  /// Promise.finally method
  pub fn finally<'finally, U, Callback>(&mut self, cb: Callback) -> Result<PromiseRaw<'env, T>>
  where
    U: ToNapiValue,
    Callback: 'finally + FnOnce(Env) -> Result<U>,
  {
    self.attach_callback(
      c"finally",
      raw_promise_finally_callback::<U, Callback>,
      cb,
      "Create then function for PromiseRaw failed",
      "Call then callback on PromiseRaw failed",
    )
  }

  /// Convert `PromiseRaw<T>` to `Promise<T>`
  ///
  /// So you can await the Promise in Rust
  pub fn into_sendable_promise(self) -> Result<Promise<T>> {
    unsafe { Promise::from_napi_value(self.env, self.inner) }
  }
}

pub(crate) fn validate_promise(
  env: napi_sys::napi_env,
  napi_val: napi_sys::napi_value,
) -> Result<sys::napi_value> {
  let mut is_promise = false;
  check_status!(
    unsafe { crate::sys::napi_is_promise(env, napi_val, &mut is_promise) },
    "Failed to check if value is promise"
  )?;
  if !is_promise {
    let mut deferred = ptr::null_mut();
    let mut promise = ptr::null_mut();
    check_status!(
      unsafe { crate::sys::napi_create_promise(env, &mut deferred, &mut promise) },
      "Failed to create promise"
    )?;
    const INVALID_ARG: &[u8; 11] = b"InvalidArg\0";
    let mut err = ptr::null_mut();
    let mut code = ptr::null_mut();
    let mut message = ptr::null_mut();
    check_status!(
      unsafe {
        crate::sys::napi_create_string_utf8(env, INVALID_ARG.as_ptr().cast(), 10, &mut code)
      },
      "Failed to create error message"
    )?;
    check_status!(
      unsafe {
        crate::sys::napi_create_string_utf8(
          env,
          c"Expected Promise object".as_ptr().cast(),
          23,
          &mut message,
        )
      },
      "Failed to create error message"
    )?;
    check_status!(
      unsafe { crate::sys::napi_create_error(env, code, message, &mut err) },
      "Failed to create rejected error"
    )?;
    check_status!(
      unsafe { crate::sys::napi_reject_deferred(env, deferred, err) },
      "Failed to reject promise in validate"
    )?;
    return Ok(promise);
  }
  Ok(ptr::null_mut())
}

unsafe extern "C" fn raw_promise_then_callback<T, U, Cb>(
  env: sys::napi_env,
  cbinfo: sys::napi_callback_info,
) -> sys::napi_value
where
  T: FromNapiValue,
  U: ToNapiValue,
  Cb: FnOnce(CallbackContext<T>) -> Result<U>,
{
  handle_settled_callback::<T, U, Cb>(
    env,
    cbinfo,
    "Get callback info from then callback failed",
    "Promise then callback was called more than once",
  )
  .unwrap_or_else(|err| throw_error(env, err, "Error in Promise.then"))
}

unsafe extern "C" fn raw_promise_catch_callback<E, U, Cb>(
  env: sys::napi_env,
  cbinfo: sys::napi_callback_info,
) -> sys::napi_value
where
  E: FromNapiValue,
  U: ToNapiValue,
  Cb: FnOnce(CallbackContext<E>) -> Result<U>,
{
  handle_settled_callback::<E, U, Cb>(
    env,
    cbinfo,
    "Get callback info from catch callback failed",
    "Promise catch callback was called more than once",
  )
  .unwrap_or_else(|err| throw_error(env, err, "Error in Promise.catch"))
}

#[inline]
fn handle_settled_callback<T, U, Cb>(
  env: sys::napi_env,
  cbinfo: sys::napi_callback_info,
  info_err: &str,
  reused_err: &str,
) -> Result<sys::napi_value>
where
  T: FromNapiValue,
  U: ToNapiValue,
  Cb: FnOnce(CallbackContext<T>) -> Result<U>,
{
  let _napi_native_borrow_barrier = crate::bindgen_runtime::NativeBorrowBarrier::new();
  let mut callback_values = [ptr::null_mut()];
  let mut rust_cb = ptr::null_mut();
  check_status!(
    unsafe {
      sys::napi_get_cb_info(
        env,
        cbinfo,
        &mut 1,
        callback_values.as_mut_ptr(),
        ptr::null_mut(),
        &mut rust_cb,
      )
    },
    "{info_err}"
  )?;
  let value: T = unsafe { FromNapiValue::from_napi_value(env, callback_values[0]) }?;
  // The box is owned by the `napi_wrap` finalizer; only borrow it here and
  // `take()` the FnOnce out, so a thenable invoking this callback more than
  // once gets an error instead of a use-after-free.
  let cb = unsafe { &mut *rust_cb.cast::<Option<Cb>>() };
  let Some(cb) = cb.take() else {
    return Err(Error::new(Status::GenericFailure, reused_err.to_owned()));
  };

  unsafe {
    U::to_napi_value(
      env,
      cb(CallbackContext {
        env: Env(env),
        value,
      })?,
    )
  }
}

unsafe extern "C" fn raw_promise_finally_callback<U, Cb>(
  env: sys::napi_env,
  cbinfo: sys::napi_callback_info,
) -> sys::napi_value
where
  U: ToNapiValue,
  Cb: FnOnce(Env) -> Result<U>,
{
  handle_finally_callback::<U, Cb>(env, cbinfo)
    .unwrap_or_else(|err| throw_error(env, err, "Error in Promise.finally"))
}

#[inline(always)]
fn handle_finally_callback<U, Cb>(
  env: sys::napi_env,
  cbinfo: sys::napi_callback_info,
) -> Result<sys::napi_value>
where
  U: ToNapiValue,
  Cb: FnOnce(Env) -> Result<U>,
{
  let _napi_native_borrow_barrier = crate::bindgen_runtime::NativeBorrowBarrier::new();
  let mut rust_cb = ptr::null_mut();
  check_status!(
    unsafe {
      sys::napi_get_cb_info(
        env,
        cbinfo,
        &mut 0,
        ptr::null_mut(),
        ptr::null_mut(),
        &mut rust_cb,
      )
    },
    "Get callback info from finally callback failed"
  )?;
  // The box is owned by the `napi_wrap` finalizer; only borrow it here and
  // `take()` the FnOnce out, so a thenable invoking this callback more than
  // once gets an error instead of a use-after-free.
  let cb = unsafe { &mut *rust_cb.cast::<Option<Cb>>() };
  let Some(cb) = cb.take() else {
    return Err(Error::new(
      Status::GenericFailure,
      "Promise finally callback was called more than once".to_owned(),
    ));
  };

  unsafe { U::to_napi_value(env, cb(Env(env))?) }
}

pub struct CallbackContext<T> {
  pub env: Env,
  pub value: T,
}

impl<T: ToNapiValue> ToNapiValue for CallbackContext<T> {
  unsafe fn to_napi_value(env: napi_sys::napi_env, val: Self) -> Result<napi_sys::napi_value> {
    T::to_napi_value(env, val.value)
  }
}

#[inline(never)]
fn throw_error(env: sys::napi_env, err: Error, default_msg: &str) -> sys::napi_value {
  const GENERIC_FAILURE: &str = "GenericFailure\0";
  let code = if err.status.as_ref().is_empty() {
    GENERIC_FAILURE
  } else {
    err.status.as_ref()
  };
  let mut code_string = ptr::null_mut();
  let msg = if err.reason.is_empty() {
    default_msg
  } else {
    err.reason.as_ref()
  };
  let mut msg_string = ptr::null_mut();
  let mut err = ptr::null_mut();
  unsafe {
    sys::napi_create_string_latin1(
      env,
      code.as_ptr().cast(),
      code.len() as isize,
      &mut code_string,
    );
    sys::napi_create_string_utf8(
      env,
      msg.as_ptr().cast(),
      msg.len() as isize,
      &mut msg_string,
    );
    sys::napi_create_error(env, code_string, msg_string, &mut err);
    sys::napi_throw(env, err);
  };
  ptr::null_mut()
}

extern "C" fn promise_callback_finalizer<Cb>(
  _env: sys::napi_env,
  finalize_data: *mut c_void,
  _finalize_hint: *mut c_void,
) {
  // The finalizer is the sole owner of the callback box. The trampoline only
  // borrows it to `take()` the FnOnce out, so this drop is always safe.
  drop(unsafe { Box::from_raw(finalize_data.cast::<Option<Cb>>()) });
}
