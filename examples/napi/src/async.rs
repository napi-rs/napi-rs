#[cfg(not(target_family = "wasm"))]
use futures::prelude::*;
use napi::bindgen_prelude::*;
#[cfg(not(target_family = "wasm"))]
use napi::tokio::fs;

#[napi]
async fn read_file_async(path: String) -> Result<Buffer> {
  #[cfg(not(target_family = "wasm"))]
  {
    fs::read(path)
      .map(|r| match r {
        Ok(content) => Ok(content.into()),
        Err(e) => Err(Error::new(
          Status::GenericFailure,
          format!("failed to read file, {}", e),
        )),
      })
      .await
  }
  #[cfg(target_family = "wasm")]
  {
    let conetent = std::fs::read(path)?;
    Ok(conetent.into())
  }
}

#[napi]
async fn async_multi_two(arg: u32) -> Result<u32> {
  tokio::task::spawn(async move { Ok(arg * 2) })
    .await
    .unwrap()
}

#[napi]
async fn panic_in_async() {
  panic!("panic in async function");
}

#[napi]
async fn panic_in_async_with_formatted_message(value: u32) {
  panic!("panic in async function: {value}");
}

#[napi(async_runtime)]
pub fn within_async_runtime_if_available() {
  tokio::spawn(async {
    println!("within_runtime_if_available");
  });
}

#[napi(constructor)]
pub struct AsyncThrowClass {}

#[napi]
impl AsyncThrowClass {
  #[napi]
  pub async fn async_throw_error(&self) -> Result<()> {
    Err(Error::new(Status::GenericFailure, "Throw async error"))
  }
}

/// Calls `callback` inside `EmscriptenEventLoop::enter` on a new loop, so the
/// `async fn`s it calls run on that loop. `async_runtime` enters the current
/// loop's context first, and the inner `enter` must still win. Needs the hosted
/// Tokio event loop on wasm32-unknown-emscripten.
#[napi(
  async_runtime,
  ts_generic_types = "T",
  ts_args_type = "callback: () => T",
  ts_return_type = "T"
)]
pub fn call_in_new_event_loop<'env>(
  callback: Function<'env, (), Unknown<'env>>,
) -> Result<Unknown<'env>> {
  #[cfg(all(
    target_os = "emscripten",
    tokio_unstable,
    napi_unstable_emscripten_tokio
  ))]
  {
    EmscriptenEventLoop::new().enter(|| callback.call(()))
  }
  #[cfg(not(all(
    target_os = "emscripten",
    tokio_unstable,
    napi_unstable_emscripten_tokio
  )))]
  {
    let _ = callback;
    Err(Error::from_reason("needs the hosted Tokio event loop"))
  }
}

/// Sleeps, then returns the id of the Tokio runtime that runs this `async fn`.
/// After the sleep, a task started with `napi::spawn` must run on the same
/// loop. Needs the hosted Tokio event loop on wasm32-unknown-emscripten.
#[napi]
pub async fn event_loop_id_after_sleep(ms: u32) -> Result<String> {
  #[cfg(all(
    target_os = "emscripten",
    tokio_unstable,
    napi_unstable_emscripten_tokio
  ))]
  {
    use std::sync::{Arc, Mutex};
    use tokio::runtime::Handle;

    let id = Handle::current().id();
    tokio::time::sleep(std::time::Duration::from_millis(ms.into())).await;
    let spawned_on = Arc::new(Mutex::new(None));
    let slot = spawned_on.clone();
    napi::bindgen_prelude::spawn(async move {
      *slot.lock().unwrap() = Some(Handle::current().id());
    })
    .await
    .map_err(|err| Error::from_reason(err.to_string()))?;
    let spawned_on = spawned_on.lock().unwrap().take();
    if spawned_on != Some(id) {
      return Err(Error::from_reason(format!(
        "napi::spawn ran on {spawned_on:?}, not on {id}"
      )));
    }
    Ok(id.to_string())
  }
  #[cfg(not(all(
    target_os = "emscripten",
    tokio_unstable,
    napi_unstable_emscripten_tokio
  )))]
  {
    let _ = ms;
    Err(Error::from_reason("needs the hosted Tokio event loop"))
  }
}

/// Shuts the hosted Tokio runtime down from inside its own task, then starts
/// work on the next ambient loop while that tick is still running. Needs the
/// hosted Tokio event loop on wasm32-unknown-emscripten.
#[napi]
pub async fn shutdown_runtime_in_task() -> Result<()> {
  #[cfg(all(
    target_os = "emscripten",
    tokio_unstable,
    napi_unstable_emscripten_tokio
  ))]
  {
    napi::bindgen_prelude::shutdown_async_runtime();
    drop(napi::bindgen_prelude::spawn(async {}));
    Ok(())
  }
  #[cfg(not(all(
    target_os = "emscripten",
    tokio_unstable,
    napi_unstable_emscripten_tokio
  )))]
  Err(Error::from_reason("needs the hosted Tokio event loop"))
}
