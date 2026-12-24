use super::*;

enum TestCurrentThreadTaskDriverBehavior {
  Healthy,
  PanicInLivenessAndSweep,
  PanicInDispatchAndSweep,
}

struct TestCurrentThreadTaskDriver {
  behavior: TestCurrentThreadTaskDriverBehavior,
  dispatched: AtomicBool,
}

struct ReentrantCurrentThreadTaskDriver {
  registry: std::sync::Weak<CurrentThreadTaskDriverRegistry>,
  registration: Mutex<Option<CurrentThreadTaskDriverId>>,
}

impl CurrentThreadTaskDriver for ReentrantCurrentThreadTaskDriver {
  fn dispatch(&self, _delivery: CurrentThreadTaskDelivery) -> bool {
    true
  }

  fn is_live(&self) -> bool {
    let registration = *self.registration.lock().unwrap();
    if let (Some(registry), Some(id)) = (self.registry.upgrade(), registration) {
      registry.unregister(id);
    }
    false
  }
}

struct ReentrantMultiUnregisterCurrentThreadTaskDriver {
  registry: std::sync::Weak<CurrentThreadTaskDriverRegistry>,
  registrations: Mutex<Vec<CurrentThreadTaskDriverId>>,
}

impl CurrentThreadTaskDriver for ReentrantMultiUnregisterCurrentThreadTaskDriver {
  fn dispatch(&self, _delivery: CurrentThreadTaskDelivery) -> bool {
    true
  }

  fn is_live(&self) -> bool {
    if let Some(registry) = self.registry.upgrade() {
      for registration in self.registrations.lock().unwrap().iter().copied() {
        let completion = registry.unregister(registration);
        assert!(completion.failed_dispatches.is_empty());
        assert!(!completion.redispatch);
      }
    }
    false
  }
}

struct ReentrantDispatchMultiUnregisterCurrentThreadTaskDriver {
  registry: std::sync::Weak<CurrentThreadTaskDriverRegistry>,
  registrations: Mutex<Vec<CurrentThreadTaskDriverId>>,
  drops: Arc<AtomicUsize>,
}

impl CurrentThreadTaskDriver for ReentrantDispatchMultiUnregisterCurrentThreadTaskDriver {
  fn dispatch(&self, _delivery: CurrentThreadTaskDelivery) -> bool {
    if let Some(registry) = self.registry.upgrade() {
      for registration in self.registrations.lock().unwrap().iter().copied() {
        let completion = registry.unregister(registration);
        assert!(completion.failed_dispatches.is_empty());
        assert!(!completion.redispatch);
      }
    }
    true
  }
}

impl Drop for ReentrantDispatchMultiUnregisterCurrentThreadTaskDriver {
  fn drop(&mut self) {
    self.drops.fetch_add(1, Ordering::SeqCst);
    panic!("intentional reentrant CurrentThread task-driver destructor panic");
  }
}

struct PanickingDropCurrentThreadTaskDriver {
  drops: Arc<AtomicUsize>,
}

impl CurrentThreadTaskDriver for PanickingDropCurrentThreadTaskDriver {
  fn dispatch(&self, _delivery: CurrentThreadTaskDelivery) -> bool {
    true
  }
}

impl Drop for PanickingDropCurrentThreadTaskDriver {
  fn drop(&mut self) {
    self.drops.fetch_add(1, Ordering::SeqCst);
    panic!("intentional CurrentThread task-driver destructor panic");
  }
}

struct ReentrantCurrentThreadTaskDriverDrop {
  registry: std::sync::Weak<CurrentThreadTaskDriverRegistry>,
  fallback: CurrentThreadTaskDriverId,
}

impl CurrentThreadTaskDriver for ReentrantCurrentThreadTaskDriverDrop {
  fn dispatch(&self, _delivery: CurrentThreadTaskDelivery) -> bool {
    true
  }
}

impl Drop for ReentrantCurrentThreadTaskDriverDrop {
  fn drop(&mut self) {
    if let Some(registry) = self.registry.upgrade() {
      registry.unregister(self.fallback);
    }
  }
}

impl CurrentThreadTaskDriver for TestCurrentThreadTaskDriver {
  fn dispatch(&self, _delivery: CurrentThreadTaskDelivery) -> bool {
    assert!(
      !matches!(
        self.behavior,
        TestCurrentThreadTaskDriverBehavior::PanicInDispatchAndSweep
      ),
      "intentional task-driver dispatch panic"
    );
    self.dispatched.store(true, Ordering::SeqCst);
    true
  }

  fn is_live(&self) -> bool {
    assert!(
      !matches!(
        self.behavior,
        TestCurrentThreadTaskDriverBehavior::PanicInLivenessAndSweep
      ),
      "intentional task-driver liveness panic"
    );
    true
  }

  fn on_swept(&self) {
    assert!(
      matches!(self.behavior, TestCurrentThreadTaskDriverBehavior::Healthy),
      "intentional task-driver sweep panic"
    );
  }
}

