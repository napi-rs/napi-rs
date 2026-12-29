use super::*;
#[cfg(not(target_family = "wasm"))]
use crate::test_support::run_in_subprocess;

// Three gates in here do not ask whether the build has OS threads, so they are
// not `napi_runtime_os_threads`:
//
// * `#[cfg(not(target_family = "wasm"))]` on a test that re-execs itself:
//   `std::env::current_exe()` is `Unsupported` on WASI.
// * The same gate on a test that asserts that MultiThread is the default
//   flavor: every wasm target defaults to CurrentThread
//   (`RuntimeOptions::default`).
// * `panic = "unwind"` on a test that drives a panic through `catch_unwind`:
//   both WASI targets are `panic = "abort"`, so the panic ends the process and
//   never becomes a `JoinError`. The containment code itself still compiles and
//   runs there.
//
// `napi_runtime_os_threads` is also the gate for a test whose harness spawns a
// `std::thread` although the code under test does not: threadless WASI answers
// with `Os { code: 58, Unsupported }`.

mod configuration;
#[cfg(panic = "unwind")]
mod containment;
mod current_thread_blocking;
mod current_thread_dispatch_failure;
mod current_thread_host_turns;
mod current_thread_publication;
#[cfg(napi_runtime_os_threads)]
mod current_thread_rejected_work;
mod deadlock_detection;
mod generation;
mod host_sleep;
#[cfg(napi_runtime_os_threads)]
mod join_handle;
mod lifecycle;
#[cfg(napi_runtime_os_threads)]
mod lifo_slot;
mod metrics;
#[cfg(napi_runtime_os_threads)]
mod multi_thread_block_on;
#[cfg(napi_runtime_os_threads)]
mod multi_thread_pool;
#[cfg(napi_runtime_os_threads)]
mod owner_lending;
#[cfg(napi_runtime_os_threads)]
mod parked_drivers;
#[cfg(napi_runtime_os_threads)]
mod shutdown;
#[cfg(napi_runtime_os_threads)]
mod task_dependency;
mod task_driver_registry;
mod timer_driver_registry;
#[cfg(napi_runtime_os_threads)]
mod timers;
mod two_phase_shutdown;
#[cfg(target_family = "wasm")]
mod wasi_threads;

thread_local! {
  static CURRENT_THREAD_RECOVERY_HOST_DISPATCHES: std::cell::Cell<usize> =
    const { std::cell::Cell::new(0) };
}

#[cfg(napi_runtime_os_threads)]
struct StopPollProbe {
  polls: Arc<AtomicUsize>,
  first_poll: Option<std::sync::mpsc::Sender<()>>,
}

#[cfg(napi_runtime_os_threads)]
impl Future for StopPollProbe {
  type Output = ();

