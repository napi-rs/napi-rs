use std::mem::ManuallyDrop;
use std::str;
use std::sync::atomic::{AtomicU32, Ordering};

use napi::{
  bindgen_prelude::BufferSlice, noop_finalize, CallContext, ContextlessResult, Env, Error,
  JsNumber, JsObject, JsString, Result, Status, Unknown,
};

#[js_function(1)]
pub fn get_buffer_length(ctx: CallContext) -> Result<JsNumber> {
  let buffer = ctx.get::<BufferSlice>(0)?;
  ctx.env.create_uint32(buffer.len() as u32)
}

#[js_function(1)]
pub fn buffer_to_string(ctx: CallContext) -> Result<JsString> {
  let buffer = ctx.get::<BufferSlice>(0)?;
  ctx.env.create_string(
    str::from_utf8(&buffer).map_err(|e| Error::new(Status::StringExpected, format!("{}", e)))?,
  )
}

#[js_function(1)]
pub fn copy_buffer(ctx: CallContext) -> Result<BufferSlice> {
  let buffer = ctx.get::<BufferSlice>(0)?;
  BufferSlice::copy_from(ctx.env, buffer)
}

#[contextless_function]
pub fn create_borrowed_buffer_with_noop_finalize(
  env: Env,
) -> ContextlessResult<BufferSlice<'static>> {
  let mut data = vec![1, 2, 3];
  let data_ptr = data.as_mut_ptr();
  let length = data.len();
  let manually_drop = ManuallyDrop::new(data);

  let ret =
    unsafe { BufferSlice::from_external(&env, data_ptr, length, manually_drop, noop_finalize) }?;

  Ok(Some(ret))
}

#[contextless_function]
pub fn create_borrowed_buffer_with_finalize(env: Env) -> ContextlessResult<BufferSlice<'static>> {
  let mut data = vec![1, 2, 3];
  let data_ptr = data.as_mut_ptr();
  let length = data.len();
  let manually_drop = ManuallyDrop::new(data);

  let ret = unsafe {
    BufferSlice::from_external(
      &env,
      data_ptr,
      length,
      manually_drop,
      |_, mut hint: ManuallyDrop<Vec<u8>>| {
        ManuallyDrop::drop(&mut hint);
      },
    )
  }?;

  Ok(Some(ret))
}

#[contextless_function]
pub fn create_empty_borrowed_buffer_with_finalize(
  env: Env,
) -> ContextlessResult<BufferSlice<'static>> {
  let mut data = vec![];
  let data_ptr = data.as_mut_ptr();
  let length = data.len();
  let manually_drop = ManuallyDrop::new(data);

  let ret = unsafe {
    BufferSlice::from_external(
      &env,
      data_ptr,
      length,
      manually_drop,
      |_, mut hint: ManuallyDrop<Vec<u8>>| {
        ManuallyDrop::drop(&mut hint);
      },
    )
  }?;

  Ok(Some(ret))
}

#[contextless_function]
pub fn create_empty_buffer(env: Env) -> ContextlessResult<BufferSlice<'static>> {
  let data = vec![];

  let ret = BufferSlice::from_data(&env, data)?;

  Ok(Some(ret))
}

#[js_function(1)]
fn mutate_buffer(ctx: CallContext) -> Result<()> {
  let buffer = &mut ctx.get::<BufferSlice>(0)?;
  buffer[1] = 42;
  Ok(())
}

static BORROWED_BYTES_RELEASED: AtomicU32 = AtomicU32::new(0);

/// `(asArrayBuffer, oversized)`: the runtime refuses the borrowed bytes, because an exception is
/// pending or because the length is too long for any runtime.
#[js_function(2)]
fn refuse_borrowed_bytes(ctx: CallContext) -> Result<()> {
  let as_array_buffer: bool = ctx.get(0)?;
  let length = if ctx.get(1)? {
    usize::MAX
  } else {
    ctx.env.throw_error("already pending", None)?;
    1
  };
  let data = Box::into_raw(Box::new(7u8));
  let release = |_, data| unsafe {
    drop(Box::from_raw(data));
    BORROWED_BYTES_RELEASED.fetch_add(1, Ordering::Relaxed);
  };
  unsafe {
    if as_array_buffer {
      ctx
        .env
        .create_arraybuffer_with_borrowed_data(data, length, data, release)
        .map(drop)
    } else {
      ctx
        .env
        .create_buffer_with_borrowed_data(data, length, data, release)
        .map(drop)
    }
  }
}

#[js_function]
fn borrowed_bytes_released(ctx: CallContext) -> Result<JsNumber> {
  ctx
    .env
    .create_uint32(BORROWED_BYTES_RELEASED.load(Ordering::Relaxed))
}

/// `(asArrayBuffer, capacity)`: converts an empty `Vec` that has an allocation.
#[js_function(2)]
fn convert_cleared_vec(ctx: CallContext) -> Result<Unknown> {
  let mut data = vec![7; ctx.get::<u32>(1)? as usize];
  data.clear();
  Ok(if ctx.get(0)? {
    ctx.env.create_arraybuffer_with_data(data)?.into_unknown()
  } else {
    ctx.env.create_buffer_with_data(data)?.into_unknown()
  })
}

/// `(asArrayBuffer, length, throwFirst)`: converts `length` bytes of 7, and then writes 42 to the
/// first one through the value. With `throwFirst` an exception is pending, and nothing converts.
#[js_function(3)]
fn convert_vec(ctx: CallContext) -> Result<Unknown> {
  let data = vec![7; ctx.get::<u32>(1)? as usize];
  if ctx.get(2)? {
    ctx.env.throw_error("already pending", None)?;
  }
  Ok(if ctx.get(0)? {
    let mut value = ctx.env.create_arraybuffer_with_data(data)?;
    value[0] = 42;
    value.into_unknown()
  } else {
    let mut value = ctx.env.create_buffer_with_data(data)?;
    value[0] = 42;
    value.into_unknown()
  })
}

pub fn register_js(exports: &mut JsObject) -> Result<()> {
  exports.create_named_method("getBufferLength", get_buffer_length)?;
  exports.create_named_method("bufferToString", buffer_to_string)?;
  exports.create_named_method("copyBuffer", copy_buffer)?;
  exports.create_named_method(
    "createBorrowedBufferWithNoopFinalize",
    create_borrowed_buffer_with_noop_finalize,
  )?;
  exports.create_named_method(
    "createBorrowedBufferWithFinalize",
    create_borrowed_buffer_with_finalize,
  )?;
  exports.create_named_method(
    "createEmptyBorrowedBufferWithFinalize",
    create_empty_borrowed_buffer_with_finalize,
  )?;
  exports.create_named_method("createEmptyBuffer", create_empty_buffer)?;
  exports.create_named_method("mutateBuffer", mutate_buffer)?;
  exports.create_named_method("refuseBorrowedBytes", refuse_borrowed_bytes)?;
  exports.create_named_method("borrowedBytesReleased", borrowed_bytes_released)?;
  exports.create_named_method("convertClearedVec", convert_cleared_vec)?;
  exports.create_named_method("convertVec", convert_vec)?;
  Ok(())
}
