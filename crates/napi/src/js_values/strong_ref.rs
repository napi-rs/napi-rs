use std::ptr;

use crate::{check_status, sys, Error, Result, Status};

/// A strong `napi_ref` that is deleted exactly once: by [`StrongRef::delete`], or when it is
/// dropped. [`ObjectRef`], [`UnknownRef`], [`SymbolRef`] and the compat-mode `Ref` own one.
///
/// It can be dropped on any thread. A reference may only be deleted on its env's JavaScript
/// thread, so a drop elsewhere hands it to the env's custom-GC handle.
///
/// [`ObjectRef`]: crate::bindgen_prelude::ObjectRef
/// [`UnknownRef`]: crate::UnknownRef
/// [`SymbolRef`]: crate::SymbolRef
pub(crate) struct StrongRef {
  /// Null once deleted.
  raw: sys::napi_ref,
  #[cfg(not(feature = "noop"))]
  env: sys::napi_env,
  /// The env's registration when the reference was created. `None` when this addon never
  /// registered into the env: nothing tells then whether the env still runs, or on which
  /// thread, so a drop leaves the reference alone.
  #[cfg(not(feature = "noop"))]
  registration: Option<crate::bindgen_runtime::env_registration::RegistrationId>,
  #[cfg(all(feature = "napi4", not(feature = "noop")))]
  custom_gc: Option<std::sync::Arc<crate::bindgen_prelude::CustomGcHandle>>,
}

// SAFETY: only `get` and `delete` call into the env, and both need the env, which stays on its
// JavaScript thread. `Drop` deletes on that thread only.
unsafe impl Send for StrongRef {}

impl StrongRef {
  /// # Safety
  ///
  /// `env` and `value` must be valid, on `env`'s JavaScript thread.
  pub(crate) unsafe fn new(env: sys::napi_env, value: sys::napi_value) -> Result<Self> {
    let mut raw = ptr::null_mut();
    check_status!(
      unsafe { sys::napi_create_reference(env, value, 1, &mut raw) },
      "Failed to create reference"
    )?;
    Ok(Self {
      raw,
      #[cfg(not(feature = "noop"))]
      env,
      #[cfg(not(feature = "noop"))]
      registration: match crate::bindgen_runtime::env_registration::env_state(env) {
        crate::bindgen_runtime::env_registration::EnvState::Live(id) => Some(id),
        _ => None,
      },
      #[cfg(all(feature = "napi4", not(feature = "noop")))]
      custom_gc: crate::bindgen_prelude::custom_gc_handle_for_env(env),
    })
  }

  fn deleted() -> Error {
    Error::new(Status::InvalidArg, "Ref value has been deleted")
  }

  /// The value, as a handle in the current handle scope of `env`.
  pub(crate) fn get(&self, env: sys::napi_env) -> Result<sys::napi_value> {
    if self.raw.is_null() {
      return Err(Self::deleted());
    }
    let mut value = ptr::null_mut();
    check_status!(
      unsafe { sys::napi_get_reference_value(env, self.raw, &mut value) },
      "Failed to get reference value"
    )?;
    Ok(value)
  }

  /// Deletes the reference now. Fails if it is already deleted.
  pub(crate) fn delete(&mut self, env: sys::napi_env) -> Result<()> {
    let raw = std::mem::replace(&mut self.raw, ptr::null_mut());
    if raw.is_null() {
      return Err(Self::deleted());
    }
    check_status!(
      unsafe { sys::napi_delete_reference(env, raw) },
      "delete Ref failed"
    )
  }
}

#[cfg(not(feature = "noop"))]
impl Drop for StrongRef {
  fn drop(&mut self) {
    let raw = std::mem::replace(&mut self.raw, ptr::null_mut());
    if raw.is_null() {
      return;
    }
    let env = self.env;
    let delete = || {
      let status = unsafe { sys::napi_delete_reference(env, raw) };
      debug_assert_eq!(status, sys::Status::napi_ok, "Drop reference failed");
    };
    #[cfg(feature = "napi4")]
    if let Some(handle) = self.custom_gc.take() {
      crate::bindgen_prelude::CustomGcHandle::release_ref(&handle, raw, delete);
      return;
    }
    // No custom-GC handle, as below Node-API 4: delete only where that is safe. The records are
    // per thread, so another thread, or a torn-down env, finds none.
    if self
      .registration
      .is_some_and(|id| crate::bindgen_runtime::env_registration::is_registration_alive(id, env))
    {
      delete();
    }
  }
}

#[cfg(test)]
mod tests {
  use std::panic::{RefUnwindSafe, UnwindSafe};

  use crate::{bindgen_prelude::ObjectRef, SymbolRef, UnknownRef};

  /// The auto traits these types had when they held a bare `napi_ref`.
  #[test]
  fn reference_types_keep_their_auto_traits() {
    fn keeps<T: Send + Unpin + UnwindSafe + RefUnwindSafe>() {}
    keeps::<ObjectRef>();
    keeps::<UnknownRef>();
    keeps::<SymbolRef>();
    #[cfg(feature = "compat-mode")]
    {
      fn keeps_sync<T: Sync>() {}
      keeps::<crate::Ref<u32>>();
      keeps_sync::<crate::Ref<u32>>();
    }
  }
}
