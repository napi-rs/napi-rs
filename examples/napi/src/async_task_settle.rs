use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::thread::sleep;
use std::time::{Duration, Instant};

use napi::{bindgen_prelude::*, AsyncWorkPromise};

// Coverage for how an `AsyncTask` / `Env::spawn` promise settles:
// * a JavaScript exception left pending by the task's own `resolve` used to look like env
//   teardown, so the promise never settled and `finally` never ran;
// * `AsyncWorkPromise::cancel` on a task that already started used to leave the promise pending
//   forever;
// * a worker terminated with tasks still queued or running must drop every task without
//   crashing, and free every promise's settle state (`promise_states_freed`; a
//   `napi_create_promise` deferred settled there is refused and never freed), including the
//   resolving functions of promises whose `then` already ran (`promise_resolvers_released`);
// * the main thread and WASI settle through the deferred; a worker, Electron and the other hosts
//   whose envs can die before the process settle through the thenable;
// * the same for `#[napi] async fn` promises (`JsDeferred`), whose settle comes back through a
//   threadsafe function: a worker terminated with them in flight or queued must free every
//   promise's settle state too;
// * an exception thrown while a `#[napi] async fn` result is converted used to stay pending, so
//   its promise never settled;
// * a `JsDeferred` or an `AsyncTask` whose value converts to an empty handle, or whose rejection
//   napi cannot build, must reject, in a release build too, and must not crash a worker.

static RESOLVE_CALLS: AtomicU32 = AtomicU32::new(0);
static FINALLY_CALLS: AtomicU32 = AtomicU32::new(0);
static TASKS_CREATED: AtomicU32 = AtomicU32::new(0);
static TASKS_DROPPED: AtomicU32 = AtomicU32::new(0);
static SPAWNED_EXECUTING: AtomicBool = AtomicBool::new(false);
static SPAWNED_RELEASED: AtomicBool = AtomicBool::new(false);
static ASYNC_FN_SLEEPS_STARTED: AtomicU32 = AtomicU32::new(0);
static ASYNC_FN_SLEEPS_FINISHED: AtomicU32 = AtomicU32::new(0);
static ASYNC_FN_SLEEPS_DROPPED: AtomicU32 = AtomicU32::new(0);

#[napi(object)]
pub struct AsyncTaskSettleCounters {
  pub resolve_calls: u32,
  pub finally_calls: u32,
  pub created: u32,
  pub dropped: u32,
  /// `AsyncTask` / `Env::spawn` promise settle states freed (resolving functions, or an
  /// outcome kept for them), settled or not.
  pub promise_states_freed: u32,
  /// Pairs of promise resolving functions released, settled or not: the freed states whose
  /// `then` had already run.
  pub promise_resolvers_released: u32,
  /// Promise wrappers compiled: one per env that made a thenable-mode promise.
  pub promise_wrappers_compiled: u32,
  /// Thenable-mode promises made from a deferred, because their env had no promise wrapper.
  pub promise_wrapper_fallbacks: u32,
  /// `#[napi] async fn` (`JsDeferred`) promises made by the promise wrapper, without a deferred.
  /// Their settle states are counted in `promise_states_freed` too.
  pub js_deferred_thenable_created: u32,
  /// Thenable-mode `#[napi] async fn` promises made from a deferred instead.
  pub js_deferred_fallbacks: u32,
  /// `asyncFnSleep` calls whose future started, finished, and was dropped (finished or not).
  pub async_fn_sleeps_started: u32,
  pub async_fn_sleeps_finished: u32,
  pub async_fn_sleeps_dropped: u32,
  /// `JsDeferred`s dropped unsettled and cleaned up at once, inside the drop, on their
  /// JavaScript thread.
  pub js_deferred_abandoned_sync: u32,
  /// `JsDeferred`s dropped unsettled whose cleanup (no rejection) was queued, once it ran.
  pub js_deferred_abandoned_queued: u32,
  /// `JsDeferred`s dropped unsettled whose promise was rejected, once the rejection ran.
  pub js_deferred_abandon_rejected: u32,
}

