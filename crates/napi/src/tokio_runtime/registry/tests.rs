use std::{
  future::Future,
  pin::Pin,
  sync::{
    atomic::{AtomicBool as TestAtomicBool, AtomicUsize, Ordering as AtomicOrdering},
    mpsc, Arc, Mutex,
  },
  task::{Context, Poll},
  time::Duration,
};

use super::*;
use crate::js_values::TASK_CANCELLED_ERROR;
use crate::tokio_runtime::{runtime_task::AsyncRuntimeTaskCancelCallback, *};

const BACKEND_STOPPED_ERROR: &str = "mock backend is stopped";
/// Hang protection only — the tests below never rely on timing for their assertions.
const HANG_PROTECTION: Duration = Duration::from_secs(30);

/// Observations shared between a test and its mock backend, surviving backend retirement.
#[derive(Default)]
struct BackendProbe {
  start_calls: AtomicUsize,
  shutdown_calls: AtomicUsize,
  spawn_calls: AtomicUsize,
  /// Spawns observed while the backend had never received a `start()`.
  spawns_before_start: AtomicUsize,
  /// `true` between a successful `start()` and the next `shutdown()`.
  running: TestAtomicBool,
}

struct MockRuntime {
  probe: Arc<BackendProbe>,
  fail_start: bool,
}

impl MockRuntime {
  fn new(probe: &Arc<BackendProbe>) -> Self {
    Self {
      probe: probe.clone(),
      fail_start: false,
    }
  }

  fn failing_start(probe: &Arc<BackendProbe>) -> Self {
    Self {
      probe: probe.clone(),
      fail_start: true,
    }
  }
}

unsafe impl AsyncRuntime for MockRuntime {
  fn spawn(
    &self,
    task: AsyncRuntimeTask,
  ) -> std::result::Result<(), AsyncRuntimeRejection<AsyncRuntimeTask>> {
    if self.probe.start_calls.load(AtomicOrdering::SeqCst) == 0 {
      self
        .probe
        .spawns_before_start
        .fetch_add(1, AtomicOrdering::SeqCst);
    }
    self.probe.spawn_calls.fetch_add(1, AtomicOrdering::SeqCst);
    if !self.probe.running.load(AtomicOrdering::SeqCst) {
      // A conforming stopped backend stops accepting work (see `AsyncRuntime::shutdown`).
      return Err(AsyncRuntimeRejection::new(
        task,
        Error::new(crate::Status::GenericFailure, BACKEND_STOPPED_ERROR),
      ));
    }
    futures::executor::block_on(task);
    Ok(())
  }

  fn block_on(&self, future: Pin<&mut dyn Future<Output = ()>>) -> Result<()> {
    futures::executor::block_on(future);
    Ok(())
  }

  fn start(&self) -> Result<()> {
    self.probe.start_calls.fetch_add(1, AtomicOrdering::SeqCst);
    if self.fail_start {
      return Err(Error::new(crate::Status::GenericFailure, "start failed"));
    }
    self.probe.running.store(true, AtomicOrdering::SeqCst);
    Ok(())
  }

  fn shutdown(&self) -> Result<()> {
    self.probe.running.store(false, AtomicOrdering::SeqCst);
    self
      .probe
      .shutdown_calls
      .fetch_add(1, AtomicOrdering::SeqCst);
    Ok(())
  }
}

/// A cancellation callback recording how often it fired and with which error message.
fn recording_cancel_callback() -> (
  Arc<AtomicUsize>,
  Arc<Mutex<Option<String>>>,
  AsyncRuntimeTaskCancelCallback,
) {
  let fired = Arc::new(AtomicUsize::new(0));
  let message = Arc::new(Mutex::new(None));
  let fired_in_callback = fired.clone();
  let message_in_callback = message.clone();
  let callback: AsyncRuntimeTaskCancelCallback = Box::new(move |error: Error| {
    fired_in_callback.fetch_add(1, AtomicOrdering::SeqCst);
    *message_in_callback.lock().unwrap() = Some(error.reason.to_string());
  });
  (fired, message, callback)
}

/// A backend whose `enter()` hook panics, to prove the sync `within_runtime` path contains it.
#[cfg(not(feature = "tokio_rt"))]
struct PanicOnEnterRuntime {
  probe: Arc<BackendProbe>,
}

#[cfg(not(feature = "tokio_rt"))]
unsafe impl AsyncRuntime for PanicOnEnterRuntime {
  fn spawn(
    &self,
    task: AsyncRuntimeTask,
  ) -> std::result::Result<(), AsyncRuntimeRejection<AsyncRuntimeTask>> {
    futures::executor::block_on(task);
    Ok(())
  }

  fn block_on(&self, future: Pin<&mut dyn Future<Output = ()>>) -> Result<()> {
    futures::executor::block_on(future);
    Ok(())
  }

  fn start(&self) -> Result<()> {
    self.probe.start_calls.fetch_add(1, AtomicOrdering::SeqCst);
    self.probe.running.store(true, AtomicOrdering::SeqCst);
    Ok(())
  }

