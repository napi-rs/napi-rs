use std::{
  future::Future,
  panic::{catch_unwind, AssertUnwindSafe},
  pin::Pin,
  task::{Context, Poll},
};

use super::spi::drop_contained;
#[cfg(target_family = "wasm")]
use super::wasm_disposal::park_cancel_for_js_thread;
#[cfg(doc)]
use super::{AsyncRuntime, AsyncRuntimeRejection};
use crate::{js_values::TASK_CANCELLED_ERROR, Error};

pub(super) type AsyncRuntimeTaskCancelCallback = Box<dyn FnOnce(Error) + Send + 'static>;

/// Invoke a task's cancellation callback with panic containment.
///
/// Cancellation rejections are best-effort: during environment teardown the promise machinery
/// may already be closing, and the rejection path can then panic (a debug assertion on
/// `napi_closing` from `napi_call_threadsafe_function`). This regularly runs inside
/// [`AsyncRuntimeTask`]'s `Drop` on a backend worker thread — possibly while that thread is
/// already unwinding, where a second panic aborts the process. Contain the panic and drop the
/// rejection instead of unwinding into backend code.
fn invoke_cancel_callback(on_cancel: AsyncRuntimeTaskCancelCallback, error: Error) {
  // On wasm the environment cleanup barrier may want this rejection settled on the JavaScript
  // thread instead of here; see [`WASM_CANCEL_MAILBOX`]. Everywhere else — and whenever the
  // mailbox is closed — this is the unchanged direct invocation.
  #[cfg(target_family = "wasm")]
  let (on_cancel, error) = match park_cancel_for_js_thread(on_cancel, error) {
    Ok(()) => return,
    Err(returned) => returned,
  };
  invoke_cancel_callback_now(on_cancel, error);
}

/// Invoke a cancellation callback on *this* thread, with panic containment.
///
/// Runs on: whichever thread dropped the task — a backend worker in the ordinary case, the
/// JavaScript thread when [`drain_wasm_cancel_mailbox`] replays a parked cancellation.
///
/// [`drain_wasm_cancel_mailbox`]: super::drain_wasm_cancel_mailbox
pub(super) fn invoke_cancel_callback_now(on_cancel: AsyncRuntimeTaskCancelCallback, error: Error) {
  if let Err(payload) = catch_unwind(AssertUnwindSafe(move || on_cancel(error))) {
    drop_contained(payload);
  }
}

/// An opaque unit of work napi submits to a custom [`AsyncRuntime`] backend.
///
/// There is no public constructor: tasks are built only inside napi (wrapping the future behind
/// a generated `#[napi] async fn`, [`crate::Env::spawn_future`], and friends together with the
/// promise-settling machinery).
///
/// Behavioral contract for backends:
/// - it is `Future<Output = ()> + Send + 'static`; poll it to completion,
/// - or drop it: dropping a task before completion fires its cancellation callback exactly once,
///   rejecting the associated JavaScript promise instead of leaving it pending,
/// - or hand it back untouched in an [`AsyncRuntimeRejection`] when declining the submission.
///
/// Dropping a task destroys its captured promise/resolver state on the dropping thread —
/// exactly as the built-in Tokio path does for `Err`-completing futures and for futures dropped
/// at shutdown, so the hazard is not specific to custom backends. The built-in Tokio path rejects
/// the promise of a task dropped at shutdown too, with the same message and code (on native; see
/// `JsDeferred`).
///
/// A cancelled task (dropped, declined, or panicked in `poll`) drops its future before the
/// cancellation callback runs. The callback rejects the promise, and for a generated `async fn`
/// the JavaScript thread then releases the `&self`/`&T` alias guards and deletes the roots of
/// those arguments; the future holds those references, so it must be gone first. A panic from
/// the future's `Drop` is contained and the callback still runs.
///
/// The first poll commits ownership and may run user code immediately. napi wraps every poll in
/// `catch_unwind` on unwind-enabled builds, so a panicking future settles its promise as rejected
/// instead of tearing down the backend's worker; do not add another panic-containment layer.
pub struct AsyncRuntimeTask {
  /// `None` only after a cancellation, which also took `on_cancel`.
  fut: Option<Pin<Box<dyn Future<Output = ()> + Send + 'static>>>,
  on_cancel: Option<AsyncRuntimeTaskCancelCallback>,
}

