use std::convert::TryInto;

use napi::{CallContext, ContextlessResult, Env, JsNumber, JsObject, Result};

#[contextless_function]
fn test_create_array(env: Env) -> ContextlessResult<JsObject> {
  env.create_empty_array().map(Some)
}

#[js_function(1)]
fn test_create_array_with_length(ctx: CallContext) -> Result<JsObject> {
  let length: u32 = ctx.get::<JsNumber>(0)?.try_into()?;
  ctx.env.create_array_with_length(length as usize)
}

pub fn register_js(exports: &mut JsObject) -> Result<()> {
  exports.create_named_method("testCreateArray", test_create_array)?;
  exports.create_named_method("testCreateArrayWithLength", test_create_array_with_length)?;

  Ok(())
}
