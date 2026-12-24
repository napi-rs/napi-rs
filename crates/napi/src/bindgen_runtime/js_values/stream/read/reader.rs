use std::{
  future::Future,
  marker::PhantomData,
  mem,
  pin::Pin,
  ptr,
  sync::{atomic::AtomicBool, Arc},
  task::{Context, Poll, Waker},
};

use futures::task::AtomicWaker;
#[cfg(doc)]
use futures_core::Stream;

use super::{
  cancel::{bind_reader_cancel, CancelSignal, ReaderEnv},
  error::{into_owned_error, rejection_message},
  ReadableStream, ReaderCancelHandle,
};
use crate::{
  bindgen_prelude::{CallbackContext, FromNapiValue, Function, PromiseRaw, Unknown},
  check_status, sys,
  threadsafe_function::{ThreadsafeFunction, ThreadsafeFunctionCallMode},
  Env, Error, Result, Status,
};

impl<T: FromNapiValue> ReadableStream<'_, T> {
  /// Locks the stream to a new reader (`stream.getReader()`) and returns a [`Reader`] that
  /// yields its chunks as a Rust [`Stream`].
  ///
  /// Dropping the `Reader` neither cancels the stream nor releases the lock. To stop
  /// reading and cancel the stream, use [`Reader::cancel`] or [`Reader::cancel_handle`].
  pub fn read(&self) -> Result<Reader<T>> {
    let mut reader_function = ptr::null_mut();
    check_status!(
      unsafe {
        sys::napi_get_named_property(
          self.env,
          self.value,
          c"getReader".as_ptr().cast(),
          &mut reader_function,
        )
      },
      "Get getReader on ReadableStream failed"
    )?;
    let mut reader = ptr::null_mut();
    check_status!(
      unsafe {
        sys::napi_call_function(
          self.env,
          self.value,
          reader_function,
          0,
          ptr::null_mut(),
          &mut reader,
        )
      },
      "Call getReader on ReadableStreamReader failed"
    )?;
    let mut read_function = ptr::null_mut();
    check_status!(
      unsafe {
        sys::napi_get_named_property(
          self.env,
          reader,
          c"read".as_ptr().cast(),
          &mut read_function,
        )
      },
      "Get read from ReadableStreamDefaultReader failed"
    )?;
    let mut bind_function = ptr::null_mut();
    check_status!(
      unsafe {
        sys::napi_get_named_property(
          self.env,
          read_function,
          c"bind".as_ptr().cast(),
          &mut bind_function,
        )
      },
      "Get bind from ReadableStreamDefaultReader::read failed"
    )?;
    let mut bind_read = ptr::null_mut();
    check_status!(
      unsafe {
        sys::napi_call_function(
          self.env,
          read_function,
          bind_function,
          1,
          [reader].as_ptr(),
          &mut bind_read,
        )
      },
      "Call bind from ReadableStreamDefaultReader::read failed"
    )?;
    let read_function = unsafe {
      Function::<(), PromiseRaw<IteratorValue<T>>>::from_napi_value(self.env, bind_read)?
    }
    .build_threadsafe_function()
    .callee_handled::<true>()
    .weak::<true>()
    .build()?;
    let signal = Arc::new(CancelSignal {
      cancelled: AtomicBool::new(false),
      waker: AtomicWaker::new(),
    });
    Ok(Reader {
      inner: read_function,
      state: Arc::new(ReaderState {
        inner: std::sync::Mutex::new(ReaderInner {
          chunk: Ok(None),
          done: false,
          reading: false,
          waker: None,
        }),
        signal: signal.clone(),
      }),
      cancel: ReaderCancelHandle {
        cancel_fn: bind_reader_cancel(self.env, reader).map(Arc::new),
        signal,
        env: ReaderEnv::current(self.env),
      },
    })
  }
}