#[napi]
pub fn async_task_settle_counters() -> AsyncTaskSettleCounters {
  AsyncTaskSettleCounters {
    resolve_calls: RESOLVE_CALLS.load(Ordering::SeqCst),
    finally_calls: FINALLY_CALLS.load(Ordering::SeqCst),
    created: TASKS_CREATED.load(Ordering::SeqCst),
    dropped: TASKS_DROPPED.load(Ordering::SeqCst),
    promise_states_freed: napi::bindgen_prelude::async_task_promise_states_freed() as u32,
    promise_resolvers_released: napi::bindgen_prelude::async_task_promise_resolvers_released()
      as u32,
    promise_wrappers_compiled: napi::bindgen_prelude::async_task_promise_wrappers_compiled() as u32,
    promise_wrapper_fallbacks: napi::bindgen_prelude::async_task_promise_wrapper_fallbacks() as u32,
    js_deferred_thenable_created: napi::bindgen_prelude::js_deferred_thenable_promises_created()
      as u32,
    js_deferred_fallbacks: napi::bindgen_prelude::js_deferred_promise_fallbacks() as u32,
    async_fn_sleeps_started: ASYNC_FN_SLEEPS_STARTED.load(Ordering::SeqCst),
    async_fn_sleeps_finished: ASYNC_FN_SLEEPS_FINISHED.load(Ordering::SeqCst),
    async_fn_sleeps_dropped: ASYNC_FN_SLEEPS_DROPPED.load(Ordering::SeqCst),
    js_deferred_abandoned_sync: napi::js_deferred_abandoned_sync() as u32,
    js_deferred_abandoned_queued: napi::js_deferred_abandoned_queued() as u32,
    js_deferred_abandon_rejected: napi::js_deferred_abandon_rejected() as u32,
  }
}

/// An `async fn` that sleeps `ms` on the async runtime and resolves with `ms`. It counts when its
/// future starts and finishes, so a test can tell that a worker was terminated while it ran.
#[napi]
pub async fn async_fn_sleep(ms: u32) -> u32 {
  struct CountDrop;
  impl Drop for CountDrop {
    fn drop(&mut self) {
      ASYNC_FN_SLEEPS_DROPPED.fetch_add(1, Ordering::SeqCst);
    }
  }
  let _count_drop = CountDrop;
  ASYNC_FN_SLEEPS_STARTED.fetch_add(1, Ordering::SeqCst);
  tokio::time::sleep(Duration::from_millis(ms as u64)).await;
  ASYNC_FN_SLEEPS_FINISHED.fetch_add(1, Ordering::SeqCst);
  ms
}

/// A result whose conversion throws, as a setter run by a `#[napi(object)]` field assignment can.
pub struct ThrowInConversion {
  error: bool,
}

impl ToNapiValue for ThrowInConversion {
  unsafe fn to_napi_value(env: sys::napi_env, val: Self) -> Result<sys::napi_value> {
    let env = Env::from_raw(env);
    // Leaves a JavaScript exception pending, as `ThrowInResolve` does.
    let _ = if val.error {
      env.throw_error("thrown in conversion", None)
    } else {
      env.throw("thrown in conversion")
    };
    Err(Error::from_status(Status::PendingException))
  }
}

/// An `async fn` whose result throws while it is converted (an `Error`, or a string when `error`
/// is false): the promise must reject with what was thrown.
#[napi(ts_return_type = "Promise<void>")]
pub async fn async_fn_throw_in_conversion(error: bool) -> ThrowInConversion {
  ThrowInConversion { error }
}

/// A result whose conversion reports success and gives an empty handle.
pub struct EmptyHandle;

impl TypeName for EmptyHandle {
  fn type_name() -> &'static str {
    "undefined"
  }

  fn value_type() -> ValueType {
    ValueType::Undefined
  }
}

