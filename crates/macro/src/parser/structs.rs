//! The structs that `#[napi]` has expanded, for the `impl` blocks that come later.

use std::cell::Cell;
use std::sync::{LazyLock, Mutex};

use napi_derive_backend::{BindgenResult, NamedItems};
use proc_macro2::Ident;
use syn::Path;

static STRUCTS: LazyLock<Mutex<NamedItems<ExpandedStruct>>> = LazyLock::new(Default::default);

#[derive(Clone, PartialEq)]
pub(super) struct ExpandedStruct {
  pub(super) namespace: Option<String>,
  pub(super) js_name: String,
  pub(super) ctor_defined: Cell<bool>,
  pub(super) disposable: bool,
  pub(super) is_generator: bool,
  pub(super) is_async_generator: bool,
}

pub(super) fn record_struct(name: &Ident, expanded: ExpandedStruct) {
  STRUCTS.lock().unwrap().insert(name, expanded);
}

/// The last struct `name` in `namespace`, or at the root for `None`.
pub(super) fn struct_in(name: &Ident, namespace: Option<&str>) -> Option<ExpandedStruct> {
  let structs = STRUCTS.lock().unwrap();
  let expanded = structs
    .same_name(&name.to_string())
    .rfind(|expanded| expanded.namespace.as_deref() == namespace)?;
  Some(expanded.clone())
}

/// The struct that `path` means, or the last one with its name when that is not certain.
fn with_struct_of_impl<T>(path: &Path, f: impl FnOnce(&ExpandedStruct) -> T) -> Option<T> {
  let structs = STRUCTS.lock().unwrap();
  let expanded = structs.find_exact(path).or_else(|| {
    let name = &path.segments.last()?.ident;
    structs.same_name(&name.to_string()).next_back()
  })?;
  Some(f(expanded))
}

pub(super) fn struct_of_impl(path: &Path) -> Option<ExpandedStruct> {
  with_struct_of_impl(path, Clone::clone)
}

/// Checks a constructor or a factory in an `impl path`.
pub(super) fn check_struct_of_impl(path: &Path, defines_ctor: bool) -> BindgenResult<()> {
  let name = &path.segments.last().unwrap().ident;
  let has_other_ctor = with_struct_of_impl(path, |expanded| {
    defines_ctor && !cfg!(debug_assertions) && expanded.ctor_defined.replace(true)
  });
  match has_other_ctor {
    None => bail_span!(
      name,
      "Did not find struct `{}` parsed before expand #[napi] for impl",
      name,
    ),
    Some(true) => bail_span!(
      name,
      "Constructor has already been defined for struct `{}`",
      name
    ),
    Some(false) => Ok(()),
  }
}
