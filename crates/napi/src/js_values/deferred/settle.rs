use std::os::raw::c_void;
use std::ptr;
#[cfg(not(target_family = "wasm"))]
use std::sync::atomic::Ordering;
use std::sync::RwLock;

#[cfg(all(doc, not(target_family = "wasm")))]
use super::abandon::queue_abandon;
#[cfg(feature = "deferred_trace")]
use super::trace::DeferredTrace;
#[cfg(target_family = "wasm")]
use super::wasm_barrier::release_pending_deferred_settle;
#[cfg(doc)]
use super::DeferredInner;
use super::FinalizeCallback;
#[cfg(not(target_family = "wasm"))]
use super::{
  abandon::abandon_on_js_thread, ABANDONED_QUEUED, ABANDON_REJECTED, TASK_CANCELLED_ERROR,
};
use crate::raw::{exception_pending, take_pending_exception};
use crate::{bindgen_runtime::ToNapiValue, check_status, sys, Env, Error, Result, Status};

/// The rejection message of a promise whose user `JsDeferred` (`Env::create_deferred`) was
/// dropped unsettled on a thread other than its JavaScript thread.
#[cfg(not(target_family = "wasm"))]
const DEFERRED_DROPPED_ERROR: &str = "JsDeferred was dropped without being settled";

/// What settles the promise. A `napi_deferred` in deferred-mode envs (the Node and Bun main env,
/// wasm) and wherever the thenable path cannot be used; else the env's slot of a thenable-mode
/// promise (see `crate::async_work::promise`), which owns no `napi_deferred` and which the
/// env-teardown sweep frees if the settle never comes back. Only a `napi_deferred` leaks (16 B)
/// when the env is torn down first: `napi_resolve_deferred` / `napi_reject_deferred` are the only
/// calls that free it, and a tearing-down env refuses both. One whose `JsDeferred` was dropped
/// unsettled is either rejected (exactly one `napi_reject_deferred`), or freed by the cleanup
/// (`release_deferred_pending`), which leaves its promise pending; never both. A `JsDeferred`
/// made in a thenable-mode env can still have this variant (the fallback), so code that differs
/// between the two branches on the variant, not on the env's mode.
#[derive(Clone, Copy)]
pub(super) enum SettleTarget {
  Deferred(sys::napi_deferred),
  Thenable(crate::async_work::DetachedPromise),
}

impl SettleTarget {
  /// Settles once. On the env's JavaScript thread.
  pub(super) fn settle(
    self,
    env: sys::napi_env,
    fulfill: bool,
    value: sys::napi_value,
  ) -> sys::napi_status {
    match self {
      SettleTarget::Deferred(deferred) => unsafe {
        if fulfill {
          sys::napi_resolve_deferred(env, deferred, value)
        } else {
          sys::napi_reject_deferred(env, deferred, value)
        }
      },
      SettleTarget::Thenable(promise) => promise.settle(env, fulfill, value),
    }
  }

  /// Frees the thenable slot, settled or not. Nothing for a deferred: the settling call frees
  /// it, or nothing does.
  pub(super) fn release(self, env: sys::napi_env) {
    if let SettleTarget::Thenable(promise) = self {
      promise.release(env);
    }
  }
}

/// What a queued item does on the JavaScript thread.
pub(super) enum Outcome<Resolver> {
  /// Settle the promise: resolve it with what the resolver returns, or reject it.
  Settle(Result<Resolver>),
  /// Every `JsDeferred` clone was dropped unsettled, and the `Drop` could not clean up at once.
  ///
  /// * `None`: dropped on its JavaScript thread with a JavaScript exception pending, in deferred
  ///   mode. Release the thread count, delete the trace reference, free the `napi_deferred`
  ///   (or the thenable slot), and leave the promise pending, held by nothing
  ///   ([`abandon_on_js_thread`]).
  /// * `Some(reason)`: dropped on another thread, or a task's promise that was handed to
  ///   JavaScript. Reject the promise with the error of `reason`, through the normal settle path.
  ///
  /// The settle-time callback is not here: the dropping thread drops it without running it. The
  /// reason is a tag; the error is built on the JavaScript thread. Built only by
  /// [`queue_abandon`], from the `Drop` of [`DeferredInner`], which wasm does not have.
  #[cfg_attr(target_family = "wasm", allow(dead_code))]
  Abandon(Option<AbandonReason>),
}

