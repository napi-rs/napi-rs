use std::any::type_name;
use std::os::raw::c_void;
use std::ptr;

use super::Env;
use crate::{
  bindgen_runtime::FinalizeContext,
  check_status,
  js_values::{
    is_registered_native_payload, register_native_payload, unregister_native_payload, TaggedObject,
  },
  sys, Error, Result, Status,
};

impl Env {
  /// This API associates data with the currently running Agent. data can later be retrieved using `Env::get_instance_data()`.
  ///
  /// Any existing data associated with the currently running Agent which was set by means of a previous call to `Env::set_instance_data()` will be overwritten.
  ///
  /// If a `finalize_cb` was provided by the previous call, it will not be called.
  pub fn set_instance_data<T, Hint, F>(&self, native: T, hint: Hint, finalize_cb: F) -> Result<()>
  where
    T: 'static,
    Hint: 'static,
    F: FnOnce(FinalizeContext<T, Hint>),
  {
    let instance_data = Box::into_raw(Box::new(InstanceData {
      tagged_object: TaggedObject::new(native),
      finalize_cb,
    }));
    let hint_ptr = Box::into_raw(Box::new(hint));
    if let Err(err) = check_status!(unsafe {
      sys::napi_set_instance_data(
        self.0,
        instance_data.cast(),
        Some(
          set_instance_finalize_callback::<T, Hint, F>
            as unsafe extern "C" fn(
              env: sys::napi_env,
              finalize_data: *mut c_void,
              finalize_hint: *mut c_void,
            ),
        ),
        hint_ptr.cast(),
      )
    }) {
      drop(unsafe { Box::from_raw(instance_data) });
      drop(unsafe { Box::from_raw(hint_ptr) });
      return Err(err);
    }
    // Register the payload so `get_instance_data` can confirm it is live data
    // set by this API before dereferencing it.
    register_native_payload::<InstanceDataTag<T>>(instance_data.cast());
    Ok(())
  }

  /// This API retrieves data that was previously associated with the currently running Agent via `Env::set_instance_data()`.
  ///
  /// If no data is set, the call will succeed and data will be set to NULL.
  pub fn get_instance_data<T>(&self) -> Result<Option<&'static mut T>>
  where
    T: 'static,
  {
    let mut unknown_tagged_object: *mut c_void = ptr::null_mut();
    unsafe {
      check_status!(sys::napi_get_instance_data(
        self.0,
        &mut unknown_tagged_object
      ))?;
      if unknown_tagged_object.is_null() {
        return Ok(None);
      }
      // The instance-data slot is per-env and can be overwritten by any code
      // in the process; registry membership proves the pointer is a live
      // `InstanceData<T>` payload set by `Env::set_instance_data` in this
      // binary before any dereference.
      if !is_registered_native_payload::<InstanceDataTag<T>>(unknown_tagged_object) {
        return Err(Error::new(
          Status::InvalidArg,
          format!(
            "Invalid argument, {} on unwrap is not the type of wrapped object",
            type_name::<T>()
          ),
        ));
      }
      let tagged_object = unknown_tagged_object as *mut TaggedObject<T>;
      (*tagged_object).object.as_mut().map(Some).ok_or_else(|| {
        Error::new(
          Status::InvalidArg,
          "Invalid argument, nothing attach to js_object".to_owned(),
        )
      })
    }
  }
}

/// `set_instance_data` payload layout: `#[repr(C)]` keeps `tagged_object` at
/// offset zero so `get_instance_data` can borrow it through a
/// `*mut TaggedObject<T>` regardless of how `F` would reorder a plain tuple.
#[repr(C)]
struct InstanceData<T: 'static, F> {
  tagged_object: TaggedObject<T>,
  finalize_cb: F,
}

/// Registration marker for instance-data payloads in `NATIVE_PAYLOADS` — never
/// instantiated. `set_instance_data` cannot tag entries with the payload's own
/// `T`: the registry shares its key space with external payloads registered as
/// `External<U>`/`TaggedObject<U>`, so a `T = External<U>` entry would let a
/// foreign-installed external payload pointer satisfy `get_instance_data` and
/// be read through the wrong layout. A dedicated tag keeps instance-data
/// entries disjoint from every other registration kind.
struct InstanceDataTag<T>(std::marker::PhantomData<T>);

unsafe extern "C" fn set_instance_finalize_callback<T, Hint, F>(
  raw_env: sys::napi_env,
  finalize_data: *mut c_void,
  finalize_hint: *mut c_void,
) where
  T: 'static,
  Hint: 'static,
  F: FnOnce(FinalizeContext<T, Hint>),
{
  unregister_native_payload(finalize_data);
  let InstanceData {
    tagged_object,
    finalize_cb,
  } = unsafe { *Box::from_raw(finalize_data as *mut InstanceData<T, F>) };
  let hint = unsafe { *Box::from_raw(finalize_hint as *mut Hint) };
  let env = Env::from_raw(raw_env);
  finalize_cb(FinalizeContext {
    value: tagged_object.object.unwrap(),
    hint,
    env,
  });
}
