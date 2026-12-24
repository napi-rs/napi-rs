use super::*;

#[test]
fn current_thread_blocking_work_completes_inline() {
  let metrics = Arc::new(RuntimeMetrics::default());
  let backend = RuntimeBackend::from_executor(RuntimeExecutor::CurrentThread(Arc::new(
    CurrentThreadExecutor::new(Arc::clone(&metrics)),
  )));
  let registration = backend.work.try_register_work().unwrap();

  let value =
    futures::executor::block_on(backend.spawn_registered_blocking(|| 7, registration, &metrics))
      .expect("blocking task should complete");

  assert_eq!(value, 7);
  assert_eq!(metrics.blocking_tasks_started.load(Ordering::Relaxed), 1);
  assert_eq!(metrics.blocking_tasks_completed.load(Ordering::Relaxed), 1);
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn current_thread_blocking_work_obeys_single_lane_across_callers() {
  use std::sync::mpsc;

  let controller = Arc::new(current_thread_controller(
    "current-thread-blocking-admission",
  ));
  let backend = controller.backend();
  let (first_started_tx, first_started_rx) = mpsc::channel();
  let (release_first_tx, release_first_rx) = mpsc::channel();
  let first_controller = Arc::clone(&controller);
  let first = std::thread::spawn(move || {
    let handle = first_controller
      .try_spawn_blocking(move || {
        first_started_tx.send(()).unwrap();
        release_first_rx.recv().unwrap();
        1usize
      })
      .unwrap_or_else(|_| panic!("the first blocking call must be accepted"));
    futures::executor::block_on(handle).unwrap()
  });
  first_started_rx
    .recv_timeout(Duration::from_secs(1))
    .unwrap();

  let (second_started_tx, second_started_rx) = mpsc::channel();
  let second_controller = Arc::clone(&controller);
  let second = std::thread::spawn(move || {
    let handle = second_controller
      .try_spawn_blocking(move || {
        second_started_tx.send(()).unwrap();
        2usize
      })
      .unwrap_or_else(|_| panic!("the second blocking call must be accepted"));
    futures::executor::block_on(handle).unwrap()
  });

  wait_until("both CurrentThread blocking calls to be accepted", || {
    backend
      .work
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner)
      .active
      == 2
  });
  assert!(
    second_started_rx
      .recv_timeout(Duration::from_millis(100))
      .is_err(),
    "CurrentThread must not execute two blocking closures concurrently"
  );

  release_first_tx.send(()).unwrap();
  second_started_rx
    .recv_timeout(Duration::from_secs(1))
    .expect("the waiting blocking call must acquire the released lane");
  assert_eq!(first.join().unwrap(), 1);
  assert_eq!(second.join().unwrap(), 2);
  assert_eq!(
    controller
      .metrics
      .blocking_tasks_started
      .load(Ordering::Relaxed),
    2
  );
  assert_eq!(
    controller
      .metrics
      .blocking_tasks_completed
      .load(Ordering::Relaxed),
    2
  );
  assert_eq!(
    controller
      .metrics
      .active_blocking_tasks
      .load(Ordering::Relaxed),
    0
  );
  assert_eq!(
    controller
      .metrics
      .max_active_blocking_tasks
      .load(Ordering::Relaxed),
    1,
    "the public active-lane metric must remain within CurrentThread's reported capacity"
  );
  controller.shutdown().unwrap();
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn current_thread_nested_blocking_reuses_the_active_lane() {
  use std::sync::mpsc;

  let controller = Arc::new(current_thread_controller("current-thread-nested-blocking"));
  let (done_tx, done_rx) = mpsc::channel();
  let runner_controller = Arc::clone(&controller);
  let runner = std::thread::spawn(move || {
    let nested_controller = Arc::clone(&runner_controller);
    let outer = runner_controller
      .try_spawn_blocking(move || {
        let inner = nested_controller
          .try_spawn_blocking(|| 41usize)
          .unwrap_or_else(|_| panic!("the nested blocking call must be accepted"));
        futures::executor::block_on(inner).unwrap() + 1
      })
      .unwrap_or_else(|_| panic!("the outer blocking call must be accepted"));
    done_tx
      .send(futures::executor::block_on(outer).unwrap())
      .unwrap();
  });

  assert_eq!(
    done_rx
      .recv_timeout(Duration::from_secs(2))
      .expect("a nested CurrentThread blocking call must not wait on its own lane"),
    42
  );
  runner.join().unwrap();
  assert_eq!(
    controller
      .metrics
      .blocking_tasks_started
      .load(Ordering::Relaxed),
    2
  );
  assert_eq!(
    controller
      .metrics
      .blocking_tasks_completed
      .load(Ordering::Relaxed),
    2
  );
  assert_eq!(
    controller
      .metrics
      .active_blocking_tasks
      .load(Ordering::Relaxed),
    0
  );
  assert_eq!(
    controller
      .metrics
      .max_active_blocking_tasks
      .load(Ordering::Relaxed),
    1,
    "nested work borrows the outer lane instead of reporting a second physical lane"
  );
  controller.shutdown().unwrap();
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn current_thread_hot_runnable_yields_to_exact_blocking_dependency() {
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

  let stop = Arc::new(AtomicBool::new(false));
  let (ready_tx, ready_rx) = mpsc::channel();
  let (exact_tx, exact_rx) = mpsc::channel();
  let (done_tx, done_rx) = mpsc::channel();
  let runner_stop = Arc::clone(&stop);
  let runner = std::thread::spawn(move || {
    let executor = Arc::new(CurrentThreadExecutor::new(Arc::new(
      RuntimeMetrics::default(),
    )));
    let owner = executor.fresh_owner_token();
    let job = BlockingJobId(u64::MAX - 70);
    let (result_tx, result_rx) = oneshot::channel();
    {
      let mut state = executor
        .blocking_admission
        .state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
      state.owner = Some(owner);
      let exact_stop = Arc::clone(&runner_stop);
      state.queue.push(QueuedBlocking {
        id: job,
        run: Box::new(move || {
          exact_tx.send(!exact_stop.load(Ordering::SeqCst)).unwrap();
          let _ = result_tx.send(Ok(ContainedTaskOutput::new(41usize, u64::MAX)));
        }),
      });
    }
    let exact = JoinHandle(JoinHandleInner::Blocking {
      receiver: result_rx,
      dependency: BlockingDependency {
        job,
        owner: Some(owner),
      },
      published: PublishedBlockingDependencies::default(),
    });
    let _owner = executor.enter_blocking_owner(owner, false);

    let scheduler = Arc::clone(&executor);
    let hot_stop = Arc::clone(&runner_stop);
    let (runnable, hot_task) = async_task::spawn(HotFuture { stop: hot_stop }, move |runnable| {
      scheduler.schedule(runnable);
    });
    executor.schedule(runnable);
    ready_tx.send(()).unwrap();

    let mut value = None;
    {
      let mut future = std::pin::pin!(async {
        value = Some(exact.await.unwrap());
        hot_task.await;
      });
      assert_eq!(
        executor.block_on(future.as_mut()),
        BlockOnOutcome::Completed
      );
    }
    executor
      .blocking_admission
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner)
      .owner = None;
    done_tx.send(value.unwrap()).unwrap();
  });

  ready_rx
    .recv_timeout(Duration::from_secs(2))
    .expect("the fairness driver must start");
  let exact_before_stop = exact_rx.recv_timeout(Duration::from_secs(2)).ok();
  stop.store(true, Ordering::SeqCst);
  assert_eq!(
    done_rx
      .recv_timeout(Duration::from_secs(2))
      .expect("the CurrentThread driver must retire"),
    41
  );
  runner.join().unwrap();
  let exact_before_stop = exact_before_stop.or_else(|| exact_rx.try_recv().ok());
  assert_eq!(
    exact_before_stop,
    Some(true),
    "a hot CurrentThread runnable must yield to the exact dependency before it is stopped"
  );
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn current_thread_cross_driver_dependency_reuses_the_owner_lane() {
  use std::sync::mpsc;

  let controller = Arc::new(current_thread_controller(
    "current-thread-cross-driver-blocking",
  ));
  let backend = controller.backend();
  let RuntimeExecutor::CurrentThread(executor) = &backend.executor else {
    panic!("configured CurrentThread backend must create a CurrentThread executor");
  };
  let executor = Arc::clone(executor);
  drop(backend);

  let (release_driver_tx, release_driver_rx) = oneshot::channel();
  let (driver_started_tx, driver_started_rx) = mpsc::channel();
  let driver_controller = Arc::clone(&controller);
  let driver = std::thread::spawn(move || {
    driver_started_tx.send(std::thread::current().id()).unwrap();
    block_on_with_controller(&driver_controller, async {
      release_driver_rx
        .await
        .expect("driver release sender must remain alive");
    });
  });
  let driver_thread = driver_started_rx
    .recv_timeout(Duration::from_secs(1))
    .unwrap();
  wait_until("the secondary CurrentThread driver to park", || {
    executor
      .stop
      .parkers
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner)
      .iter()
      .filter_map(Weak::upgrade)
      .any(|parker| parker.state.load(Ordering::SeqCst) == PARKER_SLEEPING)
  });

  let (child_polled_tx, child_polled_rx) = mpsc::channel();
  let (release_child_tx, release_child_rx) = mpsc::channel();
  let (owner_awaiting_tx, owner_awaiting_rx) = mpsc::channel();
  let (blocking_ran_tx, blocking_ran_rx) = mpsc::channel();
  let (owner_done_tx, owner_done_rx) = mpsc::channel();
  let owner_controller = Arc::clone(&controller);
  let owner = std::thread::spawn(move || {
    let owner_thread = std::thread::current().id();
    let await_controller = Arc::clone(&owner_controller);
    let child_controller = Arc::clone(&owner_controller);
    let outer = owner_controller
      .try_spawn_blocking(move || {
        let spawn_controller = Arc::clone(&child_controller);
        let child = spawn_controller
          .try_spawn(async move {
            child_polled_tx.send(std::thread::current().id()).unwrap();
            release_child_rx.recv().unwrap();
            child_controller
              .try_spawn_blocking(move || {
                blocking_ran_tx.send(std::thread::current().id()).unwrap();
                41usize
              })
              .unwrap_or_else(|_| panic!("runtime must accept the descendant blocking work"))
              .await
              .unwrap()
              + 1
          })
          .unwrap_or_else(|_| panic!("runtime must accept the cross-driver child"));

        assert_eq!(
          child_polled_rx
            .recv_timeout(Duration::from_secs(1))
            .unwrap(),
          driver_thread,
          "the secondary driver must own the child poll that reaches blocking admission"
        );
        owner_awaiting_tx.send(owner_thread).unwrap();
        block_on_with_controller(&await_controller, child).unwrap()
      })
      .unwrap_or_else(|_| panic!("runtime must accept the blocking owner"));
    owner_done_tx
      .send(futures::executor::block_on(outer))
      .unwrap();
  });

  let owner_thread = owner_awaiting_rx
    .recv_timeout(Duration::from_secs(1))
    .unwrap();
  wait_until(
    "the blocking owner to park while awaiting the cross-driver child",
    || {
      executor
        .stop
        .parkers
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
        .filter_map(Weak::upgrade)
        .any(|parker| parker.state.load(Ordering::SeqCst) == PARKER_SLEEPING)
    },
  );
  release_child_tx.send(()).unwrap();

  assert_eq!(
    blocking_ran_rx
      .recv_timeout(Duration::from_secs(2))
      .unwrap(),
    owner_thread,
    "the exact descendant must be serviced by the lane-owning driver"
  );
  assert_eq!(
    owner_done_rx
      .recv_timeout(Duration::from_secs(2))
      .expect("cross-driver blocking dependency must not deadlock")
      .unwrap(),
    42
  );
  release_driver_tx.send(()).unwrap();
  owner.join().unwrap();
  driver.join().unwrap();
  controller.shutdown().unwrap();
  assert_eq!(
    controller
      .metrics
      .blocking_tasks_started
      .load(Ordering::Relaxed),
    2
  );
  assert_eq!(
    controller
      .metrics
      .blocking_tasks_completed
      .load(Ordering::Relaxed),
    2
  );
  assert_eq!(
    controller
      .metrics
      .active_blocking_tasks
      .load(Ordering::Relaxed),
    0
  );
  assert_eq!(
    controller
      .metrics
      .max_active_blocking_tasks
      .load(Ordering::Relaxed),
    1,
    "cross-driver dependency service must reuse the owner's physical lane"
  );
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn current_thread_blocking_admission_rechecks_stop_under_lock() {
  use std::sync::mpsc;

  let controller = Arc::new(current_thread_controller(
    "current-thread-blocking-stop-race",
  ));
  let backend = controller.backend();
  let RuntimeExecutor::CurrentThread(executor) = &backend.executor else {
    panic!("configured CurrentThread backend must create a CurrentThread executor");
  };
  let executor = Arc::clone(executor);
  drop(backend);

  let ran = Arc::new(AtomicBool::new(false));
  let blocking_ran = Arc::clone(&ran);
  let (admission_locked_tx, admission_locked_rx) = mpsc::channel();
  let (release_admission_tx, release_admission_rx) = mpsc::channel();
  let (blocking_result_tx, blocking_result_rx) = mpsc::channel();
  let submit_controller = Arc::clone(&controller);
  let submitter = std::thread::spawn(move || {
    CURRENT_THREAD_BLOCKING_CLAIM_TEST_HOOK.with(|slot| {
      *slot.borrow_mut() = Some(Box::new(move || {
        admission_locked_tx.send(()).unwrap();
        release_admission_rx.recv().unwrap();
      }));
    });
    let handle = submit_controller
      .try_spawn_blocking(move || {
        blocking_ran.store(true, Ordering::SeqCst);
      })
      .unwrap_or_else(|_| panic!("the submission linearized before shutdown and must be accepted"));
    blocking_result_tx
      .send(futures::executor::block_on(handle))
      .unwrap();
  });
  admission_locked_rx
    .recv_timeout(Duration::from_secs(2))
    .expect("the blocking submitter must pause while holding the admission lock");

  let (shutdown_result_tx, shutdown_result_rx) = mpsc::channel();
  let shutdown_controller = Arc::clone(&controller);
  let shutdown = std::thread::spawn(move || {
    shutdown_result_tx
      .send(shutdown_controller.shutdown())
      .unwrap();
  });
  wait_until("CurrentThread shutdown to publish generation stop", || {
    executor.stop.is_stopping()
  });
  release_admission_tx.send(()).unwrap();

  let blocking_error = blocking_result_rx
    .recv_timeout(Duration::from_secs(2))
    .expect("the admitted blocking handle must resolve")
    .expect_err("stop publication must reject the blocking lane claim");
  assert_eq!(
    blocking_error.to_string(),
    "the async runtime stopped before the blocking task could start"
  );
  assert!(
    !ran.load(Ordering::SeqCst),
    "blocking work must not start after stop publication"
  );
  shutdown_result_rx
    .recv_timeout(Duration::from_secs(2))
    .expect("shutdown must finish after the rejected admission retires")
    .unwrap();
  submitter.join().unwrap();
  shutdown.join().unwrap();
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn current_thread_fifo_blocking_claim_rechecks_stop_under_lock() {
  use std::sync::mpsc;

  let executor = Arc::new(CurrentThreadExecutor::new(Arc::new(
    RuntimeMetrics::default(),
  )));
  let ran = Arc::new(AtomicBool::new(false));
  let job_ran = Arc::clone(&ran);
  {
    let mut state = executor
      .blocking_admission
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    state.queue.push(QueuedBlocking {
      id: BlockingJobId(u64::MAX - 71),
      run: Box::new(move || {
        job_ran.store(true, Ordering::SeqCst);
      }),
    });
  }

  let (claim_locked_tx, claim_locked_rx) = mpsc::channel();
  let (release_claim_tx, release_claim_rx) = mpsc::channel();
  let (claim_result_tx, claim_result_rx) = mpsc::channel();
  let claim_executor = Arc::clone(&executor);
  let claimant = std::thread::spawn(move || {
    CURRENT_THREAD_BLOCKING_CLAIM_TEST_HOOK.with(|slot| {
      *slot.borrow_mut() = Some(Box::new(move || {
        claim_locked_tx.send(()).unwrap();
        release_claim_rx.recv().unwrap();
      }));
    });
    claim_result_tx
      .send(claim_executor.run_one_blocking())
      .unwrap();
  });
  claim_locked_rx
    .recv_timeout(Duration::from_secs(2))
    .expect("the FIFO claimant must pause while holding the admission lock");

  executor.stop.begin_shutdown();
  release_claim_tx.send(()).unwrap();
  assert!(
    !claim_result_rx
      .recv_timeout(Duration::from_secs(2))
      .expect("the stopped FIFO claim must finish"),
    "stop publication must reject the queued FIFO claim"
  );
  claimant.join().unwrap();
  assert!(
    !ran.load(Ordering::SeqCst),
    "queued FIFO work must not start after stop publication"
  );
  assert!(
    !executor
      .blocking_admission
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner)
      .queue
      .is_empty(),
    "the rejected FIFO job must remain queued for shutdown cancellation"
  );

  executor.close_blocking_admission();
  assert!(
    executor
      .blocking_admission
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner)
      .queue
      .is_empty()
  );
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn current_thread_fifo_blocking_claim_rechecks_terminal_cancellation_under_lock() {
  use std::sync::mpsc;

  let executor = Arc::new(CurrentThreadExecutor::new(Arc::new(
    RuntimeMetrics::default(),
  )));
  let ran = Arc::new(AtomicBool::new(false));
  let job_ran = Arc::clone(&ran);
  {
    let mut state = executor
      .blocking_admission
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    state.queue.push(QueuedBlocking {
      id: BlockingJobId(u64::MAX - 73),
      run: Box::new(move || {
        job_ran.store(true, Ordering::SeqCst);
      }),
    });
  }

  let (claim_locked_tx, claim_locked_rx) = mpsc::channel();
  let (release_claim_tx, release_claim_rx) = mpsc::channel();
  let (claim_result_tx, claim_result_rx) = mpsc::channel();
  let claim_executor = Arc::clone(&executor);
  let claimant = std::thread::spawn(move || {
    CURRENT_THREAD_BLOCKING_CLAIM_TEST_HOOK.with(|slot| {
      *slot.borrow_mut() = Some(Box::new(move || {
        claim_locked_tx.send(()).unwrap();
        release_claim_rx.recv().unwrap();
      }));
    });
    claim_result_tx
      .send(claim_executor.run_one_blocking())
      .unwrap();
  });
  claim_locked_rx
    .recv_timeout(Duration::from_secs(2))
    .expect("the FIFO claimant must pause while holding the admission lock");

  let (cancellation_published_tx, cancellation_published_rx) = mpsc::channel();
  let (cancellation_done_tx, cancellation_done_rx) = mpsc::channel();
  let cancelling_executor = Arc::clone(&executor);
  let cancellation = std::thread::spawn(move || {
    let cancelling = cancelling_executor
      .begin_failed_dispatch_cancellation()
      .expect("the test must publish terminal dispatch cancellation");
    cancellation_published_tx.send(()).unwrap();
    cancelling_executor.cancel_work_after_host_dispatch_failure(cancelling);
    cancellation_done_tx.send(()).unwrap();
  });
  cancellation_published_rx
    .recv_timeout(Duration::from_secs(2))
    .expect("terminal dispatch cancellation must publish before queue cancellation");
  assert!(executor.cancelling_failed_dispatch.load(Ordering::Acquire));
  assert!(
    matches!(
      cancellation_done_rx.try_recv(),
      Err(mpsc::TryRecvError::Empty)
    ),
    "terminal cancellation must wait for the blocking-admission lock"
  );

  release_claim_tx.send(()).unwrap();
  assert!(
    !claim_result_rx
      .recv_timeout(Duration::from_secs(2))
      .expect("the cancelled FIFO claim must finish"),
    "terminal cancellation publication must reject the queued FIFO claim"
  );
  cancellation_done_rx
    .recv_timeout(Duration::from_secs(2))
    .expect("terminal cancellation must drain the rejected FIFO job");
  claimant.join().unwrap();
  cancellation.join().unwrap();

  assert!(
    !ran.load(Ordering::SeqCst),
    "terminally cancelled FIFO work must not start"
  );
  assert!(
    executor
      .blocking_admission
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner)
      .queue
      .is_empty(),
    "terminal cancellation must drain the rejected FIFO job"
  );
  assert!(!executor.cancelling_failed_dispatch.load(Ordering::Acquire));
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn current_thread_owned_blocking_claim_rechecks_stop_under_lock() {
  use std::sync::mpsc;

  let executor = Arc::new(CurrentThreadExecutor::new(Arc::new(
    RuntimeMetrics::default(),
  )));
  let owner = executor.fresh_owner_token();
  let job = BlockingJobId(u64::MAX - 72);
  let ran = Arc::new(AtomicBool::new(false));
  let job_ran = Arc::clone(&ran);
  {
    let mut state = executor
      .blocking_admission
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    state.owner = Some(owner);
    state.queue.push(QueuedBlocking {
      id: job,
      run: Box::new(move || {
        job_ran.store(true, Ordering::SeqCst);
      }),
    });
  }
  let dependency = Arc::new(TaskDependency::new(u64::MAX, Some(owner)));
  dependency.set_owned(BlockingDependency {
    job,
    owner: Some(owner),
  });

  let (claim_locked_tx, claim_locked_rx) = mpsc::channel();
  let (release_claim_tx, release_claim_rx) = mpsc::channel();
  let (claim_result_tx, claim_result_rx) = mpsc::channel();
  let claim_executor = Arc::clone(&executor);
  let claim_dependency = Arc::clone(&dependency);
  let claimant = std::thread::spawn(move || {
    let _owner = claim_executor.enter_blocking_owner(owner, false);
    CURRENT_THREAD_BLOCKING_CLAIM_TEST_HOOK.with(|slot| {
      *slot.borrow_mut() = Some(Box::new(move || {
        claim_locked_tx.send(()).unwrap();
        release_claim_rx.recv().unwrap();
      }));
    });
    claim_result_tx
      .send(claim_executor.try_run_owned_blocking(&claim_dependency))
      .unwrap();
  });
  claim_locked_rx
    .recv_timeout(Duration::from_secs(2))
    .expect("the owner claimant must pause while holding the admission lock");

  executor.stop.begin_shutdown();
  release_claim_tx.send(()).unwrap();
  assert!(
    !claim_result_rx
      .recv_timeout(Duration::from_secs(2))
      .expect("the stopped owner claim must finish"),
    "stop publication must reject the exact-owner claim"
  );
  claimant.join().unwrap();
  assert!(
    !ran.load(Ordering::SeqCst),
    "queued exact-owner work must not start after stop publication"
  );
  assert!(
    !executor
      .blocking_admission
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner)
      .queue
      .is_empty(),
    "the rejected exact-owner job must remain queued for shutdown cancellation"
  );

  executor
    .blocking_admission
    .state
    .lock()
    .unwrap_or_else(std::sync::PoisonError::into_inner)
    .owner = None;
  executor.close_blocking_admission();
  assert!(
    executor
      .blocking_admission
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner)
      .queue
      .is_empty()
  );
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn current_thread_owned_blocking_claim_rechecks_terminal_cancellation_under_lock() {
  use std::sync::mpsc;

  let executor = Arc::new(CurrentThreadExecutor::new(Arc::new(
    RuntimeMetrics::default(),
  )));
  let owner = executor.fresh_owner_token();
  let job = BlockingJobId(u64::MAX - 74);
  let ran = Arc::new(AtomicBool::new(false));
  let job_ran = Arc::clone(&ran);
  {
    let mut state = executor
      .blocking_admission
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    state.owner = Some(owner);
    state.queue.push(QueuedBlocking {
      id: job,
      run: Box::new(move || {
        job_ran.store(true, Ordering::SeqCst);
      }),
    });
  }
  let dependency = Arc::new(TaskDependency::new(u64::MAX, Some(owner)));
  dependency.set_owned(BlockingDependency {
    job,
    owner: Some(owner),
  });

  let (claim_locked_tx, claim_locked_rx) = mpsc::channel();
  let (release_claim_tx, release_claim_rx) = mpsc::channel();
  let (claim_result_tx, claim_result_rx) = mpsc::channel();
  let claim_executor = Arc::clone(&executor);
  let claim_dependency = Arc::clone(&dependency);
  let claimant = std::thread::spawn(move || {
    let _owner = claim_executor.enter_blocking_owner(owner, false);
    CURRENT_THREAD_BLOCKING_CLAIM_TEST_HOOK.with(|slot| {
      *slot.borrow_mut() = Some(Box::new(move || {
        claim_locked_tx.send(()).unwrap();
        release_claim_rx.recv().unwrap();
      }));
    });
    claim_result_tx
      .send(claim_executor.try_run_owned_blocking(&claim_dependency))
      .unwrap();
  });
  claim_locked_rx
    .recv_timeout(Duration::from_secs(2))
    .expect("the owner claimant must pause while holding the admission lock");

  let (cancellation_published_tx, cancellation_published_rx) = mpsc::channel();
  let (cancellation_done_tx, cancellation_done_rx) = mpsc::channel();
  let cancelling_executor = Arc::clone(&executor);
  let cancellation = std::thread::spawn(move || {
    let cancelling = cancelling_executor
      .begin_failed_dispatch_cancellation()
      .expect("the test must publish terminal dispatch cancellation");
    cancellation_published_tx.send(()).unwrap();
    cancelling_executor.cancel_work_after_host_dispatch_failure(cancelling);
    cancellation_done_tx.send(()).unwrap();
  });
  cancellation_published_rx
    .recv_timeout(Duration::from_secs(2))
    .expect("terminal dispatch cancellation must publish before queue cancellation");
  assert!(executor.cancelling_failed_dispatch.load(Ordering::Acquire));
  assert!(
    matches!(
      cancellation_done_rx.try_recv(),
      Err(mpsc::TryRecvError::Empty)
    ),
    "terminal cancellation must wait for the blocking-admission lock"
  );

  release_claim_tx.send(()).unwrap();
  assert!(
    !claim_result_rx
      .recv_timeout(Duration::from_secs(2))
      .expect("the cancelled owner claim must finish"),
    "terminal cancellation publication must reject the exact-owner claim"
  );
  cancellation_done_rx
    .recv_timeout(Duration::from_secs(2))
    .expect("terminal cancellation must drain the rejected exact-owner job");
  claimant.join().unwrap();
  cancellation.join().unwrap();

  assert!(
    !ran.load(Ordering::SeqCst),
    "terminally cancelled exact-owner work must not start"
  );
  assert!(
    executor
      .blocking_admission
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner)
      .queue
      .is_empty(),
    "terminal cancellation must drain the rejected exact-owner job"
  );
  assert!(!executor.cancelling_failed_dispatch.load(Ordering::Acquire));
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn current_thread_shutdown_cancels_waiting_blocking_work() {
  use std::sync::mpsc;

  struct DropSignal(mpsc::Sender<()>);

  impl Drop for DropSignal {
    fn drop(&mut self) {
      let _ = self.0.send(());
    }
  }

  let controller = Arc::new(current_thread_controller(
    "current-thread-blocking-shutdown",
  ));
  let backend = controller.backend();
  let (first_started_tx, first_started_rx) = mpsc::channel();
  let (release_first_tx, release_first_rx) = mpsc::channel();
  let first_controller = Arc::clone(&controller);
  let first = std::thread::spawn(move || {
    let handle = first_controller
      .try_spawn_blocking(move || {
        first_started_tx.send(()).unwrap();
        release_first_rx.recv().unwrap();
      })
      .unwrap_or_else(|_| panic!("the running blocking call must be accepted"));
    futures::executor::block_on(handle)
  });
  first_started_rx
    .recv_timeout(Duration::from_secs(1))
    .unwrap();

  let waiting_ran = Arc::new(AtomicBool::new(false));
  let waiting_ran_task = Arc::clone(&waiting_ran);
  let (waiting_dropped_tx, waiting_dropped_rx) = mpsc::channel();
  let waiting_drop = DropSignal(waiting_dropped_tx);
  let (waiting_result_tx, waiting_result_rx) = mpsc::channel();
  let waiting_controller = Arc::clone(&controller);
  let waiting = std::thread::spawn(move || {
    let handle = waiting_controller
      .try_spawn_blocking(move || {
        let _waiting_drop = waiting_drop;
        waiting_ran_task.store(true, Ordering::SeqCst);
      })
      .unwrap_or_else(|_| panic!("the waiting blocking call must be accepted"));
    waiting_result_tx
      .send(futures::executor::block_on(handle))
      .unwrap();
  });
  wait_until("both CurrentThread blocking calls to be accepted", || {
    backend
      .work
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner)
      .active
      == 2
  });

  let (shutdown_tx, shutdown_rx) = mpsc::channel();
  let shutdown_controller = Arc::clone(&controller);
  let shutdown = std::thread::spawn(move || {
    shutdown_tx.send(shutdown_controller.shutdown()).unwrap();
  });
  waiting_dropped_rx
    .recv_timeout(Duration::from_secs(1))
    .expect("shutdown must destroy blocking work waiting for the CurrentThread lane");
  assert!(
    !waiting_ran.load(Ordering::SeqCst),
    "waiting blocking work must not start"
  );
  assert!(
    waiting_result_rx
      .recv_timeout(Duration::from_secs(1))
      .unwrap()
      .is_err(),
    "the waiting blocking handle must resolve as cancelled"
  );
  assert!(
    shutdown_rx
      .recv_timeout(Duration::from_millis(100))
      .is_err(),
    "shutdown must still wait for the blocking closure that already owns the lane"
  );

  release_first_tx.send(()).unwrap();
  first.join().unwrap().unwrap();
  waiting.join().unwrap();
  shutdown_rx
    .recv_timeout(Duration::from_secs(1))
    .unwrap()
    .unwrap();
  shutdown.join().unwrap();
  assert_eq!(
    controller
      .metrics
      .blocking_tasks_started
      .load(Ordering::Relaxed),
    1
  );
  assert_eq!(
    controller
      .metrics
      .blocking_tasks_completed
      .load(Ordering::Relaxed),
    1
  );
  assert_eq!(
    controller
      .metrics
      .active_blocking_tasks
      .load(Ordering::Relaxed),
    0
  );
}

