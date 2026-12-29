//! `#[napi(extends)]` must not compile against `napi`'s default features
//! (napi4) on native targets, and must compile once `napi8` is enabled.
//! Run by `check.sh`.

use napi_derive::napi;

/// A plain class, which compiles with any feature set.
#[napi]
pub struct Parent {
  pub value: i32,
}

/// The use of inheritance that needs `napi8`.
#[napi(extends = Parent)]
#[repr(C)]
pub struct Child {
  parent: Parent,
}
