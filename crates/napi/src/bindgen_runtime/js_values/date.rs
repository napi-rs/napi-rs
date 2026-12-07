use std::ptr;
#[cfg(feature = "chrono_date")]
use std::str::FromStr;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[cfg(feature = "chrono_date")]
use chrono::{DateTime, Local, LocalResult, NaiveDateTime, TimeZone};

use crate::{bindgen_prelude::*, check_status, sys, ValueType};

/// Inclusive ECMAScript time range, in milliseconds since the Unix epoch.
///
/// https://tc39.es/ecma262/#sec-time-values-and-time-range
const JS_DATE_MIN_MS: i64 = -8_640_000_000_000_000;
const JS_DATE_MAX_MS: i64 = 8_640_000_000_000_000;

pub(crate) unsafe fn validate_js_date(
  env: sys::napi_env,
  napi_val: sys::napi_value,
) -> Result<sys::napi_value> {
  let mut is_date = false;
  check_status!(unsafe { sys::napi_is_date(env, napi_val, &mut is_date) })?;
  if !is_date {
    return Err(Error::new(
      Status::InvalidArg,
      "Expected a Date object".to_owned(),
    ));
  }

  Ok(ptr::null_mut())
}

pub(crate) unsafe fn create_js_date(env: sys::napi_env, millis: f64) -> Result<sys::napi_value> {
  let mut js_date = ptr::null_mut();
  check_status!(unsafe { sys::napi_create_date(env, millis, &mut js_date) })?;
  Ok(js_date)
}

pub(crate) unsafe fn js_date_value(env: sys::napi_env, napi_val: sys::napi_value) -> Result<f64> {
  let mut millis = 0.0;
  check_status!(unsafe { sys::napi_get_date_value(env, napi_val, &mut millis) })?;
  Ok(millis)
}

fn js_date_out_of_range() -> Error {
  Error::new(
    Status::InvalidArg,
    "Date is outside the range representable by JavaScript Date".to_owned(),
  )
}

fn invalid_js_date() -> Error {
  Error::new(Status::DateExpected, "Found invalid date".to_owned())
}

fn system_time_expected() -> Error {
  Error::new(
    Status::DateExpected,
    "Failed to convert napi value into rust type `SystemTime`".to_owned(),
  )
}

fn system_time_out_of_range() -> Error {
  Error::new(
    Status::InvalidArg,
    "SystemTime is outside the range representable on this platform".to_owned(),
  )
}

/// Milliseconds since the Unix epoch, rounded down to the whole millisecond
/// like `chrono::DateTime::timestamp_millis`, so an instant just before the
/// epoch maps to `-1`, not `0`. Leap seconds are ignored, matching ECMAScript
/// and [`Env::create_date`](crate::Env::create_date).
///
/// Returns an error when the rounded instant is outside the ECMAScript time
/// range.
fn system_time_to_epoch_millis(time: SystemTime) -> Result<i64> {
  let millis = match time.duration_since(UNIX_EPOCH) {
    Ok(duration) => i64::try_from(duration.as_millis()).map_err(|_| js_date_out_of_range())?,
    Err(earlier) => {
      let duration = earlier.duration();
      let partial_millisecond = u128::from(duration.subsec_nanos() % 1_000_000 != 0);
      let millis = i64::try_from(duration.as_millis() + partial_millisecond)
        .map_err(|_| js_date_out_of_range())?;
      millis.checked_neg().ok_or_else(js_date_out_of_range)?
    }
  };
  if !(JS_DATE_MIN_MS..=JS_DATE_MAX_MS).contains(&millis) {
    return Err(js_date_out_of_range());
  }
  Ok(millis)
}

/// `millis` is rounded down before the range check, the same direction as
/// [`system_time_to_epoch_millis`]. A JavaScript Date always holds a whole
/// number, so this only matters for callers passing raw values. Non-finite
/// values are invalid dates. An instant inside the ECMAScript range can still
/// fail when it does not fit in the platform `SystemTime` (Windows starts at
/// 1601-01-01).
fn system_time_from_epoch_millis(millis: f64) -> Result<SystemTime> {
  if !millis.is_finite() {
    return Err(invalid_js_date());
  }
  let millis = millis.floor() as i64;
  if !(JS_DATE_MIN_MS..=JS_DATE_MAX_MS).contains(&millis) {
    return Err(js_date_out_of_range());
  }
  let instant = if millis >= 0 {
    UNIX_EPOCH.checked_add(Duration::from_millis(millis as u64))
  } else {
    UNIX_EPOCH.checked_sub(Duration::from_millis(millis.unsigned_abs()))
  };
  instant.ok_or_else(system_time_out_of_range)
}

