use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct CurrentThreadTaskDispatchFailure {
  pub(super) dispatch: u64,
  pub(super) epoch: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CurrentThreadHostDispatchResult {
  Accepted,
  Unavailable,
  Failed(CurrentThreadTaskDispatchFailure),
}

/// Host-turn dispatcher for the CurrentThread runnable queue.
///
/// The NAPI binding registers one weak native threadsafe-function driver per
/// importing environment. Its custom Node-API callback owns the fresh host turn
/// and keeps delivery capabilities out of JavaScript. Scheduling through a
/// fresh host turn is required for soundness: arbitrary futures may invoke
/// their waker while holding internal locks, so polling the runnable inline
/// from that wake can self-deadlock.
pub trait CurrentThreadTaskDriver: Send + Sync + 'static {
  /// Queue one host turn that will call [`drive_current_thread_tasks`] with
  /// [`CurrentThreadTaskDelivery::capability`].
  ///
  /// The delivery capability is scoped to this exact host registration and
  /// attempt. The registry maps it back to the executor's one internal
  /// dispatch capability only while this attempt remains current.
  /// `false` means this driver can no longer dispatch and must be swept. After
  /// returning `true`, the driver must eventually call either
  /// [`acknowledge_current_thread_task_delivery`] or
  /// [`fail_current_thread_task_delivery`] with this exact value. A successful
  /// acknowledgement is accepted only after
  /// [`drive_current_thread_tasks`] claimed this exact delivery.
  ///
  /// `dispatch` must return promptly and must not wait on another thread. In
  /// particular it must never block on the thread that will acknowledge or
  /// fail this delivery (for instance by spawning a helper that calls
  /// [`fail_current_thread_task_delivery`] and joining it). The executor
  /// calls `dispatch` from `schedule`, which may be a waker's stack: a waker
  /// can be invoked while its producer holds a mutex (`futures::Shared` wakes
  /// its awaiters under its `wakers` lock). When a delivery failure turns
  /// terminal, the rejected work is cancelled on the stack of the thread that
  /// failed it, and a rejected future's destructor may re-lock the very mutex
  /// the blocked waker still holds. A `dispatch` that waits on that thread
  /// therefore deadlocks with it.
  ///
  /// Failing the delivery synchronously from inside `dispatch`, on the
  /// calling thread, is handled: the executor recognises that stack as a
  /// possible waker's, moves the rejected work aside and cancels it on the
  /// next clean stack (see `CurrentThreadQueue::rejected`). Failing or
  /// acknowledging it later, from any thread, is handled too. The Node-API
  /// driver satisfies this contract: it makes one nonblocking
  /// threadsafe-function call and returns `false` at once when the
  /// environment is closing.
  fn dispatch(&self, delivery: CurrentThreadTaskDelivery) -> bool;

  fn is_live(&self) -> bool {
    true
  }

  /// Called after this driver has been removed from the registry, with no
  /// registry lock held. Must be idempotent with explicit host cleanup.
  fn on_swept(&self) {}
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CurrentThreadTaskDriverId(u64);

type CurrentThreadTaskDriverSnapshot =
  ContainedArcSnapshot<CurrentThreadTaskDriverId, dyn CurrentThreadTaskDriver>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CurrentThreadTaskDelivery {
  driver: CurrentThreadTaskDriverId,
  capability: u64,
  pub(super) dispatch: u64,
}

impl CurrentThreadTaskDelivery {
  /// Opaque driver capability for this exact registration attempt.
  pub fn capability(self) -> u64 {
    self.capability
  }
}

pub(super) struct CurrentThreadTaskDeliveryState {
  delivery: CurrentThreadTaskDelivery,
  claimed: bool,
  accepted: bool,
}

pub(super) struct CurrentThreadTaskDriverEntry {
  driver: Arc<dyn CurrentThreadTaskDriver>,
  pub(super) delivery: Option<CurrentThreadTaskDeliveryState>,
  pub(super) pending: Option<u64>,
  previous: Option<CurrentThreadTaskDriverId>,
  next: Option<CurrentThreadTaskDriverId>,
}

#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CurrentThreadDispatchPhase {
  #[default]
  Pending,
  Serviced,
  Cancelling,
}

#[derive(Default)]
pub(super) struct CurrentThreadDispatchState {
  pub(super) phase: CurrentThreadDispatchPhase,
  pub(super) epoch: u64,
  publications: usize,
  pub(super) references: usize,
  accepted: bool,
  accepted_failure: bool,
}

impl CurrentThreadDispatchState {
  fn is_serviced(&self) -> bool {
    self.phase == CurrentThreadDispatchPhase::Serviced
  }

  pub(super) fn is_cancelling(&self) -> bool {
    self.phase == CurrentThreadDispatchPhase::Cancelling
  }

