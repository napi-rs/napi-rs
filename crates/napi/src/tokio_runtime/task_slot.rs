#[cfg(feature = "tokio_rt")]
use super::built_in_tokio::built_in_runtime_handle;
use super::erased_future::{ErasedFuture, ErasedOutput};
use super::execute::task_cancelled_output;
#[cfg(feature = "async-runtime")]
use super::registry::enter_backend_for_teardown;
use crate::sys;

/// How long the env teardown hooks of one env wait, in total, for polls of their tasks' futures
/// that run on other threads right now, before they give up cancelling those tasks (see
/// [`TaskSlot`]). A poll normally returns in microseconds; one that blocks on the JavaScript
/// thread (a blocking threadsafe function call, a channel the JavaScript thread would feed)
/// never returns while a hook waits.
///
/// One budget per env teardown, not per hook: the first hook that finds a poll running starts
/// it, and later hooks of the same env only wait for what is left. So any number of stuck polls
/// add at most this much to a worker teardown. Once it is spent, a hook still takes every task
/// whose future is idle, and gives up at once on one whose poll runs. The start is kept in the
/// env's registration record, which the env's teardown removes after these hooks ran.
///
/// When the env is the last one, the runtime shutdown (`shutdown_tokio_runtime`) runs after these
/// hooks and waits up to its own 100 ms for the threads of polls that still run. So with a stuck
/// poll, the teardown of the last env can take up to 200 ms: this budget, then that wait.
const TEARDOWN_CANCEL_BUDGET: std::time::Duration = std::time::Duration::from_millis(100);

/// [`TaskSlot::state`]: no bit set means the future is in the slot and nobody touches it.
/// A thread polls or drops the future in the slot.
pub(super) const SLOT_BUSY: u8 = 1;
/// The teardown hook stopped waiting for the poll that runs now: that poll drops the future.
const SLOT_GAVE_UP: u8 = 2;
/// The future is gone (finished, dropped) or the hook owns it. Never cleared.
const SLOT_DONE: u8 = 4;
/// The future returned ready: its output is on its way to the settle. Set before `SLOT_DONE`.
const SLOT_READY: u8 = 8;
/// The settle handed the output off: queued it to JavaScript, or dropped it. Set after
/// `SLOT_READY`, by the task, once `JsDeferred::resolve` / `reject` returned.
pub(super) const SLOT_HANDED_OFF: u8 = 16;

/// A [`FinalizeCallback`] slot that does not keep the callback alive.
///
/// [`FinalizeCallback`]: crate::js_values::FinalizeCallback
type WeakFinalizeCallback =
  std::sync::Weak<std::sync::RwLock<Option<Box<dyn FnOnce(sys::napi_env)>>>>;

/// The future of a generated `#[napi] async fn` call, shared with its deferred's env teardown
/// hook (napi-rs#3748).
///
/// Env teardown (a terminated worker) finalizes every wrapped object, also a `#[napi]` class
/// instance the future still borrows through `&self`, `&mut self` or a `&T` argument. The hook
/// runs before that, on the JavaScript thread with the env alive: it takes the future and drops
/// it there, then releases the call's borrow scope (the settle-time callback) against the live
/// env. The finalizer then frees the instance as usual. A poll that runs on another thread at
/// that moment owns the future (`SLOT_BUSY`); the hook waits for it, within the env's
/// [`TEARDOWN_CANCEL_BUDGET`], and then leaves the drop to that poll (`SLOT_GAVE_UP`).
///
/// A future that returned ready is gone, but its output may still borrow the instance (the
/// output of an `async fn(&self)` may hold `&self`) until the settle hands it off
/// (`SLOT_READY`, then `SLOT_HANDED_OFF`): the hook releases the borrows only after that, waiting
/// within the same budget. When the budget runs out first, it leaves them held (the instance is
/// kept, leaked), as for a poll it gave up on.
///
/// The budget bounds only those waits, not the drop of an idle future: its `Drop` runs on the
/// terminating worker's JavaScript thread for as long as it takes, and must not wait on that
/// worker (see `CancelOnTeardown`).
///
/// No lock: a poll is one compare-exchange and one store around the inner poll.
pub(super) struct TaskSlot {
  pub(super) state: std::sync::atomic::AtomicU8,
  /// Read and written only by the thread that set `SLOT_BUSY`, or that moved the state from
  /// empty to `SLOT_DONE`.
  pub(super) fut: std::cell::UnsafeCell<Option<ErasedFuture>>,
  /// The waker of the last poll that returned pending, to finish the task once the hook dropped
  /// its future. Guarded like `fut`.
  pub(super) waker: std::cell::UnsafeCell<Option<std::task::Waker>>,
  /// The settle-time callback slot of the call's deferred: the release of its borrow scope.
  /// Weak: the deferred's clones own it, so when they all drop unsettled (a runtime shutdown
  /// drops the task) the callback drops with the last one, at once, as without this slot. A
  /// strong `Arc` here kept it, and the borrows, until the env teardown.
  pub(super) finalize: WeakFinalizeCallback,
  /// The task was spawned on the built-in Tokio runtime, not on a custom `AsyncRuntime`
  /// backend: the hook drops its future inside that runtime. Set on the JavaScript thread
  /// before the spawn, read there by the hook.
  #[cfg(feature = "tokio_rt")]
  pub(super) on_built_in_runtime: std::sync::atomic::AtomicBool,
}

