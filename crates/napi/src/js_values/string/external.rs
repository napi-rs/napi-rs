//! The parts of `JsStringLatin1` and `JsStringUtf16` that hand a Rust buffer to
//! the engine, shared over the code unit type.

use std::ffi::c_void;
#[cfg(not(target_family = "wasm"))]
use std::mem::ManuallyDrop;
use std::{ptr, slice};

use crate::{check_status, sys, Env, Error, JsString, Result, Status};

/// The JS string, the view of its units, and the units the wrapper itself owns.
pub(super) type Parts<'env, U> = (JsString<'env>, &'env [U], Vec<U>);

/// `u8` for Latin-1, `u16` for UTF-16.
pub(super) trait StringUnit: Copy + 'static {
  #[cfg(target_family = "wasm")]
  const CREATE_ERROR: &'static str;
  const CREATE_EXTERNAL_ERROR: &'static str;
  const TOO_LONG_ERROR: &'static str;

  #[cfg(target_family = "wasm")]
  unsafe fn create(
    env: sys::napi_env,
    data: *const Self,
    len: isize,
    result: *mut sys::napi_value,
  ) -> sys::napi_status;

  unsafe fn create_external(
    env: sys::napi_env,
    data: *const Self,
    len: isize,
    finalize_cb: sys::node_api_basic_finalize,
    finalize_hint: *mut c_void,
    result: *mut sys::napi_value,
    copied: *mut bool,
  ) -> sys::napi_status;
}

pub(super) fn from_data<U: StringUnit>(env: &Env, data: Vec<U>) -> Result<Parts<'_, U>> {
  if data.is_empty() {
    return Err(Error::new(
      Status::InvalidArg,
      "Cannot create external string from empty data".to_owned(),
    ));
  }

  #[cfg(target_family = "wasm")]
  {
    // emnapi always copies into the JS heap, so skip the external-string
    // API entirely and just call the regular one. Then keep the source Vec
    // alive in `_inner_buf` so `buf` stays valid for the wrapper's
    // accessors.
    let mut raw_value = ptr::null_mut();
    let data_ptr = data.as_ptr();
    let len = data.len();
    check_status!(
      unsafe { U::create(env.0, data_ptr, len as isize, &mut raw_value) },
      "{}",
      U::CREATE_ERROR
    )?;
    Ok((
      JsString::from_raw(env.0, raw_value),
      unsafe { slice::from_raw_parts(data_ptr, len) },
      data,
    ))
  }

  #[cfg(not(target_family = "wasm"))]
  {
    // Transfer ownership of the Vec to V8 via the finalizer; Rust must not
    // drop it. The finalizer reconstructs the Vec from (ptr, len, cap) and
    // drops it — synchronously when V8 copies, or on GC when V8 keeps the
    // external reference.
    let mut data = ManuallyDrop::new(data);
    let data_ptr = data.as_ptr();
    let len = data.len();
    let cap = data.capacity();
    let finalize_hint = Box::into_raw(Box::new((len, cap)));
    let mut raw_value = ptr::null_mut();
    let mut copied = false;

    let status = unsafe {
      U::create_external(
        env.0,
        data_ptr,
        len as isize,
        Some(drop_string::<U>),
        finalize_hint.cast(),
        &mut raw_value,
        &mut copied,
      )
    };

    // On error V8 never invokes the finalizer; release both the hint Box
    // and the Vec ourselves. On success the finalizer owns them.
    if status != sys::Status::napi_ok {
      unsafe {
        drop(Box::from_raw(finalize_hint));
        ManuallyDrop::drop(&mut data);
      }
    }
    check_status!(status, "{}", U::CREATE_EXTERNAL_ERROR)?;

    // If V8 copied the units, the finalizer already freed our buffer
    // synchronously and exposing a slice into it would be use-after-free.
    // Report an empty view in that case.
    let buf: &[U] = if copied {
      &[]
    } else {
      unsafe { slice::from_raw_parts(data_ptr, len) }
    };

    Ok((JsString::from_raw(env.0, raw_value), buf, vec![]))
  }
}

