#[cfg(all(
  any(feature = "tokio_rt", feature = "async-runtime"),
  feature = "napi4"
))]
use std::future::Future;
use std::mem;
use std::os::raw::c_void;
use std::ptr;

use super::{raw_finalize_with_custom_callback, Env, EMPTY_VEC};
#[cfg(feature = "napi6")]
use crate::bindgen_runtime::u128_with_sign_to_napi_value;
#[cfg(all(
  any(feature = "tokio_rt", feature = "async-runtime"),
  feature = "napi4"
))]
use crate::bindgen_runtime::ToNapiValue;
use crate::{
  bindgen_runtime::FromNapiValue, check_status, js_values::*, sys, Error, Result, Status, ValueType,
};
#[cfg(feature = "napi4")]
use crate::{
  bindgen_runtime::{JsValuesTupleIntoVec, Unknown},
  threadsafe_function::{ThreadsafeCallContext, ThreadsafeFunction},
};

impl Env {
  #[deprecated(since = "3.0.0", note = "Use `bool` instead")]
  pub fn get_boolean(&self, value: bool) -> Result<JsBoolean> {
    let mut raw_value = ptr::null_mut();
    check_status!(unsafe { sys::napi_get_boolean(self.0, value, &mut raw_value) })?;
    Ok(unsafe { JsBoolean::from_raw_unchecked(self.0, raw_value) })
  }

  /// [n_api_napi_create_bigint_int64](https://nodejs.org/api/n-api.html#n_api_napi_create_bigint_int64)
  #[cfg(feature = "napi6")]
  #[deprecated(since = "3.0.0", note = "Use `BigInt` instead")]
  pub fn create_bigint_from_i64(&self, value: i64) -> Result<JsBigInt> {
    let mut raw_value = ptr::null_mut();
    check_status!(unsafe { sys::napi_create_bigint_int64(self.0, value, &mut raw_value) })?;
    Ok(JsBigInt::from_raw_unchecked(self.0, raw_value, 1))
  }

  #[cfg(feature = "napi6")]
  #[deprecated(since = "3.0.0", note = "Use `BigInt` instead")]
  pub fn create_bigint_from_u64(&self, value: u64) -> Result<JsBigInt> {
    let mut raw_value = ptr::null_mut();
    check_status!(unsafe { sys::napi_create_bigint_uint64(self.0, value, &mut raw_value) })?;
    Ok(JsBigInt::from_raw_unchecked(self.0, raw_value, 1))
  }

  #[cfg(feature = "napi6")]
  #[deprecated(since = "3.0.0", note = "Use `BigInt` instead")]
  pub fn create_bigint_from_i128(&self, value: i128) -> Result<JsBigInt> {
    unsafe {
      let raw_value =
        u128_with_sign_to_napi_value(self.0, value.unsigned_abs(), i32::from(value <= 0))?;
      Ok(JsBigInt::from_raw_unchecked(self.0, raw_value, 2))
    }
  }

  #[cfg(feature = "napi6")]
  #[deprecated(since = "3.0.0", note = "Use `BigInt` instead")]
  pub fn create_bigint_from_u128(&self, value: u128) -> Result<JsBigInt> {
    unsafe {
      let raw_value = u128_with_sign_to_napi_value(self.0, value, 0)?;
      Ok(JsBigInt::from_raw_unchecked(self.0, raw_value, 2))
    }
  }

  /// [n_api_napi_create_bigint_words](https://nodejs.org/api/n-api.html#n_api_napi_create_bigint_words)
  ///
  /// The resulting BigInt will be negative when sign_bit is true.
  #[cfg(feature = "napi6")]
  #[deprecated(since = "3.0.0", note = "Use `BigInt` instead")]
  pub fn create_bigint_from_words(&self, sign_bit: bool, words: Vec<u64>) -> Result<JsBigInt> {
    let mut raw_value = ptr::null_mut();
    let len = words.len();
    check_status!(unsafe {
      sys::napi_create_bigint_words(
        self.0,
        match sign_bit {
          true => 1,
          false => 0,
        },
        len,
        words.as_ptr(),
        &mut raw_value,
      )
    })?;
    Ok(JsBigInt::from_raw_unchecked(self.0, raw_value, len))
  }

  #[deprecated(since = "3.0.0", note = "Use `Object::new` instead")]
  pub fn create_object(&self) -> Result<JsObject> {
    let mut raw_value = ptr::null_mut();
    check_status!(unsafe { sys::napi_create_object(self.0, &mut raw_value) })?;
    Ok(unsafe { JsObject::from_raw_unchecked(self.0, raw_value) })
  }

