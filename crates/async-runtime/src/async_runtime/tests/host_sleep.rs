use super::*;

struct TestHostileRawWakerState {
  clones: AtomicUsize,
  drop_panics: AtomicUsize,
  panic_on_clone: Option<usize>,
}

struct TestHostileRawWakerToken {
  state: Arc<TestHostileRawWakerState>,
  panic_on_drop: bool,
}

unsafe fn clone_test_hostile_waker(data: *const ()) -> std::task::RawWaker {
  let token = unsafe { &*data.cast::<TestHostileRawWakerToken>() };
  let clone = token.state.clones.fetch_add(1, Ordering::SeqCst) + 1;
  assert_ne!(
    token.state.panic_on_clone,
    Some(clone),
    "intentional RawWaker clone panic"
  );
  let clone = Box::new(TestHostileRawWakerToken {
    state: Arc::clone(&token.state),
    panic_on_drop: true,
  });
  std::task::RawWaker::new(Box::into_raw(clone).cast(), &TEST_HOSTILE_RAW_WAKER_VTABLE)
}

unsafe fn wake_test_hostile_waker(data: *const ()) {
  unsafe { drop_test_hostile_waker(data) };
}

unsafe fn wake_test_hostile_waker_by_ref(_data: *const ()) {}

unsafe fn drop_test_hostile_waker(data: *const ()) {
  let token = unsafe { Box::from_raw(data.cast_mut().cast::<TestHostileRawWakerToken>()) };
  if token.panic_on_drop {
    token.state.drop_panics.fetch_add(1, Ordering::SeqCst);
    panic!("intentional cloned RawWaker destructor panic");
  }
}

static TEST_HOSTILE_RAW_WAKER_VTABLE: std::task::RawWakerVTable = std::task::RawWakerVTable::new(
  clone_test_hostile_waker,
  wake_test_hostile_waker,
  wake_test_hostile_waker_by_ref,
  drop_test_hostile_waker,
);

fn test_hostile_waker(state: Arc<TestHostileRawWakerState>) -> Waker {
  let token = Box::new(TestHostileRawWakerToken {
    state,
    panic_on_drop: false,
  });
  let raw = std::task::RawWaker::new(Box::into_raw(token).cast(), &TEST_HOSTILE_RAW_WAKER_VTABLE);
  unsafe { Waker::from_raw(raw) }
}

/// Test-local host driver: fires each registered timer from a helper OS
/// thread at its deadline (re-registration under the same id refreshes the
/// waker without arming a second thread, per the `TimerDriver` contract).
struct StubHostTimerDriver {
  timers: Mutex<FxHashMap<TimerId, StubTimerCell>>,
}

impl StubHostTimerDriver {
  fn new() -> Self {
    Self {
      timers: Mutex::new(FxHashMap::default()),
    }
  }
}

impl TimerDriver for StubHostTimerDriver {
  fn register(&self, id: TimerId, deadline: Instant, waker: Waker) {
    let mut timers = self.timers.lock().unwrap();
    if let Some(cell) = timers.get(&id) {
      *cell.0.lock().unwrap() = waker;
      return;
    }
    let cell = Arc::new((Mutex::new(waker), AtomicBool::new(false)));
    timers.insert(id, Arc::clone(&cell));
    std::thread::spawn(move || {
      let now = Instant::now();
      if deadline > now {
        std::thread::sleep(deadline - now);
      }
      if !cell.1.load(Ordering::SeqCst) {
        cell.0.lock().unwrap().wake_by_ref();
      }
    });
  }

  fn cancel(&self, id: TimerId) {
    let removed = self.timers.lock().unwrap().remove(&id);
    if let Some(cell) = removed {
      cell.1.store(true, Ordering::SeqCst);
    }
  }
}

struct PanickingRegisterTimerDriver {
  registers: AtomicUsize,
  cancels: Mutex<Vec<TimerId>>,
  pending: Mutex<FxHashMap<TimerId, Waker>>,
}

impl PanickingRegisterTimerDriver {
  fn new() -> Arc<Self> {
    Arc::new(Self {
      registers: AtomicUsize::new(0),
      cancels: Mutex::new(Vec::new()),
      pending: Mutex::new(FxHashMap::default()),
    })
  }
}

impl TimerDriver for PanickingRegisterTimerDriver {
  fn register(&self, id: TimerId, _deadline: Instant, waker: Waker) {
    self.registers.fetch_add(1, Ordering::SeqCst);
    self.pending.lock().unwrap().insert(id, waker);
    panic!("intentional timer-driver register panic after arming");
  }

  fn cancel(&self, id: TimerId) {
    self.cancels.lock().unwrap().push(id);
    self.pending.lock().unwrap().remove(&id);
  }
}

struct PanicBeforeRetainingTimerDriver {
  registers: AtomicUsize,
}

impl TimerDriver for PanicBeforeRetainingTimerDriver {
  fn register(&self, _id: TimerId, _deadline: Instant, _waker: Waker) {
    self.registers.fetch_add(1, Ordering::SeqCst);
    panic!("intentional timer-driver register panic before retaining its waker");
  }

  fn cancel(&self, _id: TimerId) {}
}

struct UnregisterLaterThenPanicTimerDriver {
  registry: Weak<TimerDriverRegistry>,
  later: Mutex<Option<TimerDriverId>>,
  registers: AtomicUsize,
}

impl TimerDriver for UnregisterLaterThenPanicTimerDriver {
  fn register(&self, _id: TimerId, _deadline: Instant, _waker: Waker) {
    self.registers.fetch_add(1, Ordering::SeqCst);
    let later = *self.later.lock().unwrap();
    if let (Some(registry), Some(later)) = (self.registry.upgrade(), later) {
      registry.unregister(later);
    }
    panic!("intentional earlier timer-driver panic after unregistering a later driver");
  }

  fn cancel(&self, _id: TimerId) {}
}

/// Waker whose `wake` just latches a flag -- observable evidence that a
/// wake was DELIVERED (not merely that eviction bookkeeping ran).
#[derive(Default)]
struct WakeFlag(AtomicBool);

impl std::task::Wake for WakeFlag {
  fn wake(self: Arc<Self>) {
    self.0.store(true, Ordering::SeqCst);
  }
}

