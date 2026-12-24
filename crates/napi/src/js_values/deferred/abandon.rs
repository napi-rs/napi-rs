#[cfg(feature = "deferred_trace")]
use super::trace::DeferredTrace;
#[cfg(doc)]
use super::{handle::DeferredHandle, DeferredInner, JsDeferred};
use super::{
  settle::{AbandonReason, DeferredData, Outcome, SettleTarget},
  DeferredHandleScope,
};
use crate::{bindgen_runtime::ToNapiValue, sys, Env, Result};

/// [`DeferredHandle::origin`] of a user deferred (`Env::create_deferred`).
pub(super) const ORIGIN_USER: u8 = 0;
/// [`DeferredHandle::origin`] of a task's deferred whose promise is not sure to reach
/// JavaScript yet.
#[cfg(any(
  test,
  all(
    not(feature = "noop"),
    any(feature = "tokio_rt", feature = "async-runtime")
  )
))]
pub(super) const ORIGIN_TASK: u8 = 1;
/// [`DeferredHandle::origin`] of a task's deferred whose promise is handed to JavaScript.
pub(super) const ORIGIN_TASK_RETURNED: u8 = 2;

/// What the `Drop` of the last [`DeferredInner`] does with a promise still pending.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum AbandonAction {
  /// Clean up now, on this thread (its JavaScript thread): [`abandon_on_js_thread`].
  Sync,
  /// Queue an [`Outcome::Abandon`] item to the JavaScript thread.
  Queue(Option<AbandonReason>),
}

/// The abandon rule (see [`JsDeferred`]).
///
/// * Another thread: the deferred was sent away, so its promise went to JavaScript: reject it.
/// * Its JavaScript thread, a task's promise already handed to JavaScript (a `current_thread`
///   runtime shut down on the JavaScript thread drops its tasks there): reject it.
/// * Its JavaScript thread otherwise: clean up at once, before control returns to JavaScript.
///   In deferred mode that resolves the `napi_deferred` with an inert thenable, which the env
///   refuses while an exception is pending: then queue the cleanup instead, so the exception is
///   never touched. A thenable slot is freed without running JavaScript, so always at once.
///
/// `exception_pending` is only asked for (and only meaningful) on the JavaScript thread with a
/// deferred target.
pub(super) fn abandon_action(
  on_owner: bool,
  origin: u8,
  is_deferred: bool,
  exception_pending: bool,
) -> AbandonAction {
  if !on_owner {
    return AbandonAction::Queue(Some(if origin == ORIGIN_USER {
      AbandonReason::DeferredDropped
    } else {
      AbandonReason::TaskDropped
    }));
  }
  if origin == ORIGIN_TASK_RETURNED {
    return AbandonAction::Queue(Some(AbandonReason::TaskDropped));
  }
  if is_deferred && exception_pending {
    return AbandonAction::Queue(None);
  }
  AbandonAction::Sync
}

/// The trace reference a deferred carries, or nothing without `deferred_trace`. Lets
/// [`QueueAbandon`] have one signature for both builds.
#[cfg(feature = "deferred_trace")]
pub(super) type MaybeTrace = Option<DeferredTrace>;
#[cfg(not(feature = "deferred_trace"))]
pub(super) type MaybeTrace = ();

/// Builds and queues the abandon item of one `JsDeferred<Data, Resolver>` (see [`queue_abandon`]).
/// A plain function pointer, so [`DeferredInner`] needs no type parameter.
pub(super) type QueueAbandon = unsafe fn(
  sys::napi_threadsafe_function,
  SettleTarget,
  MaybeTrace,
  Option<AbandonReason>,
) -> sys::napi_status;

