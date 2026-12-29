use napi_derive::napi;

/// A valid parent.
#[napi]
pub struct Parent {
  pub value: i32,
}

/// Rejected: a child cannot have a lifetime.
#[napi(extends = Parent)]
#[repr(C)]
pub struct Child<'a> {
  parent: Parent,
  name: &'a str,
}

fn main() {}
