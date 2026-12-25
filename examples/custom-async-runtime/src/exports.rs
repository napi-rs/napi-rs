use std::{
  future::Future,
  pin::Pin,
  sync::atomic::{AtomicUsize, Ordering},
  task::{Context, Poll},
};
#[cfg(not(target_family = "wasm"))]
use std::{
  path::Path,
  sync::{Arc, Mutex},
  task::Waker,
  thread,
  time::{Duration, Instant},
};

use napi::bindgen_prelude::{
  shutdown_async_runtime, start_async_runtime, AsyncGenerator, Buffer, Env, Error, JsValue,
  PromiseRaw, Result, Status, Unknown,
};
use napi_derive::napi;

#[cfg(any(not(target_family = "wasm"), custom_runtime_wasi_threads))]
use crate::runtime::lock;
#[cfg(not(target_family = "wasm"))]
use crate::runtime::RUNTIME_STATE;
use crate::runtime::{load, runtime_state, state, BACKEND_IDENTITY, ENTERED_ON_THREAD};

struct YieldOnce {
  yielded: bool,
}

impl Future for YieldOnce {
  type Output = ();

  fn poll(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Self::Output> {
    if self.yielded {
      Poll::Ready(())
    } else {
      self.yielded = true;
      context.waker().wake_by_ref();
      Poll::Pending
    }
  }
}

fn yield_once() -> YieldOnce {
  YieldOnce { yielded: false }
}

#[napi(object)]
pub struct RuntimeMetrics {
  #[napi(js_name = "backendIdentity")]
  pub backend_identity: String,
  #[napi(js_name = "tokioRuntimeEnabled")]
  pub tokio_runtime_enabled: bool,
  #[napi(js_name = "moduleInitCalls")]
  pub module_init_calls: u32,
  #[napi(js_name = "runtimeRegistrationCalls")]
  pub runtime_registration_calls: u32,
  #[napi(js_name = "backendDropCalls")]
  pub backend_drop_calls: u32,
  #[napi(js_name = "startCalls")]
  pub start_calls: u32,
  #[napi(js_name = "shutdownCalls")]
  pub shutdown_calls: u32,
  #[napi(js_name = "enterCalls")]
  pub enter_calls: u32,
  #[napi(js_name = "exitCalls")]
  pub exit_calls: u32,
  #[napi(js_name = "activeGuards")]
  pub active_guards: u32,
  #[napi(js_name = "spawnCalls")]
  pub spawn_calls: u32,
  #[napi(js_name = "synchronousSpawnCompletions")]
  pub synchronous_spawn_completions: u32,
  #[napi(js_name = "spawnBlockingCalls")]
  pub spawn_blocking_calls: u32,
  #[napi(js_name = "wakeCalls")]
  pub wake_calls: u32,
  #[napi(js_name = "taskPolls")]
  pub task_polls: u32,
  #[napi(js_name = "completedTasks")]
  pub completed_tasks: u32,
  #[napi(js_name = "blockOnCalls")]
  pub block_on_calls: u32,
  #[napi(js_name = "blockOnPolls")]
  pub block_on_polls: u32,
  #[napi(js_name = "shutdownProbeStarts")]
  pub shutdown_probe_starts: u32,
  #[napi(js_name = "shutdownProbeStops")]
  pub shutdown_probe_stops: u32,
  #[napi(js_name = "shutdownProbeActive")]
  pub shutdown_probe_active: bool,
}

#[napi]
pub fn get_runtime_metrics() -> RuntimeMetrics {
  let state = state();
  RuntimeMetrics {
    backend_identity: BACKEND_IDENTITY
      .get()
      .expect("Custom async runtime backend identity was not initialized")
      .clone(),
    tokio_runtime_enabled: cfg!(feature = "tokio-rt"),
    module_init_calls: load(&state.module_init_calls),
    runtime_registration_calls: load(&state.runtime_registration_calls),
    backend_drop_calls: load(&state.backend_drop_calls),
    start_calls: load(&state.start_calls),
    shutdown_calls: load(&state.shutdown_calls),
    enter_calls: load(&state.enter_calls),
    exit_calls: load(&state.exit_calls),
    active_guards: load(&state.active_guards),
    spawn_calls: load(&state.spawn_calls),
    synchronous_spawn_completions: load(&state.synchronous_spawn_completions),
    spawn_blocking_calls: load(&state.spawn_blocking_calls),
    wake_calls: load(&state.wake_calls),
    task_polls: load(&state.task_polls),
    completed_tasks: load(&state.completed_tasks),
    block_on_calls: load(&state.block_on_calls),
    block_on_polls: load(&state.block_on_polls),
    #[cfg(all(feature = "tokio-rt", not(target_family = "wasm")))]
    shutdown_probe_starts: load(&state.shutdown_probe_starts),
    #[cfg(not(all(feature = "tokio-rt", not(target_family = "wasm"))))]
    shutdown_probe_starts: 0,
    #[cfg(all(feature = "tokio-rt", not(target_family = "wasm")))]
    shutdown_probe_stops: load(&state.shutdown_probe_stops),
    #[cfg(not(all(feature = "tokio-rt", not(target_family = "wasm"))))]
    shutdown_probe_stops: 0,
    #[cfg(all(feature = "tokio-rt", not(target_family = "wasm")))]
    shutdown_probe_active: state.shutdown_probe_active.load(Ordering::Acquire),
    #[cfg(not(all(feature = "tokio-rt", not(target_family = "wasm"))))]
    shutdown_probe_active: false,
  }
}

#[napi]
pub async fn async_double(value: u32) -> u32 {
  yield_once().await;
  value * 2
}

#[napi]
pub async fn async_error() -> Result<()> {
  yield_once().await;
  Err(Error::new(
    Status::GenericFailure,
    "custom runtime async error",
  ))
}

#[napi]
pub async fn async_panic() {
  yield_once().await;
  panic!("custom runtime async panic");
}

#[napi]
pub async fn async_panic_string(value: u32) {
  yield_once().await;
  // Panics with a formatted `String` payload (not a `&'static str`), exercising the
  // `downcast_ref::<String>()` fallback in the async-runtime reject path.
  panic!("custom runtime async string panic: {}", value);
}

#[napi]
pub async fn async_never() {
  std::future::pending::<()>().await;
}

static ISSUE3748_DROPS_IN_CONTEXT: AtomicUsize = AtomicUsize::new(0);
static ISSUE3748_DROPS_WITHOUT_CONTEXT: AtomicUsize = AtomicUsize::new(0);

/// napi-rs#3748: like a pooled connection that returns to its pool on drop, this needs the
/// backend's context (its `enter` guard) on the thread that drops it.
struct NeedsContextOnDrop;

impl Drop for NeedsContextOnDrop {
  fn drop(&mut self) {
    if ENTERED_ON_THREAD.with(std::cell::Cell::get) > 0 {
      ISSUE3748_DROPS_IN_CONTEXT.fetch_add(1, Ordering::Relaxed);
    } else {
      ISSUE3748_DROPS_WITHOUT_CONTEXT.fetch_add(1, Ordering::Relaxed);
    }
  }
}

/// napi-rs#3748: a worker terminated while `wait_needing_context_on_drop` is pending drops its
/// future from the env teardown, on the worker's JavaScript thread.
#[napi]
pub struct Issue3748CustomHolder {
  value: u32,
}

#[napi]
impl Issue3748CustomHolder {
  #[napi(constructor)]
  pub fn new(value: u32) -> Self {
    Self { value }
  }

