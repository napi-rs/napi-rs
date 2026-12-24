use super::*;

mod shutdown;
mod state;

pub(super) use state::*;

thread_local! {
  static IN_REJECTED_SUBMISSION_DROP: std::cell::Cell<usize> =
    const { std::cell::Cell::new(0) };
}

pub(super) struct RejectedSubmissionDropContext;

impl RejectedSubmissionDropContext {
  pub(super) fn enter() -> Self {
    IN_REJECTED_SUBMISSION_DROP.with(|depth| depth.set(depth.get() + 1));
    Self
  }

  fn is_current() -> bool {
    IN_REJECTED_SUBMISSION_DROP.with(|depth| depth.get() != 0)
  }
}

impl Drop for RejectedSubmissionDropContext {
  fn drop(&mut self) {
    IN_REJECTED_SUBMISSION_DROP.with(|depth| {
      depth.set(
        depth
          .get()
          .checked_sub(1)
          .expect("rejected submission drop depth underflow"),
      );
    });
  }
}

pub(super) struct RuntimeController {
  pub(super) state: Mutex<RuntimeState>,
  lifecycle_changed: Condvar,
  pub(super) metrics: Arc<RuntimeMetrics>,
  // Lock-free mirror of `state.lifecycle`'s backend, read by `fast_register`
  // without the `state` lock. Invariant: store `Some(b)` on every transition
  // INTO `Running(b)` and `None` on every transition OUT -- exactly 3 sites
  // today (lazy-create, start, shutdown). Any new Running-boundary write MUST
  // mirror here, or `fast_register` routes work onto a superseded backend.
  pub(super) current_backend: ArcSwapOption<RuntimeBackend>,
  // Lock-free count of the pool threads the runtime will still spawn, read by
  // `napi_wasm_runtime_pool_workers` without the `state` lock. Invariant:
  // under that lock, `pool_workers_for(&state.options)` stored right after
  // every `state.options` write -- 3 sites (`new`, `configure`,
  // `configure_partial_inner`); a configure that fails writes neither -- and
  // 0 stored right after every backend build -- 2 sites (`backend_locked`,
  // `start` from `Stopped`). A built backend already spawned all its pool
  // threads (Rayon's `build()` spawns `num_threads` at once and never grows),
  // so the threaded WASI loader must not preload Workers for them again. Only
  // that export and the tests read it.
  #[cfg_attr(not(any(napi_runtime_wasi_threads, test)), allow(dead_code))]
  pool_workers: AtomicU32,
}

/// How many pool threads the options run the scheduler on: `worker_threads`
/// under [`RuntimeFlavor::MultiThread`], 0 under
/// [`RuntimeFlavor::CurrentThread`], which runs on the host's thread. Expects
/// validated options, so MultiThread is never below 2.
pub(super) fn pool_workers_for(options: &RuntimeOptions) -> u32 {
  match options.flavor {
    RuntimeFlavor::MultiThread => u32::try_from(options.worker_threads).unwrap_or(u32::MAX),
    RuntimeFlavor::CurrentThread => 0,
  }
}

pub(super) struct RejectedSubmissionGuard<'a> {
  pub(super) controller: &'a RuntimeController,
}

impl Drop for RejectedSubmissionGuard<'_> {
  fn drop(&mut self) {
    let mut state = self
      .controller
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    state.rejected_drops = state
      .rejected_drops
      .checked_sub(1)
      .expect("rejected submission drop count underflow");
    self.controller.lifecycle_changed.notify_all();
  }
}

impl RuntimeController {
  pub(super) fn new() -> Self {
    let options = RuntimeOptions::default()
      .validate()
      .expect("default async runtime options must be valid");
    let pool_workers = AtomicU32::new(pool_workers_for(&options));
    Self {
      state: Mutex::new(RuntimeState {
        options,
        lifecycle: RuntimeLifecycle::Initial,
        rejected_drops: 0,
        draining: None,
        phase_ever_opened: false,
      }),
      lifecycle_changed: Condvar::new(),
      metrics: Arc::new(RuntimeMetrics::default()),
      current_backend: ArcSwapOption::empty(),
      pool_workers,
    }
  }

