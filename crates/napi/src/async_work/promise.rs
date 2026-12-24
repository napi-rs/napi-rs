//! The promise an `AsyncTask` / `Env::spawn` hands to JavaScript, and how it is settled. The
//! promise of a `JsDeferred` (`#[napi] async fn`, `Env::spawn_future`, `Env::create_deferred`)
//! uses the same machinery, see [`DetachedPromise`].
//!
//! `napi_create_promise` hands back a `napi_deferred` that only `napi_resolve_deferred` /
//! `napi_reject_deferred` free. Both begin with `NAPI_PREAMBLE`, which refuses once the env can
//! no longer run JavaScript. A worker that is terminated while a task is queued or running still
//! runs the task's completion callback during teardown (Node drains the threadpool before it
//! frees the env), and a deferred settled there is never freed: 16 bytes of C++ heap per task,
//! per terminated worker, on every Node version.
//!
//! Each env settles its promises one of two ways ([`SettleMode`], `settle_mode.rs`), picked once,
//! at the env's first task or `JsDeferred` after this addon's registration into it has returned.
//! Not while it registers: the check reads `process.versions`, whose getter may load another
//! addon, and Node holds its addon-loader lock while an addon registers. That lock is not
//! re-entrant, so the nested load would abort the process. A task created while this addon registers (by module-init
//! code) takes the thenable path and decides nothing; so does a task created by a getter while
//! the check runs.
//!
//! * **Deferred**, where the env can only die with its process: the main env of Node (the env's
//!   loop is `uv_default_loop()`), the main env of Bun (it runs on the process main thread), and
//!   every wasm env (emnapi refuses JavaScript only after `Context.destroy()`; the refused
//!   deferred dies with the realm, or stays until process exit if the process continues after
//!   `beforeExit`, the same as before). The deferred is settled when the task completes, as
//!   before. A task still in flight when such an env is torn down leaks its deferred, which only
//!   happens on process exit there.
//! * **Thenable**, everywhere else: workers, Electron and NW.js (whose renderer envs are freed
//!   on navigation), Bun on Windows, Deno, and any host the check cannot place. Described
//!   below. It costs about 2 µs more main-thread CPU per task.
//!
//! Bun is placed by its OS thread, never by libuv. Bun before 1.4.4 exports `uv_default_loop`
//! as a stub that aborts the process, and `process.versions.bun` is writable, so no Bun ever
//! has `uv_default_loop()` called. On other Unix hosts it is called only when the host is
//! Node-based (it exports `node::Buffer::Data`). A faked `process.versions` can only move an env
//! to the other mode: more CPU, or the 16 B deferred leak of the code before #3689. It never
//! crashes the process or settles a promise wrongly. Windows is unchanged: Node, Electron and
//! Bun all have a real libuv there, Deno does not export `uv_default_loop`, and Bun takes the
//! thenable path because its main thread does not run the default loop there.
//!
//! In deferred mode a settling call behaves as before #3689: one that fails after Node freed the
//! deferred gives `Err(generic_failure)` or `Ok(false)` from [`conclude`] and the promise stays
//! pending; `napi_invalid_arg` from a null `napi_value` leaves the deferred unsettled; on WASI, a
//! replaced `globalThis.Promise` whose resolving functions throw leaves one emnapi deferred
//! reference and its promise pending.
//!
//! In thenable mode no deferred exists. [`create`] calls the env's *promise wrapper*, a function
//! compiled once per env, `(then, handle) => settle({ then, handle })` where `settle` is
//! `async (thenable) => thenable`, and hands out the promise it returns. That promise is resolved
//! with the object `settle` returns (the *thenable*): a fresh plain object whose own `then` data
//! property is a native function of this module. Resolving a promise with a thenable reads
//! `then` once, at once, and queues a job that later calls
//! `then.call(thenable, resolve, reject)` with the engine's own resolving functions for the
//! promise. The native `then` keeps them behind two `napi_ref`s, and the completion
//! callback settles the promise by calling one of them. `napi_delete_reference` has no
//! `NAPI_PREAMBLE` (Node and emnapi alike), so the references are deleted on every path,
//! including a settlement the env refused.
//!
//! Building the promise is one call that the env can refuse (`napi_call_function`), and nothing
//! native is allocated before it. `worker.terminate()` runs on the parent thread and can make the
//! env refuse JavaScript at any moment, so this matters: a refused call leaves nothing behind,
//! and a call that ran made a promise the GC owns.
//!
//! The wrapper costs, per env, one `napi_run_script` at the env's first thenable-mode promise (an
//! anonymous script, so the inspector reports one more `scriptParsed`) and one reference, deleted
//! at teardown. Calling it is a JavaScript call, so near the stack limit it can throw a
//! `RangeError` where `napi_create_promise` did not. It throws before any promise exists (the
//! `async` body only returns its argument), so that one promise is then made without the
//! wrapper, below, and the exception is cleared: no task fails to start, and none gets a promise
//! already rejected.
//!
//! Without the wrapper, a thenable-mode task creates a deferred and resolves it right away with
//! the thenable. A terminate that lands between those two calls leaks the deferred (16 B; at most
//! one per terminated worker, since every later `napi_create_promise` on that env is refused).
//! That path keeps that window. It is taken when the env has no registration record to keep the
//! wrapper in, when compiling or calling the wrapper fails (for this task only; the next task
//! tries again), and for good when the host blocks code generation (compiling threw an
//! `EvalError`). Node, Electron, Bun and Deno compile the wrapper with the engine's own script
//! compiler, which `--disallow-code-generation-from-strings` and a Content Security Policy
//! without `'unsafe-eval'` do not block.
//!
//! In thenable mode, nothing here reads a property user code can reach, and nothing calls user
//! code to build or settle the promise on Node: the promise is an `async` function's (made from
//! the intrinsic `%Promise%`, not `globalThis.Promise`), the function is called by
//! `napi_call_function` (not through `Function.prototype.call`), `then` is an own data property of
//! an object no script holds (an object literal defines it, so an `Object.prototype.then`
//! accessor or setter is never consulted), and `resolve` / `reject` are the built-in resolving
//! functions of this very promise. Only the inspector (`Runtime.queryObjects`) can reach the
//! thenable; calling its `then` first steals the promise's settlement, which then never happens.
//! A promise hook (`async_hooks`, `v8.promiseHooks`) does run user code while the promise is
//! made, as it does for `napi_create_promise`. It cannot reach the `then` function, the thenable
//! or the wrapper's functions (the wrapper is strict code, so a structured stack trace hides
//! them).
//! In deferred mode the task's value goes straight to `napi_resolve_deferred`, as before #3689,
//! so V8 reads `then` on an object value and an `Object.prototype.then` accessor runs there.
//!
//! On WASI, emnapi builds these calls in JavaScript: `napi_create_promise` uses the
//! `globalThis.Promise` of the moment, and `napi_call_function` uses the current
//! `Array.prototype.push` and `Function.prototype.apply`. Replacing those can run user code
//! while a task settles; a throwing replacement leaves the promise pending and its exception
//! reported as uncaught.
//!
//! The `then` function and the promise wrapper are shared by every task of an env (kept in the
//! env's registration record, released at its teardown); the thenable carries a number naming the
//! task's [`Slot`].
//!
//! Observable differences of thenable mode from deferred mode (workers, Electron and the other
//! thenable hosts only):
//!
//! * One extra microtask job per task, the one that calls `then`, at the first microtask
//!   checkpoint after the task is created. The task cannot settle the promise before it.
//! * That job runs with the task's promise as its resource, so `async_hooks` and
//!   `v8.promiseHooks` see one extra `before`/`after` pair for the promise, while it is still
//!   pending (standard behaviour for a promise resolved with a thenable).
//! * If the task completes before that job (only possible when its completion runs inside a
//!   nested event loop, before the outer callback drained its microtasks), the outcome is kept
//!   and `then` settles the promise with it. Kept outcomes settle at the next microtask
//!   checkpoint in task-creation order, not completion order, and the task's `finally` runs
//!   before its promise is settled. A kept outcome whose `then` never comes is released at env
//!   teardown.
//!
//! A `JsDeferred` settles from any thread, through a threadsafe function that env teardown can
//! cut off, so nothing is sure to come back to its state. In thenable mode its promise is made
//! by the same wrapper, and its state is a [`DetachedPromise`]: a slot that is not owned, so the
//! env-teardown sweep ([`release_env_promise_states`], run from the env's registration cleanup
//! hook) frees it, settled or not, with its resolving functions and the `deferred_trace` error
//! reference. On Node that hook runs before the threadsafe functions' close callbacks hand
//! their leftover settles to the callback with a null env, so those touch nothing. Only plain
//! numbers travel off the thread. The same differences as above apply, and the env's first
//! `JsDeferred` may pick its settle mode and compile the wrapper. A `JsDeferred` made in
//! deferred mode, or without the wrapper, keeps its `napi_deferred` as before (16 B leaked if
//! its env is torn down before it settles). If every clone is dropped unsettled first, the
//! promise is either rejected (a task's promise, or a deferred dropped on another thread), or
//! cleaned up on its JavaScript thread: `release_deferred_pending` frees the deferred, and the
//! promise stays pending, held by nothing (see `JsDeferred`).

