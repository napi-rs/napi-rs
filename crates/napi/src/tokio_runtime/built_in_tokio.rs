use std::future::Future;
#[cfg(any(feature = "async-runtime", target_os = "emscripten"))]
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{LazyLock, OnceLock, RwLock};

use tokio::runtime::Runtime;

#[cfg(napi_emscripten_hosted_tokio)]
use super::emscripten_hosted_tokio::{self, EmscriptenEventLoop};
#[cfg(target_family = "wasm")]
use super::wasm_disposal::{wasm_env_disposing, WASM_ENV_DISPOSING_ERROR};

#[cfg_attr(napi_emscripten_hosted_tokio, allow(dead_code))]
fn create_runtime() -> Runtime {
  // `RT` is process-global and environment teardown joins its worker threads
  // only for a bounded time (see `shutdown_tokio_runtime`), so a worker that is
  // still busy outlives the teardown and its task wakers keep vtable pointers
  // into this addon's image after Node may have unloaded it. Pin the image first.
  #[cfg(not(target_family = "wasm"))]
  crate::bindgen_runtime::retain_current_module_for_unload_safety();

  // Check if we're supposed to use a user-defined runtime
  if IS_USER_DEFINED_RT.get().copied().unwrap_or(false) {
    // Try to take the user-defined runtime if it's still available
    if let Some(user_defined_rt) = USER_DEFINED_RT
      .get()
      .and_then(|rt| rt.write().ok().and_then(|mut rt| rt.take()))
    {
      return user_defined_rt;
    }
    // If the user-defined runtime was already taken, fall back to creating a default runtime
    // This handles the case where the runtime was shutdown and needs to be restarted
  }

  #[cfg(any(
    all(target_family = "wasm", not(target_os = "emscripten"), tokio_unstable),
    not(target_family = "wasm")
  ))]
  {
    let mut builder = tokio::runtime::Builder::new_multi_thread();
    builder.enable_all();
    // A Tokio worker polls tasks other threads spawned or woke and may hold a stale memory size.
    #[cfg(all(tokio_unstable, napi_wasi_threads, not(napi_wasi_no_heap_sync)))]
    builder.on_before_task_poll(|_| crate::on_thread_handoff());
    builder.build().expect("Create tokio runtime failed")
  }
  #[cfg(any(
    all(target_family = "wasm", not(tokio_unstable)),
    target_os = "emscripten"
  ))]
  {
    tokio::runtime::Builder::new_current_thread()
      .enable_all()
      .build()
      .expect("Create tokio runtime failed")
  }
}

/// Whether `RT`'s construction has been observed (set at the top of its initializer, so a
/// `true` here means dereferencing `RT` either finds the runtime or blocks on an in-flight
/// construction — it can never trigger a fresh one). Lets the shutdown paths drain a
/// lazily-created runtime without forcing `RT`'s construction. (`LazyLock::get` would
/// express this directly, but it is stable only since Rust 1.89 and MSRV is 1.88.)
#[cfg(any(feature = "async-runtime", target_os = "emscripten"))]
pub(super) static RT_CONSTRUCTED: AtomicBool = AtomicBool::new(false);

#[cfg_attr(napi_emscripten_hosted_tokio, allow(dead_code))]
pub(super) static RT: LazyLock<RwLock<Option<Runtime>>> = LazyLock::new(|| {
  #[cfg(any(feature = "async-runtime", target_os = "emscripten"))]
  RT_CONSTRUCTED.store(true, Ordering::SeqCst);
  RwLock::new(Some(create_runtime()))
});

/// Create the built-in Tokio runtime if `RT` is empty.
///
/// Check with the read lock first, and take the write lock only when `RT` is empty. Otherwise a
/// module registration in a new `worker_threads` env deadlocks: [`block_on`] holds the read lock
/// while its future waits for that env, and the write lock waits for [`block_on`].
#[cfg_attr(napi_emscripten_hosted_tokio, allow(dead_code))]
pub(super) fn fill_empty_tokio_runtime() {
  if RT.read().map_or(true, |rt| rt.is_none()) {
    if let Ok(mut rt) = RT.write() {
      if rt.is_none() {
        *rt = Some(create_runtime());
      }
    }
  }
}

