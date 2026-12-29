use super::*;

pub(super) static RUNTIME: LazyLock<RuntimeController> = LazyLock::new(RuntimeController::new);

pub fn configure(options: RuntimeOptions) -> Result<(), RuntimeConfigError> {
  RUNTIME.configure(options)
}

pub fn configure_partial(patch: RuntimeOptionsPatch) -> Result<(), RuntimeConfigError> {
  RUNTIME.configure_partial(patch)
}

pub fn configured_options() -> RuntimeOptions {
  RUNTIME.options()
}

/// How many pool threads the runtime will still spawn, for the generated
/// threaded WASI loader: the configured `worker_threads` under MultiThread, 0
/// under CurrentThread (also the wasm default before any configure), and 0
/// once a backend has started; its pool threads already exist. A configure
/// that fails, including one refused because the configuration is frozen,
/// leaves it unchanged.
///
/// The loader reads it after the module registered (and, with
/// `napi.wasm.asyncRuntime`, after every successful `configureAsyncRuntime`)
/// and keeps that many loaded Workers idle in emnapi's reuse pool, so the pool
/// threads the first async call spawns take a Worker that is already booting
/// instead of creating one. It reads an atomic and never takes the runtime
/// state lock: like the other `napi_wasm_*` polls it must not wait on a lock a
/// crashed pool thread may still hold. See the cli's `docs/wasi.md`, "Thread
/// pool preload".
#[cfg(napi_runtime_wasi_threads)]
#[unsafe(no_mangle)]
pub extern "C" fn napi_wasm_runtime_pool_workers() -> u32 {
  RUNTIME.pool_workers()
}

pub fn is_multi_threaded() -> bool {
  RUNTIME.options().flavor == RuntimeFlavor::MultiThread
}

pub fn spawn<F>(future: F) -> JoinHandle<F::Output>
where
  F: Future + Send + 'static,
  F::Output: Send + 'static,
{
  RUNTIME.spawn(future)
}

/// Submit a future without consuming it when the runtime is not accepting work.
///
/// Lifecycle owners can retain the returned future and retry it after
/// [`start`] completes a runtime restart.
///
/// **On a wasm target, prefer this over [`spawn`].** Building the MultiThread
/// pool is lazy and fail-loud: the first async call is what calls
/// `wasi.thread-spawn`, and whether that works is a JavaScript fact the crate
/// cannot observe up front. Here the failure is an `Err` you can act on; the
/// infallible helpers turn it into a panic, which `panic = "abort"` then turns
/// into a dead instance.
pub fn try_spawn<F>(future: F) -> Result<JoinHandle<F::Output>, (RuntimeConfigError, F)>
where
  F: Future + Send + 'static,
  F::Output: Send + 'static,
{
  RUNTIME.try_spawn(future)
}

pub fn try_spawn_detached<F>(future: F) -> Result<(), F>
where
  F: Future<Output = ()> + Send + 'static,
{
  RUNTIME.try_spawn_detached(future)
}

pub fn spawn_detached<F>(future: F)
where
  F: Future<Output = ()> + Send + 'static,
{
  spawn(future).detach();
}

pub fn spawn_blocking<F, T>(function: F) -> JoinHandle<T>
where
  F: FnOnce() -> T + Send + 'static,
  T: Send + 'static,
{
  RUNTIME.spawn_blocking(function)
}

/// Submit blocking work without consuming it when the runtime is not accepting work.
///
/// Lifecycle owners can retain the returned closure and retry it after [`start`]
/// completes a runtime restart.
///
/// **On a wasm target, prefer this over [`spawn_blocking`]** -- see
/// [`try_spawn`] for why.
pub fn try_spawn_blocking<F, T>(function: F) -> Result<JoinHandle<T>, (RuntimeConfigError, F)>
where
  F: FnOnce() -> T + Send + 'static,
  T: Send + 'static,
{
  RUNTIME.try_spawn_blocking(function)
}

pub(super) fn block_on_with_controller<F: Future>(
  controller: &RuntimeController,
  future: F,
) -> F::Output {
  let (backend, registration) = match controller.try_block_on_scope() {
    Ok(scope) => scope,
    Err((error, generation)) => {
      let _rejection = RejectedSubmissionGuard { controller };
      let _drop_context = RejectedSubmissionDropContext::enter();
      let _generation = generation.map(RuntimeGenerationGuard::enter);
      let _ = catch_unwind_contained(|| drop(future));
      panic!("{error}");
    }
  };
  let generation = backend.generation();
  let _registration = registration;
  let _generation = RuntimeGenerationGuard::enter(generation);
  let mut output = None;
  {
    let future = ContainedFuture::new(future, generation);
    let mut erased = std::pin::pin!(async {
      output = Some(future.await);
    });
    let _ = backend.block_on(erased.as_mut());
    // `erased` is destroyed before this scope exits, while the controller's
    // generation work and identity guards are live. `ContainedFuture` keeps a
    // poll panic from becoming a process-aborting double panic if the owned
    // future's destructor also unwinds.
  }
  output.expect("async runtime returned before the future completed")
}

