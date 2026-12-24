use super::*;

// Identifies the executor whose Rayon pool owns THIS worker thread (or `None`
// when not on a pool worker). Used by `MultiThreadExecutor::block_on` to detect
// a re-entrant (on-pool) call OF THE SAME EXECUTOR and drive the queue
// cooperatively instead of parking the worker. Carrying the executor id (not a
// bare bool) keeps this marker scoped exactly like
// `BlockingOwnerToken.executor_id`: a worker of executor A that re-enters
// `block_on` on executor B must NOT be treated as B's on-pool driver -- it owns
// none of B's accounting, so it parks like any foreign-thread caller rather
// than driving B's queues as an unaccounted within-cap driver. Under the single
// global executor used in production these ids always match, so this is a
// defensive scoping gate (consistent with the blocking-owner machinery), not a
// reachable production change.
#[cfg(napi_runtime_os_threads)]
thread_local! {
  pub(in crate::async_runtime) static ON_POOL_WORKER: std::cell::Cell<Option<u64>> =
    const { std::cell::Cell::new(None) };
  /// Identifies the dedicated timer thread for lifecycle self-wait
  /// prevention. It is deliberately separate from `ON_POOL_WORKER`: the
  /// timer thread must never become a cooperative Rayon scheduler driver.
  pub(in crate::async_runtime) static ON_TIMER_THREAD: std::cell::Cell<Option<u64>> =
    const { std::cell::Cell::new(None) };
}

// Identifies scheduler-driver frames on a pool worker. Unlike
// `ON_POOL_WORKER`, this is not installed by Rayon's worker start hook:
// arbitrary nested Rayon jobs need cooperative `block_on` classification, but
// must not place work in the per-thread LIFO slot because no drain frame may
// remain to consume it after the Rayon job returns.
#[cfg(napi_runtime_os_threads)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::async_runtime) struct SchedulerDriverRole {
  pub(super) executor_id: u64,
  pub(super) can_run_blocking: bool,
}

#[cfg(napi_runtime_os_threads)]
thread_local! {
  pub(in crate::async_runtime) static IN_SCHEDULER_DRIVER:
    std::cell::Cell<Option<SchedulerDriverRole>> =
      const { std::cell::Cell::new(None) };
}

// Per-worker LIFO slot (tokio-style): holds at most ONE
// runnable that was scheduled FROM this pool worker (typically a task the
// currently running runnable just woke). It is popped by this same thread's
// next drain/run_one iteration BEFORE the shared FIFO, so the hot
// wake-then-await ping-pong pattern stays on one core with no queue mutex, no
// wake and no drainer spawn. Tagged with the executor id -- the same scoping
// pattern as `ON_POOL_WORKER` and `BlockingOwnerToken.executor_id` -- so only
// drain/run_one/flush of the SAME executor may pop it.
//
// STRANDING INVARIANT: slot work is invisible to every other
// thread (`finish_draining`'s re-check and `wake_one` cannot see it), so the
// owning thread MUST either run its slot entry or flush it to the shared FIFO
// before it stops draining -- see the flush calls at `drain`'s returns, the
// pre-park flush in `cooperative_block_on`, and `LifoSlotFlushGuard` for
// unwinds. A runnable left here while the thread returns to rayon would be a
// silently lost task and a `queued_runnables` leak.
#[cfg(napi_runtime_os_threads)]
thread_local! {
  pub(in crate::async_runtime) static LIFO_SLOT: std::cell::Cell<Option<(u64, Runnable)>> =
    const { std::cell::Cell::new(None) };
}

#[cfg(napi_runtime_os_threads)]
pub(in crate::async_runtime) struct OnPoolWorkerGuard {
  previous_worker: Option<u64>,
  previous_driver: Option<SchedulerDriverRole>,
}

#[cfg(napi_runtime_os_threads)]
impl OnPoolWorkerGuard {
  // Save the previous marker and install `id`, so nested/re-entrant drains
  // (possibly from different executors on the same thread) restore the exact
  // prior executor id on drop instead of unconditionally clearing it.
  pub(in crate::async_runtime) fn enter(id: u64) -> Self {
    Self::enter_with_role(id, true)
  }

  fn enter_with_role(id: u64, can_run_blocking: bool) -> Self {
    Self {
      previous_worker: ON_POOL_WORKER.with(|flag| flag.replace(Some(id))),
      previous_driver: IN_SCHEDULER_DRIVER.with(|flag| {
        flag.replace(Some(SchedulerDriverRole {
          executor_id: id,
          can_run_blocking,
        }))
      }),
    }
  }
}

#[cfg(napi_runtime_os_threads)]
impl Drop for OnPoolWorkerGuard {
  fn drop(&mut self) {
    IN_SCHEDULER_DRIVER.with(|flag| flag.set(self.previous_driver));
    ON_POOL_WORKER.with(|flag| flag.set(self.previous_worker));
  }
}

#[cfg(napi_runtime_os_threads)]
pub(in crate::async_runtime) struct WorkerLifecycle {
  remaining: Mutex<usize>,
  handles: Mutex<Option<Vec<std::thread::JoinHandle<()>>>>,
}

#[cfg(napi_runtime_os_threads)]
impl WorkerLifecycle {
  pub(super) fn new(worker_threads: usize) -> Arc<Self> {
    Arc::new(Self {
      remaining: Mutex::new(worker_threads),
      handles: Mutex::new(Some(Vec::with_capacity(worker_threads))),
    })
  }

  pub(super) fn retain(&self, handle: std::thread::JoinHandle<()>) {
    self
      .handles
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner)
      .as_mut()
      .expect("runtime worker handles already joined")
      .push(handle);
  }

  pub(super) fn worker_exited(&self) {
    let mut remaining = self
      .remaining
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    *remaining = remaining
      .checked_sub(1)
      .expect("runtime worker exit count underflow");
  }

  pub(in crate::async_runtime) fn wait_for_all_workers(&self) {
    let handles = self
      .handles
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner)
      .take()
      .expect("runtime worker handles already joined");
    for handle in handles {
      if let Err(payload) = crate::sync::join(handle) {
        discard_panic_payload(payload);
      }
    }
  }

  #[cfg(test)]
  pub(in crate::async_runtime) fn remaining(&self) -> usize {
    *self
      .remaining
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner)
  }
}
