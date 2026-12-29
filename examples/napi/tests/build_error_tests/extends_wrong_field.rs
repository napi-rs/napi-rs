use napi_derive::napi;

/// A valid parent.
#[napi]
pub struct Parent {
  pub value: i32,
}

/// Rejected: the parent is not the first field.
#[napi(extends = Parent)]
#[repr(C)]
pub struct Child {
  other: i32,
  parent: Parent,
}

fn main() {}
