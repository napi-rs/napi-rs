use super::*;

static NEXT_CURRENT_THREAD_DISPATCH_ID: AtomicU64 = AtomicU64::new(0);

pub(in crate::async_runtime) fn next_current_thread_dispatch_id() -> u64 {
  next_unique_id(
    &NEXT_CURRENT_THREAD_DISPATCH_ID,
    "CurrentThread dispatch id space exhausted",
  )
  .checked_add(1)
  .expect("CurrentThread dispatch id space exhausted")
}

#[derive(Default)]
pub(in crate::async_runtime) struct CurrentThreadSchedulerState {
  pub(super) active_host_turns: usize,
  pub(in crate::async_runtime) active_dispatch_calls: usize,
  pub(in crate::async_runtime) dispatch_publications: Vec<CurrentThreadDispatchPublication>,
}

pub(in crate::async_runtime) struct CurrentThreadDispatchPublication {
  pub(in crate::async_runtime) dispatch: u64,
  pub(in crate::async_runtime) republish_requested: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::async_runtime) enum CurrentThreadDispatchRequest {
  Accepted,
  Coalesced,
  Unavailable,
}

enum CurrentThreadDispatchPublicationStep {
  Republish,
  Complete(Option<CurrentThreadHostDispatchResult>),
}

pub(in crate::async_runtime) struct CurrentThreadHostTurn {
  executor: Arc<CurrentThreadExecutor>,
  draining: bool,
  _generation: RuntimeGenerationGuard,
}

impl CurrentThreadHostTurn {
  pub(in crate::async_runtime) fn drive(&mut self) {
    let executor = Arc::clone(&self.executor);
    executor.drive_admitted_host_turn(self);
  }

  fn release_draining(&mut self) {
    if !self.draining {
      return;
    }
    let _scheduler = self
      .executor
      .scheduler_idle_lock
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    self.executor.draining.store(false, Ordering::Release);
    self.draining = false;
  }
}

impl Drop for CurrentThreadHostTurn {
  fn drop(&mut self) {
    let mut scheduler = self
      .executor
      .scheduler_idle_lock
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    if self.draining {
      self.executor.draining.store(false, Ordering::Release);
      self.draining = false;
    }
    scheduler.active_host_turns = scheduler
      .active_host_turns
      .checked_sub(1)
      .expect("CurrentThread active host-turn count underflow");
    self.executor.scheduler_idle.notify_all();
  }
}

/// Retains one admitted CurrentThread host callback in its runtime generation.
///
/// The host must keep this opaque lease alive until its native callback has
/// acknowledged or failed the delivery and destroyed every callback-owned
/// payload. The `Rc` marker prevents moving a TLS generation guard to another
/// thread before it restores the callback thread's prior runtime identity.
#[must_use = "the host callback lease must outlive delivery completion and callback payloads"]
pub struct CurrentThreadTaskCallbackLease {
  _host_turn: CurrentThreadHostTurn,
  _not_send: std::marker::PhantomData<std::rc::Rc<()>>,
}

impl CurrentThreadTaskCallbackLease {
  pub(in crate::async_runtime) fn new(host_turn: CurrentThreadHostTurn) -> Self {
    Self {
      _host_turn: host_turn,
      _not_send: std::marker::PhantomData,
    }
  }
}

pub(super) struct CurrentThreadDispatchCall<'a> {
  executor: &'a CurrentThreadExecutor,
  publication: Option<u64>,
  _generation: RuntimeGenerationGuard,
}

impl CurrentThreadDispatchCall<'_> {
  fn finish_publication(&mut self, scheduler: &mut CurrentThreadSchedulerState) {
    let dispatch = self
      .publication
      .expect("the CurrentThread dispatch call must own a publication");
    let index = scheduler
      .dispatch_publications
      .iter()
      .position(|publication| publication.dispatch == dispatch)
      .expect("the CurrentThread dispatch publication must remain registered");
    scheduler.dispatch_publications.swap_remove(index);
    self.publication = None;
  }
}