impl ToNapiValue for EmptyHandle {
  unsafe fn to_napi_value(_env: sys::napi_env, _val: Self) -> Result<sys::napi_value> {
    Ok(std::ptr::null_mut())
  }
}

/// Resolves a deferred with a value that has no JavaScript handle: the promise must reject.
#[napi(ts_return_type = "Promise<void>")]
pub fn resolve_deferred_with_empty_handle(env: &Env) -> Result<Object<'_>> {
  let (deferred, promise) = env.create_deferred::<EmptyHandle, fn(Env) -> Result<EmptyHandle>>()?;
  deferred.resolve(|_| Ok(EmptyHandle));
  Ok(promise)
}

/// Rejects a deferred with a message of `length` NUL characters. napi cannot build the rejection
/// when that is longer than a JavaScript string can be. The settle-time callback leaves an
/// exception pending when `callback_throws` is set.
#[napi(ts_return_type = "Promise<void>")]
pub fn reject_deferred_with_long_message(
  env: &Env,
  length: u32,
  callback_throws: bool,
) -> Result<Object<'_>> {
  let (mut deferred, promise) = env.create_deferred::<(), fn(Env) -> Result<()>>()?;
  if callback_throws {
    deferred.set_finalize_callback(Some(Box::new(|env| {
      let _ = Env::from_raw(env).throw_error("thrown by the settle-time callback", None);
    })));
  }
  deferred.reject(error_with_long_message(length));
  Ok(promise)
}

fn error_with_long_message(length: u32) -> Error {
  let mut error = Error::from_status(Status::GenericFailure);
  // Zeroed memory that is only read takes no RAM. `Error::new` would copy it.
  error.reason = String::from_utf8(vec![0; length as usize]).expect("NUL is valid UTF-8");
  error
}

pub struct AsyncTaskUnbuildable {
  message_length: Option<u32>,
}

impl Task for AsyncTaskUnbuildable {
  type Output = ();
  type JsValue = EmptyHandle;

  fn compute(&mut self) -> Result<Self::Output> {
    match self.message_length {
      Some(length) => Err(error_with_long_message(length)),
      None => Ok(()),
    }
  }

  fn resolve(&mut self, _env: Env, _output: Self::Output) -> Result<Self::JsValue> {
    Ok(EmptyHandle)
  }

  fn finally(self, _env: Env) -> Result<()> {
    FINALLY_CALLS.fetch_add(1, Ordering::Relaxed);
    Ok(())
  }
}

/// A task that fails with a message of `message_length` NUL characters (see
/// `rejectDeferredWithLongMessage`), or else resolves with a value that has no JavaScript handle.
/// Its promise must reject.
#[napi(ts_return_type = "Promise<void>")]
pub fn async_task_unbuildable(message_length: Option<u32>) -> AsyncTask<AsyncTaskUnbuildable> {
  AsyncTask::new(AsyncTaskUnbuildable { message_length })
}

/// How this env settles `AsyncTask` promises: `deferred` (main thread, WASI) or `thenable`
/// (workers, Electron).
#[napi(ts_return_type = "'deferred' | 'thenable'")]
pub fn async_task_promise_settle_mode(env: &Env) -> &'static str {
  napi::bindgen_prelude::async_task_promise_settle_mode(env.raw())
}

pub struct ThrowInResolve;

#[napi]
impl Task for ThrowInResolve {
  type Output = u32;
  type JsValue = u32;

  fn compute(&mut self) -> Result<Self::Output> {
    Ok(1)
  }

  fn resolve(&mut self, env: Env, output: Self::Output) -> Result<Self::JsValue> {
    RESOLVE_CALLS.fetch_add(1, Ordering::SeqCst);
    // Leaves a JavaScript exception pending, yet reports success.
    let _ = env.throw_error("thrown inside resolve", None);
    Ok(output)
  }

  fn finally(self, _env: Env) -> Result<()> {
    FINALLY_CALLS.fetch_add(1, Ordering::SeqCst);
    Ok(())
  }
}