#[cfg(all(napi_runtime_os_threads, panic = "unwind"))]
#[test]
fn current_thread_blocking_result_panic_payload_retains_generation_identity() {
  use std::{panic::panic_any, sync::mpsc};

  struct ReentrantPayload {
    controller: Arc<RuntimeController>,
    result: mpsc::Sender<(Option<u64>, Result<(), RuntimeConfigError>)>,
  }

  impl Drop for ReentrantPayload {
    fn drop(&mut self) {
      let generation = ACTIVE_RUNTIME_GENERATION.with(std::cell::Cell::get);
      let shutdown = self.controller.shutdown();
      self.result.send((generation, shutdown)).unwrap();
    }
  }

  struct PanicPayloadOnDrop(Option<ReentrantPayload>);

  impl Drop for PanicPayloadOnDrop {
    fn drop(&mut self) {
      panic_any(self.0.take().expect("the result must panic only once"));
    }
  }

  let controller = Arc::new(current_thread_controller(
    "current-thread-panic-payload-generation",
  ));
  let backend = controller.backend();
  let generation = backend.generation();
  let RuntimeExecutor::CurrentThread(executor) = &backend.executor else {
    panic!("configured CurrentThread backend must create a CurrentThread executor");
  };
  let executor = Arc::clone(executor);
  drop(backend);

  // Hold the physical lane long enough to force scheduler-owned delivery.
  // Dropping the receiver then makes the queued sender destroy the result.
  let owner = executor.fresh_owner_token();
  executor
    .blocking_admission
    .state
    .lock()
    .unwrap_or_else(std::sync::PoisonError::into_inner)
    .owner = Some(owner);
  let (result_tx, result_rx) = mpsc::channel();
  let payload_controller = Arc::clone(&controller);
  let handle = controller
    .try_spawn_blocking(move || {
      PanicPayloadOnDrop(Some(ReentrantPayload {
        controller: payload_controller,
        result: result_tx,
      }))
    })
    .unwrap_or_else(|_| panic!("the CurrentThread runtime must accept blocking work"));
  drop(handle);
  executor
    .blocking_admission
    .state
    .lock()
    .unwrap_or_else(std::sync::PoisonError::into_inner)
    .owner = None;
  let dispatch = current_thread_dispatch(&executor);
  controller.drive_current_thread_dispatch(dispatch, false);

  let (observed_generation, shutdown) = result_rx
    .recv_timeout(Duration::from_secs(1))
    .expect("the caught result panic payload must be destroyed in the scheduler turn");
  assert_eq!(observed_generation, Some(generation));
  let error = shutdown.expect_err("payload destruction is still work in the active generation");
  assert!(error.to_string().contains("work running on that runtime"));
  controller.shutdown().unwrap();
}

