use napi::{CallContext, JsBoolean, JsObject, Ref, Result, Unknown};

/// Drops a reference to the first argument without `unref`.
#[js_function(1)]
pub fn drop_value_ref(ctx: CallContext) -> Result<JsBoolean> {
  let value = ctx.get::<Unknown>(0)?;
  drop(Ref::new(ctx.env, &value)?);
  ctx.env.get_boolean(true)
}

/// Uses a reference again after `unref`, and returns whether every use was an error.
#[js_function(1)]
pub fn value_ref_fails_after_unref(ctx: CallContext) -> Result<JsBoolean> {
  let value = ctx.get::<Unknown>(0)?;
  let mut reference = Ref::new(ctx.env, &value)?;
  reference.unref(ctx.env)?;
  let failed = reference.unref(ctx.env).is_err() && reference.get_value(ctx.env).is_err();
  ctx.env.get_boolean(failed)
}

pub fn register_js(exports: &mut JsObject) -> Result<()> {
  exports.create_named_method("dropValueRef", drop_value_ref)?;
  exports.create_named_method("valueRefFailsAfterUnref", value_ref_fails_after_unref)?;
  Ok(())
}
