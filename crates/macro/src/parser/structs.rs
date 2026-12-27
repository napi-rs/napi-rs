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

fn last_in_namespace<'a>(
  structs: &'a NamedItems<ExpandedStruct>,
  name: &str,
  namespace: Option<&str>,
) -> Option<&'a ExpandedStruct> {
  structs
    .same_name(name)
    .rfind(|expanded| expanded.namespace.as_deref() == namespace)
}

/// The struct of an `impl path` in `namespace`. When it is not certain which one `path` means, it
/// is the last one with its name in `namespace`, or else the last one with its name. An `impl`
/// without a namespace can belong to a struct that has one.
fn with_struct_of_impl<T>(
  path: &Path,
  namespace: Option<&str>,
  f: impl FnOnce(&ExpandedStruct) -> T,
) -> Option<T> {
  let structs = STRUCTS.lock().unwrap();
  let name = path.segments.last()?.ident.to_string();
  let expanded = structs
    .find_exact(path)
    .or_else(|| {
      namespace?;
      last_in_namespace(&structs, &name, namespace)
    })
    .or_else(|| structs.same_name(&name).next_back())?;
  Some(f(expanded))
}

pub(super) fn struct_of_impl(path: &Path, namespace: Option<&str>) -> Option<ExpandedStruct> {
  with_struct_of_impl(path, namespace, Clone::clone)
}

/// The struct of an `impl path` in `namespace` that says whether its instances are iterators.
///
/// There is none when only the struct is in a namespace: its `impl` registers another class.
pub(super) fn iterator_struct_of_impl(
  path: &Path,
  namespace: Option<&str>,
) -> Option<ExpandedStruct> {
  let structs = STRUCTS.lock().unwrap();
  let name = path.segments.last()?.ident.to_string();
  let expanded = match structs.find_exact(path) {
    Some(expanded) => Some(expanded).filter(|expanded| {
      expanded.namespace.is_none() || expanded.namespace.as_deref() == namespace
    }),
    None => last_in_namespace(&structs, &name, namespace)
      .or_else(|| last_in_namespace(&structs, &name, None)),
  };
  expanded.cloned()
}

/// Checks a constructor or a factory in an `impl path` in `namespace`.
pub(super) fn check_struct_of_impl(
  path: &Path,
  namespace: Option<&str>,
  defines_ctor: bool,
) -> BindgenResult<()> {
  let name = &path.segments.last().unwrap().ident;
  let has_other_ctor = with_struct_of_impl(path, namespace, |expanded| {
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
