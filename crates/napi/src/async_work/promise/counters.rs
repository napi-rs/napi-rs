use std::sync::atomic::{AtomicUsize, Ordering};

/// Counts the per-task promise states freed, read through [`async_task_promise_states_freed`].
pub(super) static STATES_FREED: AtomicUsize = AtomicUsize::new(0);
/// Counts the resolving-function pairs released, read through
/// [`async_task_promise_resolvers_released`].
pub(super) static RESOLVERS_RELEASED: AtomicUsize = AtomicUsize::new(0);
/// Counts the promise wrappers compiled, read through [`async_task_promise_wrappers_compiled`].
pub(super) static WRAPPERS_COMPILED: AtomicUsize = AtomicUsize::new(0);
/// Counts the thenable-mode promises made without a wrapper, read through
/// [`async_task_promise_wrapper_fallbacks`].
pub(super) static WRAPPER_FALLBACKS: AtomicUsize = AtomicUsize::new(0);
/// Counts the `JsDeferred` promises made by the wrapper, read through
/// [`js_deferred_thenable_promises_created`].
pub(super) static DETACHED_CREATED: AtomicUsize = AtomicUsize::new(0);
/// Counts the thenable-mode `JsDeferred` promises made from a deferred, read through
/// [`js_deferred_promise_fallbacks`].
pub(super) static DETACHED_FALLBACKS: AtomicUsize = AtomicUsize::new(0);

/// How many promise states have been freed in this process — settled or refused, on every env
/// and every load of this addon — for `AsyncTask` / `Env::spawn` and for `JsDeferred`
/// (`#[napi] async fn`, `Env::spawn_future`, `Env::create_deferred`). Each state holds what is
/// needed to settle one promise (its resolving functions, or an outcome kept for them), so a
/// test can tell that teardown left none behind. Deferred-mode envs never move it.
///
/// Introspection hook for napi-rs' own tests. No stability guarantee.
#[doc(hidden)]
pub fn async_task_promise_states_freed() -> usize {
  STATES_FREED.load(Ordering::Relaxed)
}

/// How many pairs of promise resolving functions (the references `then` keeps) have been
/// released in this process, settled or not, for `AsyncTask` and `JsDeferred` promises alike. A
/// subset of [`async_task_promise_states_freed`]: the states whose `then` had already run.
/// Deferred-mode envs never move it.
///
/// Introspection hook for napi-rs' own tests. No stability guarantee.
#[doc(hidden)]
pub fn async_task_promise_resolvers_released() -> usize {
  RESOLVERS_RELEASED.load(Ordering::Relaxed)
}

/// How many promise wrappers (see the module docs) have been compiled in this process, on every
/// env and every load of this addon: one per env that created a thenable-mode promise.
///
/// Introspection hook for napi-rs' own tests. No stability guarantee.
#[doc(hidden)]
pub fn async_task_promise_wrappers_compiled() -> usize {
  WRAPPERS_COMPILED.load(Ordering::Relaxed)
}

/// How many thenable-mode promises have been made without a promise wrapper in this process, by
/// creating a deferred and resolving it with the thenable at once (see the module docs).
///
/// Introspection hook for napi-rs' own tests. No stability guarantee.
#[doc(hidden)]
pub fn async_task_promise_wrapper_fallbacks() -> usize {
  WRAPPER_FALLBACKS.load(Ordering::Relaxed)
}

/// How many `JsDeferred` promises (`#[napi] async fn`, `Env::spawn_future`,
/// `Env::create_deferred`) have been made by the promise wrapper in this process, so without a
/// `napi_deferred`. Each one has a promise state, counted by [`async_task_promise_states_freed`]
/// once it is freed.
///
/// Introspection hook for napi-rs' own tests. No stability guarantee.
#[doc(hidden)]
pub fn js_deferred_thenable_promises_created() -> usize {
  DETACHED_CREATED.load(Ordering::Relaxed)
}

/// How many `JsDeferred` promises created in a thenable-mode env have been made with
/// `napi_create_promise` instead, in this process: the env had no registration record, the host
/// blocks the wrapper, or the wrapper could not be used for that one promise (see the module
/// docs). Such a promise leaks its 16 B deferred if its env is torn down before it settles.
///
/// Introspection hook for napi-rs' own tests. No stability guarantee.
#[doc(hidden)]
pub fn js_deferred_promise_fallbacks() -> usize {
  DETACHED_FALLBACKS.load(Ordering::Relaxed)
}