  fn poll(mut self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<()> {
    self.polls.fetch_add(1, Ordering::SeqCst);
    if let Some(first_poll) = self.first_poll.take() {
      first_poll.send(()).unwrap();
    }
    Poll::Pending
  }
}

#[cfg(napi_runtime_os_threads)]
fn wait_for_generation_parker_to_sleep(stop: &GenerationStop) {
  wait_until("the block_on driver to sleep", || {
    stop
      .parkers
      .lock_unpoisoned()
      .iter()
      .filter_map(Weak::upgrade)
      .any(|parker| parker.state.load(Ordering::SeqCst) == PARKER_SLEEPING)
  });
}

fn accept_current_thread_host_dispatch(_dispatch: u64) -> CurrentThreadHostDispatchResult {
  CurrentThreadHostDispatchResult::Accepted
}

fn count_current_thread_recovery_host_dispatch(_dispatch: u64) -> CurrentThreadHostDispatchResult {
  CURRENT_THREAD_RECOVERY_HOST_DISPATCHES.with(|dispatches| dispatches.set(dispatches.get() + 1));
  CurrentThreadHostDispatchResult::Accepted
}

fn reset_current_thread_recovery_host_dispatches() {
  CURRENT_THREAD_RECOVERY_HOST_DISPATCHES.with(|dispatches| dispatches.set(0));
}

fn current_thread_recovery_host_dispatches() -> usize {
  CURRENT_THREAD_RECOVERY_HOST_DISPATCHES.with(std::cell::Cell::get)
}

fn current_thread_dispatch(executor: &CurrentThreadExecutor) -> u64 {
  let pending = executor.dispatch_pending.load(Ordering::Acquire);
  if pending != 0 {
    return pending;
  }
  let dispatch = next_current_thread_dispatch_id();
  match executor
    .dispatch_pending
    .compare_exchange(0, dispatch, Ordering::AcqRel, Ordering::Acquire)
  {
    Ok(_) => dispatch,
    Err(pending) => pending,
  }
}

fn current_thread_dispatch_failure(dispatch: u64, epoch: u64) -> CurrentThreadTaskDispatchFailure {
  CurrentThreadTaskDispatchFailure { dispatch, epoch }
}

fn controller_current_thread_dispatch(controller: &RuntimeController) -> u64 {
  let executor = controller
    .running_current_thread_executor()
    .expect("the test controller must have a running CurrentThread executor");
  current_thread_dispatch(&executor)
}

#[derive(Default)]
struct ManualCurrentThreadTaskDriver {
  deliveries: Mutex<Vec<CurrentThreadTaskDelivery>>,
}

impl ManualCurrentThreadTaskDriver {
  fn deliveries(&self) -> Vec<CurrentThreadTaskDelivery> {
    self.deliveries.lock().unwrap().clone()
  }
}

impl CurrentThreadTaskDriver for ManualCurrentThreadTaskDriver {
  fn dispatch(&self, delivery: CurrentThreadTaskDelivery) -> bool {
    self.deliveries.lock().unwrap().push(delivery);
    true
  }
}

/// Spins until `condition` holds, to observe executor state (such as registered
/// parkers) without sleeps. The bound is a hang detector, not a latency
/// assertion: a starved CI runner can stall a fresh thread for hundreds of
/// milliseconds.
#[cfg(napi_runtime_os_threads)]
fn wait_until(what: &str, condition: impl Fn() -> bool) {
  let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
  while !condition() {
    assert!(
      std::time::Instant::now() < deadline,
      "timed out waiting for: {what}"
    );
    std::thread::yield_now();
  }
}

/// Joins a harness thread whose assertions have all run, so that only teardown
/// is left: the executor drop (which releases the rayon pool and joins the
/// timekeeper) and TLS destructors. On Windows CI that phase has hung after
/// every assertion had passed, and an unbounded `join` then hangs for the whole
/// CI step. This fails and names the phase instead.
#[cfg(napi_runtime_os_threads)]
fn join_within(what: &str, handle: std::thread::JoinHandle<()>, timeout: Duration) {
  let deadline = std::time::Instant::now() + timeout;
  while !handle.is_finished() {
    assert!(
      std::time::Instant::now() < deadline,
      "thread wedged past its {timeout:?} bound while: {what}"
    );
    std::thread::sleep(Duration::from_millis(10));
  }
  handle.join().unwrap();
}

/// Calls `method` on a thread of its own. The result arrives on the receiver, so
/// the test can bound its wait or show that the call has to wait.
#[cfg(napi_runtime_os_threads)]
fn call_on_thread<T: Send + 'static>(
  controller: &Arc<RuntimeController>,
  method: fn(&RuntimeController) -> T,
) -> (std::sync::mpsc::Receiver<T>, std::thread::JoinHandle<()>) {
  let (result_tx, result_rx) = std::sync::mpsc::channel();
  let controller = Arc::clone(controller);
  let caller = std::thread::spawn(move || result_tx.send(method(&controller)).unwrap());
  (result_rx, caller)
}

/// Runs a test body on a thread of its own, so that a lost wake fails the test
/// after `limit` and does not hang the suite. A panic in `body` goes through.
#[cfg(napi_runtime_os_threads)]
fn run_within<T: Send + 'static>(
  limit: Duration,
  body: impl FnOnce() -> T + Send + 'static,
) -> Result<T, std::sync::mpsc::RecvTimeoutError> {
  let (done_tx, done_rx) = std::sync::mpsc::channel();
  let runner = std::thread::spawn(move || {
    let _ = done_tx.send(body());
  });
  match done_rx.recv_timeout(limit) {
    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
      std::panic::resume_unwind(runner.join().expect_err("only a panic skips the send"))
    }
    result => {
      if result.is_ok() {
        join_within(
          "a finished test body's thread exits",
          runner,
          Duration::from_secs(30),
        );
      }
      result
    }
  }
}