use std::ptr;
use std::sync::atomic::Ordering;

use super::settle_mode::SettleMode;
use crate::bindgen_runtime::env_registration::{PromiseCache, RegistrationId};
use crate::{check_status, sys, Error, Result, Status};

mod counters;
mod deferred;
#[cfg(feature = "napi4")]
mod detached;
mod slots;
mod thenable;

use counters::WRAPPER_FALLBACKS;
pub use counters::{
  async_task_promise_resolvers_released, async_task_promise_states_freed,
  async_task_promise_wrapper_fallbacks, async_task_promise_wrappers_compiled,
  js_deferred_promise_fallbacks, js_deferred_thenable_promises_created,
};
#[cfg(all(feature = "napi4", not(target_family = "wasm")))]
pub(crate) use deferred::release_deferred_pending;
use deferred::DeferredSettler;
#[cfg(feature = "napi4")]
pub(crate) use detached::{create_detached, DetachedPromise};
#[cfg(all(
  not(feature = "noop"),
  any(feature = "napi3", not(target_family = "wasm"))
))]
pub(crate) use slots::release_env_promise_states;
#[cfg(doc)]
use slots::Slot;
use thenable::{create_thenable_settler, create_wrapped, promise_wrapper, ThenableSettler};

/// `"deferred"` or `"thenable"`: how `AsyncTask` / `Env::spawn` promises created in `env`
/// right now are settled. Picks the env's mode the way its first task would, when it is not
/// picked yet: `"thenable"`, picking nothing, while this addon registers into `env`.
/// `"thenable"` for an env this addon has no record of.
///
/// Introspection hook for napi-rs' own tests. No stability guarantee.
#[doc(hidden)]
pub fn async_task_promise_settle_mode(env: sys::napi_env) -> &'static str {
  settle_mode_of(env).0.as_str()
}