impl AsyncRuntimeTask {
  pub(super) fn new(
    fut: Pin<Box<dyn Future<Output = ()> + Send + 'static>>,
    on_cancel: AsyncRuntimeTaskCancelCallback,
  ) -> Self {
    Self {
      fut: Some(fut),
      on_cancel: Some(on_cancel),
    }
  }

  /// Settle the task's promise with the given diagnostic (used when a backend declines the
  /// submission), consuming the task without running its future. The regular cancellation
  /// callback is disarmed, so the subsequent drop is a no-op.
  pub(super) fn reject_with(mut self, error: Error) {
    if let Some(on_cancel) = self.on_cancel.take() {
      self.cancel_after_dropping_future(on_cancel, error);
    }
  }

  /// Drop the future, then invoke `on_cancel` (see the type docs for why in this order).
  ///
  /// The future's `Drop` is user code. A panic from it is caught and its payload disposed of
  /// with [`drop_contained`], like a panic from the callback itself: an unwind here would skip
  /// the callback and leave the promise pending, and this often runs inside `Drop`, where a
  /// second unwind aborts.
  fn cancel_after_dropping_future(
    &mut self,
    on_cancel: AsyncRuntimeTaskCancelCallback,
    error: Error,
  ) {
    if let Some(fut) = self.fut.take() {
      if let Err(payload) = catch_unwind(AssertUnwindSafe(move || drop(fut))) {
        drop_contained(payload);
      }
    }
    invoke_cancel_callback(on_cancel, error);
  }
}

impl Future for AsyncRuntimeTask {
  type Output = ();

  fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
    // A backend's worker polls a future another thread built and may hold a stale memory size.
    crate::on_thread_handoff();
    let this = self.get_mut();
    if this.on_cancel.is_none() {
      // Already completed, panicked, or rejected — never touch the inner future again.
      return Poll::Ready(());
    }
    let Some(fut) = this.fut.as_mut() else {
      return Poll::Ready(());
    };
    match catch_unwind(AssertUnwindSafe(|| fut.as_mut().poll(cx))) {
      Ok(Poll::Pending) => Poll::Pending,
      Ok(Poll::Ready(())) => {
        // Completed: disarm the cancellation callback without invoking it.
        this.on_cancel = None;
        Poll::Ready(())
      }
      Err(panic_payload) => {
        // A panicking future settles its promise as rejected rather than aborting the
        // backend's worker thread. Exactly-once is guaranteed by taking the callback.
        if let Some(on_cancel) = this.on_cancel.take() {
          this.cancel_after_dropping_future(on_cancel, async_task_panic_error(panic_payload));
        }
        Poll::Ready(())
      }
    }
  }
}

impl Drop for AsyncRuntimeTask {
  fn drop(&mut self) {
    // Dropping an accepted task before completion (backend shutdown, queue teardown, …)
    // cancels it: the callback fires exactly once and rejects the associated promise.
    if let Some(on_cancel) = self.on_cancel.take() {
      self.cancel_after_dropping_future(
        on_cancel,
        Error::new(crate::Status::GenericFailure, TASK_CANCELLED_ERROR),
      );
    }
  }
}

fn async_task_panic_error(panic_payload: Box<dyn std::any::Any + Send>) -> Error {
  let reason = if let Some(reason) = panic_payload.downcast_ref::<&str>() {
    (*reason).to_string()
  } else if let Some(reason) = panic_payload.downcast_ref::<String>() {
    reason.clone()
  } else {
    "Panic in async function".to_owned()
  };
  // This runs outside poll's `catch_unwind`; a payload whose own `Drop` panics must not
  // unwind into the backend executor.
  drop_contained(panic_payload);
  Error::new(crate::Status::GenericFailure, reason)
}