  #[deprecated(since = "3.0.0", note = "Use `Array` instead")]
  pub fn create_empty_array(&self) -> Result<JsObject> {
    let mut raw_value = ptr::null_mut();
    check_status!(unsafe { sys::napi_create_array(self.0, &mut raw_value) })?;
    Ok(unsafe { JsObject::from_raw_unchecked(self.0, raw_value) })
  }

  #[deprecated(since = "3.0.0", note = "Use `Array` instead")]
  pub fn create_array_with_length(&self, length: usize) -> Result<JsObject> {
    let mut raw_value = ptr::null_mut();
    check_status!(unsafe { sys::napi_create_array_with_length(self.0, length, &mut raw_value) })?;
    Ok(unsafe { JsObject::from_raw_unchecked(self.0, raw_value) })
  }

  #[deprecated(since = "3.0.0", note = "Use `Buffer` instead")]
  /// This API allocates a node::Buffer object. While this is still a fully-supported data structure, in most cases using a TypedArray will suffice.
  pub fn create_buffer(&self, length: usize) -> Result<JsBufferValue> {
    let mut raw_value = ptr::null_mut();
    let mut data_ptr = ptr::null_mut();
    check_status!(unsafe {
      sys::napi_create_buffer(self.0, length, &mut data_ptr, &mut raw_value)
    })?;

    Ok(JsBufferValue::new(
      JsBuffer(Value {
        env: self.0,
        value: raw_value,
        value_type: ValueType::Object,
      }),
      mem::ManuallyDrop::new(if length == 0 {
        Vec::new()
      } else {
        unsafe { Vec::from_raw_parts(data_ptr as *mut _, length, length) }
      }),
    ))
  }

  #[deprecated(since = "3.0.0", note = "Use `BufferSlice::from_data` instead")]
  /// This API allocates a node::Buffer object and initializes it with data backed by the passed in buffer.
  ///
  /// While this is still a fully-supported data structure, in most cases using a TypedArray will suffice.
  pub fn create_buffer_with_data(&self, mut data: Vec<u8>) -> Result<JsBufferValue> {
    let length = data.len();
    let mut raw_value = ptr::null_mut();
    let data_ptr = data.as_mut_ptr();
    check_status!(unsafe {
      if length == 0 {
        // Rust uses 0x1 as the data pointer for empty buffers,
        // but NAPI/V8 only allows multiple buffers to have
        // the same data pointer if it's 0x0.
        sys::napi_create_buffer(self.0, length, ptr::null_mut(), &mut raw_value)
      } else {
        let hint_ptr = Box::into_raw(Box::new((length, data.capacity())));
        let status = sys::napi_create_external_buffer(
          self.0,
          length,
          data_ptr.cast(),
          Some(drop_buffer),
          hint_ptr.cast(),
          &mut raw_value,
        );
        // electron doesn't support external buffers
        if status == sys::Status::napi_no_external_buffers_allowed {
          drop(Box::from_raw(hint_ptr));
          let mut dest_data_ptr = ptr::null_mut();
          let status = sys::napi_create_buffer_copy(
            self.0,
            length,
            data.as_ptr().cast(),
            &mut dest_data_ptr,
            &mut raw_value,
          );
          data = Vec::from_raw_parts(dest_data_ptr.cast(), length, length);
          status
        } else {
          status
        }
      }
    })?;
    Ok(JsBufferValue::new(
      JsBuffer(Value {
        env: self.0,
        value: raw_value,
        value_type: ValueType::Object,
      }),
      mem::ManuallyDrop::new(data),
    ))
  }

