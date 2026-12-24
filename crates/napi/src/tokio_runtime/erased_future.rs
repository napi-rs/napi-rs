use std::future::Future;

use crate::{sys, Error, Result, SendableResolver};

/// A future and the `JsDeferred` it settles, in the order they must drop. Struct fields drop in
/// declaration order; the captures of a closure or an async block have no specified order.
struct FutThenDeferred<F, D> {
  fut: F,
  deferred: D,
}

/// Awaits `fut`, then hands its output and `deferred` to `settle`.
///
/// A task dropped before it finished (runtime shutdown, a backend dropping it) must drop `fut`
/// before `deferred`. This wrapper gives that order to the built-in tokio path; a custom
/// `AsyncRuntime` backend that cancels a task gets it from `AsyncRuntimeTask`, which drops this
/// future before its cancellation callback rejects the promise through the last `JsDeferred`
/// clone (the rejection runs the settle-time callback on the JavaScript thread, which releases
/// the same guards and roots). On the built-in path the last `JsDeferred` clone drops the
/// settle-time callback unrun, also when its drop rejects the promise (see `JsDeferred`),
/// and for a generated `async fn` that drops its `NativeBorrowScopeRelease`: the alias guards are
/// released and the roots of the `&T` arguments go to the custom-GC handle, which deletes them on
/// the JavaScript thread. Those roots are the only roots of the arguments, so this must not happen
/// while `fut` still holds the references (the value could be collected under it). Dropped before
/// its first poll, the returned future drops `parts` (so `fut`, then `deferred`); dropped while
/// suspended, it drops the awaited `fut` (a temporary of the last expression) before the local
/// `deferred`. The unit test `fut_then_settle_drop_order` checks both.
pub(super) fn fut_then_settle<F: Future, D, S: FnOnce(F::Output, D)>(
  fut: F,
  deferred: D,
  settle: S,
) -> impl Future<Output = ()> {
  let parts = FutThenDeferred { fut, deferred };
  async move {
    // Moved as a whole, so the unpolled future holds `parts` and not its fields one by one.
    let parts = { parts };
    let deferred = parts.deferred;
    let fut = parts.fut;
    settle(fut.await, deferred)
  }
}

#[cfg(test)]
mod fut_then_settle_tests {
  use std::{
    pin::pin,
    sync::{Arc, Mutex},
    task::{Context, Poll, Waker},
  };

  use super::*;

  struct Record(&'static str, Arc<Mutex<Vec<&'static str>>>);

  impl Drop for Record {
    fn drop(&mut self) {
      self.1.lock().unwrap().push(self.0);
    }
  }

  /// Pending for ever, and records its drop.
  struct PendingFut {
    _record: Record,
  }

  impl Future for PendingFut {
    type Output = ();
    fn poll(self: std::pin::Pin<&mut Self>, _: &mut Context<'_>) -> Poll<()> {
      Poll::Pending
    }
  }

  fn task(log: &Arc<Mutex<Vec<&'static str>>>) -> impl Future<Output = ()> {
    fut_then_settle(
      PendingFut {
        _record: Record("fut", log.clone()),
      },
      Record("deferred", log.clone()),
      |(), _deferred| unreachable!("the future never completes"),
    )
  }

  #[test]
  fn fut_then_settle_drop_order() {
    // Dropped before its first poll.
    let log = Arc::new(Mutex::new(Vec::new()));
    drop(task(&log));
    assert_eq!(*log.lock().unwrap(), ["fut", "deferred"]);

    // Dropped while suspended on `fut`.
    let log = Arc::new(Mutex::new(Vec::new()));
    {
      let mut fut = Box::pin(task(&log));
      let mut cx = Context::from_waker(Waker::noop());
      assert!(fut.as_mut().poll(&mut cx).is_pending());
      assert!(log.lock().unwrap().is_empty());
      drop(fut);
    }
    assert_eq!(*log.lock().unwrap(), ["fut", "deferred"]);

    // Completed: `settle` gets the output and the deferred.
    let log = Arc::new(Mutex::new(Vec::new()));
    let done = fut_then_settle(
      std::future::ready(()),
      Record("deferred", log.clone()),
      |(), deferred| {
        log.lock().unwrap().push("settle");
        drop(deferred);
      },
    );
    let mut cx = Context::from_waker(Waker::noop());
    assert!(pin!(done).poll(&mut cx).is_ready());
    assert_eq!(*log.lock().unwrap(), ["settle", "deferred"]);
  }
}

