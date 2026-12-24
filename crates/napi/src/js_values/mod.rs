#![allow(deprecated)]

#[cfg(feature = "compat-mode")]
mod arraybuffer;
#[cfg(all(feature = "napi6", feature = "compat-mode"))]
mod bigint;
#[cfg(feature = "compat-mode")]
mod boolean;
#[cfg(feature = "compat-mode")]
mod buffer;
#[cfg(feature = "compat-mode")]
mod compat;
#[cfg(feature = "napi5")]
mod date;
#[cfg(feature = "serde-json")]
mod de;
#[cfg(feature = "napi4")]
mod deferred;
mod either;
mod external;
#[cfg(feature = "compat-mode")]
mod function;
mod global;
#[cfg(feature = "compat-mode")]
mod null;
mod number;
#[cfg(feature = "compat-mode")]
mod object;
mod object_property;
#[cfg(feature = "serde-json")]
mod ser;
mod string;
mod symbol;
mod tagged_object;
#[cfg(feature = "compat-mode")]
mod undefined;
mod unknown;
mod value;
#[cfg(feature = "compat-mode")]
mod value_ref;

#[cfg(feature = "napi6")]
pub use crate::bindgen_prelude::{KeyCollectionMode, KeyConversion, KeyFilter};
#[cfg(feature = "compat-mode")]
pub use arraybuffer::*;
#[cfg(all(feature = "napi6", feature = "compat-mode"))]
pub use bigint::JsBigInt;
#[cfg(feature = "compat-mode")]
pub use boolean::JsBoolean;
#[cfg(feature = "compat-mode")]
pub use buffer::*;
#[cfg(feature = "compat-mode")]
pub use compat::*;
#[cfg(feature = "napi5")]
pub use date::*;
#[cfg(feature = "serde-json")]
pub use de::De;
#[cfg(all(
  any(feature = "tokio_rt", feature = "async-runtime"),
  feature = "napi4",
  not(feature = "noop"),
  not(target_family = "wasm")
))]
pub(crate) use deferred::CancelOnTeardown;
#[cfg(all(
  any(feature = "tokio_rt", feature = "async-runtime"),
  feature = "napi4"
))]
pub(crate) use deferred::FinalizeCallback;
#[cfg(feature = "napi4")]
pub use deferred::*;
pub use either::Either;
pub use external::JsExternal;
#[cfg(feature = "compat-mode")]
pub use function::JsFunction;
pub use global::*;
#[cfg(feature = "compat-mode")]
pub use null::*;
pub use number::JsNumber;
#[cfg(feature = "compat-mode")]
pub use object::*;
pub use object_property::*;
#[cfg(feature = "serde-json")]
pub use ser::Ser;
pub use string::*;
pub use symbol::*;
#[cfg(feature = "napi6")]
pub(crate) use tagged_object::unregister_native_payload;
#[cfg(any(feature = "napi6", feature = "compat-mode"))]
pub(crate) use tagged_object::TaggedObject;
pub(crate) use tagged_object::{
  finalize_external_payload, is_registered_native_payload, register_native_payload,
  remove_wrapped_tagged_object, unwrap_tagged_object, wrap_tagged_object,
};
#[cfg(feature = "compat-mode")]
pub use undefined::JsUndefined;
pub use unknown::{Unknown, UnknownRef};
pub use value::JsValue;
pub(crate) use value::Value;
#[cfg(feature = "compat-mode")]
pub use value_ref::*;
