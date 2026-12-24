use super::*;

static CURRENT_THREAD_ARMED_PANIC_PUBLICATION_DISPATCHES: LazyLock<Mutex<Vec<u64>>> =
  LazyLock::new(Mutex::default);
static CURRENT_THREAD_ARMED_PANIC_PUBLICATION_ONCE: AtomicBool = AtomicBool::new(false);

static CURRENT_THREAD_INITIAL_PUBLICATION_RACE_DISPATCHES: LazyLock<Mutex<Vec<u64>>> =
  LazyLock::new(Mutex::default);

static CURRENT_THREAD_LATE_REGISTRATION_TASK_DRIVERS: LazyLock<CurrentThreadTaskDriverRegistry> =
  LazyLock::new(CurrentThreadTaskDriverRegistry::default);
static CURRENT_THREAD_AUTHORITATIVE_PANIC_DISPATCHES: LazyLock<Mutex<Vec<u64>>> =
  LazyLock::new(Mutex::default);
static CURRENT_THREAD_AUTHORITATIVE_PANIC_DISPATCH_CALLS: AtomicUsize = AtomicUsize::new(0);
static CURRENT_THREAD_AUTHORITATIVE_PANIC_TASK_DRIVERS: LazyLock<CurrentThreadTaskDriverRegistry> =
  LazyLock::new(CurrentThreadTaskDriverRegistry::default);
static CURRENT_THREAD_FIRST_HOSTILE_PANIC_DROPS: AtomicUsize = AtomicUsize::new(0);
static CURRENT_THREAD_LATER_HOSTILE_PANIC_DROPS: AtomicUsize = AtomicUsize::new(0);
static CURRENT_THREAD_NESTED_UNWIND_DISPATCHES: LazyLock<Mutex<Vec<u64>>> =
  LazyLock::new(Mutex::default);
static CURRENT_THREAD_NESTED_UNWIND_TASK_DRIVERS: LazyLock<CurrentThreadTaskDriverRegistry> =
  LazyLock::new(CurrentThreadTaskDriverRegistry::default);
static CURRENT_THREAD_PANICKING_PUBLICATION_DISPATCHES: LazyLock<Mutex<Vec<u64>>> =
  LazyLock::new(Mutex::default);
static CURRENT_THREAD_PANICKING_PUBLICATION_ONCE: AtomicBool = AtomicBool::new(false);
static CURRENT_THREAD_REPUBLISH_REARM_DISPATCHES: LazyLock<Mutex<Vec<u64>>> =
  LazyLock::new(Mutex::default);
static CURRENT_THREAD_REPLACEMENT_FAILED_REPUBLISH_DISPATCHES: LazyLock<Mutex<Vec<u64>>> =
  LazyLock::new(Mutex::default);
static CURRENT_THREAD_REPLACEMENT_FAILED_REPUBLISH_TASK_DRIVERS: LazyLock<
  CurrentThreadTaskDriverRegistry,
> = LazyLock::new(CurrentThreadTaskDriverRegistry::default);
static CURRENT_THREAD_REPLACEMENT_PUBLICATION_RACE_DISPATCHES: LazyLock<Mutex<Vec<u64>>> =
  LazyLock::new(Mutex::default);
static CURRENT_THREAD_SHUTDOWN_REPUBLISH_HOST_DISPATCHES: AtomicUsize = AtomicUsize::new(0);
static CURRENT_THREAD_STALE_FAILURE_TASK_DRIVERS: LazyLock<CurrentThreadTaskDriverRegistry> =
  LazyLock::new(CurrentThreadTaskDriverRegistry::default);

fn dispatch_late_registration_current_thread_tasks(
  dispatch: u64,
) -> CurrentThreadHostDispatchResult {
  CURRENT_THREAD_LATE_REGISTRATION_TASK_DRIVERS.dispatch(dispatch)
}

fn dispatch_nested_unwind_current_thread_tasks(dispatch: u64) -> CurrentThreadHostDispatchResult {
  CURRENT_THREAD_NESTED_UNWIND_DISPATCHES
    .lock()
    .unwrap()
    .push(dispatch);
  CURRENT_THREAD_NESTED_UNWIND_TASK_DRIVERS.dispatch(dispatch)
}

fn dispatch_authoritative_panic_current_thread_tasks(
  dispatch: u64,
) -> CurrentThreadHostDispatchResult {
  CURRENT_THREAD_AUTHORITATIVE_PANIC_DISPATCHES
    .lock()
    .unwrap()
    .push(dispatch);
  match CURRENT_THREAD_AUTHORITATIVE_PANIC_DISPATCH_CALLS.fetch_add(1, Ordering::SeqCst) {
    0 => std::panic::panic_any(FirstHostileCurrentThreadPanic),
    2 => std::panic::panic_any(LaterHostileCurrentThreadPanic),
    _ => CURRENT_THREAD_AUTHORITATIVE_PANIC_TASK_DRIVERS.dispatch(dispatch),
  }
}

fn dispatch_stale_failure_current_thread_tasks(dispatch: u64) -> CurrentThreadHostDispatchResult {
  CURRENT_THREAD_STALE_FAILURE_TASK_DRIVERS.dispatch(dispatch)
}

fn panic_once_current_thread_host_dispatch(dispatch: u64) -> CurrentThreadHostDispatchResult {
  CURRENT_THREAD_PANICKING_PUBLICATION_DISPATCHES
    .lock()
    .unwrap()
    .push(dispatch);
  assert!(
    !CURRENT_THREAD_PANICKING_PUBLICATION_ONCE.swap(false, Ordering::SeqCst),
    "injected CurrentThread host dispatch panic"
  );
  CurrentThreadHostDispatchResult::Accepted
}

fn panic_once_current_thread_armed_republish_host_dispatch(
  dispatch: u64,
) -> CurrentThreadHostDispatchResult {
  CURRENT_THREAD_ARMED_PANIC_PUBLICATION_DISPATCHES
    .lock()
    .unwrap()
    .push(dispatch);
  assert!(
    !CURRENT_THREAD_ARMED_PANIC_PUBLICATION_ONCE.swap(false, Ordering::SeqCst),
    "injected armed CurrentThread host dispatch panic"
  );
  CurrentThreadHostDispatchResult::Accepted
}

fn record_current_thread_republish_rearm_dispatch(
  dispatch: u64,
) -> CurrentThreadHostDispatchResult {
  CURRENT_THREAD_REPUBLISH_REARM_DISPATCHES
    .lock()
    .unwrap()
    .push(dispatch);
  CurrentThreadHostDispatchResult::Accepted
}

fn reject_initial_current_thread_publication_once(
  dispatch: u64,
) -> CurrentThreadHostDispatchResult {
  let mut dispatches = CURRENT_THREAD_INITIAL_PUBLICATION_RACE_DISPATCHES
    .lock()
    .unwrap();
  dispatches.push(dispatch);
  if dispatches.len() == 1 {
    CurrentThreadHostDispatchResult::Unavailable
  } else {
    CurrentThreadHostDispatchResult::Accepted
  }
}

fn reject_current_thread_replacement_publication_once(
  dispatch: u64,
) -> CurrentThreadHostDispatchResult {
  let mut dispatches = CURRENT_THREAD_REPLACEMENT_PUBLICATION_RACE_DISPATCHES
    .lock()
    .unwrap();
  dispatches.push(dispatch);
  if dispatches.len() == 2 {
    CurrentThreadHostDispatchResult::Unavailable
  } else {
    CurrentThreadHostDispatchResult::Accepted
  }
}

fn fail_current_thread_replacement_publication_once(
  dispatch: u64,
) -> CurrentThreadHostDispatchResult {
  CURRENT_THREAD_REPLACEMENT_FAILED_REPUBLISH_DISPATCHES
    .lock()
    .unwrap()
    .push(dispatch);
  CURRENT_THREAD_REPLACEMENT_FAILED_REPUBLISH_TASK_DRIVERS.dispatch(dispatch)
}