  fn failure(&self, dispatch: u64) -> CurrentThreadTaskDispatchFailure {
    CurrentThreadTaskDispatchFailure {
      dispatch,
      epoch: self.epoch,
    }
  }
}

#[derive(Default)]
pub(super) struct CurrentThreadTaskDriverRegistryState {
  pub(super) entries: FxHashMap<CurrentThreadTaskDriverId, CurrentThreadTaskDriverEntry>,
  pub(super) oldest: Option<CurrentThreadTaskDriverId>,
  pub(super) newest: Option<CurrentThreadTaskDriverId>,
  pub(super) delivery_drivers: FxHashMap<u64, CurrentThreadTaskDriverId>,
  pub(super) dispatches: FxHashMap<u64, CurrentThreadDispatchState>,
}

impl CurrentThreadTaskDriverRegistryState {
  fn insert_driver(
    &mut self,
    id: CurrentThreadTaskDriverId,
    driver: Arc<dyn CurrentThreadTaskDriver>,
  ) {
    let previous = self.newest;
    let replaced = self.entries.insert(
      id,
      CurrentThreadTaskDriverEntry {
        driver,
        delivery: None,
        pending: None,
        previous,
        next: None,
      },
    );
    assert!(
      replaced.is_none(),
      "CurrentThread task driver id must be unique"
    );
    if let Some(previous) = previous {
      self
        .entries
        .get_mut(&previous)
        .expect("the newest CurrentThread task driver must remain registered")
        .next = Some(id);
    } else {
      self.oldest = Some(id);
    }
    self.newest = Some(id);
  }

  fn remove_driver(
    &mut self,
    id: CurrentThreadTaskDriverId,
  ) -> Option<CurrentThreadTaskDriverEntry> {
    let entry = self.entries.remove(&id)?;
    if let Some(previous) = entry.previous {
      self
        .entries
        .get_mut(&previous)
        .expect("the previous CurrentThread task driver must remain registered")
        .next = entry.next;
    } else {
      self.oldest = entry.next;
    }
    if let Some(next) = entry.next {
      self
        .entries
        .get_mut(&next)
        .expect("the next CurrentThread task driver must remain registered")
        .previous = entry.previous;
    } else {
      self.newest = entry.previous;
    }
    if let Some(delivery) = &entry.delivery {
      let indexed = self.delivery_drivers.remove(&delivery.delivery.capability);
      debug_assert_eq!(
        indexed,
        Some(id),
        "delivery capability index must match its driver"
      );
    }
    Some(entry)
  }

  pub(super) fn ordered_snapshot(
    &self,
  ) -> Vec<(CurrentThreadTaskDriverId, Arc<dyn CurrentThreadTaskDriver>)> {
    let mut snapshot = Vec::with_capacity(self.entries.len());
    let mut current = self.oldest;
    while let Some(id) = current {
      let entry = self
        .entries
        .get(&id)
        .expect("CurrentThread task driver order must reference a live entry");
      snapshot.push((id, Arc::clone(&entry.driver)));
      current = entry.next;
    }
    debug_assert_eq!(
      snapshot.len(),
      self.entries.len(),
      "CurrentThread task driver order must contain every entry exactly once"
    );
    snapshot
  }

  fn ordered_ids_match(&self, expected: &[CurrentThreadTaskDriverId]) -> bool {
    if self.entries.len() != expected.len() {
      return false;
    }
    let mut current = self.oldest;
    for expected in expected {
      if current != Some(*expected) {
        return false;
      }
      current = self
        .entries
        .get(expected)
        .expect("CurrentThread task driver order must reference a live entry")
        .next;
    }
    current.is_none()
  }
}

pub(super) struct CurrentThreadTaskDriverSelection {
  pub(super) live: CurrentThreadTaskDriverSnapshot,
  failed_dispatches: Vec<CurrentThreadTaskDispatchFailure>,
}

#[derive(Default)]
pub(super) struct CurrentThreadTaskDeliveryCompletion {
  pub(super) failed_dispatches: Vec<CurrentThreadTaskDispatchFailure>,
  pub(super) redispatch: bool,
}

pub(super) struct CurrentThreadTaskDispatchCompletion {
  pub(super) result: CurrentThreadHostDispatchResult,
  pub(super) failed_dispatches: Vec<CurrentThreadTaskDispatchFailure>,
}

struct CurrentThreadTaskDispatchPublicationGuard<'a> {
  registry: &'a CurrentThreadTaskDriverRegistry,
  dispatch: Option<u64>,
}

impl CurrentThreadTaskDispatchPublicationGuard<'_> {
  fn finish(mut self) -> CurrentThreadHostDispatchResult {
    let dispatch = self
      .dispatch
      .expect("the CurrentThread task dispatch publication must remain armed");
    let result = self.registry.finish_publication(dispatch);
    self.dispatch = None;
    result
  }
}