#[cfg(panic = "unwind")]
#[test]
fn current_thread_task_driver_panics_fall_back_to_a_live_host() {
  let registry = CurrentThreadTaskDriverRegistry::default();
  let fallback = Arc::new(TestCurrentThreadTaskDriver {
    behavior: TestCurrentThreadTaskDriverBehavior::Healthy,
    dispatched: AtomicBool::new(false),
  });
  registry.register(Arc::clone(&fallback) as Arc<dyn CurrentThreadTaskDriver>);
  registry.register(Arc::new(TestCurrentThreadTaskDriver {
    behavior: TestCurrentThreadTaskDriverBehavior::PanicInLivenessAndSweep,
    dispatched: AtomicBool::new(false),
  }));
  registry.register(Arc::new(TestCurrentThreadTaskDriver {
    behavior: TestCurrentThreadTaskDriverBehavior::PanicInDispatchAndSweep,
    dispatched: AtomicBool::new(false),
  }));

  assert_eq!(
    registry.dispatch(37),
    CurrentThreadHostDispatchResult::Accepted,
    "a panicking newest host must fall back to a live host"
  );
  assert!(fallback.dispatched.load(Ordering::SeqCst));
}

#[cfg(panic = "unwind")]
#[test]
fn current_thread_registry_publication_unwind_releases_barrier_and_can_retry() {
  let registry = CurrentThreadTaskDriverRegistry::default();
  let first = Arc::new(ManualCurrentThreadTaskDriver::default());
  let second = Arc::new(ManualCurrentThreadTaskDriver::default());
  registry.register(Arc::clone(&first) as Arc<dyn CurrentThreadTaskDriver>);
  registry.register(Arc::clone(&second) as Arc<dyn CurrentThreadTaskDriver>);
  registry
    .next_delivery
    .store(u64::MAX - 1, Ordering::Relaxed);

  let publication = catch_unwind(AssertUnwindSafe(|| registry.dispatch(38)));
  assert!(
    publication.is_err(),
    "delivery-id exhaustion on the second host must unwind the publication"
  );
  {
    let state = registry
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    assert!(
      !state.dispatches.contains_key(&38),
      "unwind cleanup must release the exact registry publication barrier"
    );
    assert!(
      state
        .entries
        .values()
        .all(|entry| entry.delivery.is_none() && entry.pending.is_none()),
      "failed transactional reservation must leave every physical host slot clean"
    );
  }
  assert!(first.deliveries().is_empty());
  assert!(second.deliveries().is_empty());

  registry.next_delivery.store(0, Ordering::Relaxed);
  assert_eq!(
    registry.dispatch(38),
    CurrentThreadHostDispatchResult::Accepted
  );
  let first_delivery = first.deliveries()[0];
  let second_delivery = second.deliveries()[0];
  assert_eq!(
    registry.claim_delivery(first_delivery.capability()),
    Some(38)
  );
  assert_eq!(
    registry.claim_delivery(second_delivery.capability()),
    Some(38)
  );
  registry.mark_serviced(38);
  assert!(
    registry
      .finish_delivery(first_delivery, false)
      .failed_dispatches
      .is_empty()
  );
  assert!(
    registry
      .finish_delivery(second_delivery, false)
      .failed_dispatches
      .is_empty()
  );

  assert_eq!(
    registry.dispatch(39),
    CurrentThreadHostDispatchResult::Accepted
  );
  let first_later = first.deliveries()[1];
  let second_later = second.deliveries()[1];
  assert_eq!(registry.claim_delivery(first_later.capability()), Some(39));
  assert_eq!(registry.claim_delivery(second_later.capability()), Some(39));
  registry.mark_serviced(39);
  assert!(
    registry
      .finish_delivery(first_later, false)
      .failed_dispatches
      .is_empty()
  );
  assert!(
    registry
      .finish_delivery(second_later, false)
      .failed_dispatches
      .is_empty()
  );
  assert!(
    registry
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner)
      .dispatches
      .is_empty()
  );
  let state = registry
    .state
    .lock()
    .unwrap_or_else(std::sync::PoisonError::into_inner);
  assert!(
    state
      .entries
      .values()
      .all(|entry| entry.delivery.is_none() && entry.pending.is_none())
  );
}

