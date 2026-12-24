use super::*;
#[cfg(not(target_family = "wasm"))]
use crate::test_support::{run_cases_in_subprocesses, run_in_subprocess};

#[cfg(feature = "napi-timer-host")]
#[derive(Default)]
struct TestPendingRelayState {
  pending: std::sync::Mutex<rustc_hash::FxHashMap<crate::async_runtime::TimerId, PendingHostTimer>>,
  relay_ids: RelayIdAllocator,
  cancelled_relays: std::sync::Mutex<Vec<u32>>,
  panic_on_cancel: std::sync::atomic::AtomicBool,
}

#[cfg(feature = "napi-timer-host")]
impl PendingRelayState for TestPendingRelayState {
  fn take_pending_relay(
    &self,
    id: crate::async_runtime::TimerId,
    relay_id: u32,
    accounting: RelayCancellationAccounting,
  ) -> Option<PendingHostTimer> {
    let mut pending = self
      .pending
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    if pending
      .get(&id)
      .is_some_and(|slot| slot.relay_id == relay_id)
    {
      pending
        .get(&id)
        .expect("the matching test relay must remain present")
        .relay_health
        .set_cancellation_accounting(accounting);
      pending.remove(&id)
    } else {
      None
    }
  }

  fn mark_relay_callback_complete(&self, id: crate::async_runtime::TimerId, relay_id: u32) -> bool {
    let mut pending = self
      .pending
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    match pending.get_mut(&id) {
      Some(slot) if slot.relay_id == relay_id => {
        slot.schedule_state = RelayScheduleState::CallbackComplete;
        false
      }
      _ => true,
    }
  }

  fn cancel_relay(
    self: &std::sync::Arc<Self>,
    relay_id: u32,
    _relay_health: std::sync::Arc<HostTimerRelayHealth>,
  ) {
    self
      .cancelled_relays
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner)
      .push(relay_id);
    assert!(
      !self
        .panic_on_cancel
        .load(std::sync::atomic::Ordering::SeqCst),
      "intentional relay cancellation panic"
    );
  }
}

#[cfg(feature = "napi-timer-host")]
fn test_pending_relay_guard(
  state: &std::sync::Arc<TestPendingRelayState>,
  id: crate::async_runtime::TimerId,
  waker: std::task::Waker,
  schedule_state: RelayScheduleState,
) -> (
  u32,
  std::sync::Arc<HostTimerRelayHealth>,
  PendingRelayDropGuard<TestPendingRelayState>,
) {
  let relay_id = state
    .relay_ids
    .reserve()
    .expect("the test relay id must be available");
  let relay_health = std::sync::Arc::new(HostTimerRelayHealth::default());
  let replaced = state
    .pending
    .lock()
    .unwrap_or_else(std::sync::PoisonError::into_inner)
    .insert(
      id,
      PendingHostTimer {
        cancellation: None,
        relay_health: std::sync::Arc::clone(&relay_health),
        relay_id,
        waker,
        schedule_state,
      },
    );
  assert!(replaced.is_none(), "the test timer id must be vacant");
  (
    relay_id,
    relay_health,
    PendingRelayDropGuard::new(std::sync::Arc::clone(state), id, relay_id),
  )
}

#[cfg(feature = "napi-timer-host")]
struct BudgetBoundaryTimerWait {
  state: std::sync::Arc<TestPendingRelayState>,
  timer_id: crate::async_runtime::TimerId,
  schedule_state: RelayScheduleState,
  registered: bool,
}

#[cfg(feature = "napi-timer-host")]
impl std::future::Future for BudgetBoundaryTimerWait {
  type Output = ();

  fn poll(
    mut self: std::pin::Pin<&mut Self>,
    cx: &mut std::task::Context<'_>,
  ) -> std::task::Poll<Self::Output> {
    assert!(
      !self.registered,
      "the timer wait must be cancelled before a second poll"
    );
    self.registered = true;
    let state = std::sync::Arc::clone(&self.state);
    let timer_id = self.timer_id;
    let (_, _, relay_drop_guard) =
      test_pending_relay_guard(&state, timer_id, cx.waker().clone(), self.schedule_state);
    crate::async_runtime::spawn_detached(async move {
      let mut relay_drop_guard = relay_drop_guard;
      std::future::pending::<()>().await;
      relay_drop_guard.disarm();
    });
    std::task::Poll::Pending
  }
}

