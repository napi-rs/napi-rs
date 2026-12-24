use std::ffi::c_void;
use std::mem;
use std::ops::Deref;
use std::ptr;

#[cfg(target_family = "wasm")]
use super::emnapi_sync_memory;
use super::TypedArrayType;
#[cfg(all(feature = "napi4", not(feature = "noop")))]
use crate::bindgen_prelude::{custom_gc_handle_for_env, CustomGcHandle};
use crate::{
  bindgen_prelude::{FromNapiValue, ToNapiValue, TypeName, ValidateNapiValue},
  check_status, sys, Error, Result, Status,
};

trait Finalizer {
  type RustType;

  fn finalizer_notify(&self) -> *mut dyn FnOnce(*mut Self::RustType, usize);
}

macro_rules! impl_typed_array {
  ($name:ident, $rust_type:ident, $typed_array_type:expr) => {
    pub struct $name {
      data: *mut $rust_type,
      length: usize,
      capacity: usize,
      #[allow(unused)]
      byte_offset: usize,
      raw: Option<(crate::sys::napi_ref, crate::sys::napi_env)>,
      #[cfg(all(feature = "napi4", not(feature = "noop")))]
      custom_gc_handle: Option<std::sync::Arc<CustomGcHandle>>,
      finalizer_notify: *mut dyn FnOnce(*mut $rust_type, usize),
    }

    /// SAFETY: This is undefined behavior, as the JS side may always modify the underlying buffer,
    /// without synchronization. Also see the docs for the `DerfMut` impl.
    unsafe impl Send for $name {}
    unsafe impl Sync for $name {}

    impl Finalizer for $name {
      type RustType = $rust_type;

      fn finalizer_notify(&self) -> *mut dyn FnOnce(*mut Self::RustType, usize) {
        self.finalizer_notify
      }
    }

    impl Drop for $name {
      fn drop(&mut self) {
        if let Some((ref_, env)) = self.raw {
          // If the ref is null, it means the TypedArray has been called `ToNapiValue::to_napi_value`, and the `ref` has been deleted
          // If the env is null, it means the TypedArray is copied in `&mut TypedArray ToNapiValue::to_napi_value`, and the `ref` will be deleted in the raw TypedArray
          if ref_.is_null() || env.is_null() {
            return;
          }
          #[cfg(all(feature = "napi4", not(feature = "noop")))]
          {
            if let Some(handle) = self.custom_gc_handle.as_ref() {
              // On the env's JS thread while the env runs: delete now. Anywhere else, the handle
              // keeps the reference for the JS thread to delete.
              CustomGcHandle::release_ref(handle, ref_, || {
                let mut ref_count = 0;
                crate::check_status_or_throw!(
                  env,
                  unsafe { sys::napi_reference_unref(env, ref_, &mut ref_count) },
                  "Failed to unref ArrayBuffer reference in drop"
                );
                debug_assert!(
                  ref_count == 0,
                  "ArrayBuffer reference count in ArrayBuffer::drop is not zero"
                );
                crate::check_status_or_throw!(
                  env,
                  unsafe { sys::napi_delete_reference(env, ref_) },
                  "Failed to delete ArrayBuffer reference in drop"
                );
              });
              return;
            }
            // handle == None -> fall through (under napi4 this is practically unreachable
            // for a ref-carrying value: since #3357 `create_custom_gc` installs the per-env
            // handle BEFORE any module-init callback runs, so any value captured via
            // FromNapiValue on a registered JS thread records a real handle, not None).
          }
          let mut ref_count = 0;
          crate::check_status_or_throw!(
            env,
            unsafe { sys::napi_reference_unref(env, ref_, &mut ref_count) },
            "Failed to unref ArrayBuffer reference in drop"
          );
          debug_assert!(
            ref_count == 0,
            "ArrayBuffer reference count in ArrayBuffer::drop is not zero"
          );
          crate::check_status_or_throw!(
            env,
            unsafe { sys::napi_delete_reference(env, ref_) },
            "Failed to delete ArrayBuffer reference in drop"
          );
          return;
        }
        // If the `finalizer_notify` is not null, it means the data is external, and we call the finalizer instead of the `Vec::from_raw_parts`
        if !self.finalizer_notify().is_null() {
          let finalizer = unsafe { Box::from_raw(self.finalizer_notify) };
          (finalizer)(self.data, self.length);
          return;
        }
        if !self.data.is_null() {
          unsafe { Vec::from_raw_parts(self.data, self.length, self.capacity) };
        }
      }
    }

    impl $name {
      /// Copy the elements written through `as_mut()` back to the JS view. Under emnapi
      /// the data of a TypedArray received from JS is a wasm-side copy of its buffer.
      #[cfg(target_family = "wasm")]
      pub fn sync(&mut self, env: &crate::Env) {
        if let Some((reference, _)) = self.raw {
          let mut value = ptr::null_mut();
          crate::check_status_or_throw!(
            env.raw(),
            unsafe { crate::sys::napi_get_reference_value(env.raw(), reference, &mut value) },
            "Failed to get reference value from TypedArray while syncing"
          );
          let mut view_length = 0;
          crate::check_status_or_throw!(
            env.raw(),
            unsafe {
              crate::sys::napi_get_typedarray_info(
                env.raw(),
                value,
                &mut ($typed_array_type as i32) as *mut i32,
                &mut view_length,
                ptr::null_mut(),
                ptr::null_mut(),
                &mut self.byte_offset as *mut usize,
              )
            },
            "Failed to get TypedArray info while syncing"
          );
          // Never sync more than the `capacity` elements that `from_napi_value` saw. For a
          // length-tracking view that JS has grown since, emnapi would copy unrelated wasm heap
          // bytes into JS. This cannot help when emnapi had already copied the buffer before it
          // grew: emnapi reuses that smaller copy, which is an emnapi bug. After
          // `ToNapiValue for &mut Self` hands the data to JS, `capacity` is 0, so this is a no-op.
          self.length = view_length.min(self.capacity);
          // Nothing to copy, and emnapi throws "Unknown ArrayBuffer address" for an empty
          // buffer before it checks the length.
          if self.length == 0 {
            return;
          }
          // Pass the view itself with offset 0: emnapi applies the view's byteOffset on
          // both sides. The length is in bytes.
          crate::check_status_or_throw!(
            env.raw(),
            unsafe {
              emnapi_sync_memory(
                env.raw(),
                false,
                &mut value,
                0,
                self.length * mem::size_of::<$rust_type>(),
              )
            },
            "Failed to sync memory"
          );
        } else {
          return;
        }
      }

      pub fn new(mut data: Vec<$rust_type>) -> Self {
        data.shrink_to_fit();
        let ret = $name {
          data: data.as_mut_ptr(),
          length: data.len(),
          capacity: data.capacity(),
          byte_offset: 0,
          raw: None,
          #[cfg(all(feature = "napi4", not(feature = "noop")))]
          custom_gc_handle: None,
          finalizer_notify: ptr::null_mut::<fn(*mut $rust_type, usize)>(),
        };
        mem::forget(data);
        ret
      }

      pub fn with_data_copied<D>(data: D) -> Self
      where
        D: AsRef<[$rust_type]>,
      {
        let mut data_copied = data.as_ref().to_vec();
        let ret = $name {
          data: data_copied.as_mut_ptr(),
          length: data.as_ref().len(),
          capacity: data_copied.capacity(),
          finalizer_notify: ptr::null_mut::<fn(*mut $rust_type, usize)>(),
          raw: None,
          #[cfg(all(feature = "napi4", not(feature = "noop")))]
          custom_gc_handle: None,
          byte_offset: 0,
        };
        mem::forget(data_copied);
        ret
      }

      /// # Safety
      ///
      /// The caller will be notified when the data is deallocated by vm
      pub unsafe fn with_external_data<F>(data: *mut $rust_type, length: usize, notify: F) -> Self
      where
        F: 'static + FnOnce(*mut $rust_type, usize),
      {
        $name {
          data,
          length,
          capacity: length,
          finalizer_notify: Box::into_raw(Box::new(notify)),
          raw: None,
          #[cfg(all(feature = "napi4", not(feature = "noop")))]
          custom_gc_handle: None,
          byte_offset: 0,
        }
      }

      #[allow(clippy::should_implement_trait)]
      /// # Safety
      ///
      /// This is literally undefined behavior, as the JS side may always modify the underlying buffer,
      /// without synchronization.
      pub unsafe fn as_mut(&mut self) -> &mut [$rust_type] {
        if self.data.is_null() {
          return &mut [];
        }

        unsafe { std::slice::from_raw_parts_mut(self.data, self.length) }
      }
    }

    impl Deref for $name {
      type Target = [$rust_type];

      fn deref(&self) -> &Self::Target {
        self.as_ref()
      }
    }

    impl AsRef<[$rust_type]> for $name {
      fn as_ref(&self) -> &[$rust_type] {
        if self.data.is_null() {
          return &[];
        }

        unsafe { std::slice::from_raw_parts(self.data, self.length) }
      }
    }

    impl TypeName for $name {
      fn type_name() -> &'static str {
        concat!("TypedArray<", stringify!($rust_type), ">")
      }

      fn value_type() -> crate::ValueType {
        crate::ValueType::Object
      }
    }

    impl ValidateNapiValue for $name {
      unsafe fn validate(
        env: sys::napi_env,
        napi_val: sys::napi_value,
      ) -> Result<crate::sys::napi_value> {
        let mut is_typed_array = false;
        check_status!(
          unsafe { sys::napi_is_typedarray(env, napi_val, &mut is_typed_array) },
          "Failed to check if value is typed array"
        )?;
        if !is_typed_array {
          return Err(Error::new(
            Status::InvalidArg,
            "Expected a TypedArray value".to_owned(),
          ));
        }
        Ok(ptr::null_mut())
      }
    }

    impl FromNapiValue for $name {
      unsafe fn from_napi_value(env: sys::napi_env, napi_val: sys::napi_value) -> Result<Self> {
        let mut typed_array_type = 0;
        let mut length = 0;
        let mut data = ptr::null_mut();
        let mut array_buffer = ptr::null_mut();
        let mut byte_offset = 0;
        let mut ref_ = ptr::null_mut();
        check_status!(
          unsafe { sys::napi_create_reference(env, napi_val, 1, &mut ref_) },
          "Failed to create reference from TypedArray"
        )?;
        let status = unsafe {
          sys::napi_get_typedarray_info(
            env,
            napi_val,
            &mut typed_array_type,
            &mut length,
            &mut data,
            &mut array_buffer,
            &mut byte_offset,
          )
        };
        if status != sys::Status::napi_ok || typed_array_type != $typed_array_type as i32 {
          // Nothing owns `ref_` yet: delete it, or the value is never collected.
          unsafe { sys::napi_delete_reference(env, ref_) };
          check_status!(status, "Get TypedArray info failed")?;
          return Err(Error::new(
            Status::InvalidArg,
            format!(
              "Expected {}, got {}Array",
              stringify!($name),
              TypedArrayType::from(typed_array_type).as_ref()
            ),
          ));
        }
        Ok($name {
          data: data.cast(),
          length,
          capacity: length,
          byte_offset,
          raw: Some((ref_, env)),
          #[cfg(all(feature = "napi4", not(feature = "noop")))]
          custom_gc_handle: custom_gc_handle_for_env(env),
          finalizer_notify: ptr::null_mut::<fn(*mut $rust_type, usize)>(),
        })
      }
    }

    impl ToNapiValue for $name {
      unsafe fn to_napi_value(env: sys::napi_env, mut val: Self) -> Result<sys::napi_value> {
        if let Some((ref_, _)) = val.raw {
          let mut napi_value = std::ptr::null_mut();
          check_status!(
            unsafe { sys::napi_get_reference_value(env, ref_, &mut napi_value) },
            "Failed to get reference from ArrayBuffer"
          )?;
          check_status!(
            unsafe { sys::napi_delete_reference(env, ref_) },
            "Failed to delete reference in ArrayBuffer::to_napi_value"
          )?;
          val.raw = Some((ptr::null_mut(), ptr::null_mut()));
          return Ok(napi_value);
        }
        let mut arraybuffer_value = ptr::null_mut();
        let ratio = mem::size_of::<$rust_type>();
        let val_length = val.length;
        let length = val_length * ratio;
        let val_data = val.data;
        if length == 0 {
          // Rust uses 0x1 as the data pointer for empty buffers,
          // but NAPI/V8 only allows multiple buffers to have
          // the same data pointer if it's 0x0.
          check_status!(
            unsafe {
              sys::napi_create_arraybuffer(env, length, ptr::null_mut(), &mut arraybuffer_value)
            },
            "Create external arraybuffer failed"
          )?;
        } else {
          let hint_ptr = Box::into_raw(Box::new(val));
          let mut status = unsafe {
            sys::napi_create_external_arraybuffer(
              env,
              val_data.cast(),
              length,
              Some(finalizer::<$rust_type, $name>),
              hint_ptr.cast(),
              &mut arraybuffer_value,
            )
          };
          if status == napi_sys::Status::napi_no_external_buffers_allowed {
            let hint = unsafe { Box::from_raw(hint_ptr) };
            let mut underlying_data = ptr::null_mut();
            status = unsafe {
              sys::napi_create_arraybuffer(
                env,
                length,
                &mut underlying_data,
                &mut arraybuffer_value,
              )
            };
            check_status!(status, "Create external arraybuffer failed")?;
            if length > 0 {
              unsafe { std::ptr::copy_nonoverlapping(hint.data.cast(), underlying_data, length) };
            }
          } else {
            check_status!(status, "Create external arraybuffer failed")?;
          }
        }
        let mut napi_val = ptr::null_mut();
        check_status!(
          unsafe {
            sys::napi_create_typedarray(
              env,
              $typed_array_type as i32,
              val_length,
              arraybuffer_value,
              0,
              &mut napi_val,
            )
          },
          "Create TypedArray failed"
        )?;
        Ok(napi_val)
      }
    }

    impl ToNapiValue for &mut $name {
      unsafe fn to_napi_value(env: sys::napi_env, val: Self) -> Result<sys::napi_value> {
        if let Some((ref_, _)) = val.raw {
          let mut napi_value = std::ptr::null_mut();
          check_status!(
            unsafe { sys::napi_get_reference_value(env, ref_, &mut napi_value) },
            "Failed to get reference from ArrayBuffer"
          )?;
          return Ok(napi_value);
        }
        let mut arraybuffer_value = ptr::null_mut();
        let ratio = mem::size_of::<$rust_type>();
        let val_length = val.length;
        let length = val_length * ratio;
        let val_data = val.data;
        let mut copied_val = None;
        if length == 0 {
          // Rust uses 0x1 as the data pointer for empty buffers,
          // but NAPI/V8 only allows multiple buffers to have
          // the same data pointer if it's 0x0.
          check_status!(
            unsafe {
              sys::napi_create_arraybuffer(env, length, ptr::null_mut(), &mut arraybuffer_value)
            },
            "Create external arraybuffer failed"
          )?;
        } else {
          // manually copy the data instead of implement `Clone` & `Copy` for TypedArray
          // the TypedArray can't be copied if raw is not None
          let val_copy = $name {
            data: val.data,
            length: val.length,
            capacity: val.capacity,
            byte_offset: val.byte_offset,
            raw: None,
            #[cfg(all(feature = "napi4", not(feature = "noop")))]
            custom_gc_handle: None,
            finalizer_notify: val.finalizer_notify,
          };
          let hint_ref: &mut $name = Box::leak(Box::new(val_copy));
          let hint_ptr = hint_ref as *mut $name;
          copied_val = Some(hint_ref);
          let mut status = unsafe {
            sys::napi_create_external_arraybuffer(
              env,
              val_data.cast(),
              length,
              Some(finalizer::<$rust_type, $name>),
              hint_ptr.cast(),
              &mut arraybuffer_value,
            )
          };
          if status == napi_sys::Status::napi_no_external_buffers_allowed {
            let hint = unsafe { Box::from_raw(hint_ptr) };
            // Reset copied_val since hint is being reclaimed and will be dropped
            copied_val = None;
            // Clear val's data fields IMMEDIATELY after reclaiming hint.
            // hint now owns the data and will free it when dropped (including on early return).
            // We must clear val's fields before any check_status! that could return early,
            // otherwise val would have dangling pointers if we return with an error.
            // Note: hint.data still has the valid pointer for the copy operation below.
            val.data = ptr::null_mut();
            val.length = 0;
            val.capacity = 0;
            val.finalizer_notify = ptr::null_mut::<fn(*mut $rust_type, usize)>();
            let mut underlying_data = ptr::null_mut();
            status = unsafe {
              sys::napi_create_arraybuffer(
                env,
                length,
                &mut underlying_data,
                &mut arraybuffer_value,
              )
            };
            check_status!(status, "Create external arraybuffer failed")?;
            if length > 0 {
              unsafe { std::ptr::copy_nonoverlapping(hint.data.cast(), underlying_data, length) };
            }
          } else {
            check_status!(status, "Create external arraybuffer failed")?;
          }
        }
        let mut napi_val = ptr::null_mut();
        check_status!(
          unsafe {
            sys::napi_create_typedarray(
              env,
              $typed_array_type as i32,
              val_length,
              arraybuffer_value,
              0,
              &mut napi_val,
            )
          },
          "Create TypedArray failed"
        )?;
        let mut ref_ = ptr::null_mut();
        check_status!(
          unsafe { sys::napi_create_reference(env, napi_val, 1, &mut ref_) },
          "Failed to delete reference in ArrayBuffer::to_napi_value"
        )?;
        val.raw = Some((ref_, env));
        #[cfg(all(feature = "napi4", not(feature = "noop")))]
        {
          val.custom_gc_handle = custom_gc_handle_for_env(env);
        }
        if let Some(copied_val) = copied_val {
          val.finalizer_notify = ptr::null_mut::<fn(*mut $rust_type, usize)>();
          val.data = ptr::null_mut();
          val.length = 0;
          val.capacity = 0;
          copied_val.raw = Some((ref_, ptr::null_mut()));
        }
        Ok(napi_val)
      }
    }
  };
}