#[test]
fn current_thread_registry_rearms_failed_dispatch_for_new_host() {
  let registry = CurrentThreadTaskDriverRegistry::default();
  let failed = Arc::new(ManualCurrentThreadTaskDriver::default());
  let failed_id = registry.register(Arc::clone(&failed) as Arc<dyn CurrentThreadTaskDriver>);
  let dispatch = 40;

  assert_eq!(
    registry.dispatch(dispatch),
    CurrentThreadHostDispatchResult::Accepted
  );
  let failed_delivery = failed.deliveries()[0];
  let failure = current_thread_dispatch_failure(dispatch, 0);
  assert_eq!(
    registry
      .finish_delivery(failed_delivery, true)
      .failed_dispatches,
    vec![failure]
  );
  registry.unregister(failed_id);

  let replacement = Arc::new(ManualCurrentThreadTaskDriver::default());
  registry.register(Arc::clone(&replacement) as Arc<dyn CurrentThreadTaskDriver>);
  assert!(
    registry.rearm_failed_publication(failure),
    "a closed unreferenced dispatch must reopen for its armed publication owner"
  );
  assert_eq!(
    registry.dispatch(dispatch),
    CurrentThreadHostDispatchResult::Accepted
  );
  let replacement_delivery = replacement.deliveries()[0];
  assert_eq!(replacement_delivery.dispatch, dispatch);
  assert_eq!(
    registry.claim_delivery(replacement_delivery.capability()),
    Some(dispatch)
  );
  registry.mark_serviced(dispatch);
  assert!(
    registry
      .finish_delivery(replacement_delivery, false)
      .failed_dispatches
      .is_empty()
  );
  assert!(registry.state.lock().unwrap().dispatches.is_empty());
}

#[test]
fn current_thread_dispatch_races_all_live_hosts_with_one_capability() {
  struct RacingTaskDriver {
    executor: Arc<CurrentThreadExecutor>,
    drives: bool,
    dispatches: Mutex<Vec<u64>>,
  }

  impl CurrentThreadTaskDriver for RacingTaskDriver {
    fn dispatch(&self, delivery: CurrentThreadTaskDelivery) -> bool {
      self.dispatches.lock().unwrap().push(delivery.dispatch);
      if self.drives {
        self
          .executor
          .drive_host_turn_for_dispatch(delivery.dispatch);
      }
      true
    }
  }

  let executor = Arc::new(CurrentThreadExecutor::with_task_dispatch(
    Arc::new(RuntimeMetrics::default()),
    accept_current_thread_host_dispatch,
  ));
  let polls = Arc::new(AtomicUsize::new(0));
  let task_polls = Arc::clone(&polls);
  let scheduler = Arc::clone(&executor);
  let (runnable, task) = async_task::spawn(
    async move {
      task_polls.fetch_add(1, Ordering::SeqCst);
    },
    move |runnable| scheduler.schedule(runnable),
  );
  executor.schedule(runnable);
  let dispatch = current_thread_dispatch(&executor);

  let registry = CurrentThreadTaskDriverRegistry::default();
  let responsive = Arc::new(RacingTaskDriver {
    executor: Arc::clone(&executor),
    drives: true,
    dispatches: Mutex::new(Vec::new()),
  });
  let starved = Arc::new(RacingTaskDriver {
    executor: Arc::clone(&executor),
    drives: false,
    dispatches: Mutex::new(Vec::new()),
  });
  registry.register(Arc::clone(&responsive) as Arc<dyn CurrentThreadTaskDriver>);
  // The newest host is intentionally live but unresponsive.
  registry.register(Arc::clone(&starved) as Arc<dyn CurrentThreadTaskDriver>);

  assert_eq!(
    registry.dispatch(dispatch),
    CurrentThreadHostDispatchResult::Accepted
  );
  assert_eq!(
    responsive.dispatches.lock().unwrap().as_slice(),
    &[dispatch]
  );
  assert_eq!(starved.dispatches.lock().unwrap().as_slice(), &[dispatch]);
  assert_eq!(
    polls.load(Ordering::SeqCst),
    1,
    "the responsive older host must win even when the newest host is starved"
  );

  // The delayed callback from the starved host carries the same consumed
  // capability and cannot poll the task a second time.
  executor.drive_host_turn_for_dispatch(dispatch);
  assert_eq!(polls.load(Ordering::SeqCst), 1);
  futures::executor::block_on(task);
}