/// The second half of a settle: runs on the JavaScript thread and converts the output a future
/// produced into the value its promise resolves with.
type ErasedSettle = Box<dyn FnOnce(sys::napi_env) -> Result<sys::napi_value> + Send>;

/// The resolver of a future that resolved to an error, uncalled. It travels next to the error so
/// that the bridge drops it after it queued the rejection, as it did before the erasure: a
/// resolver whose drop panics does not replace the error the promise rejects with. `None` when the
/// resolver needs no drop glue, avoiding both a heap allocation and a `dyn Send` vtable.
type UnusedResolver = Option<Box<dyn Send>>;

/// What an [`ErasedFuture`] resolves to.
pub(super) type ErasedOutput = std::result::Result<ErasedSettle, (Error, UnusedResolver)>;

/// A future with its own type, its output type and its resolver erased.
pub(super) type ErasedFuture = std::pin::Pin<Box<dyn Future<Output = ErasedOutput> + Send>>;

/// Awaits `fut` and boxes the call of `resolver` on its output. This is the only part of the
/// future → Promise bridge that is instantiated per future type.
///
/// `execute_erased_future` takes the result and is compiled once. That matters for compile
/// times: the built-in Tokio path spawns two tasks per call, and Tokio instantiates its task
/// machinery (cell, vtable, harness, one set per scheduler flavor) for every future type it is
/// given. Spawning the caller's future type directly makes an addon pay that for each of its
/// `async fn` exports.
///
/// The cost is at most two allocations per call: the boxed future, and the boxed settle closure
/// or, on the error path when the resolver needs drop glue, the boxed resolver.
///
/// The erased future owns `fut` for its whole life, and `resolver` until it completes. It is the
/// `fut` of [`fut_then_settle`], so `fut` drops before the task's `JsDeferred` however the task
/// ends, and so does `resolver` when the task is dropped before it completes.
///
/// A future that completes hands `resolver` over in its output, and from there its life is not
/// tied to that `JsDeferred`:
/// - on success it is inside the [`ErasedSettle`], which the `JsDeferred` queues for the
///   JavaScript thread as its resolve callback. It can outlive the `JsDeferred`.
/// - on error it comes back uncalled as the [`UnusedResolver`] (when it needs drop glue), and the
///   bridge drops it once the rejection is queued.
///
/// `resolver` is not `Send`. It is called on the JavaScript thread only, and dropped uncalled on
/// the thread that drops the future or completes it with an error, as it was before the erasure.
pub(super) fn erase_future<
  Data: 'static + Send,
  Fut: 'static + Send + Future<Output = std::result::Result<Data, impl Into<Error>>>,
  Resolver: 'static + FnOnce(sys::napi_env, Data) -> Result<sys::napi_value>,
>(
  fut: Fut,
  resolver: Resolver,
) -> ErasedFuture {
  let sendable_resolver = SendableResolver::new(resolver);
  Box::pin(async move {
    match fut.await {
      Ok(v) => Ok(Box::new(move |env| sendable_resolver.resolve(env, v)) as ErasedSettle),
      Err(e) => {
        let unused_resolver = if std::mem::needs_drop::<SendableResolver<Data, Resolver>>() {
          Some(Box::new(sendable_resolver) as Box<dyn Send>)
        } else {
          None
        };
        Err((e.into(), unused_resolver))
      }
    }
  })
}

#[cfg(test)]
mod erase_future_tests {
  use std::{
    rc::Rc,
    sync::{Arc, Mutex},
    task::{Context, Poll, Waker},
  };

  use super::*;
  use crate::Env;

  type Log = Arc<Mutex<Vec<&'static str>>>;