  #[deprecated(since = "3.0.0", note = "Use `BufferSlice::from_external` instead")]
  /// # Safety
  /// Mostly the same with `create_buffer_with_data`
  ///
  /// Provided `finalize_callback` will be called when `Buffer` got dropped.
  ///
  /// You can pass in `noop_finalize` if you have nothing to do in finalize phase.
  ///
  /// # Notes
  ///
  /// JavaScript may mutate the data passed in to this buffer when writing the buffer.
  /// However, some JavaScript runtimes do not support external buffers (notably electron!)
  /// in which case modifications may be lost.
  ///
  /// If you need to support these runtimes, you should create a buffer by other means and then
  /// later copy the data back out.
  pub unsafe fn create_buffer_with_borrowed_data<Hint, Finalize>(
    &self,
    mut data: *mut u8,
    length: usize,
    hint: Hint,
    finalize_callback: Finalize,
  ) -> Result<JsBufferValue>
  where
    Finalize: FnOnce(Env, Hint),
  {
    let mut raw_value = ptr::null_mut();
    if data.is_null() || std::ptr::eq(data, EMPTY_VEC.as_ptr()) {
      return Err(Error::new(
        Status::InvalidArg,
        "Borrowed data should not be null".to_owned(),
      ));
    }
    let hint_ptr = Box::into_raw(Box::new((hint, finalize_callback)));
    unsafe {
      let status = sys::napi_create_external_buffer(
        self.0,
        length,
        data.cast(),
        Some(raw_finalize_with_custom_callback::<Hint, Finalize>),
        hint_ptr.cast(),
        &mut raw_value,
      );
      if status == sys::Status::napi_no_external_buffers_allowed {
        let (hint, finalize) = *Box::from_raw(hint_ptr);
        let mut result_data = ptr::null_mut();
        let status = sys::napi_create_buffer_copy(
          self.0,
          length,
          data.cast(),
          &mut result_data,
          &mut raw_value,
        );
        data = result_data.cast();
        finalize(*self, hint);
        check_status!(status)?;
      } else {
        check_status!(status)?;
      }
    };
    Ok(JsBufferValue::new(
      JsBuffer(Value {
        env: self.0,
        value: raw_value,
        value_type: ValueType::Object,
      }),
      mem::ManuallyDrop::new(unsafe { Vec::from_raw_parts(data, length, length) }),
    ))
  }

  #[deprecated(since = "3.0.0", note = "Use `BufferSlice::copy_from` instead")]
  /// This API allocates a node::Buffer object and initializes it with data copied from the passed-in buffer.
  ///
  /// While this is still a fully-supported data structure, in most cases using a TypedArray will suffice.
  pub fn create_buffer_copy<D>(&self, data_to_copy: D) -> Result<JsBufferValue>
  where
    D: AsRef<[u8]>,
  {
    let length = data_to_copy.as_ref().len();
    let data_ptr = data_to_copy.as_ref().as_ptr();
    let mut raw_value = ptr::null_mut();
    check_status!(unsafe {
      sys::napi_create_buffer_copy(
        self.0,
        length,
        data_ptr as *mut c_void,
        ptr::null_mut(),
        &mut raw_value,
      )
    })?;
    // Not the `result_data` out-param: under emnapi it points at a wasm mirror
    // that is still all zeros. See `buffer_data_ptr`.
    let copy_data = unsafe { crate::bindgen_runtime::buffer_data_ptr(self.0, raw_value)? };
    Ok(JsBufferValue::new(
      JsBuffer(Value {
        env: self.0,
        value: raw_value,
        value_type: ValueType::Object,
      }),
      mem::ManuallyDrop::new(if length == 0 {
        Vec::new()
      } else {
        unsafe { Vec::from_raw_parts(copy_data, length, length) }
      }),
    ))
  }

  #[deprecated(since = "3.0.0", note = "Use `ArrayBuffer::from_data` instead")]
  /// On wasm, the bytes written through the returned value reach JS when you
  /// call `into_raw()` or `into_unknown()`. Moving out the `value` field skips
  /// that copy, and JS writes made before that call are overwritten.
  pub fn create_arraybuffer(&self, length: usize) -> Result<JsArrayBufferValue> {
    let mut raw_value = ptr::null_mut();
    let mut data_ptr = ptr::null_mut();
    check_status!(unsafe {
      sys::napi_create_arraybuffer(self.0, length, &mut data_ptr, &mut raw_value)
    })?;

    Ok(JsArrayBufferValue {
      value: unsafe { JsArrayBuffer::from_raw_unchecked(self.0, raw_value) },
      data: data_ptr as *mut c_void,
      len: length,
      // Under emnapi `data_ptr` is a wasm-side copy of the new buffer.
      #[cfg(target_family = "wasm")]
      sync_to_js: true,
    })
  }

