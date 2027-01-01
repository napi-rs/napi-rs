use crate::{sys, Error, Status};
use std::ffi::CStr;

#[derive(Debug, Clone, Copy)]
pub struct NodeVersion {
  pub major: u32,
  pub minor: u32,
  pub patch: u32,
  pub release: &'static str,
}

impl NodeVersion {
  /// Converts a raw Node-API version struct into a [`NodeVersion`].
  ///
  /// # Safety
  ///
  /// `value.release` must point to a valid NUL-terminated byte string that
  /// remains valid for the `'static` lifetime.
  pub(crate) unsafe fn from_raw(value: &sys::napi_node_version) -> Result<Self, Error> {
    Ok(NodeVersion {
      major: value.major,
      minor: value.minor,
      patch: value.patch,
      release: unsafe {
        CStr::from_ptr(value.release)
          .to_str()
          .map_err(|_| Error::new(Status::StringExpected, "Invalid release name".to_owned()))?
      },
    })
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn converts_raw_version() {
    static RELEASE: &CStr = c"v22.1.0";
    let raw = sys::napi_node_version {
      major: 22,
      minor: 1,
      patch: 0,
      release: RELEASE.as_ptr(),
    };

    let version = unsafe { NodeVersion::from_raw(&raw) }.expect("valid release name");

    assert_eq!(version.major, 22);
    assert_eq!(version.minor, 1);
    assert_eq!(version.patch, 0);
    assert_eq!(version.release, "v22.1.0");
  }

  #[test]
  fn rejects_invalid_release_name() {
    static RELEASE: [u8; 2] = [0xff, 0];
    let raw = sys::napi_node_version {
      major: 22,
      minor: 1,
      patch: 0,
      release: RELEASE.as_ptr().cast(),
    };

    assert!(unsafe { NodeVersion::from_raw(&raw) }.is_err());
  }
}
