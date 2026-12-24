use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum BlockOnOutcome {
  Completed,
  Stopped,
}

#[derive(Clone)]
pub(super) enum RuntimeExecutor {
  CurrentThread(Arc<CurrentThreadExecutor>),
  #[cfg(napi_runtime_os_threads)]
  MultiThread(Arc<MultiThreadExecutor>),
}

enum WeakRuntimeExecutor {
  CurrentThread(Weak<CurrentThreadExecutor>),
  #[cfg(napi_runtime_os_threads)]
  MultiThread(Weak<MultiThreadExecutor>),
}

impl WeakRuntimeExecutor {
  fn schedule(&self, runnable: Runnable) {
    match self {
      Self::CurrentThread(executor) => {
        if let Some(executor) = executor.upgrade() {
          executor.schedule(runnable);
        }
      }
      #[cfg(napi_runtime_os_threads)]
      Self::MultiThread(executor) => {
        if let Some(executor) = executor.upgrade() {
          executor.schedule(runnable);
        }
      }
    }
  }
}

#[derive(Clone)]
pub(super) struct RuntimeBackend {
  pub(super) work: Arc<GenerationWork>,
  pub(super) executor: RuntimeExecutor,
}

impl RuntimeBackend {
  pub(super) fn new(
    options: &RuntimeOptions,
    metrics: Arc<RuntimeMetrics>,
  ) -> Result<Self, RuntimeConfigError> {
    #[cfg(test)]
    if FAIL_NEXT_RUNTIME_BACKEND_CREATION.with(|fail| fail.replace(false)) {
      return Err(RuntimeConfigError(
        "injected async runtime backend creation failure".to_string(),
      ));
    }

    let work = GenerationWork::new();
    let stop = Arc::new(GenerationStop::default());
    let executor = match options.flavor {
      RuntimeFlavor::CurrentThread => {
        let executor = CurrentThreadExecutor::with_generation(
          metrics,
          THREADLESS_BUILD,
          options.park_deadline,
          work.id,
          Arc::clone(&stop),
        );
        executor.attach_generation_work(&work);
        RuntimeExecutor::CurrentThread(Arc::new(executor))
      }
      RuntimeFlavor::MultiThread => {
        #[cfg(napi_runtime_os_threads)]
        {
          RuntimeExecutor::MultiThread(Arc::new(MultiThreadExecutor::new_for_generation(
            options, metrics, work.id, stop,
          )?))
        }
        #[cfg(not(napi_runtime_os_threads))]
        {
          let _ = metrics;
          return Err(RuntimeConfigError(
            "the multi-thread runtime is unavailable in this threadless WebAssembly build \
             (wasm32-wasip1 / wasm32-unknown-unknown); build for wasm32-wasip1-threads to use it"
              .to_string(),
          ));
        }
      }
    };
    Ok(Self { work, executor })
  }

  #[cfg(test)]
  pub(super) fn from_executor(executor: RuntimeExecutor) -> Self {
    let work = GenerationWork::new();
    if let RuntimeExecutor::CurrentThread(executor) = &executor {
      executor.attach_generation_work(&work);
    }
    Self { work, executor }
  }

  pub(super) fn generation(&self) -> u64 {
    self.work.id
  }

  fn downgrade_executor(&self) -> WeakRuntimeExecutor {
    match &self.executor {
      RuntimeExecutor::CurrentThread(executor) => {
        WeakRuntimeExecutor::CurrentThread(Arc::downgrade(executor))
      }
      #[cfg(napi_runtime_os_threads)]
      RuntimeExecutor::MultiThread(executor) => {
        WeakRuntimeExecutor::MultiThread(Arc::downgrade(executor))
      }
    }
  }

  /// First schedule of a freshly submitted task. This runs on the stack of the
  /// caller of `spawn`, never on a waker's; see
  /// `CurrentThreadExecutor::schedule_submission`.
  fn schedule_submission(&self, runnable: Runnable) {
    match &self.executor {
      RuntimeExecutor::CurrentThread(executor) => executor.schedule_submission(runnable),
      #[cfg(napi_runtime_os_threads)]
      RuntimeExecutor::MultiThread(executor) => executor.schedule(runnable),
    }
  }

