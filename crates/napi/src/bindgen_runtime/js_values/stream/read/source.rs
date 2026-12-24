use std::{
  ffi::c_void,
  marker::PhantomData,
  pin::Pin,
  ptr,
  sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
  },
};

use futures_core::Stream;
use tokio::sync::Mutex;
use tokio_stream::StreamExt;

use super::ReadableStream;
use crate::{
  bindgen_prelude::{
    BufferSlice, FromNapiValue, Function, JsObjectValue, Object, ToNapiValue, Unknown,
    NAPI_AUTO_LENGTH,
  },
  check_status, sys, Env, Error, JsError, Result, Status, ValueType,
};

impl<T: ToNapiValue + Send + 'static> ReadableStream<'_, T> {
  pub fn new<S: Stream<Item = Result<T>> + Unpin + Send + 'static>(
    env: &Env,
    inner: S,
  ) -> Result<Self> {
    let global = env.get_global()?;
    let constructor = global.get_named_property_unchecked::<Unknown>("ReadableStream")?;
    check_class_exists(&constructor)?;
    Ok(Self {
      value: construct_stream(
        env,
        constructor.0.value,
        inner,
        pull_callback::<T, S>,
        false,
      )?,
      env: env.0,
      _marker: PhantomData,
    })
  }

  /// Creates a new `ReadableStream` with the given `stream` and `ReadableStream` class.
  ///
  /// This is useful if the runtime only supports Node-API 4 but doesn't support the WebStream API.
  ///
  /// Node-API 4 was initially introduced in `v10.16.0` and WebStream was introduced in `v16.5.0`.
  pub fn with_readable_stream_class<S: Stream<Item = Result<T>> + Unpin + Send + 'static>(
    env: &Env,
    readable_stream_class: &Unknown,
    inner: S,
  ) -> Result<Self> {
    check_class_exists(readable_stream_class)?;
    Ok(Self {
      value: construct_stream(
        env,
        readable_stream_class.0.value,
        inner,
        pull_callback::<T, S>,
        false,
      )?,
      env: env.0,
      _marker: PhantomData,
    })
  }
}

impl<'env> ReadableStream<'env, BufferSlice<'env>> {
  /// Creates a new `ReadableStream` with the given `stream` that emits bytes.
  pub fn create_with_stream_bytes<
    B: Into<Vec<u8>>,
    S: Stream<Item = Result<B>> + Unpin + Send + 'static,
  >(
    env: &Env,
    inner: S,
  ) -> Result<Self> {
    let global = env.get_global()?;
    let constructor = global.get_named_property_unchecked::<Function>("ReadableStream")?;
    Ok(Self {
      value: construct_stream(
        env,
        constructor.value,
        inner,
        pull_callback_bytes::<B, S>,
        true,
      )?,
      env: env.0,
      _marker: PhantomData,
    })
  }

  /// create a new `ReadableStream` with the given `stream` that emits bytes and `ReadableStream` class.
  pub fn with_stream_bytes_and_readable_stream_class<
    B: Into<Vec<u8>>,
    S: Stream<Item = Result<B>> + Unpin + Send + 'static,
  >(
    env: &Env,
    readable_stream_class: &Unknown,
    inner: S,
  ) -> Result<Self> {
    check_class_exists(readable_stream_class)?;
    Ok(Self {
      value: construct_stream(
        env,
        readable_stream_class.0.value,
        inner,
        pull_callback_bytes::<B, S>,
        true,
      )?,
      env: env.0,
      _marker: PhantomData,
    })
  }
}

fn check_class_exists(readable_stream_class: &Unknown) -> Result<()> {
  if readable_stream_class.get_type()? == ValueType::Undefined {
    return Err(Error::new(
      Status::GenericFailure,
      "ReadableStream is not supported in this Node.js version",
    ));
  }
  Ok(())
}

/// Creates `new constructor(underlyingSource)` with an underlying source that reads `inner`.
///
/// `pull` must be `pull_callback` or `pull_callback_bytes`, instantiated for `S`.
fn construct_stream<S>(
  env: &Env,
  constructor: sys::napi_value,
  inner: S,
  pull: crate::Callback,
  is_bytes: bool,
) -> Result<sys::napi_value> {
  // Create shared state for the stream
  let state = StreamState::new(inner);
  let state_ptr = Arc::into_raw(state) as *mut c_void;

  let mut underlying_source = Object::new(env)?;

  // Create pull callback
  let mut pull_fn = ptr::null_mut();
  check_status!(
    unsafe {
      sys::napi_create_function(
        env.raw(),
        c"pull".as_ptr().cast(),
        NAPI_AUTO_LENGTH,
        Some(pull),
        state_ptr,
        &mut pull_fn,
      )
    },
    "Failed to create pull function"
  )?;
  underlying_source.set_named_property("pull", pull_fn)?;

  // Create cancel callback for cleanup
  let mut cancel_fn = ptr::null_mut();
  check_status!(
    unsafe {
      sys::napi_create_function(
        env.raw(),
        c"cancel".as_ptr().cast(),
        NAPI_AUTO_LENGTH,
        Some(cancel_callback::<S>),
        state_ptr,
        &mut cancel_fn,
      )
    },
    "Failed to create cancel function"
  )?;
  underlying_source.set_named_property("cancel", cancel_fn)?;

  register_state_finalizer::<S>(env.raw(), underlying_source.0.value, state_ptr)?;

  if is_bytes {
    underlying_source.set("type", "bytes")?;
  }
  let mut stream = ptr::null_mut();
  check_status!(
    unsafe {
      sys::napi_new_instance(
        env.0,
        constructor,
        1,
        [underlying_source.0.value].as_ptr(),
        &mut stream,
      )
    },
    "Create ReadableStream instance failed"
  )?;
  Ok(stream)
}