#[cfg(feature = "chrono_date")]
impl<Tz: TimeZone> TypeName for DateTime<Tz> {
  fn type_name() -> &'static str {
    "DateTime"
  }

  fn value_type() -> ValueType {
    ValueType::Object
  }
}

#[cfg(feature = "chrono_date")]
impl<Tz: TimeZone> ValidateNapiValue for DateTime<Tz> {
  unsafe fn validate(env: sys::napi_env, napi_val: sys::napi_value) -> Result<sys::napi_value> {
    unsafe { validate_js_date(env, napi_val) }
  }
}

#[cfg(feature = "chrono_date")]
impl ToNapiValue for NaiveDateTime {
  unsafe fn to_napi_value(env: sys::napi_env, val: NaiveDateTime) -> Result<sys::napi_value> {
    let millis_since_epoch_utc = val.and_utc().timestamp_millis() as f64;

    unsafe { create_js_date(env, millis_since_epoch_utc) }.map_err(|err| {
      Error::new(
        err.status,
        "Failed to convert rust type `NaiveDateTime` into napi value".to_owned(),
      )
    })
  }
}

#[cfg(feature = "chrono_date")]
impl FromNapiValue for NaiveDateTime {
  unsafe fn from_napi_value(env: sys::napi_env, napi_val: sys::napi_value) -> Result<Self> {
    let mut to_iso_string = ptr::null_mut();
    check_status!(
      unsafe {
        napi_sys::napi_create_string_utf8(
          env,
          c"toISOString".as_ptr().cast(),
          11,
          &mut to_iso_string,
        )
      },
      "create toISOString JavaScript string failed"
    )?;
    let mut to_iso_string_method = ptr::null_mut();
    check_status!(
      unsafe { sys::napi_get_property(env, napi_val, to_iso_string, &mut to_iso_string_method) },
      "get toISOString method failed"
    )?;
    let mut iso_string_value = ptr::null_mut();
    check_status!(
      unsafe {
        sys::napi_call_function(
          env,
          napi_val,
          to_iso_string_method,
          0,
          ptr::null(),
          &mut iso_string_value,
        )
      },
      "Call toISOString on Date Object failed"
    )?;

    let mut iso_string_length = 0;
    check_status!(
      unsafe {
        sys::napi_get_value_string_utf8(
          env,
          iso_string_value,
          ptr::null_mut(),
          0,
          &mut iso_string_length,
        )
      },
      "Get ISOString length failed"
    )?;
    let mut iso_string = String::with_capacity(iso_string_length + 1);
    check_status!(
      unsafe {
        sys::napi_get_value_string_utf8(
          env,
          iso_string_value,
          iso_string.as_mut_ptr().cast(),
          iso_string_length,
          &mut iso_string_length,
        )
      },
      "Get ISOString length failed"
    )?;

    unsafe { iso_string.as_mut_vec().set_len(iso_string_length) };

    let naive = NaiveDateTime::from_str(iso_string.as_str()).map_err(|err| {
      Error::new(
        Status::InvalidArg,
        format!("Failed to convert napi value into rust type `NaiveDateTime` {err} {iso_string}"),
      )
    })?;

    Ok(naive)
  }
}

#[cfg(feature = "chrono_date")]
impl<Tz: TimeZone> ToNapiValue for DateTime<Tz> {
  unsafe fn to_napi_value(env: sys::napi_env, val: DateTime<Tz>) -> Result<sys::napi_value> {
    let millis_since_epoch_utc = val.timestamp_millis() as f64;

    unsafe { create_js_date(env, millis_since_epoch_utc) }.map_err(|err| {
      Error::new(
        err.status,
        "Failed to convert rust type `DateTime` into napi value".to_owned(),
      )
    })
  }
}