/// Refill the built-in Tokio runtime's slot after a drain: when a custom backend owns the
/// runtime lifecycle, or on Emscripten where Tokio starts on first use, `shutdown_async_runtime`
/// takes a lazily-created runtime out of `RT`, and every Tokio compatibility helper (`spawn`,
/// `block_on`, `spawn_blocking`, `within_runtime_if_available`) panics on the empty slot until
/// it is refilled. Gated on `RT_CONSTRUCTED` so this never forces a first `LazyLock`
/// construction, preserving the "selecting a custom backend never constructs Tokio" promise.
#[cfg(any(
  feature = "async-runtime",
  all(target_os = "emscripten", not(napi_emscripten_hosted_tokio))
))]
pub(super) fn refill_drained_tokio_runtime() {
  if RT_CONSTRUCTED.load(Ordering::SeqCst) {
    fill_empty_tokio_runtime();
  }
}

pub(super) static USER_DEFINED_RT: OnceLock<RwLock<Option<Runtime>>> = OnceLock::new();

static IS_USER_DEFINED_RT: OnceLock<bool> = OnceLock::new();

/// Create a custom Tokio runtime used by the NAPI-RS.
/// You can control the tokio runtime configuration by yourself.
/// ### Example
/// ```no_run
/// use tokio::runtime::Builder;
/// use napi::create_custom_tokio_runtime;
///
/// #[napi_derive::module_init]
/// fn init() {
///    let rt = Builder::new_multi_thread().enable_all().thread_stack_size(32 * 1024 * 1024).build().unwrap();
///    create_custom_tokio_runtime(rt);
/// }
pub fn create_custom_tokio_runtime(rt: Runtime) {
  // A supplied runtime already owns worker threads by the time it gets here, so
  // pin the image before storing it rather than at first use.
  #[cfg(not(target_family = "wasm"))]
  crate::bindgen_runtime::retain_current_module_for_unload_safety();

  // The experimental hosted loop never uses `RT`, so a custom runtime has no
  // effect there.
  #[cfg(napi_emscripten_hosted_tokio)]
  {
    eprintln!(
      "napi: create_custom_tokio_runtime has no effect with the hosted Tokio event loop on wasm32-unknown-emscripten; use EmscriptenEventLoop::from_builder instead"
    );
    shutdown_tokio_runtime(rt);
  }

  #[cfg(not(napi_emscripten_hosted_tokio))]
  {
    USER_DEFINED_RT.get_or_init(move || RwLock::new(Some(rt)));
    IS_USER_DEFINED_RT.get_or_init(|| true);
  }
}

/// Take the built-in Tokio runtime out of `RT` to shut it down. On Emscripten, Tokio starts on
/// first use, so a runtime that nothing used is not built here only to be shut down; a runtime
/// that `create_custom_tokio_runtime` parked is still taken.
#[cfg(not(napi_emscripten_hosted_tokio))]
pub(super) fn take_built_in_runtime() -> Option<Runtime> {
  #[cfg(target_os = "emscripten")]
  if !RT_CONSTRUCTED.load(Ordering::SeqCst) {
    return USER_DEFINED_RT
      .get()
      .and_then(|rt| rt.write().ok().and_then(|mut rt| rt.take()));
  }
  RT.write().ok().and_then(|mut rt| rt.take())
}

/// How long [`shutdown_tokio_runtime`] waits for the built-in Tokio runtime's threads to exit
/// before it detaches the ones still running.
///
/// Woken idle threads exit right away, so this only has to absorb scheduler latency on a loaded
/// host; it is the worst-case delay a busy `spawn_blocking` closure adds to environment teardown.
/// 100 ms is the value Tokio's own `shutdown_timeout` documentation uses.
#[cfg(not(target_family = "wasm"))]
const TOKIO_SHUTDOWN_JOIN_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(100);

