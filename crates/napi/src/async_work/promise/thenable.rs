use std::ptr;
use std::sync::atomic::Ordering;

use super::counters::{RESOLVERS_RELEASED, WRAPPERS_COMPILED};
use super::slots::{with_slots, Handle, Slot, SlotState};
#[cfg(all(doc, feature = "napi4"))]
use super::DetachedPromise;
#[cfg(doc)]
use super::{conclude, SettleMode};
use super::{exception_pending, take_pending_exception, Settlement};
use crate::bindgen_runtime::env_registration::PromiseWrapper;
use crate::{check_status, sys, Error, Result, Status};

/// Own property of the thenable that carries its [`Handle`].
const HANDLE_KEY: &std::ffi::CStr = c"handle";
/// Own property of a kept outcome's holder object.
const VALUE_KEY: &std::ffi::CStr = c"value";

/// What [`ThenableSettler::settle`] found in its slot.
enum Observed {
  Waiting,
  Resolvers(sys::napi_ref, sys::napi_ref),
  /// Already settled or kept (or the slot is unreachable).
  Settled,
}

/// The thenable state of one promise ([`SettleMode::Thenable`]). Dropping it releases what it
/// holds, settled or not, so every path that ends an `AsyncWork` — normal settlement, a
/// settlement refused during teardown, a failed create/queue, a cancellation — frees it.
pub(in crate::async_work) struct ThenableSettler {
  pub(super) env: sys::napi_env,
  pub(super) handle: Option<Handle>,
  /// Whether the promise's `then` job was queued in JavaScript (the promise was made). Until
  /// then, a freed slot's index is reused at once: no job carries its handle.
  pub(super) then_queued: bool,
}

impl ThenableSettler {
  /// Settles the promise once, in thenable mode. Returns the raw status of the settling call,
  /// so the caller can tell a refusal (teardown, pending exception) from success.
  pub(super) fn settle(&mut self, settlement: &Settlement) -> sys::napi_status {
    let Some(handle) = self.handle else {
      return sys::Status::napi_generic_failure;
    };
    let (value, fulfill) = match *settlement {
      Settlement::Fulfill(value) => (value, true),
      Settlement::Reject(value) => (value, false),
    };
    let env = self.env;
    let state = with_slots(
      |slots| match slots.get_mut(handle, env).map(|slot| &slot.state) {
        Some(SlotState::Waiting) => Observed::Waiting,
        Some(&SlotState::Resolvers { resolve, reject }) => Observed::Resolvers(resolve, reject),
        Some(SlotState::Kept { .. }) | None => Observed::Settled,
      },
    )
    .unwrap_or(Observed::Settled);
    match state {
      // `then` was called: settle through the promise's own resolving function.
      Observed::Resolvers(resolve, reject) => {
        let status = call_resolving_function(env, if fulfill { resolve } else { reject }, value);
        if status == sys::Status::napi_ok {
          self.release();
        }
        status
      }
      // `then` has not been called yet: keep the outcome for it, if JavaScript can still run.
      Observed::Waiting => keep_outcome(env, handle, fulfill, value),
      Observed::Settled => sys::Status::napi_generic_failure,
    }
  }

  pub(super) fn release(&mut self) {
    let Some(handle) = self.handle.take() else {
      return;
    };
    let env = self.env;
    let then_queued = self.then_queued;
    let mut extra = ptr::null_mut();
    let resolvers = with_slots(|slots| {
      let slot = slots.get_mut(handle, env)?;
      match slot.state {
        // Settled or not, `then` has run and will not run again.
        SlotState::Resolvers { resolve, reject } => {
          extra = slots.remove(handle, false).extra;
          Some((resolve, reject))
        }
        // Nothing to settle any more; a `then` that still comes finds no slot, gives the index
        // back and does nothing else.
        SlotState::Waiting => {
          extra = slots.remove(handle, then_queued).extra;
          None
        }
        // The kept outcome now waits for `then` alone (or for env teardown).
        SlotState::Kept { .. } => {
          slot.owned = false;
          None
        }
      }
    })
    .flatten();
    if !extra.is_null() {
      unsafe { sys::napi_delete_reference(env, extra) };
    }
    if let Some((resolve, reject)) = resolvers {
      // No `NAPI_PREAMBLE` on Node or emnapi: legal while the env refuses to run JavaScript
      // and while an exception is pending. The completion callback that drops this runs before
      // the env is freed.
      unsafe {
        sys::napi_delete_reference(env, resolve);
        sys::napi_delete_reference(env, reject);
      }
      RESOLVERS_RELEASED.fetch_add(1, Ordering::Relaxed);
    }
  }
}

