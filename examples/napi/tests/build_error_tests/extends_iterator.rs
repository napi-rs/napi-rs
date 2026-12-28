use napi_derive::napi;

/// A valid parent.
#[napi]
pub struct Parent {
  pub value: i32,
}

/// Rejected: a child cannot be an iterator.
#[napi(iterator, extends = Parent)]
#[repr(C)]
pub struct Child {
  parent: Parent,
}

fn main() {}