// SAFETY: `fut` and `waker` are only touched by the thread that owns them through `state` (see
// the field docs), and both are `Send`. `finalize` points to a `!Send` boxed callback: it is
// taken and called only by `cancel_claimed`, on the env's JavaScript thread; anywhere else only
// the `Weak` is dropped, as every `JsDeferred` clone already drops its `Arc` of the same slot on
// any thread.
unsafe impl Send for TaskSlot {}
unsafe impl Sync for TaskSlot {}

impl TaskSlot {
  /// Takes the future (and the waker) out of the slot. The caller owns the slot.
  unsafe fn take(&self) -> (Option<ErasedFuture>, Option<std::task::Waker>) {
    unsafe { ((*self.fut.get()).take(), (*self.waker.get()).take()) }
  }

  /// Waits for the slot to be free and takes it for the hook (`SLOT_DONE`). `false` when the
  /// hook gave up instead: the poll that runs now drops the future. Waits only within `env`'s
  /// teardown budget (see [`TEARDOWN_CANCEL_BUDGET`]), which the first wait starts.
  fn claim_for_teardown(&self, env: sys::napi_env) -> bool {
    self.claim_until(
      || {
        crate::bindgen_runtime::env_registration::teardown_cancel_deadline(
          env,
          TEARDOWN_CANCEL_BUDGET,
        )
      },
      || {},
    )
  }

  /// [`Self::claim_for_teardown`] with its deadline, asked for only when a poll runs, and
  /// `on_busy`, called each time it finds a poll running (a test waits for it).
  fn claim_until(
    &self,
    deadline: impl FnOnce() -> std::time::Instant,
    mut on_busy: impl FnMut(),
  ) -> bool {
    use std::sync::atomic::Ordering;
    let mut deadline = Some(deadline);
    let mut until = None;
    loop {
      match self
        .state
        .compare_exchange(0, SLOT_DONE, Ordering::AcqRel, Ordering::Acquire)
      {
        Ok(_) => return true,
        // Finished or dropped: the slot is empty, take it anyway.
        Err(state) if state & SLOT_DONE != 0 => return true,
        Err(_) => on_busy(),
      }
      let until = *until.get_or_insert_with(|| {
        deadline
          .take()
          .map_or_else(std::time::Instant::now, |f| f())
      });
      if std::time::Instant::now() >= until {
        return self.stop_waiting();
      }
      std::thread::sleep(std::time::Duration::from_micros(50));
    }
  }

  /// The wait is over: gives the future to the poll that runs now (`false`), unless the slot is
  /// free or done after all, then takes it for the hook (`true`).
  fn stop_waiting(&self) -> bool {
    use std::sync::atomic::Ordering;
    let previous = self.state.fetch_or(SLOT_GAVE_UP, Ordering::AcqRel);
    // A poll that finished leaves `SLOT_BUSY | SLOT_DONE`: the future is gone, the slot is the
    // hook's. Checked before `SLOT_BUSY`, or the hook would skip the release for nothing.
    if previous & SLOT_DONE != 0 {
      return true;
    }
    if previous & SLOT_BUSY != 0 {
      return false;
    }
    // The poll returned pending meanwhile: the slot is free after all.
    self.state.fetch_or(SLOT_DONE, Ordering::AcqRel);
    true
  }

