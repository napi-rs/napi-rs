use std::ptr;
#[cfg(not(target_family = "wasm"))]
use std::sync::{atomic::AtomicU8, PoisonError};
use std::{
  marker::PhantomData,
  sync::{
    atomic::{AtomicBool, AtomicUsize, Ordering},
    Arc, Mutex, RwLock,
  },
};

#[cfg(not(target_family = "wasm"))]
use crate::check_status;
use crate::{
  bindgen_runtime::{Object, ToNapiValue},
  sys, Env, Error, Result,
};

#[cfg(not(target_family = "wasm"))]
mod abandon;
mod handle;
mod settle;
#[cfg(feature = "deferred_trace")]
mod trace;
#[cfg(target_family = "wasm")]
mod wasm_barrier;

#[cfg(all(
  not(target_family = "wasm"),
  not(feature = "noop"),
  any(feature = "tokio_rt", feature = "async-runtime")
))]
use abandon::ORIGIN_TASK;
#[cfg(all(
  not(target_family = "wasm"),
  not(feature = "noop"),
  feature = "tokio_rt"
))]
use abandon::ORIGIN_TASK_RETURNED;
#[cfg(not(target_family = "wasm"))]
use abandon::{
  abandon_action, abandon_on_js_thread, queue_abandon, release_unqueued_count, AbandonAction,
  QueueAbandon, ORIGIN_USER,
};
#[cfg(not(target_family = "wasm"))]
use handle::deferred_env_teardown_cb;
#[cfg(all(
  any(feature = "tokio_rt", feature = "async-runtime"),
  not(feature = "noop"),
  not(target_family = "wasm")
))]
pub(crate) use handle::CancelOnTeardown;
use handle::{js_deferred_new_raw, DeferredHandle, DeferredHookData};
#[cfg(any(target_family = "wasm", doc))]
use settle::settle_deferred;
use settle::{napi_resolve_deferred, DeferredData, Outcome, SettleTarget};
#[cfg(feature = "deferred_trace")]
use trace::DeferredTrace;
#[cfg(all(
  target_family = "wasm",
  not(feature = "noop"),
  feature = "async-runtime"
))]
pub(crate) use wasm_barrier::in_wasm_env_cleanup;
#[cfg(all(target_family = "wasm", not(feature = "noop")))]
pub(crate) use wasm_barrier::pending_deferred_settles;
#[cfg(all(
  target_family = "wasm",
  not(feature = "noop"),
  any(feature = "tokio_rt", feature = "async-runtime")
))]
pub(crate) use wasm_barrier::{
  enter_wasm_env_cleanup_barrier, leave_wasm_env_cleanup_barrier, reset_wasm_env_cleanup_barrier,
};
#[cfg(target_family = "wasm")]
use wasm_barrier::{
  release_pending_deferred_settle, settles_synchronously, PENDING_DEFERRED_SETTLES,
};

/// The rejection message of a promise whose task was dropped before it completed: a `#[napi]
/// async fn`, `Env::spawn_future` or `AsyncBlock` task dropped by a runtime shutdown, or a task a
/// custom `AsyncRuntime` backend cancelled. The code is `GenericFailure` in both cases.
#[cfg(any(
  not(target_family = "wasm"),
  all(feature = "async-runtime", not(feature = "noop"))
))]
pub(crate) const TASK_CANCELLED_ERROR: &str = "task was cancelled before completion";

/// `JsDeferred`s dropped unsettled and cleaned up at once, inside the `Drop`, on their own
/// JavaScript thread. Read through [`js_deferred_abandoned_sync`].
static ABANDONED_SYNC: AtomicUsize = AtomicUsize::new(0);
/// `JsDeferred`s dropped unsettled whose cleanup (no rejection) was queued to the JavaScript
/// thread, counted when it runs there. Read through [`js_deferred_abandoned_queued`].
static ABANDONED_QUEUED: AtomicUsize = AtomicUsize::new(0);
/// `JsDeferred`s dropped unsettled whose promise was rejected, counted when the rejecting call
/// runs on the JavaScript thread. Read through [`js_deferred_abandon_rejected`].
static ABANDON_REJECTED: AtomicUsize = AtomicUsize::new(0);

/// How many `JsDeferred`s dropped unsettled were cleaned up synchronously, inside their `Drop`,
/// on their own JavaScript thread (their promise stays pending). Always 0 on wasm.
///
/// Introspection hook for napi-rs' own tests. No stability guarantee.
#[doc(hidden)]
pub fn js_deferred_abandoned_sync() -> usize {
  ABANDONED_SYNC.load(Ordering::Relaxed)
}

