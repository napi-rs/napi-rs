use std::collections::HashMap;
use std::ffi::CStr;
use std::ptr;

use rustc_hash::FxBuildHasher;

use crate::{check_status, sys, Error, Result, Status};

/// The namespaced exports of one load, kept until every top-level export and class exists.
#[derive(Default)]
pub(super) struct Namespaces {
  /// The members of each namespace by path (`"a.b"`, no trailing NUL), in registration order.
  /// Member names keep their trailing NUL.
  members: HashMap<&'static str, Vec<(&'static str, sys::napi_value)>, FxBuildHasher>,
}

impl Namespaces {
  /// Sets a top-level export (`js_mod` is `None`) on `exports` now, or keeps a namespaced one
  /// for [`Namespaces::attach`]. `name` ends with a NUL.
  pub(super) unsafe fn export(
    &mut self,
    env: sys::napi_env,
    exports: sys::napi_value,
    js_mod: Option<&'static str>,
    name: &'static str,
    value: sys::napi_value,
    kind: &str,
  ) -> Result<()> {
    if let Some(js_mod) = js_mod {
      self
        .members
        .entry(strip_nul(js_mod))
        .or_default()
        .push((name, value));
      return Ok(());
    }
    let js_name = unsafe { CStr::from_bytes_with_nul_unchecked(name.as_bytes()) };
    check_status!(
      unsafe { sys::napi_set_named_property(env, exports, js_name.as_ptr(), value) },
      "Failed to register {} `{}`",
      kind,
      strip_nul(name),
    )
  }

  /// Puts every namespace on `exports`, parents before children, and then its members.
  ///
  /// When the path of a namespace already holds a function or an object as an own property
  /// (a `#[napi]` function, a class, an enum or another namespace), the namespace merges into
  /// that value, the way TypeScript merges `function f` with `namespace f`. The generated d.ts
  /// already declares both. These fail the load instead of dropping or replacing a value:
  /// - the path holds a primitive, such as a `const` (TypeScript rejects it too, TS2451);
  /// - the value is a function and the namespace or a member would replace one of its own
  ///   properties, such as a class static or `prototype` (TS2300).
  ///
  /// In a plain object (a namespace or an enum), a member replaces an own property of the
  /// same name, as a set did before. So a second load into the same `module.exports` works.
  pub(super) unsafe fn attach(&self, env: sys::napi_env, exports: sys::napi_value) -> Result<()> {
    let paths = namespace_paths(self.members.keys().copied())?;
    // Each namespace's object, and whether it is a function (a `#[napi]` function or a class).
    let mut objects: HashMap<&str, (sys::napi_value, bool), FxBuildHasher> =
      HashMap::with_capacity_and_hasher(paths.len(), FxBuildHasher);
    for path in paths {
      let (parent, name) = match path.rsplit_once('.') {
        // The parent is shallower, so it is already in `objects`.
        Some((parent_path, name)) => {
          let (parent, parent_is_function) = objects[parent_path];
          let key = unsafe { property_key(env, name) }?;
          // Under a function, only a member of the parent namespace can hold this namespace.
          // Any other own property (a class static, `prototype`, `name`) belongs to the class.
          if parent_is_function
            && !self.is_member(parent_path, name)
            && unsafe { has_own(env, parent, key, path) }?
          {
            return Err(Error::new(
              Status::InvalidArg,
              format!(
                "Cannot export namespace `{path}`: `{parent_path}` already has a property `{name}`"
              ),
            ));
          }
          (parent, name)
        }
        None => (exports, path),
      };
      let key = unsafe { property_key(env, name) }?;
      let mut value_type = sys::ValueType::napi_object;
      let object = if unsafe { has_own(env, parent, key, path) }? {
        let mut value = ptr::null_mut();
        check_status!(
          unsafe { sys::napi_get_property(env, parent, key, &mut value) },
          "Failed to read export `{}`",
          path
        )?;
        check_status!(
          unsafe { sys::napi_typeof(env, value, &mut value_type) },
          "Failed to read export `{}`",
          path
        )?;
        if value_type != sys::ValueType::napi_object && value_type != sys::ValueType::napi_function
        {
          return Err(Error::new(
            Status::InvalidArg,
            format!(
              "Cannot export namespace `{path}`: `{path}` already holds a value that is not a function or an object"
            ),
          ));
        }
        value
      } else {
        let mut object = ptr::null_mut();
        check_status!(
          unsafe { sys::napi_create_object(env, &mut object) },
          "Create export JavaScript Object [{}] failed",
          path
        )?;
        unsafe { define_property(env, parent, ptr::null(), key, object, path) }?;
        object
      };
      let is_function = value_type == sys::ValueType::napi_function;
      objects.insert(path, (object, is_function));

      let members = self.members.get(path).map_or(&[][..], Vec::as_slice);
      for (i, &(member, value)) in members.iter().enumerate() {
        let full_name = format!("{path}.{}", strip_nul(member));
        // A member must not replace a property of a function, such as a class static or
        // `prototype` (TypeScript rejects it too, TS2300). A repeat of a member replaces the
        // earlier one, as it always did.
        if is_function && !members[..i].iter().any(|(earlier, _)| *earlier == member) {
          let member_key = unsafe { property_key(env, strip_nul(member)) }?;
          if unsafe { has_own(env, object, member_key, &full_name) }? {
            return Err(Error::new(
              Status::InvalidArg,
              format!(
                "Cannot export `{full_name}`: `{path}` already has a property `{}`",
                strip_nul(member)
              ),
            ));
          }
        }
        let utf8name = unsafe { CStr::from_bytes_with_nul_unchecked(member.as_bytes()) };
        unsafe {
          define_property(
            env,
            object,
            utf8name.as_ptr(),
            ptr::null_mut(),
            value,
            &full_name,
          )
        }?;
      }
    }
    Ok(())
  }