  /// Pending for ever, holding a value whose drop needs the backend's context.
  #[napi]
  pub async fn wait_needing_context_on_drop(&self) -> u32 {
    let _conn = NeedsContextOnDrop;
    std::future::pending::<()>().await;
    self.value
  }
}

#[napi(object)]
pub struct Issue3748CustomDrops {
  pub in_context: u32,
  pub without_context: u32,
}

#[napi]
pub fn issue3748_custom_drops() -> Issue3748CustomDrops {
  Issue3748CustomDrops {
    in_context: load(&ISSUE3748_DROPS_IN_CONTEXT),
    without_context: load(&ISSUE3748_DROPS_WITHOUT_CONTEXT),
  }
}

#[napi]
pub fn test_buffer() -> Buffer {
  Buffer::from(vec![0, 1, 255])
}

#[napi(async_iterator)]
pub struct RuntimeAsyncIterator {
  current: u32,
  max: u32,
  pending_first: bool,
}

#[napi]
impl AsyncGenerator for RuntimeAsyncIterator {
  type Yield = u32;
  type Next = ();
  type Return = ();

  #[allow(clippy::manual_async_fn)]
  fn next(
    &mut self,
    _value: Option<Self::Next>,
  ) -> impl Future<Output = Result<Option<Self::Yield>>> + Send + 'static {
    let current = self.current;
    self.current += 1;
    let max = self.max;
    let pending = self.pending_first && current == 0;
    async move {
      if pending {
        std::future::pending::<()>().await;
      } else {
        yield_once().await;
      }
      Ok((current < max).then_some(current))
    }
  }