/// The settle mode of `env`, and its cached functions when it has a record: one record lookup on
/// native once the mode is picked, none on wasm. Picks it at the env's first call after
/// registration (see the module docs).
fn settle_mode_of(env: sys::napi_env) -> (SettleMode, Option<PromiseCache>) {
  use crate::bindgen_runtime::env_registration::{self, PromiseSettle};

  if cfg!(target_family = "wasm") {
    return (SettleMode::Deferred, None);
  }
  match env_registration::promise_settle(env) {
    Some((_, PromiseSettle::Decided(mode), cache)) => (mode, Some(cache)),
    Some((id, PromiseSettle::Undecided, cache)) => (decide_settle_mode(env, id), Some(cache)),
    // Still registering, or another call is picking the mode right now.
    Some((_, PromiseSettle::Registering | PromiseSettle::Deciding, cache)) => {
      (SettleMode::Thenable, Some(cache))
    }
    None => (SettleMode::Thenable, None),
  }
}

/// Picks and stores the settle mode of the record `id` of `env`. Runs inside a call into
/// `env` on its thread, after registration returned: no loader lock is held. The check may
/// run user getters, which may create tasks; those see `Deciding` and take the thenable path.
#[cold]
fn decide_settle_mode(env: sys::napi_env, id: RegistrationId) -> SettleMode {
  use crate::bindgen_runtime::env_registration;

  // An exception pending now says nothing about the host: decide at a later task.
  if exception_pending(env) || !env_registration::start_promise_settle_decision(id) {
    return SettleMode::Thenable;
  }
  #[cfg(not(feature = "noop"))]
  let mode = super::settle_mode::detect(env);
  // Nothing registers under `noop`, so there is no record to decide for.
  #[cfg(feature = "noop")]
  let mode = SettleMode::Thenable;
  env_registration::finish_promise_settle_decision(id, mode);
  mode
}