#[cfg(feature = "napi-timer-host")]
#[test]
fn relay_ids_fail_closed_without_reuse_at_u32_exhaustion() {
  let allocator = RelayIdAllocator::default();
  allocator
    .next
    .store(u64::from(u32::MAX), std::sync::atomic::Ordering::Relaxed);

  assert_eq!(allocator.reserve(), Ok(u32::MAX));
  assert!(
    allocator.reserve().is_err(),
    "the allocator must fail instead of wrapping to a reusable id"
  );
  assert!(
    allocator.reserve().is_err(),
    "exhaustion must remain stable instead of spinning or advancing toward wraparound"
  );

  let pending = std::sync::Mutex::new(rustc_hash::FxHashMap::default());
  let waker = futures::task::noop_waker();
  let exhausted_waker = match register_pending_host_timer(&pending, &allocator, 1, waker.clone()) {
    PendingHostTimerRegistration::Exhausted(waker) => waker,
    PendingHostTimerRegistration::Refreshed(_) | PendingHostTimerRegistration::Armed { .. } => {
      panic!("an exhausted allocator must reject a new pending timer")
    }
  };
  assert!(
    exhausted_waker.will_wake(&waker),
    "allocator failure must return the attempted timer's waker intact"
  );
  assert!(
    pending
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner)
      .is_empty(),
    "an exhausted allocator must not publish a pending timer without a relay capability"
  );
}

#[cfg(feature = "napi-timer-host")]
#[test]
fn host_timer_wake_and_drop_panics_are_contained_separately() {
  struct PanickingWakeAndDrop;

  impl std::task::Wake for PanickingWakeAndDrop {
    fn wake(self: std::sync::Arc<Self>) {
      panic!("intentional host timer waker panic");
    }

    fn wake_by_ref(self: &std::sync::Arc<Self>) {
      panic!("intentional host timer borrowed waker panic");
    }
  }

  impl Drop for PanickingWakeAndDrop {
    fn drop(&mut self) {
      panic!("intentional host timer waker destructor panic");
    }
  }

  let waker = std::task::Waker::from(std::sync::Arc::new(PanickingWakeAndDrop));
  wake_host_timer_safely(waker);
}

#[cfg(feature = "napi-timer-host")]
#[test]
fn relay_drop_guard_cleans_only_its_matching_pending_relay() {
  struct CountingWake(std::sync::Arc<std::sync::atomic::AtomicUsize>);

  impl std::task::Wake for CountingWake {
    fn wake(self: std::sync::Arc<Self>) {
      self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
  }

  let state = std::sync::Arc::new(TestPendingRelayState::default());
  let wakes = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
  let (relay_id, _, guard) = test_pending_relay_guard(
    &state,
    1,
    std::task::Waker::from(std::sync::Arc::new(CountingWake(std::sync::Arc::clone(
      &wakes,
    )))),
    RelayScheduleState::CallbackComplete,
  );
  drop(guard);

  assert!(
    state
      .pending
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner)
      .is_empty()
  );
  assert_eq!(
    *state
      .cancelled_relays
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner),
    [relay_id],
    "an armed relay must be cancelled before its waiter is woken"
  );
  assert_eq!(
    wakes.load(std::sync::atomic::Ordering::SeqCst),
    1,
    "terminal relay cleanup must wake the pending timer"
  );

  let stale_wakes = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
  let (stale_relay_id, _, stale_guard) = test_pending_relay_guard(
    &state,
    2,
    std::task::Waker::from(std::sync::Arc::new(CountingWake(std::sync::Arc::clone(
      &stale_wakes,
    )))),
    RelayScheduleState::AwaitingCallback,
  );
  let replacement_relay_id = state
    .relay_ids
    .reserve()
    .expect("the replacement relay id must be available");
  assert_ne!(
    replacement_relay_id, stale_relay_id,
    "relay ids must never be reused within one host"
  );
  let replaced = state
    .pending
    .lock()
    .unwrap_or_else(std::sync::PoisonError::into_inner)
    .insert(
      2,
      PendingHostTimer {
        cancellation: None,
        relay_health: std::sync::Arc::new(HostTimerRelayHealth::default()),
        relay_id: replacement_relay_id,
        waker: futures::task::noop_waker(),
        schedule_state: RelayScheduleState::CallbackComplete,
      },
    )
    .expect("the original relay must still be pending");
  drop(replaced);
  drop(stale_guard);

  let replacement = state
    .pending
    .lock()
    .unwrap_or_else(std::sync::PoisonError::into_inner)
    .remove(&2)
    .expect("a stale guard must preserve the replacement relay");
  assert_eq!(replacement.relay_id, replacement_relay_id);
  assert_eq!(stale_wakes.load(std::sync::atomic::Ordering::SeqCst), 0);
  assert_eq!(
    *state
      .cancelled_relays
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner),
    [relay_id],
    "a stale guard must not cancel a replacement relay"
  );
  drop(replacement);

  let disarmed_wakes = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
  let (disarmed_relay_id, _, mut disarmed_guard) = test_pending_relay_guard(
    &state,
    3,
    std::task::Waker::from(std::sync::Arc::new(CountingWake(std::sync::Arc::clone(
      &disarmed_wakes,
    )))),
    RelayScheduleState::CallbackComplete,
  );
  disarmed_guard.disarm();
  drop(disarmed_guard);
  let disarmed_pending = state
    .pending
    .lock()
    .unwrap_or_else(std::sync::PoisonError::into_inner)
    .remove(&3)
    .expect("normal relay completion must retain ownership of pending cleanup");
  assert_eq!(disarmed_pending.relay_id, disarmed_relay_id);
  assert_eq!(disarmed_wakes.load(std::sync::atomic::Ordering::SeqCst), 0);
  assert_eq!(
    *state
      .cancelled_relays
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner),
    [relay_id],
    "a disarmed guard must not change normal relay cleanup semantics"
  );
  drop(disarmed_pending);
}