/// Local driver registry holding exactly `driver` (the common single-host
/// shape of the ported pre-registry tests).
fn registry_with(driver: Arc<dyn TimerDriver>) -> Arc<TimerDriverRegistry> {
  let registry = Arc::new(TimerDriverRegistry::default());
  registry.register(driver);
  registry
}

#[cfg(panic = "unwind")]
#[test]
fn current_thread_sleep_without_host_driver_fails_loud() {
  // Missing-driver invariant: a CT runtime without a registered host driver
  // must fail LOUD with this exact diagnostic -- never a silent never-firing
  // debounce or a misleading certain-deadlock panic later.
  let metrics = Arc::new(RuntimeMetrics::default());
  let executor = Arc::new(CurrentThreadExecutor::with_detection(metrics, false, None));
  let backend = RuntimeBackend::from_executor(RuntimeExecutor::CurrentThread(executor));

  let payload = catch_unwind(AssertUnwindSafe(|| {
    let _sleep = make_sleep(
      &backend,
      &Arc::new(TimerDriverRegistry::default()),
      Instant::now() + Duration::from_millis(10),
    );
  }))
  .expect_err("sleep_until on CurrentThread without a driver must panic");
  let message = payload
    .downcast_ref::<String>()
    .cloned()
    .or_else(|| payload.downcast_ref::<&str>().map(|s| (*s).to_string()))
    .expect("panic payload must be a message");
  assert!(
    message.contains("CurrentThread runtime has no live timer driver registered"),
    "the diagnostic must name the missing driver, got: {message}"
  );
}

#[test]
fn host_sleep_reconciles_large_driver_sets_without_duplicate_arms() {
  const DRIVERS: usize = 512;

  let metrics = Arc::new(RuntimeMetrics::default());
  let executor = Arc::new(CurrentThreadExecutor::with_detection(metrics, false, None));
  let backend =
    RuntimeBackend::from_executor(RuntimeExecutor::CurrentThread(Arc::clone(&executor)));
  let registry = Arc::new(TimerDriverRegistry::default());
  let drivers = (0..DRIVERS)
    .map(|_| {
      let driver = ManualStubDriver::new();
      registry.register(Arc::clone(&driver) as Arc<dyn TimerDriver>);
      driver
    })
    .collect::<Vec<_>>();
  let mut sleep = make_sleep(
    &backend,
    &registry,
    Instant::now() + Duration::from_secs(60),
  );
  let mut cx = Context::from_waker(Waker::noop());

  assert!(Pin::new(&mut sleep).poll(&mut cx).is_pending());
  assert!(Pin::new(&mut sleep).poll(&mut cx).is_pending());
  let timer_id = drivers[0].registers.lock().unwrap()[0].0;
  match &sleep.inner {
    SleepInner::Host(host) => assert_eq!(host.armed.len(), DRIVERS),
    #[cfg(napi_runtime_os_threads)]
    SleepInner::Heap(_) => panic!("CurrentThread sleep must use host timers"),
  }
  for driver in &drivers {
    assert_eq!(
      driver.registers.lock().unwrap().len(),
      2,
      "a re-poll must refresh each live driver exactly once"
    );
  }

  for driver in drivers.iter().step_by(2) {
    driver.kill();
  }
  assert!(Pin::new(&mut sleep).poll(&mut cx).is_pending());
  match &sleep.inner {
    SleepInner::Host(host) => assert_eq!(host.armed.len(), DRIVERS / 2),
    #[cfg(napi_runtime_os_threads)]
    SleepInner::Heap(_) => panic!("CurrentThread sleep must use host timers"),
  }
  for (index, driver) in drivers.iter().enumerate() {
    let registers = driver.registers.lock().unwrap().len();
    let cancels = driver.cancels.lock().unwrap().clone();
    if index % 2 == 0 {
      assert_eq!(registers, 2);
      assert_eq!(cancels, vec![timer_id]);
    } else {
      assert_eq!(registers, 3);
      assert!(cancels.is_empty());
    }
  }

  drop(sleep);
  for driver in drivers {
    assert_eq!(
      driver.cancels.lock().unwrap().as_slice(),
      &[timer_id],
      "every physical arm must be cancelled exactly once"
    );
  }
  assert_eq!(registry.pending_len(), 0);
  assert!(!executor.host_timers.has_pending());
}

