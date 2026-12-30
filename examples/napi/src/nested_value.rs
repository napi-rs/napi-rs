use std::collections::HashMap;

use napi::bindgen_prelude::*;

// Types that contain themselves, so the JavaScript value decides how deep their
// conversion goes. The functions return how many nested values arrived.

#[napi(object, object_to_js = false)]
pub struct NestedObject {
  pub children: Vec<NestedObject>,
}

#[napi(object, object_to_js = false)]
pub struct NestedMap {
  pub entries: HashMap<String, NestedMap>,
}

#[napi(object, object_to_js = false)]
pub struct NestedEither {
  // Two variants that both recurse: when one is refused, `Either` tries the other.
  pub children: Option<Either<Vec<NestedEither>, Vec<NestedObject>>>,
}

#[napi(array)]
pub struct NestedArray(pub Vec<NestedArray>);

#[napi(transparent)]
pub struct NestedTransparent(pub Vec<NestedTransparent>);

#[napi]
pub enum NestedEnum {
  Leaf,
  Node { children: Vec<NestedEnum> },
}

fn count<T>(root: T, children: impl Fn(T) -> Vec<T>) -> u32 {
  let mut pending = vec![root];
  let mut count = 0;
  while let Some(value) = pending.pop() {
    count += 1;
    pending.extend(children(value));
  }
  count
}

#[napi]
pub fn count_nested_object(value: NestedObject) -> u32 {
  count(value, |value| value.children)
}

#[napi]
pub fn count_nested_map(value: NestedMap) -> u32 {
  count(value, |value| value.entries.into_values().collect())
}

#[napi]
pub fn count_nested_either(value: NestedEither) -> u32 {
  count(value, |value| match value.children {
    Some(Either::A(children)) => children,
    _ => vec![],
  })
}

#[napi]
pub fn count_nested_array(value: NestedArray) -> u32 {
  count(value, |value| value.0)
}

#[napi]
pub fn count_nested_transparent(value: NestedTransparent) -> u32 {
  count(value, |value| value.0)
}

#[napi]
pub fn count_nested_enum(value: NestedEnum) -> u32 {
  count(value, |value| match value {
    NestedEnum::Leaf => vec![],
    NestedEnum::Node { children } => children,
  })
}

#[derive(Deserialize)]
struct NestedSerdeStruct {
  next: Option<Box<NestedSerdeStruct>>,
}

#[derive(Deserialize)]
enum NestedSerdeEnum {
  Leaf,
  Newtype(Box<NestedSerdeEnum>),
  Tuple(u32, Box<NestedSerdeEnum>),
  Struct { next: Box<NestedSerdeEnum> },
}

#[napi]
pub fn count_nested_serde_struct(env: Env, value: Unknown) -> Result<u32> {
  let value: NestedSerdeStruct = env.from_js_value(value)?;
  Ok(count(value, |value| {
    value.next.map(|next| *next).into_iter().collect()
  }))
}

#[napi]
pub fn count_nested_serde_enum(env: Env, value: Unknown) -> Result<u32> {
  let value: NestedSerdeEnum = env.from_js_value(value)?;
  Ok(count(value, |value| match value {
    NestedSerdeEnum::Leaf => vec![],
    NestedSerdeEnum::Newtype(next)
    | NestedSerdeEnum::Tuple(_, next)
    | NestedSerdeEnum::Struct { next } => vec![*next],
  }))
}

/// The reason of the error that `callback` throws, followed by those of its `cause` chain.
#[napi]
pub fn thrown_reasons(callback: Function<(), ()>) -> Vec<String> {
  let error = callback.call(()).err();
  std::iter::successors(error.as_ref(), |error| error.cause.as_deref())
    .map(|error| error.reason.clone())
    .collect()
}