impl Drop for CurrentThreadDispatchCall<'_> {
  fn drop(&mut self) {
    let mut scheduler = self
      .executor
      .scheduler_idle_lock
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(dispatch) = self.publication.take()
      && let Some(index) = scheduler
        .dispatch_publications
        .iter()
        .position(|publication| publication.dispatch == dispatch)
    {
      scheduler.dispatch_publications.swap_remove(index);
    }
    scheduler.active_dispatch_calls = scheduler
      .active_dispatch_calls
      .checked_sub(1)
      .expect("CurrentThread active dispatch-call count underflow");
    self.executor.scheduler_idle.notify_all();
  }
}

pub(in crate::async_runtime) struct CurrentThreadDispatchCancellationGuard<'a>(
  &'a CurrentThreadExecutor,
);

impl Drop for CurrentThreadDispatchCancellationGuard<'_> {
  fn drop(&mut self) {
    self
      .0
      .cancelling_failed_dispatch
      .store(false, Ordering::Release);
  }
}

enum CurrentThreadDispatchFailureAction<'a> {
  None,
  Cancel(CurrentThreadDispatchCancellationGuard<'a>),
  Publish {
    dispatch: u64,
    call: CurrentThreadDispatchCall<'a>,
  },
}

struct CurrentThreadDispatchFailureRecovery<'a> {
  action: CurrentThreadDispatchFailureAction<'a>,
  _registry_cancellation: CurrentThreadRegistryCancellationGuard<'a>,
}

struct CurrentThreadRegistryCancellationGuard<'a> {
  registry: &'a CurrentThreadTaskDriverRegistry,
  failure: Option<CurrentThreadTaskDispatchFailure>,
}

impl CurrentThreadRegistryCancellationGuard<'_> {
  fn new(
    registry: &CurrentThreadTaskDriverRegistry,
    failure: CurrentThreadTaskDispatchFailure,
  ) -> CurrentThreadRegistryCancellationGuard<'_> {
    CurrentThreadRegistryCancellationGuard {
      registry,
      failure: Some(failure),
    }
  }
}

impl Drop for CurrentThreadRegistryCancellationGuard<'_> {
  fn drop(&mut self) {
    if let Some(failure) = self.failure.take() {
      let _ = catch_unwind_contained(|| self.registry.finish_cancellation(failure));
    }
  }
}