#[cfg(feature = "napi-timer-host")]
#[test]
fn relay_callback_completion_precedes_delivery_and_closes_terminal_drop_window() {
  struct CountingWake(std::sync::Arc<std::sync::atomic::AtomicUsize>);

  impl std::task::Wake for CountingWake {
    fn wake(self: std::sync::Arc<Self>) {
      self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
  }

  let state = std::sync::Arc::new(TestPendingRelayState::default());
  let wakes = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
  let (relay_id, relay_health, guard) = test_pending_relay_guard(
    &state,
    1,
    std::task::Waker::from(std::sync::Arc::new(CountingWake(std::sync::Arc::clone(
      &wakes,
    )))),
    RelayScheduleState::AwaitingCallback,
  );

  // Model napi-rs after the JavaScript schedule function returned and armed
  // its timeout, but before result delivery can re-poll the Rust relay.
  complete_relay_schedule_callback(&state, 1, relay_id, &relay_health, guard, drop);

  assert!(
    state
      .pending
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner)
      .is_empty()
  );
  assert_eq!(
    *state
      .cancelled_relays
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner),
    [relay_id],
    "terminal drop during return-value delivery must cancel the synchronously armed timeout"
  );
  assert_eq!(wakes.load(std::sync::atomic::Ordering::SeqCst), 1);
}

#[cfg(feature = "napi-timer-host")]
#[test]
fn relay_callback_completion_finishes_cleanup_that_won_before_js_returned() {
  struct CountingWake(std::sync::Arc<std::sync::atomic::AtomicUsize>);

  impl std::task::Wake for CountingWake {
    fn wake(self: std::sync::Arc<Self>) {
      self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
  }

  let state = std::sync::Arc::new(TestPendingRelayState::default());
  let wakes = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
  let (relay_id, relay_health, guard) = test_pending_relay_guard(
    &state,
    1,
    std::task::Waker::from(std::sync::Arc::new(CountingWake(std::sync::Arc::clone(
      &wakes,
    )))),
    RelayScheduleState::AwaitingCallback,
  );

  drop(guard);
  assert!(
    state
      .cancelled_relays
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner)
      .is_empty(),
    "cancellation must not overtake a schedule callback that has not returned"
  );

  complete_relay_schedule_callback(&state, 1, relay_id, &relay_health, (), drop);
  assert_eq!(
    *state
      .cancelled_relays
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner),
    [relay_id],
    "the callback return handshake must finish exact cancellation after timer creation"
  );
  assert_eq!(wakes.load(std::sync::atomic::Ordering::SeqCst), 1);
}

#[cfg(feature = "napi-timer-host")]
#[test]
fn relay_terminal_cleanup_contains_cancel_panics_and_still_wakes() {
  struct CountingWake(std::sync::Arc<std::sync::atomic::AtomicUsize>);

  impl std::task::Wake for CountingWake {
    fn wake(self: std::sync::Arc<Self>) {
      self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
  }

  let state = std::sync::Arc::new(TestPendingRelayState::default());
  state
    .panic_on_cancel
    .store(true, std::sync::atomic::Ordering::SeqCst);
  let wakes = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
  let (relay_id, _, guard) = test_pending_relay_guard(
    &state,
    1,
    std::task::Waker::from(std::sync::Arc::new(CountingWake(std::sync::Arc::clone(
      &wakes,
    )))),
    RelayScheduleState::CallbackComplete,
  );

  drop(guard);

  assert_eq!(
    *state
      .cancelled_relays
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner),
    [relay_id]
  );
  assert_eq!(
    wakes.load(std::sync::atomic::Ordering::SeqCst),
    1,
    "a panicking cancellation path must not suppress the pending timer wake"
  );
}

