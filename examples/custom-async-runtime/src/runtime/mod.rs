#[cfg(not(target_family = "wasm"))]
use std::time::{SystemTime, UNIX_EPOCH};
use std::{
  future::Future,
  pin::Pin,
  sync::{
    atomic::{AtomicBool, AtomicUsize, Ordering},
    Arc, Condvar, Mutex, MutexGuard, OnceLock,
  },
};

use napi::bindgen_prelude::{
  AsyncRuntime, AsyncRuntimeGuard, AsyncRuntimeRejection, AsyncRuntimeTask, Error, Result, Status,
};

#[cfg(not(target_family = "wasm"))]
mod blocking_pool;
#[cfg(all(target_family = "wasm", custom_runtime_wasi_threads))]
mod parked_tasks;
mod scheduler;
#[cfg(all(feature = "tokio-rt", not(target_family = "wasm")))]
mod shutdown_probe;
mod task;
#[cfg(all(test, not(target_family = "wasm")))]
mod tests;

#[cfg(not(target_family = "wasm"))]
use blocking_pool::BlockingPoolState;
#[cfg(all(target_family = "wasm", custom_runtime_wasi_threads))]
use parked_tasks::ParkedTaskState;
use scheduler::SchedulerState;
#[cfg(all(feature = "tokio-rt", not(target_family = "wasm")))]
pub(crate) use shutdown_probe::DuplicateProbeRuntime;
#[cfg(all(feature = "tokio-rt", not(target_family = "wasm")))]
use shutdown_probe::ShutdownProbe;

pub(crate) static RUNTIME_STATE: OnceLock<Arc<RuntimeState>> = OnceLock::new();
pub(crate) static BACKEND_IDENTITY: OnceLock<String> = OnceLock::new();

type BlockingWork = Box<dyn FnOnce() + Send + 'static>;

thread_local! {
  /// The `TestRuntime::enter` guards alive on this thread: the backend's context is entered.
  pub(crate) static ENTERED_ON_THREAD: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(all(target_family = "wasm", not(custom_runtime_wasi_threads)))]
const THREADLESS_WASI_BLOCKING_UNSUPPORTED: &str =
  "custom async runtime blocking work is unsupported on threadless wasm32-wasip1";

#[derive(Default)]
pub(crate) struct RuntimeState {
  scheduler: Mutex<SchedulerState>,
  scheduler_idle: Condvar,
  #[cfg(not(target_family = "wasm"))]
  blocking_pool: Mutex<BlockingPoolState>,
  #[cfg(not(target_family = "wasm"))]
  blocking_ready: Condvar,
  #[cfg(all(target_family = "wasm", custom_runtime_wasi_threads))]
  pub(crate) parked_tasks: Mutex<ParkedTaskState>,
  #[cfg(all(target_family = "wasm", custom_runtime_wasi_threads))]
  pub(crate) parked_tasks_ready: Condvar,
  #[cfg(all(target_family = "wasm", custom_runtime_wasi_threads))]
  pub(crate) park_next_spawn_on_worker: AtomicBool,
  pub(crate) accepting: AtomicBool,
  pub(crate) reject_next_spawn: AtomicBool,
  pub(crate) reject_next_blocking_spawn: AtomicBool,
  pub(crate) defer_next_spawn_drain: AtomicBool,
  pub(crate) defer_next_task_wake: AtomicBool,
  #[cfg(all(feature = "tokio-rt", not(target_family = "wasm")))]
  shutdown_probe: Mutex<Option<ShutdownProbe>>,
  #[cfg(all(feature = "tokio-rt", not(target_family = "wasm")))]
  pub(crate) shutdown_probe_starts: AtomicUsize,
  #[cfg(all(feature = "tokio-rt", not(target_family = "wasm")))]
  pub(crate) shutdown_probe_stops: AtomicUsize,
  #[cfg(all(feature = "tokio-rt", not(target_family = "wasm")))]
  pub(crate) shutdown_probe_active: AtomicBool,
  pub(crate) module_init_calls: AtomicUsize,
  pub(crate) runtime_registration_calls: AtomicUsize,
  pub(crate) backend_drop_calls: AtomicUsize,
  pub(crate) start_calls: AtomicUsize,
  pub(crate) shutdown_calls: AtomicUsize,
  pub(crate) enter_calls: AtomicUsize,
  pub(crate) exit_calls: AtomicUsize,
  pub(crate) active_guards: AtomicUsize,
  pub(crate) spawn_calls: AtomicUsize,
  pub(crate) synchronous_spawn_completions: AtomicUsize,
  pub(crate) spawn_blocking_calls: AtomicUsize,
  pub(crate) wake_calls: AtomicUsize,
  pub(crate) task_polls: AtomicUsize,
  pub(crate) completed_tasks: AtomicUsize,
  pub(crate) block_on_calls: AtomicUsize,
  pub(crate) block_on_polls: AtomicUsize,
}

