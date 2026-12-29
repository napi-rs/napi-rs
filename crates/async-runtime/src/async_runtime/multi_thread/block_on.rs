use super::*;

enum OwnedBlockingOutcome {
  Ineligible,
  OwnerBusy(BlockingOwnerToken),
  ReservationReleased {
    owner: BlockingOwnerToken,
    ran: bool,
  },
}

impl MultiThreadExecutor {
  fn wake_one_owner_dependency(&self, owner: BlockingOwnerToken) -> bool {
    let _publication = self.deadlock_state.owner_handoff_publication_guard();
    self.parked_drivers.wake_one_owner_dependency(owner)
  }

  pub(in crate::async_runtime) fn release_owner_lane_and_wake(
    &self,
    reservation: OwnerLaneReservation<'_>,
  ) -> bool {
    let owner = reservation.owner;
    // Keep release and its targeted handoff in one detector-visible critical
    // section. Unwind drops the mutex after the lane is already available, so
    // a later verdict rechecks that availability even if selection panicked.
    let _publication = self.deadlock_state.owner_handoff_publication_guard();
    drop(reservation);
    self.parked_drivers.wake_one_owner_dependency(owner)
  }

  pub(in crate::async_runtime) fn block_on(
    self: &Arc<Self>,
    future: Pin<&mut dyn Future<Output = ()>>,
  ) -> BlockOnOutcome {
    if ON_POOL_WORKER.with(std::cell::Cell::get) == Some(self.id) {
      // Re-entrant call from a pool worker OF THIS EXECUTOR: parking here would
      // freeze a worker that the awaited future may itself need to make
      // progress, so drive the queue cooperatively. A worker of a DIFFERENT
      // executor takes the parking path below; see `ON_POOL_WORKER`.
      self.cooperative_block_on(future)
    } else {
      // Non-pool (e.g. napi caller) thread, or a pool worker of another
      // executor: park without driving queues. The runtime owns this park so
      // generation shutdown can wake and cancel it.
      self.parking_block_on(future)
    }
  }

  fn parking_block_on(
    self: &Arc<Self>,
    mut future: Pin<&mut dyn Future<Output = ()>>,
  ) -> BlockOnOutcome {
    let parker = Arc::new(DriverParker::default());
    let _stop_registration = self.stop.register(&parker);
    let waker = Waker::from(Arc::clone(&parker));
    let mut cx = Context::from_waker(&waker);
    loop {
      if self.stop.is_stopping() {
        return BlockOnOutcome::Stopped;
      }
      on_thread_handoff();
      if future.as_mut().poll(&mut cx).is_ready() {
        return BlockOnOutcome::Completed;
      }
      if self.stop.is_stopping() {
        return BlockOnOutcome::Stopped;
      }
      parker.park();
    }
  }

