use std::cell::RefCell;

use proc_macro2::Ident;

use crate::NamedItems;

thread_local! {
  static TYPES: RefCell<NamedItems<NamedType>> = Default::default();
}

/// A `#[napi]` type that was already expanded.
#[derive(Clone, PartialEq)]
pub(super) struct NamedType {
  /// Its path from the module root, such as `ns.Type`.
  pub(super) path: String,
  pub(super) is_struct: bool,
}

/// Registers the Rust type `name`, whose JS name is `js_name`, for later references to it.
pub(super) fn add_type(name: &Ident, js_name: &str, js_mod: Option<&str>, is_struct: bool) {
  let path = match js_mod {
    Some(js_mod) => format!("{js_mod}.{js_name}"),
    None => js_name.to_owned(),
  };
  TYPES.with_borrow_mut(|types| types.insert(name, NamedType { path, is_struct }));
}

/// The type that `path` names, and whether it is certain which one of several types with that name.
/// If not, it is the last struct, or else the last other type.
pub(super) fn find_type(path: &syn::Path) -> Option<(NamedType, bool)> {
  let name = path.segments.last()?.ident.to_string();
  TYPES.with_borrow(|types| {
    if let Some(named_type) = types.find_exact(path) {
      return Some((named_type.clone(), true));
    }
    let mut structs = types.same_name(&name).filter(|other| other.is_struct);
    let named_type = structs
      .next_back()
      .or_else(|| types.same_name(&name).next_back())?;
    Some((named_type.clone(), false))
  })
}

/// Whether a type without a namespace has the JS name `js_name`.
pub(super) fn is_root_type(js_name: &str) -> bool {
  TYPES.with_borrow(|types| types.iter().any(|named_type| named_type.path == js_name))
}

#[cfg(test)]
pub(super) fn forget_types() {
  TYPES.take();
}