impl RuntimeState {
  pub(crate) fn submit_backend_blocking(
    self: &Arc<Self>,
    work: BlockingWork,
  ) -> std::result::Result<(), AsyncRuntimeRejection<BlockingWork>> {
    if self
      .reject_next_blocking_spawn
      .swap(false, Ordering::AcqRel)
    {
      return Err(AsyncRuntimeRejection::new(
        work,
        Error::new(
          Status::QueueFull,
          "custom runtime rejected the blocking task",
        ),
      ));
    }
    if !self.accepting.load(Ordering::Acquire) {
      return Err(AsyncRuntimeRejection::new(
        work,
        Error::new(
          Status::Cancelled,
          "custom runtime is not accepting blocking work",
        ),
      ));
    }

    #[cfg(not(target_family = "wasm"))]
    {
      self.submit_blocking_work(work).map_err(|work| {
        AsyncRuntimeRejection::new(
          work,
          Error::new(
            Status::QueueFull,
            "custom runtime blocking queue is full or stopped",
          ),
        )
      })?;
      self.spawn_blocking_calls.fetch_add(1, Ordering::Relaxed);
      Ok(())
    }

    #[cfg(all(target_family = "wasm", not(custom_runtime_wasi_threads)))]
    {
      Err(AsyncRuntimeRejection::new(
        work,
        Error::new(Status::GenericFailure, THREADLESS_WASI_BLOCKING_UNSUPPORTED),
      ))
    }

    #[cfg(all(target_family = "wasm", custom_runtime_wasi_threads))]
    {
      work();
      self.spawn_blocking_calls.fetch_add(1, Ordering::Relaxed);
      Ok(())
    }
  }
}

pub(crate) struct TestRuntime {
  pub(crate) state: Arc<RuntimeState>,
}

impl Drop for TestRuntime {
  fn drop(&mut self) {
    let _drop_calls = self
      .state
      .backend_drop_calls
      .fetch_add(1, Ordering::Relaxed)
      + 1;
    #[cfg(not(target_family = "wasm"))]
    if let Some(path) = std::env::var_os("NAPI_CUSTOM_RUNTIME_DROP_PROBE") {
      let identity = BACKEND_IDENTITY
        .get()
        .map(String::as_str)
        .unwrap_or("uninitialized");
      let _ = std::fs::write(path, format!("{identity}\n{_drop_calls}\n"));
    }
  }
}

// SAFETY: accepted tasks are tracked by weak identity until shutdown. Shutdown
// closes admission, drops every scheduler-owned future and queue reference,
// waits for active drains and polls, and aborts if any task or block_on waker
// identity still has an external strong reference. Native shutdown also drops
// queued blocking work and joins every blocking worker before checking those
// identities. Backend-owned probe threads are joined before a non-panicking
// shutdown returns.
unsafe impl AsyncRuntime for TestRuntime {
  fn spawn(
    &self,
    task: AsyncRuntimeTask,
  ) -> std::result::Result<(), AsyncRuntimeRejection<AsyncRuntimeTask>> {
    if self.state.reject_next_spawn.swap(false, Ordering::AcqRel) {
      return Err(AsyncRuntimeRejection::new(
        task,
        Error::new(Status::QueueFull, "custom runtime rejected the async task"),
      ));
    }
    #[cfg(all(target_family = "wasm", custom_runtime_wasi_threads))]
    if self
      .state
      .park_next_spawn_on_worker
      .swap(false, Ordering::AcqRel)
    {
      return self.state.park_task_on_worker(task);
    }
    let task = self.state.register_task(task).map_err(|task| {
      AsyncRuntimeRejection::new(
        task,
        Error::new(Status::Cancelled, "custom runtime is not accepting tasks"),
      )
    })?;
    self.state.spawn_calls.fetch_add(1, Ordering::Relaxed);
    if !self
      .state
      .defer_next_spawn_drain
      .swap(false, Ordering::AcqRel)
    {
      self.state.drain();
    }
    if lock(&task.future).is_none() {
      self
        .state
        .synchronous_spawn_completions
        .fetch_add(1, Ordering::Relaxed);
    }
    Ok(())
  }

  fn spawn_blocking(
    &self,
    work: BlockingWork,
  ) -> std::result::Result<(), AsyncRuntimeRejection<BlockingWork>> {
    self.state.submit_backend_blocking(work)
  }

  fn block_on(&self, future: Pin<&mut dyn Future<Output = ()>>) -> Result<()> {
    self.state.drive_block_on(future)
  }