  pub(super) fn spawn_registered_blocking<F, T>(
    &self,
    function: F,
    registration: GenerationWorkGuard,
    metrics: &Arc<RuntimeMetrics>,
  ) -> JoinHandle<T>
  where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
  {
    match &self.executor {
      RuntimeExecutor::CurrentThread(executor) => {
        let _ = metrics;
        executor.schedule_blocking(function, registration)
      }
      #[cfg(napi_runtime_os_threads)]
      RuntimeExecutor::MultiThread(executor) => {
        let generation = self.generation();
        let _ = metrics;
        let function = RegisteredBlockingFunction::new(function, registration, generation);
        executor.schedule_blocking_result(move || function.run())
      }
    }
  }

  pub(super) fn block_on(&self, future: Pin<&mut dyn Future<Output = ()>>) -> BlockOnOutcome {
    match &self.executor {
      RuntimeExecutor::CurrentThread(executor) => executor.block_on(future),
      #[cfg(napi_runtime_os_threads)]
      RuntimeExecutor::MultiThread(executor) => executor.block_on(future),
    }
  }

  pub(super) fn generation_stop(&self) -> Arc<GenerationStop> {
    match &self.executor {
      RuntimeExecutor::CurrentThread(executor) => Arc::clone(&executor.stop),
      #[cfg(napi_runtime_os_threads)]
      RuntimeExecutor::MultiThread(executor) => Arc::clone(&executor.stop),
    }
  }

  pub(super) fn begin_shutdown(&self) {
    let _generation = RuntimeGenerationGuard::enter(self.generation());
    self.work.close_and_abort();
    match &self.executor {
      RuntimeExecutor::CurrentThread(executor) => executor.begin_shutdown(),
      #[cfg(napi_runtime_os_threads)]
      RuntimeExecutor::MultiThread(executor) => executor.begin_shutdown(),
    }
  }

  pub(super) fn wait_until_idle(&self) {
    match &self.executor {
      RuntimeExecutor::CurrentThread(executor) => {
        // A wake in flight across `begin_shutdown` is rejected by the closed
        // queue and parked in `queue.rejected` with its guard still held, and
        // a failure transition racing `begin_shutdown` from a waker's stack
        // moves the queued guards there too; retire them here, on this stack,
        // until the generation is idle.
        self.work.wait_until_idle_retiring(
          || executor.has_rejected_work(),
          || executor.retire_rejected_work(),
        );
        executor.wait_until_scheduler_idle();
      }
      #[cfg(napi_runtime_os_threads)]
      RuntimeExecutor::MultiThread(executor) => {
        self.work.wait_until_idle();
        executor.wait_until_scheduler_idle();
      }
    }
  }

  /// Non-blocking counterpart of `wait_until_idle`: whether that call would
  /// have to wait for anything. Same sources, read without sleeping --
  /// registered async/blocking work, work the executor still owes a
  /// cancellation, and an in-flight drain or host turn.
  ///
  /// Joining the worker threads (phase 2's `wait_for_all_workers`) is NOT a
  /// source here: a Rayon worker exits when the last backend handle is
  /// dropped, which only phase 2 does, so `WorkerLifecycle::remaining` is
  /// non-zero for the whole window between the phases by construction and
  /// would make this poll never answer `false`. That join waits on thread
  /// teardown, never on user work, so yielding to the host cannot help it.
  ///
  /// `read` decides whether the sources that live under a lock may wait for
  /// it; the MultiThread scheduler source is an atomic either way.
  pub(super) fn work_pending(&self, read: PendingRead) -> bool {
    if self.work.has_active_work(read) {
      return true;
    }
    match &self.executor {
      RuntimeExecutor::CurrentThread(executor) => {
        executor.rejected_work_pending(read) || executor.scheduler_work_pending(read)
      }
      #[cfg(napi_runtime_os_threads)]
      RuntimeExecutor::MultiThread(executor) => executor.scheduler_work_pending(),
    }
  }

