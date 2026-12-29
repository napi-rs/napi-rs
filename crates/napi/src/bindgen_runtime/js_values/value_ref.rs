use std::cell::{Cell, LazyCell};
use std::ffi::c_void;
use std::hash::BuildHasherDefault;
use std::num::NonZeroUsize;
use std::ops::{Deref, DerefMut};
use std::ptr;
use std::sync::{Arc, Weak};

use nohash_hasher::NoHashHasher;

use crate::{
  bindgen_runtime::{
    check_class_identity, ClassId, FromNapiValue, MaybeTypeTag, PersistedPerInstanceHashMap,
    ToNapiValue,
  },
  check_status, Env, Error, Result, Status,
};

pub(crate) type RefInformation = (
  /* wrapped_value */ *mut c_void,
  /* napi_ref */ crate::sys::napi_ref,
  /* finalize_callback */ *const Cell<*mut dyn FnOnce()>,
);

/// A `REFERENCE_MAP` entry.
#[derive(Clone, Copy)]
pub(crate) struct RefEntry {
  pub(crate) info: RefInformation,
  /// The class wrapped at this address, see `class_identity.rs`.
  #[cfg_attr(all(feature = "napi8", not(target_family = "wasm")), allow(dead_code))]
  pub(crate) class_id: ClassId,
  /// Set when `[Symbol.dispose]()` detaches the JS wrapper while active borrows,
  /// `ClassInstance` pins, or `Reference<T>` handles defer destruction.
  pub(crate) disposed: bool,
  /// Set when the constructor of the object ran during a factory call, see `class_constructor.rs`.
  pub(crate) replaceable: Option<NonZeroUsize>,
}

#[allow(clippy::not_unsafe_ptr_arg_deref)]
pub(crate) fn add_ref(
  env: crate::sys::napi_env,
  t: *mut c_void,
  value: RefInformation,
  class_id: ClassId,
  replaceable: Option<NonZeroUsize>,
) {
  REFERENCE_MAP.with(|cell| {
    cell.borrow_mut(|map| {
      let entry = RefEntry {
        info: value,
        class_id,
        disposed: false,
        replaceable,
      };
      if let Some(RefEntry {
        info: (_, previous_ref, previous_rc),
        ..
      }) = map.insert(t, entry)
      {
        unsafe { Arc::from_raw(previous_rc) };
        unsafe { crate::sys::napi_delete_reference(env, previous_ref) };
      }
    })
  });
}

thread_local! {
  pub(crate) static REFERENCE_MAP: LazyCell<
    PersistedPerInstanceHashMap<*mut c_void, RefEntry, BuildHasherDefault<NoHashHasher<usize>>>,
  > = LazyCell::new(Default::default);
}

/// The entry of the value that a `Reference` or a `WeakReference` was created for.
///
/// At the end of an environment, the finalizer of the object can run while they still exist. It
/// removes the entry and deletes the `napi_ref`, and another object can use the address then.
fn referenced_entry<T>(
  value: *mut T,
  finalize_callbacks: *const Cell<*mut dyn FnOnce()>,
) -> Option<RefEntry> {
  REFERENCE_MAP
    .try_with(|cell| cell.borrow_mut(|map| map.get(&value.cast()).copied()))
    .ok()
    .flatten()
    .filter(|entry| ptr::addr_eq(entry.info.2, finalize_callbacks))
}

/// Create a [`napi_ref`](https://nodejs.org/api/n-api.html#napi_ref) from `Class` instance.
///
/// Unref the [`napi_ref`](https://nodejs.org/api/n-api.html#napi_ref) when the `Reference` is dropped.
///
/// The `Reference` is `Sync` when the `T` is `Sync`.
/// It's not `Send` because of the `drop` of the `Reference` must be called in the same thread as the `Reference` is created.
pub struct Reference<T: 'static> {
  raw: *mut T,
  napi_ref: crate::sys::napi_ref,
  env: *mut c_void,
  // the finalize callbacks can only be written with the `Env` passed in
  // So we can use `Cell` rather than `AtomicPtr` here
  finalize_callbacks: Arc<Cell<*mut dyn FnOnce()>>,
}

unsafe impl<T: Sync> Sync for Reference<T> {}

impl<T> Drop for Reference<T> {
  fn drop(&mut self) {
    if referenced_entry(self.raw, Arc::as_ptr(&self.finalize_callbacks)).is_none() {
      return;
    }
    let mut ref_count = 0;
    let status = unsafe {
      crate::sys::napi_reference_unref(
        self.env as crate::sys::napi_env,
        self.napi_ref,
        &mut ref_count,
      )
    };
    debug_assert!(
      status == crate::sys::Status::napi_ok,
      "Reference unref failed, status code: {}",
      crate::Status::from(status)
    );
    // The entry has the other one.
    if Arc::strong_count(&self.finalize_callbacks) == 2
      && crate::bindgen_runtime::is_disposable_class::<T>()
    {
      crate::bindgen_runtime::release_disposable_ref_count(
        self.env as crate::sys::napi_env,
        self.raw.cast(),
      );
    }
  }
}

