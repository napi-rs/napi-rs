use std::marker::PhantomData;

use crate::{
  bindgen_runtime::{FromNapiMutRef, FromNapiValue, ToNapiValue},
  sys, Env, JsValue, Result, StrongRef,
};

/// A strong reference to a JavaScript value, released when it is dropped, on any thread.
pub struct Ref<T> {
  pub(crate) inner: StrongRef,
  pub(crate) _phantom: PhantomData<T>,
}

#[allow(clippy::non_send_fields_in_send_ty)]
unsafe impl<T> Send for Ref<T> {}
unsafe impl<T> Sync for Ref<T> {}

impl<'env, T: JsValue<'env>> Ref<T> {
  pub fn new(env: &Env, value: &T) -> Result<Ref<T>> {
    Ok(Ref {
      inner: unsafe { StrongRef::new(env.0, value.raw()) }?,
      _phantom: PhantomData,
    })
  }

  /// Release the reference now. It can't be used afterwards: every method fails then, this one
  /// included.
  pub fn unref(&mut self, env: &Env) -> Result<()> {
    self.inner.delete(env.0)
  }
}

impl<T: FromNapiValue> Ref<T> {
  /// Get the value from the reference
  pub fn get_value(&self, env: &Env) -> Result<T> {
    unsafe { T::from_napi_value(env.0, self.inner.get(env.0)?) }
  }
}

impl<T: 'static + FromNapiMutRef> Ref<T> {
  /// Get the value reference from the reference
  #[allow(clippy::mut_from_ref)]
  pub fn get_value_mut(&self, env: &Env) -> Result<&mut T> {
    unsafe { T::from_napi_mut_ref(env.0, self.inner.get(env.0)?) }
  }
}

impl<'env, T: FromNapiValue + JsValue<'env>> FromNapiValue for Ref<T> {
  unsafe fn from_napi_value(env: sys::napi_env, value: sys::napi_value) -> Result<Self> {
    let val = T::from_napi_value(env, value)?;
    Ref::new(&Env::from_raw(env), &val)
  }
}

impl<T: 'static> ToNapiValue for Ref<T> {
  unsafe fn to_napi_value(env: sys::napi_env, val: Self) -> Result<sys::napi_value> {
    // `val` is dropped on return. The handle keeps the value alive from here.
    val.inner.get(env)
  }
}
