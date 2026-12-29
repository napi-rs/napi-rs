use std::future::Future;
#[cfg(feature = "async-runtime")]
use std::panic::{catch_unwind, AssertUnwindSafe};

#[cfg(all(
  feature = "tokio_rt",
  target_family = "wasm",
  not(target_os = "emscripten"),
  tokio_unstable
))]
use super::built_in_tokio::refuse_tokio_helper_during_wasm_env_disposal;
#[cfg(all(
  feature = "tokio_rt",
  any(
    all(target_family = "wasm", not(target_os = "emscripten"), tokio_unstable),
    not(target_family = "wasm")
  )
))]
use super::built_in_tokio::RT;
#[cfg(all(feature = "tokio_rt", napi_emscripten_hosted_tokio))]
use super::emscripten_hosted_tokio::EmscriptenEventLoop;
use super::erased_future::{erase_future, fut_then_settle, ErasedFuture, ErasedOutput};
#[cfg(feature = "async-runtime")]
use super::registry::ASYNC_RUNTIME_REGISTRY;
#[cfg(all(feature = "async-runtime", not(feature = "tokio_rt")))]
use super::registry::MISSING_RUNTIME_BACKEND_ERROR;
#[cfg(feature = "async-runtime")]
use super::spi::drop_contained;
#[cfg(not(target_family = "wasm"))]
use super::task_slot::{poll_task_slot, BusyGuard, TaskSlot, SLOT_BUSY, SLOT_HANDED_OFF};
#[cfg(target_family = "wasm")]
use super::wasm_disposal::{wasm_env_disposing, WASM_ENV_DISPOSING_ERROR};
#[cfg(feature = "async-runtime")]
use super::AsyncRuntimeTask;
use crate::{js_values::FinalizeCallback, sys, Env, Error, JsDeferred, Result, Unknown};

#[allow(clippy::not_unsafe_ptr_arg_deref)]
pub fn execute_tokio_future<
  Data: 'static + Send,
  Fut: 'static + Send + Future<Output = std::result::Result<Data, impl Into<Error>>>,
  Resolver: 'static + FnOnce(sys::napi_env, Data) -> Result<sys::napi_value>,
>(
  env: sys::napi_env,
  fut: Fut,
  resolver: Resolver,
) -> Result<sys::napi_value> {
  execute_future_impl(env, fut, resolver, None).map(|(promise, _)| promise)
}

/// The future a task polls: the erased future itself, or, for a generated `#[napi] async fn`
/// call, its [`TaskSlot`].
pub(super) struct TaskFuture {
  pub(super) fut: Option<ErasedFuture>,
  #[cfg(not(target_family = "wasm"))]
  pub(super) slot: Option<std::sync::Arc<TaskSlot>>,
}

/// The rejection of the promise of a task that panicked with `payload`.
#[cfg(any(
  feature = "async-runtime",
  all(target_family = "wasm", not(target_os = "emscripten"), tokio_unstable),
  napi_emscripten_hosted_tokio,
  not(target_family = "wasm")
))]
pub(super) fn async_task_panic_error(payload: Box<dyn std::any::Any + Send>) -> Error {
  let reason = if let Some(reason) = payload.downcast_ref::<&str>() {
    (*reason).to_string()
  } else if let Some(reason) = payload.downcast_ref::<String>() {
    reason.clone()
  } else {
    "Panic in async function".to_owned()
  };
  // The callers run outside napi's `catch_unwind`: a payload whose own `Drop` panics must not
  // unwind into the executor.
  crate::bindgen_runtime::catch_unwind_safely(move || drop(payload));
  Error::new(crate::Status::GenericFailure, reason)
}

pub(super) fn task_cancelled_output() -> ErasedOutput {
  Err((
    Error::new(
      crate::Status::Cancelled,
      "task was cancelled by env teardown",
    ),
    None,
  ))
}

impl Future for TaskFuture {
  type Output = ErasedOutput;

  fn poll(
    mut self: std::pin::Pin<&mut Self>,
    cx: &mut std::task::Context<'_>,
  ) -> std::task::Poll<ErasedOutput> {
    #[cfg(not(target_family = "wasm"))]
    if let Some(slot) = self.slot.as_deref() {
      return poll_task_slot(slot, cx);
    }
    match self.fut.as_mut() {
      Some(fut) => fut.as_mut().poll(cx),
      None => std::task::Poll::Ready(task_cancelled_output()),
    }
  }
}

