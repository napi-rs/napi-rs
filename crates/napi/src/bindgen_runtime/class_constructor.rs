//! The native constructor of the `#[napi]` classes, and instances that get their value later.
//!
//! A factory creates the object first and wraps its value then, so the constructor in Rust has to be
//! skipped for that object. It should run for every other one: the class can be a JavaScript
//! subclass or a wrapper, whose code can create more objects.
//!
//! Up to version 3.18, a factory call skipped the constructor of every `impl`, until another call
//! ended. Code can depend on the empty objects. So a constructor that fails still leaves its object
//! empty, and a factory that gets one of the other objects back replaces its value.

use std::cell::Cell;
use std::ffi::c_void;
use std::num::NonZeroUsize;
use std::ptr;

#[cfg(all(feature = "napi8", not(target_family = "wasm")))]
use super::validate_type_tag;
#[cfg(feature = "napi5")]
use super::ObjectFinalize;
use super::{MaybeTypeTag, RefEntry, REFERENCE_MAP};
#[cfg(not(feature = "noop"))]
use crate::raw::{exception_pending, named_property, take_pending_exception};
use crate::sys;

thread_local! {
  #[doc(hidden)]
  /// The generated constructor of an `impl` returns early while this is set, and so does `noop`.
  /// The generated constructor of a struct does not read it.
  pub static ___CALL_FROM_FACTORY: Cell<bool> = const { Cell::new(false) };
  static STATE: Cell<State> = const { Cell::new(State::Idle) };
  static LAST_REPLACEABLE: Cell<NonZeroUsize> = const { Cell::new(NonZeroUsize::MIN) };
}

/// How many prototypes of an object are compared. With a proxy, there can always be one more.
#[cfg(not(feature = "noop"))]
const MAX_PROTOTYPE_DEPTH: usize = 1024;

#[derive(Clone, Copy)]
enum State {
  /// Every `new` creates an ordinary object.
  Idle,
  /// A factory call waits for its object.
  Waiting(FactoryCall),
  /// The constructor of another object runs during a factory call.
  #[cfg_attr(feature = "noop", allow(dead_code))]
  OtherObject,
}

#[cfg_attr(feature = "noop", allow(dead_code))]
#[derive(Clone, Copy)]
struct FactoryCall {
  class: sys::napi_value,
  /// The object of `new class()` was created.
  has_object: bool,
  /// An object that inherits from `class.prototype` was created.
  has_instance: bool,
  /// The first call without `new` on an object that inherits from `class.prototype` came.
  has_call: bool,
  /// Another call ended while this one was waiting.
  ran_another: bool,
}

/// `new class()`, but the object has no value, so that the caller can wrap one.
pub(crate) unsafe fn new_empty_instance(
  env: sys::napi_env,
  class: sys::napi_value,
  instance: &mut sys::napi_value,
) -> sys::napi_status {
  // The constructor of a subclass can call a factory.
  let mut outer = STATE.replace(State::Waiting(FactoryCall {
    class,
    has_object: false,
    has_instance: false,
    has_call: false,
    ran_another: false,
  }));
  let status = unsafe { sys::napi_new_instance(env, class, 0, ptr::null_mut(), instance) };
  if let State::Waiting(call) = &mut outer {
    call.ran_another = true;
  }
  STATE.set(outer);
  status
}

/// A new id if the value that a constructor is about to wrap is one that a factory can replace later.
pub(crate) fn take_replaceable() -> Option<NonZeroUsize> {
  match STATE.get() {
    State::OtherObject => STATE.set(State::Idle),
    // The generated constructor of a struct runs in this state, too. Without `napi5`, a value leaks
    // when it is replaced, so the factory fails instead.
    State::Waiting(_) if cfg!(feature = "napi5") => {}
    _ => return None,
  }
  let id = LAST_REPLACEABLE.get().checked_add(1)?;
  LAST_REPLACEABLE.set(id);
  Some(id)
}