/// A task whose `resolve` leaves an exception pending: the promise must reject with it.
#[napi]
pub fn async_task_throw_in_resolve() -> AsyncTask<ThrowInResolve> {
  AsyncTask::new(ThrowInResolve)
}

static ABORT_PROBE_COMPUTES: AtomicU32 = AtomicU32::new(0);

pub struct AbortProbe {
  fail_finally: bool,
}

#[napi]
impl Task for AbortProbe {
  type Output = u32;
  type JsValue = u32;

  fn compute(&mut self) -> Result<Self::Output> {
    ABORT_PROBE_COMPUTES.fetch_add(1, Ordering::SeqCst);
    Ok(1)
  }

  fn resolve(&mut self, _env: Env, output: Self::Output) -> Result<Self::JsValue> {
    Ok(output)
  }

  fn finally(self, _env: Env) -> Result<()> {
    if self.fail_finally {
      return Err(Error::from_reason("finally failed"));
    }
    Ok(())
  }
}

/// A task that counts its `compute` calls and can fail in `finally`. An already aborted `signal`
/// must reject it with `AbortError` without computing, and a failing `finally` must be an
/// uncaught exception whether the signal was aborted or not.
#[napi]
pub fn async_task_abort_probe(signal: AbortSignal, fail_finally: bool) -> AsyncTask<AbortProbe> {
  AsyncTask::with_signal(AbortProbe { fail_finally }, signal)
}

/// How many times an [`async_task_abort_probe`] task has computed in this process.
#[napi]
pub fn async_task_abort_probe_computes() -> u32 {
  ABORT_PROBE_COMPUTES.load(Ordering::SeqCst)
}

/// Like [`async_task_abort_probe`], but calls `before_queue` first: it runs while this function
/// still runs, before the task is queued, so it can abort the signal in that window.
#[napi]
pub fn async_task_abort_probe_after(
  signal: AbortSignal,
  before_queue: Function<(), ()>,
) -> Result<AsyncTask<AbortProbe>> {
  before_queue.call(())?;
  Ok(AsyncTask::with_signal(
    AbortProbe {
      fail_finally: false,
    },
    signal,
  ))
}

static ON_ABORT_CALLS: AtomicU32 = AtomicU32::new(0);

/// Registers a Rust `AbortSignal::on_abort` callback that counts its calls.
#[napi]
pub fn abort_signal_count_on_abort(signal: AbortSignal) {
  signal.on_abort(|| {
    ON_ABORT_CALLS.fetch_add(1, Ordering::SeqCst);
  });
}

/// How many times the callbacks of [`abort_signal_count_on_abort`] have run in this process.
#[napi]
pub fn abort_signal_on_abort_calls() -> u32 {
  ON_ABORT_CALLS.load(Ordering::SeqCst)
}

/// 0: not run yet. 1: the nested callback ran at once. 2: it was stored for later.
static NESTED_ON_ABORT: AtomicU32 = AtomicU32::new(0);

/// `first` and `second` are two conversions of one signal. When it aborts, the callback on
/// `first` registers a callback on `second` and records if that callback ran at once.
#[napi]
pub fn abort_signal_nested_on_abort(first: AbortSignal, second: AbortSignal) {
  NESTED_ON_ABORT.store(0, Ordering::SeqCst);
  first.on_abort(move || {
    let ran = std::rc::Rc::new(std::cell::Cell::new(false));
    let ran_in_cb = ran.clone();
    second.on_abort(move || ran_in_cb.set(true));
    NESTED_ON_ABORT.store(if ran.get() { 1 } else { 2 }, Ordering::SeqCst);
  });
}

/// The state that [`abort_signal_nested_on_abort`] recorded.
#[napi]
pub fn abort_signal_nested_on_abort_state() -> u32 {
  NESTED_ON_ABORT.load(Ordering::SeqCst)
}

