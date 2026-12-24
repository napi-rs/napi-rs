use std::ffi::CStr;
use std::ptr;

use super::{
  reference::{ErrorRef, ERROR_VALUE_KEY},
  Error,
};
use crate::{sys, Status, Unknown};

/// How many `cause` links [`Error::from_unknown_without_coercion`] follows.
///
/// `cause` chains are user data and may be cyclic, so the walk has to be
/// bounded. Eight links is far past anything a human writes and keeps the
/// captured error small.
pub(super) const MAX_CAUSE_DEPTH: usize = 8;

/// How many prototypes a property lookup walks before giving up.
///
/// Ordinary prototype chains are short and acyclic, but a `Proxy` can return a
/// fresh object from its `getPrototypeOf` trap every time, so the walk needs a
/// bound of its own.
const MAX_PROTOTYPE_DEPTH: usize = 32;

/// Body of [`Error::from_unknown_without_coercion`], carrying the remaining
/// `cause` budget so the chain can be captured without unbounded recursion.
pub(super) fn error_without_coercion(value: Unknown<'_>, cause_budget: usize) -> Error {
  Error {
    status: Status::GenericFailure,
    reason: owned_reason_without_coercion(value),
    cause: cause_without_coercion(value, cause_budget),
    maybe_ref: retain_value_without_coercion(value),
  }
}

/// Retains `value` so it can be handed back to JavaScript unchanged.
///
/// `napi_create_reference` only accepts objects, functions, and symbols before
/// Node-API 10, so the value is stashed as a plain data property on a private
/// holder object and the holder is what gets referenced. [`ErrorRef::indirect`]
/// records that reads have to unwrap it.
fn retain_value_without_coercion(value: Unknown<'_>) -> Option<std::sync::Arc<ErrorRef>> {
  let env = value.0.env;
  let mut holder = ptr::null_mut();
  if unsafe { sys::napi_create_object(env, &mut holder) } != sys::Status::napi_ok {
    clear_pending_exception(env);
    return None;
  }
  let properties = [sys::napi_property_descriptor {
    utf8name: ERROR_VALUE_KEY.as_ptr().cast(),
    name: ptr::null_mut(),
    method: None,
    getter: None,
    setter: None,
    value: value.0.value,
    attributes: sys::PropertyAttributes::default,
    data: ptr::null_mut(),
  }];
  let status =
    unsafe { sys::napi_define_properties(env, holder, properties.len(), properties.as_ptr()) };
  if status != sys::Status::napi_ok {
    clear_pending_exception(env);
    return None;
  }
  let mut reference = ptr::null_mut();
  if unsafe { sys::napi_create_reference(env, holder, 1, &mut reference) } != sys::Status::napi_ok {
    clear_pending_exception(env);
    return None;
  }
  Some(std::sync::Arc::new(ErrorRef::new_indirect(reference, env)))
}

/// Best-effort [`Error::reason`] for [`Error::from_unknown_without_coercion`],
/// derived without coercing anything and without running any JavaScript: the
/// `message` read below goes through a descriptor lookup and refuses to invoke a
/// `get message()` accessor. See [`Error::from_unknown_without_coercion`].
fn owned_reason_without_coercion(value: Unknown<'_>) -> String {
  let env = value.0.env;
  if is_error_without_coercion(value) {
    return data_property_without_get(env, value.0.value, c"message")
      .and_then(|message| owned_string_without_coercion(env, message))
      .unwrap_or_else(|| "JavaScript Error".to_owned());
  }
  // A string primitive is its own message; reading it is a plain copy, not a
  // coercion, so `throw 'boom'` still surfaces as `"boom"` on the Rust side.
  owned_string_without_coercion(env, value.0.value).unwrap_or_default()
}

