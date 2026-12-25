//! Expanded items by their Rust name.
//!
//! A macro cannot resolve a name, and items of different modules can have the same one. All that it
//! can find out is in which `mod name { .. }` blocks of its file some code is. Names in the body of
//! a `macro_rules!` macro have the position of that body, but mean an item where the macro is used.

use std::{
  cell::RefCell,
  collections::{hash_map::Entry, HashMap},
  path::PathBuf,
};

use proc_macro2::{Ident, Span};
use syn::Path;

mod scopes;

use scopes::{scope_at, scopes, Position, Scope};

#[doc(hidden)]
pub struct NamedItems<T>(HashMap<String, Vec<(Option<Location>, T)>>);

impl<T> Default for NamedItems<T> {
  fn default() -> Self {
    Self(HashMap::new())
  }
}

impl<T: PartialEq> NamedItems<T> {
  pub fn insert(&mut self, name: &Ident, item: T) {
    let entry = (Location::of_span(name.span()), item);
    let same_name = self.0.entry(name.to_string()).or_default();
    // An editor can expand the same code again.
    same_name.retain(|other| *other != entry);
    same_name.push(entry);
  }

  pub fn iter(&self) -> impl Iterator<Item = &T> {
    self.0.values().flatten().map(|(_, item)| item)
  }

  /// All items with the name, in the order of their expansion.
  pub fn same_name(&self, name: &str) -> impl DoubleEndedIterator<Item = &T> {
    self.0.get(name).into_iter().flatten().map(|(_, item)| item)
  }

  /// The one of several items with the same name that `path` means in the item which is being
  /// expanded, or `None` when that is not certain, for example because the other one is in another
  /// file.
  pub fn find_exact(&self, path: &Path) -> Option<&T> {
    let name = &path.segments.last()?.ident;
    let same_name = self.0.get(&name.to_string())?;
    if same_name.len() < 2 {
      return None;
    }
    // Code in the body of a function can have its own names. A macro call looks the same.
    if !Location::of_span(Span::call_site())?.scope()?.is_module {
      return None;
    }
    let location = Location::of_span(name.span())?;
    let module = join(location.scope()?.module, path)?;
    let mut exact = None;
    for (other, item) in same_name {
      let Some(other) = other.as_ref().filter(|other| other.file == location.file) else {
        continue;
      };
      let scope = other.scope()?;
      if scope.module == module {
        // An item in the body of a function is not in the module.
        if !scope.is_module {
          return None;
        }
        exact = Some(item);
      }
    }
    exact
  }
}

#[derive(PartialEq)]
struct Location {
  file: PathBuf,
  position: Position,
}

thread_local! {
  static SCOPES: RefCell<HashMap<PathBuf, Vec<(Position, Scope)>>> = Default::default();
}

impl Location {
  /// `None` outside of a macro, such as in a unit test, or when there is no source file.
  fn of_span(span: Span) -> Option<Self> {
    if !proc_macro::is_available() {
      return None;
    }
    let span = span.unwrap();
    let start = span.start();
    Some(Self {
      file: span.local_file()?,
      position: (start.line(), start.column()),
    })
  }

  fn scope(&self) -> Option<Scope> {
    SCOPES.with_borrow_mut(|files| {
      let scopes = match files.entry(self.file.clone()) {
        Entry::Occupied(entry) => entry.into_mut(),
        Entry::Vacant(entry) => entry.insert(scopes(&std::fs::read_to_string(&self.file).ok()?)),
      };
      Some(scope_at(scopes, self.position))
    })
  }
}

/// The module that has the item which `path` names in `module`, if it is in the same file.
fn join(mut module: Vec<String>, path: &Path) -> Option<Vec<String>> {
  if path.leading_colon.is_some() {
    return None;
  }
  for segment in path.segments.iter().take(path.segments.len() - 1) {
    match segment.ident.to_string().as_str() {
      "self" => {}
      "super" => {
        module.pop()?;
      }
      "crate" => return None,
      name => module.push(name.to_owned()),
    }
  }
  Some(module)
}

#[cfg(test)]
mod tests {
  use super::join;

  #[test]
  fn a_path_names_a_module_relative_to_its_own() {
    for (path, expected) in [
      ("Item", Some("a::b")),
      ("self::Item", Some("a::b")),
      ("c::d::Item", Some("a::b::c::d")),
      ("super::Item", Some("a")),
      ("super::super::r#c::Item", Some("r#c")),
      // These can be in another file.
      ("super::super::super::Item", None),
      ("crate::a::Item", None),
      ("::a::Item", None),
    ] {
      let module = join(
        vec!["a".to_owned(), "b".to_owned()],
        &syn::parse_str(path).unwrap(),
      );
      assert_eq!(
        module.map(|names| names.join("::")).as_deref(),
        expected,
        "{path}"
      );
    }
  }
}