/// Registers a Rust `AbortSignal::on_abort` callback that calls `callback`, so JavaScript can
/// convert the same signal again while its abort callbacks run.
#[napi]
pub fn abort_signal_call_on_abort(
  env: Env,
  signal: AbortSignal,
  callback: Function<(), ()>,
) -> Result<()> {
  let callback = callback.create_ref()?;
  signal.on_abort(move || {
    // An exception that `callback` throws stays pending and surfaces from the abort listener.
    let _ = callback.borrow_back(&env).and_then(|cb| cb.call(()));
  });
  Ok(())
}

pub struct SpawnedSignalWhenExecuting(u32);

#[napi]
impl Task for SpawnedSignalWhenExecuting {
  type Output = u32;
  type JsValue = u32;

  fn compute(&mut self) -> Result<Self::Output> {
    SPAWNED_EXECUTING.store(true, Ordering::SeqCst);
    // Runs until JavaScript calls `release()`, so the completion cannot reach the JavaScript
    // thread before the test has tried to cancel. The deadline only keeps a failed test from
    // holding a pool thread forever.
    let deadline = Instant::now() + Duration::from_secs(30);
    while !SPAWNED_RELEASED.load(Ordering::SeqCst) && Instant::now() < deadline {
      sleep(Duration::from_millis(1));
    }
    Ok(self.0)
  }

  fn resolve(&mut self, _env: Env, output: Self::Output) -> Result<Self::JsValue> {
    Ok(output)
  }
}

/// Holds an `Env::spawn` result so JavaScript can wait for `compute` to start before it
/// cancels, and let `compute` finish afterwards.
#[napi]
pub struct SpawnedAsyncTask {
  inner: AsyncWorkPromise<u32>,
}

#[napi]
impl SpawnedAsyncTask {
  /// Whether `compute` has started, so a cancel can no longer take the work.
  #[napi]
  pub fn is_executing(&self) -> bool {
    SPAWNED_EXECUTING.load(Ordering::SeqCst)
  }

  /// Returns whether `AsyncWorkPromise::cancel` succeeded.
  #[napi]
  pub fn cancel(&mut self) -> bool {
    self.inner.cancel().is_ok()
  }

  /// Lets `compute` return.
  #[napi]
  pub fn release(&self) {
    SPAWNED_RELEASED.store(true, Ordering::SeqCst);
  }
}

/// Spawns a task whose `compute` runs until `task.release()` and then resolves with `value`.
/// The promise is handed out here, in the scope that created it: the `napi_value` inside
/// `AsyncWorkPromise` does not outlive it.
#[napi(ts_return_type = "{ promise: Promise<number>, task: SpawnedAsyncTask }")]
pub fn spawn_async_task(env: &Env, value: u32) -> Result<Object<'_>> {
  SPAWNED_EXECUTING.store(false, Ordering::SeqCst);
  SPAWNED_RELEASED.store(false, Ordering::SeqCst);
  let inner = env.spawn(SpawnedSignalWhenExecuting(value))?;
  let mut result = Object::new(env)?;
  result.set("promise", inner.promise_object())?;
  result.set("task", SpawnedAsyncTask { inner })?;
  Ok(result)
}

pub struct CountedTask;

impl Drop for CountedTask {
  fn drop(&mut self) {
    TASKS_DROPPED.fetch_add(1, Ordering::SeqCst);
  }
}

#[napi]
impl Task for CountedTask {
  type Output = u32;
  type JsValue = u32;

  fn compute(&mut self) -> Result<Self::Output> {
    Ok(0)
  }

  fn resolve(&mut self, _env: Env, output: Self::Output) -> Result<Self::JsValue> {
    Ok(output)
  }
}

/// A task that counts its creation and its drop, for the worker-terminate test.
#[napi]
pub fn async_task_counted() -> AsyncTask<CountedTask> {
  TASKS_CREATED.fetch_add(1, Ordering::SeqCst);
  AsyncTask::new(CountedTask)
}