#[test]
fn current_thread_task_driver_indexes_preserve_large_pool_lifecycle() {
  const HOSTS: usize = 1_024;

  let registry = CurrentThreadTaskDriverRegistry::default();
  let mut ids = Vec::with_capacity(HOSTS);
  let mut drivers = Vec::with_capacity(HOSTS);
  for _ in 0..HOSTS {
    let driver = Arc::new(ManualCurrentThreadTaskDriver::default());
    ids.push(registry.register(Arc::clone(&driver) as Arc<dyn CurrentThreadTaskDriver>));
    drivers.push(driver);
  }

  let dispatch = u64::MAX - 300;
  assert_eq!(
    registry.dispatch(dispatch),
    CurrentThreadHostDispatchResult::Accepted
  );
  let deliveries = drivers
    .iter()
    .map(|driver| driver.deliveries()[0])
    .collect::<Vec<_>>();
  {
    let state = registry
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    assert_eq!(state.delivery_drivers.len(), HOSTS);
    assert_eq!(
      state
        .dispatches
        .get(&dispatch)
        .map(|state| state.references),
      Some(HOSTS)
    );
    assert_eq!(
      state
        .ordered_snapshot()
        .iter()
        .map(|(id, _)| *id)
        .collect::<Vec<_>>(),
      ids,
      "keyed driver lookup must retain registration order"
    );
  }

  for delivery in &deliveries {
    assert_eq!(
      registry.claim_delivery(delivery.capability()),
      Some(dispatch)
    );
  }
  registry.mark_serviced(dispatch);
  for delivery in deliveries {
    assert!(
      registry
        .finish_delivery(delivery, false)
        .failed_dispatches
        .is_empty()
    );
  }
  {
    let state = registry
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    assert!(state.delivery_drivers.is_empty());
    assert!(state.dispatches.is_empty());
  }

  let removed = ids.iter().copied().step_by(2).collect::<FxHashSet<_>>();
  for id in &removed {
    let completion = registry.unregister(*id);
    assert!(completion.failed_dispatches.is_empty());
    assert!(!completion.redispatch);
  }
  let expected = ids
    .iter()
    .copied()
    .filter(|id| !removed.contains(id))
    .collect::<Vec<_>>();
  let live = registry.live().live;
  assert_eq!(
    live
      .as_slice()
      .iter()
      .map(|(id, _)| *id)
      .collect::<Vec<_>>(),
    expected,
    "O(1) removals must preserve the relative order of surviving host registrations"
  );
  drop(live);

  for id in expected {
    registry.unregister(id);
  }
  let state = registry
    .state
    .lock()
    .unwrap_or_else(std::sync::PoisonError::into_inner);
  assert!(state.entries.is_empty());
  assert!(state.oldest.is_none());
  assert!(state.newest.is_none());
}

#[test]
fn current_thread_host_failure_waits_for_delayed_and_healthy_attempts() {
  let registry = CurrentThreadTaskDriverRegistry::default();
  let failing = Arc::new(ManualCurrentThreadTaskDriver::default());
  let delayed = Arc::new(ManualCurrentThreadTaskDriver::default());
  let healthy = Arc::new(ManualCurrentThreadTaskDriver::default());
  registry.register(Arc::clone(&failing) as Arc<dyn CurrentThreadTaskDriver>);
  registry.register(Arc::clone(&delayed) as Arc<dyn CurrentThreadTaskDriver>);
  registry.register(Arc::clone(&healthy) as Arc<dyn CurrentThreadTaskDriver>);

  let dispatch = 41;
  assert_eq!(
    registry.dispatch(dispatch),
    CurrentThreadHostDispatchResult::Accepted
  );
  let failing_delivery = failing.deliveries()[0];
  let delayed_delivery = delayed.deliveries()[0];
  let healthy_delivery = healthy.deliveries()[0];
  assert_eq!(failing_delivery.dispatch, dispatch);
  assert_eq!(delayed_delivery.dispatch, dispatch);
  assert_eq!(healthy_delivery.dispatch, dispatch);

  assert!(
    registry
      .finish_delivery(failing_delivery, true)
      .failed_dispatches
      .is_empty(),
    "one host failure must not recover while other accepted attempts remain"
  );
  assert_eq!(
    registry.claim_delivery(healthy_delivery.capability()),
    Some(dispatch)
  );
  registry.mark_serviced(dispatch);
  assert!(
    registry
      .finish_delivery(healthy_delivery, false)
      .failed_dispatches
      .is_empty()
  );
  assert_eq!(
    registry.claim_delivery(delayed_delivery.capability()),
    None,
    "a delayed losing delivery must become stale after another host services the dispatch"
  );
  assert!(
    registry
      .finish_delivery(delayed_delivery, true)
      .failed_dispatches
      .is_empty(),
    "a stale losing failure must not recover or cancel a serviced dispatch"
  );
  assert!(
    registry.state.lock().unwrap().dispatches.is_empty(),
    "all per-dispatch acknowledgement state must retire"
  );
}

#[test]
fn current_thread_unclaimed_callback_success_is_delivery_failure() {
  let registry = CurrentThreadTaskDriverRegistry::default();
  let no_op = Arc::new(ManualCurrentThreadTaskDriver::default());
  registry.register(Arc::clone(&no_op) as Arc<dyn CurrentThreadTaskDriver>);

  let dispatch = 56;
  assert_eq!(
    registry.dispatch(dispatch),
    CurrentThreadHostDispatchResult::Accepted
  );
  let delivery = no_op.deliveries()[0];
  let completion = registry.finish_delivery(delivery, false);
  let failure = current_thread_dispatch_failure(dispatch, 0);
  assert_eq!(
    completion.failed_dispatches,
    vec![failure],
    "a callback return without an exact capability claim must enter recovery"
  );
  assert!(
    registry
      .state
      .lock()
      .unwrap()
      .dispatches
      .get(&dispatch)
      .is_some_and(CurrentThreadDispatchState::is_cancelling)
  );
  registry.finish_cancellation(failure);
  assert!(registry.state.lock().unwrap().dispatches.is_empty());
}