  fn is_member(&self, path: &str, name: &str) -> bool {
    self
      .members
      .get(path)
      .is_some_and(|members| members.iter().any(|(member, _)| strip_nul(member) == name))
  }
}

unsafe fn has_own(
  env: sys::napi_env,
  object: sys::napi_value,
  key: sys::napi_value,
  path: &str,
) -> Result<bool> {
  let mut has = false;
  check_status!(
    unsafe { sys::napi_has_own_property(env, object, key, &mut has) },
    "Failed to read export `{}`",
    path
  )?;
  Ok(has)
}

/// Every namespace path in `paths` and all of its parents, parents first. Within one depth the
/// paths are in name order, so the first error is the same on every load.
fn namespace_paths<'a>(paths: impl IntoIterator<Item = &'a str>) -> Result<Vec<&'a str>> {
  let mut all = Vec::new();
  for mut path in paths {
    loop {
      all.push(path);
      match path.rsplit_once('.') {
        Some((parent, _)) => path = parent,
        None => break,
      }
    }
  }
  all.sort_unstable_by_key(|path| (path.matches('.').count(), *path));
  all.dedup();
  if let Some(path) = all.iter().find(|path| path.contains('\0')) {
    return Err(Error::new(
      Status::InvalidArg,
      format!("Namespace `{}` contains a NUL byte", path.escape_debug()),
    ));
  }
  Ok(all)
}

fn strip_nul(name: &'static str) -> &'static str {
  name.strip_suffix('\0').unwrap_or(name)
}

unsafe fn property_key(env: sys::napi_env, name: &str) -> Result<sys::napi_value> {
  let mut key = ptr::null_mut();
  check_status!(
    unsafe {
      sys::napi_create_string_utf8(env, name.as_ptr().cast(), name.len() as isize, &mut key)
    },
    "Failed to create the property key `{}`",
    name
  )?;
  Ok(key)
}

/// Defines a writable, enumerable and configurable data property, as a set would make. A set
/// would also run an inherited setter, such as `Function.prototype.caller` on a merged
/// function, which drops the value. The name is `utf8name` when it is not null, else `key`.
unsafe fn define_property(
  env: sys::napi_env,
  object: sys::napi_value,
  utf8name: *const std::ffi::c_char,
  key: sys::napi_value,
  value: sys::napi_value,
  path: &str,
) -> Result<()> {
  let descriptor = sys::napi_property_descriptor {
    utf8name,
    name: key,
    method: None,
    getter: None,
    setter: None,
    value,
    attributes: sys::PropertyAttributes::writable
      | sys::PropertyAttributes::enumerable
      | sys::PropertyAttributes::configurable,
    data: ptr::null_mut(),
  };
  check_status!(
    unsafe { sys::napi_define_properties(env, object, 1, &descriptor) },
    "Failed to register export `{}`",
    path
  )
}

#[cfg(test)]
mod tests {
  use super::namespace_paths;

  #[test]
  fn parents_come_first_in_name_order() {
    assert_eq!(
      namespace_paths(["a.b.c", "x", "a.d", "a"]).unwrap(),
      ["a", "x", "a.b", "a.d", "a.b.c"]
    );
  }

  #[test]
  fn empty_segments_are_kept() {
    assert_eq!(namespace_paths([".lead"]).unwrap(), ["", ".lead"]);
    assert_eq!(namespace_paths(["m..n"]).unwrap(), ["m", "m.", "m..n"]);
  }

  #[test]
  fn a_nul_byte_names_the_namespace() {
    let error = namespace_paths(["ok", "nul\0x.y"]).unwrap_err();
    assert_eq!(error.reason, "Namespace `nul\\0x` contains a NUL byte");
  }
}
