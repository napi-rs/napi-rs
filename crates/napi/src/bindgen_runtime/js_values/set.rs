use std::collections::{BTreeSet, HashSet};
use std::hash::{BuildHasher, Hash};

#[cfg(feature = "object_indexmap")]
use indexmap::IndexSet;

use crate::bindgen_prelude::*;

impl<V, S> TypeName for HashSet<V, S> {
  fn type_name() -> &'static str {
    "HashSet"
  }

  fn value_type() -> ValueType {
    ValueType::Object
  }
}

impl<V: FromNapiValue, S> ValidateNapiValue for HashSet<V, S> {}

impl<V, S> ToNapiValue for HashSet<V, S>
where
  V: ToNapiValue,
{
  unsafe fn to_napi_value(raw_env: sys::napi_env, val: Self) -> Result<sys::napi_value> {
    values_to_set(raw_env, val)
  }
}

impl<V, S> FromNapiValue for HashSet<V, S>
where
  V: FromNapiValue + PartialEq + Eq + Hash,
  S: Default + BuildHasher,
{
  unsafe fn from_napi_value(env: sys::napi_env, napi_val: sys::napi_value) -> Result<Self> {
    let obj = Object::from_raw(env, napi_val);
    let mut set = HashSet::default();
    for_each_value(obj, |v| {
      set.insert(v);
    })?;
    Ok(set)
  }
}

impl<V> TypeName for BTreeSet<V> {
  fn type_name() -> &'static str {
    "BTreeSet"
  }

  fn value_type() -> ValueType {
    ValueType::Object
  }
}

impl<V: FromNapiValue> ValidateNapiValue for BTreeSet<V> {}

impl<V> ToNapiValue for BTreeSet<V>
where
  V: ToNapiValue,
{
  unsafe fn to_napi_value(raw_env: sys::napi_env, val: Self) -> Result<sys::napi_value> {
    values_to_set(raw_env, val)
  }
}

impl<V> FromNapiValue for BTreeSet<V>
where
  V: FromNapiValue + Ord,
{
  unsafe fn from_napi_value(env: sys::napi_env, napi_val: sys::napi_value) -> Result<Self> {
    let obj = unsafe { Object::from_napi_value(env, napi_val)? };
    let mut set = BTreeSet::default();
    for_each_value(obj, |v| {
      set.insert(v);
    })?;
    Ok(set)
  }
}

#[cfg(feature = "object_indexmap")]
impl<V, S> TypeName for IndexSet<V, S> {
  fn type_name() -> &'static str {
    "IndexSet"
  }

  fn value_type() -> ValueType {
    ValueType::Object
  }
}
#[cfg(feature = "object_indexmap")]
impl<V: FromNapiValue, S> ValidateNapiValue for IndexSet<V, S> {}
#[cfg(feature = "object_indexmap")]
impl<V, S> ToNapiValue for IndexSet<V, S>
where
  V: ToNapiValue,
{
  unsafe fn to_napi_value(raw_env: sys::napi_env, val: Self) -> Result<sys::napi_value> {
    values_to_set(raw_env, val)
  }
}
#[cfg(feature = "object_indexmap")]
impl<V, S> FromNapiValue for IndexSet<V, S>
where
  V: FromNapiValue + PartialEq + Eq + Hash,
  S: Default + BuildHasher,
{
  unsafe fn from_napi_value(env: sys::napi_env, napi_val: sys::napi_value) -> Result<Self> {
    let obj = Object::from_raw(env, napi_val);
    let mut set = IndexSet::default();
    for_each_value(obj, |v| {
      set.insert(v);
    })?;
    Ok(set)
  }
}

#[inline]
fn values_to_set<V: ToNapiValue>(
  raw_env: sys::napi_env,
  values: impl IntoIterator<Item = V>,
) -> Result<sys::napi_value> {
  let env = Env::from(raw_env);
  let obj = env.get_global()?;
  let set_class = obj.get_named_property_unchecked::<Function<'_, Array, ()>>("Set")?;
  let set = set_class.new_instance(Array::from_vec(&env, values.into_iter().collect())?)?;

  Ok(set.0.value)
}

/// Passes the values of `set`, a JavaScript `Set`, to `insert`.
#[inline]
fn for_each_value<V: FromNapiValue>(set: Object, mut insert: impl FnMut(V)) -> Result<()> {
  let iter_creator: Function<'_, (), Object> = set.get_named_property("values")?;
  let iter = iter_creator.apply(set, ())?;
  let next: Function<'_, (), Object> = iter.get_named_property("next")?;
  while {
    let o: Object = next.apply(iter, ())?;
    let done: bool = o.get_named_property("done")?;
    if !done {
      let v = o.get_named_property_unchecked::<V>("value")?;
      insert(v);
    }
    !done
  } {}
  Ok(())
}