/// The value a promise is settled with.
pub(super) enum Settlement {
  Fulfill(sys::napi_value),
  Reject(sys::napi_value),
}

/// Owns the settle side of one promise.
pub(super) enum PromiseSettler {
  Deferred(DeferredSettler),
  Thenable(ThenableSettler),
}

impl PromiseSettler {
  /// Settles the promise once. Returns the raw status of the settling call, so the caller can
  /// tell a refusal (teardown, pending exception) from success.
  fn settle(&mut self, settlement: &Settlement) -> sys::napi_status {
    match self {
      PromiseSettler::Deferred(settler) => settler.settle(settlement),
      PromiseSettler::Thenable(settler) => settler.settle(settlement),
    }
  }

  /// Whether `settle` may run again after it reported an exception. A deferred whose settling
  /// call ran is gone (Node frees it before it reports what the call caught), so it may not.
  fn can_retry(&self) -> bool {
    match self {
      PromiseSettler::Deferred(settler) => settler.deferred.is_some(),
      PromiseSettler::Thenable(_) => true,
    }
  }

  /// Ends a promise that was never handed to JavaScript (`async_work::run` failed to create or
  /// queue the work): a deferred is resolved with `undefined`, so it is freed and no rejection
  /// goes unhandled; a thenable state is released.
  pub(super) fn discard(&mut self) {
    match self {
      PromiseSettler::Deferred(settler) => settler.discard(),
      PromiseSettler::Thenable(settler) => settler.release(),
    }
  }
}

/// Whether an exception is pending on `env`. `napi_is_exception_pending` has no
/// `NAPI_PREAMBLE`. `false` when it cannot tell.
fn exception_pending(env: sys::napi_env) -> bool {
  let mut pending = false;
  (unsafe { sys::napi_is_exception_pending(env, &mut pending) } == sys::Status::napi_ok) && pending
}

/// Creates the promise for one task, settled the way `env`'s [`SettleMode`] says: in deferred
/// mode the returned settler keeps the deferred for the task's completion; in thenable mode the
/// promise comes from the env's promise wrapper (or, without one, from a deferred settled right
/// away), and the thenable's `then` hands the promise's resolving functions to the returned
/// settler.
pub(super) fn create(env: sys::napi_env) -> Result<(sys::napi_value, PromiseSettler)> {
  let (mode, cache) = settle_mode_of(env);
  if mode == SettleMode::Thenable {
    // Without a record there is nowhere to keep a wrapper.
    if let Some((cache, wrapper)) =
      cache.and_then(|cache| promise_wrapper(env, cache.wrapper).map(|wrapper| (cache, wrapper)))
    {
      if let Some((promise, settler)) = create_wrapped(env, wrapper, cache.then, true)? {
        return Ok((promise, PromiseSettler::Thenable(settler)));
      }
    }
    WRAPPER_FALLBACKS.fetch_add(1, Ordering::Relaxed);
  }
  let mut promise = ptr::null_mut();
  let mut deferred = ptr::null_mut();
  check_status!(
    unsafe { sys::napi_create_promise(env, &mut deferred, &mut promise) },
    "Create promise failed in async_work::run"
  )?;
  match mode {
    SettleMode::Deferred => Ok((
      promise,
      PromiseSettler::Deferred(DeferredSettler {
        env,
        deferred: Some(deferred),
        refused: false,
      }),
    )),
    SettleMode::Thenable => {
      create_thenable_settler(env, deferred, cache.and_then(|cache| cache.then))
        .map(|settler| (promise, PromiseSettler::Thenable(settler)))
    }
  }
}