  pub(super) fn configure(&self, options: RuntimeOptions) -> Result<(), RuntimeConfigError> {
    let options = options.validate()?;
    let mut state = self
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    Self::ensure_configuration_mutable(&state)?;
    self
      .pool_workers
      .store(pool_workers_for(&options), Ordering::Release);
    state.options = options;
    Ok(())
  }

  pub(super) fn configure_partial(
    &self,
    patch: RuntimeOptionsPatch,
  ) -> Result<(), RuntimeConfigError> {
    self.configure_partial_inner(patch, |_| {})
  }

  pub(super) fn configure_partial_inner(
    &self,
    patch: RuntimeOptionsPatch,
    after_merge: impl FnOnce(&RuntimeOptions),
  ) -> Result<(), RuntimeConfigError> {
    let mut state = self
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    Self::ensure_configuration_mutable(&state)?;

    let mut options = state.options.clone();
    patch.apply_to(&mut options);
    after_merge(&options);
    let options = options.validate()?;
    self
      .pool_workers
      .store(pool_workers_for(&options), Ordering::Release);
    state.options = options;
    Ok(())
  }

  #[cfg(any(napi_runtime_wasi_threads, test))]
  pub(super) fn pool_workers(&self) -> u32 {
    self.pool_workers.load(Ordering::Acquire)
  }

  fn ensure_configuration_mutable(state: &RuntimeState) -> Result<(), RuntimeConfigError> {
    if matches!(
      &state.lifecycle,
      RuntimeLifecycle::Initial | RuntimeLifecycle::StoppedBeforeFirstUse
    ) {
      return Ok(());
    }
    Err(RuntimeConfigError(
      "the async runtime configuration is frozen; configure it before the first async call"
        .to_string(),
    ))
  }

  fn ensure_active_generation_current(state: &RuntimeState) -> Result<(), RuntimeConfigError> {
    let Some(active_generation) = active_runtime_generation() else {
      return Ok(());
    };
    let lifecycle_generation = match &state.lifecycle {
      RuntimeLifecycle::Running(backend) => Some(backend.generation()),
      RuntimeLifecycle::Stopping(identity) => Some(identity.generation),
      RuntimeLifecycle::Initial
      | RuntimeLifecycle::StoppedBeforeFirstUse
      | RuntimeLifecycle::StoppingWithoutBackend(_)
      | RuntimeLifecycle::Stopped => None,
    };
    if lifecycle_generation == Some(active_generation) {
      return Ok(());
    }
    Err(RuntimeConfigError(
      "cannot access or control the async runtime from work owned by a retired generation"
        .to_string(),
    ))
  }

  fn backend_locked(&self, state: &mut RuntimeState) -> Result<RuntimeBackend, RuntimeConfigError> {
    Self::ensure_active_generation_current(state)?;
    match &state.lifecycle {
      RuntimeLifecycle::Running(backend) => return Ok(backend.clone()),
      RuntimeLifecycle::StoppedBeforeFirstUse
      | RuntimeLifecycle::Stopping(_)
      | RuntimeLifecycle::StoppingWithoutBackend(_)
      | RuntimeLifecycle::Stopped => {
        return Err(RuntimeConfigError(
          "the async runtime is stopped; call start before submitting work".to_string(),
        ));
      }
      RuntimeLifecycle::Initial => {}
    }
    if state.rejected_drops != 0 {
      return Err(RuntimeConfigError(
        "the async runtime cannot start while a rejected submission is being destroyed".to_string(),
      ));
    }
    let backend = RuntimeBackend::new(&state.options, Arc::clone(&self.metrics))?;
    // Its pool threads exist now; see the `pool_workers` field.
    self.pool_workers.store(0, Ordering::Release);
    state.lifecycle = RuntimeLifecycle::Running(backend.clone());
    state.forget_shutdown_handoff();
    self.current_backend.store(Some(Arc::new(backend.clone())));
    Ok(backend)
  }

