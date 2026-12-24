mod async_block;
#[cfg(all(feature = "tokio_rt", not(feature = "noop")))]
mod built_in_tokio;
#[cfg(all(
  feature = "tokio_rt",
  not(feature = "noop"),
  napi_emscripten_hosted_tokio
))]
mod emscripten_hosted_tokio;
#[cfg(not(feature = "noop"))]
mod erased_future;
#[cfg(not(feature = "noop"))]
mod execute;
#[cfg(not(feature = "noop"))]
mod lifecycle;
#[cfg(feature = "noop")]
mod noop;
#[cfg(all(feature = "async-runtime", not(feature = "noop")))]
mod registry;
#[cfg(all(feature = "async-runtime", not(feature = "noop")))]
mod runtime_task;
#[cfg(feature = "async-runtime")]
mod spi;
#[cfg(all(not(feature = "noop"), not(target_family = "wasm")))]
mod task_slot;
#[cfg(all(target_family = "wasm", not(feature = "noop")))]
mod wasm_disposal;

pub use async_block::{AsyncBlock, AsyncBlockBuilder};
#[cfg(all(feature = "tokio_rt", not(feature = "noop")))]
pub use built_in_tokio::{
  block_on, create_custom_tokio_runtime, spawn, spawn_blocking, within_runtime_if_available,
};
#[cfg(all(
  feature = "tokio_rt",
  not(feature = "noop"),
  napi_emscripten_hosted_tokio
))]
#[doc(hidden)]
pub use emscripten_hosted_tokio::EmscriptenEventLoop;
#[cfg(not(feature = "noop"))]
use execute::execute_future_impl;
#[cfg(not(feature = "noop"))]
pub use execute::{execute_tokio_future, execute_tokio_future_with_finalize_callback};
#[cfg(all(target_family = "wasm", not(feature = "noop")))]
pub(crate) use lifecycle::{
  async_runtime_work_pending, begin_shutdown_async_runtime, finish_shutdown_async_runtime,
};
#[cfg(not(feature = "noop"))]
pub use lifecycle::{shutdown_async_runtime, start_async_runtime};
#[cfg(feature = "noop")]
use noop::execute_future_impl;
#[cfg(all(feature = "tokio_rt", feature = "noop"))]
pub use noop::{block_on, create_custom_tokio_runtime};
#[cfg(feature = "noop")]
pub use noop::{
  execute_tokio_future, execute_tokio_future_with_finalize_callback, within_runtime_if_available,
};
#[cfg(all(feature = "async-runtime", feature = "noop"))]
pub use noop::{register_async_runtime, try_register_async_runtime, AsyncRuntimeTask};
#[cfg(all(
  feature = "async-runtime",
  not(feature = "tokio_rt"),
  not(feature = "noop")
))]
pub use registry::within_runtime_if_available;
#[cfg(all(feature = "async-runtime", not(feature = "noop")))]
pub use registry::{register_async_runtime, try_register_async_runtime};
#[cfg(all(feature = "async-runtime", not(feature = "noop")))]
pub use runtime_task::AsyncRuntimeTask;
#[cfg(feature = "async-runtime")]
pub use spi::{AsyncRuntime, AsyncRuntimeGuard, AsyncRuntimeRejection};
#[cfg(all(
  target_family = "wasm",
  feature = "async-runtime",
  not(feature = "noop")
))]
pub(crate) use wasm_disposal::{
  discard_wasm_cancel_mailbox, drain_wasm_cancel_mailbox, open_wasm_cancel_mailbox,
};
#[cfg(all(target_family = "wasm", not(feature = "noop")))]
pub(crate) use wasm_disposal::{latch_wasm_env_disposal, release_wasm_env_disposal_latch};