#[cfg(feature = "chrono_date")]
impl<Tz: TimeZone> FromNapiValue for DateTime<Tz>
where
  DateTime<Tz>: From<DateTime<Local>>,
{
  unsafe fn from_napi_value(env: sys::napi_env, napi_val: sys::napi_value) -> Result<Self> {
    let milliseconds_since_epoch_utc = unsafe { js_date_value(env, napi_val) }.map_err(|err| {
      Error::new(
        err.status,
        "Failed to convert napi value into rust type `DateTime`".to_owned(),
      )
    })?;

    match Local.timestamp_millis_opt(milliseconds_since_epoch_utc as i64) {
      LocalResult::Single(dt) => Ok(dt.into()),
      _ => Err(Error::new(
        Status::DateExpected,
        "Found invalid date".to_owned(),
      )),
    }
  }
}

impl TypeName for SystemTime {
  fn type_name() -> &'static str {
    "SystemTime"
  }

  fn value_type() -> ValueType {
    ValueType::Object
  }
}

impl ValidateNapiValue for SystemTime {
  unsafe fn validate(env: sys::napi_env, napi_val: sys::napi_value) -> Result<sys::napi_value> {
    unsafe { validate_js_date(env, napi_val) }.map_err(|_| system_time_expected())
  }
}

impl ToNapiValue for SystemTime {
  unsafe fn to_napi_value(env: sys::napi_env, val: SystemTime) -> Result<sys::napi_value> {
    let millis = system_time_to_epoch_millis(val)? as f64;
    unsafe { create_js_date(env, millis) }
  }
}