  fn enter(&self) -> Result<Box<dyn AsyncRuntimeGuard + '_>> {
    panic!("enter hook panic");
  }

  fn shutdown(&self) -> Result<()> {
    self.probe.running.store(false, AtomicOrdering::SeqCst);
    self
      .probe
      .shutdown_calls
      .fetch_add(1, AtomicOrdering::SeqCst);
    Ok(())
  }
}

/// The sync `within_runtime` path (pure `async-runtime`) starts a dormant backend before
/// entering it, mirroring the async dispatch path — a backend that builds its ambient context
/// in `start()` must not be `enter()`ed while it has never been started.
#[cfg(not(feature = "tokio_rt"))]
#[test]
fn within_runtime_starts_dormant_backend_before_enter() {
  let registry = AsyncRuntimeRegistry::new();
  let probe = Arc::new(BackendProbe::default());
  assert!(registry
    .try_register(Box::new(MockRuntime::new(&probe)))
    .is_ok());
  // Registered but never activated/started.
  assert_eq!(probe.start_calls.load(AtomicOrdering::SeqCst), 0);

  let ran = registry.within_runtime(|| true);

  assert!(ran, "the wrapped closure must run");
  assert_eq!(
    probe.start_calls.load(AtomicOrdering::SeqCst),
    1,
    "within_runtime must start the backend before entering its context"
  );
}

/// A panicking `enter()` hook is contained on the sync path: the closure still runs and the
/// process does not abort across the `extern \"C\"` trampoline (this test surviving is the
/// assertion). Matches the containment the async `spawn` path already provides.
#[cfg(not(feature = "tokio_rt"))]
#[test]
fn within_runtime_contains_panicking_enter_hook() {
  let registry = AsyncRuntimeRegistry::new();
  let probe = Arc::new(BackendProbe::default());
  assert!(registry
    .try_register(Box::new(PanicOnEnterRuntime {
      probe: probe.clone()
    }))
    .is_ok());

  let ran = registry.within_runtime(|| true);

  assert!(
    ran,
    "the wrapped closure must still run after a contained enter() panic"
  );
  assert_eq!(
    probe.start_calls.load(AtomicOrdering::SeqCst),
    1,
    "the backend is still started before the (panicking) enter()"
  );
}

/// A guard whose `Drop` panics. The sync path drops it *after* the wrapped closure — on a normal
/// return or while the closure is unwinding — so `ContainedGuard` must route it through
/// `drop_contained`. Counts its own drops so a test can prove the destructor actually ran.
#[cfg(not(feature = "tokio_rt"))]
struct PanicOnDropGuard {
  dropped: Arc<AtomicUsize>,
}

#[cfg(not(feature = "tokio_rt"))]
impl AsyncRuntimeGuard for PanicOnDropGuard {}

#[cfg(not(feature = "tokio_rt"))]
impl Drop for PanicOnDropGuard {
  fn drop(&mut self) {
    self.dropped.fetch_add(1, AtomicOrdering::SeqCst);
    panic!("guard drop panic");
  }
}

/// A backend whose `enter()` succeeds but hands back a guard that panics on drop.
#[cfg(not(feature = "tokio_rt"))]
struct GuardDropPanicRuntime {
  guard_dropped: Arc<AtomicUsize>,
}

#[cfg(not(feature = "tokio_rt"))]
unsafe impl AsyncRuntime for GuardDropPanicRuntime {
  fn spawn(
    &self,
    task: AsyncRuntimeTask,
  ) -> std::result::Result<(), AsyncRuntimeRejection<AsyncRuntimeTask>> {
    futures::executor::block_on(task);
    Ok(())
  }

  fn block_on(&self, future: Pin<&mut dyn Future<Output = ()>>) -> Result<()> {
    futures::executor::block_on(future);
    Ok(())
  }

  fn start(&self) -> Result<()> {
    Ok(())
  }

  fn enter(&self) -> Result<Box<dyn AsyncRuntimeGuard + '_>> {
    Ok(Box::new(PanicOnDropGuard {
      dropped: self.guard_dropped.clone(),
    }))
  }

  fn shutdown(&self) -> Result<()> {
    Ok(())
  }
}

/// Registers a backend whose `enter()` returns a guard that panics on drop; returns the counter
/// the guard bumps when its destructor runs.
#[cfg(not(feature = "tokio_rt"))]
fn register_guard_drop_panic_backend(registry: &AsyncRuntimeRegistry) -> Arc<AtomicUsize> {
  let guard_dropped = Arc::new(AtomicUsize::new(0));
  assert!(registry
    .try_register(Box::new(GuardDropPanicRuntime {
      guard_dropped: guard_dropped.clone(),
    }))
    .is_ok());
  guard_dropped
}

