use super::*;

struct PanickingTimerDriver {
  swept: AtomicBool,
}

impl TimerDriver for PanickingTimerDriver {
  fn register(&self, _id: TimerId, _deadline: Instant, _waker: Waker) {}

  fn cancel(&self, _id: TimerId) {}

  fn is_live(&self) -> bool {
    panic!("intentional timer-driver liveness panic");
  }

  fn on_swept(&self) {
    self.swept.store(true, Ordering::SeqCst);
    panic!("intentional timer-driver sweep panic");
  }
}

struct ReentrantLivenessDriver {
  registry: std::sync::Weak<TimerDriverRegistry>,
  registration: Mutex<Option<TimerDriverId>>,
}

impl TimerDriver for ReentrantLivenessDriver {
  fn register(&self, _id: TimerId, _deadline: Instant, _waker: Waker) {}

  fn cancel(&self, _id: TimerId) {}

  fn is_live(&self) -> bool {
    let registration = *self.registration.lock().unwrap();
    if let (Some(registry), Some(id)) = (self.registry.upgrade(), registration) {
      registry.unregister(id);
    }
    false
  }
}

struct ReentrantMultiUnregisterTimerDriver {
  registry: std::sync::Weak<TimerDriverRegistry>,
  registrations: Mutex<Vec<TimerDriverId>>,
}

impl TimerDriver for ReentrantMultiUnregisterTimerDriver {
  fn register(&self, _id: TimerId, _deadline: Instant, _waker: Waker) {}

  fn cancel(&self, _id: TimerId) {}

  fn is_live(&self) -> bool {
    if let Some(registry) = self.registry.upgrade() {
      for registration in self.registrations.lock().unwrap().iter().copied() {
        registry.unregister(registration);
      }
    }
    false
  }
}

struct ReentrantSweepTimerDriver {
  registry: std::sync::Weak<TimerDriverRegistry>,
  registration: Mutex<Option<TimerDriverId>>,
  sweeps: AtomicUsize,
  removed_before_sweep: AtomicBool,
}

impl TimerDriver for ReentrantSweepTimerDriver {
  fn register(&self, _id: TimerId, _deadline: Instant, _waker: Waker) {}

  fn cancel(&self, _id: TimerId) {}

  fn is_live(&self) -> bool {
    false
  }

  fn on_swept(&self) {
    self.sweeps.fetch_add(1, Ordering::SeqCst);
    let registration = self.registration.lock().unwrap().take();
    if let (Some(registry), Some(registration)) = (self.registry.upgrade(), registration) {
      let state = registry
        .state
        .try_lock()
        .expect("the sweep callback must run outside the timer-driver registry lock");
      assert!(
        !state.entries.contains_key(&registration),
        "the dead driver must be unlinked before its sweep callback runs"
      );
      self.removed_before_sweep.store(true, Ordering::SeqCst);
      drop(state);
      // Mirrors JsTimerHostInner::evict: the sweep already removed this
      // registration, so explicit host cleanup must remain a cheap no-op.
      registry.unregister(registration);
    }
  }
}

struct ReentrantDropDriver {
  registry: std::sync::Weak<TimerDriverRegistry>,
  fallback: TimerDriverId,
}

impl TimerDriver for ReentrantDropDriver {
  fn register(&self, _id: TimerId, _deadline: Instant, _waker: Waker) {}

  fn cancel(&self, _id: TimerId) {}
}

impl Drop for ReentrantDropDriver {
  fn drop(&mut self) {
    if let Some(registry) = self.registry.upgrade() {
      registry.unregister(self.fallback);
    }
  }
}