impl Drop for ThenableSettler {
  fn drop(&mut self) {
    self.release();
  }
}

/// `function(value)` with `undefined` as `this`, where `function` is behind `reference`.
fn call_resolving_function(
  env: sys::napi_env,
  reference: sys::napi_ref,
  value: sys::napi_value,
) -> sys::napi_status {
  let mut function = ptr::null_mut();
  let status = unsafe { sys::napi_get_reference_value(env, reference, &mut function) };
  if status != sys::Status::napi_ok {
    return status;
  }
  if function.is_null() {
    // Strong references (refcount 1) cannot be collected; nothing else can empty them.
    return sys::Status::napi_generic_failure;
  }
  call_with_undefined_this(env, function, value)
}

fn call_with_undefined_this(
  env: sys::napi_env,
  function: sys::napi_value,
  value: sys::napi_value,
) -> sys::napi_status {
  let mut undefined = ptr::null_mut();
  let status = unsafe { sys::napi_get_undefined(env, &mut undefined) };
  if status != sys::Status::napi_ok {
    return status;
  }
  unsafe { sys::napi_call_function(env, undefined, function, 1, &value, ptr::null_mut()) }
}

/// Keeps the outcome of a task that finished before its promise's `then` was called.
///
/// Refused — with the status `napi_call_function` would have given — when the env cannot run
/// JavaScript: `then` can then never be called, and [`conclude`] treats it as teardown.
/// `napi_strict_equals` is the probe because it has a `NAPI_PREAMBLE` (Node and emnapi) and
/// runs no JavaScript.
fn keep_outcome(
  env: sys::napi_env,
  handle: Handle,
  fulfill: bool,
  value: sys::napi_value,
) -> sys::napi_status {
  let mut equal = false;
  let status = unsafe { sys::napi_strict_equals(env, value, value, &mut equal) };
  if status != sys::Status::napi_ok {
    return status;
  }
  // A plain object holds the value: references to primitives need Node-API 10.
  let mut holder = ptr::null_mut();
  let status = unsafe { sys::napi_create_object(env, &mut holder) };
  if status != sys::Status::napi_ok {
    return status;
  }
  let status = define_own_data_property(env, holder, VALUE_KEY, value);
  if status != sys::Status::napi_ok {
    return status;
  }
  let mut holder_ref = ptr::null_mut();
  let status = unsafe { sys::napi_create_reference(env, holder, 1, &mut holder_ref) };
  if status != sys::Status::napi_ok {
    return status;
  }
  let kept = with_slots(|slots| match slots.get_mut(handle, env) {
    Some(slot) if matches!(slot.state, SlotState::Waiting) => {
      slot.state = SlotState::Kept {
        fulfill,
        holder: holder_ref,
      };
      true
    }
    _ => false,
  })
  .unwrap_or(false);
  if !kept {
    unsafe { sys::napi_delete_reference(env, holder_ref) };
    return sys::Status::napi_generic_failure;
  }
  sys::Status::napi_ok
}

