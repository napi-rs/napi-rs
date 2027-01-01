use std::collections::{BTreeMap, HashMap};
use std::hash::{BuildHasher, Hash};
#[cfg(not(feature = "noop"))]
use std::ptr;

#[cfg(feature = "object_indexmap")]
use indexmap::IndexMap;

use crate::bindgen_prelude::*;

#[cfg(not(feature = "noop"))]
use super::map_object::MapObject;

impl<K, V, S> TypeName for HashMap<K, V, S> {
  fn type_name() -> &'static str {
    "HashMap"
  }

  fn value_type() -> ValueType {
    ValueType::Object
  }
}

impl<K: From<String> + Eq + Hash, V: FromNapiValue, S> ValidateNapiValue for HashMap<K, V, S> {}

impl<K, V, S> ToNapiValue for HashMap<K, V, S>
where
  K: AsRef<str>,
  V: ToNapiValue,
{
  #[cfg(not(feature = "noop"))]
  unsafe fn to_napi_value(raw_env: sys::napi_env, val: Self) -> Result<sys::napi_value> {
    unsafe { entries_to_napi_value(raw_env, val) }
  }

  #[cfg(feature = "noop")]
  unsafe fn to_napi_value(_env: sys::napi_env, _val: Self) -> Result<sys::napi_value> {
    unimplemented!("HashMap is not supported in noop mode");
  }
}

impl<K, V, S> FromNapiValue for HashMap<K, V, S>
where
  K: From<String> + Eq + Hash,
  V: FromNapiValue,
  S: Default + BuildHasher,
{
  unsafe fn from_napi_value(env: sys::napi_env, napi_val: sys::napi_value) -> Result<Self> {
    let obj = unsafe { Object::from_napi_value(env, napi_val)? };
    let (names, len) = obj.property_names_raw()?;
    let mut map: HashMap<K, V, S> = HashMap::with_capacity_and_hasher(len as usize, S::default());
    for index in 0..len {
      if let Some((key, val)) = obj.property_at(names, index)? {
        let val = unsafe { V::from_napi_value(env, val)? };
        map.insert(K::from(key), val);
      }
    }

    Ok(map)
  }
}

impl<K, V> TypeName for BTreeMap<K, V> {
  fn type_name() -> &'static str {
    "BTreeMap"
  }

  fn value_type() -> ValueType {
    ValueType::Object
  }
}

impl<K: From<String> + Ord, V: FromNapiValue> ValidateNapiValue for BTreeMap<K, V> {}

impl<K, V> ToNapiValue for BTreeMap<K, V>
where
  K: AsRef<str>,
  V: ToNapiValue,
{
  #[cfg(not(feature = "noop"))]
  unsafe fn to_napi_value(raw_env: sys::napi_env, val: Self) -> Result<sys::napi_value> {
    unsafe { entries_to_napi_value(raw_env, val) }
  }

  #[cfg(feature = "noop")]
  unsafe fn to_napi_value(_env: sys::napi_env, _val: Self) -> Result<sys::napi_value> {
    unimplemented!("BTreeMap is not supported in noop mode");
  }
}

impl<K, V> FromNapiValue for BTreeMap<K, V>
where
  K: From<String> + Ord,
  V: FromNapiValue,
{
  unsafe fn from_napi_value(env: sys::napi_env, napi_val: sys::napi_value) -> Result<Self> {
    let obj = unsafe { Object::from_napi_value(env, napi_val)? };
    let mut map = BTreeMap::default();
    let (names, len) = obj.property_names_raw()?;
    for index in 0..len {
      if let Some((key, val)) = obj.property_at(names, index)? {
        let val = unsafe { V::from_napi_value(env, val)? };
        map.insert(K::from(key), val);
      }
    }

    Ok(map)
  }
}

#[cfg(feature = "object_indexmap")]
impl<K, V, S> TypeName for IndexMap<K, V, S> {
  fn type_name() -> &'static str {
    "IndexMap"
  }

  fn value_type() -> ValueType {
    ValueType::Object
  }
}

#[cfg(feature = "object_indexmap")]
impl<K: From<String> + Hash + Eq, V: FromNapiValue> ValidateNapiValue for IndexMap<K, V> {}

#[cfg(feature = "object_indexmap")]
impl<K, V, S> ToNapiValue for IndexMap<K, V, S>
where
  K: AsRef<str>,
  V: ToNapiValue,
  S: Default + BuildHasher,
{
  #[cfg(not(feature = "noop"))]
  unsafe fn to_napi_value(raw_env: sys::napi_env, val: Self) -> Result<sys::napi_value> {
    unsafe { entries_to_napi_value(raw_env, val) }
  }

  #[cfg(feature = "noop")]
  unsafe fn to_napi_value(_env: sys::napi_env, _val: Self) -> Result<sys::napi_value> {
    unimplemented!("BTreeMap is not supported in noop mode");
  }
}

#[cfg(feature = "object_indexmap")]
impl<K, V, S> FromNapiValue for IndexMap<K, V, S>
where
  K: From<String> + Hash + Eq,
  V: FromNapiValue,
  S: Default + BuildHasher,
{
  unsafe fn from_napi_value(env: sys::napi_env, napi_val: sys::napi_value) -> Result<Self> {
    let obj = unsafe { Object::from_napi_value(env, napi_val)? };
    let mut map = IndexMap::default();
    let (names, len) = obj.property_names_raw()?;
    for index in 0..len {
      if let Some((key, val)) = obj.property_at(names, index)? {
        let val = unsafe { V::from_napi_value(env, val)? };
        map.insert(K::from(key), val);
      }
    }

    Ok(map)
  }
}

#[cfg(not(feature = "noop"))]
unsafe fn entries_to_napi_value<K, V>(
  raw_env: sys::napi_env,
  entries: impl IntoIterator<Item = (K, V)>,
) -> Result<sys::napi_value>
where
  K: AsRef<str>,
  V: ToNapiValue,
{
  let env = Env::from(raw_env);
  let mut map = MapObject::new(&env)?;
  #[cfg(all(
    feature = "napi10",
    feature = "node_version_detect",
    feature = "dyn-symbols",
  ))]
  let create_key = {
    let node_version = NODE_VERSION.get().unwrap();
    if node_version.major >= 20 && node_version.minor >= 18 {
      sys::node_api_create_property_key_utf8
    } else {
      sys::napi_create_string_utf8
    }
  };
  #[cfg(not(all(
    feature = "napi10",
    feature = "node_version_detect",
    feature = "dyn-symbols"
  )))]
  let create_key = sys::napi_create_string_utf8;

  for (k, v) in entries {
    let key = k.as_ref();
    let mut property_key = ptr::null_mut();
    check_status!(
      unsafe {
        create_key(
          raw_env,
          key.as_ptr().cast(),
          key.len() as isize,
          &mut property_key,
        )
      },
      "Failed to create property key with `{key}`"
    )?;
    unsafe { map.insert(property_key, V::to_napi_value(raw_env, v)?)? };
  }

  Ok(map.value().value)
}