/// Shut a built-in Tokio runtime down, joining its threads for a bounded time.
///
/// `Runtime::shutdown_background` is `shutdown_timeout(0)`: Tokio's blocking pool then drops every
/// thread's `JoinHandle` without joining it, and each drop calls `pthread_detach` on a thread
/// that was just woken to exit. glibc before 2.43 races `pthread_detach` against the exit of its
/// target (Sourceware BZ #19951): the exiting thread can free and unmap its own descriptor
/// after `pthread_detach` has claimed it but before it reads it again, and that read segfaults.
/// That crashed processes at exit from the env cleanup hook (#3591).
///
/// Waiting lets the pool *join* every thread when they all exit within
/// [`TOKIO_SHUTDOWN_JOIN_TIMEOUT`], so none of them is detached. Past the timeout the pool still
/// detaches the rest, which is only racy for a thread exiting at that very moment, not for one
/// that already exited or is still busy. The wait is bounded because the thread running this is
/// the JavaScript thread at environment teardown, which a blocking closure may be waiting on (a
/// threadsafe-function call that is never going to be answered).
///
/// Tokio panics when a runtime is shut down with a non-zero timeout from inside a runtime context
/// (a `block_on` future or a Tokio worker, e.g. an explicit [`shutdown_async_runtime`] made from
/// async code), so that case keeps the non-blocking `shutdown_background`. So does wasm, where
/// the JavaScript thread must not block (see `napi_prepare_wasm_env_cleanup`).
///
/// [`shutdown_async_runtime`]: super::shutdown_async_runtime
pub(super) fn shutdown_tokio_runtime(rt: Runtime) {
  #[cfg(not(target_family = "wasm"))]
  if tokio::runtime::Handle::try_current().is_err() {
    rt.shutdown_timeout(TOKIO_SHUTDOWN_JOIN_TIMEOUT);
    return;
  }
  rt.shutdown_background();
}

/// Refuse a built-in Tokio compatibility helper for the remainder of a wasm environment's
/// disposal.
///
/// [`spawn`], [`block_on`] and [`spawn_blocking`] hand back a `JoinHandle` or the future's own
/// output. Neither can express "declined": a `JoinHandle` cannot be built without a runtime to
/// build it on, and `F::Output` cannot be conjured at all. So unlike an async export — which
/// [`execute_future_impl`] degrades to a promise rejected with [`crate::Status::Cancelled`] — a call
/// made past the barrier has only three possible answers: accept the work, drop it, or panic.
///
/// Accepting it is the bug this exists to close: in a combined `async-runtime` + `tokio_rt`
/// build a custom backend owns the runtime lifecycle, so [`RT`]'s `LazyLock` is typically never
/// forced and `shutdown_async_runtime` has nothing to drain — a helper called after the barrier
/// would *construct a brand-new Tokio runtime* and run work on it, work no threadsafe-function
/// queue entry represents, so `napi_wasm_env_cleanup_pending` reads zero, the drain stops, and
/// `Context.destroy()` arrives with the work still live. Dropping it would silently lose work
/// the caller is holding a handle to. That leaves the panic.
///
/// It is not a new failure mode. Every *other* configuration already panics here: once the
/// barrier's `shutdown_async_runtime` has taken the runtime out of [`RT`], the `.expect` below
/// fires on the empty slot, which is the documented post-`shutdown_async_runtime` behaviour of
/// these helpers. This only makes the one configuration that silently deviated behave like the
/// rest, and replaces "Access tokio runtime failed in spawn" with a message that says what
/// actually happened.
///
/// On WASI a panic aborts to an `unreachable` trap. On Emscripten it unwinds to a thrown error
/// under `#[napi(catch_unwind)]`, and aborts at the `extern "C"` boundary without it. Either way
/// JavaScript sees a thrown error from the offending call — loud, attributable, and
/// exactly what a call that cannot be answered deserves.
///
/// [`execute_future_impl`]: super::execute_future_impl
#[cfg(target_family = "wasm")]
#[cold]
#[inline(never)]
pub(super) fn refuse_tokio_helper_during_wasm_env_disposal(helper: &'static str) -> ! {
  panic!("napi::{helper} cannot run: {WASM_ENV_DISPOSING_ERROR}");
}

