use napi_derive::napi;

/// A valid parent.
#[napi]
pub struct Parent {
  pub value: i32,
}

/// Rejected: a child cannot be disposable.
#[napi(extends = Parent, disposable)]
#[repr(C)]
pub struct Child {
  parent: Parent,
}

fn main() {}
