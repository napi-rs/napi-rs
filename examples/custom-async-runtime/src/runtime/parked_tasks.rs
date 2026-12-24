use std::{
  sync::{atomic::Ordering, Arc},
  thread,
};

use napi::bindgen_prelude::{AsyncRuntimeRejection, AsyncRuntimeTask, Error, Status};

use super::{lock, RuntimeState};

/// Tasks handed to a background worker thread that simply holds them until shutdown.
///
/// Only the threaded WASI build has a background thread of its own, and this is the only way
/// this example can put a task somewhere other than the JavaScript thread: everywhere else on
/// wasm it polls tasks inline and runs blocking work inline too. A task parked here is dropped
/// by the worker, on the worker, which is the cross-thread cancellation the napi cancel mailbox
/// exists for (`WASM_CANCEL_MAILBOX` in `crates/napi/src/tokio_runtime/wasm_disposal.rs`).
#[derive(Default)]
pub(crate) struct ParkedTaskState {
  /// Written by the JavaScript thread, taken by the worker.
  inbox: Vec<AsyncRuntimeTask>,
  /// How many tasks the worker thread currently owns. Observable from JavaScript so a test can
  /// wait for the hand-off to have actually happened instead of guessing a turn count.
  pub(crate) holding: usize,
  shutting_down: bool,
  /// Keep the worker inside its loop after the shutdown was published, until JavaScript calls
  /// `releaseParkedWorker()`.
  ///
  /// The whole point of the two-phase teardown, made reproducible: work that cannot finish
  /// without a JavaScript turn, on a thread the teardown joins. A single-call
  /// `napi_prepare_wasm_env_cleanup` joins this worker from the JavaScript thread, so the turn
  /// it is waiting for can never come; the two-phase form yields that turn between
  /// `napi_prepare_wasm_env_cleanup_begin` and `…_finish`.
  pub(crate) hold_until_released: bool,
  /// Set by the worker as it leaves its loop, so `shutdown_work_pending` can answer without
  /// joining anything.
  finished: bool,
  worker: Option<thread::JoinHandle<()>>,
}

impl RuntimeState {
  /// Hand a task to the parked-task worker, starting that worker on first use.
  ///
  /// Runs on: the JavaScript thread (this is reached from `spawn`). The task itself is never
  /// polled — it only has to exist somewhere other than here until shutdown drops it.
  pub(super) fn park_task_on_worker(
    self: &Arc<Self>,
    task: AsyncRuntimeTask,
  ) -> std::result::Result<(), AsyncRuntimeRejection<AsyncRuntimeTask>> {
    let mut parked = lock(&self.parked_tasks);
    if parked.shutting_down || !self.accepting.load(Ordering::Acquire) {
      return Err(AsyncRuntimeRejection::new(
        task,
        Error::new(Status::Cancelled, "custom runtime is not accepting tasks"),
      ));
    }
    if parked.worker.is_none() {
      let state = Arc::clone(self);
      match thread::Builder::new()
        .name("napi-custom-runtime-parked-tasks".to_owned())
        .spawn(move || state.parked_task_worker_loop())
      {
        Ok(worker) => {
          parked.finished = false;
          parked.worker = Some(worker);
        }
        Err(error) => {
          return Err(AsyncRuntimeRejection::new(
            task,
            Error::new(
              Status::GenericFailure,
              format!("failed to start custom runtime parked-task worker: {error}"),
            ),
          ));
        }
      }
    }
    parked.inbox.push(task);
    self.parked_tasks_ready.notify_all();
    self.spawn_calls.fetch_add(1, Ordering::Relaxed);
    Ok(())
  }

  /// Runs on: the parked-task worker thread. Owns every parked task on its own stack, so the
  /// drop at the end — and with it the cancellation that rejects each task's promise — happens
  /// on this thread, not on the JavaScript thread that is meanwhile inside
  /// `napi_prepare_wasm_env_cleanup`.
  fn parked_task_worker_loop(self: Arc<Self>) {
    let mut held: Vec<AsyncRuntimeTask> = Vec::new();
    let mut parked = lock(&self.parked_tasks);
    loop {
      held.append(&mut parked.inbox);
      parked.holding = held.len();
      // `hold_until_released` is the JavaScript turn this thread is waiting for: nothing but a
      // `releaseParkedWorker()` call from the JavaScript thread clears it.
      if parked.shutting_down && !parked.hold_until_released {
        break;
      }
      parked = self
        .parked_tasks_ready
        .wait(parked)
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    }
    // Before the lock is released, so a `shutdown_work_pending` poll cannot see this thread as
    // still live once it has left the loop.
    parked.finished = true;
    // Drop outside the lock: a cancellation calls back into napi, which must never run while
    // this example holds one of its own mutexes.
    drop(parked);
    held.clear();
  }

  /// Runs on: the JavaScript thread, from `begin_shutdown`. Publishes the shutdown and wakes the
  /// worker without joining it, so the caller can go back to its event loop.
  pub(super) fn begin_parked_task_worker_shutdown(&self) {
    let mut parked = lock(&self.parked_tasks);
    parked.shutting_down = true;
    self.parked_tasks_ready.notify_all();
  }

  /// Whether the parked-task worker is still inside its loop: the non-blocking poll for the
  /// window between the two shutdown phases.
  pub(super) fn parked_task_worker_running(&self) -> bool {
    let parked = lock(&self.parked_tasks);
    parked.worker.is_some() && !parked.finished
  }

  /// Runs on: the JavaScript thread, from `shutdown`. Joins the worker, so every parked task is
  /// already destroyed — and its cancellation already parked in napi's mailbox — by the time
  /// `AsyncRuntime::shutdown` returns.
  pub(super) fn shutdown_parked_task_worker(&self) {
    let worker = {
      let mut parked = lock(&self.parked_tasks);
      parked.shutting_down = true;
      self.parked_tasks_ready.notify_all();
      parked.worker.take()
    };
    if let Some(worker) = worker {
      let _ = worker.join();
    }
    let leftover = {
      let mut parked = lock(&self.parked_tasks);
      parked.shutting_down = false;
      // Only after the join: clearing the hold before it would release a worker JavaScript
      // never released, which is exactly the wait this fixture exists to reproduce.
      parked.hold_until_released = false;
      parked.finished = false;
      parked.holding = 0;
      std::mem::take(&mut parked.inbox)
    };
    drop(leftover);
  }
}
