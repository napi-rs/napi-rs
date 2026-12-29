use super::*;

// The executor whose Rayon pool owns THIS worker thread (`None` off the pool).
// `MultiThreadExecutor::block_on` uses it to drive the queue cooperatively on a
// re-entrant call instead of parking the worker. It carries the executor id,
// not a bare bool, for the same scoping as `BlockingOwnerToken.executor_id`: a
// worker of executor A that enters `block_on` on executor B owns none of B's
// accounting, so it must park like any foreign-thread caller rather than drive
// B's queues as an unaccounted driver. Production has a single global executor,
// so there the ids always match and the check is defensive.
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
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::async_runtime) struct SchedulerDriverRole {
  pub(super) executor_id: u64,
  pub(super) can_run_blocking: bool,
}

thread_local! {
  pub(in crate::async_runtime) static IN_SCHEDULER_DRIVER:
    std::cell::Cell<Option<SchedulerDriverRole>> =
      const { std::cell::Cell::new(None) };
}

// Per-worker LIFO slot (tokio-style): at most ONE runnable that was scheduled
// FROM this worker, typically a task the running runnable just woke. The same
// thread pops it BEFORE the shared FIFO, so the hot wake-then-await ping-pong
// stays on one core with no shared queue, no wake and no drainer spawn. Tagged
// with the executor id, scoped like `ON_POOL_WORKER`: only the SAME executor
// may pop it.
//
// STRANDING INVARIANT: slot work is invisible to every other thread, to
// `wake_one` and to `finish_draining`'s re-check, so the owning thread MUST run
// its slot entry or flush it to the shared FIFO before it stops draining:
// before `drain` parks or returns, before a cooperative driver parks or exits,
// and on unwind (`LifoSlotFlushGuard`). A runnable left here when the thread
// returns to rayon is a silently lost task and a `queued_runnables` leak.
thread_local! {
  pub(in crate::async_runtime) static LIFO_SLOT: std::cell::Cell<Option<(u64, Runnable)>> =
    const { std::cell::Cell::new(None) };
}

pub(in crate::async_runtime) struct OnPoolWorkerGuard {
  previous_worker: Option<u64>,
  previous_driver: Option<SchedulerDriverRole>,
}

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

impl Drop for OnPoolWorkerGuard {
  fn drop(&mut self) {
    IN_SCHEDULER_DRIVER.with(|flag| flag.set(self.previous_driver));
    ON_POOL_WORKER.with(|flag| flag.set(self.previous_worker));
  }
}

pub(in crate::async_runtime) struct WorkerLifecycle {
  remaining: Mutex<usize>,
  handles: Mutex<Option<Vec<std::thread::JoinHandle<()>>>>,
}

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
      .lock_unpoisoned()
      .as_mut()
      .expect("runtime worker handles already joined")
      .push(handle);
  }

  pub(super) fn worker_exited(&self) {
    let mut remaining = self.remaining.lock_unpoisoned();
    *remaining = remaining
      .checked_sub(1)
      .expect("runtime worker exit count underflow");
  }

  pub(in crate::async_runtime) fn wait_for_all_workers(&self) {
    let handles = self
      .handles
      .lock_unpoisoned()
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
    *self.remaining.lock_unpoisoned()
  }
}
