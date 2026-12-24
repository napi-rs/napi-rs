use std::{cell::RefCell, collections::HashMap};

use super::TypeDef;

/// The `#[napi]` type references a [`TypeDef`]'s `def` text contains, so the
/// CLI can tell them apart from hand-written `ts_type` text when it fixes them
/// up across namespaces.
#[derive(Default, Debug, Clone, PartialEq, Eq)]
pub struct TypeRefs {
  /// References resolved to a type napi-derive had already seen, written as
  /// its path from the module root (`a.b.Type`, or bare `Type` for a
  /// top-level one). Inside a namespace the first segment can be shadowed
  /// (`b` inside `namespace a.b`), which only the CLI can see.
  pub root: Vec<String>,
  /// Rust type names napi-derive had not seen yet when it wrote the
  /// reference (a type declared later in the crate), written as-is. The CLI
  /// maps them to the type's JS path once every definition is known.
  pub unresolved: Vec<String>,
  /// Names spelled in hand-written TS text (`ts_type`, `ts_arg_type`,
  /// `ts_args_type`, `ts_return_type`, `ts_generic_types`) the definition
  /// holds. The CLI cannot tell such text apart from napi-derive's once they
  /// share a declaration, so it leaves a reference spelled like one of these
  /// as written.
  pub ts_override_names: Vec<String>,
}

thread_local! {
  pub(super) static ALIAS: RefCell<HashMap<String, String>> = Default::default();
  static TYPE_REFS: RefCell<Option<TypeRefs>> = const { RefCell::new(None) };
  /// The type parameters in scope (a generic `#[napi] type`'s), which name no
  /// `#[napi]` type.
  static TYPE_PARAMS: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

/// Runs `f` with `type_params` in scope, so a reference to one of them is not
/// recorded as a `#[napi]` type reference.
pub(super) fn with_type_params<T>(type_params: &[String], f: impl FnOnce() -> T) -> T {
  let outer = TYPE_PARAMS.with(|params| params.replace(type_params.to_vec()));
  let value = f();
  TYPE_PARAMS.with(|params| params.replace(outer));
  value
}

pub(super) fn is_type_param(rust_ty: &str) -> bool {
  TYPE_PARAMS.with(|params| params.borrow().iter().any(|param| param == rust_ty))
}

/// The TS type of a slot `#[napi(ts_...)]` text may override: `ts_type` when
/// given, else `infer()`. The optional flag always comes from `infer()`, but
/// the references it records are dropped with its text, and the names
/// `ts_type` spells are recorded instead (see [`TypeRefs::ts_override_names`]).
pub(super) fn ts_type_or_infer(
  ts_type: Option<&str>,
  infer: impl FnOnce() -> (String, bool),
) -> (String, bool) {
  match ts_type {
    Some(ts_type) => {
      record_ts_override(ts_type);
      let ((_, is_optional), _) = with_type_refs(infer);
      (ts_type.to_owned(), is_optional)
    }
    None => infer(),
  }
}

/// Records the dotted names hand-written TS text spells, as a superset of
/// the type references it holds.
pub(super) fn record_ts_override(ts_type: &str) {
  // TypeScript allows spaces around the dots of a qualified name
  // (`models . Config`); the CLI reads it as `models.Config`.
  let mut joined = String::with_capacity(ts_type.len());
  let mut rest = ts_type;
  while let Some(dot) = rest.find('.') {
    joined.push_str(rest[..dot].trim_end());
    joined.push('.');
    rest = rest[dot + 1..].trim_start();
  }
  joined.push_str(rest);
  let ts_type = joined.as_str();
  let is_name_char = |c: char| c == '_' || c == '$' || c.is_alphanumeric();
  let mut names = Vec::new();
  let mut chars = ts_type.char_indices().peekable();
  while let Some((start, first)) = chars.next() {
    if !is_name_char(first) {
      continue;
    }
    let mut end = start + first.len_utf8();
    while let Some(&(i, c)) = chars.peek() {
      if is_name_char(c) || c == '.' {
        end = i + c.len_utf8();
        chars.next();
      } else {
        break;
      }
    }
    // A number (`9e3`) is no name.
    if !first.is_ascii_digit() {
      names.push(ts_type[start..end].trim_end_matches('.'));
    }
  }
  TYPE_REFS.with(|refs| {
    if let Some(refs) = refs.borrow_mut().as_mut() {
      for name in names {
        if !refs
          .ts_override_names
          .iter()
          .any(|existing| existing == name)
        {
          refs.ts_override_names.push(name.to_owned());
        }
      }
    }
  });
}

/// Runs `f` (one item's `to_type_def`) and records the `#[napi]` type
/// references its type strings contain into the returned definition.
pub(crate) fn collect_type_refs(f: impl FnOnce() -> Option<TypeDef>) -> Option<TypeDef> {
  let (type_def, type_refs) = with_type_refs(f);
  type_def.map(|mut type_def| {
    type_def.type_refs = type_refs;
    type_def
  })
}

/// Runs `f` and returns the `#[napi]` type references it recorded, apart from
/// the ones of the definition being built around it.
pub(super) fn with_type_refs<T>(f: impl FnOnce() -> T) -> (T, TypeRefs) {
  let outer = TYPE_REFS.with(|refs| refs.borrow_mut().replace(TypeRefs::default()));
  let value = f();
  let type_refs = TYPE_REFS.with(|refs| std::mem::replace(&mut *refs.borrow_mut(), outer));
  (value, type_refs.unwrap_or_default())
}

/// Records `type_refs` again, for type text built earlier (a `Task`'s output
/// type) that is written into the definition being built now.
pub(super) fn replay_type_refs(type_refs: &TypeRefs) {
  for name in &type_refs.root {
    record_type_ref(name, true);
  }
  for name in &type_refs.unresolved {
    record_type_ref(name, false);
  }
  for name in &type_refs.ts_override_names {
    record_ts_override(name);
  }
}

pub(super) fn record_type_ref(name: &str, resolved: bool) {
  TYPE_REFS.with(|refs| {
    if let Some(refs) = refs.borrow_mut().as_mut() {
      let list = if resolved {
        &mut refs.root
      } else {
        &mut refs.unresolved
      };
      if !list.iter().any(|existing| existing == name) {
        list.push(name.to_owned());
      }
    }
  });
}

/// Registers `name` (a Rust type identifier) as an alias for `alias` (its JS
/// name), qualified by `js_mod` when the item was declared in a namespace, so
/// later lookups by Rust identifier resolve to a reference that's valid from
/// outside that namespace too.
pub(super) fn add_alias(name: String, alias: String, js_mod: Option<&str>) {
  let alias = match js_mod {
    Some(js_mod) => format!("{js_mod}.{alias}"),
    None => alias,
  };
  ALIAS.with(|aliases| {
    aliases.borrow_mut().insert(name, alias);
  });
}