/// Cleans up the promise of a `JsDeferred` dropped unsettled, on its env's JavaScript thread with
/// the env alive, and leaves it pending: frees the `napi_deferred` (an inert thenable, refused
/// and so leaked, 16 B, while the env cannot run JavaScript), releases the threadsafe function's
/// thread count, deletes the trace reference and frees the thenable slot. Runs from the `Drop`
/// itself (`open_scope`: it may run outside any napi callback, where Node has no handle scope),
/// or from the queued [`Outcome::Abandon`]`(None)` item (the dispatch has a scope open).
///
/// Never reads, clears or replaces a pending exception that is not its own. Called without the
/// `pending_tsfn` lock: the release can run the finalize callback at once, which takes it.
pub(super) fn abandon_on_js_thread(
  env: sys::napi_env,
  tsfn: sys::napi_threadsafe_function,
  target: SettleTarget,
  trace: MaybeTrace,
  open_scope: bool,
) {
  if let SettleTarget::Deferred(deferred) = target {
    let scope = if open_scope {
      DeferredHandleScope::open(env)
    } else {
      None
    };
    // No scope where one is needed: make no handle, and leak the 16 B deferred.
    if !open_scope || scope.is_some() {
      // Returns at once with an exception pending; clears only the exceptions it made.
      crate::async_work::release_deferred_pending(env, deferred);
    }
    drop(scope);
  }
  unsafe {
    sys::napi_release_threadsafe_function(tsfn, sys::ThreadsafeFunctionReleaseMode::release)
  };
  // Deferred mode. Thenable mode keeps the reference in the slot, which `release` deletes.
  #[cfg(feature = "deferred_trace")]
  if let Some(trace) = trace {
    unsafe { sys::napi_delete_reference(env, trace.0) };
  }
  #[cfg(not(feature = "deferred_trace"))]
  let () = trace;
  // No JavaScript, no handle: legal with an exception pending and during teardown.
  target.release(env);
}

/// [`QueueAbandon`] for one `Data` / `Resolver`: queues an [`Outcome::Abandon`] item. The item
/// holds no resolver, a trace reference with no `Drop`, an empty callback slot and at most a
/// [`AbandonReason`] tag: nothing user-owned, so an item the host never delivers leaks only
/// napi-rs state (this box, the empty slot, the trace reference). A call that queued nothing
/// hands the item back, and it is freed here, under the caller's lock; that runs no user code.
pub(super) unsafe fn queue_abandon<Data: ToNapiValue, Resolver: FnOnce(Env) -> Result<Data>>(
  tsfn: sys::napi_threadsafe_function,
  target: SettleTarget,
  trace: MaybeTrace,
  reason: Option<AbandonReason>,
) -> sys::napi_status {
  #[cfg(not(feature = "deferred_trace"))]
  let () = trace;
  let item = Box::into_raw(Box::new(DeferredData::<Data, Resolver> {
    outcome: Outcome::Abandon(reason),
    target,
    #[cfg(feature = "deferred_trace")]
    trace,
    tsfn,
    // Empty. The settle-time callback stays with the dropping thread (see the `Drop`).
    finalize_callback: Default::default(),
  }));
  let status = unsafe {
    sys::napi_call_threadsafe_function(tsfn, item.cast(), sys::ThreadsafeFunctionCallMode::blocking)
  };
  if status != sys::Status::napi_ok {
    drop(unsafe { Box::from_raw(item) });
  }
  status
}

/// After a `napi_call_threadsafe_function` on a deferred's threadsafe function. `napi_closing`
/// used up our thread count. Any other failure did not: release it, so the threadsafe function
/// cannot stay alive (it is ref'd: it would keep the event loop alive). Called under the
/// `pending_tsfn` lock, so the finalize callback (which takes the lock) cannot let the host free
/// the threadsafe function before the call is done with it. Used by the abandon only: the settle
/// path keeps its old handling of a failed call.
pub(super) fn release_unqueued_count(
  tsfn: sys::napi_threadsafe_function,
  status: sys::napi_status,
) {
  if status != sys::Status::napi_ok && status != sys::Status::napi_closing {
    unsafe {
      sys::napi_release_threadsafe_function(tsfn, sys::ThreadsafeFunctionReleaseMode::release)
    };
  }
}

/// The abandon rule, row by row: every combination of thread, origin, settle target and pending
/// exception.
#[cfg(test)]
mod abandon_action_tests {
  use super::AbandonAction::{Queue, Sync};
  use super::*;

  const U: u8 = ORIGIN_USER;
  const T: u8 = ORIGIN_TASK;
  const R: u8 = ORIGIN_TASK_RETURNED;
  const REJECT_DROPPED: AbandonAction = Queue(Some(AbandonReason::DeferredDropped));
  const REJECT_TASK: AbandonAction = Queue(Some(AbandonReason::TaskDropped));
  const QUEUE_CLEANUP: AbandonAction = Queue(None);