/// Defines `object[key] = value` as an own data property: an accessor or a setter on the
/// prototype chain is never consulted (`napi_set_named_property` would call it).
pub(super) fn define_own_data_property(
  env: sys::napi_env,
  object: sys::napi_value,
  key: &std::ffi::CStr,
  value: sys::napi_value,
) -> sys::napi_status {
  let descriptor = data_property(key, value);
  unsafe { sys::napi_define_properties(env, object, 1, &descriptor) }
}

fn data_property(key: &std::ffi::CStr, value: sys::napi_value) -> sys::napi_property_descriptor {
  sys::napi_property_descriptor {
    utf8name: key.as_ptr(),
    name: ptr::null_mut(),
    method: None,
    getter: None,
    setter: None,
    value,
    // All three attributes send Node to its `CreateDataProperty` fast path, which still defines
    // an own property and never consults the prototype chain. Nothing else holds the object.
    attributes: sys::PropertyAttributes::writable
      | sys::PropertyAttributes::enumerable
      | sys::PropertyAttributes::configurable,
    data: ptr::null_mut(),
  }
}

/// Reads `object[key]` where `key` is an own data property this module defined: no prototype
/// lookup, no user code.
fn own_data_property(
  env: sys::napi_env,
  object: sys::napi_value,
  key: &std::ffi::CStr,
) -> Option<sys::napi_value> {
  let mut value = ptr::null_mut();
  (unsafe { sys::napi_get_named_property(env, object, key.as_ptr(), &mut value) }
    == sys::Status::napi_ok
    && !value.is_null())
  .then_some(value)
}

/// The thenable's `then`, shared by every task of an env. The promise's resolve job calls it
/// with the thenable as `this` and the promise's resolving functions, which are kept in the
/// task's slot. A slot that already holds the task's outcome is settled right here instead.
unsafe extern "C" fn thenable_then(
  env: sys::napi_env,
  info: sys::napi_callback_info,
) -> sys::napi_value {
  let mut argc = 2;
  let mut argv = [ptr::null_mut(); 2];
  let mut this = ptr::null_mut();
  if unsafe {
    sys::napi_get_cb_info(
      env,
      info,
      &mut argc,
      argv.as_mut_ptr(),
      &mut this,
      ptr::null_mut(),
    )
  } != sys::Status::napi_ok
    || argc < 2
  {
    return ptr::null_mut();
  }
  let Some(handle) = thenable_handle(env, this) else {
    return ptr::null_mut();
  };
  let kept = with_slots(|slots| {
    // The slot was freed before this job ran: the index it reserved is free now.
    if slots.retire(handle, env) {
      return None;
    }
    let slot = slots.get_mut(handle, env)?;
    match slot.state {
      SlotState::Waiting => {
        let mut resolve = ptr::null_mut();
        let mut reject = ptr::null_mut();
        // `napi_create_reference` runs no JavaScript, so the borrow may stay held.
        unsafe {
          if sys::napi_create_reference(env, argv[0], 1, &mut resolve) != sys::Status::napi_ok {
            return None;
          }
          if sys::napi_create_reference(env, argv[1], 1, &mut reject) != sys::Status::napi_ok {
            sys::napi_delete_reference(env, resolve);
            return None;
          }
        }
        slot.state = SlotState::Resolvers { resolve, reject };
        None
      }
      // Called again: the first call already took the resolving functions.
      SlotState::Resolvers { .. } => None,
      SlotState::Kept { fulfill, holder } => {
        // Settle below, outside the borrow. A task that still owns the slot stops caring once
        // its outcome is kept, so the slot goes now either way.
        let extra = slots.remove(handle, false).extra;
        Some((fulfill, holder, extra))
      }
    }
  })
  .flatten();
  if let Some((fulfill, holder, extra)) = kept {
    if !extra.is_null() {
      unsafe { sys::napi_delete_reference(env, extra) };
    }
    let mut holder_value = ptr::null_mut();
    if unsafe { sys::napi_get_reference_value(env, holder, &mut holder_value) }
      == sys::Status::napi_ok
      && !holder_value.is_null()
    {
      if let Some(value) = own_data_property(env, holder_value, VALUE_KEY) {
        // A resolving function never throws; anything pending afterwards came from elsewhere
        // and propagates to the job, which ignores it once the promise is settled.
        call_with_undefined_this(env, argv[if fulfill { 0 } else { 1 }], value);
      }
    }
    unsafe { sys::napi_delete_reference(env, holder) };
  }
  ptr::null_mut()
}