impl<T: 'static> Reference<T> {
  #[doc(hidden)]
  #[allow(clippy::not_unsafe_ptr_arg_deref)]
  pub fn add_ref(env: crate::sys::napi_env, t: *mut c_void, value: RefInformation) {
    // Callers outside the runtime may not pass the wrapped class as `T`, so no
    // class is recorded and the class check accepts the entry.
    add_ref(env, t, value, Default::default(), None);
  }

  #[doc(hidden)]
  pub unsafe fn from_value_ptr(t: *mut c_void, env: crate::sys::napi_env) -> Result<Self> {
    // Reject a pointer wrapped for another class on builds without type tags
    // (#3608). On napi8 native this only rejects the sentinel of a disposed
    // `#[napi(disposable)]` instance.
    check_class_identity::<T>(t, std::any::type_name::<T>)?;
    if let Some(RefEntry {
      info: (wrapped_value, napi_ref, finalize_callbacks_ptr),
      disposed,
      ..
    }) = REFERENCE_MAP.with(|cell| cell.borrow_mut(|map| map.get(&t).copied()))
    {
      if disposed {
        let name = crate::bindgen_runtime::disposable_class_js_name::<T>()
          .map(|s| s.trim_end_matches('\0'))
          .unwrap_or_else(std::any::type_name::<T>);
        return Err(Error::new(
          Status::InvalidArg,
          format!("Instance of `{name}` has already been disposed"),
        ));
      }
      let mut ref_count = 0;
      check_status!(
        unsafe { crate::sys::napi_reference_ref(env, napi_ref, &mut ref_count) },
        "Failed to ref napi reference"
      )?;
      let finalize_callbacks_raw = unsafe { Arc::from_raw(finalize_callbacks_ptr) };
      let finalize_callbacks = finalize_callbacks_raw.clone();
      // Leak the raw finalize callbacks
      let _ = Arc::into_raw(finalize_callbacks_raw);
      Ok(Self {
        raw: wrapped_value.cast(),
        napi_ref,
        env: env.cast(),
        finalize_callbacks,
      })
    } else {
      Err(Error::new(
        Status::InvalidArg,
        format!("Class for Type {t:?} not found"),
      ))
    }
  }
}

impl<T: 'static> ToNapiValue for Reference<T> {
  unsafe fn to_napi_value(env: crate::sys::napi_env, val: Self) -> Result<crate::sys::napi_value> {
    let mut result = ptr::null_mut();
    check_status!(
      unsafe { crate::sys::napi_get_reference_value(env, val.napi_ref, &mut result) },
      "Failed to get reference value"
    )?;
    Ok(result)
  }
}

impl<T: 'static + MaybeTypeTag> FromNapiValue for Reference<T> {
  unsafe fn from_napi_value(
    env: crate::sys::napi_env,
    napi_val: crate::sys::napi_value,
  ) -> Result<Self> {
    let mut value = ptr::null_mut();
    check_status!(
      unsafe { crate::sys::napi_unwrap(env, napi_val, &mut value) },
      "Unwrap value [{}] from class Reference failed",
      std::any::type_name::<T>(),
    )?;

    // Reject a wrong-class / prototype-spoofed object before adopting it as a
    // `Reference<T>`. Compiled only on napi8 NATIVE targets (the `T: MaybeTypeTag`
    // bound provides `T::type_tag()` only there). Elsewhere `from_value_ptr`
    // checks the class recorded at wrap time instead (see `class_identity.rs`).
    #[cfg(all(feature = "napi8", not(target_family = "wasm")))]
    unsafe {
      crate::bindgen_runtime::validate_type_tag(
        env,
        napi_val,
        &T::type_tag(),
        std::any::type_name::<T>(),
      )?
    };

    unsafe { Reference::from_value_ptr(value.cast(), env) }
  }
}