#[cfg(feature = "napi-timer-host")]
#[test]
fn relay_native_cancellation_settles_before_fallible_host_cancellation() {
  use futures::FutureExt as _;

  let state = std::sync::Arc::new(TestPendingRelayState::default());
  state
    .panic_on_cancel
    .store(true, std::sync::atomic::Ordering::SeqCst);
  let registration = register_pending_host_timer(
    &state.pending,
    &state.relay_ids,
    1,
    futures::task::noop_waker(),
  );
  let cancellation = match registration {
    PendingHostTimerRegistration::Armed { cancellation, .. } => cancellation,
    PendingHostTimerRegistration::Refreshed(_) | PendingHostTimerRegistration::Exhausted(_) => {
      panic!("the first timer registration must reserve a native cancellation relay")
    }
  };
  let mut pending = state
    .pending
    .lock()
    .unwrap_or_else(std::sync::PoisonError::into_inner)
    .remove(&1)
    .expect("the registered timer must remain pending");
  pending.schedule_state = RelayScheduleState::CallbackComplete;

  retire_pending_relay(&state, pending);

  assert!(
    matches!(cancellation.now_or_never(), Some(Ok(()))),
    "native relay retirement must publish before the contained host cancellation panic"
  );
}

#[cfg(feature = "napi-timer-host")]
#[test]
fn relay_bulk_eviction_contains_each_cancel_panic_and_wakes_every_timer() {
  struct CountingWake(std::sync::Arc<std::sync::atomic::AtomicUsize>);

  impl std::task::Wake for CountingWake {
    fn wake(self: std::sync::Arc<Self>) {
      self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
  }

  let state = std::sync::Arc::new(TestPendingRelayState::default());
  state
    .panic_on_cancel
    .store(true, std::sync::atomic::Ordering::SeqCst);
  let wakes = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
  let pending = rustc_hash::FxHashMap::from_iter([7, 8].map(|relay_id| {
    (
      u64::from(relay_id),
      PendingHostTimer {
        cancellation: None,
        relay_health: std::sync::Arc::new(HostTimerRelayHealth::default()),
        relay_id,
        waker: std::task::Waker::from(std::sync::Arc::new(CountingWake(std::sync::Arc::clone(
          &wakes,
        )))),
        schedule_state: RelayScheduleState::CallbackComplete,
      },
    )
  }));

  retire_pending_relays(&state, pending);

  let mut cancelled = state
    .cancelled_relays
    .lock()
    .unwrap_or_else(std::sync::PoisonError::into_inner)
    .clone();
  cancelled.sort_unstable();
  assert_eq!(cancelled, [7, 8]);
  assert_eq!(
    wakes.load(std::sync::atomic::Ordering::SeqCst),
    2,
    "one panicking cancellation must not suppress any later pending timer wake"
  );
}

#[cfg(feature = "napi-timer-host")]
#[test]
fn failed_relay_retirement_cancels_only_after_the_schedule_callback_returns() {
  struct CountingWake(std::sync::Arc<std::sync::atomic::AtomicUsize>);

  impl std::task::Wake for CountingWake {
    fn wake(self: std::sync::Arc<Self>) {
      self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
  }

  let state = std::sync::Arc::new(TestPendingRelayState::default());
  let wakes = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
  retire_pending_relay(
    &state,
    PendingHostTimer {
      cancellation: None,
      relay_health: std::sync::Arc::new(HostTimerRelayHealth::default()),
      relay_id: 7,
      waker: std::task::Waker::from(std::sync::Arc::new(CountingWake(std::sync::Arc::clone(
        &wakes,
      )))),
      schedule_state: RelayScheduleState::CallbackComplete,
    },
  );
  retire_pending_relay(
    &state,
    PendingHostTimer {
      cancellation: None,
      relay_health: std::sync::Arc::new(HostTimerRelayHealth::default()),
      relay_id: 8,
      waker: std::task::Waker::from(std::sync::Arc::new(CountingWake(std::sync::Arc::clone(
        &wakes,
      )))),
      schedule_state: RelayScheduleState::AwaitingCallback,
    },
  );

  assert_eq!(
    *state
      .cancelled_relays
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner),
    [7],
    "a callback-complete failure may have armed a timeout, while a failed TSFN submission did not"
  );
  assert_eq!(
    wakes.load(std::sync::atomic::Ordering::SeqCst),
    2,
    "both failed relays must wake their timer operations"
  );
}

#[cfg(all(feature = "napi-timer-host", not(target_family = "wasm")))]
#[test]
fn host_timer_cleanup_contains_panicking_payload_drop_across_ffi() {
  if run_in_subprocess(
    host_timer_cleanup_contains_panicking_payload_drop_across_ffi,
    "host timer cleanup must contain panic-payload destruction across the C ABI",
  ) {
    struct PanicOnDrop;

    impl Drop for PanicOnDrop {
      fn drop(&mut self) {
        panic!("intentional host timer panic payload destructor panic");
      }
    }

    struct PanickingWake;

    impl std::task::Wake for PanickingWake {
      fn wake(self: std::sync::Arc<Self>) {
        std::panic::panic_any(PanicOnDrop);
      }
    }

    extern "C" fn cleanup_shim() {
      let waker = std::task::Waker::from(std::sync::Arc::new(PanickingWake));
      wake_host_timer_safely(waker);
    }

    cleanup_shim();
  }
}

#[cfg(feature = "napi-timer-host")]
#[test]
fn host_timer_failure_recovery_precedes_and_survives_diagnostic_panics() {
  struct PanickingDiagnostic;

  impl std::fmt::Display for PanickingDiagnostic {
    fn fmt(&self, _formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
      panic!("intentional host timer diagnostic panic");
    }
  }

  let recovered = std::sync::atomic::AtomicBool::new(false);
  let diagnostic = PanickingDiagnostic;
  recover_host_timer_failure(
    || recovered.store(true, std::sync::atomic::Ordering::SeqCst),
    format_args!("{diagnostic}"),
  );
  assert!(
    recovered.load(std::sync::atomic::Ordering::SeqCst),
    "timer recovery must complete before fallible diagnostics run"
  );
}

#[cfg(feature = "napi-timer-host")]
#[test]
fn host_timer_registry_drops_wakers_after_unlock() {
  struct LockCheckingDrop {
    pending: std::sync::Weak<
      std::sync::Mutex<rustc_hash::FxHashMap<crate::async_runtime::TimerId, PendingHostTimer>>,
    >,
    dropped: std::sync::Arc<std::sync::atomic::AtomicBool>,
  }

  #[expect(
    clippy::manual_noop_waker,
    reason = "the Arc-backed no-op waker exists to exercise its re-entrant destructor"
  )]
  impl std::task::Wake for LockCheckingDrop {
    fn wake(self: std::sync::Arc<Self>) {}
  }

  impl Drop for LockCheckingDrop {
    fn drop(&mut self) {
      let pending = self
        .pending
        .upgrade()
        .expect("the pending registry must outlive its waker");
      let _guard = pending.try_lock().unwrap_or_else(|_| {
        panic!("a host-timer waker was dropped while the pending registry was locked")
      });
      self
        .dropped
        .store(true, std::sync::atomic::Ordering::SeqCst);
    }
  }

  let pending = std::sync::Arc::new(std::sync::Mutex::new(rustc_hash::FxHashMap::default()));
  let relay_ids = RelayIdAllocator::default();
  let dropped = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
  let old_waker = std::task::Waker::from(std::sync::Arc::new(LockCheckingDrop {
    pending: std::sync::Arc::downgrade(&pending),
    dropped: std::sync::Arc::clone(&dropped),
  }));
  assert!(matches!(
    register_pending_host_timer(&pending, &relay_ids, 1, old_waker),
    PendingHostTimerRegistration::Armed { .. }
  ));

  let replaced_waker =
    match register_pending_host_timer(&pending, &relay_ids, 1, futures::task::noop_waker()) {
      PendingHostTimerRegistration::Refreshed(waker) => waker,
      PendingHostTimerRegistration::Armed { .. } => {
        panic!("a re-poll must refresh the existing timer")
      }
      PendingHostTimerRegistration::Exhausted(_) => {
        panic!("the test allocator must not be exhausted")
      }
    };
  assert!(
    !dropped.load(std::sync::atomic::Ordering::SeqCst),
    "the helper must return ownership instead of dropping under its lock"
  );
  drop(replaced_waker);
  assert!(dropped.load(std::sync::atomic::Ordering::SeqCst));

  let evicted_waker_dropped = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
  let evicted_waker = std::task::Waker::from(std::sync::Arc::new(LockCheckingDrop {
    pending: std::sync::Arc::downgrade(&pending),
    dropped: std::sync::Arc::clone(&evicted_waker_dropped),
  }));
  assert!(matches!(
    register_pending_host_timer(&pending, &relay_ids, 2, evicted_waker),
    PendingHostTimerRegistration::Armed { .. }
  ));
  let evicted = take_pending_host_timers(&pending, RelayCancellationAccounting::CleanupOnly);
  assert!(
    !evicted_waker_dropped.load(std::sync::atomic::Ordering::SeqCst),
    "bulk eviction must move wakers out instead of dropping under its lock"
  );
  drop(evicted);
  assert!(evicted_waker_dropped.load(std::sync::atomic::Ordering::SeqCst));
}

