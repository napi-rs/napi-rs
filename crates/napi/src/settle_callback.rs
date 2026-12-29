//! The callback a future's promise settles with (`Env::spawn_future_with_callback`,
//! `AsyncBlockBuilder::{with_dispose, build_with_map}`), and how it stays on the JavaScript
//! thread.
//!
//! Such a callback is not `Send`. It may capture a `Reference<T>`, a raw `napi_ref` or an `Rc`,
//! and dropping one of those on another thread is a data race, the same as calling it there. The
//! future runs on a worker of the async runtime, so the callback does not travel with it: it
//! waits in a [`SettleCallbackSlot`], and only the JavaScript thread takes it out.

use crate::{bindgen_runtime::ToNapiValue, sys, Env, Result};

/// What happens to a future's output on the JavaScript thread. Every
/// `FnOnce(napi_env, Data) -> Result<napi_value>` is one, which is only dropped when the promise
/// is rejected.
pub(crate) trait SettleCallback<Data>: 'static + Sized {
  /// The future resolved: makes the value its promise resolves with.
  fn resolved(self, env: sys::napi_env, data: Data) -> Result<sys::napi_value>;

  /// The promise is rejected: the future failed or panicked, or its task was dropped before it
  /// completed. The promise keeps that error, whatever happens here.
  fn rejected(self, _env: sys::napi_env) {}

  /// Whether dropping it does nothing, so that any thread may do it.
  fn is_inert(&self) -> bool {
    !std::mem::needs_drop::<Self>()
  }
}

impl<Data, F: 'static + FnOnce(sys::napi_env, Data) -> Result<sys::napi_value>> SettleCallback<Data>
  for F
{
  fn resolved(self, env: sys::napi_env, data: Data) -> Result<sys::napi_value> {
    self(env, data)
  }
}

/// The callback of `AsyncBlockBuilder::build`: runs the `dispose` closure, if there is one, when
/// the promise settles either way.
pub(crate) struct DisposeThenConvert<Dispose>(pub(crate) Option<Dispose>);

impl<Data: ToNapiValue, Dispose: 'static + FnOnce(Env) -> Result<()>> SettleCallback<Data>
  for DisposeThenConvert<Dispose>
{
  fn resolved(self, env: sys::napi_env, data: Data) -> Result<sys::napi_value> {
    if let Some(dispose) = self.0 {
      dispose(Env::from_raw(env))?;
    }
    unsafe { Data::to_napi_value(env, data) }
  }

  fn rejected(self, env: sys::napi_env) {
    if let Some(dispose) = self.0 {
      // The promise is rejected with the error of the future, not with this one.
      let _ = dispose(Env::from_raw(env));
    }
  }

  fn is_inert(&self) -> bool {
    self.0.is_none()
  }
}

#[cfg(not(feature = "noop"))]
pub(crate) use slot::ErasableCallback;

#[cfg(not(feature = "noop"))]
mod slot {
  use std::{cell::Cell, marker::PhantomData, sync::Arc, thread::ThreadId};

  use super::SettleCallback;
  use crate::{
    bindgen_runtime::catch_unwind_safely, js_values::WaitingCallback, sys, Error, Result, Status,
  };

  /// Holds a callback for the JavaScript thread it was made on. The future's task and the
  /// `JsDeferred` share it, so any thread may drop its last owner, but only the JavaScript thread
  /// touches the callback.
  pub(crate) struct SettleCallbackSlot<Data, Callback> {
    callback: Cell<Option<Callback>>,
    js_thread: ThreadId,
    _data: PhantomData<fn(Data)>,
  }

  // SAFETY: `take` and `drop` give out or drop the callback on `js_thread` only, and nothing else
  // reads the `Cell`.
  unsafe impl<Data, Callback> Send for SettleCallbackSlot<Data, Callback> {}
  unsafe impl<Data, Callback> Sync for SettleCallbackSlot<Data, Callback> {}

  impl<Data, Callback> SettleCallbackSlot<Data, Callback> {
    fn new(callback: Callback) -> Self {
      Self {
        callback: Cell::new(Some(callback)),
        js_thread: std::thread::current().id(),
        _data: PhantomData,
      }
    }

    fn take(&self) -> Option<Callback> {
      if std::thread::current().id() == self.js_thread {
        self.callback.take()
      } else {
        None
      }
    }
  }

  impl<Data, Callback> Drop for SettleCallbackSlot<Data, Callback> {
    fn drop(&mut self) {
      // Normally empty: the promise settled, or the env teardown hook emptied it.
      if let Some(callback) = self.take() {
        catch_unwind_safely(move || drop(callback));
      } else {
        // On another thread with the callback still here, the JavaScript thread will not come for
        // it any more (on wasm, a task dropped unsettled). Leaked: it can only be dropped there.
        std::mem::forget(self.callback.take());
      }
    }
  }

