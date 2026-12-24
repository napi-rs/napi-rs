use super::*;

/// Coalescing wake signal used only to make an already-pending [`Sleep`]
/// re-select host drivers after a new registration. The task's arbitrary
/// waker is never cloned, invoked, or dropped while this mutex is held.
#[derive(Default)]
pub(in crate::async_runtime) struct HostTimerRepoll {
  state: Mutex<HostTimerRepollState>,
}

#[derive(Default)]
struct HostTimerRepollState {
  closed: bool,
  notified: bool,
  waker: Option<Waker>,
}

impl HostTimerRepoll {
  pub(super) fn register(&self, waker: Waker) {
    let (replaced, wake) = {
      let mut state = self
        .state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
      if state.closed {
        (Some(waker), None)
      } else if state.notified {
        state.notified = false;
        (state.waker.take(), Some(waker))
      } else {
        (state.waker.replace(waker), None)
      }
    };
    let _ = catch_unwind_contained(|| drop(replaced));
    if let Some(waker) = wake {
      wake_waker_contained(waker);
    }
  }

  pub(super) fn wake(&self) {
    let waker = {
      let mut state = self
        .state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
      if state.closed {
        return;
      }
      if let Some(waker) = state.waker.take() {
        Some(waker)
      } else {
        state.notified = true;
        None
      }
    };
    if let Some(waker) = waker {
      wake_waker_contained(waker);
    }
  }

  pub(super) fn close(&self) {
    let waker = {
      let mut state = self
        .state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
      state.closed = true;
      state.notified = false;
      state.waker.take()
    };
    let _ = catch_unwind_contained(|| drop(waker));
  }

  pub(super) fn is_closed(&self) -> bool {
    self
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner)
      .closed
  }
}

/// Pending HOST-driver timers armed on one CurrentThread executor, keyed by
/// timer id with the armed deadline as the value. Maintained by the [`Sleep`]
/// futures themselves (insert at FIRST POLL, exactly when `driver.register`
/// arms the host timer -- an unpolled Sleep holds no wake-token; remove on
/// completion/drop via [`HostTimerPendingGuard`]) and read by the CT deadlock
/// detection -- see the interaction notes at the top of this section.
#[derive(Default)]
pub(in crate::async_runtime) struct HostTimerRegistry {
  state: Mutex<HostTimerRegistryState>,
}

#[derive(Default)]
struct HostTimerRegistryState {
  closed: bool,
  timers: FxHashMap<TimerId, HostTimerEntry>,
}

struct HostTimerEntry {
  deadline: Instant,
  waker: Waker,
  fired: Arc<AtomicBool>,
  drivers: Weak<TimerDriverRegistry>,
  repoll: Arc<HostTimerRepoll>,
}

impl HostTimerRegistry {
  pub(in crate::async_runtime) fn register(
    &self,
    id: TimerId,
    deadline: Instant,
    waker: Waker,
    fired: &Arc<AtomicBool>,
    drivers: &Arc<TimerDriverRegistry>,
    repoll: &Arc<HostTimerRepoll>,
  ) -> bool {
    let replaced = {
      let mut state = self
        .state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
      if state.closed || fired.load(Ordering::SeqCst) {
        fired.store(true, Ordering::SeqCst);
        Err(waker)
      } else {
        Ok(state.timers.insert(
          id,
          HostTimerEntry {
            deadline,
            waker,
            fired: Arc::clone(fired),
            drivers: Arc::downgrade(drivers),
            repoll: Arc::clone(repoll),
          },
        ))
      }
    };
    match replaced {
      Ok(Some(entry)) => {
        let _ = catch_unwind_contained(|| drop(entry));
        true
      }
      Ok(None) => true,
      Err(waker) => {
        let _ = catch_unwind_contained(|| drop(waker));
        false
      }
    }
  }

  pub(in crate::async_runtime) fn remove(&self, id: TimerId) {
    let removed = self
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner)
      .timers
      .remove(&id);
    if let Some(entry) = removed {
      let _ = catch_unwind_contained(|| drop(entry));
    }
  }

  pub(in crate::async_runtime) fn shutdown(&self) {
    let timers = {
      let mut state = self
        .state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
      state.closed = true;
      state
        .timers
        .drain()
        .map(|(id, entry)| {
          entry.fired.store(true, Ordering::SeqCst);
          (id, entry)
        })
        .collect::<Vec<_>>()
    };
    for (id, entry) in timers {
      entry.repoll.close();
      if let Some(drivers) = entry.drivers.upgrade() {
        drivers.remove_pending(id);
      }
      wake_waker_contained(entry.waker);
    }
  }

  /// Any host timer armed at all? Consulted by the threadless CERTAIN check
  /// only to pick the diagnostic variant: on a threadless build the park is
  /// provably dead either way (the host relay shares the parked thread), but
  /// a pending timer means the timer-backed message applies.
  pub(in crate::async_runtime) fn has_pending(&self) -> bool {
    !self
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner)
      .timers
      .is_empty()
  }

  /// Any host timer whose deadline (plus `grace` for host firing lag) is
  /// still in the future? Used by the CT deadline VERDICT: waiting out such a
  /// timer with zero progress is legitimate. A timer past due by more than
  /// `grace` that never fired is not -- that is the frozen-JS-event-loop
  /// signature the deadline detection exists to catch, so it must not keep
  /// suppressing the panic. Callers pass the armed park deadline as `grace`
  /// (the detector's own granularity: firing lag within one window is
  /// indistinguishable from an expiry racing the fire).
  pub(in crate::async_runtime) fn has_live_wait(&self, grace: Duration) -> bool {
    let now = Instant::now();
    self
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner)
      .timers
      .values()
      .any(|entry| {
        entry
          .deadline
          .checked_add(grace)
          .is_none_or(|deadline| deadline > now)
      })
  }
}

/// Removes this sleep's entry from its executor's [`HostTimerRegistry`] on
/// drop, so completion AND cancellation (Sleep dropped by a `select!` losing
/// arm) both retire the wake-token exactly once.
pub(super) struct HostTimerPendingGuard {
  pub(super) registry: Arc<HostTimerRegistry>,
  pub(super) drivers: Arc<TimerDriverRegistry>,
  pub(super) repoll: Arc<HostTimerRepoll>,
  pub(super) id: TimerId,
}

impl Drop for HostTimerPendingGuard {
  fn drop(&mut self) {
    self.repoll.close();
    self.registry.remove(self.id);
    self.drivers.remove_pending(self.id);
  }
}