impl Drop for TaskFuture {
  fn drop(&mut self) {
    // The task is dropped unfinished (a runtime shutdown): drop its future now, before the
    // deferred, as `fut_then_settle` requires, and not when the hook drops its `Arc`.
    #[cfg(not(target_family = "wasm"))]
    if let Some(slot) = self.slot.take() {
      if slot
        .state
        .compare_exchange(
          0,
          SLOT_BUSY,
          std::sync::atomic::Ordering::AcqRel,
          std::sync::atomic::Ordering::Acquire,
        )
        .is_ok()
      {
        drop(BusyGuard(Some(&slot)));
      }
    }
  }
}

/// Shared future → Promise bridge behind [`execute_tokio_future`] and
/// [`execute_tokio_future_with_finalize_callback`]: erases the future (see [`erase_future`]) and
/// hands it to [`execute_erased_future`].
pub(super) fn execute_future_impl<
  Data: 'static + Send,
  Fut: 'static + Send + Future<Output = std::result::Result<Data, impl Into<Error>>>,
  Resolver: 'static + FnOnce(sys::napi_env, Data) -> Result<sys::napi_value>,
>(
  env: sys::napi_env,
  fut: Fut,
  resolver: Resolver,
  finalize_callback: Option<Box<dyn FnOnce(sys::napi_env)>>,
) -> Result<(sys::napi_value, FinalizeCallback)> {
  execute_erased_future(env, erase_future(fut, resolver), finalize_callback)
}