/// State shared by the `pull` and `cancel` callbacks of one underlying source.
///
/// Only the finalizer of the underlying source object frees it. The callbacks borrow it
/// (`borrow_state`) and never free it, because JavaScript can call `cancel` after `pull` has
/// closed the stream.
struct StreamState<S> {
  stream: Mutex<Option<Pin<Box<S>>>>,
  cancelled: AtomicBool,
}

impl<S> StreamState<S> {
  fn new(stream: S) -> Arc<Self> {
    Arc::new(Self {
      stream: Mutex::new(Some(Box::pin(stream))),
      cancelled: AtomicBool::new(false),
    })
  }
}

/// Frees the `StreamState` when the underlying source object is garbage collected.
extern "C" fn finalize_state<S>(
  _env: sys::napi_env,
  finalize_data: *mut c_void,
  _finalize_hint: *mut c_void,
) {
  if !finalize_data.is_null() {
    // Consume the Arc, dropping it and freeing memory
    drop(unsafe { Arc::from_raw(finalize_data.cast::<StreamState<S>>()) });
  }
}

fn register_state_finalizer<S>(
  env: sys::napi_env,
  underlying_source: sys::napi_value,
  state_ptr: *mut c_void,
) -> Result<()> {
  check_status!(
    unsafe {
      sys::napi_add_finalizer(
        env,
        underlying_source,
        state_ptr,
        Some(finalize_state::<S>),
        ptr::null_mut(),
        ptr::null_mut(),
      )
    },
    "Failed to add invoke to underlying source"
  )
}

/// Clones the `Arc` behind a callback's `data` and leaves the finalizer's own count alone.
///
/// # Safety
///
/// `data` must be the `StreamState<S>` pointer of a stream whose finalizer has not run.
#[inline]
unsafe fn borrow_state<S>(data: *mut c_void) -> Arc<StreamState<S>> {
  let state = data.cast::<StreamState<S>>();
  unsafe {
    Arc::increment_strong_count(state);
    Arc::from_raw(state)
  }
}

/// Helper struct to extract and bind controller methods from callback info.
struct PullController<T: ToNapiValue> {
  enqueue: crate::bindgen_prelude::FunctionRef<T, ()>,
  close: crate::bindgen_prelude::FunctionRef<(), ()>,
}

impl<T: ToNapiValue> PullController<T> {
  fn from_callback_info(
    env: sys::napi_env,
    info: sys::napi_callback_info,
  ) -> Result<(Self, *mut c_void)> {
    let mut data = ptr::null_mut();
    let mut argc = 1;
    let mut args = [ptr::null_mut(); 1];
    check_status!(
      unsafe {
        sys::napi_get_cb_info(
          env,
          info,
          &mut argc,
          args.as_mut_ptr(),
          ptr::null_mut(),
          &mut data,
        )
      },
      "Get ReadableStream.pull callback info failed"
    )?;

    let controller = unsafe { Object::from_napi_value(env, args[0])? };
    let enqueue = controller
      .get_named_property_unchecked::<Function<T, ()>>("enqueue")?
      .bind(controller)?
      .create_ref()?;
    let close = controller
      .get_named_property_unchecked::<Function<(), ()>>("close")?
      .bind(controller)?
      .create_ref()?;

    Ok((Self { enqueue, close }, data))
  }
}

extern "C" fn cancel_callback<S>(
  env: sys::napi_env,
  info: sys::napi_callback_info,
) -> sys::napi_value {
  let mut data = ptr::null_mut();
  unsafe {
    sys::napi_get_cb_info(
      env,
      info,
      ptr::null_mut(),
      ptr::null_mut(),
      ptr::null_mut(),
      &mut data,
    );
  }
  if !data.is_null() {
    let state = unsafe { borrow_state::<S>(data) };

    // Mark as cancelled so pull callback knows to stop
    state.cancelled.store(true, Ordering::SeqCst);

    // Try to take the stream - use try_lock to avoid blocking the event loop.
    // If we can't get the lock (pull is in progress), that's fine - pull will
    // see the cancelled flag and handle cleanup.
    if let Ok(mut guard) = state.stream.try_lock() {
      let _ = guard.take();
    };
    // Borrowed Arc drops here, decrementing ref count (but not freeing - the finalizer handles that)
  }
  ptr::null_mut()
}