  /// Once the hook holds the slot: waits until no output of the future can still borrow the
  /// instance, that is, the future never returned ready, or the settle handed its output off.
  /// `false` when `deadline` (asked for only when it has to wait) passed first. `on_wait` is
  /// called each time it finds the output in flight (a test sets the hand-off from it).
  fn wait_for_hand_off(
    &self,
    deadline: impl FnOnce() -> std::time::Instant,
    mut on_wait: impl FnMut(),
  ) -> bool {
    use std::sync::atomic::Ordering;
    let mut deadline = Some(deadline);
    let mut until = None;
    loop {
      let state = self.state.load(Ordering::Acquire);
      if state & SLOT_READY == 0 || state & SLOT_HANDED_OFF != 0 {
        return true;
      }
      on_wait();
      let until = *until.get_or_insert_with(|| {
        deadline
          .take()
          .map_or_else(std::time::Instant::now, |f| f())
      });
      if std::time::Instant::now() >= until {
        return false;
      }
      std::thread::sleep(std::time::Duration::from_micros(50));
    }
  }
}

impl crate::js_values::CancelOnTeardown for TaskSlot {
  fn cancel_on_teardown(&self, env: sys::napi_env) {
    if self.claim_for_teardown(env) {
      self.cancel_claimed(env);
    }
  }
}

impl TaskSlot {
  /// The hook's part once it holds the slot: drop the future, release the borrows, wake the
  /// task. Nothing here may unwind into the hook, an `extern "C"` callback.
  fn cancel_claimed(&self, env: sys::napi_env) {
    self.cancel_claimed_until(
      env,
      || {
        crate::bindgen_runtime::env_registration::teardown_cancel_deadline(
          env,
          TEARDOWN_CANCEL_BUDGET,
        )
      },
      || {},
    )
  }

  /// [`Self::cancel_claimed`] with the deadline and `on_wait` of its wait for the hand-off of
  /// an output (see [`Self::wait_for_hand_off`]).
  fn cancel_claimed_until(
    &self,
    env: sys::napi_env,
    deadline: impl FnOnce() -> std::time::Instant,
    on_wait: impl FnMut(),
  ) {
    // SAFETY: the caller claimed the slot.
    let (fut, waker) = unsafe { self.take() };
    // The future is Send: dropping it here is fine.
    // The drop runs synchronously on the terminating worker's JavaScript thread, and nothing
    // bounds it: a `Drop` that blocks delays `worker.terminate()` by as long as it blocks, and one
    // that waits on the terminating worker itself never returns (see `CancelOnTeardown`). The
    // teardown budget bounds only the hook's waits (for a poll on another thread, for the hand-off
    // of an output).
    // It is dropped inside the runtime it was spawned on: a drop may spawn a task (a pooled
    // connection that returns to its pool), which panics with no runtime entered. A task on the
    // built-in Tokio runtime enters it; if the runtime is already shut down, it is dropped
    // without one. A task on a custom `AsyncRuntime` backend enters it through
    // `AsyncRuntime::enter` (see `enter_backend_for_teardown`).
    crate::bindgen_runtime::catch_unwind_safely(move || {
      #[cfg(feature = "tokio_rt")]
      let on_built_in_runtime = self
        .on_built_in_runtime
        .load(std::sync::atomic::Ordering::Relaxed);
      #[cfg(feature = "tokio_rt")]
      let handle = (on_built_in_runtime && fut.is_some())
        .then(built_in_runtime_handle)
        .flatten();
      #[cfg(feature = "tokio_rt")]
      let _entered = handle.as_ref().map(|handle| handle.enter());
      // Declared after `_entered`: dropped before it, right after the future.
      #[cfg(feature = "async-runtime")]
      let _backend_entered = {
        #[cfg(feature = "tokio_rt")]
        let on_backend = !on_built_in_runtime;
        #[cfg(not(feature = "tokio_rt"))]
        let on_backend = true;
        (on_backend && fut.is_some())
          .then(enter_backend_for_teardown)
          .flatten()
      };
      drop(fut);
    });
    // A future that returned ready left its output to the task, which settles it on its thread:
    // the output may still borrow the instance (`&self` in the output of an `async fn(&self)`)
    // until the settle queued or dropped it. Wait for that, within the env's teardown budget.
    // When the budget runs out first, the borrows stay held: the callback drops unrun with the
    // last clone of the deferred (its borrows are abandoned, the instance is kept, leaked), as for
    // a poll the hook gave up on.
    if self.wait_for_hand_off(deadline, on_wait) {
      // Nothing holds the borrows now: release them with the live env, as a settle would. Gone
      // when every clone of the deferred dropped: the callback dropped with the last one.
      let finalize = self.finalize.upgrade().and_then(|slot| {
        slot
          .write()
          .unwrap_or_else(std::sync::PoisonError::into_inner)
          .take()
      });
      if let Some(finalize) = finalize {
        crate::bindgen_runtime::catch_unwind_safely(move || finalize(env));
      }
    }
    // Lets the task finish (its next poll finds the slot done) instead of staying parked. The
    // waker comes from the executor, a custom one too, and may panic.
    if let Some(waker) = waker {
      crate::bindgen_runtime::catch_unwind_safely(move || waker.wake());
    }
  }
}