/// How many `JsDeferred`s dropped unsettled had their cleanup queued to the JavaScript thread
/// without a rejection (their promise stays pending), counted when it ran. Always 0 on wasm.
///
/// Introspection hook for napi-rs' own tests. No stability guarantee.
#[doc(hidden)]
pub fn js_deferred_abandoned_queued() -> usize {
  ABANDONED_QUEUED.load(Ordering::Relaxed)
}

/// How many `JsDeferred`s dropped unsettled had their promise rejected, counted when the
/// rejection ran on the JavaScript thread. Always 0 on wasm.
///
/// Introspection hook for napi-rs' own tests. No stability guarantee.
#[doc(hidden)]
pub fn js_deferred_abandon_rejected() -> usize {
  ABANDON_REJECTED.load(Ordering::Relaxed)
}

/// A `napi_handle_scope` held for the duration of a settle that the host is not dispatching.
///
/// The threadsafe-function dispatch opens one around the callback; a settle delivered straight
/// out of `napi_prepare_wasm_env_cleanup` has to open its own, because that export is entered
/// from JavaScript as a bare wasm function with no napi machinery around it. On native, the
/// cleanup of a `JsDeferred` dropped on its JavaScript thread opens one too: that `Drop` can run
/// outside any napi callback (an env cleanup hook, where Node has no `HandleScope` and aborts
/// the process on the first handle made without one; a thread-local destructor).
struct DeferredHandleScope {
  env: sys::napi_env,
  scope: sys::napi_handle_scope,
}

impl DeferredHandleScope {
  fn open(env: sys::napi_env) -> Option<Self> {
    let mut scope = ptr::null_mut();
    let status = unsafe { sys::napi_open_handle_scope(env, &mut scope) };
    // Not on native: there this runs inside a `Drop`, which must not panic, and a caller that
    // gets `None` makes no handle.
    #[cfg(target_family = "wasm")]
    debug_assert!(
      status == sys::Status::napi_ok,
      "Open handle scope in JsDeferred failed"
    );
    (status == sys::Status::napi_ok).then_some(Self { env, scope })
  }
}

impl Drop for DeferredHandleScope {
  fn drop(&mut self) {
    let status = unsafe { sys::napi_close_handle_scope(self.env, self.scope) };
    debug_assert!(
      status == sys::Status::napi_ok,
      "Close handle scope in JsDeferred failed"
    );
  }
}

pub(crate) type FinalizeCallback = Arc<RwLock<Option<Box<dyn FnOnce(sys::napi_env)>>>>;

