//! `#[napi(extends)]` hierarchies that compile but must fail when the addon is
//! loaded, and unusual ones that must work. Run by `check.sh`, which enables one
//! feature at a time.

use napi_derive::napi;

/// Extends whichever `Parent` the enabled feature selects.
#[cfg_attr(not(feature = "split-child"), napi(extends = Parent))]
#[cfg_attr(feature = "split-child", napi(namespace = "a", extends = Parent))]
#[repr(C)]
pub struct Child {
  parent: Parent,
}

/// With `split-child`, this registers a second `Child` in another namespace than
/// the struct. Its instances must inherit too.
#[cfg_attr(not(feature = "split-child"), napi)]
#[cfg_attr(feature = "split-child", napi(namespace = "b"))]
impl Child {
  /// Creates a child, to show that the addon works when nothing is broken.
  #[napi(factory)]
  pub fn create() -> Self {
    Self {
      parent: Parent { value: 1 },
    }
  }
}

/// A valid parent, unless `ambiguous-parent` registers it twice.
#[cfg(not(any(feature = "iterator-parent", feature = "missing-parent")))]
#[cfg_attr(not(feature = "ambiguous-parent"), napi)]
#[cfg_attr(feature = "ambiguous-parent", napi(namespace = "a"))]
pub struct Parent {
  pub value: i32,
}

/// Puts `Parent` in a second namespace. `Child` is in neither, so there is no
/// single prototype to inherit from.
#[cfg(feature = "ambiguous-parent")]
#[napi(namespace = "b")]
impl Parent {
  /// Any method will do: the block has to register something.
  #[napi]
  pub fn doubled(&self) -> i32 {
    self.value * 2
  }
}

/// A parent that is an iterator. The macro sees only the child, and rejects
/// `iterator` there.
#[cfg(feature = "iterator-parent")]
#[napi(iterator)]
pub struct Parent {
  pub value: i32,
}

#[cfg(feature = "iterator-parent")]
#[napi]
impl napi::bindgen_prelude::Generator for Parent {
  type Yield = i32;
  type Next = ();
  type Return = ();

  /// Ends at once. The addon never loads, so this never runs.
  fn next(&mut self, _value: Option<()>) -> Option<i32> {
    None
  }
}

/// A parent that never registers. `#[napi]` always registers a class, so this
/// takes hand-written impls of the traits that `Child` is checked against.
#[cfg(feature = "missing-parent")]
pub struct Parent {
  pub value: i32,
}

#[cfg(feature = "missing-parent")]
impl napi::bindgen_prelude::TypeTag for Parent {
  /// Any tag will do: no object ever carries it.
  fn type_tag() -> napi::sys::napi_type_tag {
    napi::sys::napi_type_tag { lower: 1, upper: 1 }
  }
}

#[cfg(feature = "missing-parent")]
impl napi::__private::ExtendableClass for Parent {}
