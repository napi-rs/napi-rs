//! `ObjectRef`, `UnknownRef` and `SymbolRef` that Rust drops without `unref`, mostly because the
//! conversion of a later argument fails. See `__tests__/value-ref-release.spec.ts`.
use std::sync::atomic::{AtomicU32, Ordering};

use napi::{bindgen_prelude::*, SymbolRef, UnknownRef};

/// Drops every reference. Nothing is converted after `last`, so a wrong `last` drops them too.
#[napi]
pub fn value_ref_args(_object: ObjectRef, _unknown: UnknownRef, _symbol: SymbolRef, _last: u32) {}

/// As [`value_ref_args`], with the leak check turned off.
#[napi(ts_args_type = "object: object, unknown: unknown, symbol: symbol, last: number")]
pub fn value_ref_args_unchecked(
  _object: ObjectRef<false>,
  _unknown: UnknownRef<false>,
  _symbol: SymbolRef<false>,
  _last: u32,
) {
}

#[napi]
pub fn value_ref_nested_args(_option: Option<ObjectRef>, _list: Vec<UnknownRef>, _last: u32) {}

#[napi(object, object_to_js = false)]
pub struct ValueRefFields {
  pub first: ObjectRef,
  pub second: UnknownRef,
  pub last: u32,
}

/// Fails while it converts `fields.last`, after the two references.
#[napi]
pub fn value_ref_fields(_fields: ValueRefFields) {}

/// Hands `value` back, which consumes the reference.
#[napi]
pub fn value_ref_return_unknown(value: UnknownRef) -> UnknownRef {
  value
}

/// As [`value_ref_return_unknown`] for an `ObjectRef`.
#[napi]
pub fn value_ref_return_object(value: ObjectRef) -> ObjectRef {
  value
}

/// As [`value_ref_return_unknown`] for a `SymbolRef`.
#[napi]
pub fn value_ref_return_symbol(value: SymbolRef) -> SymbolRef {
  value
}

/// Releases `value` explicitly.
#[napi]
pub fn value_ref_unref(env: &Env, value: UnknownRef) -> Result<()> {
  value.unref(env)
}

static DROPPED_OFF_THREAD: AtomicU32 = AtomicU32::new(0);

/// Drops `values` on a new thread, then counts them in `valueRefsDroppedOffThread`.
#[napi]
pub fn drop_value_refs_off_thread(values: Vec<ObjectRef>) {
  std::thread::spawn(move || {
    let count = values.len() as u32;
    drop(values);
    DROPPED_OFF_THREAD.fetch_add(count, Ordering::SeqCst);
  });
}

/// How many references `dropValueRefsOffThread` has dropped in this process.
#[napi]
pub fn value_refs_dropped_off_thread() -> u32 {
  DROPPED_OFF_THREAD.load(Ordering::SeqCst)
}