/// Best-effort [`Error::cause`] for [`Error::from_unknown_without_coercion`],
/// read with the same descriptor discipline as the reason: a `get cause()`
/// accessor is detected and left alone rather than invoked.
///
/// The chain is followed for at most `budget` more links, so a cyclic `cause`
/// chain terminates instead of recursing until the stack runs out.
fn cause_without_coercion(value: Unknown<'_>, budget: usize) -> Option<Box<Error>> {
  if budget == 0 {
    return None;
  }
  let env = value.0.env;
  // Only objects and functions can carry an own `cause`; asking for a
  // descriptor on anything else throws a `TypeError`.
  if !matches!(
    type_without_coercion(env, value.0.value)?,
    sys::ValueType::napi_object | sys::ValueType::napi_function
  ) {
    return None;
  }
  let raw_cause = data_property_without_get(env, value.0.value, c"cause")?;
  // An absent `cause`, and an explicit `cause: undefined` or `cause: null`, all
  // mean "no cause" — the same rule `extract_error_cause` applies.
  if matches!(
    type_without_coercion(env, raw_cause)?,
    sys::ValueType::napi_undefined | sys::ValueType::napi_null
  ) {
    return None;
  }
  let cause = unsafe { Unknown::from_raw_unchecked(env, raw_cause) };
  Some(Box::new(error_without_coercion(cause, budget - 1)))
}

/// `napi_is_error` without the `check_status!` machinery: a failure here means
/// the value simply is not treated as an `Error`.
fn is_error_without_coercion(value: Unknown<'_>) -> bool {
  let env = value.0.env;
  let mut is_error = false;
  if unsafe { sys::napi_is_error(env, value.0.value, &mut is_error) } != sys::Status::napi_ok {
    clear_pending_exception(env);
    return false;
  }
  is_error
}

/// `napi_typeof`, reporting a failure as `None` instead of a status.
fn type_without_coercion(
  env: sys::napi_env,
  value: sys::napi_value,
) -> Option<sys::napi_valuetype> {
  let mut value_type = -1;
  if unsafe { sys::napi_typeof(env, value, &mut value_type) } != sys::Status::napi_ok {
    clear_pending_exception(env);
    return None;
  }
  Some(value_type)
}

