use napi_derive::napi;

/// A valid parent.
#[napi]
pub struct Parent {
  pub value: i32,
}

/// Rejected: a child cannot have a constructor.
#[napi(constructor, extends = Parent)]
#[repr(C)]
pub struct Child {
  pub parent: Parent,
}

fn main() {}