#[test]
fn current_thread_publication_retains_accepted_failure_until_provisionals_resolve() {
  struct FailDuringPublication {
    registry: std::sync::Weak<CurrentThreadTaskDriverRegistry>,
  }

  impl CurrentThreadTaskDriver for FailDuringPublication {
    fn dispatch(&self, delivery: CurrentThreadTaskDelivery) -> bool {
      let completion = self
        .registry
        .upgrade()
        .expect("the registry must outlive publication")
        .finish_delivery(delivery, true);
      assert!(
        completion.failed_dispatches.is_empty(),
        "failure must remain provisional until the broadcast closes"
      );
      true
    }
  }

  struct RejectProvisional;

  impl CurrentThreadTaskDriver for RejectProvisional {
    fn dispatch(&self, _delivery: CurrentThreadTaskDelivery) -> bool {
      false
    }
  }

  let registry = Arc::new(CurrentThreadTaskDriverRegistry::default());
  registry.register(Arc::new(RejectProvisional));
  // Newest-first publication calls the accepted-then-failing host while the
  // rejecting host still has an unresolved provisional delivery.
  registry.register(Arc::new(FailDuringPublication {
    registry: Arc::downgrade(&registry),
  }));

  let failure = current_thread_dispatch_failure(57, 0);
  assert_eq!(
    registry.dispatch(57),
    CurrentThreadHostDispatchResult::Failed(failure),
    "the final provisional rejection must expose the earlier accepted failure"
  );
  assert!(
    registry
      .state
      .lock()
      .unwrap()
      .dispatches
      .get(&57)
      .is_some_and(CurrentThreadDispatchState::is_cancelling)
  );
  assert_eq!(
    registry.dispatch(57),
    CurrentThreadHostDispatchResult::Failed(failure),
    "a racing replacement publication must preserve terminal failure until cancellation runs"
  );
  registry.finish_cancellation(failure);
}

#[test]
fn current_thread_publication_distinguishes_no_host_acceptance_from_accepted_failure() {
  struct RejectProvisional;

  impl CurrentThreadTaskDriver for RejectProvisional {
    fn dispatch(&self, _delivery: CurrentThreadTaskDelivery) -> bool {
      false
    }
  }

  let registry = CurrentThreadTaskDriverRegistry::default();
  registry.register(Arc::new(RejectProvisional));
  registry.register(Arc::new(RejectProvisional));

  assert_eq!(
    registry.dispatch(58),
    CurrentThreadHostDispatchResult::Unavailable
  );
  assert!(
    registry.state.lock().unwrap().dispatches.is_empty(),
    "a broadcast with no accepted attempt must not enter failure recovery"
  );
}

#[test]
fn current_thread_blocked_host_keeps_one_delivery_and_only_the_latest_pending_capability() {
  let registry = CurrentThreadTaskDriverRegistry::default();
  let blocked = Arc::new(ManualCurrentThreadTaskDriver::default());
  let blocked_id = registry.register(Arc::clone(&blocked) as Arc<dyn CurrentThreadTaskDriver>);

  assert_eq!(
    registry.dispatch(1),
    CurrentThreadHostDispatchResult::Accepted
  );
  let first = blocked.deliveries()[0];
  for dispatch in 2..=256 {
    assert_eq!(
      registry.dispatch(dispatch),
      CurrentThreadHostDispatchResult::Accepted
    );
    assert_eq!(
      blocked.deliveries().len(),
      1,
      "a blocked host must never receive a second queued or in-flight callback"
    );
  }
  {
    let state = registry.state.lock().unwrap();
    let entry = state
      .entries
      .get(&blocked_id)
      .expect("the blocked host must remain registered");
    assert_eq!(entry.pending, Some(256));
    assert_eq!(
      state.dispatches.len(),
      2,
      "only the in-flight and latest pending dispatches may retain registry state"
    );
  }

  assert_eq!(registry.claim_delivery(first.capability()), Some(1));
  registry.mark_serviced(1);
  let completion = registry.finish_delivery(first, false);
  assert!(completion.failed_dispatches.is_empty());
  assert!(completion.redispatch);
  assert_eq!(
    registry.dispatch(256),
    CurrentThreadHostDispatchResult::Accepted
  );
  let deliveries = blocked.deliveries();
  assert_eq!(deliveries.len(), 2);
  assert_eq!(
    deliveries[1].dispatch, 256,
    "completion must schedule exactly the latest coalesced capability"
  );
  assert_eq!(registry.claim_delivery(first.capability()), None);
  assert_eq!(
    registry.claim_delivery(deliveries[1].capability()),
    Some(256)
  );
  registry.mark_serviced(256);
  assert!(
    registry
      .finish_delivery(deliveries[1], false)
      .failed_dispatches
      .is_empty()
  );
  assert!(registry.state.lock().unwrap().dispatches.is_empty());
}