pub struct IteratorValue<'env, T: FromNapiValue> {
  _marker: PhantomData<&'env ()>,
  value: Option<T>,
  done: bool,
}

impl<T: FromNapiValue> FromNapiValue for IteratorValue<'_, T> {
  unsafe fn from_napi_value(env: sys::napi_env, napi_val: sys::napi_value) -> Result<Self> {
    let mut done = ptr::null_mut();
    check_status!(
      unsafe { sys::napi_get_named_property(env, napi_val, c"done".as_ptr().cast(), &mut done) },
      "Get done property failed"
    )?;
    let done = unsafe { FromNapiValue::from_napi_value(env, done)? };
    let mut value = ptr::null_mut();
    check_status!(
      unsafe { sys::napi_get_named_property(env, napi_val, c"value".as_ptr().cast(), &mut value) },
      "Get value property failed"
    )?;
    let value = unsafe { FromNapiValue::from_napi_value(env, value)? };
    Ok(Self {
      value,
      done,
      _marker: PhantomData,
    })
  }
}

struct ReaderInner<T: FromNapiValue + 'static> {
  /// Buffered read result: `Ok(None)` = empty, `Ok(Some(_))` = a chunk waiting to be
  /// yielded, `Err(_)` = a read error waiting to be surfaced.
  chunk: Result<Option<T>>,
  /// The JS reader signalled `done` (or errored); no more reads should be issued.
  done: bool,
  /// A JS `read()` is currently in flight. Guards against issuing a second concurrent
  /// read, which would race two results into the single `chunk` slot and drop one.
  reading: bool,
  /// Waker of the task currently awaiting a chunk; woken when a read completes.
  waker: Option<Waker>,
}

/// Shared state between the polling task (tokio thread) and the JS `read()` resolution
/// callbacks (JS thread). A single mutex serializes them so a chunk can never be lost:
/// a poll either observes a buffered chunk and drains it, or observes `reading == true`
/// and waits — it can never miss a chunk yet still issue a fresh overlapping read.
struct ReaderState<T: FromNapiValue + 'static> {
  inner: std::sync::Mutex<ReaderInner<T>>,
  /// Shared with every cancel handle.
  signal: Arc<CancelSignal>,
}

/// Reads a JavaScript `ReadableStream` as a Rust [`Stream`]; returned by
/// [`ReadableStream::read`].
pub struct Reader<T: FromNapiValue + 'static> {
  inner:
    ThreadsafeFunction<(), PromiseRaw<'static, IteratorValue<'static, T>>, (), Status, true, true>,
  state: Arc<ReaderState<T>>,
  cancel: ReaderCancelHandle,
}

// `Reader<T>` was `RefUnwindSafe` and `UnwindSafe` (for a `T` that is) before cancel
// support. Losing an auto trait is a breaking change, so this fails to compile if it
// happens again.
const _: fn() = || {
  fn unwind_safe<T: std::panic::RefUnwindSafe + std::panic::UnwindSafe>() {}
  unwind_safe::<Reader<u32>>();
};

impl<T: FromNapiValue + 'static> Reader<T> {
  /// Returns a handle that cancels this reader's stream. It can be cloned, sent to other
  /// threads, and used while another task is awaiting this reader's next chunk.
  pub fn cancel_handle(&self) -> ReaderCancelHandle {
    self.cancel.clone()
  }

  /// Cancels the stream through the reader, like `reader.cancel(reason)` in JavaScript.
  ///
  /// Same as `self.cancel_handle().cancel(reason)`; see [`ReaderCancelHandle::cancel`].
  pub fn cancel(
    &self,
    reason: Option<String>,
  ) -> impl Future<Output = Result<()>> + Send + 'static {
    self.cancel.cancel(reason)
  }

  /// Cancels the stream through the reader right away, on the JavaScript thread.
  ///
  /// Same as `self.cancel_handle().cancel_on_js_thread(env, reason)`; see
  /// [`ReaderCancelHandle::cancel_on_js_thread`].
  pub fn cancel_on_js_thread(
    &self,
    env: &Env,
    reason: Option<String>,
  ) -> Result<impl Future<Output = Result<()>> + Send + 'static> {
    self.cancel.cancel_on_js_thread(env, reason)
  }
}

