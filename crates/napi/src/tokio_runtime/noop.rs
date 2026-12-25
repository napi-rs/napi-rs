use std::future::Future;
#[cfg(feature = "async-runtime")]
use std::{
  pin::Pin,
  task::{Context, Poll},
};

#[cfg(feature = "tokio_rt")]
use tokio::runtime::Runtime;

#[cfg(feature = "async-runtime")]
use super::spi::{retire_rejected_async_runtime, AsyncRuntime};
use crate::{js_values::FinalizeCallback, sys, Error, Result};

/// `noop` builds still need the type so the [`AsyncRuntime`] trait compiles; it is inert.
#[cfg(feature = "async-runtime")]
pub struct AsyncRuntimeTask {
  _private: (),
}

#[cfg(feature = "async-runtime")]
impl Future for AsyncRuntimeTask {
  type Output = ();

  fn poll(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Self::Output> {
    Poll::Ready(())
  }
}

/// `noop` builds cannot install an async runtime backend; the supplied backend is retired
/// (shut down, then dropped) and the error is swallowed to preserve the no-op result.
#[cfg(feature = "async-runtime")]
pub fn register_async_runtime<R: AsyncRuntime>(runtime: R) {
  retire_rejected_async_runtime(Box::new(runtime));
}

/// `noop` builds cannot install an async runtime backend; the supplied backend is retired
/// (shut down, then dropped) and [`crate::Status::InvalidArg`] is reported.
#[cfg(feature = "async-runtime")]
pub fn try_register_async_runtime<R: AsyncRuntime>(runtime: R) -> Result<()> {
  retire_rejected_async_runtime(Box::new(runtime));
  Err(Error::new(
    crate::Status::InvalidArg,
    "The `noop` feature is enabled; no AsyncRuntime backend can be registered",
  ))
}

#[cfg(feature = "tokio_rt")]
pub fn create_custom_tokio_runtime(_: Runtime) {}

#[cfg(feature = "tokio_rt")]
/// Runs a future to completion
/// This is blocking, meaning that it pauses other execution until the future is complete,
/// only use it when it is absolutely necessary, in other places use async functions instead.
pub fn block_on<F: Future>(_: F) -> F::Output {
  unreachable!("noop feature is enabled, block_on is not available")
}

pub fn within_runtime_if_available<F: FnOnce() -> T, T>(f: F) -> T {
  f()
}

#[allow(unused)]
pub fn execute_tokio_future<
  Data: 'static + Send,
  Fut: 'static + Send + Future<Output = std::result::Result<Data, impl Into<Error>>>,
  Resolver: 'static + FnOnce(sys::napi_env, Data) -> Result<sys::napi_value>,
>(
  env: sys::napi_env,
  fut: Fut,
  resolver: Resolver,
) -> Result<sys::napi_value> {
  Ok(std::ptr::null_mut())
}

#[allow(clippy::not_unsafe_ptr_arg_deref)]
pub(super) fn execute_future_impl<
  Data: 'static + Send,
  Fut: 'static + Send + Future<Output = std::result::Result<Data, impl Into<Error>>>,
  Resolver: 'static + FnOnce(sys::napi_env, Data) -> Result<sys::napi_value>,
>(
  _env: sys::napi_env,
  _fut: Fut,
  _resolver: Resolver,
  _finalize_callback: Option<Box<dyn FnOnce(sys::napi_env)>>,
) -> Result<(sys::napi_value, FinalizeCallback)> {
  Ok((std::ptr::null_mut(), FinalizeCallback::default()))
}

#[doc(hidden)]
pub fn execute_tokio_future_with_finalize_callback<
  Data: 'static + Send,
  Fut: 'static + Send + Future<Output = std::result::Result<Data, impl Into<Error>>>,
  Resolver: 'static + FnOnce(sys::napi_env, Data) -> Result<sys::napi_value>,
>(
  _env: sys::napi_env,
  _fut: Fut,
  _resolver: Resolver,
  _finalize_callback: Option<Box<dyn FnOnce(sys::napi_env)>>,
) -> Result<sys::napi_value> {
  Ok(std::ptr::null_mut())
}