pub(super) unsafe fn from_external<'env, U: StringUnit, T: 'env, F: FnOnce(Env, T) + 'env>(
  env: &'env Env,
  data: *const U,
  len: usize,
  finalize_hint: T,
  finalize_callback: F,
) -> Result<Parts<'env, U>> {
  // Validation failures below are caller bugs: we cannot safely interact
  // with the buffer at `data + len`, and we have no contractually safe way
  // to invoke the caller's `finalize_callback`. The callback is dropped
  // without being invoked in these cases; the caller is responsible for
  // their own cleanup before passing invalid arguments.
  if data.is_null() {
    return Err(Error::new(
      Status::InvalidArg,
      "Data pointer should not be null".to_owned(),
    ));
  }
  if len > isize::MAX as usize / size_of::<U>() {
    return Err(Error::new(Status::InvalidArg, U::TOO_LONG_ERROR.to_owned()));
  }

  #[cfg(target_family = "wasm")]
  {
    // emnapi always copies, so use the plain create_string entry point and
    // copy the caller's units into our own buffer (so `buf` stays valid
    // after the caller's finalize_callback releases the source). The
    // caller's callback runs exactly once, here, regardless of whether
    // create succeeds — on WASM the engine never delegates finalization.
    let buffer = if len == 0 {
      Vec::new()
    } else {
      unsafe { slice::from_raw_parts(data, len) }.to_vec()
    };
    let buf_ptr = buffer.as_ptr();
    let buf_len = buffer.len();
    let mut raw_value = ptr::null_mut();
    let status = unsafe { U::create(env.0, buf_ptr, buf_len as isize, &mut raw_value) };

    finalize_callback(*env, finalize_hint);

    check_status!(status, "{}", U::CREATE_ERROR)?;

    Ok((
      JsString::from_raw(env.0, raw_value),
      unsafe { slice::from_raw_parts(buf_ptr, buf_len) },
      buffer,
    ))
  }

  #[cfg(not(target_family = "wasm"))]
  {
    let hint_ptr = Box::into_raw(Box::new((finalize_hint, finalize_callback)));
    let mut raw_value = ptr::null_mut();
    let mut copied = false;

    let status = unsafe {
      U::create_external(
        env.0,
        data,
        len as isize,
        Some(finalize_with_custom_callback::<T, F>),
        hint_ptr.cast(),
        &mut raw_value,
        &mut copied,
      )
    };

    // V8 only invokes `finalize_with_custom_callback` on success. On
    // failure we still own the hint Box; reconstruct and invoke the
    // caller's callback to release their buffer, otherwise it leaks.
    // On success (copied = true or false), V8 owns the hint and will
    // invoke the callback itself — we must not call it again here.
    if status != sys::Status::napi_ok {
      let (hint, callback) = *unsafe { Box::from_raw(hint_ptr) };
      callback(*env, hint);
    }
    check_status!(status, "{}", U::CREATE_EXTERNAL_ERROR)?;

    // If V8 copied the units, the caller's `finalize_callback` already
    // ran synchronously and the buffer at `data` may be freed. Exposing
    // a slice into it would be use-after-free, so report an empty view
    // in that case.
    let buf: &'env [U] = if copied {
      &[]
    } else {
      unsafe { slice::from_raw_parts(data, len) }
    };

    Ok((JsString::from_raw(env.0, raw_value), buf, vec![]))
  }
}

/// `data` must not be empty: the callers reject that with their own message.
pub(super) fn from_static<'env, U: StringUnit>(
  env: &'env Env,
  data: &'static [U],
) -> Result<Parts<'env, U>> {
  let mut raw_value = ptr::null_mut();
  let mut copied = false;

  check_status!(
    unsafe {
      U::create_external(
        env.0,
        data.as_ptr(),
        data.len() as isize,
        None,
        ptr::null_mut(),
        &mut raw_value,
        &mut copied,
      )
    },
    "{}",
    U::CREATE_EXTERNAL_ERROR
  )?;

  Ok((JsString::from_raw(env.0, raw_value), data, vec![]))
}

#[cfg(not(target_family = "wasm"))]
extern "C" fn drop_string<U>(
  _: sys::node_api_basic_env,
  finalize_data: *mut c_void,
  finalize_hint: *mut c_void,
) {
  // Pair with `Box::into_raw` in `from_data`. Reconstructs both the hint Box
  // and the original Vec from its (ptr, len, cap) to release them. Called
  // synchronously by V8 when the string was copied, or on GC when the
  // string was kept external.
  let (size, capacity): (usize, usize) = unsafe { *Box::from_raw(finalize_hint.cast()) };
  if size == 0 || finalize_data.is_null() {
    return;
  }
  drop(unsafe { Vec::from_raw_parts(finalize_data.cast::<U>(), size, capacity) });
}

#[cfg(not(target_family = "wasm"))]
extern "C" fn finalize_with_custom_callback<T, F: FnOnce(Env, T)>(
  env: sys::node_api_basic_env,
  _finalize_data: *mut c_void,
  finalize_hint: *mut c_void,
) {
  let (hint, callback) = unsafe { *Box::from_raw(finalize_hint as *mut (T, F)) };
  callback(Env(env.cast()), hint);
}
