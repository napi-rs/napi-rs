use std::{sync::Arc, thread, time::Duration};

use napi::{
  bindgen_prelude::*,
  check_status, sys,
  threadsafe_function::{ThreadsafeFunction, ThreadsafeFunctionCallMode, UnknownReturnValue},
  UnknownRef,
};

use crate::class::Animal;

#[napi]
pub fn call_threadsafe_function(
  tsfn: Arc<ThreadsafeFunction<u32, UnknownReturnValue>>,
) -> Result<()> {
  for n in 0..100 {
    let tsfn = tsfn.clone();
    thread::spawn(move || {
      tsfn.call(Ok(n), ThreadsafeFunctionCallMode::NonBlocking);
    });
  }
  Ok(())
}

#[napi]
pub fn call_long_threadsafe_function(
  tsfn: ThreadsafeFunction<u32, UnknownReturnValue>,
) -> Result<()> {
  thread::spawn(move || {
    for n in 0..10 {
      thread::sleep(Duration::from_millis(100));
      tsfn.call(Ok(n), ThreadsafeFunctionCallMode::NonBlocking);
    }
  });
  Ok(())
}

#[napi]
pub fn threadsafe_function_throw_error(
  cb: ThreadsafeFunction<bool, UnknownReturnValue>,
) -> Result<()> {
  thread::spawn(move || {
    cb.call(
      Err(Error::new(
        Status::GenericFailure,
        "ThrowFromNative".to_owned(),
      )),
      ThreadsafeFunctionCallMode::Blocking,
    );
  });
  Ok(())
}

pub struct ErrorStatus(String);
impl AsRef<str> for ErrorStatus {
  fn as_ref(&self) -> &str {
    &self.0
  }
}

impl From<Status> for ErrorStatus {
  fn from(value: Status) -> Self {
    ErrorStatus(value.to_string())
  }
}

#[napi]
pub fn threadsafe_function_throw_error_with_status(
  cb: ThreadsafeFunction<bool, UnknownReturnValue, bool, ErrorStatus>,
) -> Result<()> {
  thread::spawn(move || {
    cb.call(
      Err(Error::new(
        ErrorStatus("CustomErrorStatus".to_string()),
        "ThrowFromNative".to_owned(),
      )),
      ThreadsafeFunctionCallMode::Blocking,
    );
  });
  Ok(())
}

#[napi]
pub fn threadsafe_function_build_throw_error_with_status(cb: Function<'static>) -> Result<()> {
  let tsfn = cb
    .build_threadsafe_function()
    .error_status::<ErrorStatus>()
    .callee_handled::<true>()
    .build()?;
  thread::spawn(move || {
    tsfn.call(
      Err(Error::new(
        ErrorStatus("CustomErrorStatus".to_string()),
        "ThrowFromNative".to_owned(),
      )),
      ThreadsafeFunctionCallMode::Blocking,
    );
  });
  Ok(())
}

#[napi]
pub fn threadsafe_function_fatal_mode(
  cb: ThreadsafeFunction<bool, UnknownReturnValue, bool, Status, false>,
) -> Result<()> {
  thread::spawn(move || {
    cb.call(true, ThreadsafeFunctionCallMode::Blocking);
  });
  Ok(())
}

#[napi]
pub fn threadsafe_function_fatal_mode_error(
  cb: ThreadsafeFunction<bool, String, bool, Status, false>,
) -> Result<()> {
  thread::spawn(move || {
    cb.call_with_return_value(true, ThreadsafeFunctionCallMode::Blocking, |ret, _| {
      ret.map(|_| ())
    });
  });
  Ok(())
}

#[napi]
fn threadsafe_function_closure_capture(
  env: Env,
  default_value: ClassInstance<Animal>,
  func: Function<Reference<Animal>, ()>,
) -> napi::Result<()> {
  let str = "test";
  let default_value_reference: Reference<Animal> =
    unsafe { Reference::from_napi_value(env.raw(), default_value.value)? };
  let tsfn = func
    .build_threadsafe_function::<()>()
    .build_callback(move |ctx| {
      println!("Captured in ThreadsafeFunction {}", str); // str is NULL at this point
      default_value_reference.clone(ctx.env)
    })?;

  tsfn.call((), ThreadsafeFunctionCallMode::NonBlocking);

  Ok(())
}