/// Why the promise of a `JsDeferred` dropped unsettled is rejected. A tag only: the item that
/// carries it must own nothing user-owned (see [`queue_abandon`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(target_family = "wasm", allow(dead_code))]
pub(super) enum AbandonReason {
  /// The task of a promise napi-rs hands to JavaScript (`#[napi] async fn`, `Env::spawn_future`,
  /// `AsyncBlock`) was dropped before it completed, or the task's deferred was dropped on
  /// another thread.
  TaskDropped,
  /// A user `JsDeferred` (`Env::create_deferred`) was dropped on another thread.
  DeferredDropped,
}

#[cfg(not(target_family = "wasm"))]
impl AbandonReason {
  /// The rejection. On the JavaScript thread.
  fn error(self) -> Error {
    let reason = match self {
      AbandonReason::TaskDropped => TASK_CANCELLED_ERROR,
      AbandonReason::DeferredDropped => DEFERRED_DROPPED_ERROR,
    };
    Error::new(Status::GenericFailure, reason)
  }
}

pub(super) struct DeferredData<Data: ToNapiValue, Resolver: FnOnce(Env) -> Result<Data>> {
  pub(super) outcome: Outcome<Resolver>,
  pub(super) target: SettleTarget,
  /// `None` when the promise's slot keeps the trace reference (see [`DeferredInner::trace`]).
  #[cfg(feature = "deferred_trace")]
  pub(super) trace: Option<DeferredTrace>,
  pub(super) tsfn: sys::napi_threadsafe_function,
  pub(super) finalize_callback: FinalizeCallback,
}

pub(super) extern "C" fn napi_resolve_deferred<
  Data: ToNapiValue,
  Resolver: FnOnce(Env) -> Result<Data>,
>(
  env: sys::napi_env,
  _js_callback: sys::napi_value,
  _context: *mut c_void,
  data: *mut c_void,
) {
  // The item has left the queue, whichever branch below handles it. Release it first so an
  // early return — or a resolver that traps the instance — cannot strand the count.
  #[cfg(target_family = "wasm")]
  release_pending_deferred_settle();

  let deferred_data: Box<DeferredData<Data, Resolver>> = unsafe { Box::from_raw(data.cast()) };

  // A leftover queue item is drained with a null env while the threadsafe function closes during env
  // teardown. There is no promise left to settle, but this item still owns the release of the
  // threadsafe function's thread count (moved here by the settle in `call_tsfn`). Recent Node (its
  // `MaybeDelete` only frees the threadsafe function once the count reaches zero) and emnapi will
  // otherwise leak the threadsafe function, so we must release it here too instead of only on the
  // settle path below. This is safe during the teardown drain: `EmptyQueue` runs this callback
  // without holding the tsfn lock, and while it is closing the release only drops the count — the
  // object is deleted exactly once by the finalize that immediately follows.
  if env.is_null() {
    unsafe {
      sys::napi_release_threadsafe_function(
        deferred_data.tsfn,
        sys::ThreadsafeFunctionReleaseMode::release,
      )
    };
    return;
  }

  settle_deferred::<Data, Resolver>(env, *deferred_data);
}

/// Whether `status`, returned by a settling call, is the refusal of an env that cannot run
/// JavaScript any more (worker terminate, env teardown), not an exception.
fn refused_by_env(env: sys::napi_env, status: sys::napi_status) -> bool {
  matches!(
    status,
    sys::Status::napi_pending_exception | sys::Status::napi_cannot_run_js
  ) && !exception_pending(env)
}

/// `value`, or an error when the handle is empty. A promise cannot be settled with an empty handle:
/// `napi_resolve_deferred` refuses it, and passing it to a function (thenable mode) crashes Node.
fn non_empty(value: sys::napi_value, reason: &str) -> Result<sys::napi_value> {
  if value.is_null() {
    Err(Error::new(Status::InvalidArg, reason))
  } else {
    Ok(value)
  }
}

