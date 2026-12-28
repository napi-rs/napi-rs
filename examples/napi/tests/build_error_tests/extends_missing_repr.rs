use napi_derive::napi;

/// A valid parent.
#[napi]
pub struct Parent {
  pub value: i32,
}

/// Rejected: without `#[repr(C)]` the parent may not be at offset zero.
#[napi(extends = Parent)]
pub struct Child {
  parent: Parent,
}

fn main() {}
