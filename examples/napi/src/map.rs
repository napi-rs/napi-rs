use rustc_hash::FxBuildHasher;
use std::collections::{BTreeMap, HashMap};

use indexmap::IndexMap;
use napi::bindgen_prelude::*;
use serde::ser::{Serialize, SerializeMap, Serializer};
use serde_json::Value;

#[napi]
fn get_mapping() -> HashMap<String, u32> {
  let mut map = HashMap::new();
  map.insert("a".to_string(), 101);
  map.insert("b".to_string(), 102);
  map.insert("\0c".to_string(), 103);
  map
}

#[napi]
fn sum_mapping(nums: HashMap<String, u32>) -> u32 {
  nums.into_values().sum()
}

#[napi]
fn get_mapping_with_hasher() -> HashMap<String, u32, FxBuildHasher> {
  let mut map = HashMap::with_hasher(FxBuildHasher);
  map.insert("a".to_string(), 101);
  map.insert("b".to_string(), 102);
  map
}

#[napi]
fn get_btree_mapping() -> BTreeMap<String, u32> {
  let mut map = BTreeMap::new();
  map.insert("a".to_string(), 101);
  map.insert("b".to_string(), 102);
  map.insert("\0c".to_string(), 103);
  map
}

#[napi]
fn sum_btree_mapping(nums: BTreeMap<String, u32>) -> u32 {
  nums.into_values().sum()
}

#[napi]
fn get_index_mapping() -> IndexMap<String, u32> {
  let mut map = IndexMap::new();
  map.insert("a".to_string(), 101);
  map.insert("b".to_string(), 102);
  map.insert("\0c".to_string(), 103);
  map
}

#[napi]
fn get_index_mapping_with_hasher() -> IndexMap<String, u32, FxBuildHasher> {
  let mut map = IndexMap::with_hasher(FxBuildHasher);
  map.insert("a".to_string(), 101);
  map.insert("b".to_string(), 102);
  map
}

#[napi]
fn sum_index_mapping(nums: IndexMap<String, u32>) -> u32 {
  nums.into_values().sum()
}

#[napi]
fn indexmap_passthrough(fixture: IndexMap<String, u32>) -> IndexMap<String, u32> {
  fixture
}

// The entries of these maps come from outside, so a key can be `__proto__`.

#[napi]
fn hash_map_from_entries(entries: Vec<(String, Value)>) -> HashMap<String, Value> {
  entries.into_iter().collect()
}

#[napi]
fn btree_map_from_entries(entries: Vec<(String, Value)>) -> BTreeMap<String, Value> {
  entries.into_iter().collect()
}

#[napi]
fn index_map_from_entries(entries: Vec<(String, Value)>) -> IndexMap<String, Value> {
  entries.into_iter().collect()
}

#[napi]
fn json_from_entries(entries: Vec<(String, Value)>) -> Value {
  Value::Object(entries.into_iter().collect())
}

struct SerializedEntries {
  entries: Vec<(Value, Value)>,
  split: bool,
}

impl Serialize for SerializedEntries {
  fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
    let mut map = serializer.serialize_map(Some(self.entries.len()))?;
    for (key, value) in &self.entries {
      if self.split {
        map.serialize_key(key)?;
        map.serialize_value(value)?;
      } else {
        map.serialize_entry(key, value)?;
      }
    }
    map.end()
  }
}

/// The keys can be anything that serializes, such as numbers and arrays. `split` passes each
/// key and its value to the serializer in two steps.
#[napi]
fn serialize_entries(env: &Env, entries: Vec<(Value, Value)>, split: bool) -> Result<Unknown<'_>> {
  env.to_js_value(&SerializedEntries { entries, split })
}

#[derive(Serialize)]
struct Flattened {
  id: u32,
  #[serde(flatten)]
  rest: BTreeMap<String, Value>,
}

#[napi]
fn serialize_flattened(env: &Env, id: u32, rest: BTreeMap<String, Value>) -> Result<Unknown<'_>> {
  env.to_js_value(&Flattened { id, rest })
}
