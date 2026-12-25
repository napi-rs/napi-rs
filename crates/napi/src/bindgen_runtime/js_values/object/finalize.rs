use std::ffi::c_void;

use crate::{check_status_or_throw, sys, Env, PropertyClosuresData};

pub struct FinalizeContext<T: 'static, Hint: 'static> {
  pub env: Env,
  pub value: T,
  pub hint: Hint,
}

pub(super) unsafe extern "C" fn finalize_callback<T, Hint, F>(
  raw_env: sys::napi_env,
  finalize_data: *mut c_void,
  finalize_hint: *mut c_void,
) where
  T: 'static,
  Hint: 'static,
  F: FnOnce(FinalizeContext<T, Hint>),
{
  use crate::Env;

  let (value, callback, raw_ref) =
    unsafe { *Box::from_raw(finalize_data as *mut (T, F, sys::napi_ref)) };
  let hint = unsafe { *Box::from_raw(finalize_hint as *mut Hint) };
  let env = Env::from_raw(raw_env);
  callback(FinalizeContext { env, value, hint });
  if !raw_ref.is_null() {
    check_status_or_throw!(
      raw_env,
      unsafe { sys::napi_delete_reference(raw_env, raw_ref) },
      "Delete reference in finalize callback failed"
    );
  }
}

pub(crate) unsafe extern "C" fn finalize_closures(
  _env: sys::napi_env,
  data: *mut c_void,
  len: *mut c_void,
) {
  let (length, capacity): (usize, usize) = *unsafe { Box::from_raw(len.cast()) };
  let closures: Vec<*mut PropertyClosuresData> =
    unsafe { Vec::from_raw_parts(data.cast(), length, capacity) };
  unsafe { drop_property_closures(closures) };
}

/// Frees the data that `Property::raw` boxed for closure-backed accessors.
pub(crate) unsafe fn drop_property_closures(closures: Vec<*mut PropertyClosuresData>) {
  for closure_ptr in closures.into_iter() {
    if !closure_ptr.is_null() {
      drop(unsafe { Box::from_raw(closure_ptr) });
    }
  }
}