#[napi]
pub fn tsfn_call_with_callback(tsfn: ThreadsafeFunction<(), String>) -> napi::Result<()> {
  tsfn.call_with_return_value(
    Ok(()),
    ThreadsafeFunctionCallMode::NonBlocking,
    |value: Result<String>, _| {
      let value = value.expect("Failed to retrieve value from JS");
      println!("{}", value);
      assert_eq!(value, "ReturnFromJavaScriptRawCallback".to_owned());
      Ok(())
    },
  );
  Ok(())
}

#[napi(ts_return_type = "Promise<void>")]
pub fn tsfn_async_call<'env>(
  env: &'env Env,
  func: Function<FnArgs<(u32, u32, u32)>, String>,
) -> napi::Result<PromiseRaw<'env, ()>> {
  let tsfn = func.build_threadsafe_function().build()?;

  env.spawn_future(async move {
    let msg = tsfn.call_async((0, 1, 2).into()).await?;
    assert_eq!(msg, "ReturnFromJavaScriptRawCallback".to_owned());
    Ok(())
  })
}

/// How many times this addon has asked napi-rs to pin its image against being
/// unloaded while a foreign thread can still reach it. Creating a
/// `ThreadsafeFunction` must bump this, because the resulting handle's own
/// destructor runs on whichever thread drops it last, possibly after the
/// environment that created it is gone. Always 0 on wasm, which has no loader
/// to pin.
#[napi]
pub fn module_retention_requests() -> u32 {
  #[cfg(not(target_family = "wasm"))]
  {
    napi::bindgen_prelude::module_retention_requests() as u32
  }
  #[cfg(target_family = "wasm")]
  {
    0
  }
}

#[napi]
pub fn accept_threadsafe_function(func: ThreadsafeFunction<u32>) {
  thread::spawn(move || {
    func.call(Ok(1), ThreadsafeFunctionCallMode::NonBlocking);
  });
}

#[napi]
pub fn accept_threadsafe_function_fatal(func: ThreadsafeFunction<u32, (), u32, Status, false>) {
  thread::spawn(move || {
    func.call(1, ThreadsafeFunctionCallMode::NonBlocking);
  });
}

#[napi]
pub fn accept_threadsafe_function_tuple_args(
  func: ThreadsafeFunction<FnArgs<(u32, bool, String)>>,
) {
  thread::spawn(move || {
    func.call(
      Ok((1, false, "NAPI-RS".into()).into()),
      ThreadsafeFunctionCallMode::NonBlocking,
    );
  });
}

#[napi]
pub fn accept_threadsafe_function_tuple_no_fn_args(func: ThreadsafeFunction<(u32, bool, String)>) {
  thread::spawn(move || {
    func.call(
      Ok((1, false, "NAPI-RS".into())),
      ThreadsafeFunctionCallMode::NonBlocking,
    );
  });
}

#[napi]
pub async fn tsfn_return_promise(func: ThreadsafeFunction<u32, Promise<u32>>) -> Result<u32> {
  let val = func.call_async(Ok(1)).await?.await?;
  Ok(val + 2)
}

#[napi]
pub async fn tsfn_return_promise_timeout(
  func: ThreadsafeFunction<u32, Promise<u32>>,
) -> Result<u32> {
  use tokio::time::{self, Duration};
  let promise = func.call_async(Ok(1)).await?;
  let sleep = time::sleep(Duration::from_nanos(1));
  tokio::select! {
    _ = sleep => {
      Err(Error::new(Status::GenericFailure, "Timeout".to_owned()))
    }
    value = promise => {
      Ok(value? + 2)
    }
  }
}

#[napi]
pub fn call_async_with_unknown_return_value<'env>(
  env: &'env Env,
  tsfn: ThreadsafeFunction<u32, UnknownRef>,
) -> Result<PromiseRaw<'env, u32>> {
  env.spawn_future_with_callback(
    async move {
      let return_value = tsfn.call_async(Ok(42)).await?;
      Ok(return_value)
    },
    |env, value| {
      let return_value = value.get_value(env)?;
      let return_value = match return_value.get_type()? {
        ValueType::Object => Ok(110),
        _ => Ok(100),
      };
      value.unref(env)?;
      return_value
    },
  )
}

#[napi]
pub async fn tsfn_throw_from_js(tsfn: ThreadsafeFunction<u32, Promise<u32>>) -> napi::Result<u32> {
  tsfn.call_async(Ok(42)).await?.await
}

#[napi]
pub async fn tsfn_throw_from_js_catch(
  tsfn: ThreadsafeFunction<FnArgs<(String,)>, (), FnArgs<(String,)>, Status, false>,
) -> napi::Result<()> {
  tsfn.call_async_catch(("foo".to_string(),).into()).await
}