  /// Exact-dependency fallback for a re-entrant `block_on` that would otherwise
  /// park while the blocking cap is saturated. The dependency carries its
  /// exact owner frame through JoinHandle lineage. Reserving that frame
  /// transfers its counted lane to this otherwise-idle cooperative driver.
  ///
  /// Owner lending is lexical: the cooperative driver must carry the exact
  /// blocking frame whose counted lane it reuses. Rayon does not propagate
  /// thread-local ancestry to stolen jobs, and registry cardinality cannot
  /// prove that an untagged worker belongs to the sole active owner.
  fn run_owned_blocking_over_cap(
    self: &Arc<Self>,
    dependency: &TaskDependency,
  ) -> OwnedBlockingOutcome {
    #[cfg(test)]
    self.owner_lending_attempts.fetch_add(1, Ordering::Relaxed);

    let Some(ambient_owner) = BLOCKING_OWNER
      .with(std::cell::Cell::get)
      .filter(|owner| owner.executor_id == self.id)
    else {
      return OwnedBlockingOutcome::Ineligible;
    };
    let Some(current) = dependency.select_for_owner(ambient_owner) else {
      return OwnedBlockingOutcome::Ineligible;
    };
    let admission = self.begin_deadlock_admission();
    let owner = current
      .publication
      .dependency
      .owner
      .expect("selected dependency must carry its owner");
    let Some(reservation) = OwnerLaneReservation::try_acquire(&self.active_blocking_owners, owner)
    else {
      return OwnedBlockingOutcome::OwnerBusy(owner);
    };
    #[cfg(test)]
    run_before_owned_blocking_queue_claim_test_hook();
    let job = {
      let mut queue = self.blocking_queue.lock_unpoisoned();
      // Shutdown publishes stop before waiting on this queue mutex. Recheck both
      // admission states before consuming the dependency so a shutdown that
      // reached this claim first leaves the job queued for cancellation.
      if queue.closed || self.stop.is_stopping() {
        None
      // Claim while holding the queue lock. A concurrent clear/switch that
      // wins first makes this fail; once the claim succeeds, no stale snapshot
      // can authorize removal of the old job.
      } else if dependency.try_claim(&current) {
        queue.remove(current.publication.dependency.job)
      } else {
        None
      }
    };
    let ran = if let Some(job) = job {
      #[cfg(test)]
      run_multi_thread_work_claimed_test_hook();
      let _generation = RuntimeGenerationGuard::enter(self.generation);
      {
        let _task = self.metrics.blocking_started(false);
        #[cfg(test)]
        run_multi_thread_work_started_test_hook();
        // The exact job is no longer visible in the indexed FIFO. Publish its
        // start before allowing a deadline verdict to close the admission gate.
        drop(admission);
        let nested_owner = self.fresh_owner_token();
        let _active_owner =
          ActiveBlockingOwnerGuard::enter(&self.active_blocking_owners, nested_owner);
        let _owner = BlockingOwnerGuard::enter(Some(nested_owner));
        let _ = catch_unwind_contained(job);
      }
      true
    } else {
      drop(admission);
      false
    };
    // Every reservation release can make another exact dependency serviceable,
    // including failed-claim and already-removed-job exits.
    self.release_owner_lane_and_wake(reservation);
    OwnedBlockingOutcome::ReservationReleased { owner, ran }
  }

  pub(in crate::async_runtime) fn try_owned_blocking_over_cap(
    self: &Arc<Self>,
    dependency: &TaskDependency,
  ) -> bool {
    matches!(
      self.run_owned_blocking_over_cap(dependency),
      OwnedBlockingOutcome::ReservationReleased { ran: true, .. }
    )
  }

  pub(in crate::async_runtime) fn service_owner_handoff(
    self: &Arc<Self>,
    parker: &DriverParker,
    dependency: &TaskDependency,
    can_run_blocking: bool,
  ) -> Option<bool> {
    let handoff_owner = parker.take_owner_handoff()?;
    if !can_run_blocking {
      self.wake_one_owner_dependency(handoff_owner);
      return Some(false);
    }
    match self.run_owned_blocking_over_cap(dependency) {
      OwnedBlockingOutcome::Ineligible => {
        self.wake_one_owner_dependency(handoff_owner);
        Some(false)
      }
      OwnedBlockingOutcome::OwnerBusy(owner) => {
        if owner != handoff_owner {
          self.wake_one_owner_dependency(handoff_owner);
        }
        Some(false)
      }
      OwnedBlockingOutcome::ReservationReleased { owner, ran } => {
        if owner != handoff_owner {
          self.wake_one_owner_dependency(handoff_owner);
        }
        Some(ran)
      }
    }
  }

  pub(in crate::async_runtime) fn forward_owner_handoff(&self, parker: &DriverParker) {
    if let Some(owner) = parker.take_owner_handoff() {
      self.wake_one_owner_dependency(owner);
    }
  }

  fn owner_dependency_lane_available(&self, dependency: &TaskDependency) -> bool {
    let Some(ambient_owner) = BLOCKING_OWNER
      .with(std::cell::Cell::get)
      .filter(|owner| owner.executor_id == self.id)
    else {
      return false;
    };
    self.active_blocking_owners.is_available(ambient_owner)
      && dependency.has_live_owner_dependency(ambient_owner, OwnerDependencyMode::Available)
  }