/// `new Error('Rejection failed')`, for a promise whose own rejection could not be built. `None`
/// when the env cannot make even that.
fn fallback_rejection(env: sys::napi_env) -> Option<sys::napi_value> {
  let message = "Rejection failed";
  let mut raw_message = ptr::null_mut();
  let mut error = ptr::null_mut();
  // An empty `raw_message` makes the second call fail, and `error` stays empty.
  unsafe {
    sys::napi_create_string_utf8(
      env,
      message.as_ptr().cast(),
      message.len() as isize,
      &mut raw_message,
    );
    sys::napi_create_error(env, ptr::null_mut(), raw_message, &mut error);
  }
  (!error.is_null()).then_some(error)
}

/// Settles the promise this deferred owns, releasing the threadsafe function's thread count on
/// the way.
///
/// Reached two ways, doing the same thing both times: dispatched out of the threadsafe-function
/// queue by the host (`napi_resolve_deferred`), or called straight from `call_tsfn` on wasm when
/// the environment cleanup barrier is running on the owning thread and the queue would not be
/// dispatched in time. It must therefore assume nothing about which one it is: `env` is a live
/// environment on the owning thread in both.
pub(super) fn settle_deferred<Data: ToNapiValue, Resolver: FnOnce(Env) -> Result<Data>>(
  env: sys::napi_env,
  deferred_data: DeferredData<Data, Resolver>,
) {
  let target = deferred_data.target;
  let tsfn: sys::napi_threadsafe_function = deferred_data.tsfn;
  // An abandon that rejects goes down the normal settle path below, with an error built here
  // from its tag. The settle-time callback is not in the item (the dropping thread dropped it,
  // unrun), so nothing user-owned runs.
  #[cfg(not(target_family = "wasm"))]
  let mut abandon_rejects = false;
  let resolver = match deferred_data.outcome {
    Outcome::Settle(resolver) => resolver,
    #[cfg(not(target_family = "wasm"))]
    Outcome::Abandon(Some(reason)) => {
      abandon_rejects = true;
      Err(reason.error())
    }
    #[cfg(not(target_family = "wasm"))]
    Outcome::Abandon(None) => {
      // Dropped on this thread with an exception pending, in deferred mode: free the settle state
      // and leave the promise pending, but held by nothing, so it and its awaiters can be
      // collected. The dispatch has a handle scope open.
      #[cfg(feature = "deferred_trace")]
      let trace = deferred_data.trace;
      #[cfg(not(feature = "deferred_trace"))]
      let trace = ();
      abandon_on_js_thread(env, tsfn, target, trace, false);
      ABANDONED_QUEUED.fetch_add(1, Ordering::Relaxed);
      return;
    }
    // Never built on wasm.
    #[cfg(target_family = "wasm")]
    Outcome::Abandon(_) => return,
  };
  let finalize_callback = RwLock::write(&deferred_data.finalize_callback)
    .expect("RwLock Poison")
    .take();
  // Thenable mode keeps the trace reference in the slot: take it back before settling.
  #[cfg(feature = "deferred_trace")]
  let trace = deferred_data.trace.or_else(|| match target {
    SettleTarget::Thenable(promise) => promise.take_extra(env).map(DeferredTrace),
    SettleTarget::Deferred(_) => None,
  });
  let result = resolver
    .and_then(|resolver| resolver(Env::from_raw(env)))
    .and_then(|res| unsafe { ToNapiValue::to_napi_value(env, res) })
    .and_then(|value| non_empty(value, "Resolve deferred value failed"));
  // The resolver or the conversion of its value may have thrown. No settling call succeeds while
  // that exception is pending: take it, and reject with it below, as an `AsyncTask` does.
  let thrown = take_pending_exception(env);
  let result = if thrown.is_some() {
    Err(Error::from_status(Status::PendingException))
  } else {
    result
  };

  let release_tsfn_result = check_status!(
    unsafe {
      sys::napi_release_threadsafe_function(tsfn, sys::ThreadsafeFunctionReleaseMode::release)
    },
    "Release threadsafe function in JsDeferred failed"
  );

  // Every path below makes one settling call, with no exception pending. Never a second one, not
  // even after a failure: Node frees the `napi_deferred` inside the call, also when it then
  // reports a failure. Only a refused call leaves it alone, and that env refuses the next one too.
  match release_tsfn_result.and(result) {
    Ok(value) => {
      // A failure is a refusal, or left an exception pending, which the host reports.
      target.settle(env, true, value);
      #[cfg(feature = "deferred_trace")]
      if let Some(trace) = trace {
        let status = unsafe { sys::napi_delete_reference(env, trace.0) };
        if status != sys::Status::napi_ok && cfg!(debug_assertions) {
          eprintln!(
            "Failed to delete reference in deferred {}",
            Status::from(status)
          );
        }
      }
      if let Some(finalize_callback) = finalize_callback {
        finalize_callback(env);
      }
    }
    Err(e) => {
      let reject = |error| {
        let status = target.settle(env, false, error);
        #[cfg(not(target_family = "wasm"))]
        if abandon_rejects {
          ABANDON_REJECTED.fetch_add(1, Ordering::Relaxed);
        }
        status
      };
      #[cfg(feature = "deferred_trace")]
      let error = match (thrown, trace) {
        // As is: building an `Error` around it can throw again on wasm (see below).
        (Some(thrown), trace) => {
          if let Some(trace) = trace {
            let _ = unsafe { sys::napi_delete_reference(env, trace.0) };
          }
          Ok(thrown)
        }
        (None, Some(trace)) => trace.into_rejected(env, e),
        // No trace: the slot is gone, so the settle below finds nothing to settle.
        (None, None) => unsafe { ToNapiValue::to_napi_value(env, e) },
      };
      // `ToNapiValue for Error` hands back the retained value verbatim and only
      // synthesizes a fresh `Error` when there is nothing to hand back.
      // `JsError::into_value` cannot be used here: it gates the reuse on
      // `napi_is_error`, so a promise rejected with a string, a number or a plain
      // object would settle with a newly created `Error` instead of the value
      // JavaScript actually rejected with.
      #[cfg(not(feature = "deferred_trace"))]
      let error = match thrown {
        Some(thrown) => Ok(thrown),
        None => unsafe { ToNapiValue::to_napi_value(env, e) },
      };
      // Building the rejection can fail: a message longer than a JavaScript string can be, or an
      // exception (on wasm, emnapi defines a property through a JavaScript descriptor object,
      // which a polluted `Object.prototype` (`get`, `set`) makes invalid). The promise must not
      // stay pending for ever: reject with what was thrown, or else with the fallback. An error
      // that was built can leave an exception too, from a setter for its `cause`.
      let error = match take_pending_exception(env) {
        Some(thrown) => Ok(thrown),
        None => error.and_then(|error| non_empty(error, "Build the rejection failed")),
      };

      match error {
        Ok(error) => {
          reject(error);
          if let Some(finalize_callback) = finalize_callback {
            finalize_callback(env);
          }
        }
        Err(err) => {
          if let Some(finalize_callback) = finalize_callback {
            finalize_callback(env);
          }
          // What the callback threw would stop the settling call: reject with it instead.
          let error = take_pending_exception(env).or_else(|| fallback_rejection(env));
          if let Some(error) = error {
            let status = reject(error);
            // An env that cannot run JavaScript refuses the call. That is expected, and it
            // happens once per promise in flight: say nothing.
            if cfg!(debug_assertions) && !refused_by_env(env, status) {
              eprintln!("Failed to reject deferred: {err:?}");
            }
          }
        }
      }
    }
  }
  // Settled, refused or failed: the slot goes. A kept outcome stays for `then` (or the sweep).
  target.release(env);
  #[cfg(not(target_family = "wasm"))]
  if abandon_rejects {
    // Entered with no exception pending (see above), so one pending now came from the calls
    // above. Left pending, Node would report it as uncaught.
    let _ = take_pending_exception(env);
  }
}