  impl<Data, Callback: SettleCallback<Data>> WaitingCallback for SettleCallbackSlot<Data, Callback> {
    fn reject(&self, env: sys::napi_env) {
      if let Some(callback) = self.take() {
        catch_unwind_safely(move || callback.rejected(env));
      }
    }

    fn discard(&self) {
      if let Some(callback) = self.take() {
        catch_unwind_safely(move || drop(callback));
      }
    }
  }

  /// The future's end of a callback.
  pub(crate) enum ErasableCallback<Data, Callback> {
    /// Travels with the future: any thread may drop it. The callback of a generated `async fn`
    /// is one, so it needs no allocation of its own.
    Inert(Callback),
    /// Waits for the JavaScript thread.
    Waiting(Arc<SettleCallbackSlot<Data, Callback>>),
  }

  // SAFETY: an `Inert` callback does nothing when it is dropped, and `resolve` is called on the
  // JavaScript thread. The slot is `Send`.
  unsafe impl<Data, Callback> Send for ErasableCallback<Data, Callback> {}

  impl<Data: 'static, Callback: SettleCallback<Data>> ErasableCallback<Data, Callback> {
    /// On the JavaScript thread.
    pub(crate) fn new(callback: Callback) -> Self {
      if callback.is_inert() {
        Self::Inert(callback)
      } else {
        Self::Waiting(Arc::new(SettleCallbackSlot::new(callback)))
      }
    }

    /// The `JsDeferred`'s end of the callback, when it waits for the JavaScript thread.
    pub(crate) fn waiting(&self) -> Option<Arc<dyn WaitingCallback>> {
      match self {
        Self::Inert(_) => None,
        Self::Waiting(slot) => Some(slot.clone()),
      }
    }

    /// Calls the callback with the output of the future. On the JavaScript thread.
    pub(crate) fn resolve(self, env: sys::napi_env, data: Data) -> Result<sys::napi_value> {
      let callback = match self {
        Self::Inert(callback) => Some(callback),
        Self::Waiting(slot) => slot.take(),
      };
      match callback {
        Some(callback) => callback.resolved(env, data),
        // The env teardown hook emptied the slot after this settle was queued.
        None => Err(Error::new(
          Status::Cancelled,
          "the callback of the future was dropped by env teardown",
        )),
      }
    }
  }
}

#[cfg(all(test, not(feature = "noop")))]
mod tests {
  use std::{
    ptr,
    rc::Rc,
    sync::{Arc, Mutex},
  };

  use super::*;
  use crate::{Error, Status};

  type Log = Arc<Mutex<Vec<&'static str>>>;

  /// Not `Send`. Records its drop, and that it dropped on another thread than its own.
  struct Capture(Log, std::thread::ThreadId, #[allow(dead_code)] Rc<()>);

  impl Capture {
    fn new(log: &Log) -> Self {
      Self(log.clone(), std::thread::current().id(), Rc::new(()))
    }
  }

  impl Drop for Capture {
    fn drop(&mut self) {
      self
        .0
        .lock()
        .unwrap()
        .push(if std::thread::current().id() == self.1 {
          "dropped"
        } else {
          "dropped on another thread"
        });
    }
  }

  fn callback(log: &Log) -> impl FnOnce(sys::napi_env, u32) -> Result<sys::napi_value> + 'static {
    let capture = Capture::new(log);
    move |_env, v| {
      assert_eq!(v, 7);
      capture.0.lock().unwrap().push("called");
      Ok(ptr::null_mut())
    }
  }

