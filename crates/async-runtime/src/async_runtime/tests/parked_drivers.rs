use super::*;

#[cfg(napi_runtime_os_threads)]
#[test]
#[ignore = "microbenchmark: run explicitly in release mode"]
fn parked_drivers_registry_cycle_microbench() {
  // Isolates the registry traffic of one steady-state linger cycle at
  // various registry sizes: wake_one pops the LIFO top (O(1)), the woken
  // drainer deregisters (the entry is already gone, so the position scan
  // walks the WHOLE vector and fails), then re-registers (push). Also
  // measures the timeout-path deregister (entry present) and a
  // wake_one_owner_dependency sweep over dependency-less lingerers.
  for &n in &[8usize, 64, 256] {
    let registry = ParkedDrivers::default();
    let parkers: Vec<Arc<DriverParker>> =
      (0..n).map(|_| Arc::new(DriverParker::default())).collect();
    for parker in &parkers {
      registry.register_with_role(parker, true, None);
    }
    let hot = &parkers[n - 1];

    let iters = 2_000_000u32;
    let start = Instant::now();
    for _ in 0..iters {
      assert!(registry.wake_one());
      registry.deregister(hot);
      assert!(hot.consume_permit());
      registry.register_with_role(hot, true, None);
    }
    let wake_cycle = start.elapsed() / iters;

    let start = Instant::now();
    for _ in 0..iters {
      registry.deregister(hot);
      registry.register_with_role(hot, true, None);
    }
    let timeout_cycle = start.elapsed() / iters;

    let owner = BlockingOwnerToken {
      executor_id: u64::MAX,
      frame: u64::MAX,
    };
    let start = Instant::now();
    for _ in 0..iters {
      assert!(!registry.wake_one_owner_dependency(owner));
    }
    let owner_sweep = start.elapsed() / iters;

    eprintln!(
      "N={n:>3}: wake+failed-deregister+re-register {wake_cycle:?}, \
       timeout-deregister+re-register {timeout_cycle:?}, \
       owner-dependency sweep {owner_sweep:?}"
    );
  }
}