/// After a normally-returning closure, a successful `enter()`'s guard is dropped by
/// `ContainedGuard`; a panicking guard destructor is contained rather than unwinding across the
/// sync `extern "C"` trampoline, and the closure's value still flows out. (Fails cleanly — as a
/// propagating panic, not an abort — if the guard is dropped uncontained.)
#[cfg(not(feature = "tokio_rt"))]
#[test]
fn within_runtime_contains_panicking_guard_drop() {
  let registry = AsyncRuntimeRegistry::new();
  let guard_dropped = register_guard_drop_panic_backend(&registry);

  let value = registry.within_runtime(|| 7);

  assert_eq!(
    value, 7,
    "the closure's return value must flow out unaffected"
  );
  assert_eq!(
    guard_dropped.load(AtomicOrdering::SeqCst),
    1,
    "the panicking guard destructor must run (and be contained)"
  );
}

/// The guard drops *while the closure is unwinding*: without `ContainedGuard`, a guard destructor
/// panicking during that unwind is a second panic in flight and aborts the process (uncatchable).
/// With it, only the closure's own panic escapes — caught here — and the guard panic is contained.
/// This test aborting the whole binary is the failure signal; surviving with `is_err()` is the pass.
#[cfg(not(feature = "tokio_rt"))]
#[test]
fn within_runtime_contains_guard_drop_panic_during_closure_unwind() {
  let registry = AsyncRuntimeRegistry::new();
  let guard_dropped = register_guard_drop_panic_backend(&registry);

  let escaped = catch_unwind(AssertUnwindSafe(|| {
    registry.within_runtime(|| panic!("closure panic"));
  }));

  assert!(
    escaped.is_err(),
    "the closure's own panic must still propagate (only the guard panic is contained)"
  );
  assert_eq!(
    guard_dropped.load(AtomicOrdering::SeqCst),
    1,
    "the guard destructor ran during the unwind and was contained (no double-panic abort)"
  );
}

#[test]
fn duplicate_registration_defers_error_and_retires_backend() {
  let registry = AsyncRuntimeRegistry::new();
  let first_probe = Arc::new(BackendProbe::default());
  let second_probe = Arc::new(BackendProbe::default());

  assert!(registry
    .try_register(Box::new(MockRuntime::new(&first_probe)))
    .is_ok());

  let (reason, rejected) = registry
    .try_register(Box::new(MockRuntime::new(&second_probe)))
    .expect_err("second registration must be rejected");
  assert_eq!(reason, DUPLICATE_RUNTIME_ERROR);

  // The rejected backend is retired through its own shutdown, never bare-dropped.
  retire_rejected_async_runtime(rejected);
  assert_eq!(second_probe.shutdown_calls.load(AtomicOrdering::SeqCst), 1);
  // The first backend stays selected and untouched.
  assert!(registry.commit_selection(false).is_some());
  assert_eq!(first_probe.shutdown_calls.load(AtomicOrdering::SeqCst), 0);

  // The infallible wrapper records the error for later runtime-backed calls to surface.
  registry.record_registration_error(reason);
  assert_eq!(
    registry.deferred_registration_error(),
    Some(DUPLICATE_RUNTIME_ERROR)
  );
}

#[test]
fn late_registration_after_env_activation_rejected() {
  let registry = AsyncRuntimeRegistry::new();
  // First env activation with no backend registered: freezes the (empty) selection.
  assert!(!registry.activate());

  let probe = Arc::new(BackendProbe::default());
  let (reason, _rejected) = registry
    .try_register(Box::new(MockRuntime::new(&probe)))
    .expect_err("registration after env activation must be rejected");
  assert_eq!(reason, LATE_RUNTIME_REGISTRATION_ERROR);
}

#[test]
fn tokio_fallback_selection_commits_and_closes_registration() {
  let registry = AsyncRuntimeRegistry::new();
  // A runtime-backed operation in a combined build takes the Tokio fallback: that commits
  // a backend choice and closes the registration window.
  assert!(registry.commit_selection(true).is_none());

  let probe = Arc::new(BackendProbe::default());
  let (reason, _rejected) = registry
    .try_register(Box::new(MockRuntime::new(&probe)))
    .expect_err("registration after a committed fallback choice must be rejected");
  assert_eq!(reason, LATE_RUNTIME_REGISTRATION_ERROR);
}

#[test]
fn missing_backend_does_not_freeze_selection() {
  let registry = AsyncRuntimeRegistry::new();
  // A runtime-backed operation in a pure build with no backend errors but does NOT commit:
  assert!(registry.commit_selection(false).is_none());

  // …so a later registration still succeeds.
  let probe = Arc::new(BackendProbe::default());
  assert!(registry
    .try_register(Box::new(MockRuntime::new(&probe)))
    .is_ok());
  assert!(registry.commit_selection(false).is_some());
}

#[test]
fn task_drop_fires_cancellation_exactly_once() {
  let (fired, message, callback) = recording_cancel_callback();
  let task = AsyncRuntimeTask::new(Box::pin(async {}), callback);
  drop(task);
  assert_eq!(fired.load(AtomicOrdering::SeqCst), 1);
  assert_eq!(
    message.lock().unwrap().as_deref(),
    Some(TASK_CANCELLED_ERROR)
  );
}