  fn dispose(log: &Log) -> DisposeThenConvert<impl FnOnce(Env) -> Result<()> + 'static> {
    let capture = Capture::new(log);
    DisposeThenConvert(Some(move |_env| {
      capture.0.lock().unwrap().push("disposed");
      Err(Error::new(Status::GenericFailure, "dispose failed"))
    }))
  }

  /// Drops `value` on another thread, as a worker of the async runtime does with a task.
  fn drop_on_worker<T: Send + 'static>(value: T) {
    std::thread::spawn(move || drop(value)).join().unwrap();
  }

  fn entries(log: &Log) -> Vec<&'static str> {
    std::mem::take(&mut *log.lock().unwrap())
  }

  #[test]
  fn worker_leaves_the_callback_to_the_js_thread() {
    let log = Log::default();

    // Resolved: called once, and a later rejection finds nothing.
    let erased = ErasableCallback::new(callback(&log));
    let waiting = erased.waiting().expect("a capture with a drop waits");
    assert!(erased.resolve(ptr::null_mut(), 7).unwrap().is_null());
    assert_eq!(entries(&log), ["called", "dropped"]);
    waiting.reject(ptr::null_mut());
    waiting.discard();
    drop(waiting);
    assert!(entries(&log).is_empty());

    // Failed, panicked or cancelled: the worker drops its end first.
    let erased = ErasableCallback::<u32, _>::new(callback(&log));
    let waiting = erased.waiting().unwrap();
    drop_on_worker(erased);
    assert!(entries(&log).is_empty());
    waiting.reject(ptr::null_mut());
    assert_eq!(entries(&log), ["dropped"]);
  }

  #[test]
  fn env_teardown_discards_the_callback_of_a_queued_output() {
    let log = Log::default();
    let erased = ErasableCallback::new(callback(&log));
    erased.waiting().unwrap().discard();
    assert_eq!(entries(&log), ["dropped"]);
    // A host that still runs the queued settle gets an error, not the callback.
    let err = erased.resolve(ptr::null_mut(), 7).unwrap_err();
    assert_eq!(err.status, Status::Cancelled);
    assert!(entries(&log).is_empty());
  }

  #[test]
  fn other_threads_cannot_reach_the_callback() {
    let log = Log::default();
    let erased = ErasableCallback::<u32, _>::new(callback(&log));
    let waiting = erased.waiting().unwrap();
    std::thread::spawn({
      let waiting = waiting.clone();
      move || {
        waiting.reject(ptr::null_mut());
        waiting.discard();
      }
    })
    .join()
    .unwrap();
    assert!(entries(&log).is_empty());

    // The last owner goes on a worker: leaked, not dropped there.
    drop(erased);
    drop_on_worker(waiting);
    assert!(entries(&log).is_empty());

    // The last owner goes on the JavaScript thread: dropped.
    let erased = ErasableCallback::<u32, _>::new(callback(&log));
    drop(erased);
    assert_eq!(entries(&log), ["dropped"]);
  }

  #[test]
  fn dispose_runs_once_when_the_promise_settles() {
    // Rejected: the error of `dispose` goes nowhere.
    let log = Log::default();
    let erased = ErasableCallback::<u32, _>::new(dispose(&log));
    let waiting = erased.waiting().unwrap();
    drop_on_worker(erased);
    waiting.reject(ptr::null_mut());
    waiting.reject(ptr::null_mut());
    assert_eq!(entries(&log), ["disposed", "dropped"]);

    // Resolved: `dispose` runs before the output is converted, and its error rejects.
    let erased = ErasableCallback::<u32, _>::new(dispose(&log));
    let waiting = erased.waiting().unwrap();
    let err = erased.resolve(ptr::null_mut(), 7).unwrap_err();
    assert_eq!(err.reason, "dispose failed");
    waiting.reject(ptr::null_mut());
    assert_eq!(entries(&log), ["disposed", "dropped"]);

    // Env teardown: not run.
    let erased = ErasableCallback::<u32, _>::new(dispose(&log));
    erased.waiting().unwrap().discard();
    assert_eq!(entries(&log), ["dropped"]);
  }

  #[test]
  fn only_a_callback_with_nothing_to_do_travels_with_the_future() {
    // The callback of a generated `async fn`, and a builder without `with_dispose`.
    let inert = |_env: sys::napi_env, _v: u32| Ok(ptr::null_mut());
    assert!(ErasableCallback::new(inert).waiting().is_none());
    let none: DisposeThenConvert<fn(Env) -> Result<()>> = DisposeThenConvert(None);
    assert!(ErasableCallback::<u32, _>::new(none).waiting().is_none());

    // A `dispose` that captures nothing still has to run.
    fn dispose(_env: Env) -> Result<()> {
      Ok(())
    }
    let some: DisposeThenConvert<fn(Env) -> Result<()>> = DisposeThenConvert(Some(dispose));
    assert!(ErasableCallback::<u32, _>::new(some).waiting().is_some());
  }

  #[test]
  fn a_panic_of_the_callback_stays_inside() {
    struct PanicOnDrop;
    impl Drop for PanicOnDrop {
      fn drop(&mut self) {
        panic!("capture panics when it is dropped");
      }
    }
    let new = || {
      let capture = PanicOnDrop;
      ErasableCallback::new(move |_env: sys::napi_env, _v: u32| {
        let _ = &capture;
        Ok(ptr::null_mut())
      })
    };
    new().waiting().unwrap().reject(ptr::null_mut());
    new().waiting().unwrap().discard();
    drop(new());

    let dispose = DisposeThenConvert(Some(|_env: Env| -> Result<()> { panic!("dispose") }));
    ErasableCallback::<u32, _>::new(dispose)
      .waiting()
      .unwrap()
      .reject(ptr::null_mut());
  }
}
