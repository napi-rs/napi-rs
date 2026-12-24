use std::{future::Future, marker::PhantomData};

use super::execute_future_impl;
use crate::{bindgen_runtime::ToNapiValue, js_values::FinalizeCallback, sys, Env, Result};

pub struct AsyncBlockBuilder<
  V: Send + 'static,
  F: Future<Output = Result<V>> + Send + 'static,
  Dispose: FnOnce(Env) -> Result<()> + 'static = fn(Env) -> Result<()>,
> {
  inner: F,
  dispose: Option<Dispose>,
}

impl<V: ToNapiValue + Send + 'static, F: Future<Output = Result<V>> + Send + 'static>
  AsyncBlockBuilder<V, F>
{
  /// Create a new `AsyncBlockBuilder` with the given future, without dispose
  pub fn new(inner: F) -> Self {
    Self {
      inner,
      dispose: None,
    }
  }
}

impl<
    V: ToNapiValue + Send + 'static,
    F: Future<Output = Result<V>> + Send + 'static,
    Dispose: FnOnce(Env) -> Result<()> + 'static,
  > AsyncBlockBuilder<V, F, Dispose>
{
  pub fn with(inner: F) -> Self {
    Self {
      inner,
      dispose: None,
    }
  }

  pub fn with_dispose(mut self, dispose: Dispose) -> Self {
    self.dispose = Some(dispose);
    self
  }

  /// Spawns the future. On native targets the promise of the returned [`AsyncBlock`] is rejected
  /// with `Error("task was cancelled before completion")` (`code` `GenericFailure`) when the task
  /// is dropped before it completed, for example by a runtime shutdown. Return the `AsyncBlock`
  /// to JavaScript: one dropped in Rust leaves a promise with no handler, so that rejection is
  /// an unhandled rejection.
  pub fn build(self, env: &Env) -> Result<AsyncBlock<V>> {
    let (promise, finalize_callback) = execute_future_impl(
      env.0,
      self.inner,
      |env, v| unsafe {
        if let Some(dispose) = self.dispose {
          let env = Env::from_raw(env);
          dispose(env)?;
        }
        V::to_napi_value(env, v)
      },
      None,
    )?;
    Ok(AsyncBlock {
      inner: promise,
      finalize_callback,
      _phantom: PhantomData,
    })
  }
}

impl<V: Send + 'static, F: Future<Output = Result<V>> + Send + 'static> AsyncBlockBuilder<V, F> {
  /// Create a new `AsyncBlockBuilder` with the given future, without dispose
  pub fn build_with_map<T: ToNapiValue, Map: FnOnce(Env, V) -> Result<T> + 'static>(
    env: &Env,
    inner: F,
    map: Map,
  ) -> Result<AsyncBlock<T>> {
    let (promise, finalize_callback) = execute_future_impl(
      env.0,
      inner,
      |env, v| unsafe {
        let v = map(Env::from_raw(env), v)?;
        T::to_napi_value(env, v)
      },
      None,
    )?;
    Ok(AsyncBlock {
      inner: promise,
      finalize_callback,
      _phantom: PhantomData,
    })
  }
}

pub struct AsyncBlock<T: ToNapiValue + 'static> {
  inner: sys::napi_value,
  /// Settle-time callback slot shared with this block's `JsDeferred`. The borrow scope
  /// generated glue deferred for `&T`/`&self` arguments is leased here — while the
  /// returned value is converted — so futures spawned earlier in the callback body can
  /// never claim it. The deferred settles after conversion, on the owner thread, and
  /// releases the lease there; the scope's guards and roots go out with the last lease.
  finalize_callback: FinalizeCallback,
  _phantom: PhantomData<T>,
}

impl<T: ToNapiValue + 'static> ToNapiValue for AsyncBlock<T> {
  unsafe fn to_napi_value(_: napi_sys::napi_env, val: Self) -> Result<napi_sys::napi_value> {
    if let Some(lease) = crate::bindgen_runtime::claim_deferred_native_borrow_lease()? {
      // The bare lease (not a `release`d scope) travels in the settle slot: if the
      // deferred never settles — env teardown aborts the threadsafe function, or the
      // queued settle drains with a null env — the closure is dropped uninvoked,
      // possibly on a foreign thread, and the lease's `Drop` delegates the roots
      // through the env's custom-GC threadsafe function rather than calling napi.
      *val.finalize_callback.write().expect("RwLock Poison") =
        Some(Box::new(move |env| lease.release(env)));
    }
    Ok(val.inner)
  }
}