  fn catch(
    &mut self,
    _env: Env,
    value: Unknown,
  ) -> impl Future<Output = Result<Option<Self::Yield>>> + Send + 'static {
    let result = value.coerce_to_string().map(|_| None);
    async move { result }
  }
}

#[napi]
impl RuntimeAsyncIterator {
  #[napi(constructor)]
  pub fn new(max: Option<u32>, pending_first: Option<bool>) -> Self {
    Self {
      current: 0,
      max: max.unwrap_or(3),
      pending_first: pending_first.unwrap_or(false),
    }
  }
}

// napi-rs#3608: this example builds with `napi4` natively, where `#[napi]`
// objects carry no type tag. A factory called with another class as `this`
// wraps its value onto an object of that class, whose methods and `&T`
// arguments must then reject it instead of reading the value as their type.
#[napi]
pub struct Issue3608Holder {
  payload: Vec<u8>,
}

#[napi]
impl Issue3608Holder {
  #[napi(factory)]
  pub fn create() -> Self {
    Self {
      payload: vec![1, 2, 3],
    }
  }

  #[napi]
  pub fn payload_len(&self) -> u32 {
    self.payload.len() as u32
  }
}

#[napi]
pub struct Issue3608Other {
  value: f64,
}

#[napi]
impl Issue3608Other {
  #[napi(constructor)]
  pub fn new(value: f64) -> Self {
    Self { value }
  }

  #[napi]
  pub fn value(&self) -> f64 {
    self.value
  }
}

#[napi]
pub fn issue3608_other_value(other: &Issue3608Other) -> f64 {
  other.value
}

#[cfg(not(target_family = "wasm"))]
static EXTERNALLY_RETAINED_TASK_WAKER: Mutex<Option<Waker>> = Mutex::new(None);

#[cfg(not(target_family = "wasm"))]
struct RetainTaskWaker;

#[cfg(not(target_family = "wasm"))]
impl Future for RetainTaskWaker {
  type Output = ();

