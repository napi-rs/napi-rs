use napi_derive::napi;

/// A valid parent.
#[napi]
pub struct Parent {
  pub value: i32,
}

/// Rejected: the parent is boxed, not embedded by value.
#[napi(extends = Parent)]
#[repr(C)]
pub struct Child {
  parent: Box<Parent>,
}

fn main() {}