#[napi]
pub async fn tsfn_throw_from_js_catch_handled(
  tsfn: ThreadsafeFunction<FnArgs<(String,)>, ()>,
) -> napi::Result<()> {
  tsfn.call_async_catch(Ok(("foo".to_string(),).into())).await
}

#[napi]
pub async fn tsfn_throw_from_js_catch_recover(
  tsfn: ThreadsafeFunction<FnArgs<(String,)>, (), FnArgs<(String,)>, Status, false>,
) -> napi::Result<()> {
  match tsfn.call_async_catch(("trigger".to_string(),).into()).await {
    Ok(_) => Err(Error::new(
      Status::GenericFailure,
      "expected JS callback to throw, but it returned successfully".to_owned(),
    )),
    Err(err) => {
      // err.status should be PendingException because the source was a JS throw.
      if err.status != Status::PendingException {
        return Err(Error::new(
          Status::GenericFailure,
          format!("expected PendingException, got {:?}", err.status),
        ));
      }
      // Propagate the Err. Because err.maybe_raw holds a napi_ref to the
      // original JS exception object, `ToNapiValue for Error` recovers that
      // exact object on the way back to JS — so the JS test will see the
      // original error instance with all custom properties (e.g. `code`).
      Err(err)
    }
  }
}

#[napi]
pub async fn tsfn_throw_from_js_catch_drop_in_thread(
  tsfn: ThreadsafeFunction<FnArgs<(String,)>, (), FnArgs<(String,)>, Status, false>,
) -> napi::Result<String> {
  match tsfn.call_async_catch(("foo".to_string(),).into()).await {
    Ok(()) => Err(Error::new(
      Status::GenericFailure,
      "expected JS callback to throw, but it returned successfully".to_owned(),
    )),
    Err(err) => {
      let reason = err.reason.clone();
      // Drop the error on a different thread, like error values that are sent
      // across threads in real applications. On wasm targets this used to crash
      // the wasi worker with `Cannot read properties of undefined (reading
      // 'checkGCAccess')` because the error held a `napi_ref` created on the JS
      // thread. See https://github.com/rolldown/rolldown/issues/10075
      thread::spawn(move || drop(err))
        .join()
        .map_err(|_| Error::new(Status::GenericFailure, "drop thread panicked".to_owned()))?;
      Ok(reason)
    }
  }
}

#[napi]
pub async fn tsfn_throw_from_js_callback_contains_tsfn(
  tsfn: ThreadsafeFunction<u32, Promise<u32>>,
) {
  std::thread::spawn(move || {
    if let Err(e) = napi::bindgen_prelude::block_on(async move {
      tsfn.call_async(Ok(42)).await?.await?;
      Ok::<(), Error>(())
    }) {
      println!("Error in tsfn spawned thread: {}", e);
    }
  });
}

#[napi]
pub fn spawn_thread_in_thread(tsfn: ThreadsafeFunction<u32, u32>) {
  std::thread::spawn(move || {
    std::thread::spawn(move || {
      tsfn.call(Ok(42), ThreadsafeFunctionCallMode::NonBlocking);
    });
  });
}

#[napi(object, object_to_js = false)]
pub struct Pet {
  pub name: String,
  pub kind: u32,
  pub either_tsfn: Either<String, ThreadsafeFunction<i32, i32>>,
}

#[napi]
pub fn tsfn_in_either(pet: Pet) {
  if let Either::B(tsfn) = pet.either_tsfn {
    thread::spawn(move || {
      tsfn.call(Ok(42), ThreadsafeFunctionCallMode::NonBlocking);
    });
  }
}

#[napi]
pub async fn tsfn_weak(
  tsfn: ThreadsafeFunction<(), (), (), Status, false, true>,
) -> napi::Result<()> {
  tsfn.call_async(()).await
}

/// JSON with `depth` arrays in each other. More than 128 levels don't convert to JavaScript.
fn nested_json(depth: u32) -> serde_json::Value {
  (1..depth).fold(serde_json::Value::Array(vec![]), |inner, _| {
    serde_json::Value::Array(vec![inner])
  })
}

#[napi]
pub async fn tsfn_catch_nested_json(
  tsfn: ThreadsafeFunction<serde_json::Value, u32, serde_json::Value, Status, false>,
  depth: u32,
) -> napi::Result<u32> {
  tsfn.call_async_catch(nested_json(depth)).await
}

#[napi]
pub async fn tsfn_catch_nested_json_handled(
  tsfn: ThreadsafeFunction<serde_json::Value, u32>,
  depth: u32,
) -> napi::Result<u32> {
  tsfn.call_async_catch(Ok(nested_json(depth))).await
}