/// The settling side of a promise ([`Env::create_deferred`], `#[napi] async fn`,
/// `Env::spawn_future`), which any thread may resolve or reject once. The settle goes back to
/// the env's JavaScript thread through a threadsafe function.
///
/// How the promise is made depends on the env (see `crate::async_work::promise`):
///
/// * On the main thread of Node and Bun, and on wasm, with `napi_create_promise`, as before
///   #3689. A promise still pending when such an env is torn down (process exit) leaks its 16 B
///   deferred.
/// * Everywhere else (workers, Electron and NW.js renderers, Bun on Windows, Deno), by a small
///   per-env JavaScript function, so no `napi_deferred` exists. A promise still pending, or a
///   settle still queued, when the env is torn down leaves nothing behind: env teardown frees its
///   state. This costs about 0.5 to 1.3 µs (about 10%) more JavaScript-thread CPU per
///   `async fn` call in a worker (release builds, Node 20 to 26), and is observable:
///   * one extra microtask job right after the promise is made, and one extra
///     `async_hooks` / `v8.promiseHooks` `before`/`after` pair for the promise (standard for a
///     promise resolved with a thenable);
///   * a settle that comes back before that job ran (only inside a nested event loop) is kept,
///     and settles the promise at the next microtask checkpoint;
///   * the env's first such promise may pick the env's settle mode (it reads
///     `process.versions`, once) and compiles the function (`napi_run_script`: one anonymous
///     script in the inspector);
///   * near the stack limit, calling that function can throw where `napi_create_promise` did
///     not. The exception is cleared and that one promise is made with `napi_create_promise`,
///     which keeps the old 16 B leak if its env is torn down before it settles. So does every
///     promise of an env that has no registration record of this addon, or whose host blocks
///     the compile.
///
/// Dropping every clone without settling (native targets):
///
/// * The promise of a `#[napi] async fn`, `Env::spawn_future`, `Env::spawn_future_with_callback`
///   or `AsyncBlock` is **rejected** when its task is dropped before it completed, for example
///   by a runtime shutdown:
///   `Error("task was cancelled before completion")`, `code` `GenericFailure` (what a custom
///   `AsyncRuntime` backend that cancels a task already did).
/// * A deferred of [`Env::create_deferred`] dropped on **another thread** was sent away, so its
///   promise went to JavaScript: it is **rejected** with
///   `Error("JsDeferred was dropped without being settled")`, `code` `GenericFailure`.
/// * A deferred of [`Env::create_deferred`] dropped on **its own JavaScript thread** (the common
///   case: `let (d, p) = env.create_deferred()?; step()?;` returns the error, so the promise never
///   reaches JavaScript) is **cleaned up at once**, inside the `Drop`, before control returns to
///   JavaScript: the threadsafe function is released, the trace reference and the thenable slot
///   are freed. In deferred mode (the main thread of Node and Bun) the `napi_deferred` is freed
///   too, by resolving it with an inert thenable (one extra microtask job and `async_hooks`
///   `before`/`after` pair, as in thenable mode). The promise is not rejected: it stays pending
///   for ever, held by nothing, so it and its awaiters can be collected. With a JavaScript
///   exception pending in deferred mode, the cleanup is queued to the JavaScript thread instead,
///   and the exception is left untouched.
///
/// A rejection is built and delivered on the JavaScript thread; with `deferred_trace` its stack
/// is the JavaScript caller that made the promise. Limits:
///
/// * A deferred of [`Env::create_deferred`] dropped on its own JavaScript thread is cleaned up
///   silently and stays pending **even when JavaScript already holds its promise**: dropped in a
///   later call, after its promise was handed to a JavaScript callback, or after it was sent to
///   another thread and came back (dropped inside a threadsafe-function callback or another
///   deferred's resolver). Settle it explicitly when JavaScript may await it.
/// * A deferred of [`Env::create_deferred`] dropped on another thread is rejected **even when its
///   promise never reached JavaScript** (a `?` after the deferred was sent away). Nothing handles
///   that rejection: Node reports an unhandled rejection, which ends the process with exit code
///   1 on the main thread and emits `'error'` on a worker (Bun does the same). Settle it
///   explicitly instead of dropping it.
/// * `Env::spawn_future`, `Env::spawn_future_with_callback` and `AsyncBlockBuilder::build` give
///   the promise to the Rust caller. A caller that drops it instead of returning it to JavaScript
///   leaves a promise that nothing can handle: when its task is dropped (or fails), the rejection
///   is unhandled, with the same result as above.
/// * In deferred mode the cleanup on the JavaScript thread calls `napi_resolve_deferred` inside
///   the `Drop`, so an `async_hooks` / `v8.promiseHooks` callback can run JavaScript there.
/// * On wasm, dropping does nothing, as before, also for the task of an `async fn` dropped by a
///   runtime shutdown: its promise stays pending.
///
/// A deferred that is neither settled nor dropped (for example one passed to `mem::forget`) still
/// holds its threadsafe function, so the event loop of its thread stays alive: the process or the
/// worker does not exit on its own. Only an end of the env from outside releases it. In a worker
/// (`worker.terminate()`, `process.exit()` in the worker, or the parent exiting) the env cleanup
/// hook releases the threadsafe function, and only the memory the leaked value owns stays
/// allocated. `process.exit()` on the main thread runs no env cleanup hooks: the process ends and
/// the operating system takes the memory back.
///
/// The settle-time callback (see [`JsDeferred::set_finalize_callback`]) does not run then, not
/// even when the promise is rejected: it is dropped without running, as before, by the last
/// holder of its slot (normally the thread that drops the last clone). Nothing user-owned travels
/// to the JavaScript thread with the abandon (a rejection carries only a tag),
/// because a host may never deliver it (Deno does not run the env cleanup hooks of a busy worker
/// that is terminated, and then accepts the call but never runs it).
///
/// A `#[napi] async fn` roots each of its `&T` arguments in its borrow scope. When the task is
/// dropped unsettled (runtime shutdown, a dropped future), dropping the settle-time callback hands
/// those roots to the env's custom-GC handle, which deletes them on the JavaScript thread, so the
/// values can be collected (on wasm the instance of an abandoned async `&self` method was still
/// seen alive after that; not investigated). Known limit: output of `napi-derive` older than this
/// release keeps one extra reference per argument that only the settle deletes; dropped
/// unsettled, it is never deleted and keeps its value alive until the env is torn down.
pub struct JsDeferred<Data: ToNapiValue, Resolver: FnOnce(Env) -> Result<Data>> {
  /// Everything a settle or an abandon needs, and the drop duty. Not generic, so dropping a
  /// `JsDeferred` never needs `Data` or `Resolver` to be alive (no drop-check constraint on them).
  inner: DeferredInner,
  /// What the threadsafe-function callback would otherwise receive as `env`. Kept so a settle
  /// made on the owning thread *inside* the wasm environment cleanup barrier can reach the
  /// promise directly, without the host's macrotask dispatch. wasm only: every other target
  /// settles through the queue exclusively.
  #[cfg(target_family = "wasm")]
  env: sys::napi_env,
  #[cfg(target_family = "wasm")]
  owner_thread: std::thread::ThreadId,
  _data: PhantomData<Data>,
  _resolver: PhantomData<Resolver>,
}