impl FromNapiValue for SystemTime {
  unsafe fn from_napi_value(env: sys::napi_env, napi_val: sys::napi_value) -> Result<Self> {
    // Node reports a non-Date as `DateExpected`, emnapi as `InvalidArg`.
    let millis = unsafe { js_date_value(env, napi_val) }.map_err(|_| system_time_expected())?;
    system_time_from_epoch_millis(millis)
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  /// Seconds from the Windows FILETIME epoch (1601-01-01 UTC) to the Unix epoch.
  /// Windows `SystemTime` cannot represent an earlier instant.
  const WINDOWS_EPOCH_SECS_BEFORE_UNIX: i64 = 11_644_473_600;

  /// Windows `SystemTime` counts 100 ns intervals and drops anything finer.
  const SYSTEM_TIME_RESOLUTION_NANOS: u64 = if cfg!(windows) { 100 } else { 1 };

  #[test]
  fn epoch_and_whole_milliseconds() {
    assert_eq!(system_time_to_epoch_millis(UNIX_EPOCH).unwrap(), 0);
    assert_eq!(system_time_from_epoch_millis(0.0).unwrap(), UNIX_EPOCH);

    let after = UNIX_EPOCH + Duration::from_millis(1);
    assert_eq!(system_time_to_epoch_millis(after).unwrap(), 1);
    assert_eq!(system_time_from_epoch_millis(1.0).unwrap(), after);

    let before = UNIX_EPOCH - Duration::from_millis(1);
    assert_eq!(system_time_to_epoch_millis(before).unwrap(), -1);
    assert_eq!(system_time_from_epoch_millis(-1.0).unwrap(), before);
  }

  #[test]
  fn rounds_sub_millisecond_down() {
    let after = UNIX_EPOCH + Duration::from_nanos(1_500_000);
    assert_eq!(system_time_to_epoch_millis(after).unwrap(), 1);

    let just_after = UNIX_EPOCH + Duration::from_nanos(SYSTEM_TIME_RESOLUTION_NANOS);
    assert_eq!(system_time_to_epoch_millis(just_after).unwrap(), 0);

    let just_before = UNIX_EPOCH - Duration::from_nanos(SYSTEM_TIME_RESOLUTION_NANOS);
    assert_eq!(system_time_to_epoch_millis(just_before).unwrap(), -1);

    let half_before = UNIX_EPOCH - Duration::from_nanos(500_000);
    assert_eq!(system_time_to_epoch_millis(half_before).unwrap(), -1);

    let before = UNIX_EPOCH - Duration::from_nanos(1_500_000);
    assert_eq!(system_time_to_epoch_millis(before).unwrap(), -2);

    let whole_before = UNIX_EPOCH - Duration::from_millis(2);
    assert_eq!(system_time_to_epoch_millis(whole_before).unwrap(), -2);
  }

  #[cfg(feature = "chrono_date")]
  #[test]
  fn matches_chrono_rounding() {
    let step = SYSTEM_TIME_RESOLUTION_NANOS as i64;
    for nanos in [
      -1_500_000 - step,
      -1_500_000,
      -1_000_000 + step,
      -step,
      0,
      step,
      1_000_000 - step,
      1_500_000,
    ] {
      let time = if nanos >= 0 {
        UNIX_EPOCH + Duration::from_nanos(nanos as u64)
      } else {
        UNIX_EPOCH - Duration::from_nanos(nanos.unsigned_abs())
      };
      let chrono = chrono::DateTime::from_timestamp_nanos(nanos);
      assert_eq!(
        system_time_to_epoch_millis(time).unwrap(),
        chrono.timestamp_millis(),
        "{nanos} ns"
      );
    }
  }

  #[test]
  fn rounds_fractional_js_milliseconds_down() {
    assert_eq!(
      system_time_from_epoch_millis(1.9).unwrap(),
      UNIX_EPOCH + Duration::from_millis(1)
    );
    assert_eq!(
      system_time_from_epoch_millis(-1.9).unwrap(),
      UNIX_EPOCH - Duration::from_millis(2)
    );
  }

  #[test]
  fn accepts_javascript_date_bounds_that_fit_system_time() {
    let max = system_time_from_epoch_millis(JS_DATE_MAX_MS as f64);
    if cfg!(windows) {
      assert_eq!(max.unwrap_err().status, Status::InvalidArg);
    } else {
      let max = max.unwrap();
      assert_eq!(system_time_to_epoch_millis(max).unwrap(), JS_DATE_MAX_MS);
    }

    let min = system_time_from_epoch_millis(JS_DATE_MIN_MS as f64);
    if cfg!(windows) {
      assert_eq!(min.unwrap_err().status, Status::InvalidArg);
    } else {
      let min = min.unwrap();
      assert_eq!(system_time_to_epoch_millis(min).unwrap(), JS_DATE_MIN_MS);
    }
  }

  #[test]
  fn rejects_values_outside_javascript_date_bounds() {
    let past_max = system_time_from_epoch_millis((JS_DATE_MAX_MS as f64) + 1.0).unwrap_err();
    assert_eq!(past_max.status, Status::InvalidArg);
    let past_min = system_time_from_epoch_millis((JS_DATE_MIN_MS as f64) - 1.0).unwrap_err();
    assert_eq!(past_min.status, Status::InvalidArg);

    if let Some(beyond) = UNIX_EPOCH.checked_add(Duration::from_millis((JS_DATE_MAX_MS as u64) + 1))
    {
      assert_eq!(
        system_time_to_epoch_millis(beyond).unwrap_err().status,
        Status::InvalidArg
      );
    }

    if let Some(beyond_neg) =
      UNIX_EPOCH.checked_sub(Duration::from_millis(JS_DATE_MIN_MS.unsigned_abs() + 1))
    {
      assert_eq!(
        system_time_to_epoch_millis(beyond_neg).unwrap_err().status,
        Status::InvalidArg
      );
    }
  }

  #[test]
  fn rejects_non_finite_javascript_dates() {
    for millis in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
      let err = system_time_from_epoch_millis(millis).unwrap_err();
      assert_eq!(err.status, Status::DateExpected);
    }
  }

  #[test]
  fn pre_1601_follows_platform_system_time() {
    let windows_epoch_millis = -WINDOWS_EPOCH_SECS_BEFORE_UNIX * 1000;
    let at_windows_epoch = system_time_from_epoch_millis(windows_epoch_millis as f64).unwrap();
    assert_eq!(
      system_time_to_epoch_millis(at_windows_epoch).unwrap(),
      windows_epoch_millis
    );

    let before = windows_epoch_millis - 1;
    let before_windows_epoch = system_time_from_epoch_millis(before as f64);
    if UNIX_EPOCH
      .checked_sub(Duration::from_millis(before.unsigned_abs()))
      .is_some()
    {
      let time = before_windows_epoch.unwrap();
      assert_eq!(system_time_to_epoch_millis(time).unwrap(), before);
    } else {
      assert_eq!(before_windows_epoch.unwrap_err().status, Status::InvalidArg);
    }
  }
}
