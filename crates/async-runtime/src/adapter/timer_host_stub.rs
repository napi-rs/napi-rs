use napi::bindgen_prelude::Unknown;
use napi_derive::napi;

use super::registration::{
  BindingHostRegistration, claim_host_registration_id, install_cleanup_hook_or_rollback,
  release_host_registration_id,
};
use super::task_host::contain_current_thread_task_host_unwind;

/// Live `registerTimerHost` registrations for the record-only stub feature
/// (`napi-timer-host-stub`, active only when `napi-timer-host` is not enabled).
///
/// No `TimerDriver` backs these registrations: the JS loaders still satisfy
/// contract version 4 (reservations are claimed, reported active by
/// `isCurrentThreadHostRegistrationActive`, and cleaned up on env teardown or
/// `unregisterTimerHost`), while a CurrentThread `sleep_until` still hits the
/// scheduler's "no live timer driver" panic.
#[cfg(all(feature = "napi-timer-host-stub", not(feature = "napi-timer-host")))]
static TIMER_HOST_REGISTRATIONS: std::sync::LazyLock<std::sync::Mutex<rustc_hash::FxHashSet<u64>>> =
  std::sync::LazyLock::new(|| std::sync::Mutex::new(rustc_hash::FxHashSet::default()));

#[cfg(all(feature = "napi-timer-host-stub", not(feature = "napi-timer-host")))]
fn timer_host_registrations() -> std::sync::MutexGuard<'static, rustc_hash::FxHashSet<u64>> {
  TIMER_HOST_REGISTRATIONS
    .lock()
    .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[cfg(all(feature = "napi-timer-host-stub", not(feature = "napi-timer-host")))]
pub(super) fn is_timer_host_registration_active(id: u64) -> bool {
  timer_host_registrations().contains(&id)
}

#[cfg(all(feature = "napi-timer-host-stub", not(feature = "napi-timer-host")))]
fn record_timer_host_registration(id: u64) {
  timer_host_registrations().insert(id);
}

#[cfg(all(feature = "napi-timer-host-stub", not(feature = "napi-timer-host")))]
fn forget_timer_host_registration(id: u64) {
  timer_host_registrations().remove(&id);
}

// Kept crate-private (with an explicit `js_name`) so enabling `napi-timer-host`
// via Cargo feature unification never swaps a public Rust function signature.
#[cfg(all(feature = "napi-timer-host-stub", not(feature = "napi-timer-host")))]
#[allow(dead_code)]
#[napi(
  js_name = "registerTimerHost",
  ts_args_type = "registrationHigh: number, registrationLow: number, schedule: (id: number, ms: number) => Promise<void>, cancel: (id: number) => void"
)]
/// Accept the host timer callbacks of the CurrentThread host contract without
/// installing a JavaScript timer relay. Registrations are tracked for liveness
/// and released on environment cleanup or `unregisterTimerHost`.
fn register_timer_host_stub(
  env: &napi::Env,
  registration_high: u32,
  registration_low: u32,
  _schedule: Unknown<'_>,
  _cancel: Unknown<'_>,
) -> napi::Result<()> {
  let id = claim_host_registration_id(registration_high, registration_low)?;
  record_timer_host_registration(id);
  install_cleanup_hook_or_rollback(
    || {
      env.add_env_cleanup_hook(id, |id| {
        let _ = contain_current_thread_task_host_unwind(|| forget_timer_host_registration(id));
      })
    },
    || forget_timer_host_registration(id),
  )
}

// Kept crate-private (with an explicit `js_name`) so `napi-timer-host-stub`
// stays strictly additive under Cargo feature unification.
#[cfg(all(feature = "napi-timer-host-stub", not(feature = "napi-timer-host")))]
#[allow(dead_code)]
#[napi(js_name = "unregisterTimerHost")]
/// Evict one registration made by `registerTimerHost`.
fn unregister_timer_host_stub(registration_high: u32, registration_low: u32) {
  let id = BindingHostRegistration::id(registration_high, registration_low);
  release_host_registration_id(id);
  forget_timer_host_registration(id);
}

#[cfg(test)]
mod tests {
  use super::*;

  #[cfg(all(feature = "napi-timer-host-stub", not(feature = "napi-timer-host")))]
  #[test]
  fn timer_host_stub_tracks_liveness_without_installing_a_timer_driver() {
    use crate::adapter::{
      is_current_thread_host_registration_active, reserve_current_thread_host_registration,
    };

    let reserved = reserve_current_thread_host_registration().unwrap();
    assert!(
      !is_current_thread_host_registration_active(reserved.high, reserved.low),
      "an unclaimed reservation must not report active"
    );

    let id = claim_host_registration_id(reserved.high, reserved.low).unwrap();
    record_timer_host_registration(id);
    assert!(
      is_current_thread_host_registration_active(reserved.high, reserved.low),
      "a recorded stub timer-host registration must report active"
    );
    assert!(
      !crate::async_runtime::has_live_timer_driver(),
      "the stub timer host must not install a scheduler TimerDriver"
    );

    unregister_timer_host_stub(reserved.high, reserved.low);
    assert!(
      !is_current_thread_host_registration_active(reserved.high, reserved.low),
      "unregisterTimerHost must evict the recorded stub registration"
    );

    let unclaimed = reserve_current_thread_host_registration().unwrap();
    unregister_timer_host_stub(unclaimed.high, unclaimed.low);
    assert!(
      claim_host_registration_id(unclaimed.high, unclaimed.low).is_err(),
      "unregisterTimerHost must release an unclaimed reservation"
    );
  }
}