fn count_current_thread_shutdown_republish_host_dispatch(
  _dispatch: u64,
) -> CurrentThreadHostDispatchResult {
  CURRENT_THREAD_SHUTDOWN_REPUBLISH_HOST_DISPATCHES.fetch_add(1, Ordering::SeqCst);
  CurrentThreadHostDispatchResult::Accepted
}

struct FailDuringAuthoritativePanicPublication;
struct FailDuringLateRegistrationPublication;
struct FailDuringNestedUnwindPublication;
struct FailDuringReplacementRepublishPublication;
struct FirstHostileCurrentThreadPanic;
struct LaterHostileCurrentThreadPanic;

impl Drop for FirstHostileCurrentThreadPanic {
  fn drop(&mut self) {
    CURRENT_THREAD_FIRST_HOSTILE_PANIC_DROPS.fetch_add(1, Ordering::SeqCst);
    panic!("the first retained CurrentThread panic payload was dropped");
  }
}

impl Drop for LaterHostileCurrentThreadPanic {
  fn drop(&mut self) {
    CURRENT_THREAD_LATER_HOSTILE_PANIC_DROPS.fetch_add(1, Ordering::SeqCst);
    panic!("a later CurrentThread panic payload escaped containment");
  }
}

impl CurrentThreadTaskDriver for FailDuringAuthoritativePanicPublication {
  fn dispatch(&self, delivery: CurrentThreadTaskDelivery) -> bool {
    let completion =
      CURRENT_THREAD_AUTHORITATIVE_PANIC_TASK_DRIVERS.finish_delivery(delivery, true);
    assert!(
      completion.failed_dispatches.is_empty(),
      "the failed delivery must remain provisional until its publication retires"
    );
    true
  }
}

impl CurrentThreadTaskDriver for FailDuringLateRegistrationPublication {
  fn dispatch(&self, delivery: CurrentThreadTaskDelivery) -> bool {
    let completion = CURRENT_THREAD_LATE_REGISTRATION_TASK_DRIVERS.finish_delivery(delivery, true);
    assert!(
      completion.failed_dispatches.is_empty(),
      "the failed delivery must remain provisional until its publication retires"
    );
    true
  }
}

impl CurrentThreadTaskDriver for FailDuringNestedUnwindPublication {
  fn dispatch(&self, delivery: CurrentThreadTaskDelivery) -> bool {
    let completion = CURRENT_THREAD_NESTED_UNWIND_TASK_DRIVERS.finish_delivery(delivery, true);
    assert!(
      completion.failed_dispatches.is_empty(),
      "the failed delivery must remain provisional until its publication retires"
    );
    true
  }
}

impl CurrentThreadTaskDriver for FailDuringReplacementRepublishPublication {
  fn dispatch(&self, delivery: CurrentThreadTaskDelivery) -> bool {
    let completion =
      CURRENT_THREAD_REPLACEMENT_FAILED_REPUBLISH_TASK_DRIVERS.finish_delivery(delivery, true);
    assert!(
      completion.failed_dispatches.is_empty(),
      "the failed delivery must remain provisional until its publication retires"
    );
    true
  }
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn current_thread_shutdown_waits_for_continuation_dispatch_publication() {
  use std::sync::mpsc;

  struct SelfWakingFuture {
    remaining: usize,
  }

  impl Future for SelfWakingFuture {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
      if self.remaining == 0 {
        return Poll::Ready(());
      }
      self.remaining -= 1;
      cx.waker().wake_by_ref();
      Poll::Pending
    }
  }

  let controller = Arc::new(current_thread_controller("host-continuation-shutdown"));
  let old_generation = controller.backend().generation();
  controller
    .try_spawn_detached(SelfWakingFuture {
      remaining: CurrentThreadExecutor::HOST_TURN_RUNNABLE_BUDGET + 1,
    })
    .unwrap_or_else(|_| panic!("the CurrentThread runtime must accept the self-waking task"));
  let dispatch = controller_current_thread_dispatch(&controller);

  let (dispatch_entered_tx, dispatch_entered_rx) = mpsc::channel();
  let (release_dispatch_tx, release_dispatch_rx) = mpsc::channel();
  let driver_controller = Arc::clone(&controller);
  let driver = std::thread::spawn(move || {
    CURRENT_THREAD_DISPATCH_CALL_TEST_HOOK.with(|slot| {
      *slot.borrow_mut() = Some(Box::new(move || {
        dispatch_entered_tx.send(()).unwrap();
        release_dispatch_rx.recv().unwrap();
      }));
    });
    driver_controller.drive_current_thread_dispatch(dispatch, false);
  });
  dispatch_entered_rx
    .recv_timeout(Duration::from_secs(2))
    .expect("the bounded host turn must begin publishing its continuation");

  let (shutdown_tx, shutdown_rx) = mpsc::channel();
  let shutdown_controller = Arc::clone(&controller);
  let shutdown = std::thread::spawn(move || {
    shutdown_tx.send(shutdown_controller.shutdown()).unwrap();
  });
  wait_until("CurrentThread shutdown to leave Running", || {
    let state = controller
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    !matches!(
      &state.lifecycle,
      RuntimeLifecycle::Running(backend) if backend.generation() == old_generation
    )
  });

  let (restart_tx, restart_rx) = mpsc::channel();
  let restart_controller = Arc::clone(&controller);
  let restart = std::thread::spawn(move || {
    let result = restart_controller
      .start()
      .map(|()| restart_controller.backend().generation());
    restart_tx.send(result).unwrap();
  });

  let early_shutdown = shutdown_rx.recv_timeout(Duration::from_millis(200)).ok();
  let early_restart = restart_rx.recv_timeout(Duration::from_millis(200)).ok();
  let shutdown_overlapped = early_shutdown.is_some();
  let restart_overlapped = early_restart.is_some();
  release_dispatch_tx.send(()).unwrap();
  driver.join().unwrap();

  let shutdown_result = early_shutdown.unwrap_or_else(|| {
    shutdown_rx
      .recv_timeout(Duration::from_secs(2))
      .expect("shutdown must finish after continuation publication retires")
  });
  shutdown_result.unwrap();
  let new_generation = early_restart.unwrap_or_else(|| {
    restart_rx
      .recv_timeout(Duration::from_secs(2))
      .expect("restart must follow continuation publication and shutdown")
  });
  let new_generation = new_generation.unwrap();
  shutdown.join().unwrap();
  restart.join().unwrap();