  #[cfg(napi_runtime_os_threads)]
  pub(super) fn worker_lifecycle(&self) -> Option<Arc<WorkerLifecycle>> {
    match &self.executor {
      RuntimeExecutor::CurrentThread(_) => None,
      RuntimeExecutor::MultiThread(executor) => Some(Arc::clone(&executor.worker_lifecycle)),
    }
  }

  pub(super) fn stop_identity(&self) -> RuntimeStopIdentity {
    RuntimeStopIdentity {
      generation: self.generation(),
      #[cfg(napi_runtime_os_threads)]
      executor_id: match &self.executor {
        RuntimeExecutor::CurrentThread(_) => None,
        RuntimeExecutor::MultiThread(executor) => Some(executor.id),
      },
    }
  }

  pub(super) fn is_current(&self) -> bool {
    self.stop_identity().is_current()
  }
}

#[derive(Clone, Copy)]
pub(super) struct RuntimeStopIdentity {
  pub(super) generation: u64,
  #[cfg(napi_runtime_os_threads)]
  executor_id: Option<u64>,
}

impl RuntimeStopIdentity {
  pub(super) fn is_current(self) -> bool {
    if ACTIVE_RUNTIME_GENERATION.with(std::cell::Cell::get) == Some(self.generation) {
      return true;
    }
    #[cfg(napi_runtime_os_threads)]
    if let Some(executor_id) = self.executor_id
      && (ON_POOL_WORKER.with(std::cell::Cell::get) == Some(executor_id)
        || ON_TIMER_THREAD.with(std::cell::Cell::get) == Some(executor_id))
    {
      return true;
    }
    false
  }
}

pub(super) fn spawn_registered<F>(
  backend: &RuntimeBackend,
  metrics: Arc<RuntimeMetrics>,
  future: F,
  registration: (AbortRegistration, GenerationWorkGuard),
) -> JoinHandle<F::Output>
where
  F: Future + Send + 'static,
  F::Output: Send + 'static,
{
  metrics.tasks_spawned.fetch_add(1, Ordering::Relaxed);
  let generation = backend.generation();
  let (abort_registration, work_registration) = registration;
  #[cfg(napi_runtime_os_threads)]
  let dependency = Arc::new(TaskDependency::new_task(generation));
  #[cfg(napi_runtime_os_threads)]
  let task_dependency = Arc::clone(&dependency);
  let wrapped = async move {
    let abortable = Abortable::new(ContainedFuture::new(future, generation), abort_registration);
    let mut abortable = std::pin::pin!(abortable);
    let polled = futures::future::poll_fn(|cx| {
      #[cfg(napi_runtime_os_threads)]
      task_dependency.begin_poll();
      #[cfg(napi_runtime_os_threads)]
      let _dependency = TaskDependencyGuard::enter(&task_dependency);
      abortable.as_mut().poll(cx)
    });
    match AssertUnwindSafe(polled).catch_unwind().await {
      Ok(Ok(output)) => {
        metrics.tasks_completed.fetch_add(1, Ordering::Relaxed);
        Ok(ContainedTaskOutput::new(output, generation))
      }
      Ok(Err(_)) => Err(JoinError {
        message: "async runtime stopped before the task completed".to_string(),
      }),
      Err(panic) => {
        metrics.tasks_panicked.fetch_add(1, Ordering::Relaxed);
        Err(panic_payload_to_join_error(panic))
      }
    }
  };
  let scheduler = backend.downgrade_executor();
  // `async-task` aborts the process if its future's destructor unwinds. Keep
  // the entire task generator behind our manually-dropped containment wrapper,
  // including the never-polled case where `future` is still a generator field.
  let (runnable, task) = async_task::spawn(
    RegisteredTaskFuture::new(wrapped, work_registration, generation),
    move |runnable| {
      scheduler.schedule(runnable);
    },
  );
  backend.schedule_submission(runnable);
  JoinHandle(JoinHandleInner::Task {
    task: task.fallible(),
    awaiter: None,
    #[cfg(napi_runtime_os_threads)]
    dependency,
  })
}