#[test]
fn current_thread_coalesced_follow_up_rejection_is_reported_as_delivery_failure() {
  struct RejectAfterFirst {
    calls: AtomicUsize,
    deliveries: Mutex<Vec<CurrentThreadTaskDelivery>>,
  }

  impl CurrentThreadTaskDriver for RejectAfterFirst {
    fn dispatch(&self, delivery: CurrentThreadTaskDelivery) -> bool {
      self.deliveries.lock().unwrap().push(delivery);
      self.calls.fetch_add(1, Ordering::SeqCst) == 0
    }
  }

  let registry = CurrentThreadTaskDriverRegistry::default();
  let host = Arc::new(RejectAfterFirst {
    calls: AtomicUsize::new(0),
    deliveries: Mutex::new(Vec::new()),
  });
  registry.register(Arc::clone(&host) as Arc<dyn CurrentThreadTaskDriver>);
  assert_eq!(
    registry.dispatch(11),
    CurrentThreadHostDispatchResult::Accepted
  );
  let first = host.deliveries.lock().unwrap()[0];
  assert_eq!(
    registry.dispatch(12),
    CurrentThreadHostDispatchResult::Accepted
  );

  assert_eq!(registry.claim_delivery(first.capability()), Some(11));
  registry.mark_serviced(11);
  let completion = registry.finish_delivery(first, false);
  assert!(completion.redispatch);
  let failure = current_thread_dispatch_failure(12, 0);
  assert_eq!(
    registry.dispatch(12),
    CurrentThreadHostDispatchResult::Failed(failure),
    "an accepted coalesced capability must report failure if its eventual host queue rejects it"
  );
  assert!(
    registry
      .state
      .lock()
      .unwrap()
      .dispatches
      .get(&12)
      .is_some_and(CurrentThreadDispatchState::is_cancelling)
  );
  registry.finish_cancellation(failure);
  assert!(registry.state.lock().unwrap().dispatches.is_empty());
}

#[test]
fn current_thread_unregister_reregister_rejects_old_delivery_generation() {
  let registry = CurrentThreadTaskDriverRegistry::default();
  let old = Arc::new(ManualCurrentThreadTaskDriver::default());
  let old_id = registry.register(Arc::clone(&old) as Arc<dyn CurrentThreadTaskDriver>);
  assert_eq!(
    registry.dispatch(73),
    CurrentThreadHostDispatchResult::Accepted
  );
  let old_delivery = old.deliveries()[0];

  let completion = registry.unregister(old_id);
  let failure = current_thread_dispatch_failure(73, 0);
  assert_eq!(
    completion.failed_dispatches,
    vec![failure],
    "unregistering the final accepting host must retire its exact dispatch"
  );
  registry.finish_cancellation(failure);
  let replacement = Arc::new(ManualCurrentThreadTaskDriver::default());
  let replacement_id =
    registry.register(Arc::clone(&replacement) as Arc<dyn CurrentThreadTaskDriver>);
  assert_ne!(replacement_id, old_id);
  assert_eq!(
    registry.dispatch(74),
    CurrentThreadHostDispatchResult::Accepted
  );
  let replacement_delivery = replacement.deliveries()[0];
  assert_ne!(replacement_delivery.capability(), old_delivery.capability());

  assert_eq!(registry.claim_delivery(old_delivery.capability()), None);
  assert!(
    registry
      .finish_delivery(old_delivery, true)
      .failed_dispatches
      .is_empty()
  );
  assert!(
    registry
      .fail_delivery(old_delivery.capability())
      .failed_dispatches
      .is_empty()
  );
  assert_eq!(
    registry.claim_delivery(replacement_delivery.capability()),
    Some(74)
  );
  registry.mark_serviced(74);
  assert!(
    registry
      .finish_delivery(replacement_delivery, false)
      .failed_dispatches
      .is_empty()
  );
  assert!(registry.state.lock().unwrap().dispatches.is_empty());
}