#[test]
fn task_completion_disarms_cancellation() {
  let (fired, _message, callback) = recording_cancel_callback();
  let task = AsyncRuntimeTask::new(Box::pin(async {}), callback);
  // Polling to completion consumes and then drops the task…
  futures::executor::block_on(task);
  // …without firing the cancellation callback.
  assert_eq!(fired.load(AtomicOrdering::SeqCst), 0);
}

#[test]
fn rejection_returns_task_untouched() {
  let (fired, message, callback) = recording_cancel_callback();
  let task = AsyncRuntimeTask::new(Box::pin(async {}), callback);

  let rejection = AsyncRuntimeRejection::new(
    task,
    Error::new(crate::Status::GenericFailure, "queue is full"),
  );
  assert_eq!(rejection.error().reason, "queue is full");

  // napi recovers the task and settles its promise with the diagnostic; the cancellation
  // path still fires exactly once and the subsequent drop is a no-op.
  let (task, error) = rejection.into_parts();
  assert_eq!(fired.load(AtomicOrdering::SeqCst), 0);
  task.reject_with(error);
  assert_eq!(fired.load(AtomicOrdering::SeqCst), 1);
  assert_eq!(message.lock().unwrap().as_deref(), Some("queue is full"));
}

#[test]
fn spawn_blocking_default_declines_with_work_returned() {
  struct SpawnOnlyRuntime;
  unsafe impl AsyncRuntime for SpawnOnlyRuntime {
    fn spawn(
      &self,
      task: AsyncRuntimeTask,
    ) -> std::result::Result<(), AsyncRuntimeRejection<AsyncRuntimeTask>> {
      futures::executor::block_on(task);
      Ok(())
    }
    fn block_on(&self, future: Pin<&mut dyn Future<Output = ()>>) -> Result<()> {
      futures::executor::block_on(future);
      Ok(())
    }
    fn shutdown(&self) -> Result<()> {
      Ok(())
    }
  }

  let ran = Arc::new(AtomicUsize::new(0));
  let ran_in_work = ran.clone();
  let rejection = SpawnOnlyRuntime
    .spawn_blocking(Box::new(move || {
      ran_in_work.fetch_add(1, AtomicOrdering::SeqCst);
    }))
    .expect_err("the default spawn_blocking implementation must decline");
  assert_eq!(rejection.error().status, crate::Status::GenericFailure);

  // The closure comes back untouched and still runnable.
  let (work, _error) = rejection.into_parts();
  assert_eq!(ran.load(AtomicOrdering::SeqCst), 0);
  work();
  assert_eq!(ran.load(AtomicOrdering::SeqCst), 1);
}

#[test]
fn panic_in_task_fires_cancellation_with_panic_message() {
  let (fired, message, callback) = recording_cancel_callback();
  let task = AsyncRuntimeTask::new(
    Box::pin(async {
      panic!("boom in async task");
    }),
    callback,
  );
  // The per-poll catch_unwind converts the panic into the cancellation/rejection path
  // instead of unwinding into (and aborting) the backend's executor.
  futures::executor::block_on(task);
  assert_eq!(fired.load(AtomicOrdering::SeqCst), 1);
  assert_eq!(
    message.lock().unwrap().as_deref(),
    Some("boom in async task")
  );
}

/// Pushes its label into the shared log when dropped.
struct OrderRecord(&'static str, Arc<Mutex<Vec<&'static str>>>);

impl Drop for OrderRecord {
  fn drop(&mut self) {
    self.1.lock().unwrap().push(self.0);
  }
}

/// A cancellation callback that only pushes "callback fired" into the log.
fn ordering_cancel_callback(log: &Arc<Mutex<Vec<&'static str>>>) -> AsyncRuntimeTaskCancelCallback {
  let log = log.clone();
  Box::new(move |_error: Error| log.lock().unwrap().push("callback fired"))
}

/// The cancellation callback rejects the promise; for a generated `async fn` the JS thread then
/// runs the settle-time callback, which releases the `&self`/`&T` alias guards and deletes the
/// roots of those arguments. So the future (which still holds those references) must be gone
/// before the callback fires. Path: an accepted task, polled once (suspended), then dropped by
/// the backend.
#[test]
fn cancel_order_drop_of_suspended_task_drops_future_before_callback() {
  let log = Arc::new(Mutex::new(Vec::new()));
  let record = OrderRecord("future dropped", log.clone());
  let mut task = AsyncRuntimeTask::new(
    Box::pin(async move {
      let _local_guard = record;
      std::future::pending::<()>().await;
    }),
    ordering_cancel_callback(&log),
  );
  let mut cx = Context::from_waker(std::task::Waker::noop());
  assert!(Pin::new(&mut task).poll(&mut cx).is_pending());
  assert!(log.lock().unwrap().is_empty());
  drop(task);
  assert_eq!(*log.lock().unwrap(), ["future dropped", "callback fired"]);
}

