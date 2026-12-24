use super::*;

/// Registry of parked (or committed-to-parking) cooperative drivers, used by
/// queue-wakes to wake exactly one of them.
#[cfg(napi_runtime_os_threads)]
#[derive(Default)]
pub(in crate::async_runtime) struct ParkedDrivers {
  pub(in crate::async_runtime) parked: Mutex<Vec<ParkedDriver>>,
  // Mirror of `parked.len()`, maintained under the mutex and read lock-free
  // by `wake_one`'s no-waiter fast path.
  pub(in crate::async_runtime) count: AtomicUsize,
}

#[cfg(napi_runtime_os_threads)]
pub(in crate::async_runtime) struct ParkedDriver {
  parker: Arc<DriverParker>,
  can_run_blocking: bool,
  dependency: Option<Arc<TaskDependency>>,
}

#[cfg(napi_runtime_os_threads)]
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
    let mut parked = self
      .parked
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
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
      let mut parked = self
        .parked
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
      let removed = parked
        .iter()
        .position(|candidate| Arc::ptr_eq(&candidate.parker, parker))
        .map(|index| parked.swap_remove(index));
      self.count.store(parked.len(), Ordering::SeqCst);
      removed
    };
    drop(removed);
  }

  /// Wake one parked driver -- most recently parked first, its stack and
  /// caches are the warmest -- returning whether anyone was woken.
  ///
  /// LOST-WAKEUP ARGUMENT. A scheduler pushes
  /// work under a work-queue mutex Q, THEN calls `wake_one`; a parking driver
  /// registers itself (the `count` store above, under the registry mutex),
  /// THEN re-checks the work queues under Q, and only then parks. Order the
  /// two Q critical sections:
  ///   * If the driver's re-check locks Q after the scheduler's push unlocked
  ///     it, the re-check observes the work and the driver does not park --
  ///     skipping the wake (fast path below) is safe.
  ///   * Otherwise the driver's re-check unlocked Q before the scheduler's
  ///     push locked it. The driver's `count` store is sequenced before its
  ///     re-check, the re-check's unlock of Q synchronizes-with the push's
  ///     lock of Q, and the push is sequenced before the fast-path load
  ///     below; the load therefore happens-after the `count` store and must
  ///     observe `count >= 1`: the slow path pops a registered parker and
  ///     wakes it.
  ///
  /// A wake delivered to a driver that raced out of its park (or aborted it)
  /// is stored as that driver's permit; the driver re-checks every work
  /// source before it can sleep on the next park, so the wake still lands.
  pub(in crate::async_runtime) fn wake_one(&self) -> bool {
    if self.count.load(Ordering::SeqCst) == 0 {
      // No-waiter fast path: nobody is parked or committed to parking (any
      // in-flight parker that missed this check re-checks the queues after
      // registering, per the argument above).
      return false;
    }
    let driver = {
      let mut parked = self
        .parked
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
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
      let mut parked = self
        .parked
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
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
        let parked = self
          .parked
          .lock()
          .unwrap_or_else(std::sync::PoisonError::into_inner);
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
        let mut parked = self
          .parked
          .lock()
          .unwrap_or_else(std::sync::PoisonError::into_inner);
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
      let mut parked = self
        .parked
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
      let drivers = parked.drain(..).collect::<Vec<_>>();
      self.count.store(0, Ordering::SeqCst);
      drivers
    };
    for driver in drivers {
      driver.parker.unpark();
    }
  }
}