/// Spawns a future onto the Tokio runtime.
///
/// Depending on where you use it, you should await or abort the future in your drop function.
/// To avoid undefined behavior and memory corruptions.
///
/// On wasm this panics when called after `napi_prepare_wasm_env_cleanup` rather than accept
/// work the environment is about to destroy.
pub fn spawn<F>(fut: F) -> tokio::task::JoinHandle<F::Output>
where
  F: 'static + Send + Future<Output = ()>,
{
  // Checked before `RT` is touched, because touching it is the problem: reading it forces the
  // `LazyLock`, and in a combined build that has never used a Tokio helper that construction
  // happens *after* the cleanup barrier declared the environment quiescent. See
  // [`WASM_ENV_DISPOSING`].
  #[cfg(all(target_family = "wasm", not(feature = "noop")))]
  if wasm_env_disposing() {
    refuse_tokio_helper_during_wasm_env_disposal("spawn");
  }
  #[cfg(napi_emscripten_hosted_tokio)]
  {
    // `spawn_local` keeps the loop alive until the task ends, so work spawned
    // inside `EmscriptenEventLoop::enter` is not cancelled when the caller
    // drops the loop.
    EmscriptenEventLoop::current().spawn_local(fut)
  }
  #[cfg(not(napi_emscripten_hosted_tokio))]
  RT.read()
    .ok()
    .and_then(|rt| rt.as_ref().map(|rt| rt.spawn(fut)))
    .expect("Access tokio runtime failed in spawn")
}

/// Runs a future to completion
/// This is blocking, meaning that it pauses other execution until the future is complete,
/// only use it when it is absolutely necessary, in other places use async functions instead.
///
/// On wasm this panics when called after `napi_prepare_wasm_env_cleanup` rather than accept
/// work the environment is about to destroy.
pub fn block_on<F: Future>(fut: F) -> F::Output {
  // See the note in [`spawn`]: the check has to precede the first `RT` access.
  #[cfg(all(target_family = "wasm", not(feature = "noop")))]
  if wasm_env_disposing() {
    refuse_tokio_helper_during_wasm_env_disposal("block_on");
  }
  #[cfg(napi_emscripten_hosted_tokio)]
  {
    emscripten_hosted_tokio::block_on(fut)
  }
  #[cfg(not(napi_emscripten_hosted_tokio))]
  RT.read()
    .ok()
    .and_then(|rt| rt.as_ref().map(|rt| rt.block_on(fut)))
    .expect("Access tokio runtime failed in block_on")
}

/// spawn_blocking on the current Tokio runtime.
///
/// On wasm this panics when called after `napi_prepare_wasm_env_cleanup` rather than accept
/// work the environment is about to destroy.
pub fn spawn_blocking<F, R>(func: F) -> tokio::task::JoinHandle<R>
where
  F: FnOnce() -> R + Send + 'static,
  R: Send + 'static,
{
  // See the note in [`spawn`]: the check has to precede the first `RT` access.
  #[cfg(all(target_family = "wasm", not(feature = "noop")))]
  if wasm_env_disposing() {
    refuse_tokio_helper_during_wasm_env_disposal("spawn_blocking");
  }
  // A blocking-pool thread runs a closure another thread built and may hold a stale memory size.
  #[cfg(all(napi_wasi_threads, not(napi_wasi_no_heap_sync)))]
  let func = move || {
    crate::on_thread_handoff();
    func()
  };
  #[cfg(napi_emscripten_hosted_tokio)]
  {
    // Tokio's blocking pool needs threads, which single-threaded Emscripten
    // does not have. Run the closure as a task instead: it blocks the loop
    // while it runs, the same trade-off Tokio makes for its own fs work there.
    EmscriptenEventLoop::current().spawn_local(async move { func() })
  }
  #[cfg(not(napi_emscripten_hosted_tokio))]
  RT.read()
    .ok()
    .and_then(|rt| rt.as_ref().map(|rt| rt.spawn_blocking(func)))
    .expect("Access tokio runtime failed in spawn_blocking")
}