impl<T: 'static> Reference<T> {
  pub fn clone(&self, env: Env) -> Result<Self> {
    let mut ref_count = 0;
    check_status!(
      unsafe { crate::sys::napi_reference_ref(env.0, self.napi_ref, &mut ref_count) },
      "Failed to ref napi reference"
    )?;
    Ok(Self {
      raw: self.raw,
      napi_ref: self.napi_ref,
      env: env.0.cast(),
      finalize_callbacks: self.finalize_callbacks.clone(),
    })
  }

  pub fn downgrade(&self) -> WeakReference<T> {
    WeakReference {
      raw: self.raw,
      napi_ref: self.napi_ref,
      finalize_callbacks: Arc::downgrade(&self.finalize_callbacks),
    }
  }

  /// Safety to share because caller can provide `Env`
  pub fn share_with<S: 'static, F: FnOnce(&'static mut T) -> Result<S>>(
    self,
    #[allow(unused_variables)] env: Env,
    f: F,
  ) -> Result<SharedReference<T, S>> {
    let s = f(Box::leak(unsafe { Box::from_raw(self.raw) }))?;
    let s_ptr = Box::into_raw(Box::new(s));
    let prev_drop_fn = unsafe { Box::from_raw(self.finalize_callbacks.get()) };
    let drop_fn = Box::new(move || {
      drop(unsafe { Box::from_raw(s_ptr) });
      prev_drop_fn();
    });
    self.finalize_callbacks.set(Box::into_raw(drop_fn));
    Ok(SharedReference {
      raw: s_ptr,
      owner: self,
    })
  }
}

impl<T: 'static> Deref for Reference<T> {
  type Target = T;

  fn deref(&self) -> &Self::Target {
    unsafe { Box::leak(Box::from_raw(self.raw)) }
  }
}

impl<T: 'static> DerefMut for Reference<T> {
  fn deref_mut(&mut self) -> &mut Self::Target {
    unsafe { Box::leak(Box::from_raw(self.raw)) }
  }
}

pub struct WeakReference<T: 'static> {
  raw: *mut T,
  napi_ref: crate::sys::napi_ref,
  finalize_callbacks: Weak<Cell<*mut dyn FnOnce()>>,
}

impl<T> Clone for WeakReference<T> {
  fn clone(&self) -> Self {
    Self {
      raw: self.raw,
      napi_ref: self.napi_ref,
      finalize_callbacks: self.finalize_callbacks.clone(),
    }
  }
}

impl<T: 'static> ToNapiValue for WeakReference<T> {
  unsafe fn to_napi_value(env: crate::sys::napi_env, val: Self) -> Result<crate::sys::napi_value> {
    if !val.is_alive() {
      return Err(Error::new(
        Status::GenericFailure,
        format!(
          "The original reference that WeakReference<{}> is pointing to is dropped",
          std::any::type_name::<T>()
        ),
      ));
    };
    let mut result = ptr::null_mut();
    check_status!(
      unsafe { crate::sys::napi_get_reference_value(env, val.napi_ref, &mut result) },
      "Failed to get reference value"
    )?;
    Ok(result)
  }
}

impl<T: 'static> WeakReference<T> {
  fn is_alive(&self) -> bool {
    if Weak::strong_count(&self.finalize_callbacks) == 0 {
      return false;
    }
    referenced_entry(self.raw, self.finalize_callbacks.as_ptr())
      .is_some_and(|entry| !entry.disposed)
  }

  pub fn upgrade(&self, env: Env) -> Result<Option<Reference<T>>> {
    if !self.is_alive() {
      return Ok(None);
    }
    if let Some(finalize_callbacks) = self.finalize_callbacks.upgrade() {
      let mut ref_count = 0;
      check_status!(
        unsafe { crate::sys::napi_reference_ref(env.0, self.napi_ref, &mut ref_count) },
        "Failed to ref napi reference"
      )?;
      Ok(Some(Reference {
        raw: self.raw,
        napi_ref: self.napi_ref,
        env: env.0 as *mut c_void,
        finalize_callbacks,
      }))
    } else {
      Ok(None)
    }
  }

  /// Returns a shared reference to the underlying native value if still alive.
  ///
  /// # Panics
  ///
  /// Panics for `#[napi(disposable)]` classes because returning `&T` without
  /// pinning cannot prevent re-entrant `[Symbol.dispose]()` from freeing `T`
  /// while the reference is live. Call [`WeakReference::upgrade`] instead.
  /// Inside a `#[napi]` callback without `catch_unwind` this panic aborts the
  /// process, so use `upgrade(env)` for disposable classes.
  pub fn get(&self) -> Option<&T> {
    assert!(
      !crate::bindgen_runtime::is_disposable_class::<T>(),
      "WeakReference::get is not supported for #[napi(disposable)] classes; call WeakReference::upgrade(env) instead"
    );
    if !self.is_alive() {
      None
    } else {
      Some(unsafe { Box::leak(Box::from_raw(self.raw)) })
    }
  }

  /// Returns an exclusive reference to the underlying native value if still alive.
  ///
  /// # Panics
  ///
  /// Panics for `#[napi(disposable)]` classes because returning `&mut T` without
  /// pinning cannot prevent re-entrant `[Symbol.dispose]()` from freeing `T`
  /// while the reference is live. Call [`WeakReference::upgrade`] instead.
  /// Inside a `#[napi]` callback without `catch_unwind` this panic aborts the
  /// process, so use `upgrade(env)` for disposable classes.
  pub fn get_mut(&mut self) -> Option<&mut T> {
    assert!(
      !crate::bindgen_runtime::is_disposable_class::<T>(),
      "WeakReference::get_mut is not supported for #[napi(disposable)] classes; call WeakReference::upgrade(env) instead"
    );
    if !self.is_alive() {
      None
    } else {
      Some(unsafe { Box::leak(Box::from_raw(self.raw)) })
    }
  }
}