fn current_thread_options(thread_name_prefix: &str) -> RuntimeOptions {
  RuntimeOptions {
    flavor: RuntimeFlavor::CurrentThread,
    worker_threads: 1,
    max_blocking_tasks: 1,
    thread_name_prefix: thread_name_prefix.to_string(),
    park_deadline: None,
    drain_linger: DEFAULT_DRAIN_LINGER,
  }
}

/// Raw options: only `validate()` clamps the two counts, and
/// `MultiThreadExecutor::new` takes them as they are.
fn multi_thread_options(
  thread_name_prefix: &str,
  worker_threads: usize,
  max_blocking_tasks: usize,
) -> RuntimeOptions {
  RuntimeOptions {
    flavor: RuntimeFlavor::MultiThread,
    worker_threads,
    max_blocking_tasks,
    thread_name_prefix: thread_name_prefix.to_string(),
    park_deadline: None,
    drain_linger: DEFAULT_DRAIN_LINGER,
  }
}

fn current_thread_controller(thread_name_prefix: &str) -> RuntimeController {
  let controller = RuntimeController::new();
  controller
    .configure(current_thread_options(thread_name_prefix))
    .expect("CurrentThread test configuration must be accepted");
  controller
}

#[cfg(napi_runtime_os_threads)]
fn multi_thread_controller(
  thread_name_prefix: &str,
  worker_threads: usize,
  max_blocking_tasks: usize,
) -> RuntimeController {
  let controller = RuntimeController::new();
  controller
    .configure(multi_thread_options(
      thread_name_prefix,
      worker_threads,
      max_blocking_tasks,
    ))
    .expect("MultiThread test configuration must be accepted");
  controller
}

/// Never completes and never wakes anyone, so its driver parks for good.
struct NeverReady;
impl Future for NeverReady {
  type Output = ();
  fn poll(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<()> {
    Poll::Pending
  }
}

/// Only counts its wakes, to poll a raw `Sleep` without an executor.
struct CountingWake(AtomicUsize);
impl std::task::Wake for CountingWake {
  fn wake(self: Arc<Self>) {
    self.0.fetch_add(1, Ordering::SeqCst);
  }
}

/// One armed stub timer: the latest waker plus a cancellation flag.
type StubTimerCell = Arc<(Mutex<Waker>, AtomicBool)>;

/// Records `register` and `cancel` calls, keeps the latest waker for each timer
/// id as the binding does, and never fires on its own. The test controls
/// `live`: a killed stub stands for a driver whose napi env was torn down.
struct ManualStubDriver {
  live: AtomicBool,
  registers: Mutex<Vec<(TimerId, Instant)>>,
  cancels: Mutex<Vec<TimerId>>,
  pending: Mutex<FxHashMap<TimerId, Waker>>,
  swept: AtomicBool,
}

impl ManualStubDriver {
  fn new() -> Arc<Self> {
    Arc::new(Self {
      live: AtomicBool::new(true),
      registers: Mutex::new(Vec::new()),
      cancels: Mutex::new(Vec::new()),
      pending: Mutex::new(FxHashMap::default()),
      swept: AtomicBool::new(false),
    })
  }

  fn kill(&self) {
    self.live.store(false, Ordering::SeqCst);
  }
}

impl TimerDriver for ManualStubDriver {
  fn register(&self, id: TimerId, deadline: Instant, waker: Waker) {
    self.registers.lock().unwrap().push((id, deadline));
    self.pending.lock().unwrap().insert(id, waker);
  }

  fn cancel(&self, id: TimerId) {
    self.cancels.lock().unwrap().push(id);
    self.pending.lock().unwrap().remove(&id);
  }

  fn is_live(&self) -> bool {
    self.live.load(Ordering::SeqCst)
  }