fn thenable_handle(env: sys::napi_env, thenable: sys::napi_value) -> Option<Handle> {
  let mut value_type = sys::ValueType::napi_undefined;
  if unsafe { sys::napi_typeof(env, thenable, &mut value_type) } != sys::Status::napi_ok
    || value_type != sys::ValueType::napi_object
  {
    return None;
  }
  let handle = own_data_property(env, thenable, HANDLE_KEY)?;
  let mut number = 0.0;
  if unsafe { sys::napi_get_value_double(env, handle, &mut number) } != sys::Status::napi_ok {
    return None;
  }
  Handle::from_f64(number)
}

/// The `then` function of `env`: `cached`, the one in the env's registration record, or one
/// created and cached on first use. A fresh one when there is no record to keep it in (wasm
/// below Node-API 3, an env that never registered this addon).
fn then_function(env: sys::napi_env, cached: Option<sys::napi_ref>) -> Result<sys::napi_value> {
  if let Some(reference) = cached {
    let mut function = ptr::null_mut();
    if unsafe { sys::napi_get_reference_value(env, reference, &mut function) }
      == sys::Status::napi_ok
      && !function.is_null()
    {
      return Ok(function);
    }
  }
  let mut function = ptr::null_mut();
  check_status!(
    unsafe {
      sys::napi_create_function(
        env,
        c"then".as_ptr().cast(),
        4,
        Some(thenable_then),
        ptr::null_mut(),
        &mut function,
      )
    },
    "Create promise thenable failed in async_work::run"
  )?;
  let mut reference = ptr::null_mut();
  if unsafe { sys::napi_create_reference(env, function, 1, &mut reference) } == sys::Status::napi_ok
    && !crate::bindgen_runtime::env_registration::set_promise_then(env, reference)
  {
    unsafe { sys::napi_delete_reference(env, reference) };
  }
  Ok(function)
}

/// `{ then, handle }` as own data properties.
fn create_thenable(
  env: sys::napi_env,
  handle: Handle,
  cached_then: Option<sys::napi_ref>,
) -> Result<sys::napi_value> {
  let then = then_function(env, cached_then)?;
  let mut number = ptr::null_mut();
  check_status!(
    unsafe { sys::napi_create_double(env, handle.to_f64(), &mut number) },
    "Create promise thenable failed in async_work::run"
  )?;
  let mut thenable = ptr::null_mut();
  check_status!(
    unsafe { sys::napi_create_object(env, &mut thenable) },
    "Create promise thenable failed in async_work::run"
  )?;
  let properties = [
    data_property(c"then", then),
    data_property(HANDLE_KEY, number),
  ];
  check_status!(
    unsafe { sys::napi_define_properties(env, thenable, properties.len(), properties.as_ptr()) },
    "Create promise thenable failed in async_work::run"
  )?;
  Ok(thenable)
}

/// Source of the env's promise wrapper (see the module docs). The promise of the inner `async`
/// function is the task's promise: the engine resolves it with the object that function returns,
/// so it reads `then` (an own data property, which the object literal defines) and queues the job
/// that calls it, as `napi_resolve_deferred` with the same thenable does. The keys must equal
/// `then` and [`HANDLE_KEY`].
///
/// The object literal is built in the outer, plain function, not in the `async` body. Near the
/// stack limit, building it can throw a `RangeError` (V8 checks the stack while it copies the
/// literal). In an `async` body that error rejects the promise, and the call still returns
/// `napi_ok`, so the task would run with a promise already rejected. In the plain function it is
/// thrown before any promise exists, and [`create_wrapped`] sees it. The `async` body only
/// returns its argument, which does not check the stack.
///
/// The script is strict, so `CallSite.getFunction()` gives a promise hook neither function.
const PROMISE_WRAPPER_SOURCE: &str =
  "'use strict';(() => { const settle = async (thenable) => thenable; return (then, handle) => settle({ then, handle }) })()";

