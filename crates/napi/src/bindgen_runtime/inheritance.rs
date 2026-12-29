//! `#[napi(extends = Parent)]` single-class inheritance (v1).
//!
//! A child embeds its parent by value at offset zero (`#[repr(C)]`, asserted
//! at compile time), so a validated child pointer can be borrowed as `&Parent`.
//! At load, each child's prototype is linked to its parent's with
//! `Object.setPrototypeOf`; constructors and statics are not inherited.
//!
//! Requires `napi8` on native targets (a compile error otherwise): the
//! receiver check for inherited methods is a type-tag check, and without it a
//! descendant could only be checked through V8's exact-class method signature.
//!
//! Inherited members:
//! - Field accessors and `#[napi(getter/setter)]`.
//! - Borrowed (`&self` / `&mut self`) methods. For a class that has children
//!   they are defined on its prototype as plain named functions (no V8 method
//!   signature) and the generated callback validates the receiver: an exact
//!   type tag, else one tag check per descendant of that class. Bun and emnapi
//!   enforce no method signature for any class, so they rely on this callback
//!   check alone. On wasm it checks the class identity recorded at wrap time
//!   instead of a type tag.
//! - Exact-only: methods taking a `Reference<Parent>` or a typed `This<T>`, and
//!   `&Parent` arguments. Generated declarations `Omit` such methods from the
//!   child, but TypeScript may still accept a child as a `&Parent` argument.
//!   A property with an exact-only setter and an inherited getter stays on the
//!   child's type as `readonly`. A `Reference` to another class is an ordinary
//!   argument, so it does not make a method exact-only. In every class, a
//!   method with a receiver rejects a `Reference` argument that is the
//!   receiver itself.
//! - A parent cannot use `custom_finalize`: a child is finalized as the child,
//!   so the parent's `ObjectFinalize::finalize` would never run.
//! - A parent cannot be `disposable`, because `[Symbol.dispose]()` only accepts
//!   the exact class, or have a lifetime, because a child cannot have one.
//!
//! This module holds the validated, addon-wide layout relationships. No
//! JavaScript handles live here: prototypes and constructor references remain
//! local to each environment.
// `noop` builds compile the registration surface but never load a module.
#![cfg_attr(feature = "noop", allow(dead_code))]
use std::{any::TypeId, collections::HashMap, sync::OnceLock};

use rustc_hash::FxBuildHasher;

use crate::{sys, Result};

/// Layout metadata a class struct registers: its identity, type tag, and
/// optional `#[napi(extends)]` parent.
#[derive(Clone, Copy)]
pub(crate) struct ClassLayout {
  /// The Rust type of the class struct.
  pub id: TypeId,
  /// `lower` and `upper` of the class's `napi_type_tag`.
  #[cfg_attr(
    not(all(feature = "napi8", not(target_family = "wasm"))),
    allow(dead_code)
  )]
  pub tag: [u64; 2],
  /// The class embedded at offset zero, if this one is a child.
  pub parent: Option<TypeId>,
  /// Whether the class is an iterator or async iterator, which already has
  /// its own prototype setup and so cannot take part in inheritance.
  pub iterator: bool,
}

/// The validated class hierarchy: for each base class, its descendants.
#[derive(Default)]
pub(crate) struct Hierarchy {
  /// Every transitive descendant of a base class, but not the class itself.
  descendants: HashMap<TypeId, Vec<ClassLayout>, FxBuildHasher>,
}

/// Built once, on the first module load, from every registered class.
pub(crate) static HIERARCHY: OnceLock<std::result::Result<Hierarchy, String>> = OnceLock::new();

impl Hierarchy {
  /// Builds the hierarchy, rejecting missing parents, cycles, and iterator
  /// classes on either side of an edge.
  pub fn build(classes: &[ClassLayout]) -> std::result::Result<Self, String> {
    let classes: HashMap<_, _, FxBuildHasher> = classes.iter().map(|c| (c.id, *c)).collect();
    let mut result = Self::default();
    for child in classes.values() {
      let mut visited = vec![child.id];
      let mut parent = child.parent;
      while let Some(id) = parent {
        if visited.contains(&id) {
          return Err("Cycle in #[napi(extends)] hierarchy".into());
        }
        visited.push(id);
        let base = classes
          .get(&id)
          .ok_or("Missing parent in #[napi(extends)] hierarchy")?;
        if base.iterator || child.iterator {
          return Err("Iterator classes cannot participate in #[napi(extends)]".into());
        }
        result.descendants.entry(id).or_default().push(*child);
        parent = base.parent;
      }
    }
    Ok(result)
  }

  /// Whether `id` has at least one descendant.
  #[cfg_attr(
    not(all(feature = "napi8", not(target_family = "wasm"))),
    allow(dead_code)
  )]
  pub fn is_base(&self, id: TypeId) -> bool {
    self.descendants.contains_key(&id)
  }

  /// Whether `child` is a (transitive) descendant of `base`.
  #[cfg(any(test, not(all(feature = "napi8", not(target_family = "wasm")))))]
  pub fn accepts(&self, base: TypeId, child: TypeId) -> bool {
    self
      .descendants
      .get(&base)
      .is_some_and(|children| children.iter().any(|c| c.id == child))
  }
}

