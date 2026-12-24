use super::*;

pub(in crate::async_runtime) struct CurrentThreadBlockingAdmission {
  pub(in crate::async_runtime) state: Mutex<CurrentThreadBlockingAdmissionState>,
}

pub(in crate::async_runtime) struct CurrentThreadBlockingAdmissionState {
  pub(in crate::async_runtime) owner: Option<BlockingOwnerToken>,
  pub(super) closed: bool,
  #[cfg(napi_runtime_os_threads)]
  pub(in crate::async_runtime) queue: BlockingQueue,
}

pub(in crate::async_runtime) struct CurrentThreadBlockingGuard<'a> {
  executor: &'a CurrentThreadExecutor,
  owner: BlockingOwnerToken,
  previous_owner: Option<BlockingOwnerToken>,
  owns_lane: bool,
}

impl CurrentThreadBlockingGuard<'_> {
  fn counts_active_lane(&self) -> bool {
    self.owns_lane
  }
}

impl Drop for CurrentThreadBlockingGuard<'_> {
  fn drop(&mut self) {
    BLOCKING_OWNER.with(|current| current.set(self.previous_owner));
    if !self.owns_lane {
      return;
    }
    let mut state = self
      .executor
      .blocking_admission
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    debug_assert_eq!(state.owner, Some(self.owner));
    state.owner = None;
    drop(state);
    self.executor.stop.wake_all();
  }
}