pub fn block_on<F: Future>(future: F) -> F::Output {
  block_on_with_controller(&RUNTIME, future)
}

pub fn block_on_dyn(future: Pin<&mut dyn Future<Output = ()>>) {
  try_block_on_dyn(future).unwrap_or_else(|error| panic!("{error}"));
}

/// Drive a borrowed future without consuming it when admission or shutdown fails.
///
/// **On a wasm target, prefer this over [`block_on`] / [`block_on_dyn`]** --
/// see [`try_spawn`] for why.
///
/// Under [`RuntimeFlavor::MultiThread`] this parks the CALLING thread on
/// `memory.atomic.wait32`, which a browser main thread is forbidden to do
/// (emnapi answers `napi_would_deadlock` there). The threaded wasm artifact is
/// a Node / WebContainer target today; inside a Worker it is fine.
pub fn try_block_on_dyn(
  future: Pin<&mut dyn Future<Output = ()>>,
) -> Result<(), RuntimeConfigError> {
  match RUNTIME.try_block_on(future)? {
    BlockOnOutcome::Completed => Ok(()),
    BlockOnOutcome::Stopped => Err(RuntimeConfigError(
      "the async runtime stopped before block_on completed its future".to_string(),
    )),
  }
}

pub fn start() -> Result<(), RuntimeConfigError> {
  RUNTIME.start()
}

/// Shut the async runtime down: stop accepting work, cancel what is queued,
/// wait for what is running, join the workers.
///
/// Equivalent to [`begin_shutdown`] followed by [`finish_shutdown`], and
/// unchanged in ordering and semantics. It reports the shutdown it performed
/// even when another thread completes that shutdown, or restarts the runtime,
/// between the two halves.
pub fn shutdown() -> Result<(), RuntimeConfigError> {
  RUNTIME.shutdown()
}

/// Phase 1 of a two-phase shutdown. Publishes the stop, closes admission,
/// aborts registered tasks, drops queued work, drain-fires timers and wakes
/// parkers -- and never waits. Never, including for a rejected submission
/// whose destructor is still running on another thread: that wait belongs to
/// [`finish_shutdown`] too.
///
/// `Ok(true)` means the announced stop still owes a wait -- registered work
/// that is still live, or a rejected submission still being destroyed: let
/// the host loop turn, poll [`runtime_work_pending`] until it answers `false`
/// (or a bound expires), then call [`finish_shutdown`]. `Ok(false)` means
/// [`finish_shutdown`] has nothing to wait for.
///
/// For a host that cannot yield inside [`shutdown`] -- on the threaded WASI
/// artifact the call comes from the JS thread, which is also the only thread
/// that can give a running blocking closure the turn it is waiting for.
///
/// Submissions are rejected between the phases, and [`start`] must not be
/// called there: it waits for phase 2 to publish the stop. A second
/// `begin_shutdown` before [`finish_shutdown`] neither waits nor starts a
/// second shutdown; it just re-reports [`runtime_work_pending`]. Calls of the
/// two phases do not have to balance: [`finish_shutdown`] completes the most
/// recently announced stop and is idempotent.
pub fn begin_shutdown() -> Result<bool, RuntimeConfigError> {
  RUNTIME.begin_shutdown()
}

/// Non-blocking poll for the window between [`begin_shutdown`] and
/// [`finish_shutdown`]: `false` means phase 2 will not wait for user work.
///
/// Answers for the running generation when no shutdown is outstanding.
///
/// It never waits for a lock either: when another thread holds one it reads
/// under, it answers `true` and the host polls again on its next turn. That
/// keeps a pool thread that died holding such a lock (a trap on
/// `wasm32-wasip1-threads` unwinds nothing) from parking the polling thread
/// for good.
pub fn runtime_work_pending() -> bool {
  RUNTIME.runtime_work_pending()
}

/// Phase 2 of a two-phase shutdown: wait for the generation to go idle, join
/// the workers and publish the stop.
///
/// Completes the most recently announced stop, whichever thread performs the
/// join, and is idempotent: extra calls, and calls that race another thread
/// completing the same shutdown, answer `Ok(())`. A call that arrives after a
/// [`start`] finds nothing outstanding and is a no-op -- it never stops the
/// generation that restart published. It errors only when no [`begin_shutdown`]
/// has EVER been called on this runtime, and when called from work of the
/// generation being stopped. Calling it while [`runtime_work_pending`] still
/// answers `true` is allowed -- it then blocks, which is what [`shutdown`]
/// does.
pub fn finish_shutdown() -> Result<(), RuntimeConfigError> {
  RUNTIME.finish_shutdown()
}

pub fn reset_metrics() {
  RUNTIME.metrics.reset();
}

pub fn metrics() -> RuntimeMetricsSnapshot {
  let options = RUNTIME.options();
  RUNTIME.metrics.snapshot(&options)
}