/// ### Experimental feature
///
/// Create a `SharedReference` from an existed `Reference`.
pub struct SharedReference<T: 'static, S: 'static> {
  raw: *mut S,
  owner: Reference<T>,
}

unsafe impl<T, S: Sync> Sync for SharedReference<T, S> {}

impl<T: 'static, S: 'static> SharedReference<T, S> {
  pub fn clone(&self, env: Env) -> Result<Self> {
    Ok(SharedReference {
      raw: self.raw,
      owner: self.owner.clone(env)?,
    })
  }

  pub fn clone_owner(&self, env: Env) -> Result<Reference<T>> {
    self.owner.clone(env)
  }

  /// Safety to share because caller can provide `Env`
  pub fn share_with<U: 'static, F: FnOnce(&'static mut S) -> Result<U>>(
    self,
    #[allow(unused_variables)] env: Env,
    f: F,
  ) -> Result<SharedReference<T, U>> {
    let s = f(Box::leak(unsafe { Box::from_raw(self.raw) }))?;
    let raw = Box::into_raw(Box::new(s));
    let prev_drop_fn = unsafe { Box::from_raw(self.owner.finalize_callbacks.get()) };
    let drop_fn = Box::new(move || {
      drop(unsafe { Box::from_raw(raw) });
      prev_drop_fn();
    });
    self.owner.finalize_callbacks.set(Box::into_raw(drop_fn));
    Ok(SharedReference {
      raw,
      owner: self.owner,
    })
  }
}

impl<T: 'static, S: 'static> ToNapiValue for SharedReference<T, S> {
  unsafe fn to_napi_value(env: crate::sys::napi_env, val: Self) -> Result<crate::sys::napi_value> {
    let mut result = ptr::null_mut();
    check_status!(
      unsafe { crate::sys::napi_get_reference_value(env, val.owner.napi_ref, &mut result) },
      "Failed to get reference value"
    )?;
    Ok(result)
  }
}

impl<T: 'static, S: 'static> Deref for SharedReference<T, S> {
  type Target = S;

  fn deref(&self) -> &Self::Target {
    unsafe { Box::leak(Box::from_raw(self.raw)) }
  }
}

impl<T: 'static, S: 'static> DerefMut for SharedReference<T, S> {
  fn deref_mut(&mut self) -> &mut Self::Target {
    unsafe { Box::leak(Box::from_raw(self.raw)) }
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  type FinalizeCallbacks = Arc<Cell<*mut dyn FnOnce()>>;

  fn set_entry(value: *mut c_void, finalize_callbacks: &FinalizeCallbacks) {
    let entry = RefEntry {
      info: (value, ptr::null_mut(), Arc::as_ptr(finalize_callbacks)),
      class_id: Default::default(),
      disposed: false,
      replaceable: None,
    };
    REFERENCE_MAP.with(|cell| cell.borrow_mut(|map| map.insert(value, entry)));
  }

  #[test]
  #[allow(clippy::arc_with_non_send_sync)]
  fn a_weak_reference_does_not_see_another_object_at_its_address() {
    // Nothing calls them, and a closure without captures needs no memory.
    let finalize_callbacks =
      || -> FinalizeCallbacks { Arc::new(Cell::new(Box::into_raw(Box::new(|| {})))) };
    let mut value = 1u32;
    let raw = &raw mut value;
    // A `Reference` keeps this one when the environment ends.
    let first = finalize_callbacks();
    let mut weak = WeakReference {
      raw,
      napi_ref: ptr::null_mut(),
      finalize_callbacks: Arc::downgrade(&first),
    };
    set_entry(raw.cast(), &first);
    assert_eq!(weak.get(), Some(&1));

    let second = finalize_callbacks();
    set_entry(raw.cast(), &second);
    assert_eq!(weak.get(), None);
    assert_eq!(weak.get_mut(), None);

    REFERENCE_MAP.with(|cell| cell.borrow_mut(|map| map.remove(&raw.cast())));
    assert_eq!(weak.get(), None);
  }
}
