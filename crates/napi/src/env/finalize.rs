use std::os::raw::c_void;

use super::Env;
#[cfg(feature = "napi3")]
use crate::cleanup_env::CleanupEnvHookData;
use crate::sys;

/// This function could be used for `BufferSlice::from_external` and want do noting when Buffer finalized.
pub fn noop_finalize<Hint>(_env: Env, _hint: Hint) {}

pub(crate) unsafe extern "C" fn raw_finalize<T>(
  env: sys::napi_env,
  finalize_data: *mut c_void,
  finalize_hint: *mut c_void,
) {
  let tagged_object = finalize_data as *mut T;
  drop(unsafe { Box::from_raw(tagged_object) });
  unsafe { release_size_hint(env, finalize_hint) };
}

/// The `size_hint` half of [`raw_finalize`]: frees the boxed `i64` hint and gives
/// the external memory it reported back to the engine. Split out so a finalizer
/// that keeps the payload (see `finalize_external_payload`) still releases the
/// accounting while `env` is alive.
///
/// # Safety
///
/// `finalize_hint` is null or the `Box<i64>` hint of a finalizer of `env`, called
/// at most once, on `env`'s thread while `env` is alive.
#[cfg_attr(target_family = "wasm", allow(unused_variables))]
pub(crate) unsafe fn release_size_hint(env: sys::napi_env, finalize_hint: *mut c_void) {
  #[cfg(not(target_family = "wasm"))]
  if !finalize_hint.is_null() {
    let size_hint = unsafe { *Box::from_raw(finalize_hint as *mut i64) };
    if size_hint != 0 {
      let mut adjusted = 0i64;
      let status = unsafe { sys::napi_adjust_external_memory(env, -size_hint, &mut adjusted) };
      debug_assert!(
        status == sys::Status::napi_ok,
        "Calling napi_adjust_external_memory failed"
      );
    }
  };
}

#[cfg(feature = "napi3")]
pub(super) unsafe extern "C" fn cleanup_env<T: 'static>(hook_data: *mut c_void) {
  let cleanup_env_hook = unsafe { Box::from_raw(hook_data as *mut CleanupEnvHookData<T>) };
  (cleanup_env_hook.hook)(cleanup_env_hook.data);
}

pub(crate) unsafe extern "C" fn raw_finalize_with_custom_callback<Hint, Finalize>(
  env: sys::napi_env,
  _finalize_data: *mut c_void,
  finalize_hint: *mut c_void,
) where
  Finalize: FnOnce(Env, Hint),
{
  let (hint, callback) = unsafe { *Box::from_raw(finalize_hint as *mut (Hint, Finalize)) };
  callback(Env::from_raw(env), hint);
}

#[cfg(feature = "napi8")]
pub(super) unsafe extern "C" fn async_finalize<Arg, F>(
  handle: sys::napi_async_cleanup_hook_handle,
  data: *mut c_void,
) where
  Arg: 'static,
  F: FnOnce(Arg),
{
  let (arg, callback) = unsafe { *Box::from_raw(data as *mut (Arg, F)) };
  callback(arg);
  if !handle.is_null() {
    let status = unsafe { sys::napi_remove_async_cleanup_hook(handle) };
    assert!(
      status == sys::Status::napi_ok,
      "Remove async cleanup hook failed after async cleanup callback"
    );
  }
}