impl Drop for CurrentThreadTaskDispatchPublicationGuard<'_> {
  fn drop(&mut self) {
    if let Some(dispatch) = self.dispatch.take() {
      self.registry.abort_publication(dispatch);
    }
  }
}

#[derive(Default)]
pub(super) struct CurrentThreadTaskDriverRegistry {
  pub(super) state: Mutex<CurrentThreadTaskDriverRegistryState>,
  next_id: AtomicU64,
  pub(super) next_delivery: AtomicU64,
}

impl CurrentThreadTaskDriverRegistry {
  pub(super) fn register(
    &self,
    driver: Arc<dyn CurrentThreadTaskDriver>,
  ) -> CurrentThreadTaskDriverId {
    let id = next_unique_id(
      &self.next_id,
      "CurrentThread task driver id space exhausted",
    );
    let id = CurrentThreadTaskDriverId(id);
    self
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner)
      .insert_driver(id, driver);
    id
  }

  pub(super) fn unregister(
    &self,
    id: CurrentThreadTaskDriverId,
  ) -> CurrentThreadTaskDeliveryCompletion {
    let (removed, failed_dispatches) = {
      let mut state = self
        .state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
      let removed = state.remove_driver(id);
      let mut failed_dispatches = Vec::new();
      if let Some(entry) = &removed {
        Self::finish_entry_references(&mut state, entry, &mut failed_dispatches);
      }
      (removed, failed_dispatches)
    };
    let _ = catch_unwind_contained(|| drop(removed));
    CurrentThreadTaskDeliveryCompletion {
      failed_dispatches,
      redispatch: false,
    }
  }

  pub(super) fn live(&self) -> CurrentThreadTaskDriverSelection {
    let mut failed_dispatches = Vec::new();
    loop {
      let snapshot = CurrentThreadTaskDriverSnapshot::new({
        let state = self
          .state
          .lock()
          .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.ordered_snapshot()
      });
      let mut dead_ids = FxHashSet::default();
      let mut live_ids = Vec::new();
      for (id, driver) in snapshot.as_slice() {
        if catch_unwind_contained(|| driver.is_live()).unwrap_or(false) {
          live_ids.push(*id);
        } else {
          dead_ids.insert(*id);
        }
      }

      let (live, swept, retry) = {
        let mut state = self
          .state
          .lock()
          .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut swept = Vec::new();
        let mut current = state.oldest;
        while let Some(id) = current {
          let next = state
            .entries
            .get(&id)
            .expect("CurrentThread task driver order must reference a live entry")
            .next;
          if dead_ids.contains(&id)
            && let Some(entry) = state.remove_driver(id)
          {
            swept.push(entry);
          }
          current = next;
        }
        for entry in &swept {
          Self::finish_entry_references(&mut state, entry, &mut failed_dispatches);
        }
        let retry = !state.ordered_ids_match(&live_ids);
        let live = if retry {
          Vec::new()
        } else {
          state.ordered_snapshot()
        };
        (CurrentThreadTaskDriverSnapshot::new(live), swept, retry)
      };

      // A reentrant probe can unregister multiple snapshot-only drivers.
      // See the implementation notes in this crate's README.
      drop(snapshot);
      for entry in swept {
        let _ = catch_unwind_contained(|| entry.driver.on_swept());
        let _ = catch_unwind_contained(|| drop(entry));
      }
      if !retry {
        return CurrentThreadTaskDriverSelection {
          live,
          failed_dispatches,
        };
      }
    }
  }

  #[cfg(test)]
  pub(super) fn current(
    &self,
  ) -> Option<(CurrentThreadTaskDriverId, Arc<dyn CurrentThreadTaskDriver>)> {
    let mut live = self.live().live;
    live.pop().map(|(id, driver)| (id, driver.into_inner()))
  }

  fn next_delivery(
    &self,
    driver: CurrentThreadTaskDriverId,
    dispatch: u64,
  ) -> CurrentThreadTaskDelivery {
    let capability = next_unique_id(
      &self.next_delivery,
      "CurrentThread task delivery id space exhausted",
    )
    .checked_add(1)
    .expect("CurrentThread task delivery id space exhausted");
    CurrentThreadTaskDelivery {
      driver,
      capability,
      dispatch,
    }
  }

  fn add_dispatch_reference(state: &mut CurrentThreadTaskDriverRegistryState, dispatch: u64) {
    let dispatch_state = state
      .dispatches
      .get_mut(&dispatch)
      .expect("a referenced CurrentThread dispatch must remain registered");
    dispatch_state.references = dispatch_state
      .references
      .checked_add(1)
      .expect("CurrentThread dispatch reference count exhausted");
  }

  fn remove_dispatch_reference(state: &mut CurrentThreadTaskDriverRegistryState, dispatch: u64) {
    let Some(dispatch_state) = state.dispatches.get_mut(&dispatch) else {
      return;
    };
    dispatch_state.references = dispatch_state
      .references
      .checked_sub(1)
      .expect("CurrentThread dispatch reference count underflow");
  }

  pub(super) fn dispatch_with_completion(
    &self,
    dispatch: u64,
  ) -> CurrentThreadTaskDispatchCompletion {
    let publication = {
      let mut state = self
        .state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
      let dispatch_state = state.dispatches.entry(dispatch).or_default();
      if dispatch_state.is_serviced() {
        return CurrentThreadTaskDispatchCompletion {
          result: CurrentThreadHostDispatchResult::Accepted,
          failed_dispatches: Vec::new(),
        };
      }
      if dispatch_state.is_cancelling() {
        return CurrentThreadTaskDispatchCompletion {
          result: CurrentThreadHostDispatchResult::Failed(dispatch_state.failure(dispatch)),
          failed_dispatches: Vec::new(),
        };
      }
      dispatch_state.publications = dispatch_state
        .publications
        .checked_add(1)
        .expect("CurrentThread dispatch publication count exhausted");
      CurrentThreadTaskDispatchPublicationGuard {
        registry: self,
        dispatch: Some(dispatch),
      }
    };

    let CurrentThreadTaskDriverSelection {
      mut live,
      mut failed_dispatches,
    } = self.live();
    let planned_deliveries = {
      let mut state = self
        .state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
      let Some(dispatch_state) = state.dispatches.get(&dispatch) else {
        return CurrentThreadTaskDispatchCompletion {
          result: CurrentThreadHostDispatchResult::Unavailable,
          failed_dispatches,
        };
      };
      if dispatch_state.is_serviced() || dispatch_state.is_cancelling() {
        Vec::new()
      } else {
        // Reserve every capability and all output storage before mutating an
        // entry. If ID allocation unwinds, the publication guard can retire
        // the barrier without leaving an undispatched physical slot occupied.
        let mut reserved_deliveries = Vec::with_capacity(live.len());
        for (id, _) in live.as_slice().iter().rev() {
          let Some(entry) = state.entries.get(id) else {
            continue;
          };
          if entry.delivery.is_none() {
            reserved_deliveries.push(self.next_delivery(*id, dispatch));
          }
        }
        state.delivery_drivers.reserve(reserved_deliveries.len());
        let mut reserved_deliveries = reserved_deliveries.into_iter();
        let mut planned_deliveries = Vec::with_capacity(live.len());
        let mut retired = Vec::with_capacity(live.len());
        let mut accepted_reservation = false;
        for (id, _) in live.as_slice().iter().rev() {
          let Some(entry) = state.entries.get(id) else {
            continue;
          };
          if let Some(delivery) = &entry.delivery
            && delivery.delivery.dispatch == dispatch
          {
            accepted_reservation |= delivery.accepted;
            continue;
          }
          if entry.delivery.is_some() {
            let previous = state
              .entries
              .get_mut(id)
              .expect("the CurrentThread task driver must remain registered")
              .pending
              .replace(dispatch);
            if previous != Some(dispatch) {
              if let Some(previous) = previous {
                Self::remove_dispatch_reference(&mut state, previous);
              }
              Self::add_dispatch_reference(&mut state, dispatch);
            }
            retired.push(previous);
            accepted_reservation = true;
            continue;
          }
          let delivery = reserved_deliveries
            .next()
            .expect("every available CurrentThread host must have a reserved delivery");
          let pending = state
            .entries
            .get_mut(id)
            .expect("the CurrentThread task driver must remain registered")
            .pending
            .take();
          let accepted = pending == Some(dispatch);
          if !accepted && pending.is_some() {
            retired.push(pending);
          }
          match pending {
            Some(pending) if pending == dispatch => {}
            Some(pending) => {
              Self::remove_dispatch_reference(&mut state, pending);
              Self::add_dispatch_reference(&mut state, dispatch);
            }
            None => Self::add_dispatch_reference(&mut state, dispatch),
          }
          let indexed = state.delivery_drivers.insert(delivery.capability, *id);
          assert!(
            indexed.is_none(),
            "CurrentThread delivery capability must be unique"
          );
          state
            .entries
            .get_mut(id)
            .expect("the CurrentThread task driver must remain registered")
            .delivery = Some(CurrentThreadTaskDeliveryState {
            delivery,
            claimed: false,
            accepted,
          });
          accepted_reservation |= accepted;
          planned_deliveries.push((*id, delivery));
        }
        let all_reserved_deliveries_installed = reserved_deliveries.next().is_none();
        debug_assert!(
          all_reserved_deliveries_installed,
          "every reserved CurrentThread delivery must be installed"
        );
        if accepted_reservation {
          state
            .dispatches
            .get_mut(&dispatch)
            .expect("the publishing dispatch state must remain registered")
            .accepted = true;
        }
        for dispatch in retired.into_iter().flatten() {
          Self::retire_unreferenced_dispatch(&mut state, Some(dispatch));
        }
        planned_deliveries
      }
    };

    // Pair newest-first delivery plans with contained driver owners after
    // releasing the registry lock. Normal, rejection, and unwind cleanup can
    // then destroy every selected driver independently without re-entering the
    // registry under its mutex.
    let mut deliveries = Vec::with_capacity(planned_deliveries.len());
    let mut planned_deliveries = planned_deliveries.into_iter();
    let mut next_delivery = planned_deliveries.next();
    while let Some((id, driver)) = live.pop() {
      let Some((planned_id, delivery)) = next_delivery else {
        break;
      };
      if planned_id == id {
        deliveries.push((id, driver, delivery));
        next_delivery = planned_deliveries.next();
      } else {
        next_delivery = Some((planned_id, delivery));
      }
    }
    debug_assert!(
      next_delivery.is_none() && planned_deliveries.len() == 0,
      "every planned CurrentThread delivery must retain its selected driver"
    );

    for (id, driver, delivery) in deliveries {
      if catch_unwind_contained(|| driver.get().dispatch(delivery)).unwrap_or(false) {
        self.accept_delivery(id, delivery);
      } else {
        let (entry, failures) = self.reject_delivery(id, delivery);
        failed_dispatches.extend(failures);
        if let Some(entry) = entry {
          let _ = catch_unwind_contained(|| entry.driver.on_swept());
          let _ = catch_unwind_contained(|| drop(entry));
        }
      }
    }

    let result = publication.finish();
    debug_assert!(
      !failed_dispatches
        .iter()
        .any(|failure| failure.dispatch == dispatch),
      "the active publication must report its own terminal outcome directly"
    );
    CurrentThreadTaskDispatchCompletion {
      result,
      failed_dispatches,
    }
  }

  #[cfg(test)]
  pub(super) fn dispatch(&self, dispatch: u64) -> CurrentThreadHostDispatchResult {
    self.dispatch_with_completion(dispatch).result
  }

  fn accept_delivery(&self, id: CurrentThreadTaskDriverId, delivery: CurrentThreadTaskDelivery) {
    let mut state = self
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    let delivery_remains = if state.entries.get(&id).is_some_and(|entry| {
      entry
        .delivery
        .as_ref()
        .is_some_and(|current| current.delivery == delivery)
    }) {
      state
        .entries
        .get_mut(&id)
        .expect("the matching CurrentThread task driver must remain registered")
        .delivery
        .as_mut()
        .expect("the matching delivery must remain installed")
        .accepted = true;
      true
    } else {
      // A callback may complete or unregister synchronously before
      // `CurrentThreadTaskDriver::dispatch` returns. The true return still
      // proves acceptance; if no host serviced it, losing the reference is an
      // accepted delivery failure retained behind this publication barrier.
      false
    };
    if let Some(dispatch_state) = state.dispatches.get_mut(&delivery.dispatch) {
      dispatch_state.accepted = true;
      dispatch_state.accepted_failure |= !delivery_remains && !dispatch_state.is_serviced();
    }
  }

  fn reject_delivery(
    &self,
    id: CurrentThreadTaskDriverId,
    delivery: CurrentThreadTaskDelivery,
  ) -> (
    Option<CurrentThreadTaskDriverEntry>,
    Vec<CurrentThreadTaskDispatchFailure>,
  ) {
    let mut state = self
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    if !state.entries.get(&id).is_some_and(|entry| {
      entry
        .delivery
        .as_ref()
        .is_some_and(|current| current.delivery == delivery)
    }) {
      return (None, Vec::new());
    }
    let entry = state
      .remove_driver(id)
      .expect("the matching CurrentThread task driver must remain registered");
    let mut failures = Vec::new();
    Self::finish_entry_references(&mut state, &entry, &mut failures);
    (Some(entry), failures)
  }

  pub(super) fn finish_delivery(
    &self,
    delivery: CurrentThreadTaskDelivery,
    failed: bool,
  ) -> CurrentThreadTaskDeliveryCompletion {
    let mut state = self
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    if !state.entries.get(&delivery.driver).is_some_and(|entry| {
      entry
        .delivery
        .as_ref()
        .is_some_and(|current| current.delivery == delivery)
    }) {
      return CurrentThreadTaskDeliveryCompletion::default();
    }
    let current = state
      .entries
      .get_mut(&delivery.driver)
      .expect("the matching CurrentThread task driver must remain registered")
      .delivery
      .take()
      .expect("the matching delivery must remain installed");
    let indexed = state.delivery_drivers.remove(&delivery.capability);
    debug_assert_eq!(
      indexed,
      Some(delivery.driver),
      "delivery capability index must match its driver"
    );
    let redispatch = state
      .entries
      .get(&delivery.driver)
      .expect("the matching CurrentThread task driver must remain registered")
      .pending
      .is_some_and(|dispatch| {
        state
          .dispatches
          .get(&dispatch)
          .is_some_and(|state| !state.is_serviced() && !state.is_cancelling())
      });
    let mut failed_dispatches = Vec::new();
    // Callback completion proves only that JavaScript ran. A success return is
    // authoritative only after `drive_current_thread_tasks` claimed this exact
    // host attempt; otherwise a no-op or malicious callback could retire the
    // registry reference while leaving the executor dispatch pending forever.
    Self::finish_dispatch_reference(
      &mut state,
      delivery.dispatch,
      true,
      failed || !current.claimed,
      &mut failed_dispatches,
    );
    CurrentThreadTaskDeliveryCompletion {
      failed_dispatches,
      redispatch,
    }
  }

  pub(super) fn claim_delivery(&self, capability: u64) -> Option<u64> {
    let mut state = self
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    let driver = *state.delivery_drivers.get(&capability)?;
    let delivery = state.entries.get(&driver)?.delivery.as_ref()?.delivery;
    if delivery.capability != capability {
      return None;
    }
    let dispatch_state = state.dispatches.get(&delivery.dispatch)?;
    if dispatch_state.is_serviced()
      || dispatch_state.is_cancelling()
      || state.entries.get(&driver)?.delivery.as_ref()?.claimed
    {
      return None;
    }
    let current = state.entries.get_mut(&driver)?.delivery.as_mut()?;
    current.claimed = true;
    current.accepted = true;
    state.dispatches.get_mut(&delivery.dispatch)?.accepted = true;
    Some(delivery.dispatch)
  }

  pub(super) fn mark_serviced(&self, dispatch: u64) {
    let mut state = self
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    let Some(dispatch_state) = state.dispatches.get_mut(&dispatch) else {
      return;
    };
    dispatch_state.phase = CurrentThreadDispatchPhase::Serviced;
    let mut removed_references = 0usize;
    for entry in state.entries.values_mut() {
      if entry.pending == Some(dispatch) {
        entry.pending = None;
        removed_references = removed_references
          .checked_add(1)
          .expect("CurrentThread dispatch reference count exhausted");
      }
    }
    let dispatch_state = state
      .dispatches
      .get_mut(&dispatch)
      .expect("the serviced CurrentThread dispatch must remain registered");
    dispatch_state.references = dispatch_state
      .references
      .checked_sub(removed_references)
      .expect("CurrentThread dispatch reference count underflow");
    Self::retire_unreferenced_dispatch(&mut state, Some(dispatch));
  }

  pub(super) fn fail_delivery(&self, capability: u64) -> CurrentThreadTaskDeliveryCompletion {
    let delivery = {
      let state = self
        .state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
      state
        .delivery_drivers
        .get(&capability)
        .and_then(|driver| state.entries.get(driver))
        .and_then(|entry| entry.delivery.as_ref())
        .map(|delivery| delivery.delivery)
        .filter(|delivery| delivery.capability == capability)
    };
    delivery.map_or_else(CurrentThreadTaskDeliveryCompletion::default, |delivery| {
      self.finish_delivery(delivery, true)
    })
  }

  fn finish_dispatch_reference(
    state: &mut CurrentThreadTaskDriverRegistryState,
    dispatch: u64,
    accepted: bool,
    failed: bool,
    failures: &mut Vec<CurrentThreadTaskDispatchFailure>,
  ) {
    let (publications, references) = {
      let Some(dispatch_state) = state.dispatches.get_mut(&dispatch) else {
        return;
      };
      dispatch_state.references = dispatch_state
        .references
        .checked_sub(1)
        .expect("CurrentThread dispatch reference count underflow");
      dispatch_state.accepted |= accepted;
      dispatch_state.accepted_failure |= accepted && failed;
      (dispatch_state.publications, dispatch_state.references)
    };
    if references != 0 || publications != 0 {
      return;
    }
    let Some(dispatch_state) = state.dispatches.get_mut(&dispatch) else {
      return;
    };
    if dispatch_state.accepted_failure
      && !dispatch_state.is_serviced()
      && !dispatch_state.is_cancelling()
    {
      dispatch_state.phase = CurrentThreadDispatchPhase::Cancelling;
      failures.push(dispatch_state.failure(dispatch));
    } else if !dispatch_state.is_cancelling() {
      state.dispatches.remove(&dispatch);
    }
  }

  fn finish_entry_references(
    state: &mut CurrentThreadTaskDriverRegistryState,
    entry: &CurrentThreadTaskDriverEntry,
    failures: &mut Vec<CurrentThreadTaskDispatchFailure>,
  ) {
    if let Some(delivery) = &entry.delivery {
      Self::finish_dispatch_reference(
        state,
        delivery.delivery.dispatch,
        delivery.accepted,
        delivery.accepted,
        failures,
      );
    }
    if let Some(pending) = entry.pending {
      Self::finish_dispatch_reference(state, pending, true, true, failures);
    }
  }

  fn finish_publication(&self, dispatch: u64) -> CurrentThreadHostDispatchResult {
    let mut state = self
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    let publications = {
      let Some(dispatch_state) = state.dispatches.get_mut(&dispatch) else {
        return CurrentThreadHostDispatchResult::Unavailable;
      };
      dispatch_state.publications = dispatch_state
        .publications
        .checked_sub(1)
        .expect("CurrentThread dispatch publication count underflow");
      dispatch_state.publications
    };
    if Self::has_dispatch_reference(&state, dispatch) || publications != 0 {
      return CurrentThreadHostDispatchResult::Accepted;
    }
    let Some(dispatch_state) = state.dispatches.get_mut(&dispatch) else {
      return CurrentThreadHostDispatchResult::Unavailable;
    };
    if dispatch_state.is_cancelling() {
      return CurrentThreadHostDispatchResult::Failed(dispatch_state.failure(dispatch));
    }
    if dispatch_state.accepted_failure && !dispatch_state.is_serviced() {
      dispatch_state.phase = CurrentThreadDispatchPhase::Cancelling;
      return CurrentThreadHostDispatchResult::Failed(dispatch_state.failure(dispatch));
    }
    let accepted = dispatch_state.accepted || dispatch_state.is_serviced();
    state.dispatches.remove(&dispatch);
    if accepted {
      CurrentThreadHostDispatchResult::Accepted
    } else {
      CurrentThreadHostDispatchResult::Unavailable
    }
  }

  fn abort_publication(&self, dispatch: u64) {
    let mut state = self
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    let Some(dispatch_state) = state.dispatches.get_mut(&dispatch) else {
      return;
    };
    let Some(publications) = dispatch_state.publications.checked_sub(1) else {
      return;
    };
    dispatch_state.publications = publications;
    Self::retire_unreferenced_dispatch(&mut state, Some(dispatch));
  }

  pub(super) fn rearm_failed_publication(&self, failure: CurrentThreadTaskDispatchFailure) -> bool {
    let mut state = self
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    let can_rearm = state
      .dispatches
      .get(&failure.dispatch)
      .is_some_and(|dispatch_state| {
        dispatch_state.is_cancelling()
          && dispatch_state.epoch == failure.epoch
          && dispatch_state.publications == 0
      })
      && !Self::has_dispatch_reference(&state, failure.dispatch);
    if !can_rearm {
      return false;
    }
    let dispatch_state = state
      .dispatches
      .get_mut(&failure.dispatch)
      .expect("the exact failed CurrentThread dispatch must remain registered");
    let epoch = dispatch_state
      .epoch
      .checked_add(1)
      .expect("CurrentThread dispatch failure epoch space exhausted");
    *dispatch_state = CurrentThreadDispatchState {
      epoch,
      ..CurrentThreadDispatchState::default()
    };
    true
  }

  pub(super) fn is_current_failure(&self, failure: CurrentThreadTaskDispatchFailure) -> bool {
    self
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner)
      .dispatches
      .get(&failure.dispatch)
      .is_some_and(|dispatch_state| {
        dispatch_state.is_cancelling() && dispatch_state.epoch == failure.epoch
      })
  }

  fn retire_unreferenced_dispatch(
    state: &mut CurrentThreadTaskDriverRegistryState,
    dispatch: Option<u64>,
  ) {
    let Some(dispatch) = dispatch else {
      return;
    };
    if Self::has_dispatch_reference(state, dispatch) {
      return;
    }
    let Some(dispatch_state) = state.dispatches.get(&dispatch) else {
      return;
    };
    if dispatch_state.publications == 0
      && !dispatch_state.is_cancelling()
      && (dispatch_state.is_serviced() || !dispatch_state.accepted_failure)
    {
      state.dispatches.remove(&dispatch);
    }
  }

  fn has_dispatch_reference(state: &CurrentThreadTaskDriverRegistryState, dispatch: u64) -> bool {
    state
      .dispatches
      .get(&dispatch)
      .is_some_and(|dispatch_state| dispatch_state.references != 0)
  }

  pub(super) fn finish_cancellation(&self, failure: CurrentThreadTaskDispatchFailure) {
    let mut state = self
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    if state
      .dispatches
      .get(&failure.dispatch)
      .is_some_and(|dispatch_state| {
        dispatch_state.is_cancelling() && dispatch_state.epoch == failure.epoch
      })
    {
      state.dispatches.remove(&failure.dispatch);
    }
  }

  pub(super) fn retire_for_shutdown(&self) {
    let mut state = self
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    state.dispatches.clear();
    for entry in state.entries.values_mut() {
      entry.pending = None;
    }
  }
}

