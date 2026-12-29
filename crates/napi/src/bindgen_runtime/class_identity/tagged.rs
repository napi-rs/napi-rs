use std::ffi::c_void;

use super::{is_disposed_sentinel, rejected_class_error, DISPOSED_SENTINEL_MAX};

/// Nothing is recorded on napi8 native builds: the type tag does this job.
#[derive(Clone, Copy, Default)]
pub(crate) struct ClassId;

#[inline(always)]
#[allow(clippy::extra_unused_type_parameters)]
pub(crate) fn class_id_of<T: 'static>() -> crate::Result<ClassId> {
  Ok(ClassId)
}

/// The sentinel `[Symbol.dispose]()` wraps onto a disposed instance.
pub(crate) fn disposed_sentinel() -> *mut c_void {
  DISPOSED_SENTINEL_MAX as *mut c_void
}

/// Whether `wrapped` is the sentinel of a disposed `T`. On napi8 native builds
/// every caller has already checked the type tag of the object, which names the
/// class.
#[allow(clippy::extra_unused_type_parameters)]
pub(crate) fn is_disposed_sentinel_of<T: ?Sized>(wrapped: *mut c_void) -> bool {
  is_disposed_sentinel(wrapped)
}

/// On napi8 native builds the type tag, checked first at every site, names the
/// class. A disposed instance keeps its tag, so the only payload left to reject
/// is the sentinel its `[Symbol.dispose]()` wrapped in place of the freed `T`.
#[inline(always)]
pub(crate) fn check_class_identity<T>(
  wrapped: *mut c_void,
  class_name: fn() -> &'static str,
) -> crate::Result<()> {
  if is_disposed_sentinel(wrapped) {
    return Err(rejected_class_error::<T>(wrapped, class_name));
  }
  Ok(())
}

#[inline(always)]
pub(crate) fn check_class_identity_strict<T>(
  wrapped: *mut c_void,
  class_name: fn() -> &'static str,
) -> crate::Result<()> {
  check_class_identity::<T>(wrapped, class_name)
}