extern "C" fn pull_callback<
  T: ToNapiValue + Send + 'static,
  S: Stream<Item = Result<T>> + Unpin + Send + 'static,
>(
  env: sys::napi_env,
  info: sys::napi_callback_info,
) -> sys::napi_value {
  match pull_callback_impl::<T, S>(env, info) {
    Ok(val) => val,
    Err(err) => unsafe {
      let js_error: JsError = err.into();
      js_error.throw_into(env);
      ptr::null_mut()
    },
  }
}

fn pull_callback_impl<
  T: ToNapiValue + Send + 'static,
  S: Stream<Item = Result<T>> + Unpin + Send + 'static,
>(
  env: sys::napi_env,
  info: sys::napi_callback_info,
) -> Result<sys::napi_value> {
  let (controller, data) = PullController::<T>::from_callback_info(env, info)?;

  let state = unsafe { borrow_state::<S>(data) };

  // Check if stream was cancelled
  if state.cancelled.load(Ordering::SeqCst) {
    return Ok(ptr::null_mut());
  }

  let env_wrapper = Env::from_raw(env);
  let state_for_async = state.clone();

  let promise = env_wrapper.spawn_future_with_callback(
    async move {
      let mut guard = state_for_async.stream.lock().await;
      if let Some(ref mut stream) = *guard {
        stream.next().await.transpose()
      } else {
        Ok(None)
      }
    },
    move |env, val| {
      let result = {
        // Re-check cancelled flag after async work completes to prevent
        // enqueueing if cancel was called while waiting for the next item
        if state.cancelled.load(Ordering::SeqCst) {
          // Stream was cancelled while waiting - skip enqueue and close
        } else if let Some(val) = val {
          let enqueue_fn = controller.enqueue.borrow_back(env)?;
          enqueue_fn.call(val)?;
        } else {
          let close_fn = controller.close.borrow_back(env)?;
          close_fn.call(())?;
          // Drop the ended stream now. The state itself lives until the source object is collected.
          if let Ok(mut guard) = state.stream.try_lock() {
            let _ = guard.take();
          }
        }
        Ok::<(), Error>(())
      };
      // On an early `?` above, the closure drops its captures instead.
      drop(controller.enqueue);
      drop(controller.close);
      result
    },
  )?;
  Ok(promise.inner)
}

extern "C" fn pull_callback_bytes<
  B: Into<Vec<u8>>,
  S: Stream<Item = Result<B>> + Unpin + Send + 'static,
>(
  env: sys::napi_env,
  info: sys::napi_callback_info,
) -> sys::napi_value {
  match pull_callback_impl_bytes::<B, S>(env, info) {
    Ok(val) => val,
    Err(err) => unsafe {
      let js_error: JsError = err.into();
      js_error.throw_into(env);
      ptr::null_mut()
    },
  }
}

fn pull_callback_impl_bytes<
  B: Into<Vec<u8>>,
  S: Stream<Item = Result<B>> + Unpin + Send + 'static,
>(
  env: sys::napi_env,
  info: sys::napi_callback_info,
) -> Result<sys::napi_value> {
  let (controller, data) = PullController::<BufferSlice>::from_callback_info(env, info)?;

  let state = unsafe { borrow_state::<S>(data) };

  // Check if stream was cancelled
  if state.cancelled.load(Ordering::SeqCst) {
    return Ok(ptr::null_mut());
  }

  let env_wrapper = Env::from_raw(env);
  let state_for_async = state.clone();

  let promise = env_wrapper.spawn_future_with_callback(
    async move {
      let mut guard = state_for_async.stream.lock().await;
      if let Some(ref mut stream) = *guard {
        stream
          .next()
          .await
          .transpose()
          .map(|v| v.map(|v| Into::<Vec<u8>>::into(v)))
      } else {
        Ok(None)
      }
    },
    move |env, val| {
      let result = {
        // Re-check cancelled flag after async work completes to prevent
        // enqueueing if cancel was called while waiting for the next item
        if state.cancelled.load(Ordering::SeqCst) {
          // Stream was cancelled while waiting - skip enqueue and close
        } else if let Some(val) = val {
          let enqueue_fn = controller.enqueue.borrow_back(env)?;
          enqueue_fn.call(BufferSlice::from_data(env, val)?)?;
        } else {
          let close_fn = controller.close.borrow_back(env)?;
          close_fn.call(())?;
          // Drop the ended stream now. The state itself lives until the source object is collected.
          if let Ok(mut guard) = state.stream.try_lock() {
            let _ = guard.take();
          }
        }
        Ok::<(), Error>(())
      };
      // On an early `?` above, the closure drops its captures instead.
      drop(controller.enqueue);
      drop(controller.close);
      result
    },
  )?;
  Ok(promise.inner)
}