#[cfg(feature = "napi-timer-host")]
#[test]
fn host_timer_eviction_prevents_pending_registration_after_its_drain() {
  let pending = std::sync::Arc::new(std::sync::Mutex::new(rustc_hash::FxHashMap::default()));
  let relay_ids = std::sync::Arc::new(RelayIdAllocator::default());
  let dead = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
  let mut pending_guard = pending
    .lock()
    .unwrap_or_else(std::sync::PoisonError::into_inner);
  let (started_tx, started_rx) = std::sync::mpsc::sync_channel(1);
  let registration_pending = std::sync::Arc::clone(&pending);
  let registration_relay_ids = std::sync::Arc::clone(&relay_ids);
  let registration_dead = std::sync::Arc::clone(&dead);
  let registration = std::thread::spawn(move || {
    started_tx.send(()).unwrap();
    register_pending_host_timer_if_live(
      &registration_pending,
      &registration_relay_ids,
      1,
      futures::task::noop_waker(),
      || !registration_dead.load(std::sync::atomic::Ordering::SeqCst),
    )
  });

  started_rx.recv().unwrap();
  dead.store(true, std::sync::atomic::Ordering::SeqCst);
  let drained = std::mem::take(&mut *pending_guard);
  drop(pending_guard);
  drop(drained);

  assert!(
    registration.join().unwrap().is_err(),
    "registration arriving after death publication and the pending drain must be rejected"
  );
  assert!(
    pending
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner)
      .is_empty(),
    "a stale selected driver must not publish a new pending arm after eviction drained the map"
  );
}