/// The env's promise wrapper: the one in its registration record, or one compiled now and kept
/// there. `None` when there is none to use for this task; the caller then takes the deferred
/// path.
pub(super) fn promise_wrapper(
  env: sys::napi_env,
  cached: PromiseWrapper,
) -> Option<sys::napi_value> {
  match cached {
    PromiseWrapper::Ready(reference) => {
      let mut function = ptr::null_mut();
      (unsafe { sys::napi_get_reference_value(env, reference, &mut function) }
        == sys::Status::napi_ok
        && !function.is_null())
      .then_some(function)
    }
    PromiseWrapper::Unavailable => None,
    PromiseWrapper::Unset => compile_promise_wrapper(env),
  }
}

/// Compiles the env's promise wrapper and keeps it in the env's record. `None` when it could not
/// be compiled. Only a failure that will happen again (the host blocks code generation, so
/// compiling threw an `EvalError`) is remembered; any other one (a refusal, a termination, a
/// `RangeError` near the stack limit) leaves the next task to try again.
#[cold]
fn compile_promise_wrapper(env: sys::napi_env) -> Option<sys::napi_value> {
  use crate::bindgen_runtime::env_registration;

  // An exception pending now is not ours to clear, and would make the compile fail for a
  // reason unrelated to the host.
  if exception_pending(env) {
    return None;
  }
  let mut source = ptr::null_mut();
  if unsafe {
    sys::napi_create_string_utf8(
      env,
      PROMISE_WRAPPER_SOURCE.as_ptr().cast(),
      PROMISE_WRAPPER_SOURCE.len() as isize,
      &mut source,
    )
  } != sys::Status::napi_ok
  {
    return None;
  }
  let mut function = ptr::null_mut();
  if unsafe { sys::napi_run_script(env, source, &mut function) } != sys::Status::napi_ok {
    // Nothing was pending before the compile, so what is pending now is what it threw.
    if let Some(thrown) = take_pending_exception(env) {
      if crate::error::is_eval_error_without_get(env, thrown) {
        env_registration::set_promise_wrapper(env, PromiseWrapper::Unavailable);
      }
    }
    return None;
  }
  let mut value_type = sys::ValueType::napi_undefined;
  if unsafe { sys::napi_typeof(env, function, &mut value_type) } != sys::Status::napi_ok
    || value_type != sys::ValueType::napi_function
  {
    // The script ran but gave no function: the host would answer the same every time.
    env_registration::set_promise_wrapper(env, PromiseWrapper::Unavailable);
    return None;
  }
  WRAPPERS_COMPILED.fetch_add(1, Ordering::Relaxed);
  let mut reference = ptr::null_mut();
  if unsafe { sys::napi_create_reference(env, function, 1, &mut reference) } == sys::Status::napi_ok
    && !env_registration::set_promise_wrapper(env, PromiseWrapper::Ready(reference))
  {
    unsafe { sys::napi_delete_reference(env, reference) };
  }
  Some(function)
}

