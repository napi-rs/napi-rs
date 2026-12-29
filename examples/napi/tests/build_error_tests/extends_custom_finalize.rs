use napi::bindgen_prelude::*;
use napi_derive::napi;

/// Rejected as a parent: its finalizer would never run for a child.
#[napi(custom_finalize)]
pub struct Parent {
  pub value: i32,
}

impl ObjectFinalize for Parent {
  /// Would be skipped for a child.
  fn finalize(self, _env: Env) -> Result<()> {
    Ok(())
  }
}

/// Valid apart from its choice of parent.
#[napi(extends = Parent)]
#[repr(C)]
pub struct Child {
  parent: Parent,
}

fn main() {}