  #[deprecated(since = "3.0.0", note = "Use `ArrayBuffer::from_data` instead")]
  pub fn create_arraybuffer_with_data(&self, mut data: Vec<u8>) -> Result<JsArrayBufferValue> {
    let length = data.len();
    let mut raw_value = ptr::null_mut();
    let data_ptr = data.as_mut_ptr();
    if length == 0 {
      // Rust uses 0x1 as the data pointer for empty buffers,
      // but NAPI/V8 only allows multiple buffers to have
      // the same data pointer if it's 0x0.
      check_status!(
        unsafe { sys::napi_create_arraybuffer(self.0, length, ptr::null_mut(), &mut raw_value) },
        "Failed to create arraybuffer"
      )?;
    } else {
      let hint_ptr = Box::into_raw(Box::new((length, data.capacity())));
      let mut status = unsafe {
        sys::napi_create_external_arraybuffer(
          self.0,
          data_ptr.cast(),
          length,
          Some(drop_buffer),
          hint_ptr.cast(),
          &mut raw_value,
        )
      };
      if status == sys::Status::napi_no_external_buffers_allowed {
        unsafe { drop(Box::from_raw(hint_ptr)) };
        let mut underlying_data = ptr::null_mut();
        status = unsafe {
          sys::napi_create_arraybuffer(self.0, length, &mut underlying_data, &mut raw_value)
        };
        check_status!(status, "Failed to create arraybuffer")?;
        if length > 0 {
          unsafe { ptr::copy_nonoverlapping(data_ptr, underlying_data.cast(), length) };
        }
      } else {
        check_status!(status, "Failed to create arraybuffer")?;
      }
    }

    mem::forget(data);
    Ok(JsArrayBufferValue::new(
      JsArrayBuffer(Value {
        env: self.0,
        value: raw_value,
        value_type: ValueType::Object,
      }),
      data_ptr.cast(),
      length,
    ))
  }

  #[deprecated(since = "3.0.0", note = "Use `ArrayBuffer::from_external` instead")]
  /// # Safety
  /// Mostly the same with `create_arraybuffer_with_data`
  ///
  /// Provided `finalize_callback` will be called when `Buffer` got dropped.
  ///
  /// You can pass in `noop_finalize` if you have nothing to do in finalize phase.
  ///
  /// # Notes
  ///
  /// JavaScript may mutate the data passed in to this buffer when writing the buffer.
  /// However, some JavaScript runtimes do not support external buffers (notably electron!)
  /// in which case modifications may be lost.
  ///
  /// If you need to support these runtimes, you should create a buffer by other means and then
  /// later copy the data back out.
  pub unsafe fn create_arraybuffer_with_borrowed_data<Hint, Finalize>(
    &self,
    data: *mut u8,
    length: usize,
    hint: Hint,
    finalize_callback: Finalize,
  ) -> Result<JsArrayBufferValue>
  where
    Finalize: FnOnce(Env, Hint),
  {
    let mut raw_value = ptr::null_mut();
    let hint_ptr = Box::into_raw(Box::new((hint, finalize_callback)));
    // `finalize` below reclaims `data`; on the copy fallback the value must
    // point at the engine-owned copy instead.
    let mut data_ptr: *mut c_void = data.cast();
    unsafe {
      let status = sys::napi_create_external_arraybuffer(
        self.0,
        if length == 0 {
          // Rust uses 0x1 as the data pointer for empty buffers,
          // but NAPI/V8 only allows multiple buffers to have
          // the same data pointer if it's 0x0.
          ptr::null_mut()
        } else {
          data as *mut c_void
        },
        length,
        Some(
          raw_finalize_with_custom_callback::<Hint, Finalize>
            as unsafe extern "C" fn(
              env: sys::napi_env,
              finalize_data: *mut c_void,
              finalize_hint: *mut c_void,
            ),
        ),
        hint_ptr.cast(),
        &mut raw_value,
      );
      if status == sys::Status::napi_no_external_buffers_allowed {
        let (hint, finalize) = *Box::from_raw(hint_ptr);
        let mut underlying_data = ptr::null_mut();
        let status =
          sys::napi_create_arraybuffer(self.0, length, &mut underlying_data, &mut raw_value);
        // Copy data before calling finalize, since finalize may free the source data
        if status == sys::Status::napi_ok && length > 0 {
          ptr::copy_nonoverlapping(data, underlying_data.cast(), length);
        }
        // Always call finalize to clean up caller's resources, even on error
        finalize(*self, hint);
        check_status!(status, "Failed to create arraybuffer")?;
        if length > 0 {
          data_ptr = underlying_data;
        }
      } else {
        check_status!(status)?;
      }
    };
    Ok(JsArrayBufferValue::new(
      JsArrayBuffer(Value {
        env: self.0,
        value: raw_value,
        value_type: ValueType::Object,
      }),
      data_ptr,
      length,
    ))
  }