  fn has_exact_owner_work_for_role(
    &self,
    parker: &DriverParker,
    dependency: &TaskDependency,
    can_run_blocking: bool,
  ) -> bool {
    parker.has_owner_handoff()
      || (can_run_blocking && self.owner_dependency_lane_available(dependency))
  }

  /// Cooperative `block_on` for a re-entrant call from a pool worker. Instead
  /// of parking the worker (which would freeze one of the pool's fixed OS
  /// threads), it drives the awaited future while servicing queued work. When
  /// nothing is immediately runnable it parks on its own [`DriverParker`],
  /// which is woken directly by the awaited future's waker and through the
  /// `parked_drivers` registry by `schedule`/`schedule_blocking`, so a later
  /// wake reaches this worker even when every worker is parked and
  /// `ensure_drainer` has no free thread to spawn a replacement.
  fn cooperative_block_on(
    self: &Arc<Self>,
    mut future: Pin<&mut dyn Future<Output = ()>>,
  ) -> BlockOnOutcome {
    // One parker per `block_on` frame. Nested re-entrant frames each own one:
    // only the innermost frame runs or parks at any moment, and an outer
    // frame's future-wake is stored as its parker's permit, consumed when
    // control returns to that frame's loop.
    let parker = Arc::new(DriverParker::default());
    let _stop_registration = self.stop.register(&parker);
    let dependency = BlockOnDependencyGuard::enter(self.generation);
    let driver_role = IN_SCHEDULER_DRIVER.with(std::cell::Cell::get);
    let can_run_blocking =
      driver_role.is_none_or(|role| role.executor_id != self.id || role.can_run_blocking);
    let _exit = CooperativeDriverExitGuard {
      executor: self,
      parker: &parker,
      can_run_blocking,
    };
    // The awaited future's waker is THIS driver's own parker, so a future-wake
    // is never lost and wakes no other driver; see the module docs of `parker`.
    let waker = std::task::Waker::from(Arc::clone(&parker));
    let mut cx = Context::from_waker(&waker);
    let mut runnable_streak = 0usize;
    // Work units run since the last yield point; they mirror `drain`'s
    // RUNNABLE_BUDGET cap. Without it, a hot slot chain (each runnable
    // schedules a successor into this worker's slot, which is popped BEFORE the
    // FIFO) would keep this loop busy forever and this thread would never reach
    // the shared FIFO -- a deadlock on a 1-worker pool when the awaited future
    // depends on a FIFO task.
    let mut work_streak = 0usize;
    let mut force_fifo = false;
    loop {
      if self.stop.is_stopping() {
        return BlockOnOutcome::Stopped;
      }
      dependency.clear();
      on_thread_handoff();
      if future.as_mut().poll(&mut cx).is_ready() {
        return BlockOnOutcome::Completed;
      }
      if self.stop.is_stopping() {
        return BlockOnOutcome::Stopped;
      }
      if self
        .service_owner_handoff(&parker, &dependency.dependency, can_run_blocking)
        .is_some_and(|ran| ran)
      {
        continue;
      }
      if force_fifo {
        force_fifo = false;
        if self.run_one_fifo_runnable() {
          runnable_streak += 1;
          work_streak += 1;
          continue;
        }
      }
      let ran_work = if can_run_blocking {
        self.run_one_fair_with_exact(&mut runnable_streak, Some(&dependency.dependency))
      } else if self.run_one_runnable() {
        runnable_streak += 1;
        true
      } else {
        false
      };
      if ran_work {
        work_streak += 1;
        if work_streak >= Self::RUNNABLE_BUDGET {
          // Budget yield: move a hot slot occupant to the shared FIFO (with a
          // wake), so other workers can steal the chain, and take the FIFO
          // front (the oldest work) next. The awaited future is polled every
          // iteration regardless, so it is never starved.
          self.flush_lifo_slot();
          work_streak = 0;
          force_fifo = true;
        }
        continue;
      }
      runnable_streak = 0;
      work_streak = 0;
      // MANDATORY pre-park flush (see the stranding invariant at `LIFO_SLOT`).
      // Defensive on every currently reachable path: the claim above popped the
      // slot and no user code ran since. It stays unconditional because parking
      // with a stranded slot runnable would silently lose that task.
      self.flush_lifo_slot();
      // Park protocol: register FIRST, then re-check, then park -- the
      // waiter-side mirror of the push-then-wake schedule side. See the
      // lost-wakeup argument at [`ParkedDrivers::wake_one`].
      self.parked_drivers.register_with_role(
        &parker,
        can_run_blocking,
        Some(Arc::clone(&dependency.dependency)),
      );
      if self.has_queued_work_for_role(can_run_blocking)
        || (can_run_blocking && self.owner_dependency_lane_available(&dependency.dependency))
      {
        self.parked_drivers.deregister(&parker);
        continue;
      }
      if self.stop.is_stopping() {
        return BlockOnOutcome::Stopped;
      }
      // TIMER-BOUNDED PARK: a pending heap timer is a guaranteed wake source
      // (the wall clock), so this park is a timer wait, not a deadlock
      // candidate. It uses plain `park_timeout` and fires whatever came due on
      // the way out, so it does not depend on the order of wakes from the
      // timekeeper thread. An armed park deadline is deliberately NOT
      // evaluated: the fire schedules the woken task (fingerprint progress),
      // and the next timerless park arms a fresh full window, so a real
      // deadlock is detected later, never missed. A timer registered between
      // this deadline read and the park is still served: `note_earlier_timer`
      // unparks the timekeeper and wakes a registered driver.
      if let Some(next) = self.next_timer_deadline() {
        let now = Instant::now();
        if next > now {
          parker.park_timeout(next - now);
        }
        self.parked_drivers.deregister(&parker);
        self.fire_due_timers();
        continue;
      }
      match self.park_deadline {
        None => parker.park(),
        Some(deadline) => {
          // Progress-based deadline: a candidate deadlock only when a FULL
          // window passes with zero executor progress.
          let deadlock_publications = self.deadlock_state.publications();
          match park_with_deadline(&parker, deadline, &self.metrics) {
            DeadlineParkOutcome::Woken => {}
            DeadlineParkOutcome::Expired(armed) => {
              #[cfg(test)]
              run_deadline_expiry_test_hook();
              // EXPIRY DECISION. While this parker was registered, a racing
              // `wake_one` may have popped it, stored its permit and counted
              // the wake as DELIVERED, so the scheduler spawned no drainer.
              // Panicking now would swallow a healthy wake and kill a live
              // build. Deregister FIRST, so that no FURTHER wake can be counted
              // against this parker, then re-check every way a wake could have
              // landed around the expiry:
              //
              // * permit: a `wake_one` or direct future-wake that landed while
              //   still registered MUST be acted on;
              // * queued work: the work behind such a wake was pushed BEFORE
              //   `wake_one` popped us, and that pop precedes our `deregister`
              //   on the registry mutex, so this sees it even if the `unpark`
              //   is still in flight;
              // * fingerprint: the read inside `park_with_deadline` is stale by
              //   now. Both ENQUEUE counters (`runnable_schedules`,
              //   `blocking_tasks_scheduled`) are bumped before the push, so a
              //   submission of EITHER kind that lands after the queue re-check
              //   is still caught here;
              // * pending timers, LAST: arming a timer bumps NO progress
              //   counter by design, so a registration that raced this park (it
              //   read an empty heap) is invisible to every other re-check, yet
              //   its wake is guaranteed by the wall clock.
              //
              // Any hit means the park was healthy: continue the loop, which
              // picks up the work and arms a fresh FULL window (or a
              // timer-bounded park) next time. The residue is a BARE direct
              // future-wake or a timer registration in the few instructions
              // after the last re-check. No timing-based detector can close it,
              // one reason the deadline is opt-in.
              self.parked_drivers.deregister(&parker);
              if parker.consume_permit() || self.has_queued_work_for_role(can_run_blocking) {
                continue;
              }
              // Test-only seam between the permit/queued-work re-checks and
              // the fingerprint verdict.
              #[cfg(test)]
              run_deadline_verdict_test_hook();
              if self.metrics.progress_fingerprint() != armed {
                continue;
              }
              // Pending timers LAST, as explained above. A timer registered
              // after this line is still served: `note_earlier_timer` unparks
              // the timekeeper thread, whatever happens to this driver.
              if self.next_timer_deadline().is_some() {
                continue;
              }
              // Test-only seam for a cross-thread scheduler admission between
              // the re-checks above and the synchronized verdict.
              #[cfg(test)]
              run_deadline_final_verdict_test_hook();
              let Some(verdict) = self.try_begin_deadlock_verdict() else {
                continue;
              };
              #[cfg(test)]
              run_deadline_gated_verdict_test_hook();
              // Lock order is verdict gate -> stop publication -> exact-owner
              // publication. The controller takes lifecycle -> stop
              // publication and never acquires the verdict gate or exact-owner
              // publication while retaining either lock.
              let stop_publication = self.stop.publication_guard();
              #[cfg(test)]
              run_deadline_synchronized_stop_test_hook();
              if stop_publication.is_stopping() {
                return BlockOnOutcome::Stopped;
              }
              let owner_handoff_publication = self
                .deadlock_state
                .owner_handoff_publication_guard()
                .expect("a deadline verdict requires exact-owner publication");
              #[cfg(test)]
              run_deadline_exact_owner_verdict_test_hook(&parker);
              // The closed gate excludes later publications. An admission that
              // began earlier is either still counted (then gate acquisition
              // failed above) or completed before this recheck and advanced the
              // publication epoch. The stop-publication guard keeps the
              // lifecycle in Running if this verdict linearized first. The
              // exact-owner guard orders reservation release and targeted
              // handoff against the final predicates below.
              if self.has_exact_owner_work_for_role(
                &parker,
                &dependency.dependency,
                can_run_blocking,
              ) || parker.consume_permit()
                || self.has_queued_work_for_role(can_run_blocking)
                || self.deadlock_state.publications() != deadlock_publications
                || self.metrics.progress_fingerprint() != armed
                || self.next_timer_deadline().is_some()
              {
                continue;
              }
              let diagnostic = BlockOnDeadlock::multi_thread_cooperative(deadline);
              // Panic hooks run before unwind. Release every synchronization
              // guard first so a hook that submits work, releases an owner
              // lane, or starts shutdown cannot wait for the panic that invokes
              // it to unwind.
              drop(owner_handoff_publication);
              drop(stop_publication);
              drop(verdict);
              std::panic::panic_any(diagnostic);
            }
          }
        }
      }
      // `wake_one` removes the parkers it pops; a direct future-wake does
      // not. Deregister-if-present covers both.
      self.parked_drivers.deregister(&parker);
    }
  }