pub(super) static CURRENT_THREAD_TASK_DRIVERS: LazyLock<CurrentThreadTaskDriverRegistry> =
  LazyLock::new(CurrentThreadTaskDriverRegistry::default);

pub fn register_current_thread_task_driver(
  driver: Arc<dyn CurrentThreadTaskDriver>,
) -> CurrentThreadTaskDriverId {
  CURRENT_THREAD_TASK_DRIVERS.register(driver)
}

/// Request service for work that may have accumulated while no live host
/// dispatcher was registered. A new host receives the existing internal
/// dispatch capability through a fresh registration-scoped delivery token;
/// already accepting hosts keep their attempts.
pub fn request_current_thread_task_drain() {
  RUNTIME.request_current_thread_drain();
}

pub fn unregister_current_thread_task_driver(id: CurrentThreadTaskDriverId) {
  complete_current_thread_task_delivery(CURRENT_THREAD_TASK_DRIVERS.unregister(id));
}

pub(super) fn dispatch_current_thread_tasks(dispatch: u64) -> CurrentThreadHostDispatchResult {
  let CurrentThreadTaskDispatchCompletion {
    result,
    failed_dispatches,
  } = CURRENT_THREAD_TASK_DRIVERS.dispatch_with_completion(dispatch);
  complete_current_thread_task_delivery(CurrentThreadTaskDeliveryCompletion {
    failed_dispatches,
    redispatch: false,
  });
  result
}