// `JsDeferred` is public and was `UnwindSafe` and `RefUnwindSafe` in napi 3.16.3. Removing an
// auto trait is a breaking change, so fail the build if a new field removes them again.
const _: fn() = || {
  fn assert_unwind_safe<T: std::panic::UnwindSafe + std::panic::RefUnwindSafe>() {}
  assert_unwind_safe::<JsDeferred<u32, fn(Env) -> Result<u32>>>();
};

// A trick to send the resolver into the `panic` handler
// Do not use clone in the other place besides the `fn execute_tokio_future`
impl<Data: ToNapiValue, Resolver: FnOnce(Env) -> Result<Data>> Clone
  for JsDeferred<Data, Resolver>
{
  fn clone(&self) -> Self {
    Self {
      inner: self.inner.clone(),
      #[cfg(target_family = "wasm")]
      env: self.env,
      #[cfg(target_family = "wasm")]
      owner_thread: self.owner_thread,
      _data: PhantomData,
      _resolver: PhantomData,
    }
  }
}

unsafe impl<Data: ToNapiValue, Resolver: FnOnce(Env) -> Result<Data>> Send
  for JsDeferred<Data, Resolver>
{
}

impl<Data: ToNapiValue, Resolver: FnOnce(Env) -> Result<Data>> JsDeferred<Data, Resolver> {
  /// A user deferred ([`Env::create_deferred`]): napi-rs cannot see whether its promise reaches
  /// JavaScript (see the type docs for what a drop does).
  pub(crate) fn new(env: &Env) -> Result<(Self, Object<'_>)> {
    #[cfg(not(target_family = "wasm"))]
    return Self::new_with_origin(env, ORIGIN_USER);
    #[cfg(target_family = "wasm")]
    Self::new_with_origin(env)
  }