  pub(super) fn try_backend(&self) -> Result<RuntimeBackend, RuntimeConfigError> {
    let mut state = self
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    self.backend_locked(&mut state)
  }

  pub(super) fn backend(&self) -> RuntimeBackend {
    self.try_backend().unwrap_or_else(|error| panic!("{error}"))
  }

  fn begin_rejected_drop(state: &mut RuntimeState) -> Option<u64> {
    let generation = active_runtime_generation().or_else(|| match &state.lifecycle {
      RuntimeLifecycle::Running(backend) => Some(backend.generation()),
      RuntimeLifecycle::Stopping(identity) => Some(identity.generation),
      RuntimeLifecycle::Initial
      | RuntimeLifecycle::StoppedBeforeFirstUse
      | RuntimeLifecycle::StoppingWithoutBackend(_)
      | RuntimeLifecycle::Stopped => None,
    });
    state.rejected_drops += 1;
    generation
  }

  /// Lock-free spawn fast path. Returns Some((backend, registration)) when the
  /// runtime is Running, the caller's generation is current, and registration
  /// succeeds -- all without taking the outer `state` lock. Returns None (fall
  /// to the locked slow path) for any miss: no current backend, retired
  /// generation, or a closed generation. Staleness is safe: see the safety
  /// invariant -- try_register_* re-checks `closed`, and wait_until_idle already
  /// gates on any registration that slips in during shutdown.
  #[inline]
  fn fast_register<R>(
    &self,
    register: impl FnOnce(&Arc<GenerationWork>) -> Option<R>,
  ) -> Option<(Arc<RuntimeBackend>, R)> {
    let guard = self.current_backend.load();
    let backend = guard.as_ref()?; // None => Initial/Stopping/Stopped => slow path
    if let Some(active) = active_runtime_generation()
      && active != backend.generation()
    {
      return None; // retired generation => slow path yields exact error
    }
    let registration = register(&backend.work)?; // closed => None => slow path rejects
    // Hand back the already-loaded Arc (one refcount bump) rather than deep-
    // cloning `RuntimeBackend`'s two inner Arcs; both callers only borrow it.
    Some((Arc::clone(backend), registration))
  }

  fn try_spawn_tracked<F>(
    &self,
    future: F,
  ) -> Result<JoinHandle<F::Output>, (RuntimeConfigError, F, Option<u64>)>
  where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
  {
    #[cfg(test)]
    run_before_runtime_submission_lock_test_hook();

    if let Some((backend, registration)) = self.fast_register(|w| w.try_register_async()) {
      #[cfg(test)]
      run_after_async_work_registration_test_hook();
      return Ok(spawn_registered(
        &backend,
        Arc::clone(&self.metrics),
        future,
        registration,
      ));
    }

    let (backend, registration) = {
      let mut state = self
        .state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
      let backend = match self.backend_locked(&mut state) {
        Ok(backend) => backend,
        Err(error) => {
          let generation = Self::begin_rejected_drop(&mut state);
          return Err((error, future, generation));
        }
      };
      let Some(registration) = backend.work.try_register_async() else {
        let generation = Self::begin_rejected_drop(&mut state);
        return Err((
          RuntimeConfigError(
            "the async runtime is stopped; call start before submitting work".to_string(),
          ),
          future,
          generation,
        ));
      };
      (backend, registration)
    };
    #[cfg(test)]
    run_after_async_work_registration_test_hook();
    Ok(spawn_registered(
      &backend,
      Arc::clone(&self.metrics),
      future,
      registration,
    ))
  }