#[cfg(feature = "napi-timer-host")]
#[test]
fn host_driver_installation_allows_reentrant_eviction_before_publication() {
  let dead = std::sync::atomic::AtomicBool::new(false);
  let registration = std::sync::Mutex::new(None);
  let published = std::sync::atomic::AtomicBool::new(false);
  let rolled_back = std::sync::atomic::AtomicUsize::new(0);

  let installed = install_host_driver_registration(
    &dead,
    &registration,
    || {
      dead.store(true, std::sync::atomic::Ordering::SeqCst);
      let removed = registration
        .try_lock()
        .expect("the arbitrary installation callback must run outside the registration mutex")
        .take();
      assert!(
        removed.is_none(),
        "reentrant eviction must see no half-published registration"
      );
      17_u64
    },
    || {
      published.store(true, std::sync::atomic::Ordering::SeqCst);
    },
    |id| {
      assert_eq!(id, 17);
      let guard = registration
        .try_lock()
        .expect("rollback must run outside the registration mutex");
      drop(guard);
      rolled_back.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    },
  );

  assert!(
    !installed,
    "reentrant eviction must reject the exported registration"
  );
  assert!(!published.load(std::sync::atomic::Ordering::SeqCst));
  assert_eq!(rolled_back.load(std::sync::atomic::Ordering::SeqCst), 1);
  assert!(registration.lock().unwrap().is_none());
}

