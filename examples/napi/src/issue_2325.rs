//! Regression test for issue #2325.
//!
//! `Either` tries its variants in order and takes the first one whose `validate()` passes and
//! whose `from_napi_value()` succeeds. The integer types only check that the value is a number,
//! and Node-API truncates or wraps a number that does not fit (`napi_get_value_int32` turns
//! `2.21` into `2`), so before the fix `Either<i32, f64>` returned `A(2)` for `2.21`.
//!
//! `Either` now passes over an integer variant that would change the number when a later
//! variant holds it as it is, and still falls back to that integer variant when none does.

use napi::bindgen_prelude::*;

#[napi]
pub fn issue_2325_i32_or_f64(input: Either<i32, f64>) -> String {
  match input {
    Either::A(a) => format!("as i32: {a}"),
    Either::B(b) => format!("as f64: {b}"),
  }
}

/// `u32` wraps negative numbers (`-1` becomes `4294967295`) and `i32` truncates numbers above
/// `2^31 - 1`, so each one gives way to the next variant outside its range.
#[napi]
pub fn issue_2325_u32_i32_or_f64(input: Either3<u32, i32, f64>) -> String {
  match input {
    Either3::A(a) => format!("as u32: {a}"),
    Either3::B(b) => format!("as i32: {b}"),
    Either3::C(c) => format!("as f64: {c}"),
  }
}

/// `i64` holds every integer up to `2^63 - 1`, and `2^63` is the first number above it.
#[napi]
pub fn issue_2325_i64_or_f64(input: Either<i64, f64>) -> String {
  match input {
    Either::A(a) => format!("as i64: {a}"),
    Either::B(b) => format!("as f64: {b}"),
  }
}

/// `Option<T>` passes the check on to `T`, and takes `null` and `undefined` as `None`.
#[napi]
pub fn issue_2325_option_i32_or_f64(input: Either<Option<i32>, f64>) -> String {
  match input {
    Either::A(Some(a)) => format!("as Option<i32>: {a}"),
    Either::A(None) => "as Option<i32>: None".to_owned(),
    Either::B(b) => format!("as f64: {b}"),
  }
}

/// Once `u32` has kept `2.5` as `2`, the `Promise<u32>` variant is not checked: checking a
/// number against it creates a rejected promise and calls `catch` on it.
#[napi]
pub fn issue_2325_u32_or_promise(input: Either<u32, Promise<u32>>) -> String {
  match input {
    Either::A(a) => format!("as u32: {a}"),
    Either::B(_) => "as Promise".to_owned(),
  }
}

/// `Unknown` holds any value as it is, so it takes `2.5` that `i32` would truncate.
#[napi]
pub fn issue_2325_i32_or_unknown(input: Either<i32, Unknown>) -> Result<String> {
  match input {
    Either::A(a) => Ok(format!("as i32: {a}")),
    Either::B(b) => Ok(format!(
      "as Unknown: {}",
      b.coerce_to_number()?.get_double()?
    )),
  }
}

/// The nested `Either` would only truncate `2.5` again, so `i32` keeps it as before.
#[napi]
pub fn issue_2325_i32_or_nested_u32(input: Either<i32, Either<u32, String>>) -> String {
  match input {
    Either::A(a) => format!("A({a})"),
    Either::B(Either::A(b)) => format!("B(A({b}))"),
    Either::B(Either::B(s)) => format!("B(B({s}))"),
  }
}

/// Once `i32` has kept `2.5` as `2`, the nested `Either` cannot hold the number, so it is not
/// validated and its `Promise` never calls `catch`.
#[napi]
pub fn issue_2325_i32_or_nested_promise(
  input: Either<i32, Either<String, Promise<u32>>>,
) -> String {
  match input {
    Either::A(a) => format!("A({a})"),
    Either::B(Either::A(s)) => format!("B(A({s}))"),
    Either::B(Either::B(_)) => "B(B(Promise))".to_owned(),
  }
}

/// With nothing kept before it, the nested `Either` picks its own variant.
#[napi]
pub fn issue_2325_string_or_nested_f64(input: Either<String, Either<i32, f64>>) -> String {
  match input {
    Either::A(s) => format!("A({s})"),
    Either::B(Either::A(a)) => format!("B(A({a}))"),
    Either::B(Either::B(b)) => format!("B(B({b}))"),
  }
}

/// A later `f64` takes `2.5` that the nested `Either` would truncate, and an integer stays in it.
#[napi]
pub fn issue_2325_nested_i32_or_f64(input: Either<Either<i32, String>, f64>) -> String {
  match input {
    Either::A(Either::A(a)) => format!("A(A({a}))"),
    Either::A(Either::B(s)) => format!("A(B({s}))"),
    Either::B(b) => format!("B({b})"),
  }
}