// This function's signature must be kept in sync with the one in lib.rs, otherwise napi
// will fail to compile with the `tokio_rt` feature.
/// If the feature `tokio_rt` has been enabled this will enter the runtime context and
/// then call the provided closure. Otherwise it will just call the provided closure.
///
/// In combined `tokio_rt` + `async-runtime` builds this established helper stays Tokio-backed,
/// so Cargo feature unification cannot silently change its routing.
pub fn within_runtime_if_available<F: FnOnce() -> T, T>(f: F) -> T {
  // Past the wasm environment cleanup barrier the built-in runtime has been drained, and the
  // `.expect` below would abort on the empty slot — a wasm trap that poisons the whole instance,
  // from a synchronous export a disposal-time JavaScript callback is free to call. Run the
  // closure without a runtime context instead; it is the same thing this helper does when no
  // runtime is available at all. See [`WASM_ENV_DISPOSING`].
  #[cfg(all(target_family = "wasm", not(feature = "noop")))]
  if wasm_env_disposing() {
    return f();
  }
  #[cfg(napi_emscripten_hosted_tokio)]
  {
    EmscriptenEventLoop::current().enter(f)
  }
  #[cfg(not(napi_emscripten_hosted_tokio))]
  RT.read()
    .ok()
    .and_then(|rt| {
      rt.as_ref().map(|rt| {
        let rt_guard = rt.enter();
        let ret = f();
        drop(rt_guard);
        ret
      })
    })
    .expect("Access tokio runtime failed in within_runtime_if_available")
}

/// A handle to the built-in Tokio runtime, if it is up. The read guard is released before this
/// returns: a drop run inside the runtime may need the write lock (`shutdown_async_runtime`).
/// In a build that also has `async-runtime`, it never constructs the runtime.
///
/// It never waits for the lock: it runs in an env teardown hook, and a `block_on` on another
/// thread holds a read guard for as long as its future runs, which can wait for a later step of
/// this same teardown. A `shutdown_async_runtime` queued for the write lock behind that guard
/// makes a new reader wait (std's `RwLock` lets a queued writer go first), so a blocking read
/// here deadlocks the worker's teardown and the process. While a writer holds or waits for the
/// lock, the runtime is being shut down: this returns `None`, and the future is dropped with no
/// runtime entered.
#[cfg(not(target_family = "wasm"))]
pub(super) fn built_in_runtime_handle() -> Option<tokio::runtime::Handle> {
  #[cfg(feature = "async-runtime")]
  if !RT_CONSTRUCTED.load(Ordering::SeqCst) {
    return None;
  }
  handle_without_waiting(&RT)
}

/// The handle of the runtime in `rt`, or `None` when there is none or a reader cannot take the
/// lock now. It never waits for the lock (see [`built_in_runtime_handle`]).
#[cfg(not(target_family = "wasm"))]
fn handle_without_waiting(rt: &RwLock<Option<Runtime>>) -> Option<tokio::runtime::Handle> {
  let guard = rt.try_read().ok()?;
  let handle = guard.as_ref().map(|rt| rt.handle().clone());
  drop(guard);
  handle
}

#[cfg(all(test, not(target_family = "wasm")))]
mod teardown_runtime_handle_tests {
  use std::sync::{mpsc, Arc, RwLock};
  use std::time::Duration;

  use super::*;

  /// The env teardown hook reads the runtime handle while a `block_on` on another thread holds a
  /// read guard and a `shutdown_async_runtime` waits for the write lock behind it. The `block_on`
  /// can wait for a later step of that teardown, so a read that queues behind the writer would
  /// deadlock the worker's teardown and the process.
  #[test]
  fn does_not_wait_behind_a_queued_writer() {
    let rt = Arc::new(RwLock::new(Some(
      tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap(),
    )));
    // The `block_on`: it holds a read guard until the test releases it, or for 10 s, so a
    // regression fails the test instead of hanging it.
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let (held_tx, held_rx) = mpsc::channel::<()>();
    let reader = {
      let rt = Arc::clone(&rt);
      std::thread::spawn(move || {
        let _guard = rt.read().unwrap();
        held_tx.send(()).unwrap();
        let _ = release_rx.recv_timeout(Duration::from_secs(10));
      })
    };
    held_rx.recv().unwrap();
    // The `shutdown_async_runtime`: queued for the write lock behind the reader.
    let writer = {
      let rt = Arc::clone(&rt);
      std::thread::spawn(move || drop(rt.write().unwrap().take()))
    };
    let queued_by = std::time::Instant::now() + Duration::from_secs(10);
    while rt.try_read().is_ok() {
      assert!(
        std::time::Instant::now() < queued_by,
        "the writer never queued"
      );
      std::thread::sleep(Duration::from_millis(1));
    }
    // The teardown hook.
    let (done_tx, done_rx) = mpsc::channel();
    let hook = {
      let rt = Arc::clone(&rt);
      std::thread::spawn(move || done_tx.send(handle_without_waiting(&rt).is_some()).unwrap())
    };
    let result = done_rx.recv_timeout(Duration::from_secs(2));
    release_tx.send(()).unwrap();
    reader.join().unwrap();
    writer.join().unwrap();
    hook.join().unwrap();
    assert_eq!(
      result,
      Ok(false),
      "the handle read waited behind the queued writer"
    );
  }
}