#[cfg(panic = "unwind")]
#[test]
fn host_sleep_register_unwind_preserves_every_possible_arm_for_cancellation() {
  let metrics = Arc::new(RuntimeMetrics::default());
  let executor = Arc::new(CurrentThreadExecutor::with_detection(metrics, false, None));
  let backend =
    RuntimeBackend::from_executor(RuntimeExecutor::CurrentThread(Arc::clone(&executor)));
  let healthy = ManualStubDriver::new();
  let registry = registry_with(Arc::clone(&healthy) as Arc<dyn TimerDriver>);
  let deadline = Instant::now() + Duration::from_secs(60);
  let mut sleep = make_sleep(&backend, &registry, deadline);
  let mut cx = Context::from_waker(Waker::noop());

  assert!(Pin::new(&mut sleep).poll(&mut cx).is_pending());
  let timer_id = healthy.registers.lock().unwrap()[0].0;

  let panicking = PanickingRegisterTimerDriver::new();
  registry.register(Arc::clone(&panicking) as Arc<dyn TimerDriver>);
  let result = catch_unwind(AssertUnwindSafe(|| {
    let _ = Pin::new(&mut sleep).poll(&mut cx);
  }));
  assert!(
    result.is_err(),
    "the hostile register panic must retain its normal propagation"
  );
  assert_eq!(
    healthy.registers.lock().unwrap().len(),
    2,
    "the previously armed driver must have completed its refresh before the later panic"
  );
  assert_eq!(panicking.registers.load(Ordering::SeqCst), 1);
  assert!(
    panicking.pending.lock().unwrap().contains_key(&timer_id),
    "the hostile driver must model an arm committed before it panics"
  );

  drop(sleep);
  assert_eq!(
    healthy.cancels.lock().unwrap().as_slice(),
    &[timer_id],
    "unwind must preserve cancellation ownership for the previously armed driver"
  );
  assert_eq!(
    panicking.cancels.lock().unwrap().as_slice(),
    &[timer_id],
    "unwind must preserve cancellation ownership for the driver that armed and then panicked"
  );
  assert!(panicking.pending.lock().unwrap().is_empty());
  assert_eq!(registry.pending_len(), 0);
  assert!(!executor.host_timers.has_pending());
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn host_sleep_register_unwind_contains_later_unregistered_driver_drop() {
  if run_in_subprocess(
    host_sleep_register_unwind_contains_later_unregistered_driver_drop,
    "an earlier register panic must not combine with a later unregistered driver's destructor \
     panic",
  ) {
    let metrics = Arc::new(RuntimeMetrics::default());
    let executor = Arc::new(CurrentThreadExecutor::with_detection(metrics, false, None));
    let backend =
      RuntimeBackend::from_executor(RuntimeExecutor::CurrentThread(Arc::clone(&executor)));
    let registry = Arc::new(TimerDriverRegistry::default());
    let earlier = Arc::new(UnregisterLaterThenPanicTimerDriver {
      registry: Arc::downgrade(&registry),
      later: Mutex::new(None),
      registers: AtomicUsize::new(0),
    });
    registry.register(Arc::clone(&earlier) as Arc<dyn TimerDriver>);

    let later_cancels = Arc::new(AtomicUsize::new(0));
    let later_drops = Arc::new(AtomicUsize::new(0));
    let later = Arc::new(PanickingCancelDropTimerDriver {
      cancels: Arc::clone(&later_cancels),
      drops: Arc::clone(&later_drops),
    });
    let later_id = registry.register(Arc::clone(&later) as Arc<dyn TimerDriver>);
    *earlier.later.lock().unwrap() = Some(later_id);
    drop(later);

    let mut sleep = make_sleep(
      &backend,
      &registry,
      Instant::now() + Duration::from_secs(60),
    );
    let mut cx = Context::from_waker(Waker::noop());
    let result = catch_unwind(AssertUnwindSafe(|| {
      let _ = Pin::new(&mut sleep).poll(&mut cx);
    }));

    assert!(
      result.is_err(),
      "the earlier driver's register panic must still propagate"
    );
    assert_eq!(earlier.registers.load(Ordering::SeqCst), 1);
    assert_eq!(
      later_drops.load(Ordering::SeqCst),
      0,
      "the complete live snapshot must enter Sleep cancellation ownership before callbacks"
    );

    drop(sleep);
    assert_eq!(
      later_cancels.load(Ordering::SeqCst),
      1,
      "the later driver must remain owned for cancellation despite its registry removal"
    );
    assert_eq!(
      later_drops.load(Ordering::SeqCst),
      1,
      "the later driver's final destructor must run once behind containment"
    );
    assert_eq!(registry.pending_len(), 0);
    assert!(!executor.host_timers.has_pending());
  }
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn host_sleep_cancel_contains_each_callback_and_driver_drop_independently() {
  if run_in_subprocess(
    host_sleep_cancel_contains_each_callback_and_driver_drop_independently,
    "host timer cancellation and driver destruction must not double-panic or skip later arms",
  ) {
    let metrics = Arc::new(RuntimeMetrics::default());
    let executor = Arc::new(CurrentThreadExecutor::with_detection(metrics, false, None));
    let backend =
      RuntimeBackend::from_executor(RuntimeExecutor::CurrentThread(Arc::clone(&executor)));
    let cancels = Arc::new(AtomicUsize::new(0));
    let drops = Arc::new(AtomicUsize::new(0));
    let hostile = Arc::new(PanickingCancelDropTimerDriver {
      cancels: Arc::clone(&cancels),
      drops: Arc::clone(&drops),
    });
    let healthy = ManualStubDriver::new();
    let registry = Arc::new(TimerDriverRegistry::default());
    let hostile_id = registry.register(Arc::clone(&hostile) as Arc<dyn TimerDriver>);
    registry.register(Arc::clone(&healthy) as Arc<dyn TimerDriver>);
    let mut sleep = make_sleep(
      &backend,
      &registry,
      Instant::now() + Duration::from_secs(60),
    );
    let mut cx = Context::from_waker(Waker::noop());

    assert!(Pin::new(&mut sleep).poll(&mut cx).is_pending());
    let timer_id = healthy.registers.lock().unwrap()[0].0;

    // Leave the Sleep's arm as the hostile driver's final Arc, so cleanup must
    // independently contain both its cancel panic and its destructor panic.
    registry.unregister(hostile_id);
    drop(hostile);
    drop(sleep);
    assert_eq!(cancels.load(Ordering::SeqCst), 1);
    assert_eq!(drops.load(Ordering::SeqCst), 1);
    assert_eq!(
      healthy.cancels.lock().unwrap().as_slice(),
      &[timer_id],
      "one hostile cancellation must not skip later armed drivers"
    );
    assert_eq!(registry.pending_len(), 0);
    assert!(!executor.host_timers.has_pending());
  }
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn host_sleep_first_poll_clone_and_drop_panics_do_not_double_panic() {
  if run_in_subprocess(
    host_sleep_first_poll_clone_and_drop_panics_do_not_double_panic,
    "host timer first-poll cleanup must not abort after clone and destructor panics",
  ) {
    let metrics = Arc::new(RuntimeMetrics::default());
    let executor = Arc::new(CurrentThreadExecutor::with_detection(metrics, false, None));
    let backend =
      RuntimeBackend::from_executor(RuntimeExecutor::CurrentThread(Arc::clone(&executor)));
    let driver = ManualStubDriver::new();
    let registry = registry_with(Arc::clone(&driver) as Arc<dyn TimerDriver>);
    let state = Arc::new(TestHostileRawWakerState {
      clones: AtomicUsize::new(0),
      drop_panics: AtomicUsize::new(0),
      panic_on_clone: Some(2),
    });

    let result = catch_unwind(AssertUnwindSafe(|| {
      let mut sleep = make_sleep(
        &backend,
        &registry,
        Instant::now() + Duration::from_secs(60),
      );
      let waker = test_hostile_waker(Arc::clone(&state));
      let mut cx = Context::from_waker(&waker);
      let _ = Pin::new(&mut sleep).poll(&mut cx);
    }));
    assert!(
      result.is_err(),
      "the original RawWaker clone panic must still propagate"
    );
    assert_eq!(state.clones.load(Ordering::SeqCst), 2);
    assert_eq!(
      state.drop_panics.load(Ordering::SeqCst),
      1,
      "the first clone must be destroyed once behind a contained boundary"
    );
    assert!(driver.registers.lock().unwrap().is_empty());
    assert_eq!(registry.pending_len(), 0);
    assert!(!executor.host_timers.has_pending());
  }
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn host_sleep_register_unwind_contains_unretained_waker_drop() {
  if run_in_subprocess(
    host_sleep_register_unwind_contains_unretained_waker_drop,
    "timer-driver register unwind must not double-panic through its unretained waker",
  ) {
    let metrics = Arc::new(RuntimeMetrics::default());
    let executor = Arc::new(CurrentThreadExecutor::with_detection(metrics, false, None));
    let backend =
      RuntimeBackend::from_executor(RuntimeExecutor::CurrentThread(Arc::clone(&executor)));
    let driver = Arc::new(PanicBeforeRetainingTimerDriver {
      registers: AtomicUsize::new(0),
    });
    let registry = registry_with(Arc::clone(&driver) as Arc<dyn TimerDriver>);
    let state = Arc::new(TestHostileRawWakerState {
      clones: AtomicUsize::new(0),
      drop_panics: AtomicUsize::new(0),
      panic_on_clone: None,
    });
    let mut sleep = make_sleep(
      &backend,
      &registry,
      Instant::now() + Duration::from_secs(60),
    );
    let waker = test_hostile_waker(Arc::clone(&state));
    let mut cx = Context::from_waker(&waker);

    let result = catch_unwind(AssertUnwindSafe(|| {
      let _ = Pin::new(&mut sleep).poll(&mut cx);
    }));
    assert!(
      result.is_err(),
      "the timer-driver register panic must still propagate"
    );
    assert_eq!(driver.registers.load(Ordering::SeqCst), 1);
    assert_eq!(state.clones.load(Ordering::SeqCst), 3);
    assert_eq!(
      state.drop_panics.load(Ordering::SeqCst),
      1,
      "the unretained register argument must be destroyed once behind the proxy boundary"
    );
    assert_eq!(registry.pending_len(), 1);
    assert!(executor.host_timers.has_pending());

    drop(sleep);
    assert_eq!(
      state.drop_panics.load(Ordering::SeqCst),
      3,
      "repoll and registry wakers must retain their existing contained cleanup"
    );
    assert_eq!(registry.pending_len(), 0);
    assert!(!executor.host_timers.has_pending());
  }
}

#[test]
fn host_sleep_rearms_on_next_live_driver_after_eviction() {
  // A sleep armed on a driver whose host dies must keep every remaining live
  // registrant armed with its remaining time preserved
  // (absolute deadline), keep the executor's wake-token accounting at
  // exactly one entry throughout, and cancel on the driver it is CURRENTLY
  // armed on when dropped.
  let metrics = Arc::new(RuntimeMetrics::default());
  let executor = Arc::new(CurrentThreadExecutor::with_detection(metrics, false, None));
  let backend =
    RuntimeBackend::from_executor(RuntimeExecutor::CurrentThread(Arc::clone(&executor)));

  let a = ManualStubDriver::new();
  let b = ManualStubDriver::new();
  let registry = registry_with(Arc::clone(&a) as Arc<dyn TimerDriver>);
  let deadline = Instant::now() + Duration::from_secs(60);

  let (timer_id, b_id) = {
    let mut sleep = std::pin::pin!(make_sleep(&backend, &registry, deadline));
    let mut cx = Context::from_waker(Waker::noop());

    // First poll arms on A (the only registrant) and takes the wake-token.
    assert!(sleep.as_mut().poll(&mut cx).is_pending());
    let (timer_id, armed_deadline) = a.registers.lock().unwrap()[0];
    assert_eq!(armed_deadline, deadline);
    assert!(
      executor.host_timers.has_pending(),
      "first poll must arm the wake-token"
    );

    // A's host dies; a newer live registrant appears (the binding shape:
    // eviction wakes every pending sleep, which then re-polls -- here the
    // re-poll is driven manually).
    a.kill();
    let b_id = registry.register(Arc::clone(&b) as Arc<dyn TimerDriver>);
    assert!(sleep.as_mut().poll(&mut cx).is_pending());
    assert_eq!(
      b.registers.lock().unwrap().as_slice(),
      &[(timer_id, deadline)],
      "the re-poll must re-arm the SAME timer id at the SAME absolute deadline on the live driver"
    );
    assert_eq!(
      a.cancels.lock().unwrap().as_slice(),
      &[timer_id],
      "the dead driver gets a best-effort cancel for the old arm"
    );
    assert_eq!(
      registry.current().map(|(id, _)| id),
      Some(b_id),
      "the dead driver was evicted"
    );
    assert!(
      executor.host_timers.has_pending(),
      "the wake-token survives the re-arm (still exactly this sleep's entry)"
    );
    (timer_id, b_id)
  };

  // Drop (the pin! scope ended): cancel goes to the CURRENT driver, and the
  // wake-token retires.
  let _ = b_id;
  assert_eq!(b.cancels.lock().unwrap().as_slice(), &[timer_id]);
  assert!(
    !executor.host_timers.has_pending(),
    "drop must retire the wake-token"
  );
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn host_sleep_races_live_timer_drivers_and_cancels_the_starved_arm() {
  let metrics = Arc::new(RuntimeMetrics::default());
  let executor = Arc::new(CurrentThreadExecutor::with_detection(metrics, false, None));
  let backend =
    RuntimeBackend::from_executor(RuntimeExecutor::CurrentThread(Arc::clone(&executor)));
  let responsive = Arc::new(StubHostTimerDriver::new());
  let starved = ManualStubDriver::new();
  let registry = Arc::new(TimerDriverRegistry::default());
  registry.register(Arc::clone(&responsive) as Arc<dyn TimerDriver>);
  // Newest-live-only selection would arm exclusively on this host and never
  // receive a wake. The responsive older host must be raced in parallel.
  registry.register(Arc::clone(&starved) as Arc<dyn TimerDriver>);

  let wake_count = Arc::new(CountingWake(AtomicUsize::new(0)));
  let waker = Waker::from(Arc::clone(&wake_count));
  let mut cx = Context::from_waker(&waker);
  // This deadline's pre-fire budget covers only `make_sleep` plus the very
  // next poll (a past-due Sleep completes inline and would bypass the
  // racing-arm machinery under test); 500ms dwarfs those two statements on
  // a starved runner without dragging the fire wait out.
  let deadline = Instant::now() + Duration::from_millis(500);
  let mut sleep = make_sleep(&backend, &registry, deadline);
  assert!(Pin::new(&mut sleep).poll(&mut cx).is_pending());

  let responsive_timer = *responsive
    .timers
    .lock()
    .unwrap()
    .keys()
    .next()
    .expect("responsive timer must be armed");
  assert_eq!(
    starved.registers.lock().unwrap().as_slice(),
    &[(responsive_timer, deadline)],
    "every live host must receive the same timer identity and absolute deadline"
  );

  // Event-based fire wait (this was a fixed 140ms sleep, which required
  // the responsive stub's freshly spawned fire thread to get CPU inside
  // ~80ms on a starved CI host). The wait is structurally sound: the
  // starved ManualStubDriver has NO fire path (it only records), so the
  // one-and-only wake can come from the responsive host -- the bound is a
  // pure hang detector.
  let fire_bound = Instant::now() + Duration::from_secs(30);
  while wake_count.0.load(Ordering::SeqCst) == 0 {
    assert!(
      Instant::now() < fire_bound,
      "the responsive host must wake a sleep whose newest host is live but starved"
    );
    std::thread::sleep(Duration::from_millis(10));
  }
  // The stub fires at (or after) the shared absolute deadline, so the wall
  // clock is past `deadline` here and the poll completes.
  assert!(Pin::new(&mut sleep).poll(&mut cx).is_ready());
  assert_eq!(
    starved.cancels.lock().unwrap().as_slice(),
    &[responsive_timer],
    "completion through the winning host must cancel the starved losing arm"
  );
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn host_sleep_repolls_all_pending_timers_onto_a_late_registered_driver() {
  use std::sync::mpsc;

  struct ReentrantTimerRegistrationWake {
    registry: Weak<TimerDriverRegistry>,
    wakes: AtomicUsize,
    reentered: AtomicBool,
  }

  impl std::task::Wake for ReentrantTimerRegistrationWake {
    fn wake(self: Arc<Self>) {
      self.wakes.fetch_add(1, Ordering::SeqCst);
      if let Some(registry) = self.registry.upgrade() {
        let _ = registry.has_live_driver();
        self.reentered.store(true, Ordering::SeqCst);
      }
    }
  }

  let metrics = Arc::new(RuntimeMetrics::default());
  let executor = Arc::new(CurrentThreadExecutor::with_detection(metrics, false, None));
  let backend =
    RuntimeBackend::from_executor(RuntimeExecutor::CurrentThread(Arc::clone(&executor)));
  let registry = Arc::new(TimerDriverRegistry::default());
  let starved = ManualStubDriver::new();
  registry.register(Arc::clone(&starved) as Arc<dyn TimerDriver>);

  // The whole pre-fire phase (four polls plus a registration-thread round
  // trip) must finish while the wall clock is still BEFORE this shared
  // deadline: a past-due `Sleep` completes inline at poll
  // (`Instant::now() >= deadline`) and bypasses the repoll machinery under
  // test. 2s dwarfs the phase's worst observed CI overhead (tens of ms on
  // a starved GitHub macOS runner) without dragging the fire wait out.
  let deadline = Instant::now() + Duration::from_secs(2);
  let mut first = make_sleep(&backend, &registry, deadline);
  let mut second = make_sleep(&backend, &registry, deadline);
  let first_wake = Arc::new(ReentrantTimerRegistrationWake {
    registry: Arc::downgrade(&registry),
    wakes: AtomicUsize::new(0),
    reentered: AtomicBool::new(false),
  });
  let second_wake = Arc::new(ReentrantTimerRegistrationWake {
    registry: Arc::downgrade(&registry),
    wakes: AtomicUsize::new(0),
    reentered: AtomicBool::new(false),
  });
  let first_waker = Waker::from(Arc::clone(&first_wake));
  let second_waker = Waker::from(Arc::clone(&second_wake));
  let mut first_cx = Context::from_waker(&first_waker);
  let mut second_cx = Context::from_waker(&second_waker);

  assert!(Pin::new(&mut first).poll(&mut first_cx).is_pending());
  assert!(Pin::new(&mut second).poll(&mut second_cx).is_pending());
  let initial = starved.registers.lock().unwrap().clone();
  let first_id = initial[0].0;
  let second_id = initial[1].0;
  assert_ne!(first_id, second_id);
  assert_eq!(
    registry.pending_len(),
    2,
    "one stable repoll entry is retained per sleep"
  );

  let responsive = Arc::new(StubHostTimerDriver::new());
  let (registered_tx, registered_rx) = mpsc::sync_channel(1);
  let registration_registry = Arc::clone(&registry);
  let registration_driver = Arc::clone(&responsive);
  let registration = std::thread::spawn(move || {
    let id = registration_registry.register(registration_driver as Arc<dyn TimerDriver>);
    registered_tx.send(id).unwrap();
  });
  // Hang detector only (the regression it pins is a PERMANENT deadlock:
  // `register` re-entering the repoll callback), so the bound is generous
  // rather than a latency assertion a starved runner could trip.
  registered_rx
    .recv_timeout(Duration::from_secs(10))
    .expect("late driver registration or repoll callback re-entry deadlocked");
  registration.join().unwrap();

  assert_eq!(first_wake.wakes.load(Ordering::SeqCst), 1);
  assert_eq!(second_wake.wakes.load(Ordering::SeqCst), 1);
  assert!(first_wake.reentered.load(Ordering::SeqCst));
  assert!(second_wake.reentered.load(Ordering::SeqCst));
  assert!(
    responsive.timers.lock().unwrap().is_empty(),
    "registration requests bounded re-polls instead of invoking driver callbacks inline"
  );

  // Both sleeps must still be PENDING when they re-arm on the late driver;
  // see the deadline-margin note above. Fail with a diagnosis instead of a
  // misleading Pending-assert failure if a pathological stall consumed the
  // whole margin anyway.
  assert!(
    Instant::now() < deadline,
    "test overhead consumed the entire pre-fire deadline margin before the repoll phase; \
     this runner is starved beyond the margin this test budgets for"
  );
  assert!(Pin::new(&mut first).poll(&mut first_cx).is_pending());
  assert!(Pin::new(&mut second).poll(&mut second_cx).is_pending());
  let responsive_ids = responsive
    .timers
    .lock()
    .unwrap()
    .keys()
    .copied()
    .collect::<FxHashSet<_>>();
  assert_eq!(
    responsive_ids,
    FxHashSet::from_iter([first_id, second_id]),
    "every pending sleep must re-arm its existing identity on the new driver"
  );
  assert_eq!(
    starved
      .registers
      .lock()
      .unwrap()
      .iter()
      .filter(|(id, _)| *id == first_id)
      .count(),
    2,
    "the old host receives only the normal waker refresh on the one re-poll"
  );
  assert_eq!(
    starved
      .registers
      .lock()
      .unwrap()
      .iter()
      .filter(|(id, _)| *id == second_id)
      .count(),
    2,
    "the old host receives only the normal waker refresh on the one re-poll"
  );
  assert_eq!(
    registry.pending_len(),
    2,
    "late registration must not duplicate pending state"
  );

  // Event-based fire wait instead of a fixed sleep: the starved host has
  // NO fire path by construction (ManualStubDriver only records), so the
  // second wake per sleep can only come from the late responsive host --
  // "while the original host remains starved" is structural, not a
  // wall-clock race. The bound is purely a hang detector, generous enough
  // for a starved runner to schedule the stub's two fire threads.
  let fire_bound = Instant::now() + Duration::from_secs(30);
  while first_wake.wakes.load(Ordering::SeqCst) < 2 || second_wake.wakes.load(Ordering::SeqCst) < 2
  {
    assert!(
      Instant::now() < fire_bound,
      "the late responsive host must fire both timers while the original host remains starved"
    );
    std::thread::sleep(Duration::from_millis(10));
  }
  assert!(Pin::new(&mut first).poll(&mut first_cx).is_ready());
  assert!(Pin::new(&mut second).poll(&mut second_cx).is_ready());

  let mut cancelled = starved.cancels.lock().unwrap().clone();
  cancelled.sort_unstable();
  let mut expected = vec![first_id, second_id];
  expected.sort_unstable();
  assert_eq!(
    cancelled, expected,
    "completion must cancel both losing starved-host arms"
  );
  assert_eq!(
    registry.pending_len(),
    0,
    "completion retires every repoll entry"
  );
  assert!(!executor.host_timers.has_pending());
}

#[cfg(panic = "unwind")]
#[test]
fn host_sleep_panics_loud_when_every_driver_dies_mid_flight() {
  // With NO live registrant left mid-flight there is nothing to re-arm on:
  // the poll must fail LOUD with the typed diagnostic, never park a wake-less
  // sleep silently.
  let metrics = Arc::new(RuntimeMetrics::default());
  let executor = Arc::new(CurrentThreadExecutor::with_detection(metrics, false, None));
  let backend =
    RuntimeBackend::from_executor(RuntimeExecutor::CurrentThread(Arc::clone(&executor)));

  let a = ManualStubDriver::new();
  let registry = registry_with(Arc::clone(&a) as Arc<dyn TimerDriver>);
  let mut sleep = std::pin::pin!(make_sleep(
    &backend,
    &registry,
    Instant::now() + Duration::from_secs(60)
  ));
  let mut cx = Context::from_waker(Waker::noop());
  assert!(sleep.as_mut().poll(&mut cx).is_pending());

  a.kill();
  let payload = catch_unwind(AssertUnwindSafe(|| {
    let _ = sleep.as_mut().poll(&mut cx);
  }))
  .expect_err("a sleep with every driver dead must panic, not pend silently");
  let message = payload
    .downcast_ref::<String>()
    .cloned()
    .or_else(|| payload.downcast_ref::<&str>().map(|s| (*s).to_string()))
    .expect("panic payload must be a message");
  assert!(
    message.contains("lost every live timer driver mid-sleep"),
    "the diagnostic must name the mid-flight driver loss, got: {message}"
  );
}

#[test]
fn registry_sweep_wakes_sleeps_pending_on_the_swept_driver() {
  // Sweep-eviction invariant: the registry's selection sweep can be the
  // FIRST layer to notice a dead driver, before the owner's env-cleanup hook
  // or any call failure. A retain-only sweep would strand every sleep whose
  // armed waker lives in the swept driver's pending map. The sweep must call
  // `on_swept` outside the registry lock so the driver wakes those sleeps
  // into re-selection.
  let metrics = Arc::new(RuntimeMetrics::default());
  let executor = Arc::new(CurrentThreadExecutor::with_detection(metrics, false, None));
  let backend =
    RuntimeBackend::from_executor(RuntimeExecutor::CurrentThread(Arc::clone(&executor)));

  let a = ManualStubDriver::new();
  let b = ManualStubDriver::new();
  let registry = registry_with(Arc::clone(&a) as Arc<dyn TimerDriver>);
  let mut sleep = std::pin::pin!(make_sleep(
    &backend,
    &registry,
    Instant::now() + Duration::from_secs(60)
  ));

  // Arm on A with an observable waker.
  let flag = Arc::new(WakeFlag::default());
  let waker = Waker::from(Arc::clone(&flag));
  let mut cx = Context::from_waker(&waker);
  assert!(sleep.as_mut().poll(&mut cx).is_pending());
  assert!(!flag.0.load(Ordering::SeqCst));

  // A's host dies; a DIFFERENT selection (any registry touch -- here a
  // liveness query, in production another sleep's poll) sweeps it.
  a.kill();
  registry.register(Arc::clone(&b) as Arc<dyn TimerDriver>);
  let _ = registry.has_live_driver();

  assert!(
    a.swept.load(Ordering::SeqCst),
    "the sweep must notify the swept driver"
  );
  assert!(
    flag.0.load(Ordering::SeqCst),
    "a sleep armed on the swept driver must be woken into re-selection, not stranded"
  );

  // The woken sleep's re-poll lands on the live registrant.
  assert!(sleep.as_mut().poll(&mut cx).is_pending());
  assert_eq!(
    b.registers.lock().unwrap().len(),
    1,
    "the re-poll must re-arm on the live driver"
  );
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn current_thread_sleep_fires_through_stub_host_driver() {
  // CT delegation: a registered host driver's fire must complete a sleep
  // awaited through the CT `block_on` drive loop.
  use std::sync::mpsc;

  let (done_tx, done_rx) = mpsc::channel();
  let runner = std::thread::spawn(move || {
    let metrics = Arc::new(RuntimeMetrics::default());
    let executor = Arc::new(CurrentThreadExecutor::with_detection(metrics, false, None));
    let backend =
      RuntimeBackend::from_executor(RuntimeExecutor::CurrentThread(Arc::clone(&executor)));
    let driver: Arc<dyn TimerDriver> = Arc::new(StubHostTimerDriver::new());

    let started = Instant::now();
    let mut future = std::pin::pin!(async {
      make_sleep(
        &backend,
        &registry_with(driver),
        Instant::now() + Duration::from_millis(60),
      )
      .await;
    });
    executor.block_on(future.as_mut());
    assert!(started.elapsed() >= Duration::from_millis(60));
    assert!(
      !executor.host_timers.has_pending(),
      "a completed sleep must retire its pending-registry entry"
    );
    let _ = done_tx.send(());
  });

  match done_rx.recv_timeout(Duration::from_secs(10)) {
    Ok(()) => runner.join().unwrap(),
    Err(error) => panic!("a CT sleep through the host driver never fired ({error})"),
  }
}

#[test]
fn current_thread_timer_shutdown_retires_pending_repoll_state() {
  let metrics = Arc::new(RuntimeMetrics::default());
  let executor = Arc::new(CurrentThreadExecutor::with_detection(metrics, false, None));
  let backend =
    RuntimeBackend::from_executor(RuntimeExecutor::CurrentThread(Arc::clone(&executor)));
  let drivers = Arc::new(TimerDriverRegistry::default());
  let driver = ManualStubDriver::new();
  drivers.register(Arc::clone(&driver) as Arc<dyn TimerDriver>);
  let mut sleep = make_sleep(&backend, &drivers, Instant::now() + Duration::from_secs(60));
  let mut cx = Context::from_waker(Waker::noop());

  assert!(Pin::new(&mut sleep).poll(&mut cx).is_pending());
  let timer_id = driver.registers.lock().unwrap()[0].0;
  assert_eq!(drivers.pending_len(), 1);

  executor.host_timers.shutdown();
  assert_eq!(
    drivers.pending_len(),
    0,
    "shutdown must retire the registration-repoll index before the Sleep is dropped"
  );
  assert!(Pin::new(&mut sleep).poll(&mut cx).is_ready());
  assert_eq!(driver.cancels.lock().unwrap().as_slice(), &[timer_id]);
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn current_thread_shutdown_drain_fires_active_host_timer_block_on() {
  use std::sync::mpsc;

  let controller = Arc::new(current_thread_controller("host-timer-shutdown"));
  let backend = controller.backend();
  let drivers = Arc::new(TimerDriverRegistry::default());
  let driver = ManualStubDriver::new();
  drivers.register(Arc::clone(&driver) as Arc<dyn TimerDriver>);
  let sleep = make_sleep(
    &backend,
    &drivers,
    Instant::now() + Duration::from_secs(120),
  );
  drop(backend);

  let (polled_tx, polled_rx) = mpsc::channel();
  let block_controller = Arc::clone(&controller);
  let blocker = std::thread::spawn(move || {
    let mut announced = false;
    let mut sleep = std::pin::pin!(sleep);
    let mut future = std::pin::pin!(futures::future::poll_fn(move |cx| {
      let poll = sleep.as_mut().poll(cx);
      if !announced {
        announced = true;
        polled_tx.send(()).unwrap();
      }
      poll
    }));
    block_controller.block_on(future.as_mut());
  });
  polled_rx.recv_timeout(Duration::from_secs(2)).unwrap();

  let (shutdown_tx, shutdown_rx) = mpsc::channel();
  let shutdown_controller = Arc::clone(&controller);
  let shutdown = std::thread::spawn(move || {
    shutdown_tx.send(shutdown_controller.shutdown()).unwrap();
  });
  shutdown_rx
    .recv_timeout(Duration::from_secs(2))
    .expect("shutdown must drain-fire host timers and wake CurrentThread block_on")
    .unwrap();
  shutdown.join().unwrap();
  blocker.join().unwrap();
  assert_eq!(driver.cancels.lock().unwrap().len(), 1);
}

#[cfg(panic = "unwind")]
#[test]
fn current_thread_threadless_park_with_pending_host_timer_is_still_certain_deadlock() {
  // Threadless pending-timer invariant: on a
  // THREADLESS build a pending host timer is NOT a wake-token source -- the
  // host event loop's `setTimeout` relay can only run on the very thread
  // that is about to park, so it can never fire while `block_on` holds it.
  // The certain check must panic with the typed diagnostic anyway (the
  // timer-backed kind, so the message names the shape), never fall through
  // to the park -- on the real wasip1 target that park is an untyped
  // "condvar wait not supported" abort. A native helper thread can fire the
  // timer in this test harness, but that concurrency cannot exist on the
  // threadless target and must not rescue the park.
  use std::sync::mpsc;

  let (done_tx, done_rx) = mpsc::channel();
  let runner = std::thread::spawn(move || {
    let metrics = Arc::new(RuntimeMetrics::default());
    // Native stand-in for the threadless wasm build; the stub driver would
    // play the host loop from a helper thread, but the panic must land at
    // the first park decision, long before its 60ms fire.
    let executor = Arc::new(CurrentThreadExecutor::with_detection(metrics, true, None));
    let backend =
      RuntimeBackend::from_executor(RuntimeExecutor::CurrentThread(Arc::clone(&executor)));
    let driver: Arc<dyn TimerDriver> = Arc::new(StubHostTimerDriver::new());

    let payload = catch_unwind(AssertUnwindSafe(|| {
      let mut future = std::pin::pin!(async {
        make_sleep(
          &backend,
          &registry_with(driver),
          Instant::now() + Duration::from_millis(60),
        )
        .await;
      });
      executor.block_on(future.as_mut());
    }))
    .expect_err("a threadless park must self-detect even while a host timer is pending");
    let diagnostic = payload
      .downcast_ref::<BlockOnDeadlock>()
      .expect("the panic payload must be the typed BlockOnDeadlock diagnostic");
    assert_eq!(
      diagnostic.kind,
      BlockOnDeadlockKind::CurrentThreadCertainTimerBacked
    );
    assert_eq!(
      diagnostic.park_deadline, None,
      "the certain case carries no deadline"
    );
    let message = diagnostic.to_string();
    assert!(
      message.contains("host timer") && message.contains("block_on") && message.contains("JS"),
      "the diagnostic must name the pending host timer and the block_on-awaiting-JS hazard, got: {message}"
    );
    let _ = done_tx.send(());
  });

  match done_rx.recv_timeout(Duration::from_secs(10)) {
    Ok(()) => runner.join().unwrap(),
    Err(error) => panic!(
      "a pending host timer suppressed the threadless certain-deadlock diagnostic -- block_on parked (or completed via a helper-thread fire that cannot exist on the real target) instead of panicking ({error})"
    ),
  }
}

#[cfg(panic = "unwind")]
#[test]
fn current_thread_threadless_certain_check_ignores_unpolled_sleep() {
  // Unpolled-sleep invariant: the registry entry only exists once the host
  // timer is ARMED (first poll runs `driver.register`), never at `Sleep`
  // creation. A created-but-never-polled Sleep has no host callback behind
  // it, and on a parked single thread nothing can ever poll it into
  // arming -- it is provably NOT a future wake source. Counting it would
  // mislabel the certain diagnostic as timer-backed. (The armed twin above
  // pins the polled side: a POLLED pending timer still certain-panics, just
  // with the timer-backed kind.)
  use std::sync::mpsc;

  let (done_tx, done_rx) = mpsc::channel();
  let runner = std::thread::spawn(move || {
    let metrics = Arc::new(RuntimeMetrics::default());
    let executor = Arc::new(CurrentThreadExecutor::with_detection(metrics, true, None));
    let backend =
      RuntimeBackend::from_executor(RuntimeExecutor::CurrentThread(Arc::clone(&executor)));
    let driver: Arc<dyn TimerDriver> = Arc::new(StubHostTimerDriver::new());

    // Created and held across the park decision, but NEVER polled: no host
    // timer armed, no wake source.
    let _unpolled = make_sleep(
      &backend,
      &registry_with(driver),
      Instant::now() + Duration::from_secs(60),
    );

    let payload = catch_unwind(AssertUnwindSafe(|| {
      let mut future = std::pin::pin!(NeverReady);
      executor.block_on(future.as_mut());
    }))
    .expect_err("a threadless park holding only an unpolled Sleep must still self-detect");
    let diagnostic = payload
      .downcast_ref::<BlockOnDeadlock>()
      .expect("the panic payload must be the typed BlockOnDeadlock diagnostic");
    assert_eq!(diagnostic.kind, BlockOnDeadlockKind::CurrentThreadCertain);
    let _ = done_tx.send(());
  });

  match done_rx.recv_timeout(Duration::from_secs(10)) {
    Ok(()) => runner.join().unwrap(),
    Err(error) => panic!(
      "an unpolled Sleep suppressed the threadless certain-deadlock diagnostic -- block_on parked forever instead of panicking (the silent-hang class) ({error})"
    ),
  }
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn current_thread_park_deadline_with_live_host_timer_does_not_panic() {
  // CurrentThread timer/deadline invariant: deadline armed (30ms) shorter than a pending
  // host timer (200ms). Waiting out a LIVE host timer with zero progress is
  // legitimate (the wake is scheduled on the host loop); the deadline
  // verdict must not fire. Once the timer fires, the sleep completes.
  use std::sync::mpsc;

  let (done_tx, done_rx) = mpsc::channel();
  let runner = std::thread::spawn(move || {
    let metrics = Arc::new(RuntimeMetrics::default());
    // Deadline/grace ratio: the armed park deadline doubles as the
    // `has_live_wait` GRACE -- once the host timer is past due by more
    // than one deadline window without firing, the veto stops holding BY
    // DESIGN (that is the frozen-JS-loop signature). With a 30ms window
    // the stub host's freshly spawned fire thread had to get CPU within
    // ~230ms of test start or the verdict fired -- the starved-CI failure.
    // A 2s window keeps the invariant identical (a LIVE host-timer wait
    // with zero progress must not be declared dead) while tolerating
    // multi-second scheduling stalls of the fire thread: the veto holds
    // until deadline+2s, and the expiry checks land on 2s boundaries, so
    // the fire has >4s before a verdict could stick.
    let executor = Arc::new(CurrentThreadExecutor::with_detection(
      metrics,
      false,
      Some(Duration::from_secs(2)),
    ));
    let backend =
      RuntimeBackend::from_executor(RuntimeExecutor::CurrentThread(Arc::clone(&executor)));
    let driver: Arc<dyn TimerDriver> = Arc::new(StubHostTimerDriver::new());

    let started = Instant::now();
    let mut future = std::pin::pin!(async {
      make_sleep(
        &backend,
        &registry_with(driver),
        Instant::now() + Duration::from_millis(200),
      )
      .await;
    });
    executor.block_on(future.as_mut());
    assert!(started.elapsed() >= Duration::from_millis(200));
    let _ = done_tx.send(());
  });

  match done_rx.recv_timeout(Duration::from_secs(30)) {
    Ok(()) => runner.join().unwrap(),
    Err(error) => {
      panic!("a CT park waiting out a live host timer fired the armed deadline or hung ({error})")
    }
  }
}

#[test]
fn host_timer_unrepresentable_grace_remains_live() {
  let registry = HostTimerRegistry::default();
  let fired = Arc::new(AtomicBool::new(false));
  let drivers = Arc::new(TimerDriverRegistry::default());
  let repoll = Arc::new(HostTimerRepoll::default());
  assert!(
    Instant::now().checked_add(Duration::MAX).is_none(),
    "Duration::MAX must exercise the unrepresentable-grace path"
  );
  assert!(
    registry.register(
      1,
      Instant::now(),
      futures::task::noop_waker(),
      &fired,
      &drivers,
      &repoll,
    ),
    "the open registry must accept the timer"
  );

  assert!(
    registry.has_live_wait(Duration::MAX),
    "an unrepresentable grace deadline is effectively unbounded"
  );
  registry.remove(1);
}