/// The non-generic body of [`execute_future_impl`].
///
/// Routing:
/// 1. a deferred duplicate/late registration error rejects the promise (loud misconfiguration),
/// 2. a registered custom [`AsyncRuntime`] backend receives the work as an [`AsyncRuntimeTask`],
/// 3. otherwise the built-in Tokio runtime is used (combined and `tokio_rt`-only builds); in a
///    pure `async-runtime` build the promise rejects with a missing-backend error instead.
///
/// [`AsyncRuntime`]: super::AsyncRuntime
fn execute_erased_future(
  env: sys::napi_env,
  fut: ErasedFuture,
  finalize_callback: Option<Box<dyn FnOnce(sys::napi_env)>>,
) -> Result<(sys::napi_value, FinalizeCallback)> {
  let env = Env::from_raw(env);
  // A task's deferred: dropped unsettled once its promise was handed to JavaScript, the promise
  // is rejected (see `JsDeferred`).
  let (mut deferred, promise) = JsDeferred::new_task(&env)?;
  // Generated `async fn` callbacks already pass a finalize callback that releases their
  // borrow scope. A synchronous callback returning an `AsyncBlock` defers its borrow scope
  // around the return-value conversion instead: `AsyncBlock::to_napi_value` claims it and
  // writes the release into the returned slot, so unrelated futures spawned inside the
  // callback body can never claim a scope that is not theirs.
  #[cfg(not(target_family = "wasm"))]
  let cancel_on_teardown = finalize_callback.is_some();
  deferred.set_finalize_callback(finalize_callback);
  let promise_value = promise.0.value;
  let finalize_slot = deferred.finalize_callback_handle();

  // Only a generated `async fn` call passes a settle-time callback: its future may borrow
  // `#[napi]` class instances, so env teardown cancels it before their finalizers run (#3748).
  #[cfg(all(feature = "tokio_rt", not(target_family = "wasm")))]
  let mut task_slot: Option<std::sync::Arc<TaskSlot>> = None;
  // The settle below marks the hand-off of the output in it (see `TaskSlot::wait_for_hand_off`).
  #[cfg(not(target_family = "wasm"))]
  let mut hand_off_slot: Option<std::sync::Arc<TaskSlot>> = None;
  #[cfg(not(target_family = "wasm"))]
  let fut = if cancel_on_teardown {
    let slot = std::sync::Arc::new(TaskSlot {
      state: std::sync::atomic::AtomicU8::new(0),
      fut: std::cell::UnsafeCell::new(Some(fut)),
      waker: std::cell::UnsafeCell::new(None),
      finalize: std::sync::Arc::downgrade(&finalize_slot),
      #[cfg(feature = "tokio_rt")]
      on_built_in_runtime: std::sync::atomic::AtomicBool::new(false),
    });
    deferred.cancel_on_teardown(slot.clone());
    hand_off_slot = Some(slot.clone());
    #[cfg(feature = "tokio_rt")]
    {
      task_slot = Some(slot.clone());
    }
    TaskFuture {
      fut: None,
      slot: Some(slot),
    }
  } else {
    TaskFuture {
      fut: Some(fut),
      slot: None,
    }
  };
  #[cfg(target_family = "wasm")]
  let fut = TaskFuture { fut: Some(fut) };

  // Past the wasm cleanup barrier, see `wasm_disposal`: reject rather than dispatch. The rejection
  // goes through the ordinary settle path: made on this thread outside the barrier it is queued
  // and therefore counted, so the loader's drain waits for it and it reaches JavaScript before the
  // environment is destroyed.
  #[cfg(all(target_family = "wasm", not(feature = "noop")))]
  if wasm_env_disposing() {
    deferred.reject(Error::new(
      crate::Status::Cancelled,
      WASM_ENV_DISPOSING_ERROR,
    ));
    return Ok((promise_value, finalize_slot.clone()));
  }

  #[cfg(feature = "async-runtime")]
  if let Some(reason) = ASYNC_RUNTIME_REGISTRY.deferred_registration_error() {
    deferred.reject(Error::new(crate::Status::GenericFailure, reason));
    return Ok((promise_value, finalize_slot.clone()));
  }

  #[cfg(all(feature = "async-runtime", not(feature = "tokio_rt")))]
  if ASYNC_RUNTIME_REGISTRY.commit_selection(false).is_none() {
    // Pure `async-runtime` build with no registered backend: reject rather than hang. The
    // selection is deliberately NOT frozen, so a later registration can still succeed.
    deferred.reject(Error::new(
      crate::Status::GenericFailure,
      MISSING_RUNTIME_BACKEND_ERROR,
    ));
    return Ok((promise_value, finalize_slot.clone()));
  }

  #[cfg(feature = "async-runtime")]
  let deferred_for_cancel = deferred.clone();
  #[cfg(all(
    feature = "tokio_rt",
    any(
      all(target_family = "wasm", not(target_os = "emscripten"), tokio_unstable),
      napi_emscripten_hosted_tokio,
      not(target_family = "wasm")
    )
  ))]
  let deferred_for_panic = deferred.clone();
  #[cfg(all(
    feature = "tokio_rt",
    target_family = "wasm",
    not(any(
      all(not(target_os = "emscripten"), tokio_unstable),
      napi_emscripten_hosted_tokio
    ))
  ))]
  let deferred_for_threadless = deferred.clone();

  // `fut` drops before `deferred` however the task ends (see `fut_then_settle`).
  let inner = fut_then_settle(fut, deferred, move |output, deferred| {
    match output {
      Ok(settle) => deferred.resolve(move |env| {
        settle(env.raw()).map(|v| unsafe { Unknown::from_raw_unchecked(env.raw(), v) })
      }),
      Err((e, unused_resolver)) => {
        deferred.reject(e);
        // After the rejection is queued, so that a panic in its drop does not replace the error.
        drop(unused_resolver);
      }
    }
    // The output is queued to JavaScript or dropped: the env teardown hook may release the
    // borrows it could hold.
    #[cfg(not(target_family = "wasm"))]
    if let Some(slot) = hand_off_slot {
      slot
        .state
        .fetch_or(SLOT_HANDED_OFF, std::sync::atomic::Ordering::AcqRel);
    }
  });

  #[cfg(feature = "async-runtime")]
  if let Some(backend) = ASYNC_RUNTIME_REGISTRY.commit_selection(cfg!(feature = "tokio_rt")) {
    // Module-export hooks can dispatch here before `start_async_runtime` runs; make sure the
    // backend received its `start()` before its first task.
    ASYNC_RUNTIME_REGISTRY.ensure_started(backend);
    let task = AsyncRuntimeTask::new(
      Box::pin(inner),
      Box::new(move |error| deferred_for_cancel.reject(error)),
    );
    match catch_unwind(AssertUnwindSafe(|| backend.spawn(task))) {
      Ok(Ok(())) => {}
      Ok(Err(rejection)) => {
        // The backend declined and handed the task back untouched: settle the promise
        // with the diagnostic instead of leaving it pending.
        let (task, error) = rejection.into_parts();
        task.reject_with(error);
      }
      // The hook panicked. The task's `Drop` during unwinding already fired the
      // cancellation path unless the future had settled first (first poll commits
      // ownership), so there is nothing left to settle here — only the payload to dispose
      // of without letting a panicking payload `Drop` unwind into the extern "C" trampoline.
      Err(payload) => drop_contained(payload),
    }
    return Ok((promise_value, finalize_slot.clone()));
  }

  #[cfg(feature = "tokio_rt")]
  {
    #[cfg(any(
      all(target_family = "wasm", not(target_os = "emscripten"), tokio_unstable),
      napi_emscripten_hosted_tokio,
      not(target_family = "wasm")
    ))]
    async fn forward_join_panic<
      Data: crate::bindgen_prelude::ToNapiValue,
      Resolver: FnOnce(Env) -> Result<Data>,
    >(
      jh: tokio::task::JoinHandle<()>,
      deferred: JsDeferred<Data, Resolver>,
    ) {
      if let Err(err) = jh.await {
        if let Ok(payload) = err.try_into_panic() {
          deferred.reject(async_task_panic_error(payload));
        }
      }
    }

    #[cfg(any(
      all(target_family = "wasm", not(target_os = "emscripten"), tokio_unstable),
      not(target_family = "wasm")
    ))]
    {
      // The same refusal as `spawn`, before `RT` is touched (see there).
      #[cfg(target_family = "wasm")]
      if wasm_env_disposing() {
        refuse_tokio_helper_during_wasm_env_disposal("spawn");
      }
      // Both spawns under ONE read guard: `shutdown_async_runtime` takes the runtime under the
      // write lock, so once `inner` is accepted the watcher spawn cannot fail. With two guards a
      // shutdown on another thread could slip between them: the watcher spawn would panic,
      // JavaScript would get an exception instead of the promise, and `inner`, dropped later on a
      // worker, would reject the promise no one holds (an unhandled rejection).
      let guard = RT.read().ok();
      let rt = guard
        .as_ref()
        .and_then(|rt| rt.as_ref())
        .expect("Access tokio runtime failed in spawn");
      #[cfg(not(target_family = "wasm"))]
      if let Some(slot) = &task_slot {
        slot
          .on_built_in_runtime
          .store(true, std::sync::atomic::Ordering::Relaxed);
      }
      let jh = rt.spawn(inner);
      // Accepted: the promise is returned to JavaScript below, so a drop of the task now rejects
      // it, even one on this thread (a `current_thread` runtime shut down on the JavaScript
      // thread drops its tasks there). Not before: when the spawn panics (no runtime), the
      // deferred is dropped on this thread unmarked, and cleaned up without a rejection no one
      // could handle.
      deferred_for_panic.mark_returned();
      rt.spawn(forward_join_panic(jh, deferred_for_panic));
      drop(guard);
    }

    #[cfg(napi_emscripten_hosted_tokio)]
    {
      let event_loop = EmscriptenEventLoop::current();
      let handle = event_loop.handle();
      let jh = handle.spawn(inner);
      deferred_for_panic.mark_returned();
      // `spawn_local` keeps a clone of the loop alive until the root settles,
      // so an isolated `EmscriptenEventLoop::new().enter(|| ...)` stays alive
      // for the Promise. Both tasks run on a later host tick.
      event_loop.spawn_local(forward_join_panic(jh, deferred_for_panic));
    }

    #[cfg(all(
      target_family = "wasm",
      not(any(
        all(not(target_os = "emscripten"), tokio_unstable),
        napi_emscripten_hosted_tokio
      ))
    ))]
    {
      // Plain single-threaded wasm targets have no background Tokio worker threads, and
      // `std::thread::spawn(|| block_on(inner))` would trap. So drop the future without running
      // it and reject the deferred with a friendly diagnostic. A registered custom `AsyncRuntime`
      // backend (`async-runtime` builds) is selected above and returns before reaching here.
      drop(inner);
      #[cfg(target_os = "emscripten")]
      let message = "Built-in Tokio async tasks on wasm32-unknown-emscripten require the experimental hosted Tokio LocalEventLoop (needs a Tokio with tokio-rs/tokio#8479, plus --cfg=tokio_unstable --cfg=napi_unstable_emscripten_tokio), or enable async-runtime and register a custom AsyncRuntime backend.";
      #[cfg(not(target_os = "emscripten"))]
      let message = "Built-in Tokio async tasks require a threaded WASI target. Use wasm32-wasip1-threads, or enable async-runtime and register a custom AsyncRuntime backend for wasm32-wasip1.";
      deferred_for_threadless.reject(Error::new(crate::Status::GenericFailure, message));
    }

    Ok((promise_value, finalize_slot))
  }

  // Pure `async-runtime` build: unreachable in practice — the missing-backend check above
  // already returned, and a published backend cannot be unregistered. Kept for type checking.
  #[cfg(all(feature = "async-runtime", not(feature = "tokio_rt")))]
  {
    drop(inner);
    Ok((promise_value, finalize_slot))
  }
}

#[doc(hidden)]
#[allow(clippy::not_unsafe_ptr_arg_deref)]
pub fn execute_tokio_future_with_finalize_callback<
  Data: 'static + Send,
  Fut: 'static + Send + Future<Output = std::result::Result<Data, impl Into<Error>>>,
  Resolver: 'static + FnOnce(sys::napi_env, Data) -> Result<sys::napi_value>,
>(
  env: sys::napi_env,
  fut: Fut,
  resolver: Resolver,
  finalize_callback: Option<Box<dyn FnOnce(sys::napi_env)>>,
) -> Result<sys::napi_value> {
  execute_future_impl(env, fut, resolver, finalize_callback).map(|(promise, _)| promise)
}