  /// The deferred of a task whose promise napi-rs hands to JavaScript (`#[napi] async fn`,
  /// `Env::spawn_future`, `AsyncBlock`). Dropped unsettled on another thread, or on its own
  /// thread after [`Self::mark_returned`], its promise is rejected.
  #[cfg(all(
    not(feature = "noop"),
    any(feature = "tokio_rt", feature = "async-runtime")
  ))]
  pub(crate) fn new_task(env: &Env) -> Result<(Self, Object<'_>)> {
    #[cfg(not(target_family = "wasm"))]
    return Self::new_with_origin(env, ORIGIN_TASK);
    #[cfg(target_family = "wasm")]
    Self::new_with_origin(env)
  }

  /// Marks the promise of a [`Self::new_task`] deferred as handed to JavaScript: from now on, a
  /// drop on the JavaScript thread rejects it too (a `current_thread` runtime shut down on the
  /// JavaScript thread drops its tasks there). One `Relaxed` store. Nothing on wasm, where a
  /// dropped deferred does nothing. Gated like its only caller, the Tokio spawn in
  /// `execute_erased_future`.
  #[cfg(all(
    not(feature = "noop"),
    feature = "tokio_rt",
    any(not(target_family = "wasm"), tokio_unstable)
  ))]
  pub(crate) fn mark_returned(&self) {
    #[cfg(not(target_family = "wasm"))]
    self
      .inner
      .handle
      .origin
      .store(ORIGIN_TASK_RETURNED, Ordering::Relaxed);
  }

  /// Has the env teardown hook of this deferred cancel `task` (see [`CancelOnTeardown`]). For
  /// the task of a generated `#[napi] async fn` call only, on the JavaScript thread.
  #[cfg(all(
    not(feature = "noop"),
    not(target_family = "wasm"),
    any(feature = "tokio_rt", feature = "async-runtime")
  ))]
  pub(crate) fn cancel_on_teardown(&self, task: Arc<dyn CancelOnTeardown>) {
    let _ = self
      .inner
      .handle
      .teardown_cancel
      .set(std::panic::AssertUnwindSafe(task));
  }

  fn new_with_origin(
    env: &Env,
    #[cfg(not(target_family = "wasm"))] origin: u8,
  ) -> Result<(Self, Object<'_>)> {
    let handle = Arc::new(DeferredHandle {
      pending_tsfn: Mutex::new(None),
      #[cfg(not(target_family = "wasm"))]
      owners: AtomicUsize::new(1),
      #[cfg(not(target_family = "wasm"))]
      env: env.0,
      #[cfg(not(target_family = "wasm"))]
      owner_thread: std::thread::current().id(),
      #[cfg(not(target_family = "wasm"))]
      origin: AtomicU8::new(origin),
      #[cfg(not(target_family = "wasm"))]
      teardown_cancel: std::sync::OnceLock::new(),
    });
    let hook_data_ptr = Box::into_raw(Box::new(DeferredHookData {
      handle: handle.clone(),
      hook_registered: AtomicBool::new(false),
    }));

    let (tsfn, target, promise) = match js_deferred_new_raw(
      env,
      Some(napi_resolve_deferred::<Data, Resolver>),
      hook_data_ptr.cast(),
    ) {
      Ok(created) => created,
      Err(err) => {
        drop(unsafe { Box::from_raw(hook_data_ptr) });
        return Err(err);
      }
    };
    *handle
      .pending_tsfn
      .lock()
      .expect("JsDeferred pending lock failed") = Some(tsfn);

    // Pre-abort the threadsafe function when the environment tears down, before Node finalizes
    // it: a deferred settled from a foreign thread after (or while) its env tears down (e.g. a
    // future resolving after a worker thread terminated, see napi-rs#2460) would otherwise call
    // into a freed threadsafe function. Node registers the threadsafe function's own teardown as
    // a cleanup hook at creation, and hooks run in reverse registration order, so this hook runs
    // before Node finalizes the threadsafe function.
    #[cfg(not(target_family = "wasm"))]
    {
      if let Err(err) = check_status!(
        unsafe {
          sys::napi_add_env_cleanup_hook(
            env.0,
            Some(deferred_env_teardown_cb),
            hook_data_ptr.cast(),
          )
        },
        "Register env cleanup hook in JsDeferred failed"
      ) {
        // The tsfn exists but no teardown hook guards it yet. Release it so it cannot keep the loop
        // alive; its finalize callback owns the boxed `DeferredHookData`, frees it, and — seeing
        // `hook_registered == false` — skips the unregister. Do NOT free the box here: that would
        // double-free against the finalize callback. No `JsDeferred` exists yet, so no `Drop` runs.
        if let Some(tsfn) = handle
          .pending_tsfn
          .lock()
          .expect("JsDeferred pending lock failed")
          .take()
        {
          unsafe {
            sys::napi_release_threadsafe_function(tsfn, sys::ThreadsafeFunctionReleaseMode::abort)
          };
        }
        // The promise is never handed out.
        target.release(env.0);
        return Err(err);
      }
      unsafe { &*hook_data_ptr }
        .hook_registered
        .store(true, Ordering::Release);
    }

    // Create the trace ref LAST, after every fallible step. `DeferredTrace` has no `Drop` (its
    // `napi_ref` is deleted by hand when the promise settles), so building it before a step that can
    // still fail would leak that ref on the error path. On its own failure there is no trace ref yet
    // to leak, and we release the still-`Some` tsfn so it cannot strand the loop either — its
    // finalize still frees the boxed `DeferredHookData`, so (as above) we must not free it here.
    #[cfg(feature = "deferred_trace")]
    let trace = match DeferredTrace::new(env.0) {
      // Thenable mode: the slot keeps the reference, so the env-teardown sweep deletes it if the
      // settle never comes back.
      Ok(trace) => match target {
        SettleTarget::Thenable(promise) if promise.set_extra(env.0, trace.0) => None,
        _ => Some(trace),
      },
      Err(err) => {
        if let Some(tsfn) = handle
          .pending_tsfn
          .lock()
          .expect("JsDeferred pending lock failed")
          .take()
        {
          unsafe {
            sys::napi_release_threadsafe_function(tsfn, sys::ThreadsafeFunctionReleaseMode::abort)
          };
        }
        target.release(env.0);
        return Err(err);
      }
    };

    let deferred = Self {
      inner: DeferredInner {
        handle,
        target,
        #[cfg(feature = "deferred_trace")]
        trace,
        finalize_callback: Default::default(),
        #[cfg(not(target_family = "wasm"))]
        abandon: queue_abandon::<Data, Resolver>,
      },
      #[cfg(target_family = "wasm")]
      env: env.0,
      #[cfg(target_family = "wasm")]
      owner_thread: std::thread::current().id(),
      _data: PhantomData,
      _resolver: PhantomData,
    };

    Ok((deferred, promise))
  }

  /// Consumes the deferred, and resolves the promise. The provided function will be called
  /// from the JavaScript thread, and should return the resolved value.
  pub fn resolve(self, resolver: Resolver) {
    self.call_tsfn(Ok(resolver))
  }

  /// Consumes the deferred, and rejects the promise with the provided error.
  pub fn reject(self, error: Error) {
    self.call_tsfn(Err(error))
  }

  /// Replaces the settle-time callback through the shared slot.
  ///
  /// Written through the lock rather than swapped for a new `Arc` so a slot cloned
  /// earlier — `AsyncBlock` installs its deferred borrow scope this way — can never
  /// detach from the callback `settle_deferred` reads.
  ///
  /// The callback runs once, on the JavaScript thread, when the promise settles. It does not run
  /// when every clone is dropped without settling, also when that rejects the promise: it is then
  /// dropped, without running, on the thread that drops the last clone, as before. It does not
  /// run either when the env is torn down first, except for the task of a generated `#[napi]
  /// async fn` call: the env teardown hook runs it, with the env, once it dropped the task's
  /// future (see `CancelOnTeardown`). Only when the hook takes the task's future, though: if a
  /// poll of it still runs when the hook stops waiting, nothing runs the callback (the poll drops
  /// the future later, and its rejection finds the threadsafe function gone). It is then dropped
  /// unrun, with the last clone.
  #[allow(clippy::arc_with_non_send_sync)]
  pub fn set_finalize_callback(
    &mut self,
    finalize_callback: Option<Box<dyn FnOnce(sys::napi_env)>>,
  ) {
    *RwLock::write(&self.inner.finalize_callback).expect("RwLock Poison") = finalize_callback;
  }

  /// The settle-time callback slot this deferred's clones share. Claimants that only
  /// learn which scope is theirs at conversion time keep a clone of this handle and
  /// install their release callback into it later; [`settle_deferred`] takes whatever
  /// is written when the promise settles on the owner thread.
  #[cfg(all(
    any(feature = "tokio_rt", feature = "async-runtime"),
    feature = "napi4",
    not(feature = "noop")
  ))]
  pub(crate) fn finalize_callback_handle(&self) -> FinalizeCallback {
    self.inner.finalize_callback.clone()
  }

  /// Queues the settle for the JavaScript thread, once per promise: the first caller takes the
  /// threadsafe function out of the shared slot, every later one (another clone, a call after env
  /// teardown) finds it empty and does nothing. `self` drops at the end, after the unlock; its
  /// [`DeferredInner`] then finds the slot empty.
  fn call_tsfn(mut self, result: Result<Resolver>) {
    let inner = &mut self.inner;
    let mut pending = inner
      .handle
      .pending_tsfn
      .lock()
      .expect("JsDeferred pending lock failed");
    let Some(tsfn) = pending.take() else {
      // The environment tore down (or another clone already settled the promise): the promise no
      // longer exists and the threadsafe function is gone. Drop the resolver instead of calling
      // into freed memory.
      return;
    };

    let data = DeferredData::<Data, Resolver> {
      outcome: Outcome::Settle(result),
      target: inner.target,
      #[cfg(feature = "deferred_trace")]
      trace: inner.trace.take(),
      tsfn,
      finalize_callback: inner.finalize_callback.clone(),
    };

    // Inside `napi_prepare_wasm_env_cleanup`, on the thread that owns this deferred: settle
    // now, while the environment is still fully alive, instead of appending to a queue the
    // host dispatches two macrotasks later. A caller that destroys the environment in the same
    // synchronous turn — `emnapiContext.destroy()` called by hand, a `process.on('exit')`
    // handler — never reaches that dispatch, and the promise this settle owns would be
    // discarded with the rest of the queue.
    //
    // The lock is released first, deliberately. Delivering releases the threadsafe function's
    // last thread count, which can run `deferred_finalize_cb` — and that takes this very lock.
    // Nothing else can race for it here: this is the owning JavaScript thread, and the tsfn has
    // already been taken out of the handle, so a concurrent settle from a worker returns early.
    #[cfg(target_family = "wasm")]
    let data = if settles_synchronously(self.owner_thread) {
      let env = self.env;
      // `napi_prepare_wasm_env_cleanup` is a bare wasm export: JavaScript enters it directly,
      // not through a napi entry point, so — unlike the threadsafe-function dispatch that
      // normally runs the settle — there is no handle scope open. Settling creates
      // `napi_value`s, so open the scope the dispatcher would have opened.
      match DeferredHandleScope::open(env) {
        Some(_scope) => {
          drop(pending);
          // Unlike the dispatch, nothing here clears the exception state before or after the
          // settle. An exception already pending (left by the caller, or by the settle-time
          // callback of an earlier inline settle) is not this promise's: set it aside, so the
          // settle does not reject with it, and throw it again afterwards.
          let foreign = crate::async_work::take_pending_exception(env);
          settle_deferred::<Data, Resolver>(env, data);
          if let Some(exception) = foreign {
            // `napi_throw` is refused while another exception is pending, so drop one the
            // settle left (its settle-time callback threw). The first exception wins, as it
            // would have if the settle had run with it pending.
            let _ = crate::async_work::take_pending_exception(env);
            unsafe { sys::napi_throw(env, exception) };
          }
          return;
        }
        // No scope, so nothing here may create a `napi_value`. Fall back to the queue: worse,
        // never wrong — this is the behaviour every caller had before the barrier delivered.
        None => data,
      }
    } else {
      data
    };

    // Count the settle *before* it is queued: on wasm32-wasip1-threads this may run on a
    // backend-owned thread, and the JavaScript thread must be able to observe the pending
    // settle the moment `AsyncRuntime::shutdown` returns.
    #[cfg(target_family = "wasm")]
    PENDING_DEFERRED_SETTLES.fetch_add(1, Ordering::SeqCst);

    // Call back into the JS thread via a threadsafe function. This results in napi_resolve_deferred being called.
    let status = unsafe {
      sys::napi_call_threadsafe_function(
        tsfn,
        Box::into_raw(Box::from(data)).cast(),
        sys::ThreadsafeFunctionCallMode::blocking,
      )
    };
    // A rejected call queued nothing, so `napi_resolve_deferred` will never run for it and
    // would otherwise leave the counter permanently above zero.
    #[cfg(target_family = "wasm")]
    if status != sys::Status::napi_ok {
      release_pending_deferred_settle();
    }
    // Unlock before `self` drops: its `DeferredInner` takes this lock (and finds the slot empty).
    drop(pending);
    debug_assert!(
      status == sys::Status::napi_ok,
      "Call threadsafe function in JsDeferred failed"
    );
  }
}