unsafe extern "C" fn finalizer<Data, T: Finalizer<RustType = Data> + AsRef<[Data]>>(
  _env: sys::napi_env,
  _finalize_data: *mut c_void,
  finalize_hint: *mut c_void,
) {
  let data = unsafe { *Box::from_raw(finalize_hint as *mut T) };
  drop(data);
}

impl_typed_array!(Int8Array, i8, TypedArrayType::Int8);
impl_typed_array!(Uint8Array, u8, TypedArrayType::Uint8);
impl_typed_array!(Uint8ClampedArray, u8, TypedArrayType::Uint8Clamped);
impl_typed_array!(Int16Array, i16, TypedArrayType::Int16);
impl_typed_array!(Uint16Array, u16, TypedArrayType::Uint16);
impl_typed_array!(Int32Array, i32, TypedArrayType::Int32);
impl_typed_array!(Uint32Array, u32, TypedArrayType::Uint32);
impl_typed_array!(Float32Array, f32, TypedArrayType::Float32);
impl_typed_array!(Float64Array, f64, TypedArrayType::Float64);
#[cfg(feature = "napi6")]
impl_typed_array!(BigInt64Array, i64, TypedArrayType::BigInt64);
#[cfg(feature = "napi6")]
impl_typed_array!(BigUint64Array, u64, TypedArrayType::BigUint64);

