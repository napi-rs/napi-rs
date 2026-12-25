/// Defines `$name`, a strong reference to a `$target` value. The call site imports the
/// names that the expansion uses.
macro_rules! impl_value_ref {
  ($(#[$doc:meta])* $name:ident, $target:ident) => {
    $(#[$doc])*
    pub struct $name<const LEAK_CHECK: bool = true> {
      pub(crate) inner: sys::napi_ref,
    }

    unsafe impl<const LEAK_CHECK: bool> Send for $name<LEAK_CHECK> {}

    impl<const LEAK_CHECK: bool> Drop for $name<LEAK_CHECK> {
      fn drop(&mut self) {
        if LEAK_CHECK && !self.inner.is_null() {
          eprintln!(concat!(
            stringify!($name),
            " is not unref, it considered as a memory leak"
          ));
        }
      }
    }

    impl<const LEAK_CHECK: bool> $name<LEAK_CHECK> {
      /// Get the object from the reference
      pub fn get_value<'env>(&self, env: &'env Env) -> Result<$target<'env>> {
        let mut result = ptr::null_mut();
        check_status!(
          unsafe { sys::napi_get_reference_value(env.0, self.inner, &mut result) },
          "Failed to get reference value"
        )?;
        unsafe { $target::from_napi_value(env.0, result) }
      }

      /// Unref the reference
      pub fn unref(mut self, env: &Env) -> Result<()> {
        check_status!(
          unsafe { sys::napi_delete_reference(env.0, self.inner) },
          "delete Ref failed"
        )?;
        self.inner = ptr::null_mut();
        Ok(())
      }
    }

    impl<const LEAK_CHECK: bool> FromNapiValue for $name<LEAK_CHECK> {
      unsafe fn from_napi_value(env: sys::napi_env, napi_val: sys::napi_value) -> Result<Self> {
        let mut ref_ = ptr::null_mut();
        check_status!(
          unsafe { sys::napi_create_reference(env, napi_val, 1, &mut ref_) },
          "Failed to create reference"
        )?;
        Ok(Self { inner: ref_ })
      }
    }

    impl<const LEAK_CHECK: bool> ToNapiValue for &$name<LEAK_CHECK> {
      unsafe fn to_napi_value(env: sys::napi_env, val: Self) -> Result<sys::napi_value> {
        let mut result = ptr::null_mut();
        check_status!(
          unsafe { sys::napi_get_reference_value(env, val.inner, &mut result) },
          "Failed to get reference value"
        )?;
        Ok(result)
      }
    }

    impl<const LEAK_CHECK: bool> ToNapiValue for $name<LEAK_CHECK> {
      unsafe fn to_napi_value(env: sys::napi_env, mut val: Self) -> Result<sys::napi_value> {
        let mut result = ptr::null_mut();
        check_status!(
          unsafe { sys::napi_get_reference_value(env, val.inner, &mut result) },
          "Failed to get reference value"
        )?;
        check_status!(
          unsafe { sys::napi_delete_reference(env, val.inner) },
          "delete Ref failed"
        )?;
        val.inner = ptr::null_mut();
        drop(val);
        Ok(result)
      }
    }
  };
}

pub(crate) use impl_value_ref;
