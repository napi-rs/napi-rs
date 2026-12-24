use super::*;

static NEXT_RUNTIME_GENERATION: AtomicU64 = AtomicU64::new(0);

fn next_runtime_generation() -> u64 {
  next_unique_id(
    &NEXT_RUNTIME_GENERATION,
    "async runtime generation id space exhausted",
  )
}

thread_local! {
  pub(super) static ACTIVE_RUNTIME_GENERATION: std::cell::Cell<Option<u64>> =
    const { std::cell::Cell::new(None) };
}

pub(super) fn active_runtime_generation() -> Option<u64> {
  ACTIVE_RUNTIME_GENERATION.with(std::cell::Cell::get)
}

pub(super) struct RuntimeGenerationGuard {
  previous: Option<u64>,
}

impl RuntimeGenerationGuard {
  pub(super) fn enter(generation: u64) -> Self {
    Self::enter_optional(Some(generation))
  }

  pub(super) fn enter_optional(generation: Option<u64>) -> Self {
    Self {
      previous: ACTIVE_RUNTIME_GENERATION.with(|current| current.replace(generation)),
    }
  }
}

impl Drop for RuntimeGenerationGuard {
  fn drop(&mut self) {
    ACTIVE_RUNTIME_GENERATION.with(|current| current.set(self.previous));
  }
}

#[derive(Default)]
pub(super) struct GenerationStop {
  stopping: AtomicBool,
  publication: Mutex<()>,
  pub(super) parkers: Mutex<Vec<Weak<DriverParker>>>,
}

impl GenerationStop {
  pub(super) fn is_stopping(&self) -> bool {
    self.stopping.load(Ordering::Acquire)
  }

  pub(super) fn publication_guard(&self) -> GenerationStopPublicationGuard<'_> {
    #[cfg(all(test, napi_runtime_os_threads))]
    run_before_generation_stop_publication_lock_test_hook();
    self.runnable_claim_guard()
  }

  pub(super) fn runnable_claim_guard(&self) -> GenerationStopPublicationGuard<'_> {
    GenerationStopPublicationGuard {
      stop: self,
      _publication: self
        .publication
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner),
    }
  }

  pub(super) fn publish_stopping(&self) {
    self.publication_guard().publish_stopping();
  }

  pub(super) fn register(self: &Arc<Self>, parker: &Arc<DriverParker>) -> GenerationStopGuard {
    {
      let mut parkers = self
        .parkers
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
      parkers.retain(|candidate| candidate.strong_count() != 0);
      parkers.push(Arc::downgrade(parker));
    }
    if self.is_stopping() {
      parker.unpark();
    }
    GenerationStopGuard {
      stop: Arc::clone(self),
      parker: Arc::downgrade(parker),
    }
  }

  /// Wake every active `block_on` frame without changing the generation state.
  /// The number of parkers is bounded by concurrent explicit drivers. Waking
  /// all avoids directing a queue wake only to a newer driver that is blocked
  /// inside its poll while an older driver is already asleep.
  pub(super) fn wake_all(&self) -> usize {
    let mut count = 0;
    let mut registered = self
      .parkers
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    registered.retain(|candidate| {
      let Some(parker) = candidate.upgrade() else {
        return false;
      };
      count += 1;
      // `DriverParker::unpark` invokes no user code and never enters the
      // generation registry, so waking under this lock is non-reentrant.
      parker.unpark();
      true
    });
    count
  }

  pub(super) fn begin_shutdown(&self) {
    self.publish_stopping();
    let parkers = {
      let mut registered = self
        .parkers
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
      let parkers = registered
        .iter()
        .filter_map(Weak::upgrade)
        .collect::<Vec<_>>();
      registered.clear();
      parkers
    };
    for parker in parkers {
      parker.unpark();
    }
  }
}

pub(super) struct GenerationStopPublicationGuard<'a> {
  stop: &'a GenerationStop,
  _publication: MutexGuard<'a, ()>,
}

impl GenerationStopPublicationGuard<'_> {
  pub(super) fn is_stopping(&self) -> bool {
    self.stop.is_stopping()
  }

  pub(super) fn publish_stopping(&self) {
    self.stop.stopping.store(true, Ordering::Release);
  }
}

pub(super) struct GenerationStopGuard {
  stop: Arc<GenerationStop>,
  parker: Weak<DriverParker>,
}

impl Drop for GenerationStopGuard {
  fn drop(&mut self) {
    let Some(parker) = self.parker.upgrade() else {
      return;
    };
    let mut registered = self
      .stop
      .parkers
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(index) = registered.iter().position(|candidate| {
      candidate
        .upgrade()
        .is_some_and(|value| Arc::ptr_eq(&value, &parker))
    }) {
      registered.swap_remove(index);
    }
  }
}