/// Same question for `reject_with` (the backend declined the task and handed it back unpolled).
#[test]
fn cancel_order_reject_with_drops_future_before_callback() {
  let log = Arc::new(Mutex::new(Vec::new()));
  let record = OrderRecord("future dropped", log.clone());
  let task = AsyncRuntimeTask::new(
    Box::pin(async move {
      let _local_guard = record;
      std::future::pending::<()>().await;
    }),
    ordering_cancel_callback(&log),
  );
  task.reject_with(Error::new(crate::Status::GenericFailure, "declined"));
  assert_eq!(*log.lock().unwrap(), ["future dropped", "callback fired"]);
}

/// Same question for a future that panics inside `poll` while it holds a local guard.
#[test]
fn cancel_order_panic_in_poll_drops_future_before_callback() {
  let log = Arc::new(Mutex::new(Vec::new()));
  let record = OrderRecord("future dropped", log.clone());
  let mut task = AsyncRuntimeTask::new(
    Box::pin(async move {
      let _local_guard = record;
      panic!("boom while holding a guard");
    }),
    ordering_cancel_callback(&log),
  );
  let mut cx = Context::from_waker(std::task::Waker::noop());
  assert!(Pin::new(&mut task).poll(&mut cx).is_ready());
  let after_poll = log.lock().unwrap().clone();
  drop(task);
  assert_eq!(after_poll, ["future dropped", "callback fired"]);
  assert_eq!(*log.lock().unwrap(), ["future dropped", "callback fired"]);
}

/// Panics in `poll` and keeps its fields: the unwind of a hand-written future does not drop
/// them, unlike the locals of an async block.
struct PanickingPoll {
  _record: OrderRecord,
}