  fn on_swept(&self) {
    // As the binding does: take the pending map and wake every sleep armed
    // here, so that it polls again onto the next live registrant.
    self.swept.store(true, Ordering::SeqCst);
    let wakers: Vec<Waker> = self
      .pending
      .lock()
      .unwrap()
      .drain()
      .map(|(_, w)| w)
      .collect();
    for waker in wakers {
      waker.wake();
    }
  }
}

struct PanickingCancelDropTimerDriver {
  cancels: Arc<AtomicUsize>,
  drops: Arc<AtomicUsize>,
}

impl TimerDriver for PanickingCancelDropTimerDriver {
  fn register(&self, _id: TimerId, _deadline: Instant, _waker: Waker) {}

  fn cancel(&self, _id: TimerId) {
    self.cancels.fetch_add(1, Ordering::SeqCst);
    panic!("intentional timer-driver cancel panic");
  }
}

impl Drop for PanickingCancelDropTimerDriver {
  fn drop(&mut self) {
    self.drops.fetch_add(1, Ordering::SeqCst);
    panic!("intentional timer-driver destructor panic");
  }
}

/// Wakes itself on every poll until `stop` is set.
struct HotFuture {
  stop: Arc<AtomicBool>,
}

impl Future for HotFuture {
  type Output = ();

  fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
    if self.stop.load(Ordering::SeqCst) {
      Poll::Ready(())
    } else {
      cx.waker().wake_by_ref();
      Poll::Pending
    }
  }
}

/// Wakes itself on every poll, `remaining` times.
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

/// Its destructor reports on `entered` and then waits for `release`. As a future
/// it never completes.
struct BlockingDrop {
  entered: std::sync::mpsc::Sender<()>,
  release: std::sync::mpsc::Receiver<()>,
}

impl Future for BlockingDrop {
  type Output = ();

  fn poll(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<()> {
    Poll::Pending
  }
}

impl Drop for BlockingDrop {
  fn drop(&mut self) {
    self.entered.send(()).unwrap();
    self.release.recv().unwrap();
  }
}

/// Reports the generation that destroys it, and what a shutdown from there does.
struct ReentrantPayload {
  controller: Arc<RuntimeController>,
  result: std::sync::mpsc::Sender<(Option<u64>, Result<(), RuntimeConfigError>)>,
}

impl Drop for ReentrantPayload {
  fn drop(&mut self) {
    let generation = ACTIVE_RUNTIME_GENERATION.with(std::cell::Cell::get);
    let shutdown = self.controller.shutdown();
    self.result.send((generation, shutdown)).unwrap();
  }
}

/// Panics in its destructor, with a payload whose own destructor reports.
struct PanicPayloadOnDrop(Option<ReentrantPayload>);

impl Drop for PanicPayloadOnDrop {
  fn drop(&mut self) {
    std::panic::panic_any(self.0.take().expect("the result must panic only once"));
  }
}

#[track_caller]
fn assert_registry_empty(registry: &CurrentThreadTaskDriverRegistry) {
  let state = registry.state.lock_unpoisoned();
  assert!(state.entries.is_empty());
  assert!(state.dispatches.is_empty());
}

#[track_caller]
fn assert_stopped(controller: &RuntimeController) {
  let state = controller.state.lock_unpoisoned();
  assert!(matches!(&state.lifecycle, RuntimeLifecycle::Stopped));
  assert!(state.draining.is_none());
}

type TestHook = std::thread::LocalKey<std::cell::RefCell<Option<Box<dyn FnOnce()>>>>;

/// Makes `hook` report on `reached` and then wait for `release`. Hooks are
/// thread-local: call this on the thread that runs into the hook.
fn pause_at(
  hook: &'static TestHook,
  reached: std::sync::mpsc::Sender<()>,
  release: std::sync::mpsc::Receiver<()>,
) {
  hook.set(Some(Box::new(move || {
    reached.send(()).unwrap();
    release.recv().unwrap();
  })));
}

/// The two executors, for `task_on` and `spawn_on`.
trait ScheduleRunnable: Send + Sync + 'static {
  fn schedule_runnable(self: &Arc<Self>, runnable: Runnable);
}

impl ScheduleRunnable for CurrentThreadExecutor {
  fn schedule_runnable(self: &Arc<Self>, runnable: Runnable) {
    self.schedule(runnable);
  }
}