  #[test]
  fn abandon_action_table() {
    // (on_owner, origin, is_deferred, exception_pending, expected)
    let table = [
      (false, U, false, false, REJECT_DROPPED),
      (false, U, false, true, REJECT_DROPPED),
      (false, U, true, false, REJECT_DROPPED),
      (false, U, true, true, REJECT_DROPPED),
      (false, T, false, false, REJECT_TASK),
      (false, T, false, true, REJECT_TASK),
      (false, T, true, false, REJECT_TASK),
      (false, T, true, true, REJECT_TASK),
      (false, R, false, false, REJECT_TASK),
      (false, R, false, true, REJECT_TASK),
      (false, R, true, false, REJECT_TASK),
      (false, R, true, true, REJECT_TASK),
      (true, U, false, false, Sync),
      (true, U, false, true, Sync),
      (true, U, true, false, Sync),
      (true, U, true, true, QUEUE_CLEANUP),
      (true, T, false, false, Sync),
      (true, T, false, true, Sync),
      (true, T, true, false, Sync),
      (true, T, true, true, QUEUE_CLEANUP),
      (true, R, false, false, REJECT_TASK),
      (true, R, false, true, REJECT_TASK),
      (true, R, true, false, REJECT_TASK),
      (true, R, true, true, REJECT_TASK),
    ];
    assert_eq!(table.len(), 2 * 3 * 2 * 2);
    for (on_owner, origin, is_deferred, exception_pending, expected) in table {
      assert_eq!(
        abandon_action(on_owner, origin, is_deferred, exception_pending),
        expected,
        "on_owner={on_owner} origin={origin} is_deferred={is_deferred} exception_pending={exception_pending}",
      );
    }
  }
}

/// The order of the abandon in the `Drop` of the last [`DeferredInner`], with a fake queue call:
/// no napi call is made (the drop runs on a thread other than the deferred's, with the item
/// accepted).
#[cfg(test)]
mod abandon_order_tests {
  use std::ptr;
  use std::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering};
  use std::sync::{Arc, Mutex, RwLock};

  use super::super::{handle::DeferredHandle, DeferredInner, FinalizeCallback};
  use super::*;

  /// What the fake queue call saw: 0 not called, 1 the callback was already dropped, 2 it was not.
  static QUEUED: AtomicU8 = AtomicU8::new(0);
  static CALLBACK_DROPPED: AtomicBool = AtomicBool::new(false);

  struct SetOnDrop;

  impl Drop for SetOnDrop {
    fn drop(&mut self) {
      CALLBACK_DROPPED.store(true, Ordering::SeqCst);
    }
  }

  unsafe fn fake_queue(
    _tsfn: sys::napi_threadsafe_function,
    _target: SettleTarget,
    _trace: MaybeTrace,
    _reason: Option<AbandonReason>,
  ) -> sys::napi_status {
    let seen = if CALLBACK_DROPPED.load(Ordering::SeqCst) {
      1
    } else {
      2
    };
    QUEUED.store(seen, Ordering::SeqCst);
    sys::Status::napi_ok
  }

  /// The last clone of a deferred that `owner_thread` made, its slot holding `tsfn`, and its
  /// settle-time callback slot holding a callback that sets `CALLBACK_DROPPED` when dropped.
  #[allow(clippy::arc_with_non_send_sync)]
  fn last_clone(tsfn: Option<sys::napi_threadsafe_function>) -> (DeferredInner, FinalizeCallback) {
    let owner_thread = std::thread::spawn(|| std::thread::current().id())
      .join()
      .unwrap();
    let handle = Arc::new(DeferredHandle {
      pending_tsfn: Mutex::new(tsfn),
      owners: AtomicUsize::new(1),
      env: ptr::null_mut(),
      owner_thread,
      origin: AtomicU8::new(ORIGIN_TASK_RETURNED),
      teardown_cancel: std::sync::OnceLock::new(),
    });
    let guard = SetOnDrop;
    let callback: Box<dyn FnOnce(sys::napi_env)> = Box::new(move |_| drop(guard));
    let finalize_callback: FinalizeCallback = Arc::new(RwLock::new(Some(callback)));
    let inner = DeferredInner {
      handle,
      target: SettleTarget::Deferred(ptr::null_mut()),
      #[cfg(feature = "deferred_trace")]
      trace: None,
      finalize_callback: finalize_callback.clone(),
      abandon: fake_queue,
    };
    (inner, finalize_callback)
  }

  /// One test: the two cases share the statics.
  #[test]
  fn abandon_drops_the_callback_before_queuing_and_leaves_a_settles() {
    // Dropped unsettled on another thread: the rejection is queued after the settle-time
    // callback (and the borrows it holds) is gone.
    let (inner, slot) = last_clone(Some(0x1000usize as sys::napi_threadsafe_function));
    drop(inner);
    assert_eq!(
      QUEUED.load(Ordering::SeqCst),
      1,
      "queued before the callback dropped"
    );
    assert!(CALLBACK_DROPPED.load(Ordering::SeqCst));
    assert!(slot.read().unwrap().is_none());

    // Settled: the queued settle (here `slot`) owns the callback, which stays in the slot.
    QUEUED.store(0, Ordering::SeqCst);
    CALLBACK_DROPPED.store(false, Ordering::SeqCst);
    let (inner, slot) = last_clone(None);
    drop(inner);
    assert_eq!(QUEUED.load(Ordering::SeqCst), 0);
    assert!(!CALLBACK_DROPPED.load(Ordering::SeqCst));
    assert!(slot.read().unwrap().is_some());
    drop(slot);
    assert!(CALLBACK_DROPPED.load(Ordering::SeqCst));
  }
}