  fn enter(&self) -> Result<Box<dyn AsyncRuntimeGuard + '_>> {
    self.state.enter_calls.fetch_add(1, Ordering::Relaxed);
    self.state.active_guards.fetch_add(1, Ordering::Relaxed);
    ENTERED_ON_THREAD.with(|entered| entered.set(entered.get() + 1));
    Ok(Box::new(TestRuntimeGuard {
      state: self.state.clone(),
    }))
  }

  fn start(&self) -> Result<()> {
    #[cfg(not(target_family = "wasm"))]
    if std::env::var_os("NAPI_CUSTOM_RUNTIME_TEST_START_ERROR").is_some() {
      #[cfg(feature = "tokio-rt")]
      if let (Ok(started_path), Ok(stopped_path)) = (
        std::env::var("NAPI_CUSTOM_RUNTIME_TEST_START_PROBE_STARTED"),
        std::env::var("NAPI_CUSTOM_RUNTIME_TEST_START_PROBE_STOPPED"),
      ) {
        self
          .state
          .start_shutdown_probe(started_path, stopped_path)?;
      }
      return Err(Error::new(
        Status::GenericFailure,
        "injected custom runtime start error",
      ));
    }
    self.state.start_scheduler()?;
    #[cfg(not(target_family = "wasm"))]
    self.state.start_blocking_pool()?;
    self.state.start_calls.fetch_add(1, Ordering::Relaxed);
    Ok(())
  }

  fn shutdown(&self) -> Result<()> {
    self.state.shutdown_calls.fetch_add(1, Ordering::Relaxed);
    self.state.close_admission();
    // Before the scheduler quiesces, so a task parked on the worker is cancelled inside the
    // same `shutdown` call as every scheduler-owned one.
    #[cfg(all(target_family = "wasm", custom_runtime_wasi_threads))]
    self.state.shutdown_parked_task_worker();
    let scheduler_quiescence = self.state.quiesce_scheduler();
    #[cfg(not(target_family = "wasm"))]
    let blocking_shutdown = self.state.shutdown_blocking_pool();
    scheduler_quiescence.validate_retained_wakers();
    #[cfg(all(feature = "tokio-rt", not(target_family = "wasm")))]
    self.state.stop_shutdown_probe()?;
    #[cfg(not(target_family = "wasm"))]
    blocking_shutdown?;
    Ok(())
  }

  /// Phase 1 of the two-phase teardown: publish the stop and wake the parked-task worker, then
  /// return without joining anything.
  ///
  /// The reported work is that worker. It can only leave its loop once JavaScript calls
  /// `releaseParkedWorker()`, and the thread that would have to make that call is the one
  /// inside this teardown — so a host that joins here waits forever, and a host that yields
  /// event-loop turns between the phases does not.
  #[cfg(all(target_family = "wasm", custom_runtime_wasi_threads))]
  fn begin_shutdown(&self) -> Result<bool> {
    // Admission closes here, not in the `quiesce_scheduler` that phase 2 runs: the window
    // between the phases is a host event loop, and a backend owes rejections for all of it.
    self.state.close_admission();
    self.state.begin_parked_task_worker_shutdown();
    Ok(self.shutdown_work_pending())
  }

  #[cfg(all(target_family = "wasm", custom_runtime_wasi_threads))]
  fn shutdown_work_pending(&self) -> bool {
    self.state.parked_task_worker_running()
  }

  /// Phase 2: the whole of [`shutdown`], which is where the join lives. Phase 1 only woke the
  /// worker, so this is the same sequence a single-call teardown runs — it just usually has
  /// nothing left to wait for by the time it gets here.
  #[cfg(all(target_family = "wasm", custom_runtime_wasi_threads))]
  fn finish_shutdown(&self) -> Result<()> {
    self.shutdown()
  }
}

struct TestRuntimeGuard {
  state: Arc<RuntimeState>,
}

impl AsyncRuntimeGuard for TestRuntimeGuard {}

impl Drop for TestRuntimeGuard {
  fn drop(&mut self) {
    ENTERED_ON_THREAD.with(|entered| entered.set(entered.get() - 1));
    self.state.active_guards.fetch_sub(1, Ordering::Relaxed);
    self.state.exit_calls.fetch_add(1, Ordering::Relaxed);
  }
}

pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
  mutex
    .lock()
    .unwrap_or_else(std::sync::PoisonError::into_inner)
}

pub(crate) fn state() -> &'static RuntimeState {
  RUNTIME_STATE
    .get()
    .map(Arc::as_ref)
    .expect("Custom async runtime was not initialized")
}

pub(crate) fn runtime_state() -> &'static Arc<RuntimeState> {
  RUNTIME_STATE
    .get()
    .expect("Custom async runtime was not initialized")
}

pub(crate) fn load(counter: &AtomicUsize) -> u32 {
  counter.load(Ordering::Relaxed) as u32
}

pub(crate) fn backend_identity(state: &Arc<RuntimeState>) -> String {
  #[cfg(not(target_family = "wasm"))]
  {
    let timestamp = SystemTime::now()
      .duration_since(UNIX_EPOCH)
      .unwrap_or_default()
      .as_nanos();
    format!(
      "{}-{timestamp:032x}-{:x}",
      std::process::id(),
      Arc::as_ptr(state) as usize
    )
  }
  #[cfg(target_family = "wasm")]
  format!("wasm-{:x}", Arc::as_ptr(state) as usize)
}