fn complete_current_thread_task_delivery(completion: CurrentThreadTaskDeliveryCompletion) {
  for failure in completion.failed_dispatches {
    RUNTIME.cancel_current_thread_dispatch(failure);
  }
  if completion.redispatch {
    RUNTIME.request_current_thread_drain();
  }
  // Every host entry point lands here (delivery acknowledgement or failure,
  // driver unregistration, explicit dispatch cancellation). Work a
  // waker-stack failure transition moved aside is cancelled on this clean
  // stack even when the completion itself carried nothing, e.g. an env
  // cleanup hook unregistering a driver whose deliveries all failed already.
  RUNTIME.retire_rejected_current_thread_work();
}

/// Acknowledge that one exact host delivery callback returned the successful
/// claim result from [`drive_current_thread_tasks`].
///
/// This releases the host's single-flight slot and submits at most its latest
/// still-needed pending delivery. The registry verifies that this exact
/// delivery was claimed; a forged success for an unclaimed delivery is treated
/// as failure. A stale acknowledgement from an unregistered host or retired
/// attempt is a no-op.
pub fn acknowledge_current_thread_task_delivery(delivery: CurrentThreadTaskDelivery) {
  complete_current_thread_task_delivery(
    CURRENT_THREAD_TASK_DRIVERS.finish_delivery(delivery, false),
  );
}