#[cfg(all(feature = "napi-timer-host", not(target_family = "wasm")))]
#[test]
fn timer_relay_terminal_drop_at_host_turn_budget_settles_without_later_work() {
  const HOST_TURN_RUNNABLE_BUDGET: usize = 64;

  if let Some(relay_state) = run_cases_in_subprocesses(
    timer_relay_terminal_drop_at_host_turn_budget_settles_without_later_work,
    &[
      (
        "awaiting",
        "awaiting timer relay terminal-drop regression failed",
      ),
      (
        "complete",
        "complete timer relay terminal-drop regression failed",
      ),
    ],
    &[],
  ) {
    use std::sync::{Arc, mpsc};
    use std::time::Duration;

    use crate::async_runtime::{
      CurrentThreadTaskDelivery, CurrentThreadTaskDriver, RuntimeFlavor, RuntimeOptions,
      acknowledge_current_thread_task_delivery, cancel_current_thread_task_dispatch, configure,
      drive_current_thread_tasks, metrics, register_current_thread_task_driver, reset_metrics,
      shutdown, spawn, spawn_detached, start, unregister_current_thread_task_driver,
    };
    use futures::FutureExt as _;

    struct RecordingTaskDriver {
      dispatches: mpsc::Sender<CurrentThreadTaskDelivery>,
    }

    impl CurrentThreadTaskDriver for RecordingTaskDriver {
      fn dispatch(&self, delivery: CurrentThreadTaskDelivery) -> bool {
        self.dispatches.send(delivery).is_ok()
      }
    }

    let schedule_state = if relay_state == "complete" {
      RelayScheduleState::CallbackComplete
    } else {
      RelayScheduleState::AwaitingCallback
    };

    let options = RuntimeOptions {
      flavor: RuntimeFlavor::CurrentThread,
      worker_threads: 1,
      max_blocking_tasks: 1,
      ..RuntimeOptions::default()
    };
    configure(options).expect("the isolated runtime must accept CurrentThread configuration");
    start().expect("the isolated CurrentThread runtime must start");
    reset_metrics();

    let (dispatch_tx, dispatch_rx) = mpsc::channel();
    let driver_id = register_current_thread_task_driver(Arc::new(RecordingTaskDriver {
      dispatches: dispatch_tx,
    }));

    for _ in 0..HOST_TURN_RUNNABLE_BUDGET - 1 {
      spawn_detached(async {});
    }
    let state = Arc::new(TestPendingRelayState::default());
    let timer_task = spawn(BudgetBoundaryTimerWait {
      state: Arc::clone(&state),
      timer_id: 1,
      schedule_state,
      registered: false,
    });
    let first_dispatch = dispatch_rx
      .recv_timeout(Duration::from_secs(2))
      .expect("the initial host turn must be published");
    assert!(
      matches!(dispatch_rx.try_recv(), Err(mpsc::TryRecvError::Empty)),
      "all 64 initial runnables must coalesce behind one host turn"
    );

    let callback_lease = drive_current_thread_tasks(first_dispatch.capability())
      .expect("the exact host delivery must be admitted");
    acknowledge_current_thread_task_delivery(first_dispatch);
    drop(callback_lease);
    assert_eq!(
      metrics().runnable_polls,
      HOST_TURN_RUNNABLE_BUDGET as u64,
      "the timer operation must occupy the last poll in the host-turn budget"
    );
    assert_eq!(
      state
        .pending
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .len(),
      1,
      "the timer poll must register its pending relay"
    );
    assert_eq!(
      metrics().queued_runnables,
      1,
      "the unpolled relay must be the sole runnable beyond the budget boundary"
    );

    let failed_dispatch = dispatch_rx
      .recv_timeout(Duration::from_secs(2))
      .expect("budget exhaustion must publish a fresh relay turn");
    cancel_current_thread_task_dispatch(failed_dispatch.capability());
    let replacement_dispatch = dispatch_rx
      .recv_timeout(Duration::from_secs(2))
      .expect("the first scheduler failure must publish one replacement");
    assert_ne!(replacement_dispatch, failed_dispatch);
    cancel_current_thread_task_dispatch(replacement_dispatch.capability());

    assert!(
      state
        .pending
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .is_empty(),
      "terminal queue destruction must retire the matching pending relay"
    );
    let cancelled_relays = state
      .cancelled_relays
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    if schedule_state == RelayScheduleState::CallbackComplete {
      assert_eq!(
        cancelled_relays.len(),
        1,
        "a callback-complete relay must queue exactly one host cancellation"
      );
    } else {
      assert!(
        cancelled_relays.is_empty(),
        "cleanup must not overtake a schedule callback that has not returned"
      );
    }
    drop(cancelled_relays);
    assert_eq!(metrics().queued_runnables, 0);
    assert!(
      matches!(dispatch_rx.try_recv(), Err(mpsc::TryRecvError::Empty)),
      "terminal recovery must stay bounded after the replacement failure"
    );
    let task_result = timer_task
      .now_or_never()
      .expect("the original timer operation must settle immediately");
    assert_eq!(
      task_result
        .expect_err("terminal recovery must cancel the pending timer operation")
        .to_string(),
      "async runtime stopped before the task completed"
    );

    unregister_current_thread_task_driver(driver_id);
    shutdown().expect("the isolated CurrentThread runtime must shut down cleanly");
  }
}

