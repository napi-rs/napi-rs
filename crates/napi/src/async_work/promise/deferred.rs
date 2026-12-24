use std::ptr;

#[cfg(all(feature = "napi4", not(target_family = "wasm")))]
use super::thenable::define_own_data_property;
#[cfg(doc)]
use super::SettleMode;
use super::Settlement;
use crate::raw::{exception_pending, take_pending_exception};
use crate::sys;

/// The deferred of a promise settled at completion ([`SettleMode::Deferred`]). Dropping it
/// settles nothing: a deferred nobody settled stays with the env, as before #3689. Deferred mode
/// is only picked where that env dies with its process or realm.
pub(in crate::async_work) struct DeferredSettler {
  pub(super) env: sys::napi_env,
  /// `None` once a settling call ran: Node frees the deferred inside that call.
  pub(super) deferred: Option<sys::napi_deferred>,
  /// The env refused a settling call because it cannot run JavaScript any more.
  pub(super) refused: bool,
}

impl DeferredSettler {
  pub(super) fn settle(&mut self, settlement: &Settlement) -> sys::napi_status {
    let Some(deferred) = self.deferred.take() else {
      return sys::Status::napi_generic_failure;
    };
    let status = unsafe {
      match *settlement {
        Settlement::Fulfill(value) => sys::napi_resolve_deferred(self.env, deferred, value),
        Settlement::Reject(value) => sys::napi_reject_deferred(self.env, deferred, value),
      }
    };
    // `NAPI_PREAMBLE` refused before the deferred was touched (Node and emnapi). Node also
    // returns `napi_pending_exception` AFTER it freed the deferred when the call caught an
    // exception (`delete deferred_ref`, then `GET_RETURN_STATUS`). `conclude` clears
    // exceptions before calling, so an exception pending now came from inside the call: then
    // the deferred is gone.
    if matches!(
      status,
      sys::Status::napi_pending_exception | sys::Status::napi_cannot_run_js
    ) && !exception_pending(self.env)
    {
      self.deferred = Some(deferred);
      self.refused = true;
    }
    status
  }

  /// Resolves a deferred nobody settled with `undefined`, so it is freed. Skipped after a
  /// refusal: the env is going away and would refuse again. A pending exception is set aside
  /// and thrown again afterwards.
  pub(super) fn discard(&mut self) {
    if self.deferred.is_none() || self.refused {
      return;
    }
    let env = self.env;
    let pending = take_pending_exception(env);
    let mut undefined = ptr::null_mut();
    if unsafe { sys::napi_get_undefined(env, &mut undefined) } == sys::Status::napi_ok {
      let _ = self.settle(&Settlement::Fulfill(undefined));
    }
    if let Some(exception) = pending {
      unsafe { sys::napi_throw(env, exception) };
    }
  }
}

/// Frees the `napi_deferred` of a promise whose `JsDeferred` was dropped unsettled. On its env's
/// JavaScript thread, with the env live; `deferred` must never be settled again.
///
/// A `napi_deferred` is a strong handle to the promise, freed only by `napi_resolve_deferred` or
/// `napi_reject_deferred`, so it pins the promise and everything that awaits it until the process
/// exits. This resolves it with `{ then }`, `then` an own data property holding a native function
/// that does nothing: the engine reads `then` without a getter and queues a job that calls it,
/// which never calls the resolving functions. The promise stays pending (its awaiters never
/// resume or throw) and nothing holds it any more. No user code runs and no exception is
/// reported. When the env refuses (an exception pending, or teardown), nothing is freed, as
/// before.
#[cfg(all(feature = "napi4", not(target_family = "wasm")))]
pub(crate) fn release_deferred_pending(env: sys::napi_env, deferred: sys::napi_deferred) {
  // Never touch an exception that is not ours.
  if exception_pending(env) {
    return;
  }
  let mut then = ptr::null_mut();
  let mut thenable = ptr::null_mut();
  let made = unsafe {
    sys::napi_create_function(
      env,
      c"".as_ptr().cast(),
      0,
      Some(inert_then),
      ptr::null_mut(),
      &mut then,
    )
  } == sys::Status::napi_ok
    && unsafe { sys::napi_create_object(env, &mut thenable) } == sys::Status::napi_ok
    && define_own_data_property(env, thenable, c"then", then) == sys::Status::napi_ok;
  if made {
    // Exactly once, status ignored: the call frees the deferred even when it fails, and a refused
    // call frees nothing (as before).
    unsafe { sys::napi_resolve_deferred(env, deferred, thenable) };
  }
  // None was pending above: any exception now is from these calls.
  let _ = take_pending_exception(env);
}

/// The `then` of [`release_deferred_pending`]: reads nothing, calls nothing.
#[cfg(all(feature = "napi4", not(target_family = "wasm")))]
unsafe extern "C" fn inert_then(
  _env: sys::napi_env,
  _info: sys::napi_callback_info,
) -> sys::napi_value {
  ptr::null_mut()
}