#[cfg(napi_runtime_os_threads)]
fn run_claim_with_deadlock_gate_assertion<T: Send + 'static>(
  executor: &Arc<MultiThreadExecutor>,
  start_counter: &AtomicU64,
  claim: impl FnOnce() -> T + Send + 'static,
) -> T {
  use std::sync::mpsc;

  let (claimed_tx, claimed_rx) = mpsc::channel();
  let (release_claim_tx, release_claim_rx) = mpsc::channel();
  let (started_tx, started_rx) = mpsc::channel();
  let (release_start_tx, release_start_rx) = mpsc::channel();
  let starts_before = start_counter.load(Ordering::SeqCst);
  let worker = std::thread::spawn(move || {
    MULTI_THREAD_WORK_CLAIMED_TEST_HOOK.with(|slot| {
      *slot.borrow_mut() = Some(Box::new(move || {
        claimed_tx.send(()).unwrap();
        release_claim_rx.recv().unwrap();
      }));
    });
    MULTI_THREAD_WORK_STARTED_TEST_HOOK.with(|slot| {
      *slot.borrow_mut() = Some(Box::new(move || {
        started_tx.send(()).unwrap();
        release_start_rx.recv().unwrap();
      }));
    });
    claim()
  });
  claimed_rx
    .recv_timeout(Duration::from_secs(2))
    .expect("the scheduler claim must pause after removing work");

  let admission_active = executor.deadlock_state.admissions.load(Ordering::SeqCst) != 0;
  let verdict = executor.try_begin_deadlock_verdict();
  let claim_verdict_rejected = verdict.is_none();
  drop(verdict);
  release_claim_tx.send(()).unwrap();

  started_rx
    .recv_timeout(Duration::from_secs(2))
    .expect("the scheduler claim must pause after publishing its start");
  let admission_active_after_start = executor.deadlock_state.admissions.load(Ordering::SeqCst) != 0;
  let start_published = start_counter.load(Ordering::SeqCst) > starts_before;
  let verdict = executor.try_begin_deadlock_verdict();
  let start_verdict_rejected = verdict.is_none();
  drop(verdict);
  release_start_tx.send(()).unwrap();
  let output = worker.join().unwrap();

  assert!(
    admission_active,
    "removing scheduler work must retain a detector admission until start accounting"
  );
  assert!(
    claim_verdict_rejected,
    "a deadline verdict must not close while removed work has not published its start"
  );
  assert!(
    start_published,
    "work start accounting must publish before admission retires"
  );
  assert!(
    admission_active_after_start,
    "the detector admission must remain active until after start accounting"
  );
  assert!(
    start_verdict_rejected,
    "a deadline verdict must not close between start accounting and admission retirement"
  );
  output
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn multi_thread_runnable_claims_hold_deadlock_admission_until_start() {
  let executor = multi_thread_executor(1, Some(Duration::from_secs(1)), "runnable-claim-admission");

  let fifo_ran = Arc::new(AtomicBool::new(false));
  let fifo_task_ran = Arc::clone(&fifo_ran);
  let (fifo, fifo_task) = async_task::spawn(
    async move {
      fifo_task_ran.store(true, Ordering::SeqCst);
    },
    |_| {},
  );
  executor.metrics.runnable_scheduled();
  executor.push_fifo_raw(fifo);
  let fifo_executor = Arc::clone(&executor);
  assert!(run_claim_with_deadlock_gate_assertion(
    &executor,
    &executor.metrics.runnable_polls,
    move || {
      let _driver = OnPoolWorkerGuard::enter(fifo_executor.id);
      fifo_executor.run_one_fifo_runnable()
    }
  ));
  futures::executor::block_on(fifo_task);
  assert!(fifo_ran.load(Ordering::SeqCst));

  let fifo_order = Arc::new(Mutex::new(Vec::new()));
  let mut fifo_tasks = Vec::new();
  for name in ["first", "second"] {
    let task_order = Arc::clone(&fifo_order);
    let (runnable, task) = async_task::spawn(
      async move {
        task_order.lock().unwrap().push(name);
      },
      |_| {},
    );
    executor.metrics.runnable_scheduled();
    executor.push_fifo_raw(runnable);
    fifo_tasks.push(task);
  }
  for _ in 0..2 {
    let fifo_executor = Arc::clone(&executor);
    assert!(run_claim_with_deadlock_gate_assertion(
      &executor,
      &executor.metrics.runnable_polls,
      move || {
        let _driver = OnPoolWorkerGuard::enter(fifo_executor.id);
        fifo_executor.run_one_runnable()
      }
    ));
  }
  for task in fifo_tasks {
    futures::executor::block_on(task);
  }
  assert_eq!(
    *fifo_order.lock().unwrap(),
    ["first", "second"],
    "the detector-enabled normal fallback must preserve FIFO order"
  );

  let lifo_ran = Arc::new(AtomicBool::new(false));
  let lifo_task_ran = Arc::clone(&lifo_ran);
  let (lifo, lifo_task) = async_task::spawn(
    async move {
      lifo_task_ran.store(true, Ordering::SeqCst);
    },
    |_| {},
  );
  executor.metrics.runnable_scheduled();
  let lifo_executor = Arc::clone(&executor);
  assert!(run_claim_with_deadlock_gate_assertion(
    &executor,
    &executor.metrics.runnable_polls,
    move || {
      let _driver = OnPoolWorkerGuard::enter(lifo_executor.id);
      LIFO_SLOT.with(|slot| {
        assert!(slot.replace(Some((lifo_executor.id, lifo))).is_none());
      });
      lifo_executor.run_one_runnable()
    }
  ));
  futures::executor::block_on(lifo_task);
  assert!(lifo_ran.load(Ordering::SeqCst));

  executor.begin_shutdown();
  executor.wait_until_scheduler_idle();
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn multi_thread_blocking_claims_hold_deadlock_admission_until_start() {
  let executor = multi_thread_executor(1, Some(Duration::from_secs(1)), "blocking-claim-admission");

  let fifo_ran = Arc::new(AtomicBool::new(false));
  let fifo_job_ran = Arc::clone(&fifo_ran);
  executor.metrics.blocking_scheduled();
  executor
    .blocking_queue
    .lock()
    .unwrap()
    .push(QueuedBlocking {
      id: BlockingJobId(u64::MAX - 90),
      run: Box::new(move || {
        fifo_job_ran.store(true, Ordering::SeqCst);
      }),
    });
  let fifo_executor = Arc::clone(&executor);
  assert!(run_claim_with_deadlock_gate_assertion(
    &executor,
    &executor.metrics.blocking_tasks_started,
    move || {
      let _driver = OnPoolWorkerGuard::enter(fifo_executor.id);
      fifo_executor.run_one_blocking()
    }
  ));
  assert!(fifo_ran.load(Ordering::SeqCst));

  let owner = executor.fresh_owner_token();
  let active_owner = ActiveBlockingOwnerGuard::enter(&executor.active_blocking_owners, owner);
  let exact_job = BlockingJobId(u64::MAX - 91);
  let exact_ran = Arc::new(AtomicBool::new(false));
  let exact_job_ran = Arc::clone(&exact_ran);
  executor.metrics.blocking_scheduled();
  executor
    .blocking_queue
    .lock()
    .unwrap()
    .push(QueuedBlocking {
      id: exact_job,
      run: Box::new(move || {
        exact_job_ran.store(true, Ordering::SeqCst);
      }),
    });
  let dependency = Arc::new(TaskDependency::new(executor.generation, Some(owner)));
  dependency.set_owned(BlockingDependency {
    job: exact_job,
    owner: Some(owner),
  });
  let exact_executor = Arc::clone(&executor);
  assert!(run_claim_with_deadlock_gate_assertion(
    &executor,
    &executor.metrics.blocking_tasks_started,
    move || {
      let _driver = OnPoolWorkerGuard::enter(exact_executor.id);
      let _owner = BlockingOwnerGuard::enter(Some(owner));
      exact_executor.try_owned_blocking_over_cap(&dependency)
    }
  ));
  assert!(exact_ran.load(Ordering::SeqCst));

  drop(active_owner);
  executor.begin_shutdown();
  executor.wait_until_scheduler_idle();
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn parked_drivers_wake_one_with_no_parked_drivers_skips_the_lock() {
  // Empty-registry behavior: with nothing registered, `wake_one` must return
  // `false` WITHOUT touching the registry mutex (the no-waiter fast path --
  // the common case, since queue-wakes fire on every schedule while drivers
  // park only in rare re-entrant `block_on`). Proxy for "did not take the
  // mutex": the test HOLDS the registry lock; a fast-path wake_one completes
  // anyway, while (control) a wake_one issued with a parker registered must
  // take the slow path and block on that held lock until it is released.
  use std::sync::mpsc;
  use std::time::Duration;

  let registry = Arc::new(ParkedDrivers::default());

  // Fast path: empty registry -> wake_one completes although the lock is held.
  let guard = registry.parked.lock().unwrap();
  let (done_tx, done_rx) = mpsc::channel();
  let waker_thread = {
    let registry = Arc::clone(&registry);
    std::thread::spawn(move || {
      done_tx.send(registry.wake_one()).unwrap();
    })
  };
  let woke = done_rx
    .recv_timeout(Duration::from_secs(5))
    .expect("wake_one with an empty registry must skip the lock (no-waiter fast path)");
  assert!(!woke, "an empty registry has nobody to wake");
  waker_thread.join().unwrap();
  drop(guard);

  // Control: with a parker registered the SAME held lock must block
  // wake_one (slow path). This proves the fast path above genuinely skipped
  // the lock rather than wake_one never locking at all.
  let parker = Arc::new(DriverParker::default());
  registry.register(&parker);
  let guard = registry.parked.lock().unwrap();
  let (done_tx, done_rx) = mpsc::channel();
  let waker_thread = {
    let registry = Arc::clone(&registry);
    std::thread::spawn(move || {
      done_tx.send(registry.wake_one()).unwrap();
    })
  };
  assert!(
    done_rx.recv_timeout(Duration::from_millis(300)).is_err(),
    "wake_one with a registered parker must take the slow path (block on the held lock)"
  );
  drop(guard);
  let woke = done_rx
    .recv_timeout(Duration::from_secs(5))
    .expect("slow-path wake_one must complete once the lock is released");
  assert!(
    woke,
    "the slow path must pop and wake the registered parker"
  );
  waker_thread.join().unwrap();
  // The popped parker received its permit: a park now returns immediately
  // instead of sleeping (bounded by the test harness if broken).
  parker.park();
  assert_eq!(
    registry.count.load(Ordering::SeqCst),
    0,
    "wake_one deregisters what it pops"
  );
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn driver_parker_permit_granted_while_running_is_not_lost() {
  // Stored-permit behavior: a wake delivered while the driver is RUNNING (not
  // parked) must be stored as a permit that makes the next `park` return
  // immediately; multiple such wakes coalesce into ONE permit.
  use std::sync::mpsc;
  use std::time::Duration;

  let parker = Arc::new(DriverParker::default());
  // Two wakes while "running" (nobody parked yet).
  parker.unpark();
  parker.unpark();

  let (tx, rx) = mpsc::channel();
  let driver = {
    let parker = Arc::clone(&parker);
    std::thread::spawn(move || {
      parker.park(); // must consume the stored permit without sleeping
      tx.send(1).unwrap();
      parker.park(); // no permit left: must genuinely sleep
      tx.send(2).unwrap();
    })
  };

  assert_eq!(
    rx.recv_timeout(Duration::from_secs(5))
      .expect("a stored permit must not be lost"),
    1
  );
  assert!(
    rx.recv_timeout(Duration::from_millis(300)).is_err(),
    "two pre-park wakes must coalesce into one permit (second park must sleep)"
  );
  parker.unpark();
  assert_eq!(
    rx.recv_timeout(Duration::from_secs(5))
      .expect("unpark must wake a sleeping driver"),
    2
  );
  driver.join().unwrap();
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn driver_parker_unrepresentable_timeout_remains_wakeable() {
  use std::sync::mpsc;

  let parker = Arc::new(DriverParker::default());
  assert!(
    Instant::now().checked_add(Duration::MAX).is_none(),
    "Duration::MAX must exercise the unrepresentable-deadline path"
  );
  let (done_tx, done_rx) = mpsc::channel();
  let driver = {
    let parker = Arc::clone(&parker);
    std::thread::spawn(move || {
      done_tx.send(parker.park_timeout(Duration::MAX)).unwrap();
    })
  };
  wait_until("the unbounded timeout driver to sleep", || {
    parker.state.load(Ordering::SeqCst) == PARKER_SLEEPING
  });
  assert!(
    done_rx.recv_timeout(Duration::from_millis(100)).is_err(),
    "an unrepresentable timeout must not expire immediately"
  );

  let unparker = {
    let parker = Arc::clone(&parker);
    std::thread::spawn(move || parker.unpark())
  };
  assert!(
    done_rx
      .recv_timeout(Duration::from_secs(1))
      .expect("an unrepresentable timeout must remain wakeable"),
    "a permit must be reported as a wake"
  );
  unparker.join().unwrap();
  driver.join().unwrap();
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn parked_drivers_wake_one_wakes_exactly_one() {
  // Single-wake behavior: 2 parked drivers + 1 wake -> exactly one wakes, the
  // other stays parked. Targeted wakes must neither wake everyone nor lose
  // the wake.
  use std::sync::mpsc;
  use std::time::Duration;

  let registry = Arc::new(ParkedDrivers::default());
  let (woke_tx, woke_rx) = mpsc::channel();
  let mut drivers = Vec::new();
  for index in 0..2 {
    let registry = Arc::clone(&registry);
    let woke_tx = woke_tx.clone();
    drivers.push(std::thread::spawn(move || {
      let parker = Arc::new(DriverParker::default());
      registry.register(&parker);
      parker.park();
      registry.deregister(&parker);
      woke_tx.send(index).unwrap();
    }));
  }
  wait_until("both drivers registered as parked", || {
    registry.count.load(Ordering::SeqCst) == 2
  });

  assert!(registry.wake_one(), "wake_one must wake a parked driver");
  woke_rx
    .recv_timeout(Duration::from_secs(5))
    .expect("exactly one driver must wake");
  assert!(
    woke_rx.recv_timeout(Duration::from_millis(300)).is_err(),
    "the second driver must stay parked after a single wake_one"
  );
  assert_eq!(
    registry.count.load(Ordering::SeqCst),
    1,
    "one driver must remain registered"
  );

  assert!(
    registry.wake_one(),
    "a second wake_one must wake the remaining driver"
  );
  woke_rx
    .recv_timeout(Duration::from_secs(5))
    .expect("the second driver must wake");
  for driver in drivers {
    driver.join().unwrap();
  }
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn parked_driver_dependency_retirement_drops_waiter_outside_registry_lock() {
  use std::sync::mpsc;

  struct ReenterRegistryOnDrop {
    registry: Arc<ParkedDrivers>,
    dropped: mpsc::Sender<()>,
  }

  #[expect(
    clippy::manual_noop_waker,
    reason = "the test observes the waker payload's Drop"
  )]
  impl std::task::Wake for ReenterRegistryOnDrop {
    fn wake(self: Arc<Self>) {}
  }

  impl Drop for ReenterRegistryOnDrop {
    fn drop(&mut self) {
      let parker = Arc::new(DriverParker::default());
      self.registry.register(&parker);
      self.registry.deregister(&parker);
      self.dropped.send(()).unwrap();
    }
  }

  let registry = Arc::new(ParkedDrivers::default());
  let dependency = Arc::new(TaskDependency::default());
  let (dropped_tx, dropped_rx) = mpsc::channel();
  let waiter = Waker::from(Arc::new(ReenterRegistryOnDrop {
    registry: Arc::clone(&registry),
    dropped: dropped_tx,
  }));
  dependency.register_waiter(&waiter);
  drop(waiter);

  let parker = Arc::new(DriverParker::default());
  registry.register_with_role(&parker, true, Some(Arc::clone(&dependency)));
  drop(dependency);

  let retiring_registry = Arc::clone(&registry);
  let retiring_parker = Arc::clone(&parker);
  let retiring = std::thread::spawn(move || retiring_registry.deregister(&retiring_parker));
  dropped_rx
    .recv_timeout(Duration::from_secs(1))
    .expect("retained dependency waiters must be destroyed after releasing the registry lock");
  retiring.join().unwrap();
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn owner_handoff_dependency_predicate_runs_outside_registry_lock() {
  use std::sync::mpsc;

  let registry = Arc::new(ParkedDrivers::default());
  let owner = BlockingOwnerToken {
    executor_id: u64::MAX - 70,
    frame: u64::MAX - 71,
  };
  let dependency = Arc::new(TaskDependency::default());
  dependency.set_owned(BlockingDependency {
    job: BlockingJobId(u64::MAX - 72),
    owner: Some(owner),
  });
  let parker = Arc::new(DriverParker::default());
  registry.register_with_role(&parker, true, Some(Arc::clone(&dependency)));

  let (predicate_tx, predicate_rx) = mpsc::channel();
  let (release_tx, release_rx) = mpsc::channel();
  let selecting_registry = Arc::clone(&registry);
  let selector = std::thread::spawn(move || {
    DEPENDENCY_PREDICATE_TEST_HOOK.with(|slot| {
      *slot.borrow_mut() = Some(Box::new(move || {
        predicate_tx.send(()).unwrap();
        release_rx.recv().unwrap();
      }));
    });
    selecting_registry.wake_one_owner_dependency(owner)
  });

  predicate_rx
    .recv_timeout(Duration::from_secs(2))
    .expect("owner selection must reach the dependency predicate");
  let registry_was_unlocked = registry.parked.try_lock().is_ok();
  release_tx.send(()).unwrap();
  assert!(
    selector.join().unwrap(),
    "the exact-owner parker must still be selected"
  );

  assert!(
    registry_was_unlocked,
    "owner dependency predicates must not run while the parked-driver registry is locked"
  );
  assert!(parker.consume_permit());
  assert_eq!(parker.take_owner_handoff(), Some(owner));
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn owner_handoff_skips_newer_untagged_dependency() {
  let registry = ParkedDrivers::default();
  let owner = BlockingOwnerToken {
    executor_id: u64::MAX - 1,
    frame: u64::MAX - 2,
  };
  let owned_dependency = Arc::new(TaskDependency::default());
  owned_dependency.set_owned(BlockingDependency {
    job: BlockingJobId(u64::MAX - 3),
    owner: Some(owner),
  });
  let untagged_dependency = Arc::new(TaskDependency::default());
  untagged_dependency.set_owned(BlockingDependency {
    job: BlockingJobId(u64::MAX - 4),
    owner: None,
  });
  let owned = Arc::new(DriverParker::default());
  let untagged = Arc::new(DriverParker::default());

  registry.register_with_role(&owned, true, Some(Arc::clone(&owned_dependency)));
  // Register the unrelated dependency last so an unfiltered LIFO retry
  // would consume the exact owner handoff.
  registry.register_with_role(&untagged, true, Some(Arc::clone(&untagged_dependency)));

  assert!(registry.wake_one_owner_dependency(owner));
  assert!(
    owned.consume_permit(),
    "the exact owner dependency must receive the retry"
  );
  assert!(
    !untagged.consume_permit(),
    "an untagged dependency must not consume an exact owner handoff"
  );
  registry.deregister(&untagged);
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn withdrawn_owner_handoff_rearms_next_same_owner_dependency() {
  let executor = multi_thread_executor(2, None, "withdrawn-owner-handoff");
  let owner = executor.fresh_owner_token();
  let valid_dependency = Arc::new(TaskDependency::default());
  valid_dependency.set_owned(BlockingDependency {
    job: BlockingJobId(u64::MAX - 45),
    owner: Some(owner),
  });
  let withdrawn_dependency = Arc::new(TaskDependency::default());
  withdrawn_dependency.set_owned(BlockingDependency {
    job: BlockingJobId(u64::MAX - 46),
    owner: Some(owner),
  });
  let valid = Arc::new(DriverParker::default());
  let withdrawn = Arc::new(DriverParker::default());

  executor
    .parked_drivers
    .register_with_role(&valid, true, Some(Arc::clone(&valid_dependency)));
  executor.parked_drivers.register_with_role(
    &withdrawn,
    true,
    Some(Arc::clone(&withdrawn_dependency)),
  );
  assert!(executor.parked_drivers.wake_one_owner_dependency(owner));
  withdrawn_dependency.clear();

  assert_eq!(
    executor.service_owner_handoff(&withdrawn, &withdrawn_dependency, true),
    Some(false),
    "a selected dependency withdrawn before retry must forward the owner handoff"
  );
  assert!(
    valid.consume_permit(),
    "the next live same-owner dependency must receive the forwarded wake"
  );
  assert_eq!(
    valid.take_owner_handoff(),
    Some(owner),
    "the forwarded wake must retain the exact owner identity"
  );
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn direct_future_wake_cannot_overtake_owner_handoff_publication() {
  use std::sync::mpsc;

  let executor = multi_thread_executor(2, None, "owner-handoff-publication");
  let owner = executor.fresh_owner_token();
  let fallback_dependency = Arc::new(TaskDependency::default());
  fallback_dependency.set_owned(BlockingDependency {
    job: BlockingJobId(u64::MAX - 47),
    owner: Some(owner),
  });
  let exiting_dependency = Arc::new(TaskDependency::default());
  exiting_dependency.set_owned(BlockingDependency {
    job: BlockingJobId(u64::MAX - 48),
    owner: Some(owner),
  });
  let fallback = Arc::new(DriverParker::default());
  let exiting = Arc::new(DriverParker::default());

  executor.parked_drivers.register_with_role(
    &fallback,
    true,
    Some(Arc::clone(&fallback_dependency)),
  );
  executor
    .parked_drivers
    .register_with_role(&exiting, true, Some(Arc::clone(&exiting_dependency)));

  let (selected_tx, selected_rx) = mpsc::channel();
  let (release_selection_tx, release_selection_rx) = mpsc::channel();
  let selector_executor = Arc::clone(&executor);
  let selector = std::thread::spawn(move || {
    OWNER_HANDOFF_SELECTED_TEST_HOOK.with(|slot| {
      *slot.borrow_mut() = Some(Box::new(move || {
        selected_tx.send(()).unwrap();
        release_selection_rx.recv().unwrap();
      }));
    });
    assert!(
      selector_executor
        .parked_drivers
        .wake_one_owner_dependency(owner)
    );
  });
  selected_rx
    .recv_timeout(Duration::from_secs(2))
    .expect("selection must pause after removing the exact-owner parker");

  let (exited_tx, exited_rx) = mpsc::channel();
  let exiting_executor = Arc::clone(&executor);
  let exiting_driver = Arc::clone(&exiting);
  let driver = std::thread::spawn(move || {
    exiting_driver.park();
    exiting_executor.parked_drivers.deregister(&exiting_driver);
    exiting_executor.forward_owner_handoff(&exiting_driver);
    exited_tx.send(()).unwrap();
  });
  exiting.unpark();
  exited_rx
    .recv_timeout(Duration::from_secs(2))
    .expect("the direct future wake must let the selected driver exit");

  release_selection_tx.send(()).unwrap();
  selector.join().unwrap();
  driver.join().unwrap();

  assert!(
    fallback.consume_permit(),
    "an exiting selected driver must forward the owner handoff to the next dependency"
  );
  assert_eq!(
    fallback.take_owner_handoff(),
    Some(owner),
    "the forwarded handoff must retain the exact owner identity"
  );
}

#[cfg(all(napi_runtime_os_threads, panic = "unwind"))]
#[test]
fn cooperative_panic_forwards_pending_owner_handoff() {
  use std::sync::mpsc;

  struct PanicAfterWake {
    dependency: BlockingDependency,
    first_poll: Option<mpsc::Sender<()>>,
  }

  impl Future for PanicAfterWake {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<()> {
      if let Some(first_poll) = self.first_poll.take() {
        // This shape never retires its publication -- the driver panics
        // instead -- so the returned token is dropped straight away.
        let mut published = PublishedBlockingDependencies::default();
        record_blocking_dependency(&mut published, self.dependency);
        first_poll.send(()).unwrap();
        return Poll::Pending;
      }
      panic!("intentional cooperative driver panic after owner handoff");
    }
  }

  let executor = multi_thread_executor(2, None, "panic-owner-handoff");
  let owner = executor.fresh_owner_token();
  let fallback_dependency = Arc::new(TaskDependency::default());
  fallback_dependency.set_owned(BlockingDependency {
    job: BlockingJobId(u64::MAX - 49),
    owner: Some(owner),
  });
  let fallback = Arc::new(DriverParker::default());
  executor.parked_drivers.register_with_role(
    &fallback,
    true,
    Some(Arc::clone(&fallback_dependency)),
  );

  let (first_poll_tx, first_poll_rx) = mpsc::channel();
  let (panicked_tx, panicked_rx) = mpsc::channel();
  let driver_executor = Arc::clone(&executor);
  let driver = std::thread::spawn(move || {
    let _on_pool = OnPoolWorkerGuard::enter(driver_executor.id);
    let mut future = std::pin::pin!(PanicAfterWake {
      dependency: BlockingDependency {
        job: BlockingJobId(u64::MAX - 50),
        owner: Some(owner)
      },
      first_poll: Some(first_poll_tx),
    });
    let panicked = catch_unwind(AssertUnwindSafe(|| {
      driver_executor.block_on(future.as_mut());
    }))
    .is_err();
    panicked_tx.send(panicked).unwrap();
  });

  first_poll_rx.recv_timeout(Duration::from_secs(2)).unwrap();
  wait_until("the panicking cooperative driver to park", || {
    executor.parked_drivers.count.load(Ordering::SeqCst) == 2
  });
  assert!(
    executor.parked_drivers.wake_one_owner_dependency(owner),
    "the exact owner handoff must select the cooperative driver"
  );
  assert!(
    panicked_rx.recv_timeout(Duration::from_secs(2)).unwrap(),
    "the test future must unwind from its second poll"
  );
  driver.join().unwrap();

  assert!(
    fallback.consume_permit(),
    "panic cleanup must forward the unconsumed owner handoff"
  );
  assert_eq!(
    fallback.take_owner_handoff(),
    Some(owner),
    "panic cleanup must preserve the exact owner identity"
  );
}

#[cfg(all(napi_runtime_os_threads, panic = "unwind"))]
#[test]
fn cooperative_panic_flushes_lifo_slot() {
  struct ScheduleThenPanic {
    executor: Arc<MultiThreadExecutor>,
    ran: Arc<AtomicBool>,
  }

  impl Future for ScheduleThenPanic {
    type Output = ();

    fn poll(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<()> {
      let ran = Arc::clone(&self.ran);
      let scheduler = Arc::clone(&self.executor);
      let (runnable, task) = async_task::spawn(
        async move {
          ran.store(true, Ordering::SeqCst);
        },
        move |runnable| scheduler.schedule(runnable),
      );
      self.executor.schedule(runnable);
      task.detach();
      panic!("intentional cooperative driver panic with a populated LIFO slot");
    }
  }

  let executor = multi_thread_executor(2, None, "panic-lifo-flush");
  executor
    .active_drainers
    .store(executor.max_drainers, Ordering::SeqCst);
  let ran = Arc::new(AtomicBool::new(false));
  let panicked = {
    let _on_pool = OnPoolWorkerGuard::enter(executor.id);
    let mut future = std::pin::pin!(ScheduleThenPanic {
      executor: Arc::clone(&executor),
      ran: Arc::clone(&ran),
    });
    catch_unwind(AssertUnwindSafe(|| {
      executor.block_on(future.as_mut());
    }))
    .is_err()
  };

  assert!(panicked, "the test future must unwind from its first poll");
  assert!(
    executor.pop_lifo_slot().is_none(),
    "panic cleanup must empty the LIFO slot"
  );
  assert_eq!(
    executor.injector.len(),
    1,
    "panic cleanup must move the slot runnable to the shared FIFO"
  );
  assert!(
    executor.run_one(),
    "the flushed runnable must remain executable"
  );
  assert!(ran.load(Ordering::SeqCst));
  executor.active_drainers.store(0, Ordering::SeqCst);
}

#[cfg(all(napi_runtime_os_threads, panic = "unwind"))]
#[test]
fn cooperative_panic_compensates_absorbed_queue_wake() {
  use std::sync::mpsc;

  struct PanicAfterWake {
    first_poll: Option<mpsc::Sender<()>>,
  }

  impl Future for PanicAfterWake {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<()> {
      if let Some(first_poll) = self.first_poll.take() {
        first_poll.send(()).unwrap();
        return Poll::Pending;
      }
      panic!("intentional cooperative driver panic after a queue wake");
    }
  }

  let executor = multi_thread_executor(2, None, "panic-wake-compensation");
  executor
    .active_drainers
    .store(executor.max_drainers, Ordering::SeqCst);
  let fallback = Arc::new(DriverParker::default());
  executor.parked_drivers.register(&fallback);
  let (first_poll_tx, first_poll_rx) = mpsc::channel();
  let (panicked_tx, panicked_rx) = mpsc::channel();
  let driver_executor = Arc::clone(&executor);
  let driver = std::thread::spawn(move || {
    let _on_pool = OnPoolWorkerGuard::enter(driver_executor.id);
    let mut future = std::pin::pin!(PanicAfterWake {
      first_poll: Some(first_poll_tx)
    });
    let panicked = catch_unwind(AssertUnwindSafe(|| {
      driver_executor.block_on(future.as_mut());
    }))
    .is_err();
    panicked_tx.send(panicked).unwrap();
  });

  first_poll_rx.recv_timeout(Duration::from_secs(2)).unwrap();
  wait_until(
    "the panicking cooperative driver to park after the fallback",
    || executor.parked_drivers.count.load(Ordering::SeqCst) == 2,
  );

  let ran = Arc::new(AtomicBool::new(false));
  let ran_task = Arc::clone(&ran);
  let scheduler = Arc::clone(&executor);
  let (runnable, task) = async_task::spawn(
    async move {
      ran_task.store(true, Ordering::SeqCst);
    },
    move |runnable| scheduler.schedule(runnable),
  );
  task.detach();
  executor.metrics.runnable_scheduled();
  executor.push_fifo_raw(runnable);
  assert!(
    executor.parked_drivers.wake_one(),
    "the queued runnable's wake must be absorbed by the cooperative driver"
  );

  assert!(
    panicked_rx.recv_timeout(Duration::from_secs(2)).unwrap(),
    "the test future must unwind after absorbing the queue wake"
  );
  driver.join().unwrap();
  assert!(
    fallback.consume_permit(),
    "panic cleanup must compensate the absorbed queue wake to the fallback driver"
  );
  assert!(
    executor.run_one(),
    "the queued runnable must remain executable"
  );
  assert!(ran.load(Ordering::SeqCst));
  executor.active_drainers.store(0, Ordering::SeqCst);
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn wake_path_wake_one_vs_park_interleaving_loses_no_wakeups() {
  // Targeted-wake stress: N rounds of {producer: publish work,
  // wake_one()} racing {consumer: check work, register, re-check, park} --
  // the exact schedule-vs-park protocol `schedule` and
  // `cooperative_block_on` run. This walks the interleaving at every offset
  // the OS scheduler produces; a single lost wakeup parks the consumer
  // forever with work pending, and the bounded recv_timeout turns that into
  // a loud failure instead of a hung suite. (No loom in this repo; std
  // threads.)
  use std::sync::mpsc;
  use std::time::Duration;

  const ROUNDS: usize = 20_000;

  let (done_tx, done_rx) = mpsc::channel();
  let registry = Arc::new(ParkedDrivers::default());
  let work = Arc::new(AtomicBool::new(false));

  let consumer = {
    let registry = Arc::clone(&registry);
    let work = Arc::clone(&work);
    std::thread::spawn(move || {
      let parker = Arc::new(DriverParker::default());
      for _ in 0..ROUNDS {
        loop {
          if work.swap(false, Ordering::SeqCst) {
            break;
          }
          // The cooperative park protocol: register FIRST, then re-check,
          // then park (see `ParkedDrivers::wake_one`).
          registry.register(&parker);
          if work.load(Ordering::SeqCst) {
            registry.deregister(&parker);
            continue;
          }
          parker.park();
          registry.deregister(&parker);
        }
      }
      done_tx.send(()).unwrap();
    })
  };

  for _ in 0..ROUNDS {
    work.store(true, Ordering::SeqCst);
    // The schedule side: publish work, then wake one parked driver. When
    // wake_one misses (consumer not registered yet), the consumer's
    // post-register re-check must see the work instead.
    let _ = registry.wake_one();
    while work.load(Ordering::SeqCst) {
      std::hint::spin_loop();
    }
  }

  done_rx
    .recv_timeout(Duration::from_secs(30))
    .expect("a wake_one()-side wakeup was lost: the consumer is parked with work pending");
  consumer.join().unwrap();
}