/// Whether a JavaScript exception is pending on `env`. The call has no `NAPI_PREAMBLE`.
#[cfg(any(not(target_family = "wasm"), feature = "deferred_trace"))]
fn exception_pending(env: sys::napi_env) -> bool {
  let mut pending = false;
  let status = unsafe { sys::napi_is_exception_pending(env, &mut pending) };
  status == sys::Status::napi_ok && pending
}

/// What a `JsDeferred` and each of its clones own, and the drop duty: the last one dropped with
/// the promise still pending abandons it (see the `Drop` impl).
///
/// Not generic on purpose. A `Drop` impl on the generic `JsDeferred<Data, Resolver>` makes the
/// compiler require `Resolver` (and what it borrows) to outlive every `JsDeferred` (drop check):
/// a resolver closure borrowing a local declared after the deferred then fails to compile
/// (E0597) where the deferred is not consumed on every path. This type owns everything the
/// abandon needs, and reaches `Data` and `Resolver` only through `abandon`, a plain function
/// pointer, so its `Drop` never touches either.
struct DeferredInner {
  handle: Arc<DeferredHandle>,
  target: SettleTarget,
  /// `None` in thenable mode: the promise's slot keeps the trace reference, so the env-teardown
  /// sweep deletes it if the settle never comes back.
  #[cfg(feature = "deferred_trace")]
  trace: Option<DeferredTrace>,
  finalize_callback: FinalizeCallback,
  /// `queue_abandon::<Data, Resolver>`, chosen in `JsDeferred::new_with_origin`.
  #[cfg(not(target_family = "wasm"))]
  abandon: QueueAbandon,
}