/// Removes the value of `object` if it is a replaceable `T`. It still lives as long as the object,
/// because an iterator, a `Reference` or a running `async fn` can use it.
pub(crate) unsafe fn remove_replaceable_value<T: MaybeTypeTag>(
  env: sys::napi_env,
  object: sys::napi_value,
) -> bool {
  let mut value = ptr::null_mut();
  if unsafe { sys::napi_unwrap(env, object, &mut value) } != sys::Status::napi_ok {
    return false;
  }
  let is_replaceable = entry_of(value).is_some_and(|entry| entry.replaceable.is_some());
  #[cfg(all(feature = "napi8", not(target_family = "wasm")))]
  let is_type = || unsafe { validate_type_tag(env, object, &T::type_tag(), "") }.is_ok();
  #[cfg(not(all(feature = "napi8", not(target_family = "wasm"))))]
  let is_type = || super::check_class_identity_strict::<T>(value, std::any::type_name::<T>).is_ok();
  is_replaceable
    && is_type()
    && unsafe { sys::napi_remove_wrap(env, object, &mut value) } == sys::Status::napi_ok
}

/// The finalizer of a replaceable value. `napi_wrap` does not get it, because `napi_remove_wrap` would
/// cancel it, but only in some versions of Node.js. `id` is the one in the entry of the value.
#[cfg(feature = "napi5")]
pub(crate) unsafe extern "C" fn finalize_replaceable_value<T: ObjectFinalize>(
  env: sys::napi_env,
  value: *mut c_void,
  id: *mut c_void,
) {
  // `[Symbol.dispose]()` finalizes the value itself, and its address can be in use again.
  let is_alive = entry_of(value).is_some_and(|entry| {
    !entry.disposed
      && entry
        .replaceable
        .is_some_and(|other| other.get() == id as usize)
  });
  if is_alive {
    unsafe { super::raw_finalize_unchecked::<T>(env, value, ptr::null_mut()) };
  }
}

fn entry_of(value: *mut c_void) -> Option<RefEntry> {
  REFERENCE_MAP.with(|cell| cell.borrow_mut(|map| map.get(&value).copied()))
}

/// The native constructor of every `#[napi]` class. Its data is the generated constructor or
/// [`noop`].
#[cfg(not(feature = "noop"))]
pub(crate) unsafe extern "C" fn class_constructor(
  env: sys::napi_env,
  info: sys::napi_callback_info,
) -> sys::napi_value {
  let mut this = ptr::null_mut();
  let mut data = ptr::null_mut();
  let status = unsafe {
    sys::napi_get_cb_info(
      env,
      info,
      ptr::null_mut(),
      ptr::null_mut(),
      &mut this,
      &mut data,
    )
  };
  if status != sys::Status::napi_ok {
    return ptr::null_mut();
  }
  let constructor = unsafe { std::mem::transmute::<*mut c_void, crate::Callback>(data) };
  let state = STATE.get();
  let State::Waiting(mut call) = state else {
    // Objects that the arguments of an `OtherObject` create are other objects, too.
    let result = unsafe { constructor(env, info) };
    STATE.set(state);
    return result;
  };

  // Not an object for a call without `new`. `this` is then an object that exists already, for example
  // the one of the factory.
  let mut new_target = ptr::null_mut();
  unsafe { sys::napi_get_new_target(env, info, &mut new_target) };
  let is_new = is_object(env, new_target);
  // A proxy can create objects when `class.prototype` is read.
  STATE.set(State::Idle);
  let stays_empty = match is_new {
    true => call.is_object(env, this, new_target),
    false => call.is_first_call(env, this),
  };
  STATE.set(State::Waiting(call));
  if stays_empty {
    return ptr::null_mut();
  }

  // Only the generated constructor of a struct does something here.
  let outer = ___CALL_FROM_FACTORY.replace(true);
  let mut result = unsafe { constructor(env, info) };
  let is_skipped = !is_new && !call.ran_another;
  if !is_skipped && !exception_pending(env) && !has_value(env, this) {
    ___CALL_FROM_FACTORY.set(false);
    STATE.set(State::OtherObject);
    result = unsafe { constructor(env, info) };
    STATE.set(State::Waiting(call));
    if !call.ran_another {
      // For example, a subclass passes on an argument that a factory call does not have.
      take_pending_exception(env);
    }
  }
  ___CALL_FROM_FACTORY.set(outer);
  result
}