  assert!(
    !shutdown_overlapped,
    "shutdown must not publish Stopped while an old-generation continuation dispatch is executing"
  );
  assert!(
    !restart_overlapped,
    "restart must not overlap an old-generation continuation dispatch"
  );
  assert_ne!(new_generation, old_generation);
  controller.shutdown().unwrap();
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn current_thread_shutdown_waits_for_initial_dispatch_publication() {
  use std::sync::mpsc;

  let controller = Arc::new(current_thread_controller("host-initial-dispatch-shutdown"));
  let old_generation = controller.backend().generation();
  let (reentrant_shutdown_tx, reentrant_shutdown_rx) = mpsc::channel();
  let (dispatch_entered_tx, dispatch_entered_rx) = mpsc::channel();
  let (release_dispatch_tx, release_dispatch_rx) = mpsc::channel();
  let submit_controller = Arc::clone(&controller);
  let reentrant_controller = Arc::clone(&controller);
  let submitter = std::thread::spawn(move || {
    CURRENT_THREAD_DISPATCH_CALL_TEST_HOOK.with(|slot| {
      *slot.borrow_mut() = Some(Box::new(move || {
        reentrant_shutdown_tx
          .send(reentrant_controller.shutdown())
          .unwrap();
        dispatch_entered_tx.send(()).unwrap();
        release_dispatch_rx.recv().unwrap();
      }));
    });
    submit_controller
      .try_spawn_detached(std::future::pending::<()>())
      .unwrap_or_else(|_| panic!("the CurrentThread runtime must accept the pending task"));
  });

  let reentrant_shutdown = reentrant_shutdown_rx
    .recv_timeout(Duration::from_secs(2))
    .expect("dispatch publication must not self-deadlock on reentrant shutdown");
  dispatch_entered_rx
    .recv_timeout(Duration::from_secs(2))
    .expect("the initial host dispatch publication must reach the injected pause");

  let (shutdown_tx, shutdown_rx) = mpsc::channel();
  let shutdown_controller = Arc::clone(&controller);
  let shutdown = std::thread::spawn(move || {
    shutdown_tx.send(shutdown_controller.shutdown()).unwrap();
  });
  wait_until("CurrentThread shutdown to leave Running", || {
    let state = controller
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    !matches!(
      &state.lifecycle,
      RuntimeLifecycle::Running(backend) if backend.generation() == old_generation
    )
  });

  let (restart_tx, restart_rx) = mpsc::channel();
  let restart_controller = Arc::clone(&controller);
  let restart = std::thread::spawn(move || {
    let result = restart_controller
      .start()
      .map(|()| restart_controller.backend().generation());
    restart_tx.send(result).unwrap();
  });

  let early_shutdown = shutdown_rx.recv_timeout(Duration::from_millis(200)).ok();
  let early_restart = restart_rx.recv_timeout(Duration::from_millis(200)).ok();
  let shutdown_overlapped = early_shutdown.is_some();
  let restart_overlapped = early_restart.is_some();
  release_dispatch_tx.send(()).unwrap();
  submitter.join().unwrap();

  let shutdown_result = early_shutdown.unwrap_or_else(|| {
    shutdown_rx
      .recv_timeout(Duration::from_secs(2))
      .expect("shutdown must finish after initial dispatch publication retires")
  });
  shutdown_result.unwrap();
  let new_generation = early_restart.unwrap_or_else(|| {
    restart_rx
      .recv_timeout(Duration::from_secs(2))
      .expect("restart must follow initial dispatch publication and shutdown")
  });
  let new_generation = new_generation.unwrap();
  shutdown.join().unwrap();
  restart.join().unwrap();

  let reentrant_error =
    reentrant_shutdown.expect_err("dispatch publication must be generation-scoped scheduler work");
  assert!(
    reentrant_error
      .to_string()
      .contains("work running on that runtime")
  );
  assert!(
    !shutdown_overlapped,
    "shutdown must not publish Stopped while an old-generation host dispatch call is executing"
  );
  assert!(
    !restart_overlapped,
    "restart must not overlap an old-generation host dispatch call"
  );
  assert_ne!(new_generation, old_generation);
  controller.shutdown().unwrap();
}

#[cfg(panic = "unwind")]
#[test]
fn current_thread_dispatch_publication_unwind_releases_owner_and_can_republish() {
  CURRENT_THREAD_PANICKING_PUBLICATION_DISPATCHES
    .lock()
    .unwrap()
    .clear();
  CURRENT_THREAD_PANICKING_PUBLICATION_ONCE.store(true, Ordering::SeqCst);
  let metrics = Arc::new(RuntimeMetrics::default());
  let executor = Arc::new(CurrentThreadExecutor::with_task_dispatch(
    Arc::clone(&metrics),
    panic_once_current_thread_host_dispatch,
  ));
  let scheduler = Arc::clone(&executor);
  let (runnable, task) = async_task::spawn(async { 17usize }, move |runnable| {
    scheduler.schedule(runnable)
  });

  let publication = catch_unwind(AssertUnwindSafe(|| executor.schedule(runnable)));
  assert!(
    publication.is_err(),
    "the injected host dispatch panic must unwind"
  );
  let dispatch = executor.dispatch_pending.load(Ordering::Acquire);
  {
    let scheduler = executor
      .scheduler_idle_lock
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    assert_eq!(scheduler.active_dispatch_calls, 0);
    assert!(scheduler.dispatch_publications.is_empty());
  }

  executor.request_drain_if_queued();

  assert_ne!(dispatch, 0);
  assert_eq!(
    *CURRENT_THREAD_PANICKING_PUBLICATION_DISPATCHES
      .lock()
      .unwrap(),
    vec![dispatch, dispatch],
    "a later host registration must retry the same pending capability"
  );
  {
    let scheduler = executor
      .scheduler_idle_lock
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    assert_eq!(scheduler.active_dispatch_calls, 0);
    assert!(scheduler.dispatch_publications.is_empty());
  }
  executor.drive_host_turn_for_dispatch(dispatch);
  assert_eq!(futures::executor::block_on(task.fallible()), Some(17));
  assert_eq!(metrics.queued_runnables.load(Ordering::Relaxed), 0);
}

#[cfg(all(napi_runtime_os_threads, panic = "unwind"))]
#[test]
fn current_thread_publication_unwind_services_armed_republish_before_resuming_panic() {
  use std::sync::mpsc;

  CURRENT_THREAD_ARMED_PANIC_PUBLICATION_DISPATCHES
    .lock()
    .unwrap()
    .clear();
  CURRENT_THREAD_ARMED_PANIC_PUBLICATION_ONCE.store(true, Ordering::SeqCst);
  let metrics = Arc::new(RuntimeMetrics::default());
  let executor = Arc::new(CurrentThreadExecutor::with_task_dispatch(
    Arc::clone(&metrics),
    panic_once_current_thread_armed_republish_host_dispatch,
  ));
  let scheduler = Arc::clone(&executor);
  let (runnable, task) = async_task::spawn(async { 23usize }, move |runnable| {
    scheduler.schedule(runnable)
  });

  let (called_tx, called_rx) = mpsc::channel();
  let (release_tx, release_rx) = mpsc::channel();
  let publishing_executor = Arc::clone(&executor);
  let publication = std::thread::spawn(move || {
    CURRENT_THREAD_DISPATCH_CALL_TEST_HOOK.with(|slot| {
      *slot.borrow_mut() = Some(Box::new(move || {
        called_tx.send(()).unwrap();
        release_rx.recv().unwrap();
      }));
    });
    catch_unwind(AssertUnwindSafe(|| publishing_executor.schedule(runnable)))
  });
  called_rx
    .recv_timeout(Duration::from_secs(2))
    .expect("the first publication must pause before calling the host dispatcher");

  let dispatch = executor.dispatch_pending.load(Ordering::Acquire);
  executor.request_drain_if_queued();
  let publication_state = {
    let scheduler = executor
      .scheduler_idle_lock
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    (
      scheduler.active_dispatch_calls,
      scheduler.dispatch_publications.len(),
      scheduler.dispatch_publications[0].dispatch,
      scheduler.dispatch_publications[0].republish_requested,
    )
  };
  release_tx.send(()).unwrap();

  let publication = publication.join().unwrap();
  assert!(
    publication.is_err(),
    "the original host-dispatch panic must resume"
  );
  assert_ne!(dispatch, 0);
  assert_eq!(publication_state, (1, 1, dispatch, true));
  assert_eq!(
    *CURRENT_THREAD_ARMED_PANIC_PUBLICATION_DISPATCHES
      .lock()
      .unwrap(),
    vec![dispatch, dispatch],
    "the armed request must retry automatically before the original panic resumes"
  );
  {
    let scheduler = executor
      .scheduler_idle_lock
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    assert_eq!(scheduler.active_dispatch_calls, 0);
    assert!(scheduler.dispatch_publications.is_empty());
  }
  assert_eq!(executor.dispatch_pending.load(Ordering::Acquire), dispatch);
  assert_eq!(metrics.queued_runnables.load(Ordering::Relaxed), 1);

  executor.drive_host_turn_for_dispatch(dispatch);
  assert_eq!(futures::executor::block_on(task.fallible()), Some(23));
  assert_eq!(metrics.queued_runnables.load(Ordering::Relaxed), 0);
}

#[cfg(all(napi_runtime_os_threads, panic = "unwind"))]
#[test]
fn current_thread_first_panic_survives_failed_republish_and_nested_recovery_panic() {
  use std::sync::mpsc;

  CURRENT_THREAD_AUTHORITATIVE_PANIC_DISPATCHES
    .lock()
    .unwrap()
    .clear();
  CURRENT_THREAD_AUTHORITATIVE_PANIC_DISPATCH_CALLS.store(0, Ordering::SeqCst);
  CURRENT_THREAD_FIRST_HOSTILE_PANIC_DROPS.store(0, Ordering::SeqCst);
  CURRENT_THREAD_LATER_HOSTILE_PANIC_DROPS.store(0, Ordering::SeqCst);
  {
    let state = CURRENT_THREAD_AUTHORITATIVE_PANIC_TASK_DRIVERS
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    assert!(state.entries.is_empty());
    assert!(state.dispatches.is_empty());
  }
  let failed_registration = CURRENT_THREAD_AUTHORITATIVE_PANIC_TASK_DRIVERS
    .register(Arc::new(FailDuringAuthoritativePanicPublication));
  let metrics = Arc::new(RuntimeMetrics::default());
  let executor = Arc::new(CurrentThreadExecutor::with_task_dispatch_registry(
    Arc::clone(&metrics),
    dispatch_authoritative_panic_current_thread_tasks,
    &CURRENT_THREAD_AUTHORITATIVE_PANIC_TASK_DRIVERS,
  ));
  let scheduler = Arc::clone(&executor);
  let (runnable, task) = async_task::spawn(async { 41usize }, move |runnable| {
    scheduler.schedule(runnable)
  });

  let (called_tx, called_rx) = mpsc::channel();
  let (release_tx, release_rx) = mpsc::channel();
  let publishing_executor = Arc::clone(&executor);
  let publication = std::thread::spawn(move || {
    CURRENT_THREAD_DISPATCH_CALL_TEST_HOOK.with(|slot| {
      *slot.borrow_mut() = Some(Box::new(move || {
        called_tx.send(()).unwrap();
        release_rx.recv().unwrap();
      }));
    });
    catch_unwind(AssertUnwindSafe(|| publishing_executor.schedule(runnable)))
  });
  called_rx
    .recv_timeout(Duration::from_secs(2))
    .expect("the first publication must pause before raising its panic");

  let failed_dispatch = executor.dispatch_pending.load(Ordering::Acquire);
  executor.request_drain_if_queued();
  release_tx.send(()).unwrap();

  let payload = publication
    .join()
    .unwrap()
    .expect_err("the first host-dispatch panic must resume");
  assert!(
    payload.is::<FirstHostileCurrentThreadPanic>(),
    "the first panic must remain authoritative over nested recovery"
  );
  assert_eq!(
    CURRENT_THREAD_LATER_HOSTILE_PANIC_DROPS.load(Ordering::SeqCst),
    1,
    "the later hostile payload must be discarded under containment"
  );
  assert_eq!(
    CURRENT_THREAD_FIRST_HOSTILE_PANIC_DROPS.load(Ordering::SeqCst),
    0,
    "the authoritative payload must remain owned by the resumed unwind"
  );
  discard_panic_payload(payload);
  assert_eq!(
    CURRENT_THREAD_FIRST_HOSTILE_PANIC_DROPS.load(Ordering::SeqCst),
    1
  );

  let dispatches = CURRENT_THREAD_AUTHORITATIVE_PANIC_DISPATCHES
    .lock()
    .unwrap()
    .clone();
  assert_eq!(dispatches.len(), 3);
  let replacement_dispatch = dispatches[2];
  assert_eq!(dispatches[0], failed_dispatch);
  assert_eq!(dispatches[1], failed_dispatch);
  assert_ne!(replacement_dispatch, failed_dispatch);
  assert_eq!(
    executor.dispatch_pending.load(Ordering::Acquire),
    replacement_dispatch
  );
  assert_eq!(
    executor.recovery_dispatch.load(Ordering::Acquire),
    replacement_dispatch
  );
  {
    let state = CURRENT_THREAD_AUTHORITATIVE_PANIC_TASK_DRIVERS
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    assert!(
      !state.dispatches.contains_key(&failed_dispatch),
      "nested recovery unwind must retire the exact failed epoch"
    );
    assert!(!state.dispatches.contains_key(&replacement_dispatch));
  }

  CURRENT_THREAD_AUTHORITATIVE_PANIC_TASK_DRIVERS.unregister(failed_registration);
  let healthy = Arc::new(ManualCurrentThreadTaskDriver::default());
  let healthy_registration = CURRENT_THREAD_AUTHORITATIVE_PANIC_TASK_DRIVERS
    .register(Arc::clone(&healthy) as Arc<dyn CurrentThreadTaskDriver>);
  executor.request_drain_if_queued();

  assert_eq!(
    *CURRENT_THREAD_AUTHORITATIVE_PANIC_DISPATCHES
      .lock()
      .unwrap(),
    vec![
      failed_dispatch,
      failed_dispatch,
      replacement_dispatch,
      replacement_dispatch
    ],
    "retry must retain the replacement reserved before the nested panic"
  );
  let delivery = healthy.deliveries()[0];
  assert_eq!(
    CURRENT_THREAD_AUTHORITATIVE_PANIC_TASK_DRIVERS.claim_delivery(delivery.capability()),
    Some(replacement_dispatch)
  );
  let mut host_turn = executor
    .try_admit_host_turn(replacement_dispatch)
    .expect("the retried replacement delivery must be admitted");
  CURRENT_THREAD_AUTHORITATIVE_PANIC_TASK_DRIVERS.mark_serviced(replacement_dispatch);
  host_turn.drive();
  assert!(
    CURRENT_THREAD_AUTHORITATIVE_PANIC_TASK_DRIVERS
      .finish_delivery(delivery, false)
      .failed_dispatches
      .is_empty()
  );
  assert_eq!(futures::executor::block_on(task.fallible()), Some(41));
  assert_eq!(metrics.queued_runnables.load(Ordering::Relaxed), 0);

  CURRENT_THREAD_AUTHORITATIVE_PANIC_TASK_DRIVERS.unregister(healthy_registration);
  let state = CURRENT_THREAD_AUTHORITATIVE_PANIC_TASK_DRIVERS
    .state
    .lock()
    .unwrap_or_else(std::sync::PoisonError::into_inner);
  assert!(state.entries.is_empty());
  assert!(state.dispatches.is_empty());
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn current_thread_shutdown_suppresses_queued_republish() {
  use std::sync::mpsc;

  CURRENT_THREAD_SHUTDOWN_REPUBLISH_HOST_DISPATCHES.store(0, Ordering::SeqCst);
  let metrics = Arc::new(RuntimeMetrics::default());
  let executor = Arc::new(CurrentThreadExecutor::with_task_dispatch(
    Arc::clone(&metrics),
    count_current_thread_shutdown_republish_host_dispatch,
  ));
  let scheduler = Arc::clone(&executor);
  let (runnable, task) = async_task::spawn(std::future::pending::<()>(), move |runnable| {
    scheduler.schedule(runnable)
  });

  let (returned_tx, returned_rx) = mpsc::channel();
  let (release_tx, release_rx) = mpsc::channel();
  let publishing_executor = Arc::clone(&executor);
  let publication = std::thread::spawn(move || {
    CURRENT_THREAD_DISPATCH_RETURNED_TEST_HOOK.with(|slot| {
      *slot.borrow_mut() = Some(Box::new(move || {
        returned_tx.send(()).unwrap();
        release_rx.recv().unwrap();
      }));
    });
    publishing_executor.schedule(runnable);
  });
  returned_rx
    .recv_timeout(Duration::from_secs(2))
    .expect("the initial publication must reach its completion barrier");

  let dispatch = executor.dispatch_pending.load(Ordering::Acquire);
  executor.request_drain_if_queued();
  let publication_state = {
    let scheduler = executor
      .scheduler_idle_lock
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    (
      scheduler.active_dispatch_calls,
      scheduler.dispatch_publications.len(),
      scheduler.dispatch_publications[0].dispatch,
      scheduler.dispatch_publications[0].republish_requested,
    )
  };
  executor.begin_shutdown();
  release_tx.send(()).unwrap();
  publication.join().unwrap();
  executor.wait_until_scheduler_idle();

  assert_ne!(dispatch, 0);
  assert_eq!(publication_state, (1, 1, dispatch, true));
  assert_eq!(
    CURRENT_THREAD_SHUTDOWN_REPUBLISH_HOST_DISPATCHES.load(Ordering::SeqCst),
    1
  );
  {
    let scheduler = executor
      .scheduler_idle_lock
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    assert_eq!(scheduler.active_dispatch_calls, 0);
    assert!(scheduler.dispatch_publications.is_empty());
  }
  assert_eq!(executor.dispatch_pending.load(Ordering::Acquire), 0);
  assert_eq!(executor.recovery_dispatch.load(Ordering::Acquire), 0);
  assert_eq!(metrics.queued_runnables.load(Ordering::Relaxed), 0);
  assert_eq!(futures::executor::block_on(task.fallible()), None);
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn current_thread_republish_bit_rearms_across_successive_broadcasts() {
  use std::sync::mpsc;

  CURRENT_THREAD_REPUBLISH_REARM_DISPATCHES
    .lock()
    .unwrap()
    .clear();
  let metrics = Arc::new(RuntimeMetrics::default());
  let executor = Arc::new(CurrentThreadExecutor::with_task_dispatch(
    Arc::clone(&metrics),
    record_current_thread_republish_rearm_dispatch,
  ));
  let scheduler = Arc::clone(&executor);
  let (runnable, task) = async_task::spawn(async { 19usize }, move |runnable| {
    scheduler.schedule(runnable)
  });

  let (first_returned_tx, first_returned_rx) = mpsc::channel();
  let (release_first_tx, release_first_rx) = mpsc::channel();
  let (second_returned_tx, second_returned_rx) = mpsc::channel();
  let (release_second_tx, release_second_rx) = mpsc::channel();
  let publishing_executor = Arc::clone(&executor);
  let publication = std::thread::spawn(move || {
    CURRENT_THREAD_DISPATCH_RETURNED_TEST_HOOK.with(|slot| {
      *slot.borrow_mut() = Some(Box::new(move || {
        first_returned_tx.send(()).unwrap();
        release_first_rx.recv().unwrap();
        CURRENT_THREAD_DISPATCH_RETURNED_TEST_HOOK.with(|slot| {
          *slot.borrow_mut() = Some(Box::new(move || {
            second_returned_tx.send(()).unwrap();
            release_second_rx.recv().unwrap();
          }));
        });
      }));
    });
    publishing_executor.schedule(runnable);
  });
  first_returned_rx
    .recv_timeout(Duration::from_secs(2))
    .expect("the first publication must reach its completion barrier");

  let dispatch = executor.dispatch_pending.load(Ordering::Acquire);
  executor.request_drain_if_queued();
  executor.request_drain_if_queued();
  let first_publication_state = {
    let scheduler = executor
      .scheduler_idle_lock
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    (
      scheduler.active_dispatch_calls,
      scheduler.dispatch_publications.len(),
      scheduler.dispatch_publications[0].dispatch,
      scheduler.dispatch_publications[0].republish_requested,
    )
  };
  release_first_tx.send(()).unwrap();
  second_returned_rx
    .recv_timeout(Duration::from_secs(2))
    .expect("the second publication must reach its completion barrier");

  executor.request_drain_if_queued();
  executor.request_drain_if_queued();
  let second_publication_state = {
    let scheduler = executor
      .scheduler_idle_lock
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    (
      scheduler.active_dispatch_calls,
      scheduler.dispatch_publications.len(),
      scheduler.dispatch_publications[0].dispatch,
      scheduler.dispatch_publications[0].republish_requested,
    )
  };
  release_second_tx.send(()).unwrap();
  publication.join().unwrap();

  assert_ne!(dispatch, 0);
  assert_eq!(first_publication_state, (1, 1, dispatch, true));
  assert_eq!(second_publication_state, (1, 1, dispatch, true));
  assert_eq!(
    *CURRENT_THREAD_REPUBLISH_REARM_DISPATCHES.lock().unwrap(),
    vec![dispatch, dispatch, dispatch],
    "each newly armed republish bit must add one broadcast while duplicate requests coalesce"
  );
  {
    let scheduler = executor
      .scheduler_idle_lock
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    assert_eq!(scheduler.active_dispatch_calls, 0);
    assert!(scheduler.dispatch_publications.is_empty());
  }
  executor.drive_host_turn_for_dispatch(dispatch);
  assert_eq!(futures::executor::block_on(task.fallible()), Some(19));
  assert_eq!(metrics.queued_runnables.load(Ordering::Relaxed), 0);
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn current_thread_initial_unavailable_cannot_retire_later_accepted_publication() {
  use std::sync::mpsc;

  CURRENT_THREAD_INITIAL_PUBLICATION_RACE_DISPATCHES
    .lock()
    .unwrap()
    .clear();
  let metrics = Arc::new(RuntimeMetrics::default());
  let executor = Arc::new(CurrentThreadExecutor::with_task_dispatch(
    Arc::clone(&metrics),
    reject_initial_current_thread_publication_once,
  ));
  let scheduler = Arc::clone(&executor);
  let (runnable, task) = async_task::spawn(async { 11usize }, move |runnable| {
    scheduler.schedule(runnable)
  });

  let (returned_tx, returned_rx) = mpsc::channel();
  let (release_tx, release_rx) = mpsc::channel();
  let publishing_executor = Arc::clone(&executor);
  let publication = std::thread::spawn(move || {
    CURRENT_THREAD_DISPATCH_RETURNED_TEST_HOOK.with(|slot| {
      *slot.borrow_mut() = Some(Box::new(move || {
        returned_tx.send(()).unwrap();
        release_rx.recv().unwrap();
      }));
    });
    publishing_executor.schedule(runnable);
  });
  returned_rx
    .recv_timeout(Duration::from_secs(2))
    .expect("the unavailable initial publication must reach its completion barrier");

  let dispatch = executor.dispatch_pending.load(Ordering::Acquire);
  executor.request_drain_if_queued();
  let attempts_while_unavailable_is_paused = CURRENT_THREAD_INITIAL_PUBLICATION_RACE_DISPATCHES
    .lock()
    .unwrap()
    .len();

  release_tx.send(()).unwrap();
  publication.join().unwrap();

  let dispatches = CURRENT_THREAD_INITIAL_PUBLICATION_RACE_DISPATCHES
    .lock()
    .unwrap()
    .clone();
  assert_ne!(dispatch, 0);
  assert_eq!(
    attempts_while_unavailable_is_paused, 1,
    "a racing host request must join the in-flight publication instead of retiring it independently"
  );
  assert_eq!(
    dispatches,
    vec![dispatch, dispatch],
    "the publication owner must retry the same internal capability after the new host joins"
  );
  assert_eq!(executor.dispatch_pending.load(Ordering::Acquire), dispatch);
  executor.drive_host_turn_for_dispatch(dispatch);
  assert_eq!(futures::executor::block_on(task.fallible()), Some(11));
  assert_eq!(metrics.queued_runnables.load(Ordering::Relaxed), 0);
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn current_thread_replacement_unavailable_cannot_cancel_later_accepted_publication() {
  use std::sync::mpsc;

  CURRENT_THREAD_REPLACEMENT_PUBLICATION_RACE_DISPATCHES
    .lock()
    .unwrap()
    .clear();
  let metrics = Arc::new(RuntimeMetrics::default());
  let executor = Arc::new(CurrentThreadExecutor::with_task_dispatch(
    Arc::clone(&metrics),
    reject_current_thread_replacement_publication_once,
  ));
  let scheduler = Arc::clone(&executor);
  let (runnable, task) = async_task::spawn(async { 13usize }, move |runnable| {
    scheduler.schedule(runnable)
  });
  executor.schedule(runnable);
  let failed_dispatch = executor.dispatch_pending.load(Ordering::Acquire);
  assert_ne!(failed_dispatch, 0);

  let (returned_tx, returned_rx) = mpsc::channel();
  let (release_tx, release_rx) = mpsc::channel();
  let cancelling_executor = Arc::clone(&executor);
  let cancellation = std::thread::spawn(move || {
    CURRENT_THREAD_DISPATCH_RETURNED_TEST_HOOK.with(|slot| {
      *slot.borrow_mut() = Some(Box::new(move || {
        returned_tx.send(()).unwrap();
        release_rx.recv().unwrap();
      }));
    });
    cancelling_executor.cancel_host_dispatch_for_test(failed_dispatch);
  });
  returned_rx
    .recv_timeout(Duration::from_secs(2))
    .expect("the unavailable replacement publication must reach its completion barrier");

  let replacement_dispatch = executor.dispatch_pending.load(Ordering::Acquire);
  executor.request_drain_if_queued();
  let attempts_while_unavailable_is_paused = CURRENT_THREAD_REPLACEMENT_PUBLICATION_RACE_DISPATCHES
    .lock()
    .unwrap()
    .len();

  release_tx.send(()).unwrap();
  cancellation.join().unwrap();

  let dispatches = CURRENT_THREAD_REPLACEMENT_PUBLICATION_RACE_DISPATCHES
    .lock()
    .unwrap()
    .clone();
  assert_ne!(replacement_dispatch, 0);
  assert_ne!(replacement_dispatch, failed_dispatch);
  assert_eq!(
    attempts_while_unavailable_is_paused, 2,
    "a racing host request must join the in-flight replacement publication"
  );
  assert_eq!(
    dispatches,
    vec![failed_dispatch, replacement_dispatch, replacement_dispatch],
    "republication must reuse the sole replacement capability instead of allocating another"
  );
  assert_eq!(
    executor.dispatch_pending.load(Ordering::Acquire),
    replacement_dispatch
  );
  assert_eq!(
    executor.recovery_dispatch.load(Ordering::Acquire),
    replacement_dispatch
  );
  assert_eq!(metrics.queued_runnables.load(Ordering::Relaxed), 1);

  executor.drive_host_turn_for_dispatch(replacement_dispatch);
  assert_eq!(futures::executor::block_on(task.fallible()), Some(13));
  assert_eq!(executor.recovery_dispatch.load(Ordering::Acquire), 0);
  assert_eq!(metrics.queued_runnables.load(Ordering::Relaxed), 0);
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn current_thread_replacement_failed_retries_armed_republish_before_cancellation() {
  use std::sync::mpsc;

  CURRENT_THREAD_REPLACEMENT_FAILED_REPUBLISH_DISPATCHES
    .lock()
    .unwrap()
    .clear();
  {
    let state = CURRENT_THREAD_REPLACEMENT_FAILED_REPUBLISH_TASK_DRIVERS
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    assert!(state.entries.is_empty());
    assert!(state.dispatches.is_empty());
  }
  let initial = Arc::new(ManualCurrentThreadTaskDriver::default());
  let initial_registration = CURRENT_THREAD_REPLACEMENT_FAILED_REPUBLISH_TASK_DRIVERS
    .register(Arc::clone(&initial) as Arc<dyn CurrentThreadTaskDriver>);
  let metrics = Arc::new(RuntimeMetrics::default());
  let executor = Arc::new(CurrentThreadExecutor::with_task_dispatch_registry(
    Arc::clone(&metrics),
    fail_current_thread_replacement_publication_once,
    &CURRENT_THREAD_REPLACEMENT_FAILED_REPUBLISH_TASK_DRIVERS,
  ));
  let scheduler = Arc::clone(&executor);
  let (runnable, task) = async_task::spawn(async { 29usize }, move |runnable| {
    scheduler.schedule(runnable)
  });
  executor.schedule(runnable);
  let failed_dispatch = executor.dispatch_pending.load(Ordering::Acquire);
  assert_ne!(failed_dispatch, 0);
  let initial_delivery = initial.deliveries()[0];
  let failed_completion = CURRENT_THREAD_REPLACEMENT_FAILED_REPUBLISH_TASK_DRIVERS
    .finish_delivery(initial_delivery, true);
  let [failed_dispatch_failure] = failed_completion.failed_dispatches.as_slice() else {
    panic!("the initial accepted delivery must report one exact failure");
  };
  assert_eq!(failed_dispatch_failure.dispatch, failed_dispatch);
  let failed_dispatch_failure = *failed_dispatch_failure;
  CURRENT_THREAD_REPLACEMENT_FAILED_REPUBLISH_TASK_DRIVERS.unregister(initial_registration);
  let failed_registration = CURRENT_THREAD_REPLACEMENT_FAILED_REPUBLISH_TASK_DRIVERS
    .register(Arc::new(FailDuringReplacementRepublishPublication));

  let (returned_tx, returned_rx) = mpsc::channel();
  let (release_tx, release_rx) = mpsc::channel();
  let cancelling_executor = Arc::clone(&executor);
  let cancellation = std::thread::spawn(move || {
    CURRENT_THREAD_DISPATCH_RETURNED_TEST_HOOK.with(|slot| {
      *slot.borrow_mut() = Some(Box::new(move || {
        returned_tx.send(()).unwrap();
        release_rx.recv().unwrap();
      }));
    });
    cancelling_executor.cancel_host_dispatch(failed_dispatch_failure);
  });
  returned_rx
    .recv_timeout(Duration::from_secs(2))
    .expect("the failed replacement publication must reach its completion barrier");

  let replacement_dispatch = executor.dispatch_pending.load(Ordering::Acquire);
  let healthy = Arc::new(ManualCurrentThreadTaskDriver::default());
  let healthy_registration = CURRENT_THREAD_REPLACEMENT_FAILED_REPUBLISH_TASK_DRIVERS
    .register(Arc::clone(&healthy) as Arc<dyn CurrentThreadTaskDriver>);
  executor.request_drain_if_queued();
  let publication_state = {
    let scheduler = executor
      .scheduler_idle_lock
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    (
      scheduler.active_dispatch_calls,
      scheduler.dispatch_publications.len(),
      scheduler.dispatch_publications[0].dispatch,
      scheduler.dispatch_publications[0].republish_requested,
    )
  };
  release_tx.send(()).unwrap();
  cancellation.join().unwrap();

  assert_ne!(replacement_dispatch, 0);
  assert_ne!(replacement_dispatch, failed_dispatch);
  assert_eq!(publication_state, (1, 1, replacement_dispatch, true));
  assert_eq!(
    *CURRENT_THREAD_REPLACEMENT_FAILED_REPUBLISH_DISPATCHES
      .lock()
      .unwrap(),
    vec![failed_dispatch, replacement_dispatch, replacement_dispatch],
    "the newly armed host request must receive the exact replacement before cancellation"
  );
  assert_eq!(
    executor.dispatch_pending.load(Ordering::Acquire),
    replacement_dispatch
  );
  assert_eq!(
    executor.recovery_dispatch.load(Ordering::Acquire),
    replacement_dispatch
  );
  assert_eq!(metrics.queued_runnables.load(Ordering::Relaxed), 1);

  let delivery = healthy.deliveries()[0];
  assert_eq!(delivery.dispatch, replacement_dispatch);
  assert_eq!(
    CURRENT_THREAD_REPLACEMENT_FAILED_REPUBLISH_TASK_DRIVERS.claim_delivery(delivery.capability()),
    Some(replacement_dispatch)
  );
  let mut host_turn = executor
    .try_admit_host_turn(replacement_dispatch)
    .expect("the rearmed replacement delivery must be admitted");
  CURRENT_THREAD_REPLACEMENT_FAILED_REPUBLISH_TASK_DRIVERS.mark_serviced(replacement_dispatch);
  host_turn.drive();
  assert!(
    CURRENT_THREAD_REPLACEMENT_FAILED_REPUBLISH_TASK_DRIVERS
      .finish_delivery(delivery, false)
      .failed_dispatches
      .is_empty()
  );
  assert_eq!(futures::executor::block_on(task.fallible()), Some(29));
  assert_eq!(executor.recovery_dispatch.load(Ordering::Acquire), 0);
  assert_eq!(metrics.queued_runnables.load(Ordering::Relaxed), 0);

  CURRENT_THREAD_REPLACEMENT_FAILED_REPUBLISH_TASK_DRIVERS.unregister(failed_registration);
  CURRENT_THREAD_REPLACEMENT_FAILED_REPUBLISH_TASK_DRIVERS.unregister(healthy_registration);
  let state = CURRENT_THREAD_REPLACEMENT_FAILED_REPUBLISH_TASK_DRIVERS
    .state
    .lock()
    .unwrap_or_else(std::sync::PoisonError::into_inner);
  assert!(state.entries.is_empty());
  assert!(state.dispatches.is_empty());
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn current_thread_delayed_failure_cannot_cancel_successfully_rearmed_epoch() {
  use std::sync::mpsc;

  {
    let state = CURRENT_THREAD_STALE_FAILURE_TASK_DRIVERS
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    assert!(state.entries.is_empty());
    assert!(state.dispatches.is_empty());
  }
  let initial = Arc::new(ManualCurrentThreadTaskDriver::default());
  let initial_registration = CURRENT_THREAD_STALE_FAILURE_TASK_DRIVERS
    .register(Arc::clone(&initial) as Arc<dyn CurrentThreadTaskDriver>);
  let metrics = Arc::new(RuntimeMetrics::default());
  let executor = Arc::new(CurrentThreadExecutor::with_task_dispatch_registry(
    Arc::clone(&metrics),
    dispatch_stale_failure_current_thread_tasks,
    &CURRENT_THREAD_STALE_FAILURE_TASK_DRIVERS,
  ));
  let scheduler = Arc::clone(&executor);
  let (runnable, task) = async_task::spawn(async { 43usize }, move |runnable| {
    scheduler.schedule(runnable)
  });
  executor.schedule(runnable);

  let dispatch = executor.dispatch_pending.load(Ordering::Acquire);
  let initial_delivery = initial.deliveries()[0];
  let delayed_completion =
    CURRENT_THREAD_STALE_FAILURE_TASK_DRIVERS.finish_delivery(initial_delivery, true);
  let [delayed_failure] = delayed_completion.failed_dispatches.as_slice() else {
    panic!("the initial accepted delivery must report one exact failure");
  };
  assert_eq!(
    *delayed_failure,
    current_thread_dispatch_failure(dispatch, 0)
  );
  let delayed_failure = *delayed_failure;

  let (returned_tx, returned_rx) = mpsc::channel();
  let (release_tx, release_rx) = mpsc::channel();
  let publishing_executor = Arc::clone(&executor);
  let publication = std::thread::spawn(move || {
    CURRENT_THREAD_DISPATCH_RETURNED_TEST_HOOK.with(|slot| {
      *slot.borrow_mut() = Some(Box::new(move || {
        returned_tx.send(()).unwrap();
        release_rx.recv().unwrap();
      }));
    });
    publishing_executor.request_drain_if_queued();
  });
  returned_rx
    .recv_timeout(Duration::from_secs(2))
    .expect("the old failed epoch must pause before executor recovery");

  let healthy = Arc::new(ManualCurrentThreadTaskDriver::default());
  let healthy_registration = CURRENT_THREAD_STALE_FAILURE_TASK_DRIVERS
    .register(Arc::clone(&healthy) as Arc<dyn CurrentThreadTaskDriver>);
  executor.request_drain_if_queued();
  release_tx.send(()).unwrap();
  publication.join().unwrap();

  let healthy_delivery = healthy.deliveries()[0];
  let delayed_initial_delivery = initial.deliveries()[1];
  {
    let state = CURRENT_THREAD_STALE_FAILURE_TASK_DRIVERS
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    let dispatch_state = state
      .dispatches
      .get(&dispatch)
      .expect("the rearmed dispatch must remain registered");
    assert_eq!(dispatch_state.epoch, 1);
    assert!(!dispatch_state.is_cancelling());
  }

  executor.cancel_host_dispatch(delayed_failure);

  assert_eq!(
    executor.dispatch_pending.load(Ordering::Acquire),
    dispatch,
    "the delayed old-epoch failure must not consume the rearmed executor capability"
  );
  assert_eq!(
    CURRENT_THREAD_STALE_FAILURE_TASK_DRIVERS
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner)
      .dispatches
      .get(&dispatch)
      .map(|state| (state.epoch, state.phase)),
    Some((1, CurrentThreadDispatchPhase::Pending)),
    "the delayed old-epoch cancellation must not remove the accepted rearm"
  );

  assert_eq!(
    CURRENT_THREAD_STALE_FAILURE_TASK_DRIVERS.claim_delivery(healthy_delivery.capability()),
    Some(dispatch)
  );
  let mut host_turn = executor
    .try_admit_host_turn(dispatch)
    .expect("the current-epoch delivery must be admitted");
  CURRENT_THREAD_STALE_FAILURE_TASK_DRIVERS.mark_serviced(dispatch);
  host_turn.drive();
  assert!(
    CURRENT_THREAD_STALE_FAILURE_TASK_DRIVERS
      .finish_delivery(healthy_delivery, false)
      .failed_dispatches
      .is_empty()
  );
  assert!(
    CURRENT_THREAD_STALE_FAILURE_TASK_DRIVERS
      .finish_delivery(delayed_initial_delivery, false)
      .failed_dispatches
      .is_empty()
  );
  assert_eq!(futures::executor::block_on(task.fallible()), Some(43));
  assert_eq!(metrics.queued_runnables.load(Ordering::Relaxed), 0);

  CURRENT_THREAD_STALE_FAILURE_TASK_DRIVERS.unregister(initial_registration);
  CURRENT_THREAD_STALE_FAILURE_TASK_DRIVERS.unregister(healthy_registration);
  let state = CURRENT_THREAD_STALE_FAILURE_TASK_DRIVERS
    .state
    .lock()
    .unwrap_or_else(std::sync::PoisonError::into_inner);
  assert!(state.entries.is_empty());
  assert!(state.dispatches.is_empty());
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn current_thread_failed_replacement_closes_ownerless_registration_gap() {
  use std::sync::mpsc;

  {
    let state = CURRENT_THREAD_LATE_REGISTRATION_TASK_DRIVERS
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    assert!(state.entries.is_empty());
    assert!(state.dispatches.is_empty());
  }
  let failed_registration = CURRENT_THREAD_LATE_REGISTRATION_TASK_DRIVERS
    .register(Arc::new(FailDuringLateRegistrationPublication));

  let metrics = Arc::new(RuntimeMetrics::default());
  let executor = Arc::new(CurrentThreadExecutor::with_task_dispatch_registry(
    Arc::clone(&metrics),
    dispatch_late_registration_current_thread_tasks,
    &CURRENT_THREAD_LATE_REGISTRATION_TASK_DRIVERS,
  ));
  let scheduler = Arc::clone(&executor);
  let (runnable, task) = async_task::spawn(std::future::pending::<()>(), move |runnable| {
    scheduler.schedule(runnable)
  });
  metrics.runnable_scheduled();
  executor
    .queue
    .lock()
    .unwrap_or_else(std::sync::PoisonError::into_inner)
    .runnables
    .push_back(runnable);
  let replacement_dispatch = next_current_thread_dispatch_id();
  executor
    .recovery_dispatch
    .store(replacement_dispatch, Ordering::Release);
  executor
    .dispatch_pending
    .store(replacement_dispatch, Ordering::Release);

  let (owner_retired_tx, owner_retired_rx) = mpsc::channel();
  let (request_blocked_tx, request_blocked_rx) = mpsc::channel();
  let publishing_executor = Arc::clone(&executor);
  let publication = std::thread::spawn(move || {
    CURRENT_THREAD_FAILED_PUBLICATION_RETIRED_TEST_HOOK.with(|slot| {
      *slot.borrow_mut() = Some(Box::new(move || {
        owner_retired_tx.send(()).unwrap();
        request_blocked_rx
          .recv_timeout(Duration::from_secs(2))
          .expect("the binding-like drain request must wait for the failure transition");
      }));
    });
    publishing_executor.request_drain_if_queued();
  });
  owner_retired_rx
    .recv_timeout(Duration::from_secs(2))
    .expect("the failed replacement publication must retire its owner");

  // Match the binding sequence: publish the host registration first, then
  // request service for work that may have accumulated before registration.
  let healthy = Arc::new(ManualCurrentThreadTaskDriver::default());
  let healthy_registration = CURRENT_THREAD_LATE_REGISTRATION_TASK_DRIVERS
    .register(Arc::clone(&healthy) as Arc<dyn CurrentThreadTaskDriver>);
  let requesting_executor = Arc::clone(&executor);
  let request = std::thread::spawn(move || {
    CURRENT_THREAD_DISPATCH_PUBLICATION_BLOCKED_TEST_HOOK.with(|slot| {
      *slot.borrow_mut() = Some(Box::new(move || {
        request_blocked_tx.send(()).unwrap();
      }));
    });
    requesting_executor.request_drain_if_queued();
  });

  publication.join().unwrap();
  request.join().unwrap();

  assert!(
    healthy.deliveries().is_empty(),
    "publication admission must not recreate the closed replacement between owner retirement and terminal cancellation"
  );
  assert_eq!(executor.dispatch_pending.load(Ordering::Acquire), 0);
  assert_eq!(executor.recovery_dispatch.load(Ordering::Acquire), 0);
  assert_eq!(metrics.queued_runnables.load(Ordering::Relaxed), 0);
  assert_eq!(futures::executor::block_on(task.fallible()), None);
  {
    let scheduler = executor
      .scheduler_idle_lock
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    assert_eq!(scheduler.active_dispatch_calls, 0);
    assert!(scheduler.dispatch_publications.is_empty());
  }

  CURRENT_THREAD_LATE_REGISTRATION_TASK_DRIVERS.unregister(failed_registration);

  let scheduler = Arc::clone(&executor);
  let (later_runnable, later_task) = async_task::spawn(async { 31usize }, move |runnable| {
    scheduler.schedule(runnable)
  });
  executor.schedule(later_runnable);
  let later_dispatch = executor.dispatch_pending.load(Ordering::Acquire);
  let later_delivery = healthy.deliveries()[0];
  assert_eq!(
    CURRENT_THREAD_LATE_REGISTRATION_TASK_DRIVERS.claim_delivery(later_delivery.capability()),
    Some(later_dispatch)
  );
  let mut host_turn = executor
    .try_admit_host_turn(later_dispatch)
    .expect("the later exact delivery must be admitted");
  CURRENT_THREAD_LATE_REGISTRATION_TASK_DRIVERS.mark_serviced(later_dispatch);
  host_turn.drive();
  assert!(
    CURRENT_THREAD_LATE_REGISTRATION_TASK_DRIVERS
      .finish_delivery(later_delivery, false)
      .failed_dispatches
      .is_empty()
  );
  assert_eq!(futures::executor::block_on(later_task.fallible()), Some(31));
  assert_eq!(metrics.queued_runnables.load(Ordering::Relaxed), 0);

  CURRENT_THREAD_LATE_REGISTRATION_TASK_DRIVERS.unregister(healthy_registration);
  let state = CURRENT_THREAD_LATE_REGISTRATION_TASK_DRIVERS
    .state
    .lock()
    .unwrap_or_else(std::sync::PoisonError::into_inner);
  assert!(state.entries.is_empty());
  assert!(state.dispatches.is_empty());
}

#[cfg(all(napi_runtime_os_threads, panic = "unwind"))]
#[test]
fn current_thread_nested_replacement_unwind_finalizes_old_dispatch_and_retries_same_replacement() {
  CURRENT_THREAD_NESTED_UNWIND_DISPATCHES
    .lock()
    .unwrap()
    .clear();
  {
    let state = CURRENT_THREAD_NESTED_UNWIND_TASK_DRIVERS
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    assert!(state.entries.is_empty());
    assert!(state.dispatches.is_empty());
  }
  CURRENT_THREAD_NESTED_UNWIND_TASK_DRIVERS
    .next_delivery
    .store(0, Ordering::Relaxed);
  let failed_registration =
    CURRENT_THREAD_NESTED_UNWIND_TASK_DRIVERS.register(Arc::new(FailDuringNestedUnwindPublication));

  let metrics = Arc::new(RuntimeMetrics::default());
  let executor = Arc::new(CurrentThreadExecutor::with_task_dispatch_registry(
    Arc::clone(&metrics),
    dispatch_nested_unwind_current_thread_tasks,
    &CURRENT_THREAD_NESTED_UNWIND_TASK_DRIVERS,
  ));
  let scheduler = Arc::clone(&executor);
  let (runnable, task) = async_task::spawn(async { 37usize }, move |runnable| {
    scheduler.schedule(runnable)
  });

  CURRENT_THREAD_FAILED_PUBLICATION_RETIRED_TEST_HOOK.with(|slot| {
    *slot.borrow_mut() = Some(Box::new(|| {
      CURRENT_THREAD_NESTED_UNWIND_TASK_DRIVERS
        .next_delivery
        .store(u64::MAX, Ordering::Relaxed);
    }));
  });
  let publication = catch_unwind(AssertUnwindSafe(|| executor.schedule(runnable)));
  assert!(
    publication.is_err(),
    "replacement delivery-id exhaustion must unwind through the outer failed publication"
  );

  let dispatches = CURRENT_THREAD_NESTED_UNWIND_DISPATCHES
    .lock()
    .unwrap()
    .clone();
  assert_eq!(dispatches.len(), 2);
  let failed_dispatch = dispatches[0];
  let replacement_dispatch = dispatches[1];
  assert_ne!(failed_dispatch, replacement_dispatch);
  assert_eq!(
    executor.dispatch_pending.load(Ordering::Acquire),
    replacement_dispatch
  );
  assert_eq!(
    executor.recovery_dispatch.load(Ordering::Acquire),
    replacement_dispatch
  );
  {
    let scheduler = executor
      .scheduler_idle_lock
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    assert_eq!(scheduler.active_dispatch_calls, 0);
    assert!(scheduler.dispatch_publications.is_empty());
  }
  {
    let state = CURRENT_THREAD_NESTED_UNWIND_TASK_DRIVERS
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    assert!(
      !state.dispatches.contains_key(&failed_dispatch),
      "outer unwind cleanup must retire the exact old cancelling dispatch"
    );
    assert!(
      !state.dispatches.contains_key(&replacement_dispatch),
      "the replacement publication guard must release its aborted registry state"
    );
  }

  CURRENT_THREAD_NESTED_UNWIND_TASK_DRIVERS
    .next_delivery
    .store(1, Ordering::Relaxed);
  CURRENT_THREAD_NESTED_UNWIND_TASK_DRIVERS.unregister(failed_registration);
  let healthy = Arc::new(ManualCurrentThreadTaskDriver::default());
  let healthy_registration = CURRENT_THREAD_NESTED_UNWIND_TASK_DRIVERS
    .register(Arc::clone(&healthy) as Arc<dyn CurrentThreadTaskDriver>);

  executor.request_drain_if_queued();

  assert_eq!(
    *CURRENT_THREAD_NESTED_UNWIND_DISPATCHES.lock().unwrap(),
    vec![failed_dispatch, replacement_dispatch, replacement_dispatch],
    "retry must reuse the replacement reserved before the nested unwind"
  );
  let delivery = healthy.deliveries()[0];
  assert_eq!(delivery.dispatch, replacement_dispatch);
  assert_eq!(
    CURRENT_THREAD_NESTED_UNWIND_TASK_DRIVERS.claim_delivery(delivery.capability()),
    Some(replacement_dispatch)
  );
  let mut host_turn = executor
    .try_admit_host_turn(replacement_dispatch)
    .expect("the retried replacement delivery must be admitted");
  CURRENT_THREAD_NESTED_UNWIND_TASK_DRIVERS.mark_serviced(replacement_dispatch);
  host_turn.drive();
  assert!(
    CURRENT_THREAD_NESTED_UNWIND_TASK_DRIVERS
      .finish_delivery(delivery, false)
      .failed_dispatches
      .is_empty()
  );
  assert_eq!(futures::executor::block_on(task.fallible()), Some(37));
  assert_eq!(metrics.queued_runnables.load(Ordering::Relaxed), 0);

  CURRENT_THREAD_NESTED_UNWIND_TASK_DRIVERS.unregister(healthy_registration);
  let state = CURRENT_THREAD_NESTED_UNWIND_TASK_DRIVERS
    .state
    .lock()
    .unwrap_or_else(std::sync::PoisonError::into_inner);
  assert!(state.entries.is_empty());
  assert!(state.dispatches.is_empty());
}
