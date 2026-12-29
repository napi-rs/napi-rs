use napi_derive::napi;

/// A valid parent.
#[napi]
pub struct Parent {
  pub value: i32,
}

/// Rejected: there is no first field to hold the parent.
#[napi(extends = Parent)]
#[repr(C)]
pub struct Child {}

fn main() {}