  pub(super) fn try_spawn<F>(
    &self,
    future: F,
  ) -> Result<JoinHandle<F::Output>, (RuntimeConfigError, F)>
  where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
  {
    match self.try_spawn_tracked(future) {
      Ok(handle) => Ok(handle),
      Err((error, future, _generation)) => {
        drop(RejectedSubmissionGuard { controller: self });
        Err((error, future))
      }
    }
  }

  pub(super) fn spawn<F>(&self, future: F) -> JoinHandle<F::Output>
  where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
  {
    match self.try_spawn_tracked(future) {
      Ok(handle) => handle,
      Err((error, future, generation)) => {
        let _rejection = RejectedSubmissionGuard { controller: self };
        let _drop_context = RejectedSubmissionDropContext::enter();
        let _generation = generation.map(RuntimeGenerationGuard::enter);
        let _ = catch_unwind_contained(|| drop(future));
        JoinHandle(JoinHandleInner::Ready(Some(Err(JoinError {
          message: error.to_string(),
        }))))
      }
    }
  }

  pub(super) fn try_spawn_detached<F>(&self, future: F) -> Result<(), F>
  where
    F: Future<Output = ()> + Send + 'static,
  {
    match self.try_spawn(future) {
      Ok(handle) => {
        handle.detach();
        Ok(())
      }
      Err((_, future)) => Err(future),
    }
  }

  fn try_spawn_blocking_tracked<F, T>(
    &self,
    function: F,
  ) -> Result<JoinHandle<T>, (RuntimeConfigError, F, Option<u64>)>
  where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
  {
    #[cfg(test)]
    run_before_runtime_submission_lock_test_hook();

    if let Some((backend, registration)) = self.fast_register(|w| w.try_register_work()) {
      #[cfg(test)]
      run_after_blocking_work_registration_test_hook();
      return Ok(backend.spawn_registered_blocking(function, registration, &self.metrics));
    }

    let (backend, registration) = {
      let mut state = self
        .state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
      let backend = match self.backend_locked(&mut state) {
        Ok(backend) => backend,
        Err(error) => {
          let generation = Self::begin_rejected_drop(&mut state);
          return Err((error, function, generation));
        }
      };
      let Some(registration) = backend.work.try_register_work() else {
        let generation = Self::begin_rejected_drop(&mut state);
        return Err((
          RuntimeConfigError(
            "the async runtime is stopped; call start before submitting work".to_string(),
          ),
          function,
          generation,
        ));
      };
      (backend, registration)
    };
    #[cfg(test)]
    run_after_blocking_work_registration_test_hook();
    Ok(backend.spawn_registered_blocking(function, registration, &self.metrics))
  }

  pub(super) fn try_spawn_blocking<F, T>(
    &self,
    function: F,
  ) -> Result<JoinHandle<T>, (RuntimeConfigError, F)>
  where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
  {
    match self.try_spawn_blocking_tracked(function) {
      Ok(handle) => Ok(handle),
      Err((error, function, _generation)) => {
        drop(RejectedSubmissionGuard { controller: self });
        Err((error, function))
      }
    }
  }

  pub(super) fn spawn_blocking<F, T>(&self, function: F) -> JoinHandle<T>
  where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
  {
    match self.try_spawn_blocking_tracked(function) {
      Ok(handle) => handle,
      Err((error, function, generation)) => {
        let _rejection = RejectedSubmissionGuard { controller: self };
        let _drop_context = RejectedSubmissionDropContext::enter();
        let _generation = generation.map(RuntimeGenerationGuard::enter);
        let _ = catch_unwind_contained(|| drop(function));
        JoinHandle(JoinHandleInner::Ready(Some(Err(JoinError {
          message: error.to_string(),
        }))))
      }
    }
  }

  #[cfg(test)]
  pub(super) fn block_on(&self, future: Pin<&mut dyn Future<Output = ()>>) -> BlockOnOutcome {
    self
      .try_block_on(future)
      .unwrap_or_else(|error| panic!("{error}"))
  }

