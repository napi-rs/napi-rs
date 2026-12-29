use napi_derive::napi;

/// A valid parent.
#[napi]
pub struct Parent {
  pub value: i32,
}

/// A valid child, until its `impl` block adds a constructor.
#[napi(extends = Parent)]
#[repr(C)]
pub struct Child {
  parent: Parent,
}

#[napi]
impl Child {
  /// Rejected here.
  #[napi(constructor)]
  pub fn new() -> Self {
    Child {
      parent: Parent { value: 1 },
    }
  }
}

fn main() {}
