use crate::{
  bindgen_runtime::{Env, FromNapiValue, ToNapiValue, TypeName, ValidateNapiValue},
  sys, JsValue, Result, StrongRef, Value, ValueType,
};

#[derive(Clone, Copy)]
/// represent `Symbol` value in JavaScript
pub struct JsSymbol<'env>(
  pub(crate) Value,
  pub(crate) std::marker::PhantomData<&'env ()>,
);

impl TypeName for JsSymbol<'_> {
  fn type_name() -> &'static str {
    "symbol"
  }

  fn value_type() -> ValueType {
    ValueType::Symbol
  }
}

impl<'env> JsValue<'env> for JsSymbol<'env> {
  fn value(&self) -> Value {
    self.0
  }
}

impl FromNapiValue for JsSymbol<'_> {
  unsafe fn from_napi_value(env: sys::napi_env, napi_val: sys::napi_value) -> Result<Self> {
    Ok(JsSymbol(
      Value {
        env,
        value: napi_val,
        value_type: ValueType::Symbol,
      },
      std::marker::PhantomData,
    ))
  }
}

impl ValidateNapiValue for JsSymbol<'_> {}

impl JsSymbol<'_> {
  /// Create a reference to the symbol
  pub fn create_ref<const LEAK_CHECK: bool>(&self) -> Result<SymbolRef<LEAK_CHECK>> {
    Ok(SymbolRef {
      inner: unsafe { StrongRef::new(self.0.env, self.0.value) }?,
    })
  }
}

/// A reference to a JavaScript Symbol.
///
/// It keeps the symbol alive until it is dropped, converted back into a JavaScript value, or
/// released with [`SymbolRef::unref`]. It can be dropped on any thread.
///
/// `LEAK_CHECK` has no effect anymore: there is nothing left to leak. Use [`std::mem::forget`]
/// to keep the symbol alive for as long as the env.
pub struct SymbolRef<const LEAK_CHECK: bool = true> {
  pub(crate) inner: StrongRef,
}

impl<const LEAK_CHECK: bool> SymbolRef<LEAK_CHECK> {
  /// Get the symbol from the reference
  pub fn get_value<'env>(&self, env: &'env Env) -> Result<JsSymbol<'env>> {
    let value = self.inner.get(env.0)?;
    unsafe { JsSymbol::from_napi_value(env.0, value) }
  }

  /// Release the reference now, and report a failure to do so. Dropping it releases it too.
  pub fn unref(mut self, env: &Env) -> Result<()> {
    self.inner.delete(env.0)
  }
}

impl<const LEAK_CHECK: bool> FromNapiValue for SymbolRef<LEAK_CHECK> {
  unsafe fn from_napi_value(env: sys::napi_env, napi_val: sys::napi_value) -> Result<Self> {
    Ok(Self {
      inner: unsafe { StrongRef::new(env, napi_val) }?,
    })
  }
}

impl<const LEAK_CHECK: bool> ToNapiValue for &SymbolRef<LEAK_CHECK> {
  unsafe fn to_napi_value(env: sys::napi_env, val: Self) -> Result<sys::napi_value> {
    val.inner.get(env)
  }
}

impl<const LEAK_CHECK: bool> ToNapiValue for SymbolRef<LEAK_CHECK> {
  unsafe fn to_napi_value(env: sys::napi_env, mut val: Self) -> Result<sys::napi_value> {
    let value = val.inner.get(env)?;
    val.inner.delete(env)?;
    Ok(value)
  }
}