impl Future for PanickingPoll {
  type Output = ();
  fn poll(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<()> {
    panic!("boom in a hand-written poll");
  }
}

/// The panic branch drops the future itself before it fires the callback, whatever future
/// was boxed.
#[test]
fn cancel_order_panic_in_hand_written_poll_drops_future_before_callback() {
  let log = Arc::new(Mutex::new(Vec::new()));
  let mut task = AsyncRuntimeTask::new(
    Box::pin(PanickingPoll {
      _record: OrderRecord("future dropped", log.clone()),
    }),
    ordering_cancel_callback(&log),
  );
  let mut cx = Context::from_waker(std::task::Waker::noop());
  assert!(Pin::new(&mut task).poll(&mut cx).is_ready());
  assert_eq!(*log.lock().unwrap(), ["future dropped", "callback fired"]);
  drop(task);
  assert_eq!(*log.lock().unwrap(), ["future dropped", "callback fired"]);
}

/// Pending for ever; its `Drop` logs and then panics.
struct PanickingDrop(Arc<Mutex<Vec<&'static str>>>);

impl Future for PanickingDrop {
  type Output = ();
  fn poll(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<()> {
    Poll::Pending
  }
}

impl Drop for PanickingDrop {
  fn drop(&mut self) {
    self.0.lock().unwrap().push("future dropped");
    panic!("boom in the future's Drop");
  }
}

/// A panic from the future's `Drop` neither escapes the cancellation nor skips the callback,
/// on every cancel path, and also when the task drops during an unrelated unwind (where an
/// escaping second panic would abort the test binary).
#[test]
fn cancel_contains_a_panicking_future_drop_and_still_fires_callback() {
  let mut cx = Context::from_waker(std::task::Waker::noop());

  // Drop of a suspended task.
  let log = Arc::new(Mutex::new(Vec::new()));
  let mut task = AsyncRuntimeTask::new(
    Box::pin(PanickingDrop(log.clone())),
    ordering_cancel_callback(&log),
  );
  assert!(Pin::new(&mut task).poll(&mut cx).is_pending());
  assert!(catch_unwind(AssertUnwindSafe(move || drop(task))).is_ok());
  assert_eq!(*log.lock().unwrap(), ["future dropped", "callback fired"]);

  // reject_with.
  let log = Arc::new(Mutex::new(Vec::new()));
  let task = AsyncRuntimeTask::new(
    Box::pin(PanickingDrop(log.clone())),
    ordering_cancel_callback(&log),
  );
  let declined = Error::new(crate::Status::GenericFailure, "declined");
  assert!(catch_unwind(AssertUnwindSafe(move || task.reject_with(declined))).is_ok());
  assert_eq!(*log.lock().unwrap(), ["future dropped", "callback fired"]);

  // Dropped while the thread is already unwinding.
  let log = Arc::new(Mutex::new(Vec::new()));
  let mut task = AsyncRuntimeTask::new(
    Box::pin(PanickingDrop(log.clone())),
    ordering_cancel_callback(&log),
  );
  assert!(Pin::new(&mut task).poll(&mut cx).is_pending());
  let outer = catch_unwind(AssertUnwindSafe(move || {
    let _task = task;
    panic!("outer unwind");
  }))
  .unwrap_err();
  assert_eq!(outer.downcast_ref::<&str>(), Some(&"outer unwind"));
  assert_eq!(*log.lock().unwrap(), ["future dropped", "callback fired"]);
}

#[test]
fn pre_activation_dispatch_starts_backend_before_first_spawn() {
  let registry = AsyncRuntimeRegistry::new();
  let probe = Arc::new(BackendProbe::default());
  assert!(registry
    .try_register(Box::new(MockRuntime::new(&probe)))
    .is_ok());

  // Module-export hooks run with a live Env BEFORE `start_async_runtime`, so a runtime-backed
  // call (`Env::spawn_future`) dispatches before `activate`. The dispatch path
  // (`execute_future_impl`) commits the selection, then must run the start-with-rollback
  // sequence before handing the backend its first task.
  let backend = registry
    .commit_selection(cfg!(feature = "tokio_rt"))
    .expect("custom backend must be selected");
  registry.ensure_started(backend);
  let (_fired, _message, callback) = recording_cancel_callback();
  assert!(backend
    .spawn(AsyncRuntimeTask::new(Box::pin(async {}), callback))
    .is_ok());

  // The backend never observed a spawn without a preceding start …
  assert_eq!(probe.spawn_calls.load(AtomicOrdering::SeqCst), 1);
  assert_eq!(probe.spawns_before_start.load(AtomicOrdering::SeqCst), 0);
  assert_eq!(probe.start_calls.load(AtomicOrdering::SeqCst), 1);

  // … the later first-env activation does not start it a second time …
  assert!(registry.activate());
  assert_eq!(probe.start_calls.load(AtomicOrdering::SeqCst), 1);

  // … and a full teardown/reactivation cycle starts it again.
  assert!(registry.deactivate());
  assert!(registry.activate());
  assert_eq!(probe.start_calls.load(AtomicOrdering::SeqCst), 2);
}

#[test]
fn deactivate_waits_out_inflight_start() {
  /// A backend whose `start()` blocks until the test driver releases it, logging every
  /// lifecycle event in order.
  struct GatedStartRuntime {
    events: Arc<Mutex<Vec<&'static str>>>,
    start_entered: mpsc::Sender<()>,
    release_start: Mutex<mpsc::Receiver<()>>,
  }

  unsafe impl AsyncRuntime for GatedStartRuntime {
    fn spawn(
      &self,
      task: AsyncRuntimeTask,
    ) -> std::result::Result<(), AsyncRuntimeRejection<AsyncRuntimeTask>> {
      futures::executor::block_on(task);
      Ok(())
    }

    fn block_on(&self, future: Pin<&mut dyn Future<Output = ()>>) -> Result<()> {
      futures::executor::block_on(future);
      Ok(())
    }

    fn start(&self) -> Result<()> {
      self.events.lock().unwrap().push("start:enter");
      self
        .start_entered
        .send(())
        .expect("test driver dropped the start-entered channel");
      self
        .release_start
        .lock()
        .unwrap()
        .recv_timeout(HANG_PROTECTION)
        .expect("test driver never released the gated start");
      self.events.lock().unwrap().push("start:exit");
      Ok(())
    }

    fn shutdown(&self) -> Result<()> {
      self.events.lock().unwrap().push("shutdown");
      Ok(())
    }
  }

  let events: Arc<Mutex<Vec<&'static str>>> = Arc::new(Mutex::new(Vec::new()));
  let (start_entered_tx, start_entered_rx) = mpsc::channel();
  let (release_start_tx, release_start_rx) = mpsc::channel();
  let (deactivate_called_tx, deactivate_called_rx) = mpsc::channel();

  let registry = AsyncRuntimeRegistry::new();
  assert!(registry
    .try_register(Box::new(GatedStartRuntime {
      events: events.clone(),
      start_entered: start_entered_tx,
      release_start: Mutex::new(release_start_rx),
    }))
    .is_ok());

  std::thread::scope(|scope| {
    let starter = scope.spawn(|| assert!(registry.activate()));
    // Once `start` signals, the starter holds the lifecycle lock with `start` in flight.
    start_entered_rx
      .recv_timeout(HANG_PROTECTION)
      .expect("start was never entered");

    let stopper = scope.spawn(|| {
      deactivate_called_tx
        .send(())
        .expect("test driver dropped the deactivate-called channel");
      assert!(registry.deactivate());
      events.lock().unwrap().push("deactivate:returned");
    });
    // Wait until the teardown is underway, then let the gated start finish. `deactivate`
    // must wait out the in-flight start: it may run `shutdown` (and return) only after
    // `start` completed.
    deactivate_called_rx
      .recv_timeout(HANG_PROTECTION)
      .expect("deactivate was never called");
    release_start_tx
      .send(())
      .expect("the gated start is no longer waiting for its release");

    starter.join().expect("starter thread panicked");
    stopper.join().expect("stopper thread panicked");
  });

  assert_eq!(
    *events.lock().unwrap(),
    [
      "start:enter",
      "start:exit",
      "shutdown",
      "deactivate:returned"
    ]
  );
}

#[test]
fn completed_teardown_revokes_pending_start_claim() {
  let registry = AsyncRuntimeRegistry::new();
  let probe = Arc::new(BackendProbe::default());
  assert!(registry
    .try_register(Box::new(MockRuntime::new(&probe)))
    .is_ok());

  // A dispatch claimed the start (`Idle → Starting`) but has not taken the lifecycle lock
  // yet …
  registry.lock_state().phase = LifecyclePhase::Starting;
  // … when a teardown runs to completion: `shutdown` returns and the claim is revoked.
  assert!(registry.deactivate());
  assert_eq!(probe.shutdown_calls.load(AtomicOrdering::SeqCst), 1);

  // The claimant resumes. It must NOT start the backend now: `shutdown` already reported
  // quiescence to the (possibly last) environment cleanup, so a start here would create
  // backend resources nobody can stop before Node unloads the image.
  let backend = registry
    .commit_selection(cfg!(feature = "tokio_rt"))
    .expect("custom backend must stay selected");
  registry.run_claimed_start(backend);
  assert_eq!(probe.start_calls.load(AtomicOrdering::SeqCst), 0);

  // The claimant's dispatch then spawns into the stopped backend and gets rejected; the
  // promise settles through the cancellation diagnostic instead.
  let (fired, message, callback) = recording_cancel_callback();
  let rejection = backend
    .spawn(AsyncRuntimeTask::new(Box::pin(async {}), callback))
    .expect_err("a stopped conforming backend must reject the spawn");
  let (task, error) = rejection.into_parts();
  task.reject_with(error);
  assert_eq!(fired.load(AtomicOrdering::SeqCst), 1);
  assert_eq!(
    message.lock().unwrap().as_deref(),
    Some(BACKEND_STOPPED_ERROR)
  );

  // A fresh claim afterwards begins a new cycle and starts the backend again.
  registry.ensure_started(backend);
  assert_eq!(probe.start_calls.load(AtomicOrdering::SeqCst), 1);
}

#[test]
fn start_error_triggers_shutdown_rollback() {
  let registry = AsyncRuntimeRegistry::new();
  let probe = Arc::new(BackendProbe::default());
  assert!(registry
    .try_register(Box::new(MockRuntime::failing_start(&probe)))
    .is_ok());

  // A failing `start` is rolled back through `shutdown`.
  assert!(registry.activate());
  assert_eq!(probe.start_calls.load(AtomicOrdering::SeqCst), 1);
  assert_eq!(probe.shutdown_calls.load(AtomicOrdering::SeqCst), 1);

  // Env teardown still routes to the backend's shutdown hook.
  assert!(registry.deactivate());
  assert_eq!(probe.shutdown_calls.load(AtomicOrdering::SeqCst), 2);
}

#[test]
fn panicking_payload_drop_from_start_is_contained() {
  /// A panic payload whose own `Drop` panics, recording that it ran.
  struct PanickingDropPayload {
    drops: Arc<AtomicUsize>,
  }

  impl Drop for PanickingDropPayload {
    fn drop(&mut self) {
      self.drops.fetch_add(1, AtomicOrdering::SeqCst);
      panic!("panic payload drop");
    }
  }

  /// Panics with the payload above on its first `start()`; starts normally afterwards.
  struct PanicOnFirstStartRuntime {
    probe: Arc<BackendProbe>,
    payload_drops: Arc<AtomicUsize>,
  }

  unsafe impl AsyncRuntime for PanicOnFirstStartRuntime {
    fn spawn(
      &self,
      task: AsyncRuntimeTask,
    ) -> std::result::Result<(), AsyncRuntimeRejection<AsyncRuntimeTask>> {
      futures::executor::block_on(task);
      Ok(())
    }

    fn block_on(&self, future: Pin<&mut dyn Future<Output = ()>>) -> Result<()> {
      futures::executor::block_on(future);
      Ok(())
    }

    fn start(&self) -> Result<()> {
      if self.probe.start_calls.fetch_add(1, AtomicOrdering::SeqCst) == 0 {
        std::panic::panic_any(PanickingDropPayload {
          drops: self.payload_drops.clone(),
        });
      }
      self.probe.running.store(true, AtomicOrdering::SeqCst);
      Ok(())
    }

    fn shutdown(&self) -> Result<()> {
      self.probe.running.store(false, AtomicOrdering::SeqCst);
      self
        .probe
        .shutdown_calls
        .fetch_add(1, AtomicOrdering::SeqCst);
      Ok(())
    }
  }

  let registry = AsyncRuntimeRegistry::new();
  let probe = Arc::new(BackendProbe::default());
  let payload_drops = Arc::new(AtomicUsize::new(0));
  assert!(registry
    .try_register(Box::new(PanicOnFirstStartRuntime {
      probe: probe.clone(),
      payload_drops: payload_drops.clone(),
    }))
    .is_ok());

  // First activation: `start` panics with a payload whose own `Drop` panics. The activate
  // path must contain both panics instead of unwinding out (in production the unwind would
  // escape into extern "C" `napi_register_module_v1` and abort despite the documented
  // rollback).
  let activated = catch_unwind(AssertUnwindSafe(|| registry.activate()))
    .expect("a panicking payload Drop must not unwind out of the activate path");
  assert!(activated);

  // The payload was dropped inside the containment (not leaked wholesale): its panicking
  // `Drop` ran exactly once and the second panic was swallowed.
  assert_eq!(payload_drops.load(AtomicOrdering::SeqCst), 1);
  // The panicking start was rolled back through `shutdown` …
  assert_eq!(probe.start_calls.load(AtomicOrdering::SeqCst), 1);
  assert_eq!(probe.shutdown_calls.load(AtomicOrdering::SeqCst), 1);
  // … and the rollback was recorded: the phase is back to `Idle`, not stuck `Starting`.
  assert!(registry.lock_state().phase == LifecyclePhase::Idle);

  // The registry stays restartable: a fresh cycle claims and runs the start again.
  assert!(registry.activate());
  assert_eq!(probe.start_calls.load(AtomicOrdering::SeqCst), 2);
  assert!(probe.running.load(AtomicOrdering::SeqCst));
}

/// The only test touching the process-global registry (and, in combined builds, the global
/// Tokio compatibility runtime): exercises the public `register_async_runtime` /
/// `try_register_async_runtime` wiring end to end, then a full
/// `start_async_runtime` / `shutdown_async_runtime` re-activation cycle.
#[test]
fn public_registration_flow_is_first_writer_wins() {
  let first_probe = Arc::new(BackendProbe::default());
  let second_probe = Arc::new(BackendProbe::default());

  register_async_runtime(MockRuntime::new(&first_probe));
  assert_eq!(first_probe.shutdown_calls.load(AtomicOrdering::SeqCst), 0);

  let error = try_register_async_runtime(MockRuntime::new(&second_probe))
    .expect_err("duplicate registration must error");
  assert_eq!(error.status, crate::Status::GenericFailure);
  assert_eq!(error.reason, DUPLICATE_RUNTIME_ERROR);
  // The rejected duplicate was retired through its own shutdown.
  assert_eq!(second_probe.shutdown_calls.load(AtomicOrdering::SeqCst), 1);

  // Combined builds: the Tokio compatibility helpers must survive a full environment
  // recreation cycle (shutdown + start) even though the custom backend owns the runtime
  // lifecycle — the drained built-in runtime has to be refilled on re-activation.
  #[cfg(all(
    feature = "tokio_rt",
    any(
      all(target_family = "wasm", tokio_unstable),
      not(target_family = "wasm")
    )
  ))]
  {
    start_async_runtime();
    assert_eq!(first_probe.start_calls.load(AtomicOrdering::SeqCst), 1);

    // A Tokio compatibility helper constructs the built-in runtime lazily, after the
    // custom backend was selected and started.
    let (first_tx, first_rx) = mpsc::channel();
    spawn(async move {
      first_tx.send(()).expect("deliver the first task signal");
    });
    first_rx
      .recv_timeout(HANG_PROTECTION)
      .expect("the first spawned task must run");

    // Last-env teardown: the backend shuts down and the lazily-created Tokio runtime is
    // drained as well.
    shutdown_async_runtime();
    assert_eq!(first_probe.shutdown_calls.load(AtomicOrdering::SeqCst), 1);

    // Environment recreation (worker restart, Electron renderer reload): re-activation
    // must refill the drained Tokio runtime, so the helpers keep working instead of
    // panicking on the empty slot forever.
    start_async_runtime();
    assert_eq!(first_probe.start_calls.load(AtomicOrdering::SeqCst), 2);

    let (second_tx, second_rx) = mpsc::channel();
    spawn(async move {
      second_tx.send(()).expect("deliver the second task signal");
    });
    second_rx
      .recv_timeout(HANG_PROTECTION)
      .expect("a spawn after re-activation must run instead of panicking");

    // Reproduced field failure: after an explicit shutdown drains both halves, the next
    // runtime-backed dispatch — NOT a new env registration — self-heals the idle custom
    // backend through `ensure_started`. The heal must restore the drained Tokio peer too,
    // or the very next Tokio compatibility helper call aborts on the empty slot
    // ("Access tokio runtime failed in within_runtime_if_available").
    shutdown_async_runtime();
    assert_eq!(first_probe.shutdown_calls.load(AtomicOrdering::SeqCst), 2);

    // Mimic the dispatch path (`execute_future_impl`): commit the selection, then
    // self-heal the backend before its first task of the new cycle.
    let backend = ASYNC_RUNTIME_REGISTRY
      .commit_selection(cfg!(feature = "tokio_rt"))
      .expect("custom backend must stay selected");
    ASYNC_RUNTIME_REGISTRY.ensure_started(backend);
    assert_eq!(first_probe.start_calls.load(AtomicOrdering::SeqCst), 3);

    // The healed state is coherent: the helper runs its closure inside a live Tokio
    // runtime context instead of panicking on the drained slot.
    assert!(within_runtime_if_available(|| {
      tokio::runtime::Handle::try_current().is_ok()
    }));
  }
}