#[test]
fn current_thread_rejected_publication_reports_concurrent_pending_failure() {
  struct QueuePendingThenReject {
    registry: std::sync::Weak<CurrentThreadTaskDriverRegistry>,
  }

  impl CurrentThreadTaskDriver for QueuePendingThenReject {
    fn dispatch(&self, delivery: CurrentThreadTaskDelivery) -> bool {
      assert_eq!(delivery.dispatch, 81);
      let completion = self
        .registry
        .upgrade()
        .expect("the registry must outlive publication")
        .dispatch_with_completion(82);
      assert_eq!(completion.result, CurrentThreadHostDispatchResult::Accepted);
      assert!(completion.failed_dispatches.is_empty());
      false
    }
  }

  let registry = Arc::new(CurrentThreadTaskDriverRegistry::default());
  registry.register(Arc::new(QueuePendingThenReject {
    registry: Arc::downgrade(&registry),
  }));

  let completion = registry.dispatch_with_completion(81);
  assert_eq!(
    completion.result,
    CurrentThreadHostDispatchResult::Unavailable
  );
  let failure = current_thread_dispatch_failure(82, 0);
  assert_eq!(
    completion.failed_dispatches,
    vec![failure],
    "rejecting the physical slot must surface the accepted coalesced dispatch it retired"
  );
  assert!(
    registry
      .state
      .lock()
      .unwrap()
      .dispatches
      .get(&82)
      .is_some_and(CurrentThreadDispatchState::is_cancelling)
  );
  registry.finish_cancellation(failure);
  assert!(registry.state.lock().unwrap().dispatches.is_empty());
}