/// Validates an instance before borrowing an offset-zero parent subobject.
///
/// This is the receiver check of every generated `&self` / `&mut self` method
/// and field accessor, so the exact class is checked first, with the same calls
/// as `CallbackInfo::unwrap_raw`. Only a mismatch walks the hierarchy.
///
/// # Safety
/// Both handles must belong to the current callback's environment. The returned
/// pointer must only be borrowed, never owned, finalized or used as `Reference<T>`.
#[doc(hidden)]
#[inline]
pub unsafe fn unwrap_inherited_receiver<T: super::TypeName + super::MaybeTypeTag>(
  env: sys::napi_env,
  value: sys::napi_value,
) -> Result<*mut T> {
  let mut wrapped = std::ptr::null_mut();
  crate::check_status!(
    unsafe { sys::napi_unwrap(env, value, &mut wrapped) },
    "Failed to unwrap exclusive reference of `{}` type from napi value",
    T::type_name(),
  )?;
  #[cfg(all(feature = "napi8", not(target_family = "wasm")))]
  {
    if let Err(error) =
      unsafe { super::validate_type_tag(env, value, &T::type_tag(), T::type_name()) }
    {
      if !unsafe { has_descendant_tag::<T>(env, value)? } {
        return Err(error);
      }
    }
    // A disposed instance keeps its type tag, but wraps a sentinel instead of a
    // live value, so a matching tag alone does not make `wrapped` borrowable.
    super::check_class_identity::<T>(wrapped, T::type_name)?;
  }
  #[cfg(not(all(feature = "napi8", not(target_family = "wasm"))))]
  if let Err(error) = super::check_class_identity::<T>(wrapped, T::type_name) {
    if !super::class_identity::check_inherited_class_identity::<T>(wrapped) {
      return Err(error);
    }
  }
  Ok(wrapped.cast())
}

/// Whether `value` carries the type tag of a descendant of `T`.
#[cfg(all(feature = "napi8", not(target_family = "wasm")))]
#[cold]
unsafe fn has_descendant_tag<T: ?Sized>(
  env: sys::napi_env,
  value: sys::napi_value,
) -> Result<bool> {
  let Some(Ok(hierarchy)) = HIERARCHY.get() else {
    return Ok(false);
  };
  let Some(descendants) = hierarchy
    .descendants
    .get(&super::class_identity::type_id_of::<T>())
  else {
    return Ok(false);
  };
  for descendant in descendants {
    let tag = sys::napi_type_tag {
      lower: descendant.tag[0],
      upper: descendant.tag[1],
    };
    let mut matches = false;
    crate::check_status!(
      unsafe { sys::napi_check_object_type_tag(env, value, &tag, &mut matches) },
      "type tag check failed"
    )?;
    if matches {
      return Ok(true);
    }
  }
  Ok(false)
}

#[cfg(test)]
mod tests {
  use super::*;

  /// The layout of a non-iterator class identified by the type `T`.
  fn class<T: 'static>(parent: Option<TypeId>) -> ClassLayout {
    ClassLayout {
      id: TypeId::of::<T>(),
      tag: [0, 0],
      parent,
      iterator: false,
    }
  }

  /// Descendants are found through every level, never sideways, upwards, or
  /// for the class itself, whatever order the classes registered in.
  #[test]
  fn validates_multilevel_and_sibling_relationships() {
    let a = TypeId::of::<u8>();
    let b = TypeId::of::<u16>();
    let c = TypeId::of::<u32>();
    let d = TypeId::of::<u64>();
    let h = Hierarchy::build(&[
      class::<u32>(Some(b)),
      class::<u8>(None),
      class::<u64>(Some(a)),
      class::<u16>(Some(a)),
    ])
    .unwrap();
    assert!(h.accepts(a, c));
    assert!(h.accepts(b, c));
    assert!(!h.accepts(b, d));
    assert!(!h.accepts(c, a));
    assert!(!h.accepts(a, a));
  }

  /// A missing parent, a cycle or an iterator class fails the whole hierarchy
  /// instead of leaving a partial one.
  #[test]
  fn rejects_missing_parents_cycles_and_iterators() {
    let a = TypeId::of::<u8>();
    let b = TypeId::of::<u16>();
    assert!(Hierarchy::build(&[class::<u8>(Some(b))]).is_err());
    assert!(Hierarchy::build(&[class::<u8>(Some(a))]).is_err());
    assert!(Hierarchy::build(&[class::<u8>(Some(b)), class::<u16>(Some(a))]).is_err());
    let mut base = class::<u8>(None);
    base.iterator = true;
    assert!(Hierarchy::build(&[base, class::<u16>(Some(a))]).is_err());
  }
}