#[cfg(panic = "unwind")]
#[test]
fn current_thread_detached_blocking_result_drop_is_contained() {
  use std::sync::mpsc;

  struct PanicOnDrop(mpsc::Sender<()>);

  impl Drop for PanicOnDrop {
    fn drop(&mut self) {
      self.0.send(()).unwrap();
      panic!("intentional CurrentThread blocking result destructor panic");
    }
  }

  let controller = current_thread_controller("current-thread-blocking-result-drop");
  let (dropped_tx, dropped_rx) = mpsc::channel();
  let handle = controller
    .try_spawn_blocking(move || PanicOnDrop(dropped_tx))
    .unwrap_or_else(|_| panic!("the CurrentThread runtime must accept blocking work"));

  let result = catch_unwind(AssertUnwindSafe(|| drop(handle)));
  dropped_rx
    .recv_timeout(Duration::from_secs(1))
    .expect("dropping the detached handle must reclaim its blocking result");
  assert!(
    result.is_ok(),
    "the blocking result destructor panic must be contained"
  );
  controller.shutdown().unwrap();
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn current_thread_queues_concurrent_blocking_admission() {
  // A second OS thread submitting `spawn_blocking` while the lane owner
  // runs, carrying no `ambient_owner`. The gate that decides this used to
  // read `target_family = "wasm"` while its comment argued "threadless", so
  // on a threaded wasm build the closure was dropped and the handle
  // resolved to "the async runtime stopped before the blocking task could
  // start". It must be QUEUED and serviced on a later host turn.
  use std::sync::mpsc;

  let executor = Arc::new(CurrentThreadExecutor::new(Arc::new(
    RuntimeMetrics::default(),
  )));
  let work = GenerationWork::new();
  let (outcome_tx, outcome_rx) = mpsc::channel();

  let owner_registration = work
    .try_register_work()
    .expect("the lane owner's blocking job must be accepted");
  let concurrent_work = Arc::clone(&work);
  let concurrent_executor = Arc::clone(&executor);
  let task_executor = Arc::clone(&executor);
  let wake_executor = Arc::clone(&executor);
  let (runnable, task) = async_task::spawn(
    async move {
      let concurrent = task_executor
        .schedule_blocking(
          move || {
            std::thread::spawn(move || {
              let registration = concurrent_work
                .try_register_work()
                .expect("the concurrent blocking job must be accepted");
              concurrent_executor.schedule_blocking(|| 7usize, registration)
            })
            .join()
            .expect("the concurrent submitter thread must finish")
          },
          owner_registration,
        )
        .await
        .expect("the lane owner's blocking job must finish");
      let _ = outcome_tx.send(concurrent.await);
    },
    move |runnable| wake_executor.schedule(runnable),
  );

  executor.schedule(runnable);
  let mut turns = 0usize;
  let outcome = loop {
    executor.drive_host_turn();
    if let Ok(outcome) = outcome_rx.try_recv() {
      break outcome;
    }
    turns += 1;
    assert!(
      turns <= 8,
      "queued blocking admission must make bounded host-turn progress"
    );
  };
  futures::executor::block_on(task);
  assert_eq!(
    outcome.expect("a concurrent blocking submission must be queued, not rejected"),
    7
  );
}
