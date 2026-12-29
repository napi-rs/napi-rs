use std::ptr;

use super::ArrayBuffer;
use crate::{
  bindgen_prelude::{FromNapiValue, JsObjectValue, JsValue, TypeName, ValidateNapiValue},
  check_status, sys, Error, Result, Status, Value, ValueType,
};

#[repr(i32)]
#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum TypedArrayType {
  Int8 = 0,
  Uint8,
  Uint8Clamped,
  Int16,
  Uint16,
  Int32,
  Uint32,
  Float32,
  Float64,
  #[cfg(feature = "napi6")]
  BigInt64,
  #[cfg(feature = "napi6")]
  BigUint64,

  /// compatible with higher versions
  Unknown = 1024,
}

impl AsRef<str> for TypedArrayType {
  fn as_ref(&self) -> &str {
    match self {
      TypedArrayType::Int8 => "Int8",
      TypedArrayType::Uint8 => "Uint8",
      TypedArrayType::Uint8Clamped => "Uint8Clamped",
      TypedArrayType::Int16 => "Int16",
      TypedArrayType::Uint16 => "Uint16",
      TypedArrayType::Int32 => "Int32",
      TypedArrayType::Uint32 => "Uint32",
      TypedArrayType::Float32 => "Float32",
      TypedArrayType::Float64 => "Float64",
      #[cfg(feature = "napi6")]
      TypedArrayType::BigInt64 => "BigInt64",
      #[cfg(feature = "napi6")]
      TypedArrayType::BigUint64 => "BigUint64",
      TypedArrayType::Unknown => "Unknown",
    }
  }
}

impl From<sys::napi_typedarray_type> for TypedArrayType {
  fn from(value: sys::napi_typedarray_type) -> Self {
    match value {
      sys::TypedarrayType::int8_array => Self::Int8,
      sys::TypedarrayType::uint8_array => Self::Uint8,
      sys::TypedarrayType::uint8_clamped_array => Self::Uint8Clamped,
      sys::TypedarrayType::int16_array => Self::Int16,
      sys::TypedarrayType::uint16_array => Self::Uint16,
      sys::TypedarrayType::int32_array => Self::Int32,
      sys::TypedarrayType::uint32_array => Self::Uint32,
      sys::TypedarrayType::float32_array => Self::Float32,
      sys::TypedarrayType::float64_array => Self::Float64,
      #[cfg(feature = "napi6")]
      sys::TypedarrayType::bigint64_array => Self::BigInt64,
      #[cfg(feature = "napi6")]
      sys::TypedarrayType::biguint64_array => Self::BigUint64,
      _ => Self::Unknown,
    }
  }
}

impl From<TypedArrayType> for sys::napi_typedarray_type {
  fn from(value: TypedArrayType) -> sys::napi_typedarray_type {
    value as i32
  }
}

#[derive(Clone, Copy)]
/// Represents a JavaScript ArrayBuffer
pub struct TypedArray<'env> {
  pub(crate) value: Value,
  pub typed_array_type: TypedArrayType,
  /// The bytes of the view: they start at the view's first byte
  /// (`byte_offset` is already applied) and span its `byteLength` when the
  /// runtime reports a known element type. An unknown or unreported type
  /// keeps 1 byte per element, so the slice holds only the first `length`
  /// bytes. A Float16Array spans its `byteLength` only on a runtime that
  /// reports its type (11).
  pub arraybuffer: ArrayBuffer<'env>,
  pub byte_offset: usize,
}

impl TypeName for TypedArray<'_> {
  fn type_name() -> &'static str {
    "TypedArray"
  }

  fn value_type() -> ValueType {
    ValueType::Object
  }
}

impl ValidateNapiValue for TypedArray<'_> {
  unsafe fn validate(env: sys::napi_env, napi_val: sys::napi_value) -> Result<sys::napi_value> {
    let mut is_typedarray = false;
    check_status!(
      unsafe { sys::napi_is_typedarray(env, napi_val, &mut is_typedarray) },
      "Failed to validate TypedArray"
    )?;
    if !is_typedarray {
      return Err(Error::new(
        Status::InvalidArg,
        "Value is not a TypedArray".to_owned(),
      ));
    }
    Ok(ptr::null_mut())
  }
}

impl<'env> JsValue<'env> for TypedArray<'env> {
  fn value(&self) -> Value {
    self.value
  }
}

impl<'env> JsObjectValue<'env> for TypedArray<'env> {}

impl FromNapiValue for TypedArray<'_> {
  unsafe fn from_napi_value(env: sys::napi_env, napi_val: sys::napi_value) -> Result<Self> {
    let value = Value {
      env,
      value: napi_val,
      value_type: ValueType::Object,
    };
    let mut typed_array_type = 0;
    let mut data = ptr::null_mut();
    let mut length = 0;
    let mut arraybuffer = ptr::null_mut();
    let mut byte_offset = 0;
    check_status!(
      unsafe {
        sys::napi_get_typedarray_info(
          env,
          napi_val,
          &mut typed_array_type,
          &mut length,
          &mut data,
          &mut arraybuffer,
          &mut byte_offset,
        )
      },
      "Failed to get typedarray info"
    )?;
    // `length` is the ELEMENT count (Node `array->Length()`, emnapi
    // `viewLength`), but `arraybuffer` is a byte slice of the view, so scale
    // it by the element size. Match the raw value, not `TypedArrayType`: the
    // runtime reports BigInt64Array/BigUint64Array (9/10) without the `napi6`
    // feature too, and Float16Array (11) maps to `TypedArrayType::Unknown`.
    // An unknown kind keeps 1 byte per element: every element is at least
    // 1 byte wide, so the slice never reaches past the view. A runtime that
    // does not report Float16Array leaves the kind at its starting value 0
    // (Int8), so there a Float16Array also keeps 1 byte per element.
    let element_size: usize = match typed_array_type {
      sys::TypedarrayType::int16_array | sys::TypedarrayType::uint16_array | 11 => 2,
      sys::TypedarrayType::int32_array
      | sys::TypedarrayType::uint32_array
      | sys::TypedarrayType::float32_array => 4,
      sys::TypedarrayType::float64_array | 9 | 10 => 8,
      _ => 1,
    };
    let byte_length = length.checked_mul(element_size).ok_or_else(|| {
      Error::new(
        Status::InvalidArg,
        "TypedArray byte length overflows usize".to_owned(),
      )
    })?;
    Ok(Self {
      value: Value {
        env,
        value: napi_val,
        value_type: ValueType::Object,
      },
      typed_array_type: typed_array_type.into(),
      byte_offset,
      arraybuffer: ArrayBuffer {
        value,
        data: if data.is_null() {
          &[]
        } else {
          unsafe { std::slice::from_raw_parts(data as *const u8, byte_length) }
        },
      },
    })
  }
}