#[cfg(all(test, not(target_family = "wasm")))]
mod tokio_shutdown_tests {
  use std::{
    sync::{
      atomic::{AtomicUsize, Ordering as AtomicOrdering},
      mpsc, Arc,
    },
    time::{Duration, Instant},
  };

  use super::*;

  const WORKERS: usize = 4;

  fn counting_runtime(started: &Arc<AtomicUsize>, stopped: &Arc<AtomicUsize>) -> Runtime {
    let (started, stopped) = (Arc::clone(started), Arc::clone(stopped));
    tokio::runtime::Builder::new_multi_thread()
      .worker_threads(WORKERS)
      .enable_all()
      .on_thread_start(move || {
        started.fetch_add(1, AtomicOrdering::SeqCst);
      })
      .on_thread_stop(move || {
        stopped.fetch_add(1, AtomicOrdering::SeqCst);
      })
      .build()
      .unwrap()
  }

  /// #3591: threads that exit within the timeout are joined, never detached, so none of them can
  /// hit the glibc `pthread_detach`-vs-exit race.
  #[test]
  fn shutdown_joins_idle_runtime_threads() {
    let started = Arc::new(AtomicUsize::new(0));
    let stopped = Arc::new(AtomicUsize::new(0));
    let rt = counting_runtime(&started, &stopped);
    rt.block_on(async {});

    let begin = Instant::now();
    shutdown_tokio_runtime(rt);
    // Past the timeout the pool detaches whatever is left, so only a shutdown that returned
    // early proves the join. An overloaded host can miss the window; that is not a failure.
    if begin.elapsed() < TOKIO_SHUTDOWN_JOIN_TIMEOUT {
      assert_eq!(started.load(AtomicOrdering::SeqCst), WORKERS);
      assert_eq!(stopped.load(AtomicOrdering::SeqCst), WORKERS);
    }
  }

  /// A closure that never finishes must not hold environment teardown hostage.
  #[test]
  fn shutdown_is_bounded_by_busy_blocking_task() {
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let (entered_tx, entered_rx) = mpsc::channel::<()>();
    let rt = tokio::runtime::Builder::new_multi_thread()
      .worker_threads(1)
      .build()
      .unwrap();
    rt.spawn_blocking(move || {
      entered_tx.send(()).unwrap();
      let _ = release_rx.recv();
    });
    entered_rx.recv().unwrap();

    let begin = Instant::now();
    shutdown_tokio_runtime(rt);
    let elapsed = begin.elapsed();
    release_tx.send(()).unwrap();
    assert!(elapsed >= TOKIO_SHUTDOWN_JOIN_TIMEOUT, "{elapsed:?}");
    // Hang protection only: the bound is the timeout, plus scheduling slack.
    assert!(elapsed < Duration::from_secs(30), "{elapsed:?}");
  }

  /// Tokio panics on a waiting shutdown from inside a runtime context; that case must fall back
  /// to the non-blocking shutdown.
  #[test]
  fn shutdown_from_runtime_context_does_not_panic() {
    let rt = tokio::runtime::Builder::new_multi_thread()
      .worker_threads(1)
      .build()
      .unwrap();
    let outer = tokio::runtime::Builder::new_current_thread()
      .build()
      .unwrap();
    outer.block_on(async move { shutdown_tokio_runtime(rt) });
  }
}