/// Drops the future in the slot and marks it done if a poll or a drop of it unwinds.
pub(super) struct BusyGuard<'a>(pub(super) Option<&'a TaskSlot>);

impl Drop for BusyGuard<'_> {
  fn drop(&mut self) {
    if let Some(slot) = self.0.take() {
      // SAFETY: this thread set `SLOT_BUSY`.
      let (fut, waker) = unsafe { slot.take() };
      // Both drops are contained, so the slot is always marked done, also while a poll panic
      // unwinds through this guard.
      crate::bindgen_runtime::catch_unwind_safely(move || drop(fut));
      crate::bindgen_runtime::catch_unwind_safely(move || drop(waker));
      slot
        .state
        .fetch_or(SLOT_DONE, std::sync::atomic::Ordering::AcqRel);
    }
  }
}

pub(super) fn poll_task_slot(
  slot: &TaskSlot,
  cx: &mut std::task::Context<'_>,
) -> std::task::Poll<ErasedOutput> {
  use std::sync::atomic::Ordering;
  if slot
    .state
    .compare_exchange(0, SLOT_BUSY, Ordering::AcqRel, Ordering::Acquire)
    .is_err()
  {
    // Done, or taken by the teardown hook.
    return std::task::Poll::Ready(task_cancelled_output());
  }
  let mut guard = BusyGuard(Some(slot));
  // SAFETY: this thread set `SLOT_BUSY`.
  let fut = unsafe { &mut *slot.fut.get() };
  let Some(inner) = fut.as_mut() else {
    return std::task::Poll::Ready(task_cancelled_output());
  };
  let poll = inner.as_mut().poll(cx);
  if poll.is_ready() {
    // Before the slot is done: a hook that finds it done then waits for the hand-off of the
    // output (see `TaskSlot::wait_for_hand_off`).
    slot.state.fetch_or(SLOT_READY, Ordering::AcqRel);
    // The guard drops the finished future, then marks the slot done.
    drop(guard);
    return poll;
  }
  // SAFETY: this thread set `SLOT_BUSY`.
  let waker = unsafe { &mut *slot.waker.get() };
  if !waker.as_ref().is_some_and(|w| w.will_wake(cx.waker())) {
    *waker = Some(cx.waker().clone());
  }
  if slot
    .state
    .compare_exchange(SLOT_BUSY, 0, Ordering::AcqRel, Ordering::Acquire)
    .is_ok()
  {
    guard.0 = None;
    return std::task::Poll::Pending;
  }
  // The teardown hook stopped waiting for this poll: the guard drops the future here.
  drop(guard);
  std::task::Poll::Ready(task_cancelled_output())
}

#[cfg(test)]
mod tests;