#[test]
fn timer_driver_registry_selects_newest_live_and_evicts_dead() {
  // Registry semantics: all-live snapshots with newest-live compatibility
  // selection, dead entries swept on contact, explicit unregister, and a
  // dead-only registry reading as NO driver.
  let registry = TimerDriverRegistry::default();
  let a = ManualStubDriver::new();
  let b = ManualStubDriver::new();
  let a_id = registry.register(Arc::clone(&a) as Arc<dyn TimerDriver>);
  let b_id = registry.register(Arc::clone(&b) as Arc<dyn TimerDriver>);
  assert_ne!(a_id, b_id, "registration handles must be distinct");
  assert_eq!(
    registry.current().map(|(id, _)| id),
    Some(b_id),
    "newest live registrant serves"
  );
  assert!(registry.has_live_driver());

  // A dead newest (stub for: its owning env torn down) is skipped AND
  // swept; selection falls back to the older live registrant.
  b.kill();
  assert_eq!(
    registry.current().map(|(id, _)| id),
    Some(a_id),
    "dead newest must be skipped"
  );
  // The sweep is permanent: resurrecting the flag must not bring the
  // evicted registration back.
  b.live.store(true, Ordering::SeqCst);
  assert_eq!(
    registry.current().map(|(id, _)| id),
    Some(a_id),
    "swept entries stay gone"
  );

  // Explicit unregister (the binding's env-cleanup path) empties the
  // registry; empty and dead-only both read as NO live driver.
  registry.unregister(a_id);
  assert!(registry.current().is_none());
  assert!(
    !registry.has_live_driver(),
    "an emptied registry must not report a live driver"
  );
}

