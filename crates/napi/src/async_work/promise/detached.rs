use std::ptr;
use std::sync::atomic::Ordering;

use super::counters::{DETACHED_CREATED, DETACHED_FALLBACKS};
use super::slots::{with_slots, Handle};
use super::thenable::{create_wrapped, promise_wrapper, ThenableSettler};
use super::{settle_mode_of, SettleMode, Settlement};
use crate::{sys, Result};

/// The promise of a `JsDeferred` (`#[napi] async fn`, `Env::spawn_future`,
/// `Env::create_deferred`) in a thenable-mode env, made by the env's promise wrapper, so no
/// `napi_deferred` exists. Its settle comes back through a threadsafe function, which env
/// teardown may cut off, so its slot is not owned: the env-teardown sweep frees it if the settle
/// never comes.
///
/// Plain data, so it may travel to any thread with the `JsDeferred`; only its env's JavaScript
/// thread uses it. A stale one (the sweep already freed its slot) matches nothing and does
/// nothing.
#[derive(Clone, Copy)]
pub(crate) struct DetachedPromise {
  handle: Handle,
}

/// The promise of a `JsDeferred` made in `env`, in thenable mode: `Ok(None)` when the caller
/// must use `napi_create_promise` as before, that is on wasm, in deferred mode, without a
/// registration record (no sweep would free the slot), or when the wrapper cannot be used for
/// this one promise (see [`create_wrapped`] and the module docs).
///
/// The first call in an env may pick its settle mode (see the module docs): until now only an
/// `AsyncTask` did that.
pub(crate) fn create_detached(
  env: sys::napi_env,
) -> Result<Option<(sys::napi_value, DetachedPromise)>> {
  if cfg!(target_family = "wasm") {
    return Ok(None);
  }
  let (mode, cache) = settle_mode_of(env);
  if mode != SettleMode::Thenable {
    return Ok(None);
  }
  if let Some((cache, wrapper)) =
    cache.and_then(|cache| promise_wrapper(env, cache.wrapper).map(|wrapper| (cache, wrapper)))
  {
    if let Some((promise, mut settler)) = create_wrapped(env, wrapper, cache.then, false)? {
      // The slot is not owned: dropping the settler must not free it.
      if let Some(handle) = settler.handle.take() {
        DETACHED_CREATED.fetch_add(1, Ordering::Relaxed);
        return Ok(Some((promise, DetachedPromise { handle })));
      }
    }
  }
  DETACHED_FALLBACKS.fetch_add(1, Ordering::Relaxed);
  Ok(None)
}

impl DetachedPromise {
  /// Settles the promise once, on its env's JavaScript thread: through its resolving functions,
  /// or kept for `then` when it has not run yet. Returns the raw status of the settling call.
  /// Call [`Self::release`] afterwards on every path.
  pub(crate) fn settle(
    self,
    env: sys::napi_env,
    fulfill: bool,
    value: sys::napi_value,
  ) -> sys::napi_status {
    let mut settler = ThenableSettler {
      env,
      handle: Some(self.handle),
      // A `DetachedPromise` only exists once its promise was made.
      then_queued: true,
    };
    let settlement = if fulfill {
      Settlement::Fulfill(value)
    } else {
      Settlement::Reject(value)
    };
    let status = settler.settle(&settlement);
    // Not owned: `release` frees the slot, not this drop.
    settler.handle = None;
    status
  }

  /// Frees the slot and what it holds, settled, refused or never settled. A kept outcome stays
  /// for `then` (or for the sweep). On its env's JavaScript thread only.
  pub(crate) fn release(self, env: sys::napi_env) {
    ThenableSettler {
      env,
      handle: Some(self.handle),
      // A `DetachedPromise` only exists once its promise was made.
      then_queued: true,
    }
    .release();
  }

  /// Keeps `reference` in the slot, so that the env-teardown sweep deletes it if nothing takes it
  /// back. `false` when the slot is gone or already keeps one: the caller still owns `reference`
  /// then.
  #[cfg_attr(not(feature = "deferred_trace"), allow(dead_code))]
  pub(crate) fn set_extra(self, env: sys::napi_env, reference: sys::napi_ref) -> bool {
    with_slots(|slots| match slots.get_mut(self.handle, env) {
      Some(slot) if slot.extra.is_null() => {
        slot.extra = reference;
        true
      }
      _ => false,
    })
    .unwrap_or(false)
  }

  /// Takes back what [`Self::set_extra`] kept, if the slot still has it.
  #[cfg_attr(not(feature = "deferred_trace"), allow(dead_code))]
  pub(crate) fn take_extra(self, env: sys::napi_env) -> Option<sys::napi_ref> {
    with_slots(|slots| {
      let slot = slots.get_mut(self.handle, env)?;
      let extra = std::mem::replace(&mut slot.extra, ptr::null_mut());
      (!extra.is_null()).then_some(extra)
    })
    .flatten()
  }
}
