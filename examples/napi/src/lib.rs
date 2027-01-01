#![allow(dead_code)]
#![allow(unreachable_code)]
#![allow(clippy::disallowed_names)]
#![allow(clippy::uninlined_format_args)]
#![allow(clippy::new_without_default)]
#![allow(non_snake_case)]
#![allow(deprecated)]

#[cfg(not(target_family = "wasm"))]
use napi::bindgen_prelude::create_custom_tokio_runtime;
use napi::bindgen_prelude::{JsObjectValue, Object, Result, Symbol};
pub use napi_shared::*;

#[macro_use]
extern crate napi_derive;
#[macro_use]
extern crate serde_derive;

#[cfg(feature = "snmalloc")]
#[global_allocator]
static ALLOC: snmalloc_rs::SnMalloc = snmalloc_rs::SnMalloc;

#[cfg(feature = "mimalloc")]
#[global_allocator]
static ALLOC: mimalloc_safe::MiMalloc = mimalloc_safe::MiMalloc;

#[cfg(not(target_family = "wasm"))]
#[napi_derive::module_init]
fn init() {
  // `current_thread`: a shutdown on the JavaScript thread drops the tasks there, after their
  // promises were handed to JavaScript (`__tests__/deferred-drop.spec.ts`).
  if std::env::var("NAPI_EXAMPLE_TOKIO_CURRENT_THREAD").as_deref() == Ok("1") {
    let rt = tokio::runtime::Builder::new_current_thread()
      .enable_all()
      .build()
      .unwrap();
    create_custom_tokio_runtime(rt);
    return;
  }
  let rt = tokio::runtime::Builder::new_multi_thread()
    .enable_all()
    .on_thread_start(|| {
      let thread = std::thread::current();
      println!("tokio thread started {:?}", thread.name());
    })
    .build()
    .unwrap();
  create_custom_tokio_runtime(rt);
}

#[napi]
/// This is a const
pub const DEFAULT_COST: u32 = 12;

#[napi(skip_typescript)]
pub const TYPE_SKIPPED_CONST: u32 = 12;

#[napi]
pub fn shutdown_runtime() {
  #[cfg(all(target_family = "wasm", tokio_unstable))]
  {
    napi::bindgen_prelude::shutdown_async_runtime();
  }
}

/// Bytes of wasm linear memory currently owned by this instance, `0` on native
/// targets.
///
/// Threadless wasm `Buffer` values are JS-owned copies (see
/// `crates/napi/src/bindgen_runtime/js_values/buffer.rs`), so
/// `getBuffer().buffer.byteLength` no longer mirrors the wasm memory. Fixtures
/// that assert on memory growth read the size through this export instead.
#[napi]
pub fn wasm_memory_size_bytes() -> f64 {
  #[cfg(target_arch = "wasm32")]
  {
    const WASM_PAGE_BYTES: f64 = 65536.0;
    core::arch::wasm32::memory_size(0) as f64 * WASM_PAGE_BYTES
  }
  #[cfg(not(target_arch = "wasm32"))]
  {
    0.0
  }
}

#[napi(module_exports)]
pub fn exports(mut export: Object) -> Result<()> {
  let symbol = Symbol::for_desc("NAPI_RS_SYMBOL");
  export.set_named_property("NAPI_RS_SYMBOL", symbol)?;
  Ok(())
}

mod abandoned_promise;
mod array;
mod r#async;
mod async_arg_refs;
mod async_generator_repro;
mod async_task_settle;
mod bigint;
mod callback;
mod class;
mod class_factory;
mod constructor;
mod date;
mod deferred_drop;
mod define_class_closure;
mod disposable;
mod either;
mod r#enum;
mod env;
mod env_teardown;
mod error;
mod external;
#[cfg(not(target_family = "wasm"))]
mod fetch;
mod fn_return_if_invalid;
mod fn_strict;
mod fn_ts_override;
mod function;
mod future_callback;
mod generator;
mod issue_3427;
mod issue_3583;
mod issue_3600;
mod issue_3602;
mod issue_3608;
mod issue_3655;
mod issue_3748;
mod js_mod;
mod lent_memory;
mod lifetime;
mod map;
mod nested_value;
mod nullable;
mod number;
mod object;
mod promise;
mod property_retention;
mod reference;
mod scope;
mod serde;
mod set;
mod shared;
mod stream;
mod string;
mod symbol;
mod task;
mod threadsafe_function;
mod threadsafe_function_teardown;
mod transparent;
mod r#type;
mod type_tag;
mod typed_array;
mod value_ref_release;
mod wasm;
