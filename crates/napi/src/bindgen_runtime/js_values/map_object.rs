use std::ptr;

use crate::{bindgen_runtime::Object, check_status, sys, Env, Result, Value};

/// V8 keeps a new object in fast mode for this many properties, whether they are assigned or
/// defined.
const FAST_PROPERTIES: usize = 16;

/// After `FAST_PROPERTIES`, one property out of this many is assigned. V8 grows the storage of an
/// object by three properties at a time and only leaves fast mode when the storage is full, so this
/// must not be a multiple of three.
const ASSIGN_INTERVAL: usize = 8;

/// A new JS object that receives the entries of a Rust map.
///
/// The keys can come from outside, so each entry becomes an own property, as in `JSON.parse`.
/// An assignment (`napi_set_property`) calls the setters that the object inherits instead: with
/// the key `__proto__` it replaces the prototype of the object, and a setter that JS installed on
/// `Object.prototype` runs while the remaining entries can still borrow memory that JS owns.
pub(crate) struct MapObject<'env> {
  object: Object<'env>,
  len: usize,
}

impl<'env> MapObject<'env> {
  pub(crate) fn new(env: &Env) -> Result<Self> {
    Ok(Self {
      object: Object::new(env)?,
      len: 0,
    })
  }

  pub(crate) fn value(&self) -> Value {
    self.object.0
  }

  /// Add an own property, or replace the value if the object already has the key.
  ///
  /// # Safety
  ///
  /// `key` must be a valid handle of a JS string, and `value` a valid handle of a JS value. Both
  /// must belong to the env of this object.
  pub(crate) unsafe fn insert(
    &mut self,
    key: sys::napi_value,
    value: sys::napi_value,
  ) -> Result<()> {
    let Value {
      env, value: object, ..
    } = self.value();
    let index = self.len;
    self.len += 1;

    // V8 switches an object to dictionary mode after about 20 assigned properties, but only after
    // about 130 defined ones. Until then each new order of the keys, which is every `HashMap`,
    // makes it create a hidden class per property, and that is 12 times slower for 1000 entries.
    // So assign now and then, where that is the same as defining: when neither the object nor
    // `Object.prototype` has the key. On wasm, emnapi has to build a JS descriptor object for each
    // defined property, so check and assign is the faster way for every entry.
    let mut define =
      !cfg!(target_family = "wasm") && (index < FAST_PROPERTIES || index % ASSIGN_INTERVAL != 3);
    if !define {
      check_status!(
        unsafe { sys::napi_has_property(env, object, key, &mut define) },
        "Failed to check property"
      )?;
    }
    if !define {
      return check_status!(
        unsafe { sys::napi_set_property(env, object, key, value) },
        "Failed to set property"
      );
    }

    let property = sys::napi_property_descriptor {
      utf8name: ptr::null(),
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
      unsafe { sys::napi_define_properties(env, object, 1, &property) },
      "Failed to define property"
    )
  }
}