impl<T: FromNapiValue + 'static> Drop for Reader<T> {
  fn drop(&mut self) {
    // Cancel handles and read callbacks can keep the signal alive after the reader.
    self.state.signal.release_waker();
    // The callbacks of a read in flight keep `state` alive until the read settles, which
    // may be never. They must not keep the task's waker too; their `finally` then finds
    // no waker to wake. Dropped after the lock is released.
    let waker = self
      .state
      .inner
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner)
      .waker
      .take();
    drop(waker);
  }
}

impl<T: FromNapiValue + 'static> futures_core::Stream for Reader<T> {
  type Item = Result<T>;

  fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
    // Let a cancel wake this task. Registered before the flag is checked below, so a
    // cancel that comes after the check still wakes it (see `CancelSignal`).
    self.state.signal.waker.register(cx.waker());
    let issue_read = {
      let mut inner = self
        .state
        .inner
        .lock()
        .map_err(|_| Error::new(Status::InvalidArg, "Poisoned lock in Reader::poll_next"))?;
      // 0. A canceled reader ends at once; drop whatever was buffered.
      if self.state.signal.is_cancelled() {
        inner.chunk = Ok(None);
        inner.done = true;
        inner.waker = None;
        self.state.signal.release_waker();
        return Poll::Ready(None);
      }
      // 1. Surface any buffered chunk or error first.
      match mem::replace(&mut inner.chunk, Ok(None)) {
        Ok(Some(chunk)) => return Poll::Ready(Some(Ok(chunk))),
        Err(err) => {
          // An error always ends the stream (`done` is set with it).
          self.state.signal.release_waker();
          return Poll::Ready(Some(Err(err)));
        }
        Ok(None) => {}
      }
      // 2. If the stream finished (or errored) and nothing is buffered, end iteration.
      if inner.done {
        self.state.signal.release_waker();
        return Poll::Ready(None);
      }
      // 3. Remember the latest waker so the in-flight read can wake this task.
      inner.waker = Some(cx.waker().clone());
      // 4. Issue a read only if none is already in flight (at most one outstanding).
      if inner.reading {
        false
      } else {
        inner.reading = true;
        true
      }
    };

    if issue_read {
      let state = self.state.clone();
      let state_in_catch = self.state.clone();
      let state_in_finally = self.state.clone();
      let state_on_setup_err = self.state.clone();
      let status = self.inner.call_with_return_value(
        Ok(()),
        ThreadsafeFunctionCallMode::NonBlocking,
        move |iterator, env| {
          // Attach the promise handlers. `finally` is what clears `reading` and wakes
          // the polling task; if any step below bails out early via `?` (the read()
          // result failed to convert, or a handler could not be attached) that
          // `finally` is never registered, so we MUST run the same cleanup ourselves —
          // otherwise `reading` stays set and the task is parked forever.
          let setup = (move || -> Result<()> {
            let iterator = iterator?;
            iterator
              .then(move |cx| {
                let mut inner = state.inner.lock().map_err(|_| {
                  Error::new(Status::InvalidArg, "Poisoned lock in Reader::poll_next")
                })?;
                // The stream may already be terminated by the setup-error path (a later
                // handler-attach step failed *after* this `then` was registered), or the
                // reader was canceled. Drop the late settlement rather than resurrect a
                // chunk after the end.
                if inner.done || state.signal.is_cancelled() {
                  return Ok(());
                }
                if cx.value.done {
                  inner.done = true;
                }
                if let Some(val) = cx.value.value {
                  inner.chunk = Ok(Some(val));
                }
                Ok(())
              })?
              .catch(move |cx: CallbackContext<Unknown>| {
                // Convert the JS rejection into an OWNED Rust error *on the JS thread*
                // (where this callback runs), carrying no `napi_ref`. `Reader<T>` is a
                // `Send` stream, so a consumer may drop the yielded `Err` on a runtime
                // thread; an `Error` holding a `napi_ref` would then release that
                // reference off the JS thread, which aborts the process / is UB.
                // Always call this (it also clears any pending exception) before
                // checking `done`, so a late rejection never leaves one set.
                let reason = rejection_message(cx.value);
                let mut inner = state_in_catch.inner.lock().map_err(|_| {
                  Error::new(Status::InvalidArg, "Poisoned lock in Reader::poll_next")
                })?;
                // If the stream already terminated (setup-error path) or the reader was
                // canceled, drop this late rejection rather than surface a second
                // terminal error after the end.
                if inner.done || state_in_catch.signal.is_cancelled() {
                  return Ok(());
                }
                inner.chunk = Err(Error::new(Status::GenericFailure, reason));
                // An errored read terminates the stream.
                inner.done = true;
                Ok(())
              })?
              .finally(move |_| {
                let waker = {
                  let mut inner = state_in_finally.inner.lock().map_err(|_| {
                    Error::new(Status::InvalidArg, "Poisoned lock in Reader::poll_next")
                  })?;
                  inner.reading = false;
                  inner.waker.take()
                };
                if let Some(waker) = waker {
                  waker.wake();
                }
                Ok(())
              })?;
            Ok(())
          })();
          if let Err(err) = setup {
            // Handlers may not have been attached, so `finally` may never fire.
            // Terminate the stream with the error and release the parked task.
            //
            // A handler attachment that throws (e.g. a malicious thenable whose
            // `then`/`catch`/`finally` throws) leaves a JS exception *pending* on the
            // env. Left pending it wedges every subsequent napi call on this thread —
            // including the runtime's own promise resolution — which hangs the
            // consumer. `into_owned_error` clears it here, on the JS thread (a no-op
            // when nothing is pending, e.g. the synchronous `read()` throw path).
            //
            // `err` can also own a JS exception reference (`maybe_raw`) — e.g. when the
            // bound `read()` threw synchronously, the threadsafe call wraps the
            // exception. `Reader<T>` is `Send`, so the stored error may be surfaced or
            // dropped on the Tokio thread; dropping a `napi_ref` off the JS thread
            // aborts the process / is UB (the same hazard the `catch` path avoids).
            // `into_owned_error` rebuilds a reference-free OWNED error here on the JS
            // thread and drops the original now, so any reference is released on this
            // (JS) thread.
            let owned = into_owned_error(env.raw(), err, "ReadableStream read failed");
            let waker = {
              let mut inner = state_on_setup_err.inner.lock().map_err(|_| {
                Error::new(Status::InvalidArg, "Poisoned lock in Reader::poll_next")
              })?;
              inner.reading = false;
              inner.done = true;
              inner.chunk = Err(owned);
              inner.waker.take()
            };
            if let Some(waker) = waker {
              waker.wake();
            }
          }
          Ok(())
        },
      );
      // The threadsafe call itself can fail to schedule (runtime shutting down /
      // `Status::Closing`, or a full queue). When it does, the callback above never
      // runs, so `reading`/`waker` would be stuck. Recover synchronously: clear the
      // flag, end the stream, and surface the error now.
      if status != Status::Ok {
        let mut inner = self
          .state
          .inner
          .lock()
          .map_err(|_| Error::new(Status::InvalidArg, "Poisoned lock in Reader::poll_next"))?;
        inner.reading = false;
        inner.done = true;
        inner.waker = None;
        self.state.signal.release_waker();
        return Poll::Ready(Some(Err(Error::new(
          status,
          "Failed to schedule ReadableStream read",
        ))));
      }
    }

    Poll::Pending
  }
}
