use std::{marker::PhantomData, ptr};

use crate::{
  bindgen_prelude::{
    FromNapiValue, Function, JsObjectValue, PromiseRaw, ToNapiValue, TypeName, ValidateNapiValue,
  },
  check_status, sys, Env, Error, JsValue, Result, Status, Value, ValueType,
};

mod cancel;
mod error;
mod reader;
mod source;

use cancel::cancel_reason;
pub use cancel::ReaderCancelHandle;
pub use reader::{IteratorValue, Reader};

pub struct ReadableStream<'env, T> {
  pub(crate) value: sys::napi_value,
  pub(crate) env: sys::napi_env,
  _marker: PhantomData<&'env T>,
}

impl<'env, T> JsValue<'env> for ReadableStream<'env, T> {
  fn value(&self) -> Value {
    Value {
      env: self.env,
      value: self.value,
      value_type: ValueType::Object,
    }
  }
}

impl<'env, T> JsObjectValue<'env> for ReadableStream<'env, T> {}

impl<T> TypeName for ReadableStream<'_, T> {
  fn type_name() -> &'static str {
    "ReadableStream"
  }

  fn value_type() -> ValueType {
    ValueType::Object
  }
}

impl<T> ValidateNapiValue for ReadableStream<'_, T> {
  unsafe fn validate(
    env: napi_sys::napi_env,
    napi_val: napi_sys::napi_value,
  ) -> Result<napi_sys::napi_value> {
    let constructor = Env::from(env)
      .get_global()?
      .get_named_property_unchecked::<Function>("ReadableStream")?;
    let mut is_instance = false;
    check_status!(
      unsafe { sys::napi_instanceof(env, napi_val, constructor.value, &mut is_instance) },
      "Check ReadableStream instance failed"
    )?;
    if !is_instance {
      return Err(Error::new(
        Status::InvalidArg,
        "Value is not a ReadableStream",
      ));
    }
    Ok(ptr::null_mut())
  }
}

impl<T> FromNapiValue for ReadableStream<'_, T> {
  unsafe fn from_napi_value(env: sys::napi_env, napi_val: sys::napi_value) -> Result<Self> {
    Ok(Self {
      value: napi_val,
      env,
      _marker: PhantomData,
    })
  }
}

impl<T> ReadableStream<'_, T> {
  /// Returns a boolean indicating whether the readable stream is locked to a reader.
  pub fn locked(&self) -> Result<bool> {
    let mut locked = ptr::null_mut();
    check_status!(
      unsafe {
        sys::napi_get_named_property(self.env, self.value, c"locked".as_ptr().cast(), &mut locked)
      },
      "Get locked property failed"
    )?;
    unsafe { FromNapiValue::from_napi_value(self.env, locked) }
  }

  /// Calls `stream.cancel(reason)` and returns its Promise, which resolves when the stream
  /// is canceled. `None` passes `undefined` as the reason.
  ///
  /// A locked stream cannot be canceled this way: the Promise rejects with a `TypeError`
  /// and the underlying source's `cancel` is not called. [`ReadableStream::read`] locks the
  /// stream to its reader, so after `read()` use [`Reader::cancel`],
  /// [`ReaderCancelHandle::cancel`] or [`ReaderCancelHandle::cancel_on_js_thread`] instead.
  ///
  /// The Promise also rejects when the source's `cancel` throws. Do not just drop it: a
  /// rejected Promise that nothing handles is an unhandled rejection, and by default
  /// Node.js then exits with code 1. Return it to JavaScript, attach a handler with
  /// [`PromiseRaw::catch`], or turn it into a [`Promise`](crate::bindgen_prelude::Promise)
  /// with [`PromiseRaw::into_sendable_promise`] and await it.
  pub fn cancel(&mut self, reason: Option<String>) -> Result<PromiseRaw<'_, ()>> {
    let mut cancel_fn = ptr::null_mut();
    check_status!(
      unsafe {
        sys::napi_get_named_property(
          self.env,
          self.value,
          c"cancel".as_ptr().cast(),
          &mut cancel_fn,
        )
      },
      "Get cancel property failed"
    )?;
    let reason_value = unsafe { ToNapiValue::to_napi_value(self.env, cancel_reason(reason))? };
    let mut promise = ptr::null_mut();
    check_status!(
      unsafe {
        sys::napi_call_function(
          self.env,
          self.value,
          cancel_fn,
          1,
          [reason_value].as_ptr(),
          &mut promise,
        )
      },
      "Call cancel function failed"
    )?;
    Ok(PromiseRaw::new(self.env, promise))
  }
}
