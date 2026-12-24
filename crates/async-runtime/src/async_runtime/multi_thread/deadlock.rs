use super::*;

#[cfg(napi_runtime_os_threads)]
pub(in crate::async_runtime) struct MultiThreadDeadlockState {
  enabled: bool,
  verdict_closed: AtomicBool,
  pub(in crate::async_runtime) admissions: AtomicUsize,
  publications: AtomicU64,
  owner_handoff_publication: Mutex<()>,
}

#[cfg(napi_runtime_os_threads)]
impl MultiThreadDeadlockState {
  pub(super) fn new(enabled: bool) -> Self {
    Self {
      enabled,
      verdict_closed: AtomicBool::new(false),
      admissions: AtomicUsize::new(0),
      publications: AtomicU64::new(0),
      owner_handoff_publication: Mutex::new(()),
    }
  }

  pub(in crate::async_runtime) fn begin_admission(
    self: &Arc<Self>,
  ) -> Option<MultiThreadDeadlockAdmissionGuard> {
    if !self.enabled {
      return None;
    }
    loop {
      while self.verdict_closed.load(Ordering::SeqCst) {
        #[cfg(test)]
        run_deadlock_closed_gate_admission_test_hook();
        std::hint::spin_loop();
      }
      self.admissions.fetch_add(1, Ordering::SeqCst);
      if !self.verdict_closed.load(Ordering::SeqCst) {
        return Some(MultiThreadDeadlockAdmissionGuard {
          state: Arc::clone(self),
          published: false,
        });
      }
      self.admissions.fetch_sub(1, Ordering::SeqCst);
    }
  }

  pub(super) fn try_begin_verdict(self: &Arc<Self>) -> Option<MultiThreadDeadlockVerdictGuard> {
    debug_assert!(
      self.enabled,
      "a deadline verdict requires an enabled admission state"
    );
    if self
      .verdict_closed
      .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
      .is_err()
    {
      return None;
    }
    if self.admissions.load(Ordering::SeqCst) != 0 {
      self.verdict_closed.store(false, Ordering::SeqCst);
      return None;
    }
    Some(MultiThreadDeadlockVerdictGuard(Arc::clone(self)))
  }

  pub(in crate::async_runtime) fn publications(&self) -> u64 {
    self.publications.load(Ordering::SeqCst)
  }

  pub(super) fn owner_handoff_publication_guard(&self) -> Option<MutexGuard<'_, ()>> {
    self.enabled.then(|| {
      self
        .owner_handoff_publication
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
    })
  }
}

#[cfg(napi_runtime_os_threads)]
pub(in crate::async_runtime) struct MultiThreadDeadlockAdmissionGuard {
  state: Arc<MultiThreadDeadlockState>,
  published: bool,
}

#[cfg(napi_runtime_os_threads)]
impl MultiThreadDeadlockAdmissionGuard {
  pub(in crate::async_runtime) fn mark_published(&mut self) {
    self.published = true;
  }
}

#[cfg(napi_runtime_os_threads)]
impl Drop for MultiThreadDeadlockAdmissionGuard {
  fn drop(&mut self) {
    if self.published {
      self.state.publications.fetch_add(1, Ordering::SeqCst);
    }
    // Publication and every scheduler-state write above must precede the final
    // admission decrement observed by a closed verdict gate.
    self.state.admissions.fetch_sub(1, Ordering::SeqCst);
  }
}

#[cfg(napi_runtime_os_threads)]
pub(in crate::async_runtime) struct MultiThreadDeadlockVerdictGuard(Arc<MultiThreadDeadlockState>);

#[cfg(napi_runtime_os_threads)]
impl Drop for MultiThreadDeadlockVerdictGuard {
  fn drop(&mut self) {
    self.0.verdict_closed.store(false, Ordering::SeqCst);
  }
}