  #[deprecated(since = "3.0.0", note = "Please use `JsObjectValue::wrap` instead")]
  #[allow(clippy::needless_pass_by_ref_mut)]
  pub fn wrap<T: 'static>(
    &self,
    js_object: &mut JsObject,
    native_object: T,
    size_hint: Option<usize>,
  ) -> Result<()> {
    let tagged_object = Box::into_raw(Box::new(TaggedObject::new(native_object)));
    let size_hint_ptr = Box::into_raw(Box::new(size_hint.unwrap_or(0) as i64));
    if let Err(err) = check_status!(unsafe {
      sys::napi_wrap(
        self.0,
        js_object.0.value,
        tagged_object.cast(),
        Some(finalize_tagged_object::<T>),
        size_hint_ptr.cast(),
        ptr::null_mut(),
      )
    }) {
      drop(unsafe { Box::from_raw(tagged_object) });
      drop(unsafe { Box::from_raw(size_hint_ptr) });
      return Err(err);
    }
    // Same payload registry as `JsObjectValue::wrap`; see that method.
    register_payload(tagged_object.cast());
    Ok(())
  }

  #[deprecated(since = "3.0.0", note = "Please use `JsObjectValue::unwrap` instead")]
  #[allow(clippy::mut_from_ref)]
  pub fn unwrap<T: 'static>(&self, js_object: &JsObject) -> Result<&mut T> {
    unsafe {
      let tagged_object = unwrap_tagged_object::<T>(self.0, js_object.0.value)?;
      (*tagged_object).object.as_mut().ok_or_else(|| {
        Error::new(
          Status::InvalidArg,
          "Invalid argument, nothing attach to js_object".to_owned(),
        )
      })
    }
  }

  #[deprecated(
    since = "3.0.0",
    note = "Please use `JsObjectValue::drop_wrapped` instead"
  )]
  pub fn drop_wrapped<T: 'static>(&self, js_object: &JsObject) -> Result<()> {
    unsafe {
      // Validate before detaching: on mismatch the wrap and its finalizer must
      // stay intact.
      unwrap_tagged_object::<T>(self.0, js_object.0.value)?;
      let mut detached = ptr::null_mut();
      check_status!(sys::napi_remove_wrap(
        self.0,
        js_object.0.value,
        &mut detached,
      ))?;
      unregister_payload(detached);
      drop(Box::from_raw(detached as *mut TaggedObject<T>));
      Ok(())
    }
  }

  #[deprecated(since = "3.0.0", note = "Please use `Ref::new` instead")]
  /// This API create a new reference with the initial 1 ref count to the Object passed in.
  pub fn create_reference<'env, T>(&self, value: &T) -> Result<Ref<T>>
  where
    T: JsValue<'env>,
  {
    Ref::new(self, value)
  }

  #[deprecated(since = "3.0.0", note = "Please use `Ref::get_value` instead")]
  /// Get reference value from `Ref` with type check
  pub fn get_reference_value<T>(&self, reference: &Ref<T>) -> Result<T>
  where
    T: FromNapiValue,
  {
    let mut js_value = ptr::null_mut();
    check_status!(unsafe {
      sys::napi_get_reference_value(self.0, reference.raw_ref, &mut js_value)
    })?;
    unsafe { T::from_napi_value(self.0, js_value) }
  }

  #[deprecated(since = "3.0.0", note = "Please use `ObjectRef::get_value` instead")]
  /// Get reference value from `Ref` without type check
  ///
  /// Using this API if you are sure the type of `T` is matched with provided `Ref<()>`.
  ///
  /// If type mismatched, calling `T::method` would return `Err`.
  pub fn get_reference_value_unchecked<T>(&self, reference: &Ref<T>) -> Result<T>
  where
    T: FromNapiValue,
  {
    let mut js_value = ptr::null_mut();
    check_status!(unsafe {
      sys::napi_get_reference_value(self.0, reference.raw_ref, &mut js_value)
    })?;
    unsafe { T::from_napi_value(self.0, js_value) }
  }

  #[deprecated(since = "3.0.0", note = "Please use `External::new` instead")]
  /// If `size_hint` provided, `Env::adjust_external_memory` will be called under the hood.
  ///
  /// If no `size_hint` provided, global garbage collections will be triggered less times than expected.
  ///
  /// If getting the exact `native_object` size is difficult, you can provide an approximate value, it's only effect to the GC.
  pub fn create_external<'env, T: 'static>(
    &'env self,
    native_object: T,
    size_hint: Option<i64>,
  ) -> Result<JsExternal<'env>> {
    let mut object_value = ptr::null_mut();
    let tagged_object = Box::into_raw(Box::new(TaggedObject::new(native_object)));
    let size_hint_ptr = Box::into_raw(Box::new(size_hint.unwrap_or(0)));
    if let Err(err) = check_status!(unsafe {
      sys::napi_create_external(
        self.0,
        tagged_object.cast(),
        Some(finalize_external_payload::<TaggedObject<T>>),
        size_hint_ptr.cast(),
        &mut object_value,
      )
    }) {
      drop(unsafe { Box::from_raw(tagged_object) });
      drop(unsafe { Box::from_raw(size_hint_ptr) });
      return Err(err);
    }
    // Register the payload so `get_value_external` can confirm it is a live
    // `TaggedObject` produced by this API before dereferencing it.
    register_native_payload::<TaggedObject<T>>(tagged_object.cast());
    if let Some(changed) = size_hint {
      if changed != 0 {
        let mut adjusted_value = 0i64;
        check_status!(unsafe {
          sys::napi_adjust_external_memory(self.0, changed, &mut adjusted_value)
        })?;
      }
    };
    unsafe { JsExternal::from_napi_value(self.0, object_value) }
  }

  #[deprecated(since = "3.0.0", note = "Please use `&External` instead")]
  #[allow(clippy::mut_from_ref)]
  pub fn get_value_external<T: 'static>(&self, js_external: &JsExternal) -> Result<&mut T> {
    unsafe {
      let mut unknown_tagged_object = ptr::null_mut();
      check_status!(sys::napi_get_value_external(
        self.0,
        js_external.0.value,
        &mut unknown_tagged_object,
      ))?;

      // The payload pointer is untyped; registry membership proves it is a
      // live `TaggedObject<T>` produced by `Env::create_external` in this
      // binary before any dereference.
      if unknown_tagged_object.is_null()
        || !is_registered_native_payload::<TaggedObject<T>>(unknown_tagged_object)
      {
        return Err(Error::new(
          Status::InvalidArg,
          "T on get_value_external is not the type of wrapped object".to_owned(),
        ));
      }
      let tagged_object = unknown_tagged_object as *mut TaggedObject<T>;
      (*tagged_object).object.as_mut().ok_or_else(|| {
        Error::new(
          Status::InvalidArg,
          "nothing attach to js_external".to_owned(),
        )
      })
    }
  }

  #[cfg(feature = "napi4")]
  #[deprecated(
    since = "2.17.0",
    note = "Please use `Function::build_threadsafe_function` instead"
  )]
  #[allow(deprecated)]
  pub fn create_threadsafe_function<
    T: 'static + Send,
    V: 'static + JsValuesTupleIntoVec,
    R: 'static + Send + FnMut(ThreadsafeCallContext<T>) -> Result<V>,
  >(
    &self,
    func: &JsFunction,
    _max_queue_size: usize,
    callback: R,
  ) -> Result<ThreadsafeFunction<T, Unknown<'_>, V>> {
    ThreadsafeFunction::<T, Unknown, V>::create(self.0, func.0.value, callback)
  }

  #[cfg(all(
    any(feature = "tokio_rt", feature = "async-runtime"),
    feature = "napi4"
  ))]
  #[deprecated(since = "3.0.0", note = "Please use `Env::spawn_future` instead")]
  pub fn execute_tokio_future<
    T: 'static + Send,
    V: 'static + ToNapiValue,
    F: 'static + Send + Future<Output = Result<T>>,
    R: 'static + FnOnce(&mut Env, T) -> Result<V>,
  >(
    &self,
    fut: F,
    resolver: R,
  ) -> Result<JsObject> {
    use crate::tokio_runtime;

    let promise = tokio_runtime::execute_tokio_future(self.0, fut, |env, val| unsafe {
      resolver(&mut Env::from_raw(env), val).and_then(|v| ToNapiValue::to_napi_value(env, v))
    })?;

    Ok(unsafe { JsObject::from_raw_unchecked(self.0, promise) })
  }
}

unsafe extern "C" fn drop_buffer(
  _env: sys::napi_env,
  finalize_data: *mut c_void,
  hint: *mut c_void,
) {
  let length_ptr = hint as *mut (usize, usize);
  let (length, cap) = unsafe { *Box::from_raw(length_ptr) };
  if length == 0 || finalize_data.is_null() {
    return;
  }
  mem::drop(unsafe { Vec::from_raw_parts(finalize_data as *mut u8, length, cap) });
}