impl Clone for DeferredInner {
  fn clone(&self) -> Self {
    #[cfg(not(target_family = "wasm"))]
    self.handle.owners.fetch_add(1, Ordering::Relaxed);
    Self {
      handle: self.handle.clone(),
      target: self.target,
      #[cfg(feature = "deferred_trace")]
      trace: self.trace.clone(),
      finalize_callback: self.finalize_callback.clone(),
      #[cfg(not(target_family = "wasm"))]
      abandon: self.abandon,
    }
  }
}

/// The last clone dropped with the promise still pending abandons it, by the rule of
/// [`abandon_action`]: on its JavaScript thread it is cleaned up here, at once
/// ([`abandon_on_js_thread`]); otherwise an item is queued to the JavaScript thread, which
/// rejects the promise or (with an exception pending) cleans up. Either way the threadsafe
/// function is released. Unreleased, it is ref'd and keeps the event loop alive for ever, and
/// Node >= 24.13.1 / 25.4 / 26 leaks it at env teardown.
///
/// The settle-time callback is dropped here, on this thread, without running, as before the
/// abandon existed, and before the item is queued: a rejection handler must not find the borrows
/// it releases still held. It is taken only while the slot still holds the threadsafe function
/// (no settle was queued, and none can be: this is the last clone), and dropped with the lock
/// released. Between that check and the take the env teardown hook may run: it takes the
/// threadsafe function, and the task cancel it runs may take the callback first (one take wins,
/// under the callback's lock).
///
/// Nothing user-owned goes into the item (a rejection carries a tag, its error is built on the
/// JavaScript thread): no host promises to deliver an item queued after its env stopped running.
/// Deno 2.6.1 does not run the env cleanup hooks of a busy worker that is terminated, so the
/// teardown hook never empties the slot; the call then returns `napi_ok` and the item is never
/// delivered nor freed.
///
/// The lock is held across the queue call, like a settle, so the env teardown hook and the
/// finalize callback (which take it) cannot let the host free the threadsafe function meanwhile.
/// The cleanup here unlocks first: releasing the threadsafe function can run its finalize
/// callback at once (Bun, emnapi), which takes the lock. Nothing else can take the slot meanwhile:
/// it is already empty. After a settle or an env teardown the slot is empty, and this is one
/// atomic decrement and one uncontended lock, with no napi call and no read of the env. A
/// poisoned lock is taken anyway. The only panic is one from a settle-time callback whose capture
/// panics in `Drop`: it is raised again once the abandon is done, so the threadsafe function is
/// released all the same.
///
/// Not on wasm, where nothing changes: there is no env teardown hook to order a `Drop` against, and
/// `discard_wasm_cancel_mailbox` relies on a dropped deferred making no napi call.
#[cfg(not(target_family = "wasm"))]
impl Drop for DeferredInner {
  fn drop(&mut self) {
    if self.handle.owners.fetch_sub(1, Ordering::AcqRel) != 1 {
      return;
    }
    let pending = self
      .handle
      .pending_tsfn
      .lock()
      .unwrap_or_else(PoisonError::into_inner);
    if pending.is_none() {
      // Settled, or the env teardown hook or the finalize callback ran: the env may be gone. A
      // queued settle owns the settle-time callback: leave it in the slot.
      return;
    }
    drop(pending);
    // The promise is still pending, and no clone is left to settle it: nothing will run the
    // settle-time callback. Drop it now, before the rejection below is queued, so the borrows it
    // holds (a generated `async fn`'s `NativeBorrowScopeRelease`) are released before JavaScript
    // can see the rejection: a `&mut self` call in a rejection handler must not find them.
    // Dropped without the lock: its drop runs code that is not ours.
    let callback = self
      .finalize_callback
      .write()
      .unwrap_or_else(PoisonError::into_inner)
      .take();
    // A capture whose `Drop` panics must not skip the abandon below: the threadsafe function would
    // stay ref'd for ever. Its panic is caught here and resumed when this guard drops, after the
    // abandon, as when the callback dropped with the field. Declared before `pending`, so it drops
    // after the unlock (the lock is not poisoned), on every return below.
    struct ResumeUnwind(Option<Box<dyn std::any::Any + Send>>);
    impl Drop for ResumeUnwind {
      fn drop(&mut self) {
        if let Some(payload) = self.0.take() {
          std::panic::resume_unwind(payload);
        }
      }
    }
    let _resume = ResumeUnwind(
      std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || drop(callback))).err(),
    );
    let mut pending = self
      .handle
      .pending_tsfn
      .lock()
      .unwrap_or_else(PoisonError::into_inner);
    let Some(tsfn) = pending.take() else {
      // Settled, or the env teardown hook or the finalize callback ran: the env may be gone.
      return;
    };
    #[cfg(feature = "deferred_trace")]
    let trace = self.trace.take();
    #[cfg(not(feature = "deferred_trace"))]
    let trace = ();
    // Only now may the env be read: the slot was `Some`, so the env teardown hook has not run,
    // and the env is alive (see `DeferredHandle::env`). The thread alone proves nothing: a
    // thread may run several envs, and outlive them.
    let env = self.handle.env;
    let on_owner = self.handle.owner_thread == std::thread::current().id();
    let origin = self.handle.origin.load(Ordering::Relaxed);
    let is_deferred = matches!(self.target, SettleTarget::Deferred(_));
    let exception_pending = on_owner && is_deferred && exception_pending(env);
    match abandon_action(on_owner, origin, is_deferred, exception_pending) {
      AbandonAction::Queue(reason) => {
        let status = unsafe { (self.abandon)(tsfn, self.target, trace, reason) };
        release_unqueued_count(tsfn, status);
      }
      AbandonAction::Sync => {
        drop(pending);
        abandon_on_js_thread(env, tsfn, self.target, trace, true);
        ABANDONED_SYNC.fetch_add(1, Ordering::Relaxed);
      }
    }
  }
}

/// Compile-only: never called. A resolver that borrows a local declared after the deferred, with
/// the deferred not consumed on every path. A `Drop` impl on the generic `JsDeferred` fails this
/// with E0597 (`s` dropped while still borrowed); [`DeferredInner`] keeps it compiling.
#[cfg(all(test, feature = "napi4"))]
#[allow(dead_code)]
fn dropck_resolver_borrows_later_local(env: &Env, cond: bool) -> Result<()> {
  let (deferred, _p) = env.create_deferred()?;
  let s = String::from("x");
  let resolver = |_env: Env| Ok(s.len() as u32);
  if cond {
    deferred.resolve(resolver);
  }
  Ok(())
}