  fn poll(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Self::Output> {
    *lock(&EXTERNALLY_RETAINED_TASK_WAKER) = Some(context.waker().clone());
    Poll::Pending
  }
}

#[cfg(not(target_family = "wasm"))]
#[napi]
pub async fn retain_task_waker() {
  RetainTaskWaker.await;
}

#[napi]
pub fn reject_next_spawn() {
  state().reject_next_spawn.store(true, Ordering::Release);
}

/// Make the next `spawn` hand its task to a background worker thread that parks it until
/// shutdown, instead of registering it with the inline scheduler.
///
/// Only the threaded WASI build has such a thread; it is the only configuration of this example
/// in which a task's cancellation can land on a thread that is not the JavaScript thread.
#[cfg(all(target_family = "wasm", custom_runtime_wasi_threads))]
#[napi]
pub fn park_next_spawn_on_worker() {
  state()
    .park_next_spawn_on_worker
    .store(true, Ordering::Release);
}

/// How many tasks the parked-task worker thread currently owns.
///
/// A test polls this so it destroys the environment only once the hand-off has really happened.
#[cfg(all(target_family = "wasm", custom_runtime_wasi_threads))]
#[napi]
pub fn parked_tasks_on_worker() -> u32 {
  lock(&state().parked_tasks).holding as u32
}

/// Make the parked-task worker wait for [`release_parked_worker`] before it finishes, even
/// after the shutdown has been published.
///
/// Turns that worker into work that cannot complete without a JavaScript turn — the case the
/// two-phase wasm environment cleanup exists for. The runtime's `shutdown` joins that thread,
/// so with a single-call teardown the JavaScript thread blocks inside the join while the only
/// call that could release it would have to come from that same thread.
#[cfg(all(target_family = "wasm", custom_runtime_wasi_threads))]
#[napi]
pub fn hold_parked_worker_until_released() {
  lock(&state().parked_tasks).hold_until_released = true;
}

/// Let a held parked-task worker finish.
///
/// Called from JavaScript between `napi_prepare_wasm_env_cleanup_begin` and `…_finish`, which
/// is only reachable at all because the loader yields real event-loop turns there.
#[cfg(all(target_family = "wasm", custom_runtime_wasi_threads))]
#[napi]
pub fn release_parked_worker() {
  let state = state();
  lock(&state.parked_tasks).hold_until_released = false;
  state.parked_tasks_ready.notify_all();
}

#[napi]
pub fn reject_next_blocking_spawn() {
  state()
    .reject_next_blocking_spawn
    .store(true, Ordering::Release);
}

#[cfg(not(target_family = "wasm"))]
#[napi]
pub fn defer_next_spawn_drain() {
  state()
    .defer_next_spawn_drain
    .store(true, Ordering::Release);
}

#[cfg(not(target_family = "wasm"))]
#[napi]
pub fn defer_next_task_wake() {
  state().defer_next_task_wake.store(true, Ordering::Release);
}

#[cfg(not(target_family = "wasm"))]
#[napi]
pub fn drain_runtime_tasks() {
  RUNTIME_STATE
    .get()
    .expect("Custom async runtime was not initialized")
    .drain();
}

#[napi]
pub fn spawn_future<'env>(env: &'env Env, value: u32) -> Result<PromiseRaw<'env, u32>> {
  env.spawn_future(async move {
    yield_once().await;
    Ok(value + 1)
  })
}

#[napi(async_runtime)]
pub fn runtime_context_is_active() -> bool {
  state().active_guards.load(Ordering::Relaxed) > 0
}

#[napi(async_runtime)]
pub fn runtime_context_add(value: u32) -> u32 {
  #[cfg(not(feature = "tokio-rt"))]
  assert!(state().active_guards.load(Ordering::Relaxed) > 0);
  value + 1
}

#[napi]
pub fn block_on_value(value: u32) -> Result<u32> {
  let state = runtime_state();
  if !state.accepting.load(Ordering::Acquire) {
    return Err(Error::new(
      Status::GenericFailure,
      "custom async runtime is not running",
    ));
  }
  let result = std::cell::Cell::new(None);
  let mut future = std::pin::pin!(async {
    yield_once().await;
    result.set(Some(value + 1));
  });
  state.drive_block_on(future.as_mut() as Pin<&mut dyn Future<Output = ()>>)?;
  result.take().ok_or_else(|| {
    Error::new(
      Status::GenericFailure,
      "custom runtime block_on returned before the future completed",
    )
  })
}

#[napi]
pub fn spawn_blocking_value(value: u32) -> Result<u32> {
  let (sender, receiver) = std::sync::mpsc::channel();
  runtime_state()
    .submit_backend_blocking(Box::new(move || {
      let _ = sender.send(value + 1);
    }))
    .map_err(|rejection| rejection.into_parts().1)?;
  receiver
    .recv_timeout(std::time::Duration::from_secs(10))
    .map_err(|error| {
      Error::new(
        Status::GenericFailure,
        format!("custom runtime blocking work did not complete: {error}"),
      )
    })
}

