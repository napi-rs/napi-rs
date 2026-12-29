use std::any::Any;
use std::os::raw::c_void;
use std::ptr;

use super::Env;
use crate::{
  bindgen_runtime::{FromNapiValue, FunctionCallContext, ToNapiValue},
  check_status,
  js_values::PropertyClosures,
  sys, Error, JsError, Result, Status,
};

fn panic_payload_to_error(payload: Box<dyn Any + Send>) -> Error {
  let message = {
    if let Some(string) = payload.downcast_ref::<String>() {
      string.clone()
    } else if let Some(string) = payload.downcast_ref::<&str>() {
      string.to_string()
    } else {
      format!("panic from Rust code: {payload:?}")
    }
  };
  crate::bindgen_runtime::catch_unwind_safely(|| drop(payload));
  Error::new(Status::GenericFailure, message)
}

pub(crate) unsafe extern "C" fn trampoline<
  Return: ToNapiValue,
  F: Fn(FunctionCallContext) -> Result<Return>,
>(
  raw_env: sys::napi_env,
  cb_info: sys::napi_callback_info,
) -> sys::napi_value {
  let _napi_native_borrow_barrier = crate::bindgen_runtime::NativeBorrowBarrier::new();
  // Fast path for 4 arguments or less.
  let mut argc = 4;
  let mut raw_args = Vec::with_capacity(4);
  let mut raw_this = ptr::null_mut();
  let mut closure_data_ptr = ptr::null_mut();

  check_status!(
    unsafe {
      sys::napi_get_cb_info(
        raw_env,
        cb_info,
        &mut argc,
        raw_args.as_mut_ptr(),
        &mut raw_this,
        &mut closure_data_ptr,
      )
    },
    "napi_get_cb_info failed"
  )
  .and_then(|_| {
    // Arguments length greater than 4, resize the vector.
    if argc > 4 {
      raw_args = vec![ptr::null_mut(); argc];
      check_status!(
        unsafe {
          sys::napi_get_cb_info(
            raw_env,
            cb_info,
            &mut argc,
            raw_args.as_mut_ptr(),
            &mut raw_this,
            &mut closure_data_ptr,
          )
        },
        "napi_get_cb_info failed"
      )?;
    } else {
      unsafe { raw_args.set_len(argc) };
    }
    Ok((raw_this, raw_args, closure_data_ptr, argc))
  })
  .and_then(|(raw_this, raw_args, closure_data_ptr, _argc)| {
    let closure: &F = Box::leak(unsafe { Box::from_raw(closure_data_ptr.cast()) });
    let mut env = Env::from_raw(raw_env);
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
      closure(FunctionCallContext {
        env: &mut env,
        this: raw_this,
        args: raw_args.as_slice(),
      })
      .and_then(|ret| unsafe { <Return as ToNapiValue>::to_napi_value(raw_env, ret) })
    }))
    .map_err(panic_payload_to_error)
    .and_then(|r| r)
  })
  .unwrap_or_else(|e| {
    unsafe { JsError::from(e).throw_into(raw_env) };
    ptr::null_mut()
  })
}

pub(crate) unsafe extern "C" fn trampoline_setter<
  V: FromNapiValue,
  F: Fn(Env, crate::bindgen_runtime::This, V) -> Result<()>,
>(
  raw_env: sys::napi_env,
  cb_info: sys::napi_callback_info,
) -> sys::napi_value {
  use crate::bindgen_runtime::This;

  let _napi_native_borrow_barrier = crate::bindgen_runtime::NativeBorrowBarrier::new();
  let (raw_args, raw_this, closure_data_ptr) = {
    let mut argc = 1;
    let mut raw_args = vec![ptr::null_mut(); 1];
    let mut raw_this = ptr::null_mut();
    let mut data_ptr = ptr::null_mut();

    let status = unsafe {
      sys::napi_get_cb_info(
        raw_env,
        cb_info,
        &mut argc,
        raw_args.as_mut_ptr(),
        &mut raw_this,
        &mut data_ptr,
      )
    };
    // `argc` is the number of arguments passed, which can be more than one.
    raw_args.truncate(argc);
    debug_assert!(
      Status::from(status) == Status::Ok,
      "napi_get_cb_info failed"
    );

    let closure_data_ptr = unsafe { *(data_ptr as *mut PropertyClosures) }.setter_closure;
    (raw_args, raw_this, closure_data_ptr)
  };

  let closure: &F = Box::leak(unsafe { Box::from_raw(closure_data_ptr.cast()) });
  let env = Env::from_raw(raw_env);
  raw_args
    .first()
    .ok_or_else(|| Error::new(Status::InvalidArg, "Missing argument in property setter"))
    .and_then(|value| {
      std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let value = unsafe { V::from_napi_value(raw_env, *value)? };
        closure(
          env,
          unsafe { This::from_napi_value(raw_env, raw_this)? },
          value,
        )
      }))
      .map_err(panic_payload_to_error)
      .and_then(|r| r)
    })
    .map(|_| std::ptr::null_mut())
    .unwrap_or_else(|e| {
      unsafe { JsError::from(e).throw_into(raw_env) };
      ptr::null_mut()
    })
}

pub(crate) unsafe extern "C" fn trampoline_getter<
  R: ToNapiValue,
  F: Fn(Env, crate::bindgen_runtime::This) -> Result<R>,
>(
  raw_env: sys::napi_env,
  cb_info: sys::napi_callback_info,
) -> sys::napi_value {
  let _napi_native_borrow_barrier = crate::bindgen_runtime::NativeBorrowBarrier::new();
  let (raw_this, closure_data_ptr) = {
    let mut raw_this = ptr::null_mut();
    let mut data_ptr = ptr::null_mut();

    let status = unsafe {
      sys::napi_get_cb_info(
        raw_env,
        cb_info,
        &mut 0,
        ptr::null_mut(),
        &mut raw_this,
        &mut data_ptr,
      )
    };
    debug_assert!(
      Status::from(status) == Status::Ok,
      "napi_get_cb_info failed"
    );

    let closure_data_ptr = unsafe { *(data_ptr as *mut PropertyClosures) }.getter_closure;
    (raw_this, closure_data_ptr)
  };

  let closure: &F = Box::leak(unsafe { Box::from_raw(closure_data_ptr.cast()) });
  let env = Env::from_raw(raw_env);
  std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
    let this = unsafe { crate::bindgen_runtime::This::from_napi_value(raw_env, raw_this)? };
    closure(env, this).and_then(|ret: R| unsafe { <R as ToNapiValue>::to_napi_value(env.0, ret) })
  }))
  .map_err(panic_payload_to_error)
  .and_then(|r| r)
  .unwrap_or_else(|e| {
    unsafe { JsError::from(e).throw_into(raw_env) };
    ptr::null_mut()
  })
}

pub(crate) unsafe extern "C" fn finalize_box_trampoline<F>(
  _raw_env: sys::napi_env,
  closure_data_ptr: *mut c_void,
  _finalize_hint: *mut c_void,
) {
  crate::bindgen_runtime::catch_unwind_safely(|| {
    drop(unsafe { Box::<F>::from_raw(closure_data_ptr.cast()) })
  })
}