  pub(super) fn try_block_on_scope(
    &self,
  ) -> Result<(RuntimeBackend, GenerationWorkGuard), (RuntimeConfigError, Option<u64>)> {
    let mut state = self
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    let backend = match self.backend_locked(&mut state) {
      Ok(backend) => backend,
      Err(error) => {
        let generation = Self::begin_rejected_drop(&mut state);
        return Err((error, generation));
      }
    };
    let Some(registration) = backend.work.try_register_work() else {
      let generation = Self::begin_rejected_drop(&mut state);
      return Err((
        RuntimeConfigError(
          "the async runtime is stopped; call start before submitting work".to_string(),
        ),
        generation,
      ));
    };
    Ok((backend, registration))
  }

  pub(super) fn try_block_on(
    &self,
    future: Pin<&mut dyn Future<Output = ()>>,
  ) -> Result<BlockOnOutcome, RuntimeConfigError> {
    let (backend, registration) = match self.try_block_on_scope() {
      Ok(scope) => scope,
      Err((error, _generation)) => {
        drop(RejectedSubmissionGuard { controller: self });
        return Err(error);
      }
    };
    let _registration = registration;
    let _generation = RuntimeGenerationGuard::enter(backend.generation());
    Ok(backend.block_on(future))
  }

  pub(super) fn start(&self) -> Result<(), RuntimeConfigError> {
    let mut state = self
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    loop {
      Self::ensure_active_generation_current(&state)?;
      match &state.lifecycle {
        // napi starts the runtime while the addon is still being registered.
        // Keep the first backend lazy so configureAsyncRuntime remains usable
        // until the first async binding call.
        RuntimeLifecycle::Initial => {
          if state.rejected_drops == 0 {
            // A started runtime owes nothing to a handoff parked against an
            // earlier generation. The stop that handoff announced still
            // happened, so `phase_ever_opened` stays set and a phase 2 that
            // arrives afterwards is a no-op instead of an error.
            state.forget_shutdown_handoff();
            return Ok(());
          }
          if RejectedSubmissionDropContext::is_current() {
            return Err(RuntimeConfigError(
              "cannot start the async runtime while a rejected submission is being destroyed"
                .to_string(),
            ));
          }
          #[cfg(test)]
          run_before_initial_start_wait_test_hook();
          state = self
            .lifecycle_changed
            .wait(state)
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
        RuntimeLifecycle::Running(_) => {
          state.forget_shutdown_handoff();
          return Ok(());
        }
        RuntimeLifecycle::Stopping(identity) => {
          if identity.is_current() {
            return Err(RuntimeConfigError(
              "cannot restart the async runtime from work in the generation being stopped"
                .to_string(),
            ));
          }
          state = self
            .lifecycle_changed
            .wait(state)
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
        RuntimeLifecycle::StoppingWithoutBackend(_) => {
          if RejectedSubmissionDropContext::is_current() {
            return Err(RuntimeConfigError(
              "cannot restart the async runtime while a rejected submission is being destroyed"
                .to_string(),
            ));
          }
          state = self
            .lifecycle_changed
            .wait(state)
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
        RuntimeLifecycle::StoppedBeforeFirstUse | RuntimeLifecycle::Stopped => {
          if state.rejected_drops == 0 {
            if matches!(&state.lifecycle, RuntimeLifecycle::StoppedBeforeFirstUse) {
              state.lifecycle = RuntimeLifecycle::Initial;
              state.forget_shutdown_handoff();
              return Ok(());
            }
            break;
          }
          if RejectedSubmissionDropContext::is_current() {
            return Err(RuntimeConfigError(
              "cannot restart the async runtime while a rejected submission is being destroyed"
                .to_string(),
            ));
          }
          state = self
            .lifecycle_changed
            .wait(state)
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
      }
    }
    let backend = RuntimeBackend::new(&state.options, Arc::clone(&self.metrics))?;
    // Its pool threads exist now; see the `pool_workers` field.
    self.pool_workers.store(0, Ordering::Release);
    self.current_backend.store(Some(Arc::new(backend.clone())));
    state.lifecycle = RuntimeLifecycle::Running(backend);
    state.forget_shutdown_handoff();
    Ok(())
  }

  pub(super) fn options(&self) -> RuntimeOptions {
    self
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner)
      .options
      .clone()
  }

  pub(super) fn running_current_thread_executor(&self) -> Option<Arc<CurrentThreadExecutor>> {
    let state = self
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    let RuntimeLifecycle::Running(backend) = &state.lifecycle else {
      return None;
    };
    match &backend.executor {
      RuntimeExecutor::CurrentThread(executor) => Some(Arc::clone(executor)),
      #[cfg(napi_runtime_os_threads)]
      RuntimeExecutor::MultiThread(_) => None,
    }
  }

  pub(super) fn request_current_thread_drain(&self) {
    if let Some(executor) = self.running_current_thread_executor() {
      executor.request_drain_if_queued();
    }
  }

  pub(super) fn retire_rejected_current_thread_work(&self) {
    if let Some(executor) = self.running_current_thread_executor() {
      executor.retire_rejected_work_off_waker_stack();
    }
  }

  pub(super) fn cancel_current_thread_dispatch(&self, failure: CurrentThreadTaskDispatchFailure) {
    let executor = {
      let state = self
        .state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
      let RuntimeLifecycle::Running(backend) = &state.lifecycle else {
        return;
      };
      match &backend.executor {
        RuntimeExecutor::CurrentThread(executor) => Arc::clone(executor),
        #[cfg(napi_runtime_os_threads)]
        RuntimeExecutor::MultiThread(_) => return,
      }
    };
    executor.cancel_host_dispatch(failure);
  }

  #[cfg(test)]
  pub(super) fn cancel_current_thread_dispatch_for_test(&self, dispatch: u64) {
    let executor = {
      let state = self
        .state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
      let RuntimeLifecycle::Running(backend) = &state.lifecycle else {
        return;
      };
      match &backend.executor {
        RuntimeExecutor::CurrentThread(executor) => Arc::clone(executor),
        #[cfg(napi_runtime_os_threads)]
        RuntimeExecutor::MultiThread(_) => return,
      }
    };
    executor.cancel_host_dispatch_for_test(dispatch);
  }

  pub(super) fn drive_current_thread_tasks(
    &self,
    delivery: u64,
  ) -> Option<CurrentThreadTaskCallbackLease> {
    let dispatch = CURRENT_THREAD_TASK_DRIVERS.claim_delivery(delivery)?;
    self.drive_current_thread_dispatch_with_lease(dispatch, true)
  }

  fn drive_current_thread_dispatch_with_lease(
    &self,
    dispatch: u64,
    mark_serviced: bool,
  ) -> Option<CurrentThreadTaskCallbackLease> {
    let mut host_turn = {
      let state = self
        .state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
      let RuntimeLifecycle::Running(backend) = &state.lifecycle else {
        return None;
      };
      let executor = match &backend.executor {
        RuntimeExecutor::CurrentThread(executor) => executor,
        #[cfg(napi_runtime_os_threads)]
        RuntimeExecutor::MultiThread(_) => return None,
      };
      let host_turn = executor.try_admit_host_turn(dispatch)?;
      if mark_serviced {
        CURRENT_THREAD_TASK_DRIVERS.mark_serviced(dispatch);
      }
      host_turn
    };
    #[cfg(test)]
    run_after_current_thread_host_admission_test_hook();
    host_turn.drive();
    Some(CurrentThreadTaskCallbackLease::new(host_turn))
  }

  #[cfg(test)]
  pub(super) fn drive_current_thread_dispatch(&self, dispatch: u64, mark_serviced: bool) -> bool {
    self
      .drive_current_thread_dispatch_with_lease(dispatch, mark_serviced)
      .is_some()
  }
}