/// Takes the exception pending on `env`, if any. Neither call has a `NAPI_PREAMBLE`.
pub(crate) fn take_pending_exception(env: sys::napi_env) -> Option<sys::napi_value> {
  let mut pending = false;
  if unsafe { sys::napi_is_exception_pending(env, &mut pending) } != sys::Status::napi_ok
    || !pending
  {
    return None;
  }
  let mut exception = ptr::null_mut();
  if unsafe { sys::napi_get_and_clear_last_exception(env, &mut exception) } != sys::Status::napi_ok
  {
    return None;
  }
  Some(exception)
}

/// Settles `settler` with `settlement`, reporting whether the promise was settled.
///
/// Node and emnapi refuse every settling call (`napi_resolve_deferred` /
/// `napi_reject_deferred` in deferred mode; `napi_call_function`, and the `napi_strict_equals`
/// probe before keeping an outcome, in thenable mode) in two unrelated states, with the same
/// status for module API < 10 (`napi_pending_exception`; API >= 10 says `napi_cannot_run_js`
/// for the first one):
///
/// * the env is tearing down and cannot run JavaScript. Nothing can settle the promise any
///   more, and nothing should run against the env, so `Ok(false)` is returned and the caller
///   skips `finally`. The settler still releases its references when it is dropped.
/// * the env is live but an exception is pending — the task's `resolve`/`reject`, a value
///   conversion, or a getter threw during this completion. Refusing here used to look like
///   teardown and left the promise pending forever. Since that exception is what the task
///   produced, it is taken and the promise is rejected with it, and `finally` runs as usual.
///
/// A pending exception is checked before settling, and again after a refusal, because the
/// settling call itself can throw (a `then` getter cannot: the resolving functions catch it).
/// It is retried once, so a callee that keeps throwing ends with the exception still pending,
/// where the completion callback's caller reports it as uncaught. A deferred settler retries
/// nothing: Node frees the deferred before it reports an exception the call caught, so the
/// exception stays pending and `finally` is skipped.
pub(super) fn conclude(
  env: sys::napi_env,
  settler: &mut PromiseSettler,
  settlement: Result<Settlement>,
) -> Result<bool> {
  let mut settlement = match take_pending_exception(env) {
    Some(exception) => Settlement::Reject(exception),
    // No JavaScript exception to reject with: a settlement that could not even be built goes to
    // the caller, which throws it.
    None => settlement?,
  };
  let mut retried = false;
  loop {
    match settler.settle(&settlement) {
      sys::Status::napi_ok => return Ok(true),
      sys::Status::napi_pending_exception | sys::Status::napi_cannot_run_js => {
        if !retried && settler.can_retry() {
          if let Some(exception) = take_pending_exception(env) {
            settlement = Settlement::Reject(exception);
            retried = true;
            continue;
          }
        }
        // Either the env refused because it cannot run JavaScript (no exception pending), or the
        // retried settlement threw again (only a tampered emnapi `napi_call_function` on WASI):
        // that exception stays pending for the completion callback's caller to report.
        return Ok(false);
      }
      status => {
        return Err(Error::new(
          Status::from(status),
          "Settle async task promise failed".to_owned(),
        ))
      }
    }
  }
}