/// Thenable mode with the env's promise wrapper: the promise is made by one call, and nothing
/// native is allocated before it. If the env refuses that call (it started tearing down), only
/// the slot is left, and dropping the settler frees it.
///
/// `Ok(None)` tells the caller to make this one promise from a deferred instead, the way it did
/// before the wrapper existed: when an exception is already pending (not ours to clear; the
/// deferred path refuses it the same way), when the slot table cannot be used, or when the call
/// threw. A call into JavaScript can throw a `RangeError` near the stack limit where
/// `napi_create_promise` does not, and the wrapper throws it before any promise exists (see
/// [`PROMISE_WRAPPER_SOURCE`]). That exception is the call's own, so it is cleared, and the
/// promise does not depend on how much stack is left.
///
/// `owned` is `true` for a task, whose settler always comes back to the slot, and `false` for a
/// [`DetachedPromise`], whose slot the env-teardown sweep frees.
pub(super) fn create_wrapped(
  env: sys::napi_env,
  wrapper: sys::napi_value,
  cached_then: Option<sys::napi_ref>,
  owned: bool,
) -> Result<Option<(sys::napi_value, ThenableSettler)>> {
  if exception_pending(env) {
    return Ok(None);
  }
  let handle = with_slots(|slots| {
    slots.insert(Slot {
      env,
      owned,
      state: SlotState::Waiting,
      extra: ptr::null_mut(),
    })
  });
  let Some(handle) = handle else {
    return Ok(None);
  };
  // Dropping the settler on an error below frees the slot.
  let mut settler = ThenableSettler {
    env,
    handle: Some(handle),
    then_queued: false,
  };
  let then = then_function(env, cached_then)?;
  let mut args = [then, ptr::null_mut()];
  check_status!(
    unsafe { sys::napi_create_double(env, handle.to_f64(), &mut args[1]) },
    "Create promise thenable failed in async_work::run"
  )?;
  let mut undefined = ptr::null_mut();
  check_status!(
    unsafe { sys::napi_get_undefined(env, &mut undefined) },
    "Create promise failed in async_work::run"
  )?;
  let mut promise = ptr::null_mut();
  let status = unsafe {
    sys::napi_call_function(
      env,
      undefined,
      wrapper,
      args.len(),
      args.as_ptr(),
      &mut promise,
    )
  };
  if status == sys::Status::napi_ok {
    // The promise exists, and its `then` job is queued.
    settler.then_queued = true;
    return Ok(Some((promise, settler)));
  }
  // Nothing was pending before the call, so a pending exception is what the call threw.
  if take_pending_exception(env).is_some() {
    return Ok(None);
  }
  // Refused: the env cannot run JavaScript any more, and would refuse a deferred too.
  Err(Error::new(
    Status::from(status),
    "Create promise failed in async_work::run".to_owned(),
  ))
}

/// Settles `deferred` right away with a thenable whose `then` hands the promise's resolving
/// functions to the returned settler. Only used without a promise wrapper (see the module docs).
pub(super) fn create_thenable_settler(
  env: sys::napi_env,
  deferred: sys::napi_deferred,
  cached_then: Option<sys::napi_ref>,
) -> Result<ThenableSettler> {
  let handle = with_slots(|slots| {
    slots.insert(Slot {
      env,
      owned: true,
      state: SlotState::Waiting,
      extra: ptr::null_mut(),
    })
  });
  // Dropping the settler on an error below frees the slot.
  let mut settler = ThenableSettler {
    env,
    handle,
    then_queued: false,
  };
  let thenable = match handle {
    Some(handle) => create_thenable(env, handle, cached_then),
    None => Err(Error::new(
      Status::GenericFailure,
      "Promise state unavailable in async_work::run".to_owned(),
    )),
  };
  let status = match thenable {
    Ok(thenable) => unsafe { sys::napi_resolve_deferred(env, deferred, thenable) },
    Err(err) => {
      // The promise is never handed out; settling frees its deferred while the env allows.
      let mut undefined = ptr::null_mut();
      unsafe {
        if sys::napi_get_undefined(env, &mut undefined) == sys::Status::napi_ok {
          sys::napi_resolve_deferred(env, deferred, undefined);
        }
      }
      return Err(err);
    }
  };
  check_status!(
    status,
    "Resolve promise with thenable failed in async_work::run"
  )?;
  // Resolved with the thenable: its `then` job is queued.
  settler.then_queued = true;
  Ok(settler)
}