/// Whether a work-pending read may wait for the locks its sources live under.
#[derive(Clone, Copy)]
pub(super) enum PendingRead {
  /// Wait for each lock, for the exact answer. Only `begin_shutdown` reads
  /// its verdict this way; the host's poll never does.
  Locked,
  /// Never wait: a source whose lock another thread holds reads as pending.
  /// For the host's poll, which must never block; see
  /// `RuntimeController::runtime_work_pending` for why a held lock is not
  /// always about to come back.
  NonBlocking,
}

impl PendingRead {
  /// `pending` applied to the state behind `mutex`, or `true` without looking
  /// when this is [`Self::NonBlocking`] and another thread holds the lock.
  /// Poison is ignored, as at every other lock site here.
  pub(super) fn read<T>(self, mutex: &Mutex<T>, pending: impl FnOnce(&T) -> bool) -> bool {
    let state = match self {
      Self::Locked => mutex.lock(),
      Self::NonBlocking => match mutex.try_lock() {
        Ok(state) => Ok(state),
        Err(std::sync::TryLockError::Poisoned(poisoned)) => Err(poisoned),
        Err(std::sync::TryLockError::WouldBlock) => return true,
      },
    };
    pending(&state.unwrap_or_else(std::sync::PoisonError::into_inner))
  }
}

pub(super) struct GenerationWorkState {
  closed: bool,
  pub(super) next_task_id: u64,
  pub(super) active: usize,
  pub(super) abort_handles: FxHashMap<u64, AbortHandle>,
}

pub(super) struct GenerationWork {
  pub(super) id: u64,
  pub(super) state: Mutex<GenerationWorkState>,
  idle: Condvar,
}

impl GenerationWork {
  pub(super) fn new() -> Arc<Self> {
    Arc::new(Self {
      id: next_runtime_generation(),
      state: Mutex::new(GenerationWorkState {
        closed: false,
        next_task_id: 0,
        active: 0,
        abort_handles: FxHashMap::default(),
      }),
      idle: Condvar::new(),
    })
  }

  pub(super) fn try_register_async(
    self: &Arc<Self>,
  ) -> Option<(AbortRegistration, GenerationWorkGuard)> {
    let (abort_handle, abort_registration) = AbortHandle::new_pair();
    let mut state = self
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    if state.closed {
      return None;
    }
    let task_id = state.next_task_id;
    let Some(next_task_id) = state.next_task_id.checked_add(1) else {
      drop(state);
      panic!("async runtime generation task id space exhausted");
    };
    state.next_task_id = next_task_id;
    state.active += 1;
    state.abort_handles.insert(task_id, abort_handle);
    Some((
      abort_registration,
      GenerationWorkGuard {
        work: Arc::clone(self),
        task_id: Some(task_id),
      },
    ))
  }

  pub(super) fn try_register_work(self: &Arc<Self>) -> Option<GenerationWorkGuard> {
    let mut state = self
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    if state.closed {
      return None;
    }
    state.active += 1;
    Some(GenerationWorkGuard {
      work: Arc::clone(self),
      task_id: None,
    })
  }

  pub(super) fn close_and_abort(&self) {
    // Take the handles out instead of cloning them into a new `Vec`: nothing
    // is allocated under the state lock, and no guard retiring later frees a
    // handle under it (see `GenerationWorkGuard::drop`). Admission is closed
    // in the same critical section, so no handle can be added afterwards.
    let abort_handles = {
      let mut state = self
        .state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
      state.closed = true;
      std::mem::take(&mut state.abort_handles)
    };
    for abort_handle in abort_handles.values() {
      abort_handle.abort();
    }
  }

  pub(super) fn wait_until_idle(&self) {
    self.wait_until_idle_retiring(|| false, || {});
  }

  /// The predicate `wait_until_idle` sleeps on, read without sleeping;
  /// `read` decides whether it may wait for the state lock.
  pub(super) fn has_active_work(&self, read: PendingRead) -> bool {
    read.read(&self.state, |state| state.active != 0)
  }

  /// Wait until every registered guard has retired, retiring deferred work
  /// on this stack whenever `has_deferred` reports some. Such work (a runnable
  /// rejected after the executor queue closed, or the runnables a terminal
  /// failure transition moved aside on a waker's stack) holds guards, so the
  /// generation can only become idle once the waiter drops them; `retire`
  /// runs with no lock held. `notify_idle_waiters` publishes new deferred
  /// work under the state lock, so a check made here cannot miss it.
  pub(super) fn wait_until_idle_retiring(
    &self,
    has_deferred: impl Fn() -> bool,
    retire: impl Fn(),
  ) {
    let mut state = self
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    while state.active != 0 {
      if has_deferred() {
        drop(state);
        retire();
        state = self
          .state
          .lock()
          .unwrap_or_else(std::sync::PoisonError::into_inner);
        continue;
      }
      state = self
        .idle
        .wait(state)
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    }
  }