/// The abandon in the `Drop` of the last [`DeferredInner`] when its settle-time callback holds a
/// capture whose `Drop` panics: the abandon still runs (the rejection is queued and the slot
/// emptied), and the panic still reaches the caller, afterwards. Own statics: the tests of one
/// binary run in parallel.
#[cfg(test)]
mod abandon_panicking_callback_tests {
  use std::ptr;
  use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};
  use std::sync::{Arc, Mutex, RwLock};

  use super::super::{handle::DeferredHandle, DeferredInner, FinalizeCallback};
  use super::*;

  static QUEUE_CALLS: AtomicUsize = AtomicUsize::new(0);

  struct PanicOnDrop;

  impl Drop for PanicOnDrop {
    fn drop(&mut self) {
      panic!("settle-time callback capture panicked in drop");
    }
  }

  unsafe fn fake_queue(
    _tsfn: sys::napi_threadsafe_function,
    _target: SettleTarget,
    _trace: MaybeTrace,
    _reason: Option<AbandonReason>,
  ) -> sys::napi_status {
    QUEUE_CALLS.fetch_add(1, Ordering::SeqCst);
    sys::Status::napi_ok
  }

  #[test]
  #[allow(clippy::arc_with_non_send_sync)]
  fn a_panicking_callback_drop_does_not_skip_the_abandon() {
    // Made on another thread: the drop below queues the rejection (no napi call).
    let owner_thread = std::thread::spawn(|| std::thread::current().id())
      .join()
      .unwrap();
    let handle = Arc::new(DeferredHandle {
      pending_tsfn: Mutex::new(Some(0x1000usize as sys::napi_threadsafe_function)),
      owners: AtomicUsize::new(1),
      env: ptr::null_mut(),
      owner_thread,
      origin: AtomicU8::new(ORIGIN_TASK_RETURNED),
      teardown_cancel: std::sync::OnceLock::new(),
    });
    let guard = PanicOnDrop;
    let callback: Box<dyn FnOnce(sys::napi_env)> = Box::new(move |_| drop(guard));
    let finalize_callback: FinalizeCallback = Arc::new(RwLock::new(Some(callback)));
    let inner = DeferredInner {
      handle: handle.clone(),
      target: SettleTarget::Deferred(ptr::null_mut()),
      #[cfg(feature = "deferred_trace")]
      trace: None,
      finalize_callback: finalize_callback.clone(),
      abandon: fake_queue,
    };

    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || drop(inner)));
    let payload = result.expect_err("the capture's panic reaches the caller");
    assert_eq!(
      payload.downcast_ref::<&str>().copied(),
      Some("settle-time callback capture panicked in drop")
    );
    assert_eq!(
      QUEUE_CALLS.load(Ordering::SeqCst),
      1,
      "the abandon ran once"
    );
    assert!(!handle.pending_tsfn.is_poisoned());
    assert!(handle.pending_tsfn.lock().unwrap().is_none());
    assert!(finalize_callback.read().unwrap().is_none());
  }
}