impl CurrentThreadExecutor {
  pub(super) fn lock_scheduler_for_publication(
    &self,
  ) -> MutexGuard<'_, CurrentThreadSchedulerState> {
    #[cfg(all(test, napi_runtime_os_threads))]
    match self.scheduler_idle_lock.try_lock() {
      Ok(scheduler) => scheduler,
      Err(std::sync::TryLockError::WouldBlock) => {
        run_current_thread_dispatch_publication_blocked_test_hook();
        self
          .scheduler_idle_lock
          .lock()
          .unwrap_or_else(std::sync::PoisonError::into_inner)
      }
      Err(std::sync::TryLockError::Poisoned(error)) => error.into_inner(),
    }
    #[cfg(any(not(test), not(napi_runtime_os_threads)))]
    self
      .scheduler_idle_lock
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner)
  }

  pub(in crate::async_runtime) fn request_drain_with(
    self: &Arc<Self>,
    next_dispatch: impl FnOnce() -> u64,
  ) -> CurrentThreadDispatchRequest {
    let mut scheduler = self.lock_scheduler_for_publication();
    if self.stop.is_stopping() || self.cancelling_failed_dispatch.load(Ordering::Acquire) {
      return CurrentThreadDispatchRequest::Unavailable;
    }
    if self.draining.load(Ordering::Acquire) || self.dispatch_pending.load(Ordering::Acquire) != 0 {
      return CurrentThreadDispatchRequest::Coalesced;
    }
    let dispatch = next_dispatch();
    if self
      .dispatch_pending
      .compare_exchange(0, dispatch, Ordering::AcqRel, Ordering::Acquire)
      .is_err()
    {
      return CurrentThreadDispatchRequest::Coalesced;
    }
    let dispatch_call = self
      .begin_host_dispatch_publication(&mut scheduler, dispatch)
      .expect("a fresh CurrentThread dispatch must own its publication");
    drop(scheduler);
    match self.publish_host_dispatch(dispatch, dispatch_call) {
      CurrentThreadHostDispatchResult::Accepted | CurrentThreadHostDispatchResult::Failed(_) => {
        CurrentThreadDispatchRequest::Accepted
      }
      CurrentThreadHostDispatchResult::Unavailable => CurrentThreadDispatchRequest::Unavailable,
    }
  }

  fn claim_dispatch_call<'a>(
    &'a self,
    scheduler: &mut CurrentThreadSchedulerState,
  ) -> CurrentThreadDispatchCall<'a> {
    let generation = RuntimeGenerationGuard::enter(self.generation);
    let active_dispatch_calls = scheduler
      .active_dispatch_calls
      .checked_add(1)
      .expect("CurrentThread active dispatch-call count exhausted");
    scheduler.active_dispatch_calls = active_dispatch_calls;
    CurrentThreadDispatchCall {
      executor: self,
      publication: None,
      _generation: generation,
    }
  }

  pub(super) fn begin_host_dispatch_publication<'a>(
    &'a self,
    scheduler: &mut CurrentThreadSchedulerState,
    dispatch: u64,
  ) -> Option<CurrentThreadDispatchCall<'a>> {
    // See the implementation notes in this crate's README.
    if let Some(publication) = scheduler
      .dispatch_publications
      .iter_mut()
      .find(|publication| publication.dispatch == dispatch)
    {
      publication.republish_requested = true;
      return None;
    }
    let mut dispatch_call = self.claim_dispatch_call(scheduler);
    scheduler
      .dispatch_publications
      .push(CurrentThreadDispatchPublication {
        dispatch,
        republish_requested: false,
      });
    dispatch_call.publication = Some(dispatch);
    Some(dispatch_call)
  }

  pub(super) fn publish_host_dispatch(
    self: &Arc<Self>,
    dispatch: u64,
    mut dispatch_call: CurrentThreadDispatchCall<'_>,
  ) -> CurrentThreadHostDispatchResult {
    let mut panic_payload = RetainedPanicPayload::default();
    loop {
      let result = match catch_unwind(AssertUnwindSafe(|| {
        #[cfg(all(test, napi_runtime_os_threads))]
        run_current_thread_dispatch_call_test_hook();
        let result = (self.task_dispatch)(dispatch);
        #[cfg(all(test, napi_runtime_os_threads))]
        run_current_thread_dispatch_returned_test_hook();
        result
      })) {
        Ok(result) => Some(result),
        Err(payload) => {
          panic_payload.capture(payload);
          None
        }
      };

      let step = catch_unwind(AssertUnwindSafe(|| {
        let (republish, cancelling, failure, result) = {
          let mut scheduler = self
            .scheduler_idle_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
          let index = scheduler
            .dispatch_publications
            .iter()
            .position(|publication| publication.dispatch == dispatch)
            .expect("the CurrentThread dispatch publication must remain registered");
          let dispatch_remains_pending = self.dispatch_pending.load(Ordering::Acquire) == dispatch;
          let republish = dispatch_remains_pending
            && !self.stop.is_stopping()
            && !self.cancelling_failed_dispatch.load(Ordering::Acquire)
            && scheduler.dispatch_publications[index].republish_requested;
          if republish {
            if let Some(CurrentThreadHostDispatchResult::Failed(failure)) = result {
              let _ = self.task_drivers.rearm_failed_publication(failure);
            }
            scheduler.dispatch_publications[index].republish_requested = false;
            (true, None, None, result)
          } else {
            dispatch_call.finish_publication(&mut scheduler);
            let failure = if let Some(CurrentThreadHostDispatchResult::Failed(failure)) = result {
              #[cfg(all(test, napi_runtime_os_threads))]
              run_current_thread_failed_publication_retired_test_hook();
              self.begin_host_dispatch_failure_locked(&mut scheduler, failure)
            } else {
              None
            };
            let cancelling = (result == Some(CurrentThreadHostDispatchResult::Unavailable)
              && dispatch_remains_pending)
              .then(|| self.retire_unavailable_host_dispatch_locked(dispatch))
              .flatten();
            let result = if result == Some(CurrentThreadHostDispatchResult::Unavailable)
              && !dispatch_remains_pending
            {
              // A synchronous callback may already have consumed, cancelled, or
              // superseded this exact capability.
              Some(CurrentThreadHostDispatchResult::Accepted)
            } else {
              result
            };
            (false, cancelling, failure, result)
          }
        };

        if republish {
          return CurrentThreadDispatchPublicationStep::Republish;
        }
        if let Some(cancelling) = cancelling {
          self.cancel_work_after_host_dispatch_failure(cancelling);
        }
        if let Some(failure) = failure {
          self.run_host_dispatch_failure(failure.action);
        }
        CurrentThreadDispatchPublicationStep::Complete(result)
      }));

      match step {
        Ok(CurrentThreadDispatchPublicationStep::Republish) => {}
        Ok(CurrentThreadDispatchPublicationStep::Complete(result)) => {
          if panic_payload.is_some() {
            panic_payload.resume();
          }
          return result
            .expect("a CurrentThread host dispatch without a result must resume its panic");
        }
        Err(payload) => {
          panic_payload.capture(payload);
          panic_payload.resume();
        }
      }
    }
  }

  fn claim_host_turn(
    self: &Arc<Self>,
    scheduler: &mut CurrentThreadSchedulerState,
  ) -> CurrentThreadHostTurn {
    scheduler.active_host_turns = scheduler
      .active_host_turns
      .checked_add(1)
      .expect("CurrentThread active host-turn count exhausted");
    self.draining.store(true, Ordering::Release);
    CurrentThreadHostTurn {
      executor: Arc::clone(self),
      draining: true,
      _generation: RuntimeGenerationGuard::enter(self.generation),
    }
  }

  pub(in crate::async_runtime) fn try_admit_host_turn(
    self: &Arc<Self>,
    dispatch: u64,
  ) -> Option<CurrentThreadHostTurn> {
    let mut scheduler = self
      .scheduler_idle_lock
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    if self.stop.is_stopping() || self.draining.load(Ordering::Acquire) {
      return None;
    }
    if dispatch == 0
      || self
        .dispatch_pending
        .compare_exchange(dispatch, 0, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
      return None;
    }
    #[cfg(all(test, napi_runtime_os_threads))]
    run_current_thread_dispatch_claim_test_hook();
    let _ =
      self
        .recovery_dispatch
        .compare_exchange(dispatch, 0, Ordering::AcqRel, Ordering::Acquire);
    Some(self.claim_host_turn(&mut scheduler))
  }

  #[cfg(test)]
  fn try_admit_host_turn_without_dispatch(self: &Arc<Self>) -> Option<CurrentThreadHostTurn> {
    let mut scheduler = self
      .scheduler_idle_lock
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    if self.stop.is_stopping() || self.draining.load(Ordering::Acquire) {
      return None;
    }
    Some(self.claim_host_turn(&mut scheduler))
  }

  #[cfg(test)]
  pub(in crate::async_runtime) fn drive_host_turn(self: &Arc<Self>) {
    let dispatch = self.dispatch_pending.load(Ordering::Acquire);
    let host_turn = if dispatch == 0 {
      self.try_admit_host_turn_without_dispatch()
    } else {
      self.try_admit_host_turn(dispatch)
    };
    if let Some(mut host_turn) = host_turn {
      host_turn.drive();
    }
  }

  #[cfg(test)]
  pub(in crate::async_runtime) fn drive_host_turn_for_dispatch(self: &Arc<Self>, dispatch: u64) {
    if let Some(mut host_turn) = self.try_admit_host_turn(dispatch) {
      host_turn.drive();
    }
  }

  /// Drive a host turn whose scheduler role was claimed while the controller
  /// still held the lifecycle mutex. See
  /// the implementation notes in this crate's README.
  fn drive_admitted_host_turn(self: &Arc<Self>, host_turn: &mut CurrentThreadHostTurn) {
    // A host turn is the continuation a terminal failure on a waker's stack
    // relies on: cancel the work it moved aside before polling anything new.
    self.retire_rejected_work_off_waker_stack();
    #[cfg(napi_runtime_os_threads)]
    let mut runnable_streak = 0usize;
    for _ in 0..Self::HOST_TURN_RUNNABLE_BUDGET {
      #[cfg(napi_runtime_os_threads)]
      if runnable_streak >= Self::RUNNABLE_FAIRNESS_QUANTUM {
        runnable_streak = 0;
        if self.run_one_blocking() {
          continue;
        }
      }
      if self.drain_one() {
        #[cfg(napi_runtime_os_threads)]
        {
          runnable_streak += 1;
        }
        continue;
      }
      #[cfg(napi_runtime_os_threads)]
      if self.run_one_blocking() {
        runnable_streak = 0;
        continue;
      }
      break;
    }
    // A bounded turn releases queue-drain exclusivity before publishing its
    // continuation, but remains an active host turn until that publication
    // returns. Shutdown waits for the latter lifecycle role, not merely the
    // former exclusivity bit.
    host_turn.release_draining();
    self.request_drain_if_work_remains();
  }

  pub(in crate::async_runtime) fn request_drain_if_queued(self: &Arc<Self>) {
    self.retire_rejected_work_off_waker_stack();
    if !self.has_serviceable_work() {
      return;
    }
    let mut scheduler = self.lock_scheduler_for_publication();
    if self.stop.is_stopping()
      || self.cancelling_failed_dispatch.load(Ordering::Acquire)
      || self.draining.load(Ordering::Acquire)
    {
      return;
    }
    let dispatch = self.dispatch_pending.load(Ordering::Acquire);
    if dispatch == 0 {
      drop(scheduler);
      self.request_drain_if_work_remains();
      return;
    }

    // A newly registered host joins the existing all-host race through its own
    // delivery token. Reusing the executor capability preserves every other
    // host's accepted attempt and lets old registration tokens fail closed.
    let Some(dispatch_call) = self.begin_host_dispatch_publication(&mut scheduler, dispatch) else {
      return;
    };
    drop(scheduler);
    let _ = self.publish_host_dispatch(dispatch, dispatch_call);
  }

  fn retire_unavailable_host_dispatch_locked(
    &self,
    dispatch: u64,
  ) -> Option<CurrentThreadDispatchCancellationGuard<'_>> {
    if self
      .dispatch_pending
      .compare_exchange(dispatch, 0, Ordering::AcqRel, Ordering::Acquire)
      .is_err()
    {
      return None;
    }
    if self
      .recovery_dispatch
      .compare_exchange(dispatch, 0, Ordering::AcqRel, Ordering::Acquire)
      .is_ok()
    {
      self.begin_failed_dispatch_cancellation()
    } else {
      None
    }
  }

  pub(in crate::async_runtime) fn cancel_host_dispatch(
    self: &Arc<Self>,
    failure: CurrentThreadTaskDispatchFailure,
  ) {
    // See the implementation notes in this crate's README.
    let failure = {
      let mut scheduler = self
        .scheduler_idle_lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
      self.begin_host_dispatch_failure_locked(&mut scheduler, failure)
    };
    if let Some(failure) = failure {
      self.run_host_dispatch_failure(failure.action);
    }
    self.retire_rejected_work_off_waker_stack();
  }

  fn begin_host_dispatch_failure_locked<'a>(
    &'a self,
    scheduler: &mut CurrentThreadSchedulerState,
    failure: CurrentThreadTaskDispatchFailure,
  ) -> Option<CurrentThreadDispatchFailureRecovery<'a>> {
    if !self.task_drivers.is_current_failure(failure) {
      return None;
    }
    let registry_cancellation =
      CurrentThreadRegistryCancellationGuard::new(self.task_drivers, failure);
    let action = self.begin_host_dispatch_failure_transition_locked(scheduler, failure.dispatch);
    Some(CurrentThreadDispatchFailureRecovery {
      action,
      _registry_cancellation: registry_cancellation,
    })
  }

  fn begin_host_dispatch_failure_transition_locked<'a>(
    &'a self,
    scheduler: &mut CurrentThreadSchedulerState,
    dispatch: u64,
  ) -> CurrentThreadDispatchFailureAction<'a> {
    if dispatch == 0
      || self
        .dispatch_pending
        .compare_exchange(dispatch, 0, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
      return CurrentThreadDispatchFailureAction::None;
    }
    #[cfg(all(test, napi_runtime_os_threads))]
    run_current_thread_dispatch_recovery_test_hook();

    if self
      .recovery_dispatch
      .compare_exchange(dispatch, 0, Ordering::AcqRel, Ordering::Acquire)
      .is_ok()
    {
      // The one fresh-turn replacement failed too. Polling inline here would
      // re-enter the host callback, while another retry could spin forever.
      // Claim terminal cancellation before allowing another publication.
      return self.begin_failed_dispatch_cancellation().map_or(
        CurrentThreadDispatchFailureAction::None,
        CurrentThreadDispatchFailureAction::Cancel,
      );
    }

    if self.stop.is_stopping()
      || self.cancelling_failed_dispatch.load(Ordering::Acquire)
      || self.draining.load(Ordering::Acquire)
      || !self.has_serviceable_work()
    {
      return CurrentThreadDispatchFailureAction::None;
    }

    // Consume the failed capability and reserve its sole replacement while
    // publication is excluded. A newly registered host can only join this
    // tagged replacement, never publish an untagged dispatch in between.
    let replacement = next_current_thread_dispatch_id();
    self.recovery_dispatch.store(replacement, Ordering::Release);
    self.dispatch_pending.store(replacement, Ordering::Release);
    let dispatch_call = self
      .begin_host_dispatch_publication(scheduler, replacement)
      .expect("a reserved CurrentThread replacement must own its publication");
    CurrentThreadDispatchFailureAction::Publish {
      dispatch: replacement,
      call: dispatch_call,
    }
  }

  #[cfg(test)]
  pub(in crate::async_runtime) fn cancel_host_dispatch_for_test(self: &Arc<Self>, dispatch: u64) {
    let failure = {
      let mut scheduler = self
        .scheduler_idle_lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
      self.begin_host_dispatch_failure_transition_locked(&mut scheduler, dispatch)
    };
    self.run_host_dispatch_failure(failure);
  }

  fn run_host_dispatch_failure(self: &Arc<Self>, failure: CurrentThreadDispatchFailureAction<'_>) {
    match failure {
      CurrentThreadDispatchFailureAction::None => {}
      CurrentThreadDispatchFailureAction::Cancel(cancelling) => {
        self.cancel_work_after_host_dispatch_failure(cancelling);
      }
      CurrentThreadDispatchFailureAction::Publish { dispatch, call } => {
        let _ = self.publish_host_dispatch(dispatch, call);
      }
    }
  }

  pub(in crate::async_runtime) fn begin_failed_dispatch_cancellation(
    &self,
  ) -> Option<CurrentThreadDispatchCancellationGuard<'_>> {
    if self
      .cancelling_failed_dispatch
      .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
      .is_err()
    {
      return None;
    }
    self.dispatch_pending.store(0, Ordering::Release);
    self.recovery_dispatch.store(0, Ordering::Release);
    Some(CurrentThreadDispatchCancellationGuard(self))
  }
}