#[cfg(napi_runtime_os_threads)]
impl ScheduleRunnable for MultiThreadExecutor {
  fn schedule_runnable(self: &Arc<Self>, runnable: Runnable) {
    self.schedule(runnable);
  }
}

/// A task whose wakes schedule it on `executor`; the caller schedules it first.
fn task_on<E, F>(executor: &Arc<E>, future: F) -> (Runnable, async_task::Task<F::Output>)
where
  E: ScheduleRunnable,
  F: Future + Send + 'static,
  F::Output: Send + 'static,
{
  let scheduler = Arc::clone(executor);
  async_task::spawn(future, move |runnable| {
    scheduler.schedule_runnable(runnable)
  })
}

fn spawn_on<E, F>(executor: &Arc<E>, future: F) -> async_task::Task<F::Output>
where
  E: ScheduleRunnable,
  F: Future + Send + 'static,
  F::Output: Send + 'static,
{
  let (runnable, task) = task_on(executor, future);
  executor.schedule_runnable(runnable);
  task
}

/// Spawns `future` as registered work, so that its `GenerationWorkGuard` counts in
/// `backend.work`.
fn spawn_accepted<F>(
  backend: &RuntimeBackend,
  metrics: &Arc<RuntimeMetrics>,
  future: F,
) -> JoinHandle<F::Output>
where
  F: Future + Send + 'static,
  F::Output: Send + 'static,
{
  let registration = backend
    .work
    .try_register_async()
    .expect("the backend must accept work");
  spawn_registered(backend, Arc::clone(metrics), future, registration)
}

type HostDispatch = fn(u64) -> CurrentThreadHostDispatchResult;

fn current_thread_executor(
  task_dispatch: HostDispatch,
) -> (Arc<CurrentThreadExecutor>, Arc<RuntimeMetrics>) {
  let metrics = Arc::new(RuntimeMetrics::default());
  let executor = CurrentThreadExecutor::with_task_dispatch(Arc::clone(&metrics), task_dispatch);
  (Arc::new(executor), metrics)
}

/// `current_thread_executor` with a driver registry of the test's own.
fn current_thread_executor_on(
  task_drivers: &'static CurrentThreadTaskDriverRegistry,
  task_dispatch: HostDispatch,
) -> (Arc<CurrentThreadExecutor>, Arc<RuntimeMetrics>) {
  let metrics = Arc::new(RuntimeMetrics::default());
  let executor = CurrentThreadExecutor::with_task_dispatch_registry(
    Arc::clone(&metrics),
    task_dispatch,
    task_drivers,
  );
  (Arc::new(executor), metrics)
}

#[cfg(napi_runtime_os_threads)]
fn multi_thread_executor(
  thread_name_prefix: &str,
  worker_threads: usize,
  max_blocking_tasks: usize,
) -> Arc<MultiThreadExecutor> {
  multi_thread_executor_with(&multi_thread_options(
    thread_name_prefix,
    worker_threads,
    max_blocking_tasks,
  ))
}

#[cfg(napi_runtime_os_threads)]
fn park_deadline_executor(
  thread_name_prefix: &str,
  worker_threads: usize,
  max_blocking_tasks: usize,
  park_deadline: Duration,
) -> Arc<MultiThreadExecutor> {
  multi_thread_executor_with(&RuntimeOptions {
    park_deadline: Some(park_deadline),
    ..multi_thread_options(thread_name_prefix, worker_threads, max_blocking_tasks)
  })
}

#[cfg(napi_runtime_os_threads)]
fn multi_thread_executor_with(options: &RuntimeOptions) -> Arc<MultiThreadExecutor> {
  Arc::new(MultiThreadExecutor::new(options, Arc::new(RuntimeMetrics::default())).unwrap())
}

#[cfg(napi_runtime_os_threads)]
fn heap_sleep(executor: &Arc<MultiThreadExecutor>, deadline: Instant) -> Sleep {
  // The MultiThread arm never touches the driver registry; empty is fine.
  make_sleep(
    &RuntimeBackend::from_executor(RuntimeExecutor::MultiThread(Arc::clone(executor))),
    &Arc::new(TimerDriverRegistry::default()),
    deadline,
  )
}
