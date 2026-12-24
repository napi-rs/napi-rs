use super::*;

/// Registry of parked (or committed-to-parking) cooperative drivers, used by
/// queue-wakes to wake exactly one of them.
#[derive(Default)]
pub(in crate::async_runtime) struct ParkedDrivers {
  pub(in crate::async_runtime) parked: Mutex<Vec<ParkedDriver>>,
  // Mirror of `parked.len()`, maintained under the mutex and read lock-free
  // by `wake_one`'s no-waiter fast path.
  pub(in crate::async_runtime) count: AtomicUsize,
}

pub(in crate::async_runtime) struct ParkedDriver {
  parker: Arc<DriverParker>,
  can_run_blocking: bool,
  dependency: Option<Arc<TaskDependency>>,
}

impl ParkedDrivers {
  /// Register `parker` as parked-or-parking. MUST precede the caller's final
  /// work re-check -- see the lost-wakeup argument at [`Self::wake_one`].
  #[cfg(test)]
  pub(in crate::async_runtime) fn register(&self, parker: &Arc<DriverParker>) {
    self.register_with_role(parker, true, None);
  }

  pub(in crate::async_runtime) fn register_with_role(
    &self,
    parker: &Arc<DriverParker>,
    can_run_blocking: bool,
    dependency: Option<Arc<TaskDependency>>,
  ) {
    let mut parked = self.parked.lock_unpoisoned();
    parked.push(ParkedDriver {
      parker: Arc::clone(parker),
      can_run_blocking,
      dependency,
    });
    self.count.store(parked.len(), Ordering::SeqCst);
  }

  /// Remove `parker` if still registered. `wake_one` removes the parkers it
  /// pops, while a direct future-wake does not, so drivers call this after
  /// every park (and after a re-check aborts one).
  pub(in crate::async_runtime) fn deregister(&self, parker: &Arc<DriverParker>) {
    let removed = {
      let mut parked = self.parked.lock_unpoisoned();
      let removed = parked
        .iter()
        .position(|candidate| Arc::ptr_eq(&candidate.parker, parker))
        .map(|index| parked.swap_remove(index));
      self.count.store(parked.len(), Ordering::SeqCst);
      removed
    };
    drop(removed);
  }

  /// Wake one parked driver, the most recently parked first (its stack and
  /// caches are the warmest), and return whether anyone was woken.
  ///
  /// LOST-WAKEUP ARGUMENT. The scheduler pushes work, THEN loads `count` here.
  /// A parking driver registers (the `count` store), THEN re-checks the queues,
  /// and only then parks. One of the two always sees the other:
  ///
  /// * Runnables (lock-free injector): a SeqCst fence sits between the two
  ///   steps on each side, after the push in `push_to_queue_and_wake` and
  ///   before the emptiness check in `has_queued_runnable`. If the driver's
  ///   fence is ordered first, this load sees the registration, and the slow
  ///   path pops a registered parker and wakes it. If the scheduler's fence is
  ///   ordered first, the re-check sees the work and the driver does not park,
  ///   so the fast path may skip the wake.
  /// * Blocking jobs ([`Self::wake_one_blocking`]): the push and the re-check
  ///   both lock the blocking queue. A re-check that locks it after the push
  ///   sees the job. A re-check that unlocked it before the push also orders
  ///   the driver's `count` store before the push, so this load sees the
  ///   registration. The exception is a full blocking cap: the re-check then
  ///   returns without the lock, and a woken driver could not take the job
  ///   anyway. The thread that frees the slot covers that case: every caller of
  ///   `run_one_blocking` checks the queue again before it parks or exits. It
  ///   finds a job pushed before that check; a later push sees the
  ///   registration.
  ///
  /// A driver that is woken after it left (or aborted) its park keeps the wake
  /// as its permit, and it re-checks every work source before it can sleep
  /// again, so the wake still lands.
  pub(in crate::async_runtime) fn wake_one(&self) -> bool {
    if self.count.load(Ordering::SeqCst) == 0 {
      // No-waiter fast path: nobody is parked or committed to parking (any
      // in-flight parker that missed this check re-checks the queues after
      // registering, per the argument above).
      return false;
    }
    let driver = {
      let mut parked = self.parked.lock_unpoisoned();
      let driver = parked.pop();
      self.count.store(parked.len(), Ordering::SeqCst);
      driver
    };
    match driver {
      Some(driver) => {
        driver.parker.unpark();
        true
      }
      None => false,
    }
  }

  /// Wake the most recently parked cooperative driver that is eligible to
  /// consume blocking work.
  pub(super) fn wake_one_blocking(&self) -> bool {
    if self.count.load(Ordering::SeqCst) == 0 {
      return false;
    }
    let driver = {
      let mut parked = self.parked.lock_unpoisoned();
      let driver = parked
        .iter()
        .rposition(|driver| driver.can_run_blocking)
        .map(|index| parked.swap_remove(index));
      self.count.store(parked.len(), Ordering::SeqCst);
      driver
    };
    match driver {
      Some(driver) => {
        driver.parker.unpark();
        true
      }
      None => false,
    }
  }

  /// Wake one parked driver whose live dependency belongs to `owner`.
  ///
  /// The dependency is published with the parker, so an unrelated newer
  /// driver cannot consume the bounded owner-lane handoff.
  pub(in crate::async_runtime) fn wake_one_owner_dependency(
    &self,
    owner: BlockingOwnerToken,
  ) -> bool {
    loop {
      if self.count.load(Ordering::SeqCst) == 0 {
        return false;
      }
      let candidates = {
        let parked = self.parked.lock_unpoisoned();
        parked
          .iter()
          .rev()
          .filter_map(|driver| {
            if !driver.can_run_blocking {
              return None;
            }
            driver
              .dependency
              .as_ref()
              .map(|dependency| (Arc::clone(&driver.parker), Arc::clone(dependency)))
          })
          .collect::<Vec<_>>()
      };
      let selected = candidates.into_iter().find(|(_, dependency)| {
        dependency.has_live_owner_dependency(owner, OwnerDependencyMode::Exact)
      });
      let Some((selected_parker, selected_dependency)) = selected else {
        return false;
      };
      let driver = {
        let mut parked = self.parked.lock_unpoisoned();
        let driver = parked
          .iter()
          .rposition(|driver| {
            Arc::ptr_eq(&driver.parker, &selected_parker)
              && driver
                .dependency
                .as_ref()
                .is_some_and(|dependency| Arc::ptr_eq(dependency, &selected_dependency))
          })
          .map(|index| parked.swap_remove(index));
        // Publish the exact-owner token before releasing the registry lock. A
        // direct future wake can race this selection, but the driver must
        // deregister under this same lock before it can poll Ready and forward
        // an unconsumed handoff on exit.
        if let Some(driver) = &driver {
          driver.parker.grant_owner_handoff(owner);
        }
        self.count.store(parked.len(), Ordering::SeqCst);
        driver
      };
      if let Some(driver) = driver {
        #[cfg(test)]
        run_owner_handoff_selected_test_hook();
        driver.parker.unpark();
        return true;
      }
    }
  }

  /// Wake every timer-bounded driver so cancellation of the earliest timer
  /// cannot leave pool workers parked until a stale deadline.
  pub(in crate::async_runtime) fn wake_all(&self) {
    if self.count.load(Ordering::SeqCst) == 0 {
      return;
    }
    let drivers = {
      let mut parked = self.parked.lock_unpoisoned();
      let drivers = parked.drain(..).collect::<Vec<_>>();
      self.count.store(0, Ordering::SeqCst);
      drivers
    };
    for driver in drivers {
      driver.parker.unpark();
    }
  }
}