impl CurrentThreadExecutor {
  pub(in crate::async_runtime) fn enter_blocking_owner(
    &self,
    owner: BlockingOwnerToken,
    owns_lane: bool,
  ) -> CurrentThreadBlockingGuard<'_> {
    let previous_owner = BLOCKING_OWNER.with(|current| current.replace(Some(owner)));
    CurrentThreadBlockingGuard {
      executor: self,
      owner,
      previous_owner,
      owns_lane,
    }
  }

  pub(in crate::async_runtime) fn schedule_blocking<F, T>(
    self: &Arc<Self>,
    function: F,
    registration: GenerationWorkGuard,
  ) -> JoinHandle<T>
  where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
  {
    // See the implementation notes in this crate's README.
    self.metrics.blocking_scheduled();
    let mut function = Some(function);
    let mut registration = Some(registration);
    let ambient_owner = BLOCKING_OWNER
      .with(std::cell::Cell::get)
      .filter(|owner| owner.executor_id == self.id);
    let mut run_owner = None;
    let mut owns_lane = false;
    let mut rejected = false;

    #[cfg(napi_runtime_os_threads)]
    let (sender, receiver) = oneshot::channel();
    #[cfg(napi_runtime_os_threads)]
    let dependency = BlockingDependency {
      job: BlockingJobId(next_unique_id(
        &NEXT_BLOCKING_JOB_ID,
        "blocking job id space exhausted",
      )),
      owner: ambient_owner,
    };
    #[cfg(napi_runtime_os_threads)]
    let mut queued = false;

    {
      let mut state = self
        .blocking_admission
        .state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
      #[cfg(all(test, napi_runtime_os_threads))]
      run_current_thread_blocking_claim_test_hook();
      // Shutdown publishes generation stop before taking this mutex. Recheck
      // it while admission is serialized so work cannot claim or queue for the
      // CurrentThread lane after stop publication.
      if self.stop.is_stopping()
        || state.closed
        || self.cancelling_failed_dispatch.load(Ordering::Acquire)
      {
        rejected = true;
      } else if ambient_owner.is_some() && state.owner == ambient_owner {
        run_owner = ambient_owner;
      } else {
        #[cfg(napi_runtime_os_threads)]
        let queue_empty = state.queue.is_empty();
        #[cfg(not(napi_runtime_os_threads))]
        let queue_empty = true;

        if state.owner.is_none() && queue_empty {
          let owner = self.fresh_owner_token();
          state.owner = Some(owner);
          run_owner = Some(owner);
          owns_lane = true;
        } else {
          #[cfg(napi_runtime_os_threads)]
          {
            let function = function
              .take()
              .expect("blocking function must be available");
            let registration = registration
              .take()
              .expect("blocking registration must be available");
            let generation = self.generation;
            let function = RegisteredBlockingFunction::new(function, registration, generation);
            state.queue.push(QueuedBlocking {
              id: dependency.job,
              run: Box::new(move || {
                let _generation = RuntimeGenerationGuard::enter(generation);
                let result = function
                  .run()
                  .map(|output| ContainedTaskOutput::new(output, generation));
                let _ = sender.send(result);
              }),
            });
            queued = true;
          }
          #[cfg(not(napi_runtime_os_threads))]
          {
            // This arm is threadless by construction: without
            // `napi_runtime_os_threads` no second thread exists to reach
            // unrelated concurrent admission. Same-stack nesting carries
            // `ambient_owner` and takes the borrowing branch above. On
            // `wasm32-wasip1-threads` a second thread DOES reach here, which
            // is why that target takes the queueing branch instead.
            rejected = true;
          }
        }
      }
    }

    #[cfg(napi_runtime_os_threads)]
    if queued {
      self.stop.wake_all();
      if self.has_serviceable_blocking_work() && !self.draining.load(Ordering::Acquire) {
        self.request_drain();
      }
      return JoinHandle(JoinHandleInner::Blocking {
        receiver,
        dependency,
        published: PublishedBlockingDependencies::default(),
      });
    }

    if rejected {
      let _generation = RuntimeGenerationGuard::enter(self.generation);
      let _ = catch_unwind_contained(|| drop(function.take()));
      drop(registration.take());
      return JoinHandle(JoinHandleInner::Ready(Some(Err(JoinError {
        message: "the async runtime stopped before the blocking task could start".to_string(),
      }))));
    }

    let owner = run_owner.expect("accepted CurrentThread blocking work must own or borrow a lane");
    let blocking = self.enter_blocking_owner(owner, owns_lane);
    let _registration = registration
      .take()
      .expect("blocking registration must be available");
    let _generation = RuntimeGenerationGuard::enter(self.generation);
    let result = {
      let _task = self.metrics.blocking_started(blocking.counts_active_lane());
      on_thread_handoff();
      catch_unwind_join_error(
        function
          .take()
          .expect("blocking function must be available"),
      )
    }
    .map(|output| ContainedTaskOutput::new(output, self.generation));
    drop(blocking);
    #[cfg(napi_runtime_os_threads)]
    if owns_lane && !self.draining.load(Ordering::Acquire) {
      // An admitted host turn already owns a bounded queue driver. Let its
      // outer loop service the released FIFO so blocking work cannot bypass
      // the host-turn budget and monopolize the JavaScript event loop.
      self.service_queued_blocking_work();
    }
    JoinHandle(JoinHandleInner::Ready(Some(result)))
  }

  #[cfg(napi_runtime_os_threads)]
  fn take_queued_blocking(
    &self,
  ) -> Option<(
    Box<dyn FnOnce() + Send + 'static>,
    CurrentThreadBlockingGuard<'_>,
  )> {
    let (job, owner) = {
      let mut state = self
        .blocking_admission
        .state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
      #[cfg(all(test, napi_runtime_os_threads))]
      run_current_thread_blocking_claim_test_hook();
      if self.stop.is_stopping()
        || state.closed
        || self.cancelling_failed_dispatch.load(Ordering::Acquire)
        || state.owner.is_some()
      {
        return None;
      }
      let job = state.queue.pop_front()?;
      let owner = self.fresh_owner_token();
      state.owner = Some(owner);
      (job, owner)
    };
    Some((job, self.enter_blocking_owner(owner, true)))
  }

  #[cfg(napi_runtime_os_threads)]
  pub(in crate::async_runtime) fn run_one_blocking(&self) -> bool {
    let Some((job, blocking)) = self.take_queued_blocking() else {
      return false;
    };
    let _generation = RuntimeGenerationGuard::enter(self.generation);
    {
      let _task = self.metrics.blocking_started(true);
      let _ = catch_unwind_contained(job);
    }
    drop(blocking);
    true
  }

  #[cfg(napi_runtime_os_threads)]
  fn service_queued_blocking_work(&self) {
    while self.run_one_blocking() {}
  }

  #[cfg(napi_runtime_os_threads)]
  pub(super) fn has_serviceable_blocking_work(&self) -> bool {
    let state = self
      .blocking_admission
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    !state.closed && state.owner.is_none() && !state.queue.is_empty()
  }

  #[cfg(napi_runtime_os_threads)]
  pub(in crate::async_runtime) fn try_run_owned_blocking(
    &self,
    dependency: &TaskDependency,
  ) -> bool {
    let Some(ambient_owner) = BLOCKING_OWNER
      .with(std::cell::Cell::get)
      .filter(|owner| owner.executor_id == self.id)
    else {
      return false;
    };
    let Some(current) = dependency.select_for_owner(ambient_owner) else {
      return false;
    };
    let job = {
      let mut state = self
        .blocking_admission
        .state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
      #[cfg(all(test, napi_runtime_os_threads))]
      run_current_thread_blocking_claim_test_hook();
      if self.stop.is_stopping()
        || state.closed
        || self.cancelling_failed_dispatch.load(Ordering::Acquire)
        || state.owner != Some(ambient_owner)
      {
        return false;
      }
      if dependency.try_claim(&current) {
        state.queue.remove(current.publication.dependency.job)
      } else {
        None
      }
    };
    let Some(job) = job else {
      return false;
    };
    let _generation = RuntimeGenerationGuard::enter(self.generation);
    let _task = self.metrics.blocking_started(false);
    let _ = catch_unwind_contained(job);
    true
  }

  pub(in crate::async_runtime) fn close_blocking_admission(&self) {
    #[cfg(napi_runtime_os_threads)]
    let queued = {
      let mut state = self
        .blocking_admission
        .state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
      state.closed = true;
      state.queue.closed = true;
      state.queue.take_all()
    };
    #[cfg(not(napi_runtime_os_threads))]
    {
      let mut state = self
        .blocking_admission
        .state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
      state.closed = true;
    }
    #[cfg(napi_runtime_os_threads)]
    for job in queued {
      let _ = catch_unwind_contained(|| drop(job));
    }
  }
}
