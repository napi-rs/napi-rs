use std::thread;

use napi::{bindgen_prelude::Object, CallContext, Env, Error, Result, Status};

#[js_function(1)]
pub fn test_deferred(ctx: CallContext) -> Result<Object> {
  let reject: bool = ctx.get(0)?;
  let (deferred, promise) = ctx.env.create_deferred()?;

  thread::spawn(move || {
    thread::sleep(std::time::Duration::from_millis(10));
    if reject {
      deferred.reject(Error::from_reason("Fail"));
    } else {
      deferred.resolve(|_| Ok(15));
    }
  });

  Ok(promise)
}

/// Rejects with a message of the given length. napi cannot build the rejection when that is longer
/// than a JavaScript string can be.
#[js_function(1)]
pub fn test_deferred_long_message(ctx: CallContext) -> Result<Object> {
  let length: u32 = ctx.get(0)?;
  let (deferred, promise) = ctx.env.create_deferred::<u32, fn(Env) -> Result<u32>>()?;
  let mut error = Error::from_status(Status::GenericFailure);
  // Zeroed memory that is only read takes no RAM. `Error::new` would copy it.
  error.reason = String::from_utf8(vec![0; length as usize]).expect("NUL is valid UTF-8");
  deferred.reject(error);
  Ok(promise)
}

/// Rejects with an error that has a cause.
#[js_function]
pub fn test_deferred_with_cause(ctx: CallContext) -> Result<Object> {
  let (deferred, promise) = ctx.env.create_deferred::<u32, fn(Env) -> Result<u32>>()?;
  let mut error = Error::from_reason("Fail");
  error.set_cause(Error::from_reason("Cause"));
  deferred.reject(error);
  Ok(promise)
}