#[cfg(not(feature = "noop"))]
impl FactoryCall {
  /// Whether a constructor that was called with `new` creates the object of `new class()`.
  ///
  /// When `class` is a proxy or another wrapper that does not pass on `new.target`, it probably is the
  /// first one that inherits from `class.prototype`.
  fn is_object(
    &mut self,
    env: sys::napi_env,
    object: sys::napi_value,
    new_target: sys::napi_value,
  ) -> bool {
    if self.has_object {
      return false;
    }
    if strict_equals(env, new_target, self.class) {
      self.has_object = true;
    } else {
      // `instanceof` can depend on properties that an object does not have before its constructor ran.
      let Some(prototype) =
        prototype_of(env, self.class).filter(|it| is_in_prototype_chain(env, *it, object))
      else {
        return false;
      };
      // emnapi returns the native class instead of `new.target`.
      self.has_object = cfg!(target_family = "wasm")
        && prototype_of(env, new_target)
          .is_none_or(|native| !strict_equals(env, native, prototype));
    }
    self.has_object || !std::mem::replace(&mut self.has_instance, true)
  }

  /// Whether this is the first call without `new` that can come from a subclass that is a function,
  /// for example `Class.call(this)`.
  fn is_first_call(&mut self, env: sys::napi_env, object: sys::napi_value) -> bool {
    if self.has_call {
      return false;
    }
    self.has_call = prototype_of(env, self.class)
      .is_some_and(|prototype| is_in_prototype_chain(env, prototype, object));
    self.has_call
  }
}

/// The generated constructor of a class without one.
#[cfg(not(feature = "noop"))]
pub(crate) unsafe extern "C" fn noop(
  env: sys::napi_env,
  _info: sys::napi_callback_info,
) -> sys::napi_value {
  if !___CALL_FROM_FACTORY.get() {
    unsafe {
      sys::napi_throw_error(
        env,
        ptr::null_mut(),
        c"Class contains no `constructor`, can not new it!".as_ptr(),
      );
    }
  }
  ptr::null_mut()
}

/// `class.prototype`, or `None` when it is not an object.
#[cfg(not(feature = "noop"))]
fn prototype_of(env: sys::napi_env, class: sys::napi_value) -> Option<sys::napi_value> {
  let prototype = named_property(env, class, c"prototype");
  if prototype.is_none() {
    // `class` can be a proxy.
    take_pending_exception(env);
  }
  prototype.filter(|prototype| is_object(env, *prototype))
}

#[cfg(not(feature = "noop"))]
fn has_value(env: sys::napi_env, object: sys::napi_value) -> bool {
  unsafe { sys::napi_unwrap(env, object, &mut ptr::null_mut()) == sys::Status::napi_ok }
}

/// `prototype.isPrototypeOf(object)`, but `false` when a proxy throws or the chain has no end.
#[cfg(not(feature = "noop"))]
fn is_in_prototype_chain(
  env: sys::napi_env,
  prototype: sys::napi_value,
  mut object: sys::napi_value,
) -> bool {
  for _ in 0..MAX_PROTOTYPE_DEPTH {
    let mut next = ptr::null_mut();
    // emnapi runs the `getPrototypeOf` trap of a proxy.
    if unsafe { sys::napi_get_prototype(env, object, &mut next) } != sys::Status::napi_ok {
      take_pending_exception(env);
      return false;
    }
    if strict_equals(env, next, prototype) {
      return true;
    }
    if !is_object(env, next) {
      return false;
    }
    object = next;
  }
  false
}

/// `false` for an empty handle.
#[cfg(not(feature = "noop"))]
fn strict_equals(env: sys::napi_env, a: sys::napi_value, b: sys::napi_value) -> bool {
  let mut is_same = false;
  unsafe { sys::napi_strict_equals(env, a, b, &mut is_same) };
  is_same
}

/// Whether `value` is an object or a function. `false` for an empty handle.
#[cfg(not(feature = "noop"))]
fn is_object(env: sys::napi_env, value: sys::napi_value) -> bool {
  let mut value_type = sys::ValueType::napi_undefined;
  unsafe { sys::napi_typeof(env, value, &mut value_type) };
  matches!(
    value_type,
    sys::ValueType::napi_object | sys::ValueType::napi_function
  )
}