  struct Record(&'static str, Log);

  impl Drop for Record {
    fn drop(&mut self) {
      self.1.lock().unwrap().push(self.0);
    }
  }

  /// Pending for ever, and records its drop.
  struct PendingFut {
    _record: Record,
  }

  impl Future for PendingFut {
    type Output = Result<u32>;
    fn poll(self: std::pin::Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Self::Output> {
      Poll::Pending
    }
  }

  /// A `!Send` resolver that records its call and its drop.
  fn resolver(log: &Log) -> impl FnOnce(sys::napi_env, u32) -> Result<sys::napi_value> + 'static {
    let (log, record, not_send) = (
      log.clone(),
      Record("resolver dropped", log.clone()),
      Rc::new(()),
    );
    move |_env, v| {
      let _not_send = not_send;
      let _record = record;
      assert_eq!(v, 7);
      log.lock().unwrap().push("resolver called");
      Ok(std::ptr::null_mut())
    }
  }

  fn poll(fut: &mut ErasedFuture) -> Poll<ErasedOutput> {
    fut.as_mut().poll(&mut Context::from_waker(Waker::noop()))
  }

  #[test]
  fn resolver_runs_only_when_the_settle_is_called() {
    let log = Log::default();
    let mut fut = erase_future(async { Ok::<_, Error>(7) }, resolver(&log));
    let Poll::Ready(Ok(settle)) = poll(&mut fut) else {
      panic!("the future resolves on its first poll");
    };
    drop(fut);
    assert!(log.lock().unwrap().is_empty());
    assert!(settle(std::ptr::null_mut()).unwrap().is_null());
    assert_eq!(
      *log.lock().unwrap(),
      ["resolver called", "resolver dropped"]
    );
  }

  #[test]
  fn uncalled_settle_drops_the_resolver() {
    let log = Log::default();
    let mut fut = erase_future(async { Ok::<_, Error>(7) }, resolver(&log));
    let Poll::Ready(Ok(settle)) = poll(&mut fut) else {
      panic!("the future resolves on its first poll");
    };
    drop(settle);
    assert_eq!(*log.lock().unwrap(), ["resolver dropped"]);
  }

  #[test]
  fn error_is_converted_and_carries_the_resolver_uncalled() {
    struct Boom;
    impl From<Boom> for Error {
      fn from(_: Boom) -> Self {
        Error::new(crate::Status::InvalidArg, "boom")
      }
    }

    let log = Log::default();
    let mut fut = erase_future(async { Err::<u32, _>(Boom) }, resolver(&log));
    let Poll::Ready(Err((error, unused_resolver))) = poll(&mut fut) else {
      panic!("the future fails on its first poll");
    };
    drop(fut);
    assert_eq!(error.status, crate::Status::InvalidArg);
    assert_eq!(error.reason, "boom");
    assert!(unused_resolver.is_some());
    // Still alive: the bridge queues the rejection before it drops the resolver.
    assert!(log.lock().unwrap().is_empty());
    drop(unused_resolver);
    assert_eq!(*log.lock().unwrap(), ["resolver dropped"]);

    // A resolver that needs no drop glue skips boxing on the error path.
    let dispose: Option<fn(Env) -> Result<()>> = None;
    let mut fut = erase_future(async { Err::<u32, _>(Boom) }, move |_env, _v| {
      let _ = dispose;
      Ok(std::ptr::null_mut())
    });
    let Poll::Ready(Err((error, unused_resolver))) = poll(&mut fut) else {
      panic!("the future fails on its first poll");
    };
    assert_eq!(error.status, crate::Status::InvalidArg);
    assert_eq!(error.reason, "boom");
    assert!(unused_resolver.is_none());
  }

  #[test]
  fn dropped_future_drops_the_resolver_uncalled() {
    // Dropped before its first poll.
    let log = Log::default();
    let pending = PendingFut {
      _record: Record("fut dropped", log.clone()),
    };
    drop(erase_future(pending, resolver(&log)));
    {
      let entries = log.lock().unwrap();
      assert_eq!(entries.len(), 2);
      assert!(entries.contains(&"fut dropped"));
      assert!(entries.contains(&"resolver dropped"));
      assert!(!entries.contains(&"resolver called"));
    }

    // Dropped while suspended on `fut`.
    let log = Log::default();
    let pending = PendingFut {
      _record: Record("fut dropped", log.clone()),
    };
    let mut fut = erase_future(pending, resolver(&log));
    assert!(poll(&mut fut).is_pending());
    assert!(log.lock().unwrap().is_empty());
    drop(fut);
    {
      let entries = log.lock().unwrap();
      assert_eq!(entries.len(), 2);
      assert!(entries.contains(&"fut dropped"));
      assert!(entries.contains(&"resolver dropped"));
      assert!(!entries.contains(&"resolver called"));
    }
  }
}