/// Report that one exact host delivery callback failed.
///
/// Recovery begins only after no other live host attempt can still service the
/// same executor dispatch. The registration and delivery identities prevent a
/// stale failure from affecting another host or a re-registered generation.
pub fn fail_current_thread_task_delivery(delivery: CurrentThreadTaskDelivery) {
  complete_current_thread_task_delivery(
    CURRENT_THREAD_TASK_DRIVERS.finish_delivery(delivery, true),
  );
}

/// Cancel an accepted CurrentThread host delivery that failed before it could
/// schedule a fresh turn.
///
/// `delivery` is the opaque registration-scoped driver capability,
/// not the executor's shared dispatch capability. Repeated or stale failures
/// are no-ops.
pub fn cancel_current_thread_task_dispatch(delivery: u64) {
  complete_current_thread_task_delivery(CURRENT_THREAD_TASK_DRIVERS.fail_delivery(delivery));
}

/// Poll the shared runtime's CurrentThread queue from a host-dispatched turn.
///
/// Embedders normally call this from their [`CurrentThreadTaskDriver`]
/// implementation with the opaque [`CurrentThreadTaskDelivery::capability`].
/// Returns a callback lease only when this exact delivery was claimed, admitted,
/// and driven. It returns `None` for stale/unregistered deliveries, before
/// backend creation, and on MultiThread. The host must retain the lease through
/// delivery acknowledgement/failure and callback payload destruction.
pub fn drive_current_thread_tasks(delivery: u64) -> Option<CurrentThreadTaskCallbackLease> {
  RUNTIME.drive_current_thread_tasks(delivery)
}
