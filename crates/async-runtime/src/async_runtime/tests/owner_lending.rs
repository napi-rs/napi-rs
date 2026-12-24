use super::*;

#[cfg(napi_runtime_os_threads)]
#[test]
fn multi_thread_hot_runnable_yields_to_exact_blocking_dependency() {
  use std::sync::mpsc;

  struct HotFuture {
    stop: Arc<AtomicBool>,
  }

  impl Future for HotFuture {
    type Output = ();

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
      if self.stop.load(Ordering::SeqCst) {
        Poll::Ready(())
      } else {
        cx.waker().wake_by_ref();
        Poll::Pending
      }
    }
  }

  let options = RuntimeOptions {
    flavor: RuntimeFlavor::MultiThread,
    worker_threads: 1,
    max_blocking_tasks: 1,
    thread_name_prefix: "exact-dependency-fairness".to_string(),
    park_deadline: None,
    drain_linger: DEFAULT_DRAIN_LINGER,
  };
  let executor =
    Arc::new(MultiThreadExecutor::new(&options, Arc::new(RuntimeMetrics::default())).unwrap());
  let stop = Arc::new(AtomicBool::new(false));
  let (queued_tx, queued_rx) = mpsc::channel();
  let (exact_tx, exact_rx) = mpsc::channel();
  let owner_executor = Arc::clone(&executor);
  let owner_stop = Arc::clone(&stop);
  let owner = executor.schedule_blocking(move || {
    let scheduler = Arc::clone(&owner_executor);
    let hot_stop = Arc::clone(&owner_stop);
    let (runnable, hot_task) = async_task::spawn(HotFuture { stop: hot_stop }, move |runnable| {
      scheduler.schedule(runnable);
    });
    owner_executor.schedule(runnable);

    let exact_stop = Arc::clone(&owner_stop);
    let exact = owner_executor.schedule_blocking(move || {
      exact_tx.send(!exact_stop.load(Ordering::SeqCst)).unwrap();
      41usize
    });
    queued_tx.send(()).unwrap();

    let mut value = None;
    {
      let mut future = std::pin::pin!(async {
        value = Some(exact.await.unwrap());
        hot_task.await;
      });
      assert_eq!(
        owner_executor.block_on(future.as_mut()),
        BlockOnOutcome::Completed
      );
    }
    value.unwrap()
  });

  queued_rx
    .recv_timeout(Duration::from_secs(2))
    .expect("the exact dependency must be queued behind the saturated owner");
  let exact_before_stop = exact_rx.recv_timeout(Duration::from_secs(2)).ok();
  stop.store(true, Ordering::SeqCst);
  assert_eq!(futures::executor::block_on(owner).unwrap(), 41);
  let exact_before_stop = exact_before_stop.or_else(|| exact_rx.try_recv().ok());
  assert_eq!(
    exact_before_stop,
    Some(true),
    "a hot local runnable must yield to the exact dependency before it is stopped"
  );
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn multi_thread_exact_dependency_precedes_last_slot_fifo_admission() {
  use std::sync::mpsc;

  struct BlockingPoll {
    started: Option<mpsc::Sender<()>>,
    released: Arc<(Mutex<bool>, Condvar)>,
  }

  impl Future for BlockingPoll {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<()> {
      if let Some(started) = self.started.take() {
        started.send(()).unwrap();
      }
      let (released, changed) = &*self.released;
      let mut released = released
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
      while !*released {
        released = changed
          .wait(released)
          .unwrap_or_else(std::sync::PoisonError::into_inner);
      }
      Poll::Ready(())
    }
  }

  let options = RuntimeOptions {
    flavor: RuntimeFlavor::MultiThread,
    worker_threads: 3,
    max_blocking_tasks: 2,
    thread_name_prefix: "exact-before-last-slot".to_string(),
    park_deadline: None,
    drain_linger: DEFAULT_DRAIN_LINGER,
  };
  let executor =
    Arc::new(MultiThreadExecutor::new(&options, Arc::new(RuntimeMetrics::default())).unwrap());

  let released = Arc::new((Mutex::new(false), Condvar::new()));
  let (blocker_started_tx, blocker_started_rx) = mpsc::channel();
  let mut blockers = Vec::new();
  for _ in 0..2 {
    let scheduler = Arc::clone(&executor);
    let blocker_released = Arc::clone(&released);
    let started = blocker_started_tx.clone();
    let (runnable, task) = async_task::spawn(
      BlockingPoll {
        started: Some(started),
        released: blocker_released,
      },
      move |runnable| scheduler.schedule(runnable),
    );
    executor.schedule(runnable);
    blockers.push(task);
  }
  drop(blocker_started_tx);
  for _ in 0..2 {
    blocker_started_rx
      .recv_timeout(Duration::from_secs(2))
      .expect("two workers must be gated before the owner starts");
  }

  let dependency_started = Arc::new(AtomicBool::new(false));
  let owner_executor = Arc::clone(&executor);
  let owner_dependency_started = Arc::clone(&dependency_started);
  let (unrelated_observed_tx, unrelated_observed_rx) = mpsc::channel();
  let dependency_signal = Arc::new((Mutex::new(false), Condvar::new()));
  let owner_signal = Arc::clone(&dependency_signal);
  let owner = executor.schedule_blocking(move || {
    let unrelated_signal = Arc::clone(&owner_signal);
    let unrelated_started = Arc::clone(&owner_dependency_started);
    let unrelated = owner_executor.schedule_blocking(move || {
      let observed = unrelated_started.load(Ordering::SeqCst);
      unrelated_observed_tx.send(observed).unwrap();
      let (ready, changed) = &*unrelated_signal;
      let mut ready = ready
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
      while !*ready {
        ready = changed
          .wait(ready)
          .unwrap_or_else(std::sync::PoisonError::into_inner);
      }
    });

    let exact_signal = Arc::clone(&owner_signal);
    let exact_started = Arc::clone(&owner_dependency_started);
    let exact = owner_executor.schedule_blocking(move || {
      exact_started.store(true, Ordering::SeqCst);
      let (ready, changed) = &*exact_signal;
      *ready
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = true;
      changed.notify_all();
      41usize
    });

    let mut output = None;
    {
      let mut future = std::pin::pin!(async {
        output = Some(exact.await.unwrap());
        unrelated.await.unwrap();
      });
      assert_eq!(
        owner_executor.block_on(future.as_mut()),
        BlockOnOutcome::Completed
      );
    }
    output.unwrap()
  });

  let (owner_done_tx, owner_done_rx) = mpsc::channel();
  let owner_waiter = std::thread::spawn(move || {
    owner_done_tx
      .send(futures::executor::block_on(owner))
      .unwrap();
  });
  let (completed_while_gated, owner_result) =
    match owner_done_rx.recv_timeout(Duration::from_secs(2)) {
      Ok(result) => (true, result),
      Err(_) => {
        // Let a broken implementation recover so the regression fails
        // deterministically instead of leaving blocked Rayon workers behind.
        let (released, changed) = &*released;
        *released
          .lock()
          .unwrap_or_else(std::sync::PoisonError::into_inner) = true;
        changed.notify_all();
        (
          false,
          owner_done_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("releasing the other workers must let the broken ordering recover"),
        )
      }
    };
  let unrelated_observed = unrelated_observed_rx
    .recv_timeout(Duration::from_secs(2))
    .expect("the unrelated FIFO job must eventually run");

  {
    let (released, changed) = &*released;
    *released
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner) = true;
    changed.notify_all();
  }
  owner_waiter.join().unwrap();
  for blocker in blockers {
    futures::executor::block_on(blocker);
  }
  executor.begin_shutdown();
  executor.wait_until_scheduler_idle();

  assert!(
    completed_while_gated,
    "the exact dependency must complete while unrelated workers remain gated"
  );
  assert_eq!(owner_result.unwrap(), 41);
  assert!(
    unrelated_observed,
    "the exact dependency must signal before unrelated FIFO admission consumes the last slot"
  );
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn blocking_saturation_preserves_a_runnable_execution_lane() {
  use std::{sync::mpsc, time::Duration};

  let options = RuntimeOptions {
    flavor: RuntimeFlavor::MultiThread,
    worker_threads: 2,
    max_blocking_tasks: 2,
    thread_name_prefix: "blocking-reserve".to_string(),
    park_deadline: None,
    drain_linger: DEFAULT_DRAIN_LINGER,
  }
  .validate()
  .expect("production options must reserve a runnable lane");
  assert_eq!((options.worker_threads, options.max_blocking_tasks), (2, 1));
  let executor =
    Arc::new(MultiThreadExecutor::new(&options, Arc::new(RuntimeMetrics::default())).unwrap());
  let (release_tx, release_rx) = mpsc::channel();
  let (started_tx, started_rx) = mpsc::channel();
  let first = executor.schedule_blocking(move || {
    started_tx.send(()).unwrap();
    release_rx.recv().unwrap();
  });
  started_rx.recv_timeout(Duration::from_secs(1)).unwrap();

  let (queued_tx, queued_rx) = mpsc::channel();
  let second = executor.schedule_blocking(move || {
    queued_tx.send(()).unwrap();
  });
  assert!(
    queued_rx.try_recv().is_err(),
    "the second blocking job must remain queued while the sole blocking slot is occupied"
  );

  let (runnable_tx, runnable_rx) = mpsc::sync_channel(1);
  let scheduler = Arc::clone(&executor);
  let (runnable, task) = async_task::spawn(
    async move {
      runnable_tx.send(()).unwrap();
    },
    move |r| scheduler.schedule(r),
  );
  task.detach();
  executor.schedule(runnable);
  runnable_rx
    .recv_timeout(Duration::from_secs(1))
    .expect("all admitted blocking jobs consumed the scheduler's runnable execution capacity");

  release_tx.send(()).unwrap();
  futures::executor::block_on(first).unwrap();
  futures::executor::block_on(second).unwrap();
  queued_rx
    .recv_timeout(Duration::from_secs(1))
    .expect("queued blocking work must run after the occupied slot is released");
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn multi_thread_nested_spawn_blocking_does_not_deadlock_when_saturated() {
  // Saturated nested-blocking invariant: a blocking closure re-enters
  // `block_on` and awaits another `spawn_blocking` while
  // `max_blocking_tasks` is already saturated by the outer blocking jobs.
  // The driver must not park while still holding its blocking slot, because
  // the inner job would then have no capacity to run.
  use std::sync::{Barrier, mpsc};
  use std::time::Duration;

  let (done_tx, done_rx) = mpsc::channel();
  let runner = std::thread::spawn(move || {
    let metrics = Arc::new(RuntimeMetrics::default());
    let options = RuntimeOptions {
      flavor: RuntimeFlavor::MultiThread,
      worker_threads: 2,
      max_blocking_tasks: 2,
      thread_name_prefix: "rd1-nested-blk".to_string(),
      park_deadline: None,
      drain_linger: DEFAULT_DRAIN_LINGER,
    };
    let executor = Arc::new(MultiThreadExecutor::new(&options, metrics).unwrap());

    let outer_count = 2usize; // saturates max_blocking_tasks
    let barrier = Arc::new(Barrier::new(outer_count));

    let mut handles = Vec::new();
    for _ in 0..outer_count {
      let exec = Arc::clone(&executor);
      let barrier = Arc::clone(&barrier);
      let handle = executor.schedule_blocking(move || {
        // Both outer blocking jobs hold a slot before either nests.
        barrier.wait();
        let inner_exec = Arc::clone(&exec);
        let mut value = 0usize;
        {
          let mut inner = std::pin::pin!(async {
            value = inner_exec.schedule_blocking(|| 5usize).await.unwrap();
          });
          exec.block_on(inner.as_mut());
        }
        value
      });
      handles.push(handle);
    }

    for handle in handles {
      assert_eq!(futures::executor::block_on(handle).unwrap(), 5usize);
    }
    let _ = done_tx.send(());
  });

  match done_rx.recv_timeout(Duration::from_secs(10)) {
    Ok(()) => runner.join().unwrap(),
    Err(error) => panic!("nested spawn_blocking deadlocked at blocking capacity ({error})"),
  }
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn scheduler_unclaimed_worker_cannot_infer_sole_blocking_owner() {
  let executor = multi_thread_executor(2, None, "no-owner-cardinality-inference");
  let owner = executor.fresh_owner_token();
  let _active_owner = ActiveBlockingOwnerGuard::enter(&executor.active_blocking_owners, owner);
  let job = BlockingJobId(u64::MAX - 5);
  let dependency = TaskDependency::default();
  dependency.set_owned(BlockingDependency { job, owner: None });
  let ran = Arc::new(AtomicBool::new(false));
  let job_ran = Arc::clone(&ran);
  executor
    .blocking_queue
    .lock()
    .unwrap()
    .push(QueuedBlocking {
      id: job,
      run: Box::new(move || job_ran.store(true, Ordering::SeqCst)),
    });

  assert_eq!(BLOCKING_OWNER.with(std::cell::Cell::get), None);
  assert!(
    !executor.try_owned_blocking_over_cap(&dependency),
    "an untagged worker must not infer ancestry from a sole active owner"
  );
  assert!(!ran.load(Ordering::SeqCst));
  assert!(
    executor
      .blocking_queue
      .lock()
      .unwrap()
      .jobs
      .contains_key(&job),
    "rejected owner inference must leave the exact job queued"
  );
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn owner_lending_is_exact_frame_scoped_with_two_saturated_owners() {
  use std::sync::{Barrier, mpsc};

  let options = RuntimeOptions {
    flavor: RuntimeFlavor::MultiThread,
    worker_threads: 2,
    max_blocking_tasks: 2,
    thread_name_prefix: "exact-owner-frame".to_string(),
    park_deadline: None,
    drain_linger: DEFAULT_DRAIN_LINGER,
  };
  let executor =
    Arc::new(MultiThreadExecutor::new(&options, Arc::new(RuntimeMetrics::default())).unwrap());
  let owners_saturated = Arc::new(Barrier::new(3));
  let (dependency_queued_tx, dependency_queued_rx) = mpsc::channel();
  let begin_lending = Arc::new(Barrier::new(3));
  let release_dependencies = Arc::new(Barrier::new(3));
  let (dependency_started_tx, dependency_started_rx) = mpsc::channel();
  let mut owners = Vec::new();

  for owner_index in 0..2 {
    let owner_executor = Arc::clone(&executor);
    let owners_saturated = Arc::clone(&owners_saturated);
    let dependency_queued_tx = dependency_queued_tx.clone();
    let begin_lending = Arc::clone(&begin_lending);
    let release_dependencies = Arc::clone(&release_dependencies);
    let dependency_started_tx = dependency_started_tx.clone();
    owners.push(executor.schedule_blocking(move || {
      let owner_thread = std::thread::current().id();
      owners_saturated.wait();
      let child_started = dependency_started_tx.clone();
      let child_release = Arc::clone(&release_dependencies);
      let child = owner_executor.schedule_blocking(move || {
        assert_eq!(
          std::thread::current().id(),
          owner_thread,
          "an owner frame must execute only its own exact dependency on its lent lane"
        );
        child_started.send(owner_index).unwrap();
        child_release.wait();
        owner_index
      });
      dependency_queued_tx.send(()).unwrap();
      begin_lending.wait();

      let mut result = None;
      {
        let mut future = std::pin::pin!(async {
          result = Some(child.await.unwrap());
        });
        assert_eq!(
          owner_executor.block_on(future.as_mut()),
          BlockOnOutcome::Completed
        );
      }
      result.unwrap()
    }));
  }
  drop(dependency_queued_tx);
  drop(dependency_started_tx);
  owners_saturated.wait();

  for _ in 0..2 {
    dependency_queued_rx
      .recv_timeout(Duration::from_secs(2))
      .expect("both owner-scoped dependencies must be queued while the cap is saturated");
  }
  let (unrelated_tx, unrelated_rx) = mpsc::channel();
  let unrelated = executor.schedule_blocking(move || unrelated_tx.send(()).unwrap());
  begin_lending.wait();

  let mut started = Vec::new();
  for _ in 0..2 {
    started.push(
      dependency_started_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("each owner must service its own exact dependency"),
    );
  }
  started.sort_unstable();
  assert_eq!(started, vec![0, 1]);
  assert!(
    unrelated_rx.try_recv().is_err(),
    "a later unrelated blocking job must remain queued while both exact owner lanes are lent"
  );

  release_dependencies.wait();
  for (owner_index, owner) in owners.into_iter().enumerate() {
    assert_eq!(futures::executor::block_on(owner).unwrap(), owner_index);
  }
  unrelated_rx
    .recv_timeout(Duration::from_secs(2))
    .expect("the unrelated job must run after an owner releases a counted lane");
  futures::executor::block_on(unrelated).unwrap();
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn parked_unrelated_rayon_worker_cannot_block_later_lending_or_idle() {
  use std::sync::{Mutex, mpsc};

  const DEPENDENCY_COUNT: usize = 4;

  let options = RuntimeOptions {
    flavor: RuntimeFlavor::MultiThread,
    worker_threads: 3,
    max_blocking_tasks: 1,
    thread_name_prefix: "parked-unrelated-worker".to_string(),
    park_deadline: None,
    drain_linger: DEFAULT_DRAIN_LINGER,
  };
  let executor =
    Arc::new(MultiThreadExecutor::new(&options, Arc::new(RuntimeMetrics::default())).unwrap());
  let (parked_tx, parked_rx) = mpsc::channel();
  let (release_parked_tx, release_parked_rx) = mpsc::channel();
  executor.pool.spawn(move || {
    parked_tx.send(()).unwrap();
    release_parked_rx.recv().unwrap();
  });
  parked_rx
    .recv_timeout(Duration::from_secs(2))
    .expect("the unrelated Rayon worker must remain occupied");

  let owner_executor = Arc::clone(&executor);
  let owner = executor.schedule_blocking(move || {
    let owner = BLOCKING_OWNER
      .with(std::cell::Cell::get)
      .expect("the blocking closure must carry its exact owner frame");
    let (descendant_started_tx, descendant_started_rx) = mpsc::sync_channel(0);
    let results = Arc::new(Mutex::new(Vec::new()));
    let descendant_results = Arc::clone(&results);
    let descendant_executor = Arc::clone(&owner_executor);
    rayon::scope(move |scope| {
      scope.spawn(move |_| {
        assert_eq!(
          BLOCKING_OWNER.with(std::cell::Cell::get),
          None,
          "the parked owner must force its descendant onto the remaining worker"
        );
        let _owner = BlockingOwnerGuard::enter(Some(owner));
        descendant_started_tx.send(()).unwrap();
        for value in 0..DEPENDENCY_COUNT {
          let handle = descendant_executor.schedule_blocking(move || value);
          let mut result = None;
          {
            let mut future = std::pin::pin!(async {
              result = Some(handle.await.unwrap());
            });
            assert_eq!(
              descendant_executor.block_on(future.as_mut()),
              BlockOnOutcome::Completed
            );
          }
          descendant_results.lock().unwrap().push(result.unwrap());
        }
      });
      descendant_started_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("the nested descendant must start on the only unoccupied worker");
    });
    Arc::try_unwrap(results).unwrap().into_inner().unwrap()
  });

  assert_eq!(
    futures::executor::block_on(owner).unwrap(),
    (0..DEPENDENCY_COUNT).collect::<Vec<_>>()
  );

  let (idle_tx, idle_rx) = mpsc::channel();
  let idle_executor = Arc::clone(&executor);
  let idle_waiter = std::thread::spawn(move || {
    idle_executor.begin_shutdown();
    idle_executor.wait_until_scheduler_idle();
    idle_tx.send(()).unwrap();
  });
  idle_rx
    .recv_timeout(Duration::from_secs(2))
    .expect("an unrelated parked worker must not retain owner-probe idle accounting");

  release_parked_tx.send(()).unwrap();
  idle_waiter.join().unwrap();
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn same_owner_lending_rearms_one_parked_dependency_per_completion() {
  use std::sync::{Condvar, Mutex, mpsc};

  let options = RuntimeOptions {
    flavor: RuntimeFlavor::MultiThread,
    worker_threads: 3,
    max_blocking_tasks: 1,
    thread_name_prefix: "same-owner-rearm".to_string(),
    park_deadline: None,
    drain_linger: DEFAULT_DRAIN_LINGER,
  };
  let executor =
    Arc::new(MultiThreadExecutor::new(&options, Arc::new(RuntimeMetrics::default())).unwrap());
  let releases = Arc::new((Mutex::new([false; 2]), Condvar::new()));
  let (job_started_tx, job_started_rx) = mpsc::channel();
  let owner_executor = Arc::clone(&executor);
  let owner_releases = Arc::clone(&releases);
  let owner = executor.schedule_blocking(move || {
    let owner = BLOCKING_OWNER
      .with(std::cell::Cell::get)
      .expect("the blocking closure must carry its exact owner frame");
    let (descendant_ready_tx, descendant_ready_rx) = mpsc::channel();
    let results = Arc::new(Mutex::new(Vec::new()));
    let scope_results = Arc::clone(&results);
    rayon::scope(move |scope| {
      for index in 0..2 {
        let descendant_ready_tx = descendant_ready_tx.clone();
        let descendant_executor = Arc::clone(&owner_executor);
        let descendant_results = Arc::clone(&scope_results);
        let job_started_tx = job_started_tx.clone();
        let releases = Arc::clone(&owner_releases);
        scope.spawn(move |_| {
          assert_eq!(BLOCKING_OWNER.with(std::cell::Cell::get), None);
          let _owner = BlockingOwnerGuard::enter(Some(owner));
          descendant_ready_tx.send(()).unwrap();
          let handle = descendant_executor.schedule_blocking(move || {
            job_started_tx.send(index).unwrap();
            let (released, changed) = &*releases;
            let mut state = released.lock().unwrap();
            while !state[index] {
              state = changed.wait(state).unwrap();
            }
            index
          });
          let mut result = None;
          {
            let mut future = std::pin::pin!(async {
              result = Some(handle.await.unwrap());
            });
            assert_eq!(
              descendant_executor.block_on(future.as_mut()),
              BlockOnOutcome::Completed
            );
          }
          descendant_results.lock().unwrap().push(result.unwrap());
        });
      }
      drop(descendant_ready_tx);
      for _ in 0..2 {
        descendant_ready_rx
          .recv_timeout(Duration::from_secs(2))
          .expect("both descendants must be stolen before the owner leaves its Rayon scope");
      }
    });
    Arc::try_unwrap(results).unwrap().into_inner().unwrap()
  });

  let first = job_started_rx
    .recv_timeout(Duration::from_secs(2))
    .expect("one exact dependency must borrow the owner lane");
  assert!(
    job_started_rx
      .recv_timeout(Duration::from_millis(100))
      .is_err(),
    "one owner frame must not service two dependencies concurrently"
  );
  let unrelated_parker = Arc::new(DriverParker::default());
  executor
    .parked_drivers
    .register_with_role(&unrelated_parker, true, None);
  {
    let (released, changed) = &*releases;
    released.lock().unwrap()[first] = true;
    changed.notify_all();
  }

  let second = job_started_rx
    .recv_timeout(Duration::from_secs(2))
    .expect("completion must rearm one parked same-owner dependency");
  assert_ne!(second, first);
  assert!(
    !unrelated_parker.consume_permit(),
    "the bounded owner handoff must skip a newer parked driver with no live owner dependency"
  );
  executor.parked_drivers.deregister(&unrelated_parker);
  {
    let (released, changed) = &*releases;
    released.lock().unwrap()[second] = true;
    changed.notify_all();
  }

  let mut results = futures::executor::block_on(owner).unwrap();
  results.sort_unstable();
  assert_eq!(results, vec![0, 1]);
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn failed_exact_claim_rearms_parked_same_owner_dependency() {
  let executor = multi_thread_executor(2, None, "failed-claim-owner-handoff");
  let owner = executor.fresh_owner_token();
  let _active_owner = ActiveBlockingOwnerGuard::enter(&executor.active_blocking_owners, owner);
  let failed_dependency = Arc::new(TaskDependency::default());
  failed_dependency.set_owned(BlockingDependency {
    job: BlockingJobId(u64::MAX - 21),
    owner: Some(owner),
  });
  let parked_dependency = Arc::new(TaskDependency::default());
  parked_dependency.set_owned(BlockingDependency {
    job: BlockingJobId(u64::MAX - 22),
    owner: Some(owner),
  });
  let parker = Arc::new(DriverParker::default());

  let queue = executor.blocking_queue.lock().unwrap();
  let claimant_executor = Arc::clone(&executor);
  let claimant_dependency = Arc::clone(&failed_dependency);
  let claimant = std::thread::spawn(move || {
    let _owner = BlockingOwnerGuard::enter(Some(owner));
    claimant_executor.try_owned_blocking_over_cap(&claimant_dependency)
  });
  wait_until("the failed claimant to reserve the owner lane", || {
    !executor.active_blocking_owners.is_available(owner)
  });
  executor
    .parked_drivers
    .register_with_role(&parker, true, Some(Arc::clone(&parked_dependency)));
  failed_dependency.clear();
  drop(queue);

  assert!(
    !claimant.join().unwrap(),
    "the cancelled dependency must not execute"
  );
  assert!(
    parker.consume_permit(),
    "releasing a failed exact claim must hand the owner lane to another parked dependency"
  );
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn exact_owner_lending_does_not_start_blocking_after_stop() {
  use std::sync::mpsc;

  let options = RuntimeOptions {
    flavor: RuntimeFlavor::MultiThread,
    worker_threads: 2,
    max_blocking_tasks: 1,
    thread_name_prefix: "stopped-exact-owner".to_string(),
    park_deadline: None,
    drain_linger: DEFAULT_DRAIN_LINGER,
  };
  let executor =
    Arc::new(MultiThreadExecutor::new(&options, Arc::new(RuntimeMetrics::default())).unwrap());
  let ran = Arc::new(AtomicBool::new(false));
  let (claim_entered_tx, claim_entered_rx) = mpsc::channel();
  let (release_claim_tx, release_claim_rx) = mpsc::channel();
  let owner_executor = Arc::clone(&executor);
  let child_ran = Arc::clone(&ran);
  let owner = executor.schedule_blocking(move || {
    BEFORE_OWNED_BLOCKING_QUEUE_CLAIM_TEST_HOOK.with(|slot| {
      *slot.borrow_mut() = Some(Box::new(move || {
        claim_entered_tx.send(()).unwrap();
        release_claim_rx.recv().unwrap();
      }));
    });
    let child = owner_executor.schedule_blocking(move || {
      child_ran.store(true, Ordering::SeqCst);
    });
    let mut future = std::pin::pin!(async move {
      let _ = child.await;
    });
    owner_executor.block_on(future.as_mut())
  });

  claim_entered_rx
    .recv_timeout(Duration::from_secs(2))
    .expect("the cooperative driver must pause before the exact-owner queue claim");
  assert_eq!(
    executor.blocking_queue.lock().unwrap().jobs.len(),
    1,
    "the exact dependency must remain queued before stop publication"
  );

  // Pin the reported race: the cooperative driver already passed its loop's
  // stop check, then shutdown publishes stop before the exact queue claim.
  executor.stop.begin_shutdown();
  release_claim_tx.send(()).unwrap();

  assert_eq!(
    futures::executor::block_on(owner).unwrap(),
    BlockOnOutcome::Stopped,
    "the cooperative driver must stop instead of executing its queued dependency"
  );
  assert!(
    !ran.load(Ordering::SeqCst),
    "exact-owner lending started blocking work after stop"
  );
  assert_eq!(
    executor.blocking_queue.lock().unwrap().jobs.len(),
    1,
    "the stopped exact-owner claim must leave the queued job for shutdown cancellation"
  );

  executor.begin_shutdown();
  executor.wait_until_scheduler_idle();
  assert!(executor.blocking_queue.lock().unwrap().is_empty());
  assert!(!ran.load(Ordering::SeqCst));
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn exact_owner_lending_attempts_scale_linearly_with_topology() {
  const DEPENDENCY_COUNT: usize = 1024;

  let options = RuntimeOptions {
    flavor: RuntimeFlavor::MultiThread,
    worker_threads: 2,
    max_blocking_tasks: 1,
    thread_name_prefix: "linear-owner-lending".to_string(),
    park_deadline: None,
    drain_linger: DEFAULT_DRAIN_LINGER,
  };
  let executor =
    Arc::new(MultiThreadExecutor::new(&options, Arc::new(RuntimeMetrics::default())).unwrap());
  let completed = Arc::new(AtomicUsize::new(0));

  for index in 0..DEPENDENCY_COUNT {
    let owner = executor.fresh_owner_token();
    let _active_owner = ActiveBlockingOwnerGuard::enter(&executor.active_blocking_owners, owner);
    let dependency = TaskDependency::new(u64::MAX, Some(owner));
    let blocking = BlockingDependency {
      job: BlockingJobId(u64::MAX - index as u64),
      owner: Some(owner),
    };
    dependency.set_owned(blocking);
    let completed = Arc::clone(&completed);
    executor
      .blocking_queue
      .lock()
      .unwrap()
      .push(QueuedBlocking {
        id: blocking.job,
        run: Box::new(move || {
          completed.fetch_add(1, Ordering::SeqCst);
        }),
      });

    let _owner = BlockingOwnerGuard::enter(Some(owner));
    assert!(executor.try_owned_blocking_over_cap(&dependency));
  }

  assert_eq!(completed.load(Ordering::SeqCst), DEPENDENCY_COUNT);
  assert_eq!(
    executor.owner_lending_attempts.load(Ordering::Relaxed),
    DEPENDENCY_COUNT,
    "targeted lending must perform one O(1) claim attempt per exact dependency"
  );
  let queue = executor.blocking_queue.lock().unwrap();
  assert!(queue.is_empty());
  assert_eq!(queue.head, None);
  assert_eq!(queue.tail, None);
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn one_dependency_interspersed_owner_publications_stays_linear() {
  const PUBLICATION_COUNT: usize = 1024;

  let executor = multi_thread_executor(2, None, "linear-publication-lending");
  let owner = executor.fresh_owner_token();
  let wrong_owner = executor.fresh_owner_token();
  let dependency = TaskDependency::new(u64::MAX, Some(owner));
  let completed = Arc::new(AtomicUsize::new(0));
  for index in 0..PUBLICATION_COUNT {
    let cancelled_source = TaskDependency::default();
    cancelled_source.set_owned(BlockingDependency {
      job: BlockingJobId(u64::MAX - 100_000 - index as u64),
      owner: Some(owner),
    });
    dependency.set_borrowed(
      &cancelled_source
        .get()
        .expect("the source publication must initially be live"),
    );
    cancelled_source.clear();

    dependency.set_owned(BlockingDependency {
      job: BlockingJobId(u64::MAX - 200_000 - index as u64),
      owner: Some(wrong_owner),
    });
    let blocking = BlockingDependency {
      job: BlockingJobId(u64::MAX - 1_000 - index as u64),
      owner: Some(owner),
    };
    dependency.set_owned(blocking);
    let completed = Arc::clone(&completed);
    executor
      .blocking_queue
      .lock()
      .unwrap()
      .push(QueuedBlocking {
        id: blocking.job,
        run: Box::new(move || {
          completed.fetch_add(1, Ordering::SeqCst);
        }),
      });
  }
  dependency.reset_entry_visits();

  let _active_owner = ActiveBlockingOwnerGuard::enter(&executor.active_blocking_owners, owner);
  let _owner = BlockingOwnerGuard::enter(Some(owner));
  for _ in 0..PUBLICATION_COUNT {
    assert!(
      dependency.has_live_owner_dependency(owner, OwnerDependencyMode::Exact),
      "the owner-handoff predicate must find the next exact publication"
    );
    assert!(
      dependency.has_live_owner_dependency(owner, OwnerDependencyMode::Available),
      "the park-availability predicate must find the next serviceable publication"
    );
    assert!(executor.try_owned_blocking_over_cap(&dependency));
  }

  assert_eq!(completed.load(Ordering::SeqCst), PUBLICATION_COUNT);
  assert!(
    !dependency.has_live_owner_dependency(owner, OwnerDependencyMode::Exact),
    "wrong-owner publications must not satisfy an exact handoff"
  );
  assert!(
    !dependency.has_live_owner_dependency(owner, OwnerDependencyMode::Available),
    "wrong-owner publications must not make the owner's lane appear serviceable"
  );
  assert!(
    dependency.entry_visits() <= PUBLICATION_COUNT * 9 + 8,
    "selection, handoff/availability predicates, stale retirement, and claims must visit O(n) entries across n publications, visits={}",
    dependency.entry_visits()
  );
  assert!(executor.blocking_queue.lock().unwrap().is_empty());
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn binding_unowned_dependency_updates_exact_owner_predicate() {
  let owner = BlockingOwnerToken {
    executor_id: u64::MAX - 200,
    frame: u64::MAX - 201,
  };
  let dependency = TaskDependency::default();
  let blocking = BlockingDependency {
    job: BlockingJobId(u64::MAX - 202),
    owner: None,
  };
  dependency.set_owned(blocking);

  assert!(
    !dependency.has_live_owner_dependency(owner, OwnerDependencyMode::Exact),
    "an unowned publication must not satisfy an exact owner handoff"
  );
  assert!(
    dependency.has_live_owner_dependency(owner, OwnerDependencyMode::Available),
    "an unowned publication is available to the ambient owner"
  );

  let selected = dependency
    .select_for_owner(owner)
    .expect("the owner must bind the unowned publication");
  assert_eq!(selected.publication.dependency.owner, Some(owner));
  assert!(
    dependency.has_live_owner_dependency(owner, OwnerDependencyMode::Exact),
    "binding must immediately publish the entry to exact-owner predicates"
  );
  assert!(dependency.try_claim(&selected));
  assert!(!dependency.has_live_owner_dependency(owner, OwnerDependencyMode::Exact));
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn owner_selection_preserves_unowned_and_exact_publication_order() {
  let owner = BlockingOwnerToken {
    executor_id: u64::MAX - 210,
    frame: u64::MAX - 211,
  };
  let dependency = TaskDependency::default();
  let first = BlockingDependency {
    job: BlockingJobId(u64::MAX - 212),
    owner: None,
  };
  let second = BlockingDependency {
    job: BlockingJobId(u64::MAX - 213),
    owner: Some(owner),
  };
  dependency.set_owned(first);
  dependency.set_owned(second);

  let selected = dependency
    .select_for_owner(owner)
    .expect("the first publication must be found");
  assert_eq!(
    selected.publication.dependency,
    BlockingDependency {
      owner: Some(owner),
      ..first
    }
  );
  assert!(dependency.try_claim(&selected));

  let selected = dependency
    .select_for_owner(owner)
    .expect("the second publication must remain eligible");
  assert_eq!(selected.publication.dependency, second);
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn blocking_queue_exact_removal_reclaims_fifo_links() {
  const JOB_COUNT: u64 = 4096;

  let mut queue = BlockingQueue {
    closed: false,
    head: None,
    tail: None,
    jobs: FxHashMap::default(),
  };
  for id in 1..=JOB_COUNT {
    queue.push(QueuedBlocking {
      id: BlockingJobId(id),
      run: Box::new(|| {}),
    });
  }
  for id in (2..=JOB_COUNT).step_by(2) {
    drop(
      queue
        .remove(BlockingJobId(id))
        .expect("even job must remain indexed"),
    );
  }
  for id in (1..=JOB_COUNT).step_by(2) {
    drop(
      queue
        .remove(BlockingJobId(id))
        .expect("odd job must remain indexed"),
    );
  }
  assert!(queue.jobs.is_empty());
  assert_eq!(queue.head, None);
  assert_eq!(queue.tail, None);

  let order = Arc::new(Mutex::new(Vec::new()));
  for id in 1..=3 {
    let order = Arc::clone(&order);
    queue.push(QueuedBlocking {
      id: BlockingJobId(id),
      run: Box::new(move || order.lock().unwrap().push(id)),
    });
  }
  drop(
    queue
      .remove(BlockingJobId(2))
      .expect("middle job must be removable"),
  );
  queue.pop_front().expect("FIFO head must remain linked")();
  queue.pop_front().expect("FIFO tail must remain linked")();
  assert!(queue.pop_front().is_none());
  assert_eq!(*order.lock().unwrap(), vec![1, 3]);
  assert_eq!(queue.head, None);
  assert_eq!(queue.tail, None);
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn dependency_lending_keeps_public_blocking_metrics_within_cap() {
  if run_in_subprocess(
    dependency_lending_keeps_public_blocking_metrics_within_cap,
    "dependency lending must preserve the public blocking-cap metric invariant",
  ) {
    configure(RuntimeOptions {
      flavor: RuntimeFlavor::MultiThread,
      worker_threads: 2,
      max_blocking_tasks: 1,
      thread_name_prefix: "dependency-lending-metrics".to_string(),
      park_deadline: None,
      drain_linger: DEFAULT_DRAIN_LINGER,
    })
    .unwrap();

    let outer = spawn_blocking(|| {
      let inner = spawn_blocking(|| 42usize);
      block_on(inner).unwrap()
    });
    assert_eq!(block_on(outer).unwrap(), 42);

    // Result delivery wakes the joiner from inside the blocking closure,
    // immediately before the scheduler-owned metrics guard retires. Use
    // shutdown quiescence before sampling completed/live counters so this
    // test does not race that final bookkeeping.
    shutdown().unwrap();
    let snapshot = metrics();
    assert_eq!(snapshot.blocking_tasks_started, 2);
    assert_eq!(snapshot.blocking_tasks_completed, 2);
    assert_eq!(snapshot.active_blocking_tasks, 0);
    assert_eq!(
      snapshot.max_active_blocking_tasks, snapshot.max_blocking_tasks as u64,
      "dependency lending reuses the owner's admitted lane instead of increasing the active gauge"
    );
  }
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn nested_blocking_runs_exact_awaited_job_before_same_owner_sibling() {
  use std::sync::mpsc;

  let (done_tx, done_rx) = mpsc::channel();
  let runner = std::thread::spawn(move || {
    let options = RuntimeOptions {
      flavor: RuntimeFlavor::MultiThread,
      worker_threads: 2,
      max_blocking_tasks: 1,
      thread_name_prefix: "exact-blocking-job".to_string(),
      park_deadline: None,
      drain_linger: DEFAULT_DRAIN_LINGER,
    };
    let executor =
      Arc::new(MultiThreadExecutor::new(&options, Arc::new(RuntimeMetrics::default())).unwrap());
    let outer_exec = Arc::clone(&executor);
    let (sibling_started_tx, sibling_started_rx) = mpsc::channel();
    let (release_sibling_tx, release_sibling_rx) = mpsc::channel();
    let (awaited_ran_tx, awaited_ran_rx) = mpsc::channel();
    let outer = executor.schedule_blocking(move || {
      let sibling = outer_exec.schedule_blocking(move || {
        sibling_started_tx.send(()).unwrap();
        release_sibling_rx.recv().unwrap();
      });
      let awaited = outer_exec.schedule_blocking(move || {
        awaited_ran_tx.send(()).unwrap();
        17usize
      });
      let mut value = None;
      {
        let mut future = std::pin::pin!(async {
          value = Some(awaited.await.unwrap());
        });
        outer_exec.block_on(future.as_mut());
      }
      (sibling, value.unwrap())
    });

    awaited_ran_rx
      .recv_timeout(Duration::from_secs(2))
      .expect("the exact awaited job must bypass the earlier detached sibling");
    let (sibling, value) = futures::executor::block_on(outer).unwrap();
    assert_eq!(value, 17);
    sibling_started_rx
      .recv_timeout(Duration::from_secs(2))
      .expect("the sibling must run after the owner releases its counted slot");
    release_sibling_tx.send(()).unwrap();
    futures::executor::block_on(sibling).unwrap();
    done_tx.send(()).unwrap();
  });
  done_rx
    .recv_timeout(Duration::from_secs(5))
    .expect("same-owner sibling selection deadlocked the exact awaited job");
  runner.join().unwrap();
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn multi_thread_block_on_respects_blocking_cap_for_non_owner_driver() {
  // Non-owner blocking-cap invariant: a plain pool-worker runnable driver
  // that does NOT own a counted blocking slot and re-enters `block_on`
  // must NOT run queued blocking jobs over `max_blocking_tasks` via the
  // cooperative over-cap fallback. Two holder blocking jobs saturate the cap;
  // two driver tasks then `block_on(spawn_blocking(..))`. If a non-owner
  // driver could use the over-cap fallback, the inner jobs would run while
  // both holders still occupy slots and push peak active blocking above 2.
  // The cap must be honored AND everything must still complete.
  use std::sync::{Barrier, mpsc};
  use std::time::Duration;

  let (done_tx, done_rx) = mpsc::channel();
  let peak_out = Arc::new(Mutex::new(None));
  let peak_slot = Arc::clone(&peak_out);
  let runner = std::thread::spawn(move || {
    let metrics = Arc::new(RuntimeMetrics::default());
    let options = RuntimeOptions {
      flavor: RuntimeFlavor::MultiThread,
      worker_threads: 4,
      max_blocking_tasks: 2,
      thread_name_prefix: "rd1-cap".to_string(),
      park_deadline: None,
      drain_linger: DEFAULT_DRAIN_LINGER,
    };
    let executor = Arc::new(MultiThreadExecutor::new(&options, Arc::clone(&metrics)).unwrap());

    let holder_count = 2usize; // saturates max_blocking_tasks
    let driver_count = 2usize;

    // Holders signal once they hold a counted slot, then wait to be released.
    let (held_tx, held_rx) = mpsc::channel();
    let release = Arc::new(Barrier::new(holder_count + 1));

    let mut holder_handles = Vec::new();
    for _ in 0..holder_count {
      let held_tx = held_tx.clone();
      let release = Arc::clone(&release);
      let handle = executor.schedule_blocking(move || {
        held_tx.send(()).unwrap();
        release.wait();
        0usize
      });
      holder_handles.push(handle);
    }
    // Wait until both holders hold their slots (cap fully saturated).
    for _ in 0..holder_count {
      held_rx.recv().unwrap();
    }

    // Driver tasks: plain runnables (NOT blocking-slot owners) that block_on
    // an inner spawn_blocking.
    let mut driver_tasks = Vec::new();
    for _ in 0..driver_count {
      let exec = Arc::clone(&executor);
      let body = async move {
        let inner_exec = Arc::clone(&exec);
        let mut inner = std::pin::pin!(async move {
          let v = inner_exec.schedule_blocking(|| 5usize).await.unwrap();
          assert_eq!(v, 5);
        });
        exec.block_on(inner.as_mut());
      };
      let scheduler = Arc::clone(&executor);
      let (runnable, task) = async_task::spawn(body, move |r| scheduler.schedule(r));
      executor.schedule(runnable);
      driver_tasks.push(task);
    }

    // Let the driver tasks reach block_on. They must park until a holder
    // frees a slot instead of running their inner jobs over the cap.
    std::thread::sleep(Duration::from_millis(300));

    // Release the holders so the inner jobs can run within the cap.
    release.wait();

    for task in driver_tasks {
      futures::executor::block_on(task);
    }
    for handle in holder_handles {
      assert_eq!(futures::executor::block_on(handle).unwrap(), 0usize);
    }

    *peak_slot.lock().unwrap() = Some(metrics.max_active_blocking_tasks.load(Ordering::Relaxed));
    let _ = done_tx.send(());
  });

  match done_rx.recv_timeout(Duration::from_secs(10)) {
    Ok(()) => runner.join().unwrap(),
    Err(error) => panic!("non-owner block_on blocking-cap test deadlocked ({error})"),
  }
  let peak = peak_out.lock().unwrap().expect("peak captured");
  assert!(
    peak <= 2,
    "peak active blocking tasks {peak} exceeded max_blocking_tasks 2"
  );
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn multi_thread_block_on_runnable_driven_by_owner_respects_cap() {
  // Blocking-owner isolation invariant: a counted blocking OWNER that
  // re-enters cooperative `block_on` can drive a plain queued runnable via
  // `run_one`. That runnable must NOT inherit the owner's over-cap blocking
  // privilege. If it re-enters `block_on` awaiting a `spawn_blocking` while
  // the cap is saturated, the inner job must wait for a slot instead of
  // borrowing the owner's token.
  //
  // Setup (worker_threads=2, max_blocking=2): owner O (a counted blocking closure)
  // holds slot 1; holder H2 holds slot 2 -> cap saturated. O spawns a plain task R
  // and drives it via cooperative `block_on`. With only 2 workers and 2 active
  // drainers, no replacement drainer can be spawned, so O itself runs R via
  // `run_one`. R re-enters `block_on` awaiting an inner `spawn_blocking` J.
  // R must not inherit O's slot flag: it parks until H2 frees a slot, so J
  // runs within the cap and the peak remains 2. Everything must still
  // complete.
  use std::sync::{Barrier, mpsc};
  use std::time::Duration;

  let (done_tx, done_rx) = mpsc::channel();
  let peak_out = Arc::new(Mutex::new(None));
  let peak_slot = Arc::clone(&peak_out);
  let runner = std::thread::spawn(move || {
    let metrics = Arc::new(RuntimeMetrics::default());
    let options = RuntimeOptions {
      flavor: RuntimeFlavor::MultiThread,
      worker_threads: 2,
      max_blocking_tasks: 2,
      thread_name_prefix: "rd1-owner-runnable".to_string(),
      park_deadline: None,
      drain_linger: DEFAULT_DRAIN_LINGER,
    };
    let executor = Arc::new(MultiThreadExecutor::new(&options, Arc::clone(&metrics)).unwrap());

    let saturated = Arc::new(Barrier::new(2));
    let release = Arc::new(Barrier::new(2));

    // Holder H2: holds the second counted slot until released. Not the driver.
    let h2_saturated = Arc::clone(&saturated);
    let h2_release = Arc::clone(&release);
    let h2 = executor.schedule_blocking(move || {
      h2_saturated.wait();
      h2_release.wait();
      0usize
    });

    // Owner O: a counted blocking closure (slot 1). Once the cap is saturated it
    // spawns plain runnable R and drives it cooperatively via `block_on`.
    let o_exec = Arc::clone(&executor);
    let o_saturated = Arc::clone(&saturated);
    let o = executor.schedule_blocking(move || {
      o_saturated.wait(); // both slots held -> cap saturated

      let r_exec = Arc::clone(&o_exec);
      let body = async move {
        let inner_exec = Arc::clone(&r_exec);
        let mut inner = std::pin::pin!(async move {
          let v = inner_exec.schedule_blocking(|| 5usize).await.unwrap();
          assert_eq!(v, 5);
        });
        r_exec.block_on(inner.as_mut());
      };
      let sched = Arc::clone(&o_exec);
      let (runnable, task) = async_task::spawn(body, move |r| sched.schedule(r));
      o_exec.schedule(runnable);

      let mut wait_r = std::pin::pin!(async move {
        task.await;
      });
      o_exec.block_on(wait_r.as_mut());
      1usize
    });

    // Give O time to drive R into its inner `block_on`; R must be parked
    // waiting for a slot.
    std::thread::sleep(Duration::from_millis(300));
    // Release H2 so the inner job can run within the cap.
    release.wait();

    assert_eq!(futures::executor::block_on(o).unwrap(), 1usize);
    assert_eq!(futures::executor::block_on(h2).unwrap(), 0usize);

    *peak_slot.lock().unwrap() = Some(metrics.max_active_blocking_tasks.load(Ordering::Relaxed));
    let _ = done_tx.send(());
  });

  match done_rx.recv_timeout(Duration::from_secs(10)) {
    Ok(()) => runner.join().unwrap(),
    Err(error) => panic!("owner-driven runnable blocking-cap test deadlocked ({error})"),
  }
  let peak = peak_out.lock().unwrap().expect("peak captured");
  assert!(
    peak <= 2,
    "peak active blocking tasks {peak} exceeded max_blocking_tasks 2"
  );
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn multi_thread_over_cap_escape_runs_only_owner_job_not_unrelated() {
  // The over-cap fallback must select the exact pending JoinHandle job, not
  // the front of the shared blocking queue.
  //
  // Setup (worker_threads=2, max_blocking=2): owner O is a counted blocking
  // closure (slot 1); holder H holds slot 2 -> cap saturated. An unrelated job
  // U is queued ahead of O's descendant D. O re-enters `block_on` awaiting D.
  // The exact dependency must skip U and run D. Because U can only run once
  // a real slot frees after O completes, D must STRICTLY precede U.
  use std::sync::{Barrier, mpsc};

  let (done_tx, done_rx) = mpsc::channel();
  let order_out = Arc::new(Mutex::new(Vec::<&'static str>::new()));
  let order_read = Arc::clone(&order_out);
  let runner = std::thread::spawn(move || {
    let metrics = Arc::new(RuntimeMetrics::default());
    let options = RuntimeOptions {
      flavor: RuntimeFlavor::MultiThread,
      worker_threads: 2,
      max_blocking_tasks: 2,
      thread_name_prefix: "rd1-unrelated".to_string(),
      park_deadline: None,
      drain_linger: DEFAULT_DRAIN_LINGER,
    };
    let executor = Arc::new(MultiThreadExecutor::new(&options, Arc::clone(&metrics)).unwrap());

    // O and H signal once they each hold a counted slot (cap saturated), then
    // wait so U is queued before O nests. H stays held until the very end.
    let (held_tx, held_rx) = mpsc::channel();
    let u_ready = Arc::new(Barrier::new(2)); // O <-> main: U is queued
    let h_release = Arc::new(Barrier::new(2)); // H <-> main: end of test

    // Holder H: holds slot 2 for the whole test.
    let h_held = held_tx.clone();
    let h_rel = Arc::clone(&h_release);
    let h = executor.schedule_blocking(move || {
      h_held.send(()).unwrap();
      h_rel.wait();
      0usize
    });

    // Owner O: holds slot 1, then (once U is queued) nests `block_on` awaiting
    // its OWN descendant D.
    let o_exec = Arc::clone(&executor);
    let o_ready = Arc::clone(&u_ready);
    let o_order = Arc::clone(&order_out);
    let o = executor.schedule_blocking(move || {
      held_tx.send(()).unwrap();
      o_ready.wait(); // wait until U is queued ahead of D
      let inner_exec = Arc::clone(&o_exec);
      let d_order = Arc::clone(&o_order);
      let mut inner = std::pin::pin!(async move {
        let v = inner_exec
          .schedule_blocking(move || {
            d_order.lock().unwrap().push("D");
            5usize
          })
          .await
          .unwrap();
        assert_eq!(v, 5);
      });
      o_exec.block_on(inner.as_mut());
      1usize
    });

    // Wait until BOTH O and H hold their slots -> cap saturated.
    held_rx.recv().unwrap();
    held_rx.recv().unwrap();

    // Queue U ahead of D; it must not be mistaken for the awaited dependency.
    let u_order = Arc::clone(&order_out);
    let u = executor.schedule_blocking(move || {
      u_order.lock().unwrap().push("U");
      2usize
    });

    // Release O to nest now that U is queued ahead of D.
    u_ready.wait();

    // O makes progress by running D over cap; U only runs after O frees a slot.
    assert_eq!(futures::executor::block_on(o).unwrap(), 1usize);
    assert_eq!(futures::executor::block_on(u).unwrap(), 2usize);

    // Release H and finish.
    h_release.wait();
    assert_eq!(futures::executor::block_on(h).unwrap(), 0usize);

    let _ = done_tx.send(());
  });

  match done_rx.recv_timeout(std::time::Duration::from_secs(10)) {
    Ok(()) => runner.join().unwrap(),
    Err(error) => panic!("owner-scoped over-cap escape test deadlocked ({error})"),
  }
  let order = order_read.lock().unwrap().clone();
  assert_eq!(
    order,
    vec!["D", "U"],
    "owner must run its OWN descendant D over cap; unrelated U must wait for a real slot"
  );
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn multi_thread_over_cap_escape_is_dependency_and_executor_scoped() {
  use std::sync::{Barrier, mpsc};

  let opts = RuntimeOptions {
    flavor: RuntimeFlavor::MultiThread,
    worker_threads: 2,
    max_blocking_tasks: 2,
    thread_name_prefix: "rd1-scope".to_string(),
    park_deadline: None,
    drain_linger: DEFAULT_DRAIN_LINGER,
  };
  let exec1 =
    Arc::new(MultiThreadExecutor::new(&opts, Arc::new(RuntimeMetrics::default())).unwrap());
  let exec2 =
    Arc::new(MultiThreadExecutor::new(&opts, Arc::new(RuntimeMetrics::default())).unwrap());
  assert_ne!(exec1.id, exec2.id, "executors must get distinct ids");

  let holder_count = opts.max_blocking_tasks;
  let (held_tx, held_rx) = mpsc::channel();
  let release = Arc::new(Barrier::new(holder_count + 1));
  let mut holder_handles = Vec::new();
  for _ in 0..holder_count {
    let held_tx = held_tx.clone();
    let release = Arc::clone(&release);
    holder_handles.push(exec2.schedule_blocking(move || {
      held_tx.send(()).unwrap();
      release.wait();
      0usize
    }));
  }
  for _ in 0..holder_count {
    held_rx.recv().unwrap();
  }
  assert_eq!(
    exec2.active_blocking.load(Ordering::Acquire),
    opts.max_blocking_tasks
  );

  let exact = BlockingJobId(u64::MAX);
  let ran = Arc::new(AtomicBool::new(false));
  let ran_job = Arc::clone(&ran);
  exec2.blocking_queue.lock().unwrap().push(QueuedBlocking {
    id: exact,
    run: Box::new(move || ran_job.store(true, Ordering::SeqCst)),
  });
  let dependency = TaskDependency::default();

  let token1 = exec1.fresh_owner_token();
  {
    let _owner = BlockingOwnerGuard::enter(Some(token1));
    dependency.set_owned(BlockingDependency {
      job: exact,
      owner: Some(token1),
    });
    assert!(
      !exec2.try_owned_blocking_over_cap(&dependency),
      "a foreign-executor ambient token must fail the executor gate"
    );
  }

  let token2 = exec2.fresh_owner_token();
  {
    let _active_owner = ActiveBlockingOwnerGuard::enter(&exec2.active_blocking_owners, token2);
    let _owner = BlockingOwnerGuard::enter(Some(token2));
    dependency.set_owned(BlockingDependency {
      job: BlockingJobId(u64::MAX - 1),
      owner: Some(token2),
    });
    assert!(
      !exec2.try_owned_blocking_over_cap(&dependency),
      "a foreign or unrelated dependency id must fail the exact-job gate"
    );
    dependency.set_owned(BlockingDependency {
      job: BlockingJobId(exact.0 - 2),
      owner: Some(token2),
    });
    assert!(
      !exec2.try_owned_blocking_over_cap(&dependency),
      "a different job id must not consume the queued dependency"
    );
    dependency.set_owned(BlockingDependency {
      job: exact,
      owner: Some(token2),
    });
    assert!(
      exec2.try_owned_blocking_over_cap(&dependency),
      "the exact awaited job must run over cap"
    );
  }
  assert!(
    ran.load(Ordering::SeqCst),
    "the exact dependency must have run"
  );

  release.wait();
  for handle in holder_handles {
    assert_eq!(futures::executor::block_on(handle).unwrap(), 0usize);
  }
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn ambiguous_active_owners_do_not_authorize_untagged_dependency() {
  let executor = multi_thread_executor(2, None, "untagged-owner-dependency");
  let first_owner = executor.fresh_owner_token();
  let second_owner = executor.fresh_owner_token();
  let _first_owner = ActiveBlockingOwnerGuard::enter(&executor.active_blocking_owners, first_owner);
  let _second_owner =
    ActiveBlockingOwnerGuard::enter(&executor.active_blocking_owners, second_owner);
  let exact = BlockingJobId(u64::MAX - 30);
  let dependency = TaskDependency::default();
  dependency.set_owned(BlockingDependency {
    job: exact,
    owner: None,
  });
  let ran = Arc::new(AtomicBool::new(false));
  let ran_job = Arc::clone(&ran);
  executor
    .blocking_queue
    .lock()
    .unwrap()
    .push(QueuedBlocking {
      id: exact,
      run: Box::new(move || ran_job.store(true, Ordering::SeqCst)),
    });

  assert!(
    !executor.try_owned_blocking_over_cap(&dependency),
    "an untagged driver must not choose between multiple active owner frames"
  );
  assert!(!ran.load(Ordering::SeqCst));
  let queued = executor.blocking_queue.lock().unwrap().remove(exact);
  assert!(
    queued.is_some(),
    "ambiguous ownership must leave the exact job queued"
  );
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn owner_lending_claims_live_dependency_not_stale_snapshot() {
  let executor = multi_thread_executor(2, None, "live-parked-dependency");
  let owner = executor.fresh_owner_token();
  let dependency = TaskDependency::new(u64::MAX, Some(owner));
  let stale = BlockingJobId(u64::MAX - 10);
  let live = BlockingJobId(u64::MAX - 9);
  dependency.set_owned(BlockingDependency {
    job: stale,
    owner: Some(owner),
  });
  dependency.begin_poll();
  dependency.set_owned(BlockingDependency {
    job: live,
    owner: Some(owner),
  });

  let stale_ran = Arc::new(AtomicBool::new(false));
  let stale_job_ran = Arc::clone(&stale_ran);
  let live_ran = Arc::new(AtomicBool::new(false));
  let live_job_ran = Arc::clone(&live_ran);
  {
    let mut queue = executor
      .blocking_queue
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    queue.push(QueuedBlocking {
      id: stale,
      run: Box::new(move || stale_job_ran.store(true, Ordering::SeqCst)),
    });
    queue.push(QueuedBlocking {
      id: live,
      run: Box::new(move || live_job_ran.store(true, Ordering::SeqCst)),
    });
  }

  let _active_owner = ActiveBlockingOwnerGuard::enter(&executor.active_blocking_owners, owner);
  let _owner = BlockingOwnerGuard::enter(Some(owner));
  assert!(
    executor.try_owned_blocking_over_cap(&dependency),
    "the owner lane must claim the currently published dependency"
  );
  assert!(
    live_ran.load(Ordering::SeqCst),
    "the live dependency must run"
  );
  assert!(
    !stale_ran.load(Ordering::SeqCst),
    "the stale registered id must remain queued"
  );
  let remaining = executor
    .blocking_queue
    .lock()
    .unwrap_or_else(std::sync::PoisonError::into_inner)
    .jobs
    .keys()
    .copied()
    .collect::<Vec<_>>();
  assert_eq!(remaining, vec![stale]);
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn cancelled_child_publication_cannot_be_claimed_after_parent_publish() {
  let executor = multi_thread_executor(2, None, "cancelled-child-publication");
  let owner = executor.fresh_owner_token();
  let child = TaskDependency::new_task(u64::MAX);
  let parent = TaskDependency::new(u64::MAX, Some(owner));
  let exact = BlockingDependency {
    job: BlockingJobId(u64::MAX - 31),
    owner: Some(owner),
  };

  child.set_owned(exact);
  let stale = child
    .get()
    .expect("the child must publish its direct dependency");
  child.begin_poll();
  parent.set_borrowed(&stale);

  let ran = Arc::new(AtomicBool::new(false));
  let ran_job = Arc::clone(&ran);
  executor
    .blocking_queue
    .lock()
    .unwrap()
    .push(QueuedBlocking {
      id: exact.job,
      run: Box::new(move || ran_job.store(true, Ordering::SeqCst)),
    });
  let _active_owner = ActiveBlockingOwnerGuard::enter(&executor.active_blocking_owners, owner);
  let _owner = BlockingOwnerGuard::enter(Some(owner));
  assert!(
    !executor.try_owned_blocking_over_cap(&parent),
    "a publication copied before child cancellation must remain cancelled after parent install"
  );
  assert!(!ran.load(Ordering::SeqCst));

  child.set_owned(exact);
  parent.set_borrowed(
    &child
      .get()
      .expect("the replacement publication must be live"),
  );
  assert!(
    executor.try_owned_blocking_over_cap(&parent),
    "a fresh child publication must still authorize its exact queued job"
  );
  assert!(ran.load(Ordering::SeqCst));
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn intermediate_repoll_does_not_cancel_child_source_claim() {
  let executor = multi_thread_executor(2, None, "intermediate-repoll-source-claim");
  let owner = executor.fresh_owner_token();
  let child = TaskDependency::new_task(u64::MAX);
  let intermediate = TaskDependency::new_task(u64::MAX);
  let parent = TaskDependency::new(u64::MAX, Some(owner));
  let exact = BlockingDependency {
    job: BlockingJobId(u64::MAX - 43),
    owner: Some(owner),
  };

  child.set_owned(exact);
  intermediate.set_borrowed(&child.get().expect("the child source must be live"));
  parent.set_borrowed(
    &intermediate
      .get()
      .expect("the intermediate publication must be live"),
  );

  intermediate.begin_poll();
  assert!(
    child.get().is_some(),
    "withdrawing an intermediate hop must not cancel the child's source claim"
  );
  assert!(
    parent.get().is_none(),
    "the ancestor's old chain must become unclaimable when its intermediate hop is withdrawn"
  );

  intermediate.set_borrowed(&child.get().expect("the child source must remain reusable"));
  parent.set_borrowed(
    &intermediate
      .get()
      .expect("the intermediate must republish the still-live source"),
  );
  let ran = Arc::new(AtomicBool::new(false));
  let ran_job = Arc::clone(&ran);
  executor
    .blocking_queue
    .lock()
    .unwrap()
    .push(QueuedBlocking {
      id: exact.job,
      run: Box::new(move || ran_job.store(true, Ordering::SeqCst)),
    });

  let _active_owner = ActiveBlockingOwnerGuard::enter(&executor.active_blocking_owners, owner);
  let _owner = BlockingOwnerGuard::enter(Some(owner));
  assert!(
    executor.try_owned_blocking_over_cap(&parent),
    "a fresh chain through the repolled intermediate must retain the exact source claim"
  );
  assert!(ran.load(Ordering::SeqCst));
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn exact_claim_linearizes_before_concurrent_source_withdrawal() {
  use std::sync::mpsc;

  let executor = multi_thread_executor(2, None, "claim-cancel-linearization");
  let owner = executor.fresh_owner_token();
  let _active_owner = ActiveBlockingOwnerGuard::enter(&executor.active_blocking_owners, owner);
  let child = Arc::new(TaskDependency::new_task(u64::MAX));
  let parent = Arc::new(TaskDependency::new(u64::MAX, Some(owner)));
  let exact = BlockingDependency {
    job: BlockingJobId(u64::MAX - 44),
    owner: Some(owner),
  };
  child.set_owned(exact);
  parent.set_borrowed(&child.get().expect("the child source must be live"));

  let ran = Arc::new(AtomicBool::new(false));
  let ran_job = Arc::clone(&ran);
  executor
    .blocking_queue
    .lock()
    .unwrap()
    .push(QueuedBlocking {
      id: exact.job,
      run: Box::new(move || ran_job.store(true, Ordering::SeqCst)),
    });

  let (claim_entered_tx, claim_entered_rx) = mpsc::channel();
  let (release_claim_tx, release_claim_rx) = mpsc::channel();
  let claimant_executor = Arc::clone(&executor);
  let claimant_parent = Arc::clone(&parent);
  let claimant = std::thread::spawn(move || {
    DEPENDENCY_CLAIM_TEST_HOOK.with(|slot| {
      *slot.borrow_mut() = Some(Box::new(move || {
        claim_entered_tx.send(()).unwrap();
        release_claim_rx.recv().unwrap();
      }));
    });
    let _owner = BlockingOwnerGuard::enter(Some(owner));
    claimant_executor.try_owned_blocking_over_cap(&claimant_parent)
  });
  claim_entered_rx
    .recv_timeout(Duration::from_secs(2))
    .expect("the exact claimant must hold the shared transition lock");

  let (withdrawn_tx, withdrawn_rx) = mpsc::channel();
  let withdrawing_child = Arc::clone(&child);
  let withdrawal = std::thread::spawn(move || {
    withdrawing_child.begin_poll();
    withdrawn_tx.send(()).unwrap();
  });
  let withdrew_before_claim = withdrawn_rx
    .recv_timeout(Duration::from_millis(200))
    .is_ok();
  release_claim_tx.send(()).unwrap();

  assert!(
    claimant.join().unwrap(),
    "the claim that linearized first must execute the exact job"
  );
  withdrawal.join().unwrap();
  assert!(
    !withdrew_before_claim,
    "source withdrawal must not interleave after claim validation but before claim commit"
  );
  assert!(ran.load(Ordering::SeqCst));
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn multi_thread_block_on_cooperative_branch_is_executor_scoped() {
  // Pool-worker-marker scoping invariant: `block_on` may take the cooperative
  // (queue-driving) branch ONLY for a re-entrant call OF THE SAME
  // executor whose worker set the marker. A worker of executor A that re-enters
  // `block_on` on executor B must take the PARKING branch instead -- it owns
  // none of B's accounting, so driving B's queue would make it an unaccounted
  // within-cap driver. This mirrors the `BlockingOwnerToken.executor_id` gate.
  //
  // Fully deterministic, no sleeps/threads: we set the ambient pool-worker
  // marker to exec1's id by entering the REAL `OnPoolWorkerGuard`, then call
  // `block_on` on each executor with the SAME probe shape and observe whether
  // the cooperative `run_one` driver actually ran a queued runnable.
  //
  // The probe future returns `Pending` once (self-waking so the parking branch
  // also makes progress) then `Ready`, guaranteeing the cooperative loop reaches
  // `run_one` at least once before the future completes. A single runnable is
  // pushed DIRECTLY onto the target executor's queue (bypassing `schedule`, so
  // no background drainer is ever spawned to steal it). After `block_on`
  // returns: the cooperative branch will have driven that runnable
  // (`runnable_polls == 1`, queue empty); the parking branch leaves it untouched
  // (`runnable_polls == 0`, still queued).
  struct PendThenReady {
    polls: usize,
  }
  impl Future for PendThenReady {
    type Output = ();
    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
      self.polls += 1;
      if self.polls >= 2 {
        Poll::Ready(())
      } else {
        // Self-wake so the parking branch (`futures::executor::block_on`)
        // re-polls to completion without any external waker; the cooperative
        // branch re-polls unconditionally each loop iteration regardless.
        cx.waker().wake_by_ref();
        Poll::Pending
      }
    }
  }

  // Push one already-resolvable runnable directly onto `target`'s queue (no
  // `schedule`, so no drainer is spawned) and detach its task.
  fn enqueue_runnable(target: &Arc<MultiThreadExecutor>) {
    let scheduler = Arc::clone(target);
    let (runnable, task) = async_task::spawn(async {}, move |r| scheduler.schedule(r));
    target.push_fifo_raw(runnable);
    task.detach();
  }

  let opts = RuntimeOptions {
    flavor: RuntimeFlavor::MultiThread,
    worker_threads: 2,
    max_blocking_tasks: 2,
    thread_name_prefix: "rd-onpool-scope".to_string(),
    park_deadline: None,
    drain_linger: DEFAULT_DRAIN_LINGER,
  };
  let exec1 =
    Arc::new(MultiThreadExecutor::new(&opts, Arc::new(RuntimeMetrics::default())).unwrap());
  let exec2 =
    Arc::new(MultiThreadExecutor::new(&opts, Arc::new(RuntimeMetrics::default())).unwrap());
  assert_ne!(exec1.id, exec2.id, "executors must get distinct ids");

  // Simulate being on exec1's pool worker for the whole scenario.
  let _on_pool = OnPoolWorkerGuard::enter(exec1.id);

  // FOREIGN call: on exec1's worker, drive exec2.block_on. The marker
  // (Some(exec1.id)) does NOT equal exec2.id, so exec2 must PARK and never
  // touch its queue.
  enqueue_runnable(&exec2);
  {
    let mut probe = std::pin::pin!(PendThenReady { polls: 0 });
    exec2.block_on(probe.as_mut());
  }
  assert_eq!(
    exec2.metrics.runnable_polls.load(Ordering::Relaxed),
    0,
    "a foreign-executor on-pool marker must NOT drive exec2's queue (must park)"
  );
  assert_eq!(
    exec2.injector.len(),
    1,
    "the foreign call must leave exec2's runnable untouched on its queue"
  );

  // CONTROL call: on exec1's worker, drive exec1.block_on. The marker equals
  // exec1.id, so exec1 takes the COOPERATIVE branch and drives its queued
  // runnable via `run_one`.
  enqueue_runnable(&exec1);
  {
    let mut probe = std::pin::pin!(PendThenReady { polls: 0 });
    exec1.block_on(probe.as_mut());
  }
  assert_eq!(
    exec1.metrics.runnable_polls.load(Ordering::Relaxed),
    1,
    "a same-executor on-pool marker MUST drive exec1's queue cooperatively"
  );
  assert!(
    exec1.injector.is_empty(),
    "the cooperative branch must have drained exec1's queued runnable"
  );

  // Tidy: drop the untouched exec2 runnable so its task does not leak a waker
  // (steal-drain replaces the former `queue.lock().clear()`).
  while exec2.steal_one().is_some() {}
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn multi_thread_rd2_long_lived_blocking_consumer_does_not_starve_async_producers() {
  // A long-lived blocking consumer may consume the entire configured
  // blocking allowance, but it must not consume the reserve lane required
  // by the async producers that feed it.
  use std::sync::mpsc;
  use std::time::Duration;

  const PRODUCER_COUNT: usize = 8;

  fn schedule_pool_workload(
    executor: &Arc<MultiThreadExecutor>,
    tx: &mpsc::Sender<Option<usize>>,
    count: usize,
  ) {
    for i in 0..count {
      let tx = tx.clone();
      let scheduler = Arc::clone(executor);
      let (runnable, task) =
        async_task::spawn(async move { tx.send(Some(i)).unwrap() }, move |r| {
          scheduler.schedule(r);
        });
      executor.schedule(runnable);
      task.detach();
    }
    let tx = tx.clone();
    let scheduler = Arc::clone(executor);
    let (runnable, task) = async_task::spawn(async move { tx.send(None).unwrap() }, move |r| {
      scheduler.schedule(r)
    });
    executor.schedule(runnable);
    task.detach();
  }

  let expected_sum: usize = (0..PRODUCER_COUNT).sum();
  let (done_tx, done_rx) = mpsc::sync_channel(1);
  let runner = std::thread::spawn(move || {
    let options = RuntimeOptions {
      flavor: RuntimeFlavor::MultiThread,
      worker_threads: 1,
      max_blocking_tasks: 1,
      thread_name_prefix: "rd2-pre-fix".to_string(),
      park_deadline: None,
      drain_linger: DEFAULT_DRAIN_LINGER,
    }
    .validate()
    .expect("production MultiThread options must provide a reserve lane");
    let executor =
      Arc::new(MultiThreadExecutor::new(&options, Arc::new(RuntimeMetrics::default())).unwrap());

    let (tx, rx) = mpsc::channel::<Option<usize>>();
    let (started_tx, started_rx) = mpsc::sync_channel(1);
    let handle = executor.schedule_blocking(move || {
      started_tx.send(()).unwrap();
      let mut sum = 0usize;
      while let Ok(msg) = rx.recv() {
        match msg {
          Some(value) => sum += value,
          None => break,
        }
      }
      sum
    });
    started_rx.recv_timeout(Duration::from_secs(1)).unwrap();
    schedule_pool_workload(&executor, &tx, PRODUCER_COUNT);
    let sum = futures::executor::block_on(handle).unwrap();
    done_tx.send(sum).unwrap();
  });

  match done_rx.recv_timeout(Duration::from_secs(10)) {
    Ok(sum) => {
      runner.join().unwrap();
      assert_eq!(sum, expected_sum);
    }
    Err(error) => {
      panic!("a saturated blocking lane starved the async producers that feed it ({error})")
    }
  }
}