  pub(super) fn notify_idle_waiters(&self) {
    let _state = self
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    self.idle.notify_all();
  }
}

pub(super) struct GenerationWorkGuard {
  work: Arc<GenerationWork>,
  task_id: Option<u64>,
}

impl Drop for GenerationWorkGuard {
  fn drop(&mut self) {
    // The removed handle is usually the last owner of the task's abort state,
    // so dropping it frees memory and drops the waker parked there. Neither
    // runs under the state lock: the host's work-pending poll reads it, and
    // on `wasm32-wasip1-threads` a trap in there unwinds nothing, which
    // would leave the lock held for good.
    let abort_handle = {
      let mut state = self
        .work
        .state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
      let abort_handle = self
        .task_id
        .and_then(|task_id| state.abort_handles.remove(&task_id));
      state.active = state
        .active
        .checked_sub(1)
        .expect("generation work count underflow");
      if state.active == 0 {
        self.work.idle.notify_all();
      }
      abort_handle
    };
    drop(abort_handle);
  }
}

/// Keeps accepted async work registered until the complete task generator has
/// been destroyed. In particular, an executor queue may close after
/// registration but before the initial runnable is published. `async-task`
/// then drops the generator unpolled, whose compiler-generated capture order
/// must not be allowed to retire the generation guard before user captures.
pub(super) struct RegisteredTaskFuture<F> {
  future: ManuallyDrop<F>,
  registration: Option<GenerationWorkGuard>,
  generation: u64,
}

impl<F> RegisteredTaskFuture<F> {
  pub(super) fn new(future: F, registration: GenerationWorkGuard, generation: u64) -> Self {
    Self {
      future: ManuallyDrop::new(future),
      registration: Some(registration),
      generation,
    }
  }
}

impl<F: Future> Future for RegisteredTaskFuture<F> {
  type Output = F::Output;

  fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
    // SAFETY: `future` is never moved after `RegisteredTaskFuture` is pinned.
    let this = unsafe { self.get_unchecked_mut() };
    let _generation = RuntimeGenerationGuard::enter(this.generation);
    // SAFETY: `ManuallyDrop<F>` has the same layout as `F`, and the field is
    // structurally pinned for the lifetime of `self`.
    unsafe { Pin::new_unchecked(&mut *this.future) }.poll(cx)
  }
}

impl<F> Drop for RegisteredTaskFuture<F> {
  fn drop(&mut self) {
    let _generation = RuntimeGenerationGuard::enter(self.generation);
    let _ = catch_unwind_contained(|| {
      // SAFETY: this is the sole destruction path for `future`.
      unsafe { ManuallyDrop::drop(&mut self.future) };
    });
    // Shutdown/restart may observe this generation idle only after every user
    // capture and caught panic payload above has retired.
    drop(self.registration.take());
  }
}

#[cfg(napi_runtime_os_threads)]
pub(super) struct RegisteredBlockingFunction<F> {
  function: Option<F>,
  registration: Option<GenerationWorkGuard>,
  generation: u64,
}

#[cfg(napi_runtime_os_threads)]
impl<F> RegisteredBlockingFunction<F> {
  pub(super) fn new(function: F, registration: GenerationWorkGuard, generation: u64) -> Self {
    Self {
      function: Some(function),
      registration: Some(registration),
      generation,
    }
  }

  pub(super) fn run<T>(mut self) -> Result<T, JoinError>
  where
    F: FnOnce() -> T,
  {
    on_thread_handoff();
    let _generation = RuntimeGenerationGuard::enter(self.generation);
    let result = catch_unwind_join_error(
      self
        .function
        .take()
        .expect("blocking function must be available"),
    );
    drop(self.registration.take());
    result
  }
}

#[cfg(napi_runtime_os_threads)]
impl<F> Drop for RegisteredBlockingFunction<F> {
  fn drop(&mut self) {
    let _generation = RuntimeGenerationGuard::enter(self.generation);
    if let Some(function) = self.function.take() {
      let _ = catch_unwind_contained(|| drop(function));
    }
    // A submission accepted by the controller may reach a queue that shutdown
    // already closed. Keep it registered until all captured user state above
    // has been destroyed on the submitting thread.
    drop(self.registration.take());
  }
}