#[cfg(panic = "unwind")]
#[test]
fn timer_driver_registry_contains_callback_panics_and_falls_back() {
  let registry = TimerDriverRegistry::default();
  let fallback = ManualStubDriver::new();
  let fallback_id = registry.register(Arc::clone(&fallback) as Arc<dyn TimerDriver>);
  let panicking = Arc::new(PanickingTimerDriver {
    swept: AtomicBool::new(false),
  });
  registry.register(Arc::clone(&panicking) as Arc<dyn TimerDriver>);

  assert_eq!(
    registry.current().map(|(id, _)| id),
    Some(fallback_id),
    "a panicking liveness callback must be treated as a dead driver"
  );
  assert!(
    panicking.swept.load(Ordering::SeqCst),
    "a panicking liveness callback must still run its contained sweep hook"
  );
  assert!(
    registry.has_live_driver(),
    "the healthy fallback must remain selectable"
  );
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn timer_driver_registry_callbacks_and_drops_run_outside_registry_lock() {
  use std::{sync::mpsc, time::Duration};

  let registry = Arc::new(TimerDriverRegistry::default());
  let fallback = ManualStubDriver::new();
  let fallback_id = registry.register(Arc::clone(&fallback) as Arc<dyn TimerDriver>);
  let reentrant = Arc::new(ReentrantLivenessDriver {
    registry: Arc::downgrade(&registry),
    registration: Mutex::new(None),
  });
  let reentrant_id = registry.register(Arc::clone(&reentrant) as Arc<dyn TimerDriver>);
  *reentrant.registration.lock().unwrap() = Some(reentrant_id);

  let (selection_tx, selection_rx) = mpsc::sync_channel(1);
  let selection_registry = Arc::clone(&registry);
  let selection_thread = std::thread::spawn(move || {
    selection_tx
      .send(selection_registry.current().map(|(id, _)| id))
      .unwrap();
  });
  assert_eq!(
    selection_rx
      .recv_timeout(Duration::from_secs(10))
      .expect("is_live re-entry deadlocked"),
    Some(fallback_id)
  );
  selection_thread.join().unwrap();

  let drop_driver: Arc<dyn TimerDriver> = Arc::new(ReentrantDropDriver {
    registry: Arc::downgrade(&registry),
    fallback: fallback_id,
  });
  let drop_id = registry.register(Arc::clone(&drop_driver));
  drop(drop_driver);

  let (drop_tx, drop_rx) = mpsc::sync_channel(1);
  let drop_registry = Arc::clone(&registry);
  let drop_thread = std::thread::spawn(move || {
    drop_registry.unregister(drop_id);
    drop_tx.send(()).unwrap();
  });
  drop_rx
    .recv_timeout(Duration::from_secs(10))
    .expect("driver destructor re-entry deadlocked");
  drop_thread.join().unwrap();
  assert!(
    registry.current().is_none(),
    "the destructor must be able to unregister the fallback"
  );
}

#[test]
fn timer_driver_registry_large_reentrant_sweep_preserves_keyed_order() {
  const DRIVER_PAIRS: usize = 2_048;

  let registry = Arc::new(TimerDriverRegistry::default());
  let mut dead = Vec::with_capacity(DRIVER_PAIRS + 1);
  let mut live = Vec::with_capacity(DRIVER_PAIRS);
  let mut live_ids = Vec::with_capacity(DRIVER_PAIRS);
  for _ in 0..DRIVER_PAIRS {
    let driver = Arc::new(ReentrantSweepTimerDriver {
      registry: Arc::downgrade(&registry),
      registration: Mutex::new(None),
      sweeps: AtomicUsize::new(0),
      removed_before_sweep: AtomicBool::new(false),
    });
    let id = registry.register(Arc::clone(&driver) as Arc<dyn TimerDriver>);
    *driver.registration.lock().unwrap() = Some(id);
    dead.push(driver);

    let driver = ManualStubDriver::new();
    live_ids.push(registry.register(Arc::clone(&driver) as Arc<dyn TimerDriver>));
    live.push(driver);
  }
  let dead_tail = Arc::new(ReentrantSweepTimerDriver {
    registry: Arc::downgrade(&registry),
    registration: Mutex::new(None),
    sweeps: AtomicUsize::new(0),
    removed_before_sweep: AtomicBool::new(false),
  });
  let dead_tail_id = registry.register(Arc::clone(&dead_tail) as Arc<dyn TimerDriver>);
  *dead_tail.registration.lock().unwrap() = Some(dead_tail_id);
  dead.push(dead_tail);

  let selection = registry.live();
  assert_eq!(
    selection
      .as_slice()
      .iter()
      .map(|(id, _)| *id)
      .collect::<Vec<_>>(),
    live_ids,
    "sweeping every interleaved dead host must retain live registration order"
  );
  drop(selection);
  assert!(
    dead.iter().all(|driver| {
      driver.sweeps.load(Ordering::SeqCst) == 1
        && driver.removed_before_sweep.load(Ordering::SeqCst)
        && driver.registration.lock().unwrap().is_none()
    }),
    "every dead host must be unlinked and run exactly one binding-shaped eviction hook"
  );

  {
    let state = registry
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    assert_eq!(state.entries.len(), DRIVER_PAIRS);
    assert_eq!(state.oldest, live_ids.first().copied());
    assert_eq!(state.newest, live_ids.last().copied());
    assert_eq!(
      state
        .ordered_snapshot()
        .iter()
        .map(|(id, _)| *id)
        .collect::<Vec<_>>(),
      live_ids,
      "keyed removals must preserve the linked order of every live host"
    );
  }
  let second_selection = registry.live();
  assert_eq!(
    second_selection
      .as_slice()
      .iter()
      .map(|(id, _)| *id)
      .collect::<Vec<_>>(),
    live_ids,
    "a second selection must retain the same live order"
  );
  drop(second_selection);
  assert!(
    dead
      .iter()
      .all(|driver| driver.sweeps.load(Ordering::SeqCst) == 1),
    "permanently swept hosts must not receive repeated eviction callbacks"
  );
  assert_eq!(
    registry.current().map(|(id, _)| id),
    live_ids.last().copied(),
    "newest-live compatibility selection must survive the mass sweep"
  );

  drop(live);
  drop(dead);
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn timer_driver_registry_snapshot_contains_each_driver_drop() {
  if run_in_subprocess(
    timer_driver_registry_snapshot_contains_each_driver_drop,
    "reentrant liveness removal must not combine timer-driver destructor panics",
  ) {
    let registry = Arc::new(TimerDriverRegistry::default());
    let fallback = ManualStubDriver::new();
    let fallback_id = registry.register(Arc::clone(&fallback) as Arc<dyn TimerDriver>);
    let reentrant = Arc::new(ReentrantMultiUnregisterTimerDriver {
      registry: Arc::downgrade(&registry),
      registrations: Mutex::new(Vec::new()),
    });
    registry.register(Arc::clone(&reentrant) as Arc<dyn TimerDriver>);

    let first_cancels = Arc::new(AtomicUsize::new(0));
    let first_drops = Arc::new(AtomicUsize::new(0));
    let first = Arc::new(PanickingCancelDropTimerDriver {
      cancels: Arc::clone(&first_cancels),
      drops: Arc::clone(&first_drops),
    });
    let first_id = registry.register(Arc::clone(&first) as Arc<dyn TimerDriver>);
    drop(first);

    let second_cancels = Arc::new(AtomicUsize::new(0));
    let second_drops = Arc::new(AtomicUsize::new(0));
    let second = Arc::new(PanickingCancelDropTimerDriver {
      cancels: Arc::clone(&second_cancels),
      drops: Arc::clone(&second_drops),
    });
    let second_id = registry.register(Arc::clone(&second) as Arc<dyn TimerDriver>);
    drop(second);
    *reentrant.registrations.lock().unwrap() = vec![first_id, second_id];

    assert_eq!(
      registry.current().map(|(id, _)| id),
      Some(fallback_id),
      "selection must retry after reentrant removals and preserve the healthy fallback"
    );
    assert_eq!(first_cancels.load(Ordering::SeqCst), 0);
    assert_eq!(second_cancels.load(Ordering::SeqCst), 0);
    assert_eq!(first_drops.load(Ordering::SeqCst), 1);
    assert_eq!(second_drops.load(Ordering::SeqCst), 1);
    assert_eq!(
      registry
        .state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .entries
        .len(),
      1
    );
  }
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn timer_driver_registry_live_result_contains_each_driver_drop() {
  if run_in_subprocess(
    timer_driver_registry_live_result_contains_each_driver_drop,
    "a returned live snapshot must not combine final timer-driver destructor panics",
  ) {
    let registry = TimerDriverRegistry::default();

    let first_cancels = Arc::new(AtomicUsize::new(0));
    let first_drops = Arc::new(AtomicUsize::new(0));
    let first = Arc::new(PanickingCancelDropTimerDriver {
      cancels: Arc::clone(&first_cancels),
      drops: Arc::clone(&first_drops),
    });
    let first_id = registry.register(Arc::clone(&first) as Arc<dyn TimerDriver>);
    drop(first);

    let second_cancels = Arc::new(AtomicUsize::new(0));
    let second_drops = Arc::new(AtomicUsize::new(0));
    let second = Arc::new(PanickingCancelDropTimerDriver {
      cancels: Arc::clone(&second_cancels),
      drops: Arc::clone(&second_drops),
    });
    let second_id = registry.register(Arc::clone(&second) as Arc<dyn TimerDriver>);
    drop(second);

    let live = registry.live();
    assert_eq!(live.len(), 2);
    registry.unregister(first_id);
    registry.unregister(second_id);
    drop(live);

    assert_eq!(first_cancels.load(Ordering::SeqCst), 0);
    assert_eq!(second_cancels.load(Ordering::SeqCst), 0);
    assert_eq!(first_drops.load(Ordering::SeqCst), 1);
    assert_eq!(second_drops.load(Ordering::SeqCst), 1);
    assert!(
      registry
        .state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .entries
        .is_empty()
    );
  }
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn timer_driver_registry_drop_contains_each_driver_destructor() {
  if run_in_subprocess(
    timer_driver_registry_drop_contains_each_driver_destructor,
    "registry drop must contain every driver destructor panic",
  ) {
    let first_drops = Arc::new(AtomicUsize::new(0));
    let second_drops = Arc::new(AtomicUsize::new(0));
    let registry = TimerDriverRegistry::default();
    let first = Arc::new(PanickingCancelDropTimerDriver {
      cancels: Arc::new(AtomicUsize::new(0)),
      drops: Arc::clone(&first_drops),
    });
    let second = Arc::new(PanickingCancelDropTimerDriver {
      cancels: Arc::new(AtomicUsize::new(0)),
      drops: Arc::clone(&second_drops),
    });
    registry.register(Arc::clone(&first) as Arc<dyn TimerDriver>);
    registry.register(Arc::clone(&second) as Arc<dyn TimerDriver>);
    drop(first);
    drop(second);

    drop(registry);

    assert_eq!(first_drops.load(Ordering::SeqCst), 1);
    assert_eq!(second_drops.load(Ordering::SeqCst), 1);
  }
}
