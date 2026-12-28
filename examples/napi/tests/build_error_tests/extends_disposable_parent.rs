use napi_derive::napi;

/// Rejected as a parent: a child could not use the inherited dispose method.
#[napi(disposable)]
pub struct Parent {
  pub value: i32,
}

/// Valid apart from its choice of parent.
#[napi(extends = Parent)]
#[repr(C)]
pub struct Child {
  parent: Parent,
}

fn main() {}