impl Uint8Array {
  /// Create a new JavaScript `Uint8Array` from a Rust `String` without copying the underlying data.
  pub fn from_string(mut s: String) -> Self {
    let len = s.len();
    let cap = s.capacity();
    let ret = Self {
      data: s.as_mut_ptr(),
      length: len,
      capacity: cap,
      finalizer_notify: Box::into_raw(Box::new(move |data, _| {
        drop(unsafe { String::from_raw_parts(data, len, cap) });
      })),
      byte_offset: 0,
      raw: None,
      #[cfg(all(feature = "napi4", not(feature = "noop")))]
      custom_gc_handle: None,
    };
    mem::forget(s);
    ret
  }
}

impl<T: Into<Vec<u8>>> From<T> for Uint8Array {
  fn from(data: T) -> Self {
    Uint8Array::new(data.into())
  }
}

impl<T: Into<Vec<u8>>> From<T> for Uint8ClampedArray {
  fn from(data: T) -> Self {
    Uint8ClampedArray::new(data.into())
  }
}

impl<T: Into<Vec<u16>>> From<T> for Uint16Array {
  fn from(data: T) -> Self {
    Uint16Array::new(data.into())
  }
}

impl<T: Into<Vec<u32>>> From<T> for Uint32Array {
  fn from(data: T) -> Self {
    Uint32Array::new(data.into())
  }
}

impl<T: Into<Vec<i8>>> From<T> for Int8Array {
  fn from(data: T) -> Self {
    Int8Array::new(data.into())
  }
}

impl<T: Into<Vec<i16>>> From<T> for Int16Array {
  fn from(data: T) -> Self {
    Int16Array::new(data.into())
  }
}

impl<T: Into<Vec<i32>>> From<T> for Int32Array {
  fn from(data: T) -> Self {
    Int32Array::new(data.into())
  }
}

impl<T: Into<Vec<f32>>> From<T> for Float32Array {
  fn from(data: T) -> Self {
    Float32Array::new(data.into())
  }
}

impl<T: Into<Vec<f64>>> From<T> for Float64Array {
  fn from(data: T) -> Self {
    Float64Array::new(data.into())
  }
}

#[cfg(feature = "napi6")]
impl<T: Into<Vec<i64>>> From<T> for BigInt64Array {
  fn from(data: T) -> Self {
    BigInt64Array::new(data.into())
  }
}
#[cfg(feature = "napi6")]
impl<T: Into<Vec<u64>>> From<T> for BigUint64Array {
  fn from(data: T) -> Self {
    BigUint64Array::new(data.into())
  }
}