/// Relay-eviction invariant: the relay must evict ONLY on host death, and
/// the decision must be STRING-FREE. A rejected JS promise coerces to
/// `GenericFailure` carrying the JS-controlled rejection string (pinned
/// napi 3.10 error.rs), so message matching is forgeable by a live
/// callback. The two authorities: the unforgeable `Closing` status, and
/// the liveness probe.
#[cfg(feature = "napi-timer-host")]
#[test]
fn relay_eviction_is_decided_by_status_and_probe_never_by_message() {
  use napi::Status;

  // `Closing` is authoritative host death: it originates only from the
  // TSFN layer (aborted pre-check, raw napi_closing) and JS coercion can
  // never produce it -- evict even if the probe still reads live (the
  // finalize flag can lag the raw status).
  assert!(
    should_evict_for_relay_error(Status::Closing, true),
    "Closing overrides a live probe"
  );
  assert!(should_evict_for_relay_error(Status::Closing, false));

  // A DEAD probe evicts regardless of status. Queue drain during env
  // teardown and env death before a JS promise settles both coincide with
  // the env being torn down, which the probe observes directly.
  assert!(should_evict_for_relay_error(Status::GenericFailure, false));
  assert!(should_evict_for_relay_error(
    Status::PendingException,
    false
  ));

  // A LIVE host's failure takes the strike path no matter what the error
  // says. A live callback can reject with
  // `Promise.reject(new Error('oneshot canceled'))`, which coerces to
  // GenericFailure + "Error: oneshot canceled" and must not be mistaken for
  // environment teardown.
  assert!(
    !should_evict_for_relay_error(Status::GenericFailure, true),
    "a live host's GenericFailure -- e.g. a forged 'oneshot canceled' rejection -- must strike"
  );
  assert!(
    !should_evict_for_relay_error(Status::PendingException, true),
    "a JS throw on a live host must strike"
  );
  assert!(
    !should_evict_for_relay_error(Status::InvalidArg, true),
    "a wrong return type on a live host must strike"
  );
  assert!(
    !should_evict_for_relay_error(Status::QueueFull, true),
    "queue pressure on a live host must strike"
  );
}

#[cfg(feature = "napi-timer-host")]
#[test]
fn cancellation_failures_share_the_three_strike_budget_without_cleanup_double_counting() {
  use std::sync::atomic::{AtomicU32, Ordering};

  use napi::Status;

  let failures = AtomicU32::new(0);
  for expected_strikes in 1..HOST_TIMER_MAX_TRANSIENT_FAILURES {
    let relay_health = HostTimerRelayHealth::default();
    assert_eq!(
      record_host_timer_failure(&failures, &relay_health, Status::GenericFailure, true),
      HostTimerFailureAction::Retry(expected_strikes),
    );
    assert_eq!(
      record_host_timer_failure(&failures, &relay_health, Status::GenericFailure, true),
      HostTimerFailureAction::Duplicate,
      "one relay failure must consume at most one strike"
    );
  }

  let cleanup_health = HostTimerRelayHealth::default();
  cleanup_health.set_cancellation_accounting(RelayCancellationAccounting::CleanupOnly);
  assert_eq!(
    cleanup_health.cancellation_accounting(),
    RelayCancellationAccounting::CleanupOnly
  );
  assert_eq!(
    failures.load(Ordering::SeqCst),
    HOST_TIMER_MAX_TRANSIENT_FAILURES - 1,
    "schedule-failure and eviction cleanup must not mutate host health"
  );

  let final_health = HostTimerRelayHealth::default();
  assert_eq!(
    record_host_timer_failure(&failures, &final_health, Status::GenericFailure, true),
    HostTimerFailureAction::EvictHostAfterStrikes(HOST_TIMER_MAX_TRANSIENT_FAILURES),
  );
}

#[cfg(feature = "napi-timer-host")]
#[test]
fn a_same_relay_success_cannot_erase_its_recorded_failure() {
  use std::sync::atomic::{AtomicU32, Ordering};

  use napi::Status;

  let failures = AtomicU32::new(1);
  let healthy_relay = HostTimerRelayHealth::default();
  reset_host_timer_failures_after_success(&failures, &healthy_relay);
  assert_eq!(failures.load(Ordering::SeqCst), 0);

  failures.store(1, Ordering::SeqCst);
  let failed_relay = HostTimerRelayHealth::default();
  assert_eq!(
    record_host_timer_failure(&failures, &failed_relay, Status::GenericFailure, true),
    HostTimerFailureAction::Retry(2),
  );
  reset_host_timer_failures_after_success(&failures, &failed_relay);
  assert_eq!(
    failures.load(Ordering::SeqCst),
    2,
    "a later success from the same relay must not hide its cancellation failure"
  );
}