#[test]
fn current_thread_shutdown_retires_pending_state_without_breaking_single_flight() {
  let registry = CurrentThreadTaskDriverRegistry::default();
  let host = Arc::new(ManualCurrentThreadTaskDriver::default());
  let host_id = registry.register(Arc::clone(&host) as Arc<dyn CurrentThreadTaskDriver>);
  assert_eq!(
    registry.dispatch(91),
    CurrentThreadHostDispatchResult::Accepted
  );
  let old_delivery = host.deliveries()[0];
  assert_eq!(
    registry.dispatch(92),
    CurrentThreadHostDispatchResult::Accepted
  );

  registry.retire_for_shutdown();
  {
    let state = registry.state.lock().unwrap();
    assert!(state.dispatches.is_empty());
    let entry = state
      .entries
      .get(&host_id)
      .expect("the host must remain registered");
    assert_eq!(entry.pending, None);
    assert!(
      entry.delivery.is_some(),
      "the physical callback remains single-flight until it actually retires"
    );
  }
  assert_eq!(registry.claim_delivery(old_delivery.capability()), None);

  assert_eq!(
    registry.dispatch(93),
    CurrentThreadHostDispatchResult::Accepted
  );
  assert_eq!(host.deliveries().len(), 1);
  let completion = registry.finish_delivery(old_delivery, true);
  assert!(
    completion.failed_dispatches.is_empty(),
    "a retired-generation failure must not cancel restarted work"
  );
  assert!(completion.redispatch);
  assert_eq!(
    registry.dispatch(93),
    CurrentThreadHostDispatchResult::Accepted
  );
  let restarted_delivery = host.deliveries()[1];
  assert_eq!(restarted_delivery.dispatch, 93);
  assert_eq!(
    registry.claim_delivery(restarted_delivery.capability()),
    Some(93)
  );
  registry.mark_serviced(93);
  assert!(
    registry
      .finish_delivery(restarted_delivery, false)
      .failed_dispatches
      .is_empty()
  );

  registry.unregister(host_id);
  let state = registry.state.lock().unwrap();
  assert!(state.entries.is_empty());
  assert!(state.dispatches.is_empty());
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn current_thread_task_driver_callbacks_and_drops_run_outside_registry_lock() {
  use std::{sync::mpsc, time::Duration};

  let registry = Arc::new(CurrentThreadTaskDriverRegistry::default());
  let fallback = Arc::new(TestCurrentThreadTaskDriver {
    behavior: TestCurrentThreadTaskDriverBehavior::Healthy,
    dispatched: AtomicBool::new(false),
  });
  let fallback_id = registry.register(Arc::clone(&fallback) as Arc<dyn CurrentThreadTaskDriver>);
  let reentrant = Arc::new(ReentrantCurrentThreadTaskDriver {
    registry: Arc::downgrade(&registry),
    registration: Mutex::new(None),
  });
  let reentrant_id = registry.register(Arc::clone(&reentrant) as Arc<dyn CurrentThreadTaskDriver>);
  *reentrant.registration.lock().unwrap() = Some(reentrant_id);

  let (selection_tx, selection_rx) = mpsc::sync_channel(1);
  let selection_registry = Arc::clone(&registry);
  let selection_thread = std::thread::spawn(move || {
    selection_tx
      .send(selection_registry.current().map(|(id, _)| id))
      .unwrap();
  });
  assert_eq!(
    selection_rx
      .recv_timeout(Duration::from_secs(10))
      .expect("is_live re-entry deadlocked"),
    Some(fallback_id)
  );
  selection_thread.join().unwrap();

  let drop_driver: Arc<dyn CurrentThreadTaskDriver> =
    Arc::new(ReentrantCurrentThreadTaskDriverDrop {
      registry: Arc::downgrade(&registry),
      fallback: fallback_id,
    });
  let drop_id = registry.register(Arc::clone(&drop_driver));
  drop(drop_driver);

  let (drop_tx, drop_rx) = mpsc::sync_channel(1);
  let drop_registry = Arc::clone(&registry);
  let drop_thread = std::thread::spawn(move || {
    drop_registry.unregister(drop_id);
    drop_tx.send(()).unwrap();
  });
  drop_rx
    .recv_timeout(Duration::from_secs(10))
    .expect("driver destructor re-entry deadlocked");
  drop_thread.join().unwrap();
  assert!(
    registry.current().is_none(),
    "the destructor must unregister the fallback"
  );
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn current_thread_task_driver_registry_snapshot_contains_each_driver_drop() {
  if run_in_subprocess(
    current_thread_task_driver_registry_snapshot_contains_each_driver_drop,
    "reentrant liveness removal must not combine task-driver destructor panics",
  ) {
    let registry = Arc::new(CurrentThreadTaskDriverRegistry::default());
    let fallback = Arc::new(TestCurrentThreadTaskDriver {
      behavior: TestCurrentThreadTaskDriverBehavior::Healthy,
      dispatched: AtomicBool::new(false),
    });
    let fallback_id = registry.register(Arc::clone(&fallback) as Arc<dyn CurrentThreadTaskDriver>);
    let reentrant = Arc::new(ReentrantMultiUnregisterCurrentThreadTaskDriver {
      registry: Arc::downgrade(&registry),
      registrations: Mutex::new(Vec::new()),
    });
    registry.register(Arc::clone(&reentrant) as Arc<dyn CurrentThreadTaskDriver>);

    let first_drops = Arc::new(AtomicUsize::new(0));
    let first = Arc::new(PanickingDropCurrentThreadTaskDriver {
      drops: Arc::clone(&first_drops),
    });
    let first_id = registry.register(Arc::clone(&first) as Arc<dyn CurrentThreadTaskDriver>);
    drop(first);

    let second_drops = Arc::new(AtomicUsize::new(0));
    let second = Arc::new(PanickingDropCurrentThreadTaskDriver {
      drops: Arc::clone(&second_drops),
    });
    let second_id = registry.register(Arc::clone(&second) as Arc<dyn CurrentThreadTaskDriver>);
    drop(second);
    *reentrant.registrations.lock().unwrap() = vec![first_id, second_id];

    assert_eq!(
      registry.current().map(|(id, _)| id),
      Some(fallback_id),
      "selection must retry after reentrant removals and preserve the healthy fallback"
    );
    assert_eq!(first_drops.load(Ordering::SeqCst), 1);
    assert_eq!(second_drops.load(Ordering::SeqCst), 1);
    let state = registry
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    assert_eq!(state.entries.len(), 1);
    assert!(state.entries.contains_key(&fallback_id));
    assert!(state.dispatches.is_empty());
  }
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn current_thread_task_driver_dispatch_contains_each_delivery_driver_drop() {
  if run_in_subprocess(
    current_thread_task_driver_dispatch_contains_each_delivery_driver_drop,
    "reentrant dispatch removal must not combine delivery-driver destructor panics",
  ) {
    let registry = Arc::new(CurrentThreadTaskDriverRegistry::default());

    let first_drops = Arc::new(AtomicUsize::new(0));
    let first = Arc::new(PanickingDropCurrentThreadTaskDriver {
      drops: Arc::clone(&first_drops),
    });
    let first_id = registry.register(Arc::clone(&first) as Arc<dyn CurrentThreadTaskDriver>);
    drop(first);

    let second_drops = Arc::new(AtomicUsize::new(0));
    let second = Arc::new(PanickingDropCurrentThreadTaskDriver {
      drops: Arc::clone(&second_drops),
    });
    let second_id = registry.register(Arc::clone(&second) as Arc<dyn CurrentThreadTaskDriver>);
    drop(second);

    let reentrant_drops = Arc::new(AtomicUsize::new(0));
    let reentrant = Arc::new(ReentrantDispatchMultiUnregisterCurrentThreadTaskDriver {
      registry: Arc::downgrade(&registry),
      registrations: Mutex::new(Vec::new()),
      drops: Arc::clone(&reentrant_drops),
    });
    let reentrant_id =
      registry.register(Arc::clone(&reentrant) as Arc<dyn CurrentThreadTaskDriver>);
    *reentrant.registrations.lock().unwrap() = vec![reentrant_id, second_id, first_id];
    drop(reentrant);

    let dispatch = 59;
    let failure = current_thread_dispatch_failure(dispatch, 0);
    assert_eq!(
      registry.dispatch(dispatch),
      CurrentThreadHostDispatchResult::Failed(failure),
      "reentrant removal of every provisional host must report accepted delivery failure"
    );
    assert_eq!(reentrant_drops.load(Ordering::SeqCst), 1);
    assert_eq!(first_drops.load(Ordering::SeqCst), 1);
    assert_eq!(second_drops.load(Ordering::SeqCst), 1);
    registry.finish_cancellation(failure);
    let state = registry
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    assert!(state.entries.is_empty());
    assert!(state.dispatches.is_empty());
  }
}