/// Drive one of napi's built-in Tokio compatibility helpers from a **synchronous** export.
///
/// A combined `async-runtime` + `tokio_rt` build keeps `napi::spawn`, `napi::block_on` and
/// `napi::spawn_blocking` Tokio-backed even though a custom backend owns the runtime
/// lifecycle, so the built-in `RT` slot is never constructed. That is the configuration in
/// which the wasm cleanup barrier's `shutdown_async_runtime` has nothing to drain — and a
/// synchronous export reached from a JavaScript callback during the loader's drain could
/// therefore construct a brand-new Tokio runtime *after* the barrier declared the
/// environment quiescent.
///
/// Compiled only when `tokio-rt` is on, which is exactly when the helpers exist.
#[cfg(feature = "tokio-rt")]
#[napi]
pub fn tokio_helper_probe(kind: String) -> Result<u32> {
  match kind.as_str() {
    "spawn" => {
      drop(napi::bindgen_prelude::spawn(async {}));
      Ok(1)
    }
    "block_on" => Ok(napi::bindgen_prelude::block_on(async { 2 })),
    "spawn_blocking" => {
      drop(napi::bindgen_prelude::spawn_blocking(|| ()));
      Ok(3)
    }
    other => Err(Error::new(
      Status::InvalidArg,
      format!("unknown tokio helper probe: {other}"),
    )),
  }
}

#[cfg(not(target_family = "wasm"))]
#[napi(object)]
pub struct BlockingThreadProbe {
  #[napi(js_name = "ranOffCallerThread")]
  pub ran_off_caller_thread: bool,
  #[napi(js_name = "observedTimerRelease")]
  pub observed_timer_release: bool,
}

#[cfg(not(target_family = "wasm"))]
#[derive(Default)]
struct BlockingProbeShared {
  result: Mutex<Option<(bool, bool)>>,
  waker: Mutex<Option<Waker>>,
}

#[cfg(not(target_family = "wasm"))]
struct BlockingProbeFuture {
  shared: Arc<BlockingProbeShared>,
}

#[cfg(not(target_family = "wasm"))]
impl Future for BlockingProbeFuture {
  type Output = (bool, bool);

  fn poll(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Self::Output> {
    if let Some(result) = lock(&self.shared.result).take() {
      return Poll::Ready(result);
    }
    *lock(&self.shared.waker) = Some(context.waker().clone());
    if let Some(result) = lock(&self.shared.result).take() {
      return Poll::Ready(result);
    }
    Poll::Pending
  }
}

#[cfg(not(target_family = "wasm"))]
#[napi]
pub async fn probe_blocking_thread(release_path: String) -> Result<BlockingThreadProbe> {
  let caller_thread = thread::current().id();
  let shared = Arc::new(BlockingProbeShared::default());
  let shared_in_work = Arc::clone(&shared);
  runtime_state()
    .submit_backend_blocking(Box::new(move || {
      let result = (
        thread::current().id() != caller_thread,
        wait_for_file_timeout(Path::new(&release_path), Duration::from_secs(5)),
      );
      *lock(&shared_in_work.result) = Some(result);
      if let Some(waker) = lock(&shared_in_work.waker).take() {
        waker.wake();
      }
    }))
    .map_err(|rejection| rejection.into_parts().1)?;
  let (ran_off_caller_thread, observed_timer_release) = BlockingProbeFuture { shared }.await;
  Ok(BlockingThreadProbe {
    ran_off_caller_thread,
    observed_timer_release,
  })
}

#[cfg(not(target_family = "wasm"))]
fn wait_for_file_timeout(path: &Path, timeout: Duration) -> bool {
  let deadline = Instant::now() + timeout;
  while !path.exists() {
    if Instant::now() >= deadline {
      return false;
    }
    thread::sleep(Duration::from_millis(5));
  }
  true
}

#[napi]
pub fn start_runtime() {
  start_async_runtime();
}

#[napi]
pub fn shutdown_runtime() {
  shutdown_async_runtime();
}

#[napi]
pub fn is_wasm() -> bool {
  cfg!(target_family = "wasm")
}
