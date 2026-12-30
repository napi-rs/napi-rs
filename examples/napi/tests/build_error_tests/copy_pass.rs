use napi::bindgen_prelude::{
  FromNapiMutRef, FromNapiRef, FromNapiValue, Result, TypeName, ValidateNapiValue, ValueType,
};
use napi::sys;
use napi_derive::napi;

#[napi(copy)]
#[derive(Clone, Copy)]
pub struct DerivedCopy {
  pub x: i32,
}

#[napi(copy)]
pub struct ManualCopy {
  x: i32,
}

impl Copy for ManualCopy {}
impl Clone for ManualCopy {
  fn clone(&self) -> Self {
    *self
  }
}

#[napi(copy, constructor)]
#[derive(Clone, Copy)]
pub struct CopyWithCtor {
  pub pt: DerivedCopy,
}

#[napi(copy)]
#[derive(Clone, Copy)]
pub struct CopyTuple(pub i32, pub i32);

#[napi(copy)]
#[derive(Clone, Copy)]
pub struct CopyUnit;

#[napi]
mod copy_ns {
  #[napi(copy)]
  #[derive(Clone, Copy)]
  pub struct NamespacedCopy {
    pub value: u32,
  }
}

// SemVer regression guards: untouched classes and manual FromNapiRef impls keep compiling.
#[napi]
pub struct NonCopyWithManualValidate {
  pub name: String,
}

impl ValidateNapiValue for NonCopyWithManualValidate {}

#[napi]
#[derive(Clone, Copy)]
pub struct OptOutCopyWithManualFromNapiValue {
  pub value: i32,
}

impl ValidateNapiValue for OptOutCopyWithManualFromNapiValue {}

impl FromNapiValue for OptOutCopyWithManualFromNapiValue {
  unsafe fn from_napi_value(_env: sys::napi_env, _val: sys::napi_value) -> Result<Self> {
    Ok(Self { value: 0 })
  }
}

pub struct ManualRefType(u32);

impl TypeName for ManualRefType {
  fn type_name() -> &'static str {
    "ManualRefType"
  }

  fn value_type() -> ValueType {
    ValueType::Object
  }
}

impl FromNapiRef for ManualRefType {
  unsafe fn from_napi_ref(_env: sys::napi_env, _val: sys::napi_value) -> Result<&'static Self> {
    static VAL: ManualRefType = ManualRefType(1);
    Ok(&VAL)
  }
}

impl FromNapiMutRef for ManualRefType {
  unsafe fn from_napi_mut_ref(
    _env: sys::napi_env,
    _val: sys::napi_value,
  ) -> Result<&'static mut Self> {
    Err(napi::Error::from_reason("unimplemented"))
  }
}

fn assert_from_napi_value<T: FromNapiValue>() {}

fn assert_generic_from_napi_ref<T: FromNapiRef + FromNapiMutRef + 'static>() {
  assert_from_napi_value::<&T>();
  assert_from_napi_value::<&mut T>();
  assert_from_napi_value::<Option<&T>>();
  assert_from_napi_value::<Vec<&T>>();
}

fn main() {
  assert_from_napi_value::<DerivedCopy>();
  assert_from_napi_value::<ManualCopy>();
  assert_from_napi_value::<CopyWithCtor>();
  assert_from_napi_value::<CopyTuple>();
  assert_from_napi_value::<CopyUnit>();
  assert_from_napi_value::<copy_ns::NamespacedCopy>();
  assert_from_napi_value::<&ManualRefType>();
  assert_from_napi_value::<&mut ManualRefType>();
  assert_from_napi_value::<Option<&ManualRefType>>();
  assert_generic_from_napi_ref::<ManualRefType>();
  let _ = NonCopyWithManualValidate {
    name: String::new(),
  };
  let _ = OptOutCopyWithManualFromNapiValue { value: 1 };
  let _ = ManualCopy { x: 1 }.x;
  let _ = ManualRefType(0).0;
}