/// Not `call_async_catch`: an argument that doesn't convert ends the process.
#[napi]
pub async fn tsfn_call_async_nested_json(
  tsfn: ThreadsafeFunction<serde_json::Value, u32, serde_json::Value, Status, false>,
  depth: u32,
) -> napi::Result<u32> {
  tsfn.call_async(nested_json(depth)).await
}

/// Nobody waits for the call: an argument that doesn't convert ends the process.
#[napi]
pub fn tsfn_call_nested_json(
  tsfn: ThreadsafeFunction<serde_json::Value, u32, serde_json::Value, Status, false>,
  depth: u32,
) {
  tsfn.call(nested_json(depth), ThreadsafeFunctionCallMode::NonBlocking);
}

/// The callback of `call_with_return_value` keeps the error it gets.
#[napi]
pub async fn tsfn_return_value_of_nested_json(
  tsfn: ThreadsafeFunction<serde_json::Value, u32, serde_json::Value, Status, false>,
  depth: u32,
) -> napi::Result<u32> {
  let (sender, receiver) = futures::channel::oneshot::channel();
  tsfn.call_with_return_value(
    nested_json(depth),
    ThreadsafeFunctionCallMode::NonBlocking,
    move |returned, _| {
      let _ = sender.send(returned);
      Ok(())
    },
  );
  receiver
    .await
    .map_err(|_| Error::from_reason("The callback was dropped"))?
}

/// The callback of `call_with_return_value` fails with an exception that it leaves pending.
#[napi]
pub async fn tsfn_return_value_of_nested_json_handled(
  tsfn: ThreadsafeFunction<serde_json::Value, u32>,
  depth: u32,
) -> napi::Result<String> {
  let (sender, receiver) = futures::channel::oneshot::channel();
  tsfn.call_with_return_value(
    Ok(nested_json(depth)),
    ThreadsafeFunctionCallMode::NonBlocking,
    move |returned, env| {
      let _ = sender.send(match returned {
        Ok(value) => value.to_string(),
        Err(error) => error.reason.to_string(),
      });
      env.run_script::<_, ()>("throw new Error('thrown by the Rust callback')")
    },
  );
  receiver
    .await
    .map_err(|_| Error::from_reason("The callback was dropped"))
}

/// Converting it throws a JavaScript exception.
pub struct ThrowsOnConversion;

impl TypeName for ThrowsOnConversion {
  fn type_name() -> &'static str {
    "ThrowsOnConversion"
  }

  fn value_type() -> ValueType {
    ValueType::Object
  }
}

impl ToNapiValue for ThrowsOnConversion {
  unsafe fn to_napi_value(env: sys::napi_env, _: Self) -> napi::Result<sys::napi_value> {
    let message = c"thrown by the conversion";
    check_status!(unsafe { sys::napi_throw_range_error(env, std::ptr::null(), message.as_ptr()) })?;
    Err(Error::new(
      Status::PendingException,
      "The conversion threw".to_owned(),
    ))
  }
}

#[napi(ts_args_type = "tsfn: (arg: never) => number")]
pub async fn tsfn_catch_throwing_conversion(
  tsfn: ThreadsafeFunction<
    FnArgs<(ThrowsOnConversion,)>,
    u32,
    FnArgs<(ThrowsOnConversion,)>,
    Status,
    false,
  >,
) -> napi::Result<u32> {
  tsfn.call_async_catch((ThrowsOnConversion,).into()).await
}

#[napi(ts_args_type = "tsfn: (err: Error | null, arg: never) => number")]
pub async fn tsfn_catch_throwing_conversion_handled(
  tsfn: ThreadsafeFunction<FnArgs<(ThrowsOnConversion,)>, u32>,
) -> napi::Result<u32> {
  tsfn
    .call_async_catch(Ok((ThrowsOnConversion,).into()))
    .await
}

/// The closure that makes the arguments fails.
#[napi(ts_return_type = "Promise<number>")]
pub fn tsfn_catch_failing_callback<'env>(
  env: &'env Env,
  func: Function<u32, u32>,
) -> napi::Result<PromiseRaw<'env, u32>> {
  let tsfn = func
    .build_threadsafe_function::<u32>()
    .build_callback(|_| -> napi::Result<u32> {
      Err(Error::new(
        Status::InvalidArg,
        "no arguments today".to_owned(),
      ))
    })?;
  env.spawn_future(async move { tsfn.call_async_catch(1).await })
}