#[cfg(not(feature = "noop"))]
thread_local! {
  // Counts invocations of the probe object's accessor getter, so
  // `probe_get_own_property_descriptor` can prove the candidate descriptor
  // reader did not fall back to a `[[Get]]`. Thread-local because the probe
  // runs synchronously on the registering env's own thread, from the call into
  // the candidate to the check of the count, so the getter it counts runs there
  // too.
  static PROBE_ACCESSOR_HITS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// Native getter installed on the probe object's `accessor` property. A
/// specification-conforming `Reflect.getOwnPropertyDescriptor` reports the
/// accessor without invoking it; anything that lands here reads properties
/// with a `[[Get]]` instead, which is exactly the behavior the capture path
/// must never trigger.
#[cfg(not(feature = "noop"))]
unsafe extern "C" fn probe_accessor_getter(
  env: sys::napi_env,
  _info: sys::napi_callback_info,
) -> sys::napi_value {
  PROBE_ACCESSOR_HITS.with(|hits| hits.set(hits.get().saturating_add(1)));
  let mut undefined = ptr::null_mut();
  if unsafe { sys::napi_get_undefined(env, &mut undefined) } != sys::Status::napi_ok {
    return ptr::null_mut();
  }
  undefined
}

/// Behavioral sanity probe for the `getOwnPropertyDescriptor` candidate
/// resolved at registration: exercises it against a freshly created object of
/// known shape and accepts it only if it behaves like the intrinsic.
///
/// **Why a behavioral check and not provenance:** provenance cannot be
/// established through Node-API at all. There is no descriptor-read primitive
/// (`napi_get_own_property_descriptor` does not exist through Node-API 10), no
/// non-`[[Get]]` read of the global, no fresh-realm primitive
/// (`napi_run_script` evaluates in the same, already-patched realm), no proxy
/// detection, and no pristine reference to `napi_strict_equals` against —
/// obtaining one is the very problem. Any "is this native code" check via
/// `Function.prototype.toString` is itself a call through a patchable callable.
/// So the candidate is *trusted the way the module's own exports are trusted*:
/// code that runs before the addon loads sits inside the addon's trust boundary
/// — it can wrap `require`, replace the loader, or interpose every export — and
/// no addon can defend against it. What this probe adds is a *defined moment of
/// failure* for a candidate that is broken (a buggy shim, a crude interposer):
/// it is caught here, at registration, and the env degrades to an empty
/// reason/cause permanently instead of invoking the impostor during every
/// capture. A sophisticated adversary that passes the probe and misbehaves
/// later is inside the pre-load trust boundary, exactly like one that patched
/// the module exports themselves.
///
/// The probe object is created with `napi_create_object` +
/// `napi_define_properties`, which construct the object directly — its shape
/// cannot be interposed from JavaScript. Three calls are made:
///
/// * `gopd(probe, "data")` must yield a descriptor whose own `value` is
///   strict-equal to the sentinel;
/// * `gopd(probe, "accessor")` must yield a descriptor with an own `get` and
///   **no** own `value`, and the native getter must not have run;
/// * `gopd(probe, "missing")` must yield `undefined`.
///
/// Reading `value` off a returned descriptor object may run user code when the
/// candidate is hostile enough to return a proxy — acceptable here: the probe
/// runs at registration, the same defined moment as the `[[Get]]` of `Reflect`
/// itself, never mid-capture, and any misbehavior (a throw, a wrong shape)
/// fails the probe.
#[cfg(not(feature = "noop"))]
fn probe_get_own_property_descriptor(
  env: sys::napi_env,
  reflect: sys::napi_value,
  get_own_property_descriptor: sys::napi_value,
) -> bool {
  let create_string = |key: &CStr| -> Option<sys::napi_value> {
    let bytes = key.to_bytes();
    let mut value = ptr::null_mut();
    if unsafe {
      sys::napi_create_string_utf8(env, bytes.as_ptr().cast(), bytes.len() as isize, &mut value)
    } != sys::Status::napi_ok
    {
      clear_pending_exception(env);
      return None;
    }
    Some(value)
  };
  let Some(sentinel) = create_string(c"napi-rs reflect probe") else {
    return false;
  };
  let mut probe = ptr::null_mut();
  if unsafe { sys::napi_create_object(env, &mut probe) } != sys::Status::napi_ok {
    clear_pending_exception(env);
    return false;
  }
  let properties = [
    sys::napi_property_descriptor {
      utf8name: c"data".as_ptr().cast(),
      name: ptr::null_mut(),
      method: None,
      getter: None,
      setter: None,
      value: sentinel,
      attributes: sys::PropertyAttributes::default,
      data: ptr::null_mut(),
    },
    sys::napi_property_descriptor {
      utf8name: c"accessor".as_ptr().cast(),
      name: ptr::null_mut(),
      method: None,
      getter: Some(probe_accessor_getter),
      setter: None,
      value: ptr::null_mut(),
      attributes: sys::PropertyAttributes::default,
      data: ptr::null_mut(),
    },
  ];
  if unsafe { sys::napi_define_properties(env, probe, properties.len(), properties.as_ptr()) }
    != sys::Status::napi_ok
  {
    clear_pending_exception(env);
    return false;
  }
  let call_candidate = |key: &CStr| -> Option<sys::napi_value> {
    let key_value = create_string(key)?;
    let args = [probe, key_value];
    let mut descriptor = ptr::null_mut();
    if unsafe {
      sys::napi_call_function(
        env,
        reflect,
        get_own_property_descriptor,
        args.len(),
        args.as_ptr(),
        &mut descriptor,
      )
    } != sys::Status::napi_ok
    {
      clear_pending_exception(env);
      return None;
    }
    Some(descriptor)
  };
  let has_own = |object: sys::napi_value, key: &CStr| -> Option<bool> {
    let key_value = create_string(key)?;
    let mut result = false;
    if unsafe { sys::napi_has_own_property(env, object, key_value, &mut result) }
      != sys::Status::napi_ok
    {
      clear_pending_exception(env);
      return None;
    }
    Some(result)
  };
  let hits_before = PROBE_ACCESSOR_HITS.with(|hits| hits.get());

  // A data property must come back as a descriptor whose own `value` is the
  // sentinel, verbatim.
  let Some(descriptor) = call_candidate(c"data") else {
    return false;
  };
  if type_without_coercion(env, descriptor) != Some(sys::ValueType::napi_object) {
    return false;
  }
  if has_own(descriptor, c"value") != Some(true) {
    return false;
  }
  let mut reported = ptr::null_mut();
  if unsafe { sys::napi_get_named_property(env, descriptor, c"value".as_ptr(), &mut reported) }
    != sys::Status::napi_ok
  {
    clear_pending_exception(env);
    return false;
  }
  let mut is_sentinel = false;
  if unsafe { sys::napi_strict_equals(env, reported, sentinel, &mut is_sentinel) }
    != sys::Status::napi_ok
  {
    clear_pending_exception(env);
    return false;
  }
  if !is_sentinel {
    return false;
  }

  // An accessor property must be *described*, never *read*: an own `get`, no
  // own `value`, and the native getter untouched.
  let Some(descriptor) = call_candidate(c"accessor") else {
    return false;
  };
  if type_without_coercion(env, descriptor) != Some(sys::ValueType::napi_object) {
    return false;
  }
  if has_own(descriptor, c"value") != Some(false) {
    return false;
  }
  if has_own(descriptor, c"get") != Some(true) {
    return false;
  }

  // A missing property must yield `undefined`, not a fabricated descriptor.
  let Some(descriptor) = call_candidate(c"missing") else {
    return false;
  };
  if type_without_coercion(env, descriptor) != Some(sys::ValueType::napi_undefined) {
    return false;
  }

  PROBE_ACCESSOR_HITS.with(|hits| hits.get()) == hits_before
}

/// Resolves and caches the env's `Reflect` / `Reflect.getOwnPropertyDescriptor`
/// pair. Called from `napi_register_module_v1`, once per env registration, on
/// the env's own thread.
///
/// This performs the one deliberate `[[Get]]` of `Reflect` off the global
/// object — at module load, a defined moment — so that
/// [`Error::from_unknown_without_coercion`] never has to touch the patchable
/// global mid-capture. A `Reflect` that is missing, not an object, or without a
/// callable `getOwnPropertyDescriptor` leaves the cache empty and every capture
/// on this env degrades to an empty reason/cause.
///
/// **Trust boundary.** What this cache holds is whatever
/// `globalThis.Reflect.getOwnPropertyDescriptor` resolved to when the addon
/// loaded. Code that ran *before* the addon loaded can have replaced it, and
/// that replacement is then invoked during capture. This is accepted
/// deliberately, because it is not a defensible line: a pre-load adversary
/// already owns the addon's entire surface (it can wrap `require`, interpose
/// every export, or patch the module loader), and Node-API offers no
/// alternative — no descriptor-read primitive, no non-`[[Get]]` global access,
/// no fresh-realm escape hatch, and no pristine reference to compare against
/// (see [`probe_get_own_property_descriptor`]). Omitting `reason`/`cause`
/// entirely would not close that boundary; it would only take fidelity away
/// from every non-adversarial user. What *is* enforced is behavior: the
/// resolved candidate must pass a registration-time sanity probe against an
/// object whose shape JavaScript cannot interpose, so a broken or crudely
/// hostile replacement is dropped at a defined moment — the env then degrades
/// to an empty reason/cause permanently, and the impostor is never invoked
/// during capture. The retained value itself never depends on any of this.
///
/// Best effort: any failure clears the pending exception and leaves `env`
/// without a cache. The cache lives in `env`'s own registration record
/// (`registration`, from `env_registration::begin`), so every load of the addon
/// keeps its own pair, and the record's env cleanup hook deletes the reference
/// at teardown. That hook is added through emnapi's shim on wasm, so the cache
/// works the same on `wasm32-wasip1` and `wasm32-wasip1-threads`:
/// `napi_get_global`, `napi_get_named_property` and `napi_create_reference` (on
/// an object) are all implemented by emnapi.
#[cfg(not(feature = "noop"))]
pub(crate) fn cache_reflect_intrinsics_for_env(
  env: sys::napi_env,
  registration: crate::bindgen_runtime::env_registration::RegistrationId,
) {
  let mut global = ptr::null_mut();
  if unsafe { sys::napi_get_global(env, &mut global) } != sys::Status::napi_ok {
    clear_pending_exception(env);
    return;
  }
  let mut reflect = ptr::null_mut();
  if unsafe { sys::napi_get_named_property(env, global, c"Reflect".as_ptr(), &mut reflect) }
    != sys::Status::napi_ok
  {
    clear_pending_exception(env);
    return;
  }
  if type_without_coercion(env, reflect) != Some(sys::ValueType::napi_object) {
    return;
  }
  let mut get_own_property_descriptor = ptr::null_mut();
  if unsafe {
    sys::napi_get_named_property(
      env,
      reflect,
      c"getOwnPropertyDescriptor".as_ptr(),
      &mut get_own_property_descriptor,
    )
  } != sys::Status::napi_ok
  {
    clear_pending_exception(env);
    return;
  }
  if type_without_coercion(env, get_own_property_descriptor) != Some(sys::ValueType::napi_function)
  {
    return;
  }
  // Registration-time sanity probe: only a candidate that behaves like the
  // intrinsic on an object of known, non-interposable shape is cached. A
  // failing candidate is dropped here — this env then has no cache, so its
  // captures degrade to an empty reason/cause — rather than being invoked
  // during every capture.
  if !probe_get_own_property_descriptor(env, reflect, get_own_property_descriptor) {
    return;
  }
  // Pin both behind one reference: a holder object whose own data properties
  // are the pair, exactly the `ERROR_VALUE_KEY` retention pattern.
  let mut holder = ptr::null_mut();
  if unsafe { sys::napi_create_object(env, &mut holder) } != sys::Status::napi_ok {
    clear_pending_exception(env);
    return;
  }
  let properties = [
    sys::napi_property_descriptor {
      utf8name: c"Reflect".as_ptr().cast(),
      name: ptr::null_mut(),
      method: None,
      getter: None,
      setter: None,
      value: reflect,
      attributes: sys::PropertyAttributes::default,
      data: ptr::null_mut(),
    },
    sys::napi_property_descriptor {
      utf8name: c"getOwnPropertyDescriptor".as_ptr().cast(),
      name: ptr::null_mut(),
      method: None,
      getter: None,
      setter: None,
      value: get_own_property_descriptor,
      attributes: sys::PropertyAttributes::default,
      data: ptr::null_mut(),
    },
  ];
  if unsafe { sys::napi_define_properties(env, holder, properties.len(), properties.as_ptr()) }
    != sys::Status::napi_ok
  {
    clear_pending_exception(env);
    return;
  }
  let mut reference = ptr::null_mut();
  if unsafe { sys::napi_create_reference(env, holder, 1, &mut reference) } != sys::Status::napi_ok {
    clear_pending_exception(env);
    return;
  }
  // The record keeps the reference and deletes it at `env`'s teardown. If the
  // record is already gone, nothing would delete it, so drop it now.
  if !crate::bindgen_runtime::env_registration::set_reflect_intrinsics(registration, reference) {
    let _ = unsafe { sys::napi_delete_reference(env, reference) };
    clear_pending_exception(env);
  }
}

/// Resolves the env's **cached** `Reflect.getOwnPropertyDescriptor`, returning
/// it together with the `Reflect` object to call it on.
///
/// Node-API exposes no descriptor read of its own, so the only way to inspect a
/// property without triggering its getter is to go through the language. The
/// pair is resolved once per env, at module registration
/// ([`cache_reflect_intrinsics_for_env`]), because reading `Reflect` off the
/// global object is itself a `[[Get]]`: `globalThis.Reflect` is configurable,
/// user code can redefine it as an accessor, and a per-capture read would run
/// that accessor — arbitrary user code, free to reenter the addon or hang —
/// mid-unwind, which is precisely what this path exists to avoid.
///
/// This inverts an earlier per-call design. That design's concern was
/// *staleness* — "caching only changes when a patch is observed" — but the
/// threat model that matters here is *reentrancy during capture*, and the
/// load-time cache ends it: after registration, capture never touches the
/// global again, so a later patch cannot inject code into the capture path at
/// all (a strictly stronger property than observing the patch late).
///
/// `None` — an env with no usable cache, because `Reflect` was missing or
/// unusable at registration, the env never registered this addon, its teardown
/// already ran, or the build cannot observe teardown (on wasm below Node-API
/// 3) — makes the capture degrade to an empty reason/cause. It never falls back
/// to a `[[Get]]`. The lookup is by `env`, so several loads of the addon on one
/// thread each read their own pair.
///
/// Reading the pair back off the private holder is safe: both are its own
/// **data** properties on an ordinary object that never escaped to JavaScript,
/// so `napi_get_named_property` finds them without walking the prototype chain
/// or running user code.
fn reflect_get_own_property_descriptor(
  env: sys::napi_env,
) -> Option<(sys::napi_value, sys::napi_value)> {
  let holder = crate::bindgen_runtime::env_registration::reflect_intrinsics(env)?;
  let mut holder_value = ptr::null_mut();
  if unsafe { sys::napi_get_reference_value(env, holder, &mut holder_value) }
    != sys::Status::napi_ok
  {
    clear_pending_exception(env);
    return None;
  }
  if holder_value.is_null() {
    return None;
  }
  let mut reflect = ptr::null_mut();
  if unsafe { sys::napi_get_named_property(env, holder_value, c"Reflect".as_ptr(), &mut reflect) }
    != sys::Status::napi_ok
  {
    clear_pending_exception(env);
    return None;
  }
  let mut get_own_property_descriptor = ptr::null_mut();
  if unsafe {
    sys::napi_get_named_property(
      env,
      holder_value,
      c"getOwnPropertyDescriptor".as_ptr(),
      &mut get_own_property_descriptor,
    )
  } != sys::Status::napi_ok
  {
    clear_pending_exception(env);
    return None;
  }
  if type_without_coercion(env, get_own_property_descriptor) != Some(sys::ValueType::napi_function)
  {
    return None;
  }
  Some((reflect, get_own_property_descriptor))
}

/// Reads `object[key]` as a **data** property, without performing a `[[Get]]`.
///
/// `napi_get_named_property` would run a `get key()` accessor — arbitrary user
/// code, executed while an error is unwinding, which is precisely what
/// [`Error::from_unknown_without_coercion`] exists to avoid. Instead the
/// prototype chain is walked with `napi_get_prototype` and each link is asked
/// for an own descriptor via `Reflect.getOwnPropertyDescriptor`:
///
/// * a **data** descriptor contributes its `value` and ends the walk;
/// * an **accessor** descriptor ends the walk with `None` — it shadows anything
///   further up the chain, and it is *not* invoked;
/// * no descriptor means "not an own property here", so the walk continues.
///
/// Reading `value` back off the descriptor is safe: `getOwnPropertyDescriptor`
/// returns a freshly created ordinary object, so `napi_has_own_property` and
/// `napi_get_named_property` on it cannot reach user code — `has_own` in
/// particular is immune to `Object.prototype` pollution.
///
/// A `Proxy` does run its `getOwnPropertyDescriptor` and `getPrototypeOf` traps.
/// Nothing can interrogate a proxy without waking it up.
fn data_property_without_get(
  env: sys::napi_env,
  object: sys::napi_value,
  key: &CStr,
) -> Option<sys::napi_value> {
  let (reflect, get_own_property_descriptor) = reflect_get_own_property_descriptor(env)?;

  let key_bytes = key.to_bytes();
  let mut key_value = ptr::null_mut();
  if unsafe {
    sys::napi_create_string_utf8(
      env,
      key_bytes.as_ptr().cast(),
      key_bytes.len() as isize,
      &mut key_value,
    )
  } != sys::Status::napi_ok
  {
    clear_pending_exception(env);
    return None;
  }
  let mut value_key = ptr::null_mut();
  if unsafe { sys::napi_create_string_utf8(env, c"value".as_ptr(), 5, &mut value_key) }
    != sys::Status::napi_ok
  {
    clear_pending_exception(env);
    return None;
  }

  let mut current = object;
  for _ in 0..MAX_PROTOTYPE_DEPTH {
    let args = [current, key_value];
    let mut descriptor = ptr::null_mut();
    if unsafe {
      sys::napi_call_function(
        env,
        reflect,
        get_own_property_descriptor,
        args.len(),
        args.as_ptr(),
        &mut descriptor,
      )
    } != sys::Status::napi_ok
    {
      clear_pending_exception(env);
      return None;
    }

    if type_without_coercion(env, descriptor)? == sys::ValueType::napi_object {
      let mut is_data_descriptor = false;
      if unsafe { sys::napi_has_own_property(env, descriptor, value_key, &mut is_data_descriptor) }
        != sys::Status::napi_ok
      {
        clear_pending_exception(env);
        return None;
      }
      if !is_data_descriptor {
        // An accessor descriptor. Stop here without calling the getter.
        return None;
      }
      let mut property = ptr::null_mut();
      if unsafe { sys::napi_get_named_property(env, descriptor, c"value".as_ptr(), &mut property) }
        != sys::Status::napi_ok
      {
        clear_pending_exception(env);
        return None;
      }
      return Some(property);
    }

    // Not an own property of `current`; continue up the prototype chain.
    let mut prototype = ptr::null_mut();
    if unsafe { sys::napi_get_prototype(env, current, &mut prototype) } != sys::Status::napi_ok {
      clear_pending_exception(env);
      return None;
    }
    if !matches!(
      type_without_coercion(env, prototype)?,
      sys::ValueType::napi_object | sys::ValueType::napi_function
    ) {
      // End of the chain (`null`).
      return None;
    }
    current = prototype;
  }
  None
}

/// Whether `value` is a native error whose `name` data property, own or inherited, is
/// `"EvalError"`. Reads it as [`data_property_without_get`] does, so no getter runs, and
/// `napi_is_error` rules out a `Proxy` first, so no trap runs either. `false` when it cannot
/// tell. Must be called with no exception pending.
pub(crate) fn is_eval_error_without_get(env: sys::napi_env, value: sys::napi_value) -> bool {
  let mut is_error = false;
  if unsafe { sys::napi_is_error(env, value, &mut is_error) } != sys::Status::napi_ok || !is_error {
    return false;
  }
  data_property_without_get(env, value, c"name")
    .and_then(|name| owned_string_without_coercion(env, name))
    .is_some_and(|name| name == "EvalError")
}

/// Copies `value` into an owned `String` when — and only when — it is already a
/// JavaScript string. Returns `None` for every other value type instead of
/// coercing it.
fn owned_string_without_coercion(env: sys::napi_env, value: sys::napi_value) -> Option<String> {
  if type_without_coercion(env, value)? != sys::ValueType::napi_string {
    return None;
  }

  let mut len = 0;
  if unsafe { sys::napi_get_value_string_utf8(env, value, ptr::null_mut(), 0, &mut len) }
    != sys::Status::napi_ok
  {
    clear_pending_exception(env);
    return None;
  }

  // `+= 1` for the NUL terminator `napi_get_value_string_utf8` writes after the string bytes
  len += 1;
  let mut bytes: Vec<u8> = Vec::with_capacity(len);

  let mut written_byte_count = 0;
  let status = unsafe {
    sys::napi_get_value_string_utf8(
      env,
      value,
      bytes.as_mut_ptr().cast(),
      len,
      &mut written_byte_count,
    )
  };
  if status != sys::Status::napi_ok {
    clear_pending_exception(env);
    return None;
  }

  debug_assert!(written_byte_count < len);
  // SAFETY: `napi_get_value_string_utf8` initialized the first `written_byte_count` bytes,
  // followed by a NUL terminator, so `written_byte_count < len`
  unsafe { bytes.set_len(written_byte_count) };

  // SAFETY: `napi_get_value_string_utf8` only writes valid UTF-8, and `bytes` holds the whole
  // string, so it does not end partway through a multi-byte character
  Some(unsafe { String::from_utf8_unchecked(bytes) })
}

/// Drops any exception a failed N-API call left pending.
///
/// The non-coercing capture path deliberately ignores failures — a hostile
/// `get message()` must not become the reported error — but it must not hand a
/// poisoned environment back to the caller either.
fn clear_pending_exception(env: sys::napi_env) {
  let mut is_pending = false;
  if unsafe { sys::napi_is_exception_pending(env, &mut is_pending) } != sys::Status::napi_ok
    || !is_pending
  {
    return;
  }
  let mut exception = ptr::null_mut();
  let _ = unsafe { sys::napi_get_and_clear_last_exception(env, &mut exception) };
}