  /// Is there work a cooperative driver could pick up right now? Used by the
  /// pre-park re-check and the exit compensation in `cooperative_block_on`;
  /// mirrors `finish_draining`'s re-check (a queued runnable, or a queued
  /// blocking job within the cap). The exact over-cap dependency is handled
  /// separately before registration.
  pub(super) fn has_queued_work_for_role(&self, can_run_blocking: bool) -> bool {
    if self.has_queued_runnable() {
      return true;
    }
    can_run_blocking && self.has_admissible_blocking_work()
  }
}

/// Cooperative-driver exit backstop. A user-future panic can unwind from any
/// poll, including after this driver absorbed a queue wake, received an exact
/// owner handoff, or filled its thread-local LIFO slot. Retire each obligation
/// independently so one cleanup failure cannot suppress the others or
/// double-panic the process.
struct CooperativeDriverExitGuard<'a> {
  executor: &'a Arc<MultiThreadExecutor>,
  parker: &'a Arc<DriverParker>,
  can_run_blocking: bool,
}

impl Drop for CooperativeDriverExitGuard<'_> {
  fn drop(&mut self) {
    let _ = catch_unwind_contained(|| self.executor.parked_drivers.deregister(self.parker));
    let _ = catch_unwind_contained(|| self.executor.forward_owner_handoff(self.parker));
    let _ = catch_unwind_contained(|| self.executor.flush_lifo_slot());
    let _ = catch_unwind_contained(|| {
      self
        .executor
        .compensate_queued_work_wake(self.can_run_blocking);
    });
  }
}
