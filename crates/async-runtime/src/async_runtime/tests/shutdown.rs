use super::*;

#[cfg(napi_runtime_os_threads)]
#[test]
fn multi_thread_parking_shutdown_wake_does_not_repoll_user_future() {
  use std::sync::mpsc;

  let executor = multi_thread_executor(2, None, "parking-stop-before-poll");
  let polls = Arc::new(AtomicUsize::new(0));
  let (first_poll_tx, first_poll_rx) = mpsc::channel();
  let (outcome_tx, outcome_rx) = mpsc::channel();
  let driver_executor = Arc::clone(&executor);
  let driver_polls = Arc::clone(&polls);
  let driver = std::thread::spawn(move || {
    let mut future = std::pin::pin!(StopPollProbe {
      polls: driver_polls,
      first_poll: Some(first_poll_tx)
    });
    outcome_tx
      .send(driver_executor.block_on(future.as_mut()))
      .unwrap();
  });

  first_poll_rx.recv_timeout(Duration::from_secs(2)).unwrap();
  wait_for_generation_parker_to_sleep(&executor.stop);
  executor.stop.begin_shutdown();

  assert_eq!(
    outcome_rx.recv_timeout(Duration::from_secs(2)).unwrap(),
    BlockOnOutcome::Stopped
  );
  driver.join().unwrap();
  assert_eq!(
    polls.load(Ordering::SeqCst),
    1,
    "a shutdown wake must be checked before the next parking block_on user poll"
  );
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn multi_thread_cooperative_shutdown_wake_does_not_repoll_user_future() {
  use std::sync::mpsc;

  let executor = multi_thread_executor(2, None, "cooperative-stop-before-poll");
  let polls = Arc::new(AtomicUsize::new(0));
  let (first_poll_tx, first_poll_rx) = mpsc::channel();
  let (outcome_tx, outcome_rx) = mpsc::channel();
  let driver_executor = Arc::clone(&executor);
  let driver_polls = Arc::clone(&polls);
  let driver = std::thread::spawn(move || {
    let _on_pool = OnPoolWorkerGuard::enter(driver_executor.id);
    let mut future = std::pin::pin!(StopPollProbe {
      polls: driver_polls,
      first_poll: Some(first_poll_tx)
    });
    outcome_tx
      .send(driver_executor.block_on(future.as_mut()))
      .unwrap();
  });

  first_poll_rx.recv_timeout(Duration::from_secs(2)).unwrap();
  wait_for_generation_parker_to_sleep(&executor.stop);
  executor.stop.begin_shutdown();

  assert_eq!(
    outcome_rx.recv_timeout(Duration::from_secs(2)).unwrap(),
    BlockOnOutcome::Stopped
  );
  driver.join().unwrap();
  assert_eq!(
    polls.load(Ordering::SeqCst),
    1,
    "a shutdown wake must be checked before the next cooperative user poll"
  );
}

/// MultiThread twin of
/// `current_thread_shutdown_does_not_drop_in_flight_rejected_runnable_inline`.
/// The same wake is in flight when shutdown starts: B's schedule closure
/// runs inside `futures::Shared`'s notifier, under its `wakers` mutex, and
/// B's future owns a clone of that `Shared`. `MultiThreadExecutor::schedule`
/// has no closed-queue branch: the late runnable is pushed to the injector
/// (or the worker's LIFO slot) exactly like any other, and the drainer that
/// claims it under the published stop cancels it on its own stack
/// (`claim_runnable` -> `RunnableClaim::Cancel` -> `cancel_runnable`). That
/// stack never holds `wakers`, so the drop only waits for the waker thread
/// to leave the notifier. This pins that shape: a closed-queue rejection
/// added to `schedule` that dropped the runnable inline would deadlock
/// here, exactly as the CurrentThread executor did.
#[cfg(napi_runtime_os_threads)]
#[test]
fn multi_thread_shutdown_does_not_drop_in_flight_rejected_runnable_inline() {
  use std::{
    sync::{Barrier, mpsc},
    time::Duration,
  };

  let (done_tx, done_rx) = mpsc::channel();
  std::thread::spawn(move || {
    let metrics = Arc::new(RuntimeMetrics::default());
    let options = RuntimeOptions {
      flavor: RuntimeFlavor::MultiThread,
      worker_threads: 2,
      max_blocking_tasks: 1,
      thread_name_prefix: "mt-inline-drop".to_string(),
      park_deadline: None,
      drain_linger: DEFAULT_DRAIN_LINGER,
    };
    let executor = Arc::new(MultiThreadExecutor::new(&options, Arc::clone(&metrics)).unwrap());
    let backend =
      RuntimeBackend::from_executor(RuntimeExecutor::MultiThread(Arc::clone(&executor)));
    let generation = backend.generation();

    // Task A: registered like production work; its JoinHandle is shared.
    let (abort_a, guard_a) = backend
      .work
      .try_register_async()
      .expect("the backend must accept work");
    let scheduler_a = Arc::clone(&executor);
    let (runnable_a, task_a) = async_task::spawn(
      RegisteredTaskFuture::new(
        Abortable::new(std::future::pending::<()>(), abort_a),
        guard_a,
        generation,
      ),
      move |runnable| scheduler_a.schedule(runnable),
    );
    let shared = async move { task_a.fallible().await.is_some() }
      .boxed()
      .shared();
    let shared_for_b = shared.clone();

    // Task B: registered and abortable too, awaiting a clone of that Shared.
    // Its schedule closure pauses before it reaches the executor, exactly
    // where a waker thread may be descheduled while shutdown runs.
    let (abort_b, guard_b) = backend
      .work
      .try_register_async()
      .expect("the backend must accept work");
    let wake_in_flight = Arc::new(Barrier::new(2));
    let wake_release = Arc::new(Barrier::new(2));
    let scheduler_b = Arc::clone(&executor);
    let (runnable_b, task_b) = async_task::spawn(
      RegisteredTaskFuture::new(
        Abortable::new(
          async move {
            shared_for_b.await;
          },
          abort_b,
        ),
        guard_b,
        generation,
      ),
      {
        let wake_in_flight = Arc::clone(&wake_in_flight);
        let wake_release = Arc::clone(&wake_release);
        move |runnable| {
          wake_in_flight.wait();
          wake_release.wait();
          scheduler_b.schedule(runnable);
        }
      },
    );
    // The first poll runs on a pool drainer; wait until B has parked on the
    // Shared and left the drainer, so the wake below is a real re-schedule
    // from the notifier rather than a wake-while-running that the drainer
    // would re-publish from its own stack.
    executor.schedule(runnable_b);
    wait_until("B parked after its first poll", || {
      metrics.runnable_polls.load(Ordering::SeqCst) == 1
        && metrics.active_runnables.load(Ordering::SeqCst) == 0
        && metrics.queued_runnables.load(Ordering::SeqCst) == 0
    });

    // Cancel A on another thread: closing A notifies its awaiter, and the
    // Shared notifier wakes B while holding `wakers`. B's schedule closure
    // then parks at the barrier with that lock still held.
    let waker_thread = std::thread::spawn(move || drop(runnable_a));
    wake_in_flight.wait();

    // Shutdown: `close_and_abort` aborts B, which is already SCHEDULED, so
    // the abort wake is a no-op; the stop is then published.
    backend.begin_shutdown();
    wake_release.wait();
    backend.wait_until_idle();

    waker_thread
      .join()
      .expect("the waker thread must not panic");
    assert_eq!(metrics.queued_runnables.load(Ordering::SeqCst), 0);
    assert!(
      futures::executor::block_on(task_b.fallible()).is_none(),
      "B's late wake must still cancel B"
    );
    assert_eq!(backend.work.state.lock().unwrap().active, 0);
    drop(shared);
    done_tx.send(()).unwrap();
  });
  done_rx
    .recv_timeout(Duration::from_secs(5))
    .expect("shutdown deadlocked: inline runnable drop re-entered a waker lock");
}

/// Whether this toolchain's std runs `thread_local!` destructors when a
/// thread exits, before `join()` returns. Rust 1.99.0 stopped doing that
/// on `wasm32-wasip1-threads`: rust-lang/rust#160868 moved the target into
/// the "leak everything" TLS guard (`sys/thread_local/mod.rs`), so no
/// destructor runs at all and there is no destructor completion for the
/// worker-join barrier to include. Rust 1.98 and earlier ran them through a
/// pthread key, which `pthread_join` waits for.
#[cfg(napi_runtime_wasi_threads)]
fn std_runs_tls_destructors_before_join() -> bool {
  struct Probe(Arc<AtomicBool>);
  impl Drop for Probe {
    fn drop(&mut self) {
      self.0.store(true, Ordering::SeqCst);
    }
  }
  thread_local! {
    static PROBE: std::cell::RefCell<Option<Probe>> = const { std::cell::RefCell::new(None) };
  }
  let ran = Arc::new(AtomicBool::new(false));
  let probe = Probe(Arc::clone(&ran));
  std::thread::spawn(move || PROBE.with(|slot| *slot.borrow_mut() = Some(probe)))
    .join()
    .unwrap();
  ran.load(Ordering::SeqCst)
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn accepted_current_thread_submission_destruction_blocks_shutdown_and_restart() {
  use std::sync::mpsc;

  struct BlockingDropFuture {
    work: Arc<GenerationWork>,
    entered: mpsc::Sender<(Option<u64>, usize)>,
    release: mpsc::Receiver<()>,
  }

  impl Future for BlockingDropFuture {
    type Output = ();

    fn poll(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<()> {
      Poll::Pending
    }
  }

  impl Drop for BlockingDropFuture {
    fn drop(&mut self) {
      let active = self
        .work
        .state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .active;
      self
        .entered
        .send((ACTIVE_RUNTIME_GENERATION.with(std::cell::Cell::get), active))
        .unwrap();
      self.release.recv().unwrap();
    }
  }

  let controller = Arc::new(current_thread_controller("accepted-submission-drop"));
  let backend = controller.backend();
  let old_generation = backend.generation();
  let work = Arc::clone(&backend.work);
  let RuntimeExecutor::CurrentThread(executor) = &backend.executor else {
    panic!("configured CurrentThread backend must create a CurrentThread executor");
  };
  let executor = Arc::clone(executor);
  drop(backend);

  let (registered_tx, registered_rx) = mpsc::channel();
  let (release_submission_tx, release_submission_rx) = mpsc::channel();
  let (drop_entered_tx, drop_entered_rx) = mpsc::channel();
  let (release_drop_tx, release_drop_rx) = mpsc::channel();
  let submit_controller = Arc::clone(&controller);
  let submit_work = Arc::clone(&work);
  let submitter = std::thread::spawn(move || {
    AFTER_ASYNC_WORK_REGISTRATION_TEST_HOOK.with(|slot| {
      *slot.borrow_mut() = Some(Box::new(move || {
        registered_tx.send(()).unwrap();
        release_submission_rx.recv().unwrap();
      }));
    });
    submit_controller
      .try_spawn_detached(BlockingDropFuture {
        work: submit_work,
        entered: drop_entered_tx,
        release: release_drop_rx,
      })
      .unwrap_or_else(|_| panic!("the submission linearized before shutdown and must be accepted"));
  });
  registered_rx
    .recv_timeout(Duration::from_secs(2))
    .expect("the submitting thread must register generation work before shutdown");

  let (shutdown_tx, shutdown_rx) = mpsc::channel();
  let shutdown_controller = Arc::clone(&controller);
  let shutdown = std::thread::spawn(move || {
    shutdown_tx.send(shutdown_controller.shutdown()).unwrap();
  });
  wait_until("CurrentThread shutdown to close the runnable queue", || {
    executor
      .queue
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner)
      .closed
  });
  release_submission_tx.send(()).unwrap();

  let (drop_generation, active_during_drop) = drop_entered_rx
    .recv_timeout(Duration::from_secs(2))
    .expect("the closed queue must destroy the accepted unpolled future");
  assert_eq!(drop_generation, Some(old_generation));
  assert_eq!(
    active_during_drop, 1,
    "accepted generation work must remain registered through user future destruction"
  );

  let (start_tx, start_rx) = mpsc::channel();
  let start_controller = Arc::clone(&controller);
  let starter = std::thread::spawn(move || {
    start_tx.send(start_controller.start()).unwrap();
  });
  let early_shutdown = shutdown_rx.recv_timeout(Duration::from_millis(200)).ok();
  let early_start = start_rx.recv_timeout(Duration::from_millis(200)).ok();
  let shutdown_overlapped = early_shutdown.is_some();
  let restart_overlapped = early_start.is_some();

  release_drop_tx.send(()).unwrap();
  submitter.join().unwrap();
  let shutdown_result = early_shutdown.unwrap_or_else(|| {
    shutdown_rx
      .recv_timeout(Duration::from_secs(2))
      .expect("shutdown must finish after drop")
  });
  shutdown_result.unwrap();
  shutdown.join().unwrap();
  let start_result = early_start.unwrap_or_else(|| {
    start_rx
      .recv_timeout(Duration::from_secs(2))
      .expect("restart must follow shutdown")
  });
  start_result.unwrap();
  starter.join().unwrap();

  assert!(
    !shutdown_overlapped,
    "shutdown must not publish Stopped while an accepted old-generation future is being destroyed"
  );
  assert!(
    !restart_overlapped,
    "restart must not create a new generation while an accepted old-generation future is being destroyed"
  );
  assert_ne!(controller.backend().generation(), old_generation);
  controller.shutdown().unwrap();
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn accepted_multi_thread_blocking_destruction_blocks_shutdown_and_restart() {
  use std::sync::mpsc;

  struct BlockingDrop {
    work: Arc<GenerationWork>,
    entered: mpsc::Sender<(Option<u64>, usize)>,
    release: mpsc::Receiver<()>,
  }

  impl Drop for BlockingDrop {
    fn drop(&mut self) {
      let active = self
        .work
        .state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .active;
      self
        .entered
        .send((ACTIVE_RUNTIME_GENERATION.with(std::cell::Cell::get), active))
        .unwrap();
      self.release.recv().unwrap();
    }
  }

  let controller = Arc::new(multi_thread_controller(
    "accepted-blocking-submission-drop",
    2,
    1,
  ));
  let backend = controller.backend();
  let old_generation = backend.generation();
  let work = Arc::clone(&backend.work);
  let RuntimeExecutor::MultiThread(executor) = &backend.executor else {
    panic!("configured MultiThread backend must create a MultiThread executor");
  };
  let executor = Arc::downgrade(executor);
  drop(backend);

  let (registered_tx, registered_rx) = mpsc::channel();
  let (release_submission_tx, release_submission_rx) = mpsc::channel();
  let (drop_entered_tx, drop_entered_rx) = mpsc::channel();
  let (release_drop_tx, release_drop_rx) = mpsc::channel();
  let submit_controller = Arc::clone(&controller);
  let submitter = std::thread::spawn(move || {
    AFTER_BLOCKING_WORK_REGISTRATION_TEST_HOOK.with(|slot| {
      *slot.borrow_mut() = Some(Box::new(move || {
        registered_tx.send(()).unwrap();
        release_submission_rx.recv().unwrap();
      }));
    });
    let drop_signal = BlockingDrop {
      work,
      entered: drop_entered_tx,
      release: release_drop_rx,
    };
    let handle = submit_controller
      .try_spawn_blocking(move || {
        let _drop_signal = drop_signal;
      })
      .unwrap_or_else(|_| panic!("the submission linearized before shutdown and must be accepted"));
    assert!(
      futures::executor::block_on(handle).is_err(),
      "the executor must cancel work that reaches its queue after shutdown closed it"
    );
  });
  registered_rx
    .recv_timeout(Duration::from_secs(2))
    .expect("the submitting thread must register generation work before shutdown");

  let (shutdown_tx, shutdown_rx) = mpsc::channel();
  let shutdown_controller = Arc::clone(&controller);
  let shutdown = std::thread::spawn(move || {
    shutdown_tx.send(shutdown_controller.shutdown()).unwrap();
  });
  wait_until("MultiThread shutdown to close the blocking queue", || {
    executor
      .upgrade()
      .expect("the retiring executor must remain alive until shutdown completes")
      .blocking_queue
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner)
      .closed
  });
  release_submission_tx.send(()).unwrap();

  let (drop_generation, active_during_drop) = drop_entered_rx
    .recv_timeout(Duration::from_secs(2))
    .expect("the closed queue must destroy the accepted blocking closure");
  assert_eq!(drop_generation, Some(old_generation));
  assert_eq!(
    active_during_drop, 1,
    "accepted generation work must remain registered through blocking closure destruction"
  );

  let (start_tx, start_rx) = mpsc::channel();
  let start_controller = Arc::clone(&controller);
  let starter = std::thread::spawn(move || {
    start_tx.send(start_controller.start()).unwrap();
  });
  let early_shutdown = shutdown_rx.recv_timeout(Duration::from_millis(200)).ok();
  let early_start = start_rx.recv_timeout(Duration::from_millis(200)).ok();
  let shutdown_overlapped = early_shutdown.is_some();
  let restart_overlapped = early_start.is_some();

  release_drop_tx.send(()).unwrap();
  submitter.join().unwrap();
  let shutdown_result = early_shutdown.unwrap_or_else(|| {
    shutdown_rx
      .recv_timeout(Duration::from_secs(2))
      .expect("shutdown must finish after drop")
  });
  shutdown_result.unwrap();
  shutdown.join().unwrap();
  let start_result = early_start.unwrap_or_else(|| {
    start_rx
      .recv_timeout(Duration::from_secs(2))
      .expect("restart must follow shutdown")
  });
  start_result.unwrap();
  starter.join().unwrap();

  assert!(
    !shutdown_overlapped,
    "shutdown must not publish Stopped while accepted old-generation blocking captures are being destroyed"
  );
  assert!(
    !restart_overlapped,
    "restart must not create a new generation while accepted old-generation blocking captures are being destroyed"
  );
  assert_ne!(controller.backend().generation(), old_generation);
  controller.shutdown().unwrap();
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn multi_thread_shutdown_waits_for_worker_tls_destructors() {
  // Invariant: `shutdown()`'s worker retirement is a JOIN barrier that
  // includes worker TLS-destructor completion -- `wait_for_all_workers`
  // joins the OS threads, and an OS thread only becomes joinable after its
  // TLS destructors ran. Proven by RECORDING (an atomic bump) from each
  // worker's destructor and sampling the counter on the shutdown thread at
  // the very instant `shutdown()` returns: a barrier that excluded the
  // destructors would race that sample and fail loudly.
  //
  // The destructor must never do more than record. The previous shape
  // parked it on a condvar until the harness released it -- on Windows TLS
  // destructors run under the process loader lock, so the first parked
  // worker blocked the second from even ENTERING its destructor, the
  // release condition (both entered) became unsatisfiable, and the parked
  // destructor froze every thread spawn/exit in the process: the
  // whole-suite silent CI wedge (see the LOADER-LOCK RULE at
  // `WorkerTlsDropAction`).
  use std::sync::mpsc;

  if !platform_runs_thread_local_destructors() {
    eprintln!(
      "skipping: std does not run thread_local! destructors at thread exit on this target \
       (rust-lang/rust#163748), so there is no destructor completion for the join barrier to include"
    );
    return;
  }

  let controller = Arc::new(multi_thread_controller("lifecycle-worker-tls", 2, 1));
  let backend = controller.backend();
  let RuntimeExecutor::MultiThread(executor) = &backend.executor else {
    panic!("configured MultiThread backend must create a Rayon executor");
  };
  let worker_count = executor.pool.current_num_threads();
  let completed = Arc::new(AtomicUsize::new(0));
  let probe_completed = Arc::clone(&completed);
  executor.pool.broadcast(move |_| {
    WORKER_TLS_DROP_PROBE.with(|slot| {
      let previous = slot.borrow_mut().replace(WorkerTlsDropProbe {
        action: Some(WorkerTlsDropAction::Record {
          completed: Arc::clone(&probe_completed),
        }),
      });
      assert!(
        previous.is_none(),
        "each worker must install exactly one TLS drop probe"
      );
    });
  });
  drop(backend);

  assert_eq!(
    completed.load(Ordering::SeqCst),
    0,
    "no worker TLS destructor may run before shutdown retires the workers"
  );

  let (shutdown_tx, shutdown_rx) = mpsc::channel();
  let shutdown_controller = Arc::clone(&controller);
  let sample_completed = Arc::clone(&completed);
  let shutdown = std::thread::spawn(move || {
    let result = shutdown_controller.shutdown();
    // Sample on the SAME thread, before any further synchronization could
    // mask a barrier gap: at this instant every destructor must already
    // have recorded itself.
    let seen_at_return = sample_completed.load(Ordering::SeqCst);
    shutdown_tx.send((result, seen_at_return)).unwrap();
  });
  let (shutdown_result, seen_at_return) = shutdown_rx
    .recv_timeout(Duration::from_secs(10))
    .expect("shutdown must finish once worker TLS destructors have run");
  shutdown_result.unwrap();
  // On a std that never runs TLS destructors at thread exit there is no
  // completion to order; see `std_runs_tls_destructors_before_join`.
  #[cfg(not(napi_runtime_wasi_threads))]
  let destructors_run = true;
  #[cfg(napi_runtime_wasi_threads)]
  let destructors_run = std_runs_tls_destructors_before_join();
  if destructors_run {
    assert_eq!(
      seen_at_return, worker_count,
      "every worker TLS destructor must have completed before shutdown() returned: \
       the worker-join barrier must include TLS-destructor completion"
    );
  }
  join_within(
    "the shutdown thread exits after teardown",
    shutdown,
    Duration::from_secs(30),
  );
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn worker_tls_destructor_lifecycle_reentry_fails_fast_without_self_join() {
  if run_in_subprocess(
    worker_tls_destructor_lifecycle_reentry_fails_fast_without_self_join,
    "worker TLS lifecycle reentry must fail fast",
  ) {
    use std::sync::mpsc;

    let controller = Arc::new(multi_thread_controller("worker-tls-reentry", 2, 1));
    let backend = controller.backend();
    let RuntimeExecutor::MultiThread(executor) = &backend.executor else {
      panic!("configured MultiThread backend must create a Rayon executor");
    };
    let installed = Arc::new(AtomicBool::new(false));
    let (completed_tx, completed_rx) = mpsc::channel();
    let probe_controller = Arc::clone(&controller);
    let probe_installed = Arc::clone(&installed);
    executor.pool.broadcast(move |_| {
      if probe_installed.swap(true, Ordering::SeqCst) {
        return;
      }
      WORKER_TLS_DROP_PROBE.with(|slot| {
        let previous = slot.borrow_mut().replace(WorkerTlsDropProbe {
          action: Some(WorkerTlsDropAction::ReenterLifecycle {
            controller: Arc::clone(&probe_controller),
            completed: completed_tx.clone(),
          }),
        });
        assert!(
          previous.is_none(),
          "the selected worker must have no prior TLS probe"
        );
      });
    });
    assert!(
      installed.load(Ordering::SeqCst),
      "one worker must install the lifecycle probe"
    );
    drop(backend);

    controller
      .shutdown()
      .expect("external shutdown must join the retiring workers");
    let (start, shutdown) = completed_rx
      .recv_timeout(Duration::from_secs(2))
      .expect("the TLS destructor must complete both lifecycle reentry attempts");
    assert_eq!(
      start.unwrap_err(),
      "cannot restart the async runtime from work in the generation being stopped"
    );
    assert_eq!(
      shutdown.unwrap_err(),
      "cannot wait for async runtime shutdown from work in the generation being stopped"
    );
  }
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn multi_thread_shutdown_cancels_an_accepted_pending_task() {
  use std::sync::mpsc;

  struct DropSignal(mpsc::Sender<()>);
  impl Drop for DropSignal {
    fn drop(&mut self) {
      let _ = self.0.send(());
    }
  }

  let controller = multi_thread_controller("lifecycle-cancel", 2, 1);
  let (polled_tx, polled_rx) = mpsc::channel();
  let (dropped_tx, dropped_rx) = mpsc::channel();
  controller
    .try_spawn_detached(async move {
      let _drop_signal = DropSignal(dropped_tx);
      polled_tx.send(()).unwrap();
      std::future::pending::<()>().await;
    })
    .unwrap_or_else(|_| panic!("running runtime must accept the pending task"));
  polled_rx
    .recv_timeout(Duration::from_secs(5))
    .expect("the pending task must be polled before shutdown");

  controller
    .shutdown()
    .expect("shutdown must cancel accepted async work");
  dropped_rx
    .recv_timeout(Duration::from_secs(5))
    .expect("shutdown must drop the accepted task future before returning");
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn current_thread_shutdown_outranks_perpetual_self_wake() {
  use std::sync::mpsc;

  struct SelfWakingPending {
    entered: Option<mpsc::Sender<()>>,
  }

  impl Future for SelfWakingPending {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
      if let Some(entered) = self.entered.take() {
        entered.send(()).unwrap();
      }
      cx.waker().wake_by_ref();
      Poll::Pending
    }
  }

  let controller = Arc::new(current_thread_controller(
    "current-thread-self-wake-shutdown",
  ));
  let (entered_tx, entered_rx) = mpsc::channel();
  let (outcome_tx, outcome_rx) = mpsc::channel();
  let block_on_controller = Arc::clone(&controller);
  let runner = std::thread::spawn(move || {
    let mut future = std::pin::pin!(SelfWakingPending {
      entered: Some(entered_tx)
    });
    outcome_tx
      .send(block_on_controller.block_on(future.as_mut()))
      .unwrap();
  });
  entered_rx
    .recv_timeout(Duration::from_secs(2))
    .expect("the self-waking future must be polled before shutdown");

  let (shutdown_tx, shutdown_rx) = mpsc::channel();
  let shutdown_controller = Arc::clone(&controller);
  let shutdown = std::thread::spawn(move || {
    shutdown_tx.send(shutdown_controller.shutdown()).unwrap();
  });
  shutdown_rx
    .recv_timeout(Duration::from_secs(2))
    .expect("shutdown must outrank a stored self-wake permit")
    .unwrap();
  assert_eq!(
    outcome_rx
      .recv_timeout(Duration::from_secs(2))
      .expect("the raw block_on driver must report shutdown"),
    BlockOnOutcome::Stopped
  );
  runner.join().unwrap();
  shutdown.join().unwrap();
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn multi_thread_fifo_claim_after_stop_publication_cancels_without_polling() {
  use std::sync::mpsc;

  let controller = multi_thread_controller("stopped-fifo-claim", 2, 1);
  let backend = controller.backend();
  let executor = match &backend.executor {
    RuntimeExecutor::MultiThread(executor) => Arc::clone(executor),
    RuntimeExecutor::CurrentThread(_) => unreachable!(),
  };
  let release_workers = Arc::new((Mutex::new(false), Condvar::new()));
  let (worker_ready_tx, worker_ready_rx) = mpsc::channel();
  for _ in 0..2 {
    let worker_ready_tx = worker_ready_tx.clone();
    let release_workers = Arc::clone(&release_workers);
    executor.pool.spawn(move || {
      worker_ready_tx.send(()).unwrap();
      let (released, changed) = &*release_workers;
      let mut released = released
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
      while !*released {
        released = changed
          .wait(released)
          .unwrap_or_else(std::sync::PoisonError::into_inner);
      }
    });
  }
  drop(worker_ready_tx);
  for _ in 0..2 {
    worker_ready_rx
      .recv_timeout(Duration::from_secs(5))
      .expect("both workers must be occupied before the FIFO runnable is submitted");
  }
  drop(executor);
  drop(backend);

  let polls = Arc::new(AtomicUsize::new(0));
  let handle = controller.spawn(StopPollProbe {
    polls: Arc::clone(&polls),
    first_poll: None,
  });
  wait_until("the FIFO runnable to be queued", || {
    controller.metrics.queued_runnables.load(Ordering::SeqCst) == 1
  });

  let observed_queue = Arc::new(Mutex::new(None));
  let hook_observed_queue = Arc::clone(&observed_queue);
  let hook_metrics = Arc::clone(&controller.metrics);
  AFTER_GENERATION_STOP_PUBLICATION_TEST_HOOK.with(|slot| {
    *slot.borrow_mut() = Some(Box::new(move || {
      let (released, changed) = &*release_workers;
      *released
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = true;
      changed.notify_all();
      wait_until("the stopped FIFO runnable claim", || {
        hook_metrics.queued_runnables.load(Ordering::SeqCst) == 0
      });
      *hook_observed_queue
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) =
        Some(hook_metrics.queued_runnables.load(Ordering::SeqCst));
    }));
  });

  controller
    .shutdown()
    .expect("shutdown must cancel the stopped FIFO claim");
  assert_eq!(polls.load(Ordering::SeqCst), 0);
  assert_eq!(
    *observed_queue
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner),
    Some(0)
  );
  assert_eq!(
    controller.metrics.queued_runnables.load(Ordering::SeqCst),
    0
  );
  drop(handle);
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn multi_thread_lifo_claim_after_stop_publication_cancels_without_polling() {
  use std::sync::mpsc;

  let controller = multi_thread_controller("stopped-lifo-claim", 2, 1);
  let backend = controller.backend();
  let executor = match &backend.executor {
    RuntimeExecutor::MultiThread(executor) => Arc::clone(executor),
    RuntimeExecutor::CurrentThread(_) => unreachable!(),
  };
  let polls = Arc::new(AtomicUsize::new(0));
  let scheduler = Arc::downgrade(&executor);
  let (runnable, task) = async_task::spawn(
    StopPollProbe {
      polls: Arc::clone(&polls),
      first_poll: None,
    },
    move |runnable| {
      if let Some(executor) = scheduler.upgrade() {
        executor.schedule(runnable);
      }
    },
  );
  let (slot_ready_tx, slot_ready_rx) = mpsc::channel();
  let (release_slot_tx, release_slot_rx) = mpsc::channel();
  let (claim_done_tx, claim_done_rx) = mpsc::channel();
  let worker_executor = Arc::clone(&executor);
  let worker_metrics = Arc::clone(&controller.metrics);
  executor.pool.spawn(move || {
    let _driver = OnPoolWorkerGuard::enter(worker_executor.id);
    worker_executor.schedule(runnable);
    slot_ready_tx.send(()).unwrap();
    release_slot_rx.recv().unwrap();
    let claimed = worker_executor.run_one_runnable();
    claim_done_tx
      .send((
        claimed,
        worker_metrics.queued_runnables.load(Ordering::SeqCst),
      ))
      .unwrap();
  });
  slot_ready_rx
    .recv_timeout(Duration::from_secs(5))
    .expect("the worker must publish the LIFO runnable before shutdown");
  assert_eq!(
    controller.metrics.queued_runnables.load(Ordering::SeqCst),
    1
  );
  drop(executor);
  drop(backend);

  let observed_claim = Arc::new(Mutex::new(None));
  let hook_observed_claim = Arc::clone(&observed_claim);
  AFTER_GENERATION_STOP_PUBLICATION_TEST_HOOK.with(|slot| {
    *slot.borrow_mut() = Some(Box::new(move || {
      release_slot_tx.send(()).unwrap();
      let result = claim_done_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("the stopped LIFO runnable claim must complete before abort");
      *hook_observed_claim
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(result);
    }));
  });

  controller
    .shutdown()
    .expect("shutdown must cancel the stopped LIFO claim");
  assert_eq!(polls.load(Ordering::SeqCst), 0);
  assert_eq!(
    *observed_claim
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner),
    Some((true, 0))
  );
  assert_eq!(
    controller.metrics.queued_runnables.load(Ordering::SeqCst),
    0
  );
  drop(task);
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn current_thread_shutdown_publishes_stop_before_queued_destructor_cleanup() {
  use std::sync::mpsc;

  struct BlockingDrop {
    entered: mpsc::Sender<()>,
    release: mpsc::Receiver<()>,
  }

  impl Drop for BlockingDrop {
    fn drop(&mut self) {
      self.entered.send(()).unwrap();
      self.release.recv().unwrap();
    }
  }

  struct TwoPollProbe {
    first_poll: Option<mpsc::Sender<()>>,
    release_first_poll: mpsc::Receiver<()>,
    second_poll: mpsc::Sender<()>,
  }

  impl Future for TwoPollProbe {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
      if let Some(first_poll) = self.first_poll.take() {
        first_poll.send(()).unwrap();
        self.release_first_poll.recv().unwrap();
      } else {
        self.second_poll.send(()).unwrap();
      }
      cx.waker().wake_by_ref();
      Poll::Pending
    }
  }

  let controller = Arc::new(current_thread_controller("shutdown-stop-before-cleanup"));
  let (drop_entered_tx, drop_entered_rx) = mpsc::channel();
  let (release_drop_tx, release_drop_rx) = mpsc::channel();
  let blocking_drop = BlockingDrop {
    entered: drop_entered_tx,
    release: release_drop_rx,
  };
  controller
    .try_spawn_detached(async move {
      let _drop = blocking_drop;
      std::future::pending::<()>().await;
    })
    .unwrap_or_else(|_| panic!("the cleanup probe must be accepted"));

  let (first_poll_tx, first_poll_rx) = mpsc::channel();
  let (release_first_poll_tx, release_first_poll_rx) = mpsc::channel();
  let (second_poll_tx, second_poll_rx) = mpsc::channel();
  let (outcome_tx, outcome_rx) = mpsc::channel();
  let runner_controller = Arc::clone(&controller);
  let runner = std::thread::spawn(move || {
    let mut future = std::pin::pin!(TwoPollProbe {
      first_poll: Some(first_poll_tx),
      release_first_poll: release_first_poll_rx,
      second_poll: second_poll_tx,
    });
    outcome_tx
      .send(runner_controller.block_on(future.as_mut()))
      .unwrap();
  });
  first_poll_rx
    .recv_timeout(Duration::from_secs(2))
    .expect("the active block_on poll must enter before shutdown");

  let (shutdown_tx, shutdown_rx) = mpsc::channel();
  let shutdown_controller = Arc::clone(&controller);
  let shutdown = std::thread::spawn(move || {
    shutdown_tx.send(shutdown_controller.shutdown()).unwrap();
  });
  drop_entered_rx
    .recv_timeout(Duration::from_secs(2))
    .expect("shutdown must begin destroying queued work");

  release_first_poll_tx.send(()).unwrap();
  let polled_again = second_poll_rx
    .recv_timeout(Duration::from_millis(200))
    .is_ok();
  release_drop_tx.send(()).unwrap();

  assert!(
    !polled_again,
    "an active block_on driver must observe generation stop before queued user cleanup blocks"
  );
  assert_eq!(
    outcome_rx.recv_timeout(Duration::from_secs(2)).unwrap(),
    BlockOnOutcome::Stopped
  );
  shutdown_rx
    .recv_timeout(Duration::from_secs(2))
    .unwrap()
    .unwrap();
  runner.join().unwrap();
  shutdown.join().unwrap();
}

#[cfg(all(napi_runtime_os_threads, panic = "unwind"))]
#[test]
fn shutdown_cancels_nested_block_on_within_deadline() {
  use std::sync::mpsc;

  let controller = Arc::new(multi_thread_controller("nested-block-on-shutdown", 2, 1));
  let task_controller = Arc::clone(&controller);
  let (entered_tx, entered_rx) = mpsc::channel();
  let task = controller
    .try_spawn(async move {
      entered_tx.send(()).unwrap();
      block_on_with_controller(&task_controller, std::future::pending::<()>());
    })
    .unwrap_or_else(|_| panic!("runtime must accept the nested block_on task"));
  entered_rx.recv_timeout(Duration::from_secs(5)).unwrap();

  let (shutdown_tx, shutdown_rx) = mpsc::channel();
  let shutdown_controller = Arc::clone(&controller);
  let shutdown = std::thread::spawn(move || {
    shutdown_tx.send(shutdown_controller.shutdown()).unwrap();
  });
  shutdown_rx
    .recv_timeout(Duration::from_secs(2))
    .expect("shutdown must wake and cancel an active nested block_on")
    .unwrap();
  shutdown.join().unwrap();
  assert!(
    futures::executor::block_on(task).is_err(),
    "the cancelled nested block_on task must resolve as stopped"
  );
}

#[cfg(all(napi_runtime_os_threads, panic = "unwind"))]
#[test]
fn stopped_public_block_on_drops_future_before_generation_retirement() {
  use std::sync::mpsc;

  struct PendingDrop {
    entered: Option<mpsc::Sender<()>>,
    dropped: mpsc::Sender<Option<u64>>,
    release: mpsc::Receiver<()>,
  }

  impl Future for PendingDrop {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<()> {
      if let Some(entered) = self.entered.take() {
        entered.send(()).unwrap();
      }
      Poll::Pending
    }
  }

  impl Drop for PendingDrop {
    fn drop(&mut self) {
      self
        .dropped
        .send(ACTIVE_RUNTIME_GENERATION.with(std::cell::Cell::get))
        .unwrap();
      self.release.recv().unwrap();
    }
  }

  let controller = Arc::new(current_thread_controller(
    "public-block-on-generation-destruction",
  ));
  let generation = controller.backend().generation();
  let (entered_tx, entered_rx) = mpsc::channel();
  let (dropped_tx, dropped_rx) = mpsc::channel();
  let (release_tx, release_rx) = mpsc::channel();
  let (runner_done_tx, runner_done_rx) = mpsc::channel();
  let block_controller = Arc::clone(&controller);
  let runner = std::thread::spawn(move || {
    let result = catch_unwind(AssertUnwindSafe(|| {
      block_on_with_controller(
        &block_controller,
        PendingDrop {
          entered: Some(entered_tx),
          dropped: dropped_tx,
          release: release_rx,
        },
      );
    }));
    runner_done_tx.send(result.is_err()).unwrap();
  });
  entered_rx
    .recv_timeout(Duration::from_secs(2))
    .expect("the public block_on future must be polled before shutdown");

  let (shutdown_tx, shutdown_rx) = mpsc::channel();
  let shutdown_controller = Arc::clone(&controller);
  let shutdown = std::thread::spawn(move || {
    shutdown_tx.send(shutdown_controller.shutdown()).unwrap();
  });

  assert_eq!(
    dropped_rx
      .recv_timeout(Duration::from_secs(2))
      .expect("shutdown must wake block_on and begin destroying its future"),
    Some(generation),
    "the stopped future must be destroyed under its retiring generation identity"
  );
  assert!(
    shutdown_rx
      .recv_timeout(Duration::from_millis(200))
      .is_err(),
    "shutdown must not publish Stopped while the public block_on future destructor is running"
  );

  release_tx.send(()).unwrap();
  assert!(
    runner_done_rx.recv_timeout(Duration::from_secs(2)).unwrap(),
    "the public helper must retain its existing early-stop panic behavior"
  );
  shutdown_rx
    .recv_timeout(Duration::from_secs(2))
    .unwrap()
    .unwrap();
  runner.join().unwrap();
  shutdown.join().unwrap();
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn shutdown_contains_panicking_nested_block_on_future_drop() {
  if run_in_subprocess(
    shutdown_contains_panicking_nested_block_on_future_drop,
    "shutdown must not abort while destroying a hostile nested block_on future",
  ) {
    use std::sync::mpsc;

    struct PendingPanicOnDrop {
      entered: Option<mpsc::Sender<()>>,
    }

    impl Future for PendingPanicOnDrop {
      type Output = ();

      fn poll(mut self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<()> {
        if let Some(entered) = self.entered.take() {
          entered.send(()).unwrap();
        }
        Poll::Pending
      }
    }

    impl Drop for PendingPanicOnDrop {
      fn drop(&mut self) {
        panic!("intentional nested block_on future destructor panic");
      }
    }

    let controller = Arc::new(multi_thread_controller("nested-block-on-drop-panic", 2, 1));
    let task_controller = Arc::clone(&controller);
    let (entered_tx, entered_rx) = mpsc::channel();
    let task = controller
      .try_spawn(async move {
        block_on_with_controller(
          &task_controller,
          PendingPanicOnDrop {
            entered: Some(entered_tx),
          },
        );
      })
      .unwrap_or_else(|_| panic!("the runtime must accept the nested block_on task"));
    entered_rx
      .recv_timeout(Duration::from_secs(2))
      .expect("the nested block_on future must be polled before shutdown");

    controller
      .shutdown()
      .expect("shutdown must contain nested future destruction");
    assert!(
      futures::executor::block_on(task).is_err(),
      "shutdown cancellation must still surface as a task error"
    );
  }
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn panicking_future_drop_is_contained_before_async_task_drop() {
  if run_in_subprocess(
    panicking_future_drop_is_contained_before_async_task_drop,
    "panicking future destruction must not trigger async-task exit 134",
  ) {
    struct PanicOnDrop;
    impl Drop for PanicOnDrop {
      fn drop(&mut self) {
        panic!("intentional future destructor panic");
      }
    }

    let controller = current_thread_controller("future-drop-subprocess");
    let bomb = PanicOnDrop;
    controller
      .try_spawn_detached(async move {
        let _bomb = bomb;
        std::future::pending::<()>().await;
      })
      .unwrap_or_else(|_| panic!("runtime must accept the pending task"));
    controller
      .shutdown()
      .expect("shutdown must contain the future destructor panic");
  }
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn panicking_detached_output_drop_is_contained_before_async_task_drop() {
  if run_in_subprocess(
    panicking_detached_output_drop_is_contained_before_async_task_drop,
    "panicking detached output destruction must not trigger async-task exit 134",
  ) {
    struct PanicOnDrop;
    impl Drop for PanicOnDrop {
      fn drop(&mut self) {
        panic!("intentional detached output destructor panic");
      }
    }

    let controller = current_thread_controller("output-drop-subprocess");
    let handle = controller
      .try_spawn(async { PanicOnDrop })
      .unwrap_or_else(|_| panic!("runtime must accept the task"));
    drop(handle);
    let dispatch = controller_current_thread_dispatch(&controller);
    controller.drive_current_thread_dispatch(dispatch, false);
    controller.shutdown().unwrap();
  }
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn current_thread_shutdown_waits_for_host_driven_detached_output_drop() {
  use std::sync::mpsc;

  struct BlockingDrop {
    controller: Arc<RuntimeController>,
    entered: mpsc::Sender<Option<u64>>,
    release: mpsc::Receiver<()>,
    reentrant_shutdown: mpsc::Sender<Result<(), RuntimeConfigError>>,
  }

  impl Drop for BlockingDrop {
    fn drop(&mut self) {
      self
        .entered
        .send(ACTIVE_RUNTIME_GENERATION.with(std::cell::Cell::get))
        .unwrap();
      self.release.recv().unwrap();
      self
        .reentrant_shutdown
        .send(self.controller.shutdown())
        .unwrap();
    }
  }

  let controller = Arc::new(current_thread_controller(
    "current-thread-host-drain-output-retirement",
  ));
  let old_generation = controller.backend().generation();
  let (entered_tx, entered_rx) = mpsc::channel();
  let (release_tx, release_rx) = mpsc::channel();
  let (reentrant_tx, reentrant_rx) = mpsc::channel();
  let output_controller = Arc::clone(&controller);
  let handle = controller
    .try_spawn(async move {
      BlockingDrop {
        controller: output_controller,
        entered: entered_tx,
        release: release_rx,
        reentrant_shutdown: reentrant_tx,
      }
    })
    .unwrap_or_else(|_| panic!("the CurrentThread runtime must accept the detached task"));
  drop(handle);
  let dispatch = controller_current_thread_dispatch(&controller);

  let driver_controller = Arc::clone(&controller);
  let driver =
    std::thread::spawn(move || driver_controller.drive_current_thread_dispatch(dispatch, false));
  assert_eq!(
    entered_rx
      .recv_timeout(Duration::from_secs(2))
      .expect("the host turn must begin destroying the detached output"),
    Some(old_generation),
    "detached output destruction must retain the generation that produced it"
  );

  let (shutdown_tx, shutdown_rx) = mpsc::channel();
  let shutdown_controller = Arc::clone(&controller);
  let shutdown = std::thread::spawn(move || {
    shutdown_tx.send(shutdown_controller.shutdown()).unwrap();
  });
  wait_until(
    "CurrentThread shutdown to enter the old generation's stopping state",
    || {
      let state = controller
        .state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
      matches!(
        &state.lifecycle,
        RuntimeLifecycle::Stopping(identity) if identity.generation == old_generation
      )
    },
  );

  let (restart_tx, restart_rx) = mpsc::channel();
  let restart_controller = Arc::clone(&controller);
  let restart = std::thread::spawn(move || {
    restart_controller.start().unwrap();
    restart_tx
      .send(restart_controller.backend().generation())
      .unwrap();
  });

  let early_shutdown = shutdown_rx.recv_timeout(Duration::from_millis(200)).ok();
  let early_restart = restart_rx.recv_timeout(Duration::from_millis(200)).ok();
  let shutdown_overlapped = early_shutdown.is_some();
  let restart_overlapped = early_restart.is_some();
  release_tx.send(()).unwrap();

  let reentrant_error = reentrant_rx
    .recv_timeout(Duration::from_secs(2))
    .expect("the retiring output destructor must finish its lifecycle check")
    .expect_err("old-generation output destruction must not shut down a replacement runtime");
  assert!(
    reentrant_error
      .to_string()
      .contains("generation being stopped"),
    "the destructor must still observe its old generation as Stopping: {reentrant_error}"
  );

  let shutdown_result = early_shutdown.unwrap_or_else(|| {
    shutdown_rx
      .recv_timeout(Duration::from_secs(2))
      .expect("shutdown must finish after detached output destruction retires")
  });
  shutdown_result.unwrap();
  let new_generation = early_restart.unwrap_or_else(|| {
    restart_rx
      .recv_timeout(Duration::from_secs(2))
      .expect("restart must finish after the old host turn retires")
  });

  driver.join().unwrap();
  shutdown.join().unwrap();
  restart.join().unwrap();
  assert!(
    !shutdown_overlapped,
    "shutdown must not publish Stopped while a host turn is destroying detached output"
  );
  assert!(
    !restart_overlapped,
    "restart must not overlap a host turn from the retiring generation"
  );
  assert_ne!(new_generation, old_generation);
  controller.shutdown().unwrap();
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn queued_destructor_reentrant_shutdown_is_generation_rejected() {
  use std::sync::mpsc;

  struct ShutdownOnDrop {
    controller: Arc<RuntimeController>,
    result: mpsc::Sender<Result<(), RuntimeConfigError>>,
  }

  impl Drop for ShutdownOnDrop {
    fn drop(&mut self) {
      let _ = self.result.send(self.controller.shutdown());
    }
  }

  let controller = Arc::new(multi_thread_controller("reentrant-drop-shutdown", 2, 1));
  let (running_tx, running_rx) = mpsc::channel();
  let (release_tx, release_rx) = mpsc::channel();
  let running = controller
    .try_spawn_blocking(move || {
      running_tx.send(()).unwrap();
      release_rx.recv().unwrap();
    })
    .unwrap_or_else(|_| panic!("runtime must accept the blocking holder"));
  running_rx.recv_timeout(Duration::from_secs(5)).unwrap();

  let (reentrant_tx, reentrant_rx) = mpsc::channel();
  let bomb = ShutdownOnDrop {
    controller: Arc::clone(&controller),
    result: reentrant_tx,
  };
  let queued = controller
    .try_spawn_blocking(move || {
      let _bomb = &bomb;
    })
    .unwrap_or_else(|_| panic!("runtime must accept queued blocking work"));

  let (shutdown_tx, shutdown_rx) = mpsc::channel();
  let shutdown_controller = Arc::clone(&controller);
  let shutdown = std::thread::spawn(move || {
    shutdown_tx.send(shutdown_controller.shutdown()).unwrap();
  });
  let error = reentrant_rx
    .recv_timeout(Duration::from_secs(2))
    .expect("queued destruction must not self-deadlock")
    .expect_err("the retiring generation must reject reentrant shutdown");
  assert!(error.to_string().contains("generation being stopped"));
  release_tx.send(()).unwrap();
  shutdown_rx
    .recv_timeout(Duration::from_secs(2))
    .unwrap()
    .unwrap();
  shutdown.join().unwrap();
  futures::executor::block_on(running).unwrap();
  assert!(futures::executor::block_on(queued).is_err());
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn rejected_destructor_holds_stopping_generation_until_drop_finishes() {
  use std::sync::mpsc;

  struct ShutdownAfterRelease {
    controller: Arc<RuntimeController>,
    entered: mpsc::Sender<()>,
    release: mpsc::Receiver<()>,
    result: mpsc::Sender<Result<(), RuntimeConfigError>>,
  }

  impl Drop for ShutdownAfterRelease {
    fn drop(&mut self) {
      self.entered.send(()).unwrap();
      self.release.recv().unwrap();
      self.result.send(self.controller.shutdown()).unwrap();
    }
  }

  let controller = Arc::new(multi_thread_controller("rejected-drop-generation", 2, 1));
  let (holder_started_tx, holder_started_rx) = mpsc::channel();
  let (release_holder_tx, release_holder_rx) = mpsc::channel();
  let holder = controller
    .try_spawn_blocking(move || {
      holder_started_tx.send(()).unwrap();
      release_holder_rx.recv().unwrap();
    })
    .unwrap_or_else(|_| panic!("runtime must accept the blocking holder"));
  holder_started_rx
    .recv_timeout(Duration::from_secs(2))
    .unwrap();

  let (shutdown_tx, shutdown_rx) = mpsc::channel();
  let shutdown_controller = Arc::clone(&controller);
  let shutdown = std::thread::spawn(move || {
    shutdown_tx.send(shutdown_controller.shutdown()).unwrap();
  });
  wait_until("the runtime entered Stopping", || {
    matches!(
      controller
        .state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .lifecycle,
      RuntimeLifecycle::Stopping(_)
    )
  });

  let (drop_entered_tx, drop_entered_rx) = mpsc::channel();
  let (release_drop_tx, release_drop_rx) = mpsc::channel();
  let (reentrant_tx, reentrant_rx) = mpsc::channel();
  let rejected_controller = Arc::clone(&controller);
  let (rejected_done_tx, rejected_done_rx) = mpsc::channel();
  let rejected = std::thread::spawn(move || {
    let bomb = ShutdownAfterRelease {
      controller: Arc::clone(&rejected_controller),
      entered: drop_entered_tx,
      release: release_drop_rx,
      result: reentrant_tx,
    };
    let handle = rejected_controller.spawn(async move {
      let _bomb = bomb;
      std::future::pending::<()>().await;
    });
    rejected_done_tx
      .send(futures::executor::block_on(handle))
      .unwrap();
  });
  drop_entered_rx
    .recv_timeout(Duration::from_secs(2))
    .unwrap();

  release_holder_tx.send(()).unwrap();
  assert!(
    shutdown_rx
      .recv_timeout(Duration::from_millis(200))
      .is_err(),
    "shutdown crossed into Stopped before rejected destruction finished"
  );

  let (start_tx, start_rx) = mpsc::channel();
  let start_controller = Arc::clone(&controller);
  let starter = std::thread::spawn(move || {
    start_tx.send(start_controller.start()).unwrap();
  });
  assert!(
    start_rx.recv_timeout(Duration::from_millis(200)).is_err(),
    "restart crossed into a new generation before rejected destruction finished"
  );

  release_drop_tx.send(()).unwrap();
  let error = reentrant_rx
    .recv_timeout(Duration::from_secs(2))
    .expect("the rejected destructor must complete")
    .expect_err("the retiring generation must reject the destructor's shutdown");
  assert!(error.to_string().contains("generation being stopped"));
  assert!(
    rejected_done_rx
      .recv_timeout(Duration::from_secs(2))
      .unwrap()
      .is_err()
  );
  rejected.join().unwrap();

  shutdown_rx
    .recv_timeout(Duration::from_secs(2))
    .unwrap()
    .unwrap();
  shutdown.join().unwrap();
  start_rx
    .recv_timeout(Duration::from_secs(2))
    .unwrap()
    .unwrap();
  starter.join().unwrap();
  futures::executor::block_on(holder).unwrap();
  controller.shutdown().unwrap();
}

#[cfg(all(napi_runtime_os_threads, panic = "unwind"))]
#[test]
fn shutdown_contains_hostile_caught_panic_payload() {
  use std::{panic::panic_any, sync::mpsc};

  struct PanicAgain;
  impl Drop for PanicAgain {
    fn drop(&mut self) {
      panic!("caught panic payload destructor escaped");
    }
  }

  struct PanicPayloadOnDrop(mpsc::Sender<()>);
  impl Drop for PanicPayloadOnDrop {
    fn drop(&mut self) {
      let _ = self.0.send(());
      panic_any(PanicAgain);
    }
  }

  let controller = Arc::new(multi_thread_controller("hostile-panic-payload", 2, 1));
  let (running_tx, running_rx) = mpsc::channel();
  let (release_tx, release_rx) = mpsc::channel();
  let running = controller
    .try_spawn_blocking(move || {
      running_tx.send(()).unwrap();
      release_rx.recv().unwrap();
    })
    .unwrap_or_else(|_| panic!("runtime must accept the blocking holder"));
  running_rx.recv_timeout(Duration::from_secs(5)).unwrap();

  let (drop_tx, drop_rx) = mpsc::channel();
  let payload = PanicPayloadOnDrop(drop_tx);
  let queued = controller
    .try_spawn_blocking(move || {
      let _payload = &payload;
    })
    .unwrap_or_else(|_| panic!("runtime must accept queued blocking work"));

  let (shutdown_tx, shutdown_rx) = mpsc::channel();
  let shutdown_controller = Arc::clone(&controller);
  let shutdown = std::thread::spawn(move || {
    shutdown_tx.send(shutdown_controller.shutdown()).unwrap();
  });
  drop_rx.recv_timeout(Duration::from_secs(2)).unwrap();
  release_tx.send(()).unwrap();
  shutdown_rx
    .recv_timeout(Duration::from_secs(2))
    .expect("hostile panic payload destruction must remain contained")
    .unwrap();
  shutdown
    .join()
    .expect("the caught payload must not panic during destruction");
  futures::executor::block_on(running).unwrap();
  assert!(futures::executor::block_on(queued).is_err());
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn multi_thread_shutdown_drops_queued_blocking_and_waits_for_running_blocking() {
  use std::sync::mpsc;

  struct DropSignal(mpsc::Sender<()>);
  impl Drop for DropSignal {
    fn drop(&mut self) {
      let _ = self.0.send(());
    }
  }

  let controller = Arc::new(multi_thread_controller("lifecycle-blocking", 2, 1));
  let (running_tx, running_rx) = mpsc::channel();
  let (release_tx, release_rx) = mpsc::channel();
  let running = controller
    .try_spawn_blocking(move || {
      running_tx.send(()).unwrap();
      release_rx.recv().unwrap();
      7usize
    })
    .unwrap_or_else(|_| panic!("running blocking work must be accepted"));
  running_rx
    .recv_timeout(Duration::from_secs(5))
    .expect("the first blocking job must hold the only blocking slot");

  let queued_ran = Arc::new(AtomicBool::new(false));
  let queued_ran_work = Arc::clone(&queued_ran);
  let (queued_dropped_tx, queued_dropped_rx) = mpsc::channel();
  let queued_drop_signal = DropSignal(queued_dropped_tx);
  let queued = controller
    .try_spawn_blocking(move || {
      let _drop_signal = queued_drop_signal;
      queued_ran_work.store(true, Ordering::SeqCst);
      11usize
    })
    .unwrap_or_else(|_| panic!("queued blocking work must be accepted"));

  let (shutdown_done_tx, shutdown_done_rx) = mpsc::channel();
  let shutdown_controller = Arc::clone(&controller);
  let shutdown = std::thread::spawn(move || {
    shutdown_controller.shutdown().unwrap();
    shutdown_done_tx.send(()).unwrap();
  });

  queued_dropped_rx
    .recv_timeout(Duration::from_secs(5))
    .expect("shutdown must drop queued blocking work");
  assert!(
    !queued_ran.load(Ordering::SeqCst),
    "queued blocking work must not execute"
  );
  assert!(
    shutdown_done_rx.try_recv().is_err(),
    "shutdown must wait while an accepted blocking closure is still running"
  );

  release_tx.send(()).unwrap();
  shutdown_done_rx
    .recv_timeout(Duration::from_secs(5))
    .expect("shutdown must finish after running blocking work retires");
  shutdown.join().unwrap();
  assert_eq!(futures::executor::block_on(running).unwrap(), 7);
  assert!(
    futures::executor::block_on(queued).is_err(),
    "the queued blocking handle must resolve as cancelled"
  );
}

#[cfg(all(napi_runtime_os_threads, panic = "unwind"))]
#[test]
fn multi_thread_shutdown_contains_panicking_queued_blocking_destructor_and_restarts() {
  use std::sync::mpsc;

  struct PanicOnDrop(mpsc::Sender<()>);
  impl Drop for PanicOnDrop {
    fn drop(&mut self) {
      let _ = self.0.send(());
      panic!("intentional queued blocking destructor panic");
    }
  }

  let controller = Arc::new(multi_thread_controller("lifecycle-drop-panic", 2, 1));
  let (running_tx, running_rx) = mpsc::channel();
  let (release_tx, release_rx) = mpsc::channel();
  let running = controller
    .try_spawn_blocking(move || {
      running_tx.send(()).unwrap();
      release_rx.recv().unwrap();
    })
    .unwrap_or_else(|_| panic!("running blocking work must be accepted"));
  running_rx.recv_timeout(Duration::from_secs(5)).unwrap();

  let (drop_tx, drop_rx) = mpsc::channel();
  let panic_on_drop = PanicOnDrop(drop_tx);
  let queued = controller
    .try_spawn_blocking(move || {
      let _keep_captured_until_run = &panic_on_drop;
    })
    .unwrap_or_else(|_| panic!("queued blocking work must be accepted"));

  let (shutdown_done_tx, shutdown_done_rx) = mpsc::channel();
  let shutdown_controller = Arc::clone(&controller);
  let shutdown = std::thread::spawn(move || {
    shutdown_controller.shutdown().unwrap();
    shutdown_done_tx.send(()).unwrap();
  });

  drop_rx
    .recv_timeout(Duration::from_secs(5))
    .expect("shutdown must attempt to drop the queued closure");
  release_tx.send(()).unwrap();
  shutdown_done_rx
    .recv_timeout(Duration::from_secs(5))
    .expect("a panicking queued destructor must not strand shutdown");
  shutdown
    .join()
    .expect("shutdown must contain the destructor panic");
  futures::executor::block_on(running).unwrap();
  assert!(futures::executor::block_on(queued).is_err());

  controller
    .start()
    .expect("the stopped controller must restart");
  let restarted = controller
    .try_spawn_blocking(|| 17usize)
    .unwrap_or_else(|_| panic!("the restarted controller must accept work"));
  assert_eq!(futures::executor::block_on(restarted).unwrap(), 17);
  controller.shutdown().unwrap();
}

#[cfg(all(napi_runtime_os_threads, panic = "unwind"))]
#[test]
fn multi_thread_dropped_blocking_result_panic_does_not_strand_shutdown() {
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

  let controller = Arc::new(multi_thread_controller("blocking-result-drop-panic", 2, 1));
  let generation = controller.backend().generation();
  let (started_tx, started_rx) = mpsc::channel();
  let (release_tx, release_rx) = mpsc::channel();
  let (result_tx, result_rx) = mpsc::channel();
  let payload_controller = Arc::clone(&controller);
  let handle = controller
    .try_spawn_blocking(move || {
      started_tx.send(()).unwrap();
      release_rx.recv().unwrap();
      PanicPayloadOnDrop(Some(ReentrantPayload {
        controller: payload_controller,
        result: result_tx,
      }))
    })
    .unwrap_or_else(|_| panic!("running blocking work must be accepted"));
  started_rx.recv_timeout(Duration::from_secs(5)).unwrap();

  // Detach the receiver before the result is delivered. Sending then drops
  // the result on the worker, whose destructor intentionally panics.
  drop(handle);
  release_tx.send(()).unwrap();
  let (observed_generation, reentrant_shutdown) = result_rx
    .recv_timeout(Duration::from_secs(5))
    .expect("the dropped result panic payload must not self-deadlock");
  assert_eq!(observed_generation, Some(generation));
  let error =
    reentrant_shutdown.expect_err("payload destruction is still work in the active generation");
  assert!(error.to_string().contains("work running on that runtime"));

  let (shutdown_done_tx, shutdown_done_rx) = mpsc::channel();
  let shutdown_controller = Arc::clone(&controller);
  let shutdown = std::thread::spawn(move || {
    shutdown_controller.shutdown().unwrap();
    shutdown_done_tx.send(()).unwrap();
  });
  shutdown_done_rx
    .recv_timeout(Duration::from_secs(5))
    .expect("a dropped-result destructor panic must not strand shutdown");
  shutdown
    .join()
    .expect("shutdown must contain the destructor panic");

  controller
    .start()
    .expect("the stopped controller must restart");
  let restarted = controller
    .try_spawn_blocking(|| 19usize)
    .unwrap_or_else(|_| panic!("the restarted controller must accept work"));
  assert_eq!(futures::executor::block_on(restarted).unwrap(), 19);
  controller.shutdown().unwrap();
}

#[cfg(all(napi_runtime_os_threads, panic = "unwind"))]
#[test]
fn multi_thread_completed_blocking_result_drop_panic_is_contained() {
  use std::sync::mpsc;

  struct PanicOnDrop(mpsc::Sender<()>);

  impl Drop for PanicOnDrop {
    fn drop(&mut self) {
      self.0.send(()).unwrap();
      panic!("intentional buffered blocking result destructor panic");
    }
  }

  let options = RuntimeOptions {
    flavor: RuntimeFlavor::MultiThread,
    worker_threads: 2,
    max_blocking_tasks: 1,
    thread_name_prefix: "buffered-blocking-result-drop".to_string(),
    park_deadline: None,
    drain_linger: DEFAULT_DRAIN_LINGER,
  };
  let executor =
    Arc::new(MultiThreadExecutor::new(&options, Arc::new(RuntimeMetrics::default())).unwrap());
  let (started_tx, started_rx) = mpsc::channel();
  let (dropped_tx, dropped_rx) = mpsc::channel();
  let handle = executor.schedule_blocking(move || {
    started_tx.send(()).unwrap();
    PanicOnDrop(dropped_tx)
  });
  started_rx
    .recv_timeout(Duration::from_secs(2))
    .expect("the blocking closure must run");
  wait_until("the completed blocking result to be buffered", || {
    executor.active_blocking.load(Ordering::Acquire) == 0
  });
  assert!(
    dropped_rx.try_recv().is_err(),
    "the buffered result must remain owned by the live receiver"
  );

  let dropped = catch_unwind(AssertUnwindSafe(|| drop(handle)));
  assert!(
    dropped.is_ok(),
    "dropping the buffered result must contain its destructor panic"
  );
  dropped_rx
    .recv_timeout(Duration::from_secs(2))
    .expect("dropping the receiver must reclaim the buffered result");
}

#[cfg(all(napi_runtime_os_threads, panic = "unwind"))]
#[test]
fn multi_thread_closed_queue_contains_panicking_blocking_destructor() {
  use std::sync::mpsc;

  struct PanicOnDrop(mpsc::Sender<()>);
  impl Drop for PanicOnDrop {
    fn drop(&mut self) {
      let _ = self.0.send(());
      panic!("intentional late blocking destructor panic");
    }
  }

  let executor = multi_thread_executor(2, None, "closed-queue-drop");
  executor.begin_shutdown();

  let (drop_tx, drop_rx) = mpsc::channel();
  let panic_on_drop = PanicOnDrop(drop_tx);
  let handle = executor.schedule_blocking(move || {
    let _keep_captured_until_run = &panic_on_drop;
  });

  drop_rx
    .recv_timeout(Duration::from_secs(5))
    .expect("the closed queue must retire the rejected closure");
  assert!(
    futures::executor::block_on(handle).is_err(),
    "the rejected blocking handle must resolve as cancelled"
  );
}

#[cfg(all(napi_runtime_os_threads, panic = "unwind"))]
#[test]
fn multi_thread_shutdown_contains_panicking_timer_waker_and_restarts() {
  struct PanicWake;
  impl std::task::Wake for PanicWake {
    fn wake(self: Arc<Self>) {
      panic!("intentional timer waker panic");
    }
  }

  let controller = multi_thread_controller("lifecycle-waker-panic", 2, 1);
  let backend = controller.backend();
  let RuntimeExecutor::MultiThread(executor) = &backend.executor else {
    panic!("configured MultiThread backend must create a Rayon executor");
  };
  let mut sleep = heap_sleep(executor, Instant::now() + Duration::from_secs(60));
  let waker = Waker::from(Arc::new(PanicWake));
  let mut cx = Context::from_waker(&waker);
  assert!(Pin::new(&mut sleep).poll(&mut cx).is_pending());
  drop(backend);

  controller
    .shutdown()
    .expect("shutdown must contain the timer waker panic");
  controller
    .start()
    .expect("the stopped controller must restart");
  let restarted = controller
    .try_spawn_blocking(|| 23usize)
    .unwrap_or_else(|_| panic!("the restarted controller must accept work"));
  assert_eq!(futures::executor::block_on(restarted).unwrap(), 23);
  controller.shutdown().unwrap();
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn multi_thread_restart_waits_for_old_generation_worker_exit() {
  use std::sync::mpsc;

  let controller = Arc::new(multi_thread_controller("lifecycle-generation", 2, 1));
  let backend = controller.backend();
  let old_generation = backend.generation();
  let RuntimeExecutor::MultiThread(executor) = &backend.executor else {
    panic!("configured MultiThread backend must create a Rayon executor");
  };
  let old_workers = Arc::clone(&executor.worker_lifecycle);
  drop(backend);

  let (running_tx, running_rx) = mpsc::channel();
  let (release_tx, release_rx) = mpsc::channel();
  let running = controller
    .try_spawn_blocking(move || {
      running_tx.send(()).unwrap();
      release_rx.recv().unwrap();
    })
    .unwrap_or_else(|_| panic!("running blocking work must be accepted"));
  running_rx.recv_timeout(Duration::from_secs(5)).unwrap();

  let (shutdown_done_tx, shutdown_done_rx) = mpsc::channel();
  let shutdown_controller = Arc::clone(&controller);
  let shutdown = std::thread::spawn(move || {
    shutdown_controller.shutdown().unwrap();
    shutdown_done_tx.send(()).unwrap();
  });
  wait_until("controller entered Stopping", || {
    let state = controller
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    matches!(&state.lifecycle, RuntimeLifecycle::Stopping(_))
  });

  let (start_done_tx, start_done_rx) = mpsc::channel();
  let start_controller = Arc::clone(&controller);
  let starter = std::thread::spawn(move || {
    start_controller.start().unwrap();
    start_done_tx.send(()).unwrap();
  });
  assert!(
    start_done_rx.try_recv().is_err(),
    "start must wait while shutdown is quiescing"
  );
  assert!(
    old_workers.remaining() > 0,
    "the held old generation must still own workers"
  );

  release_tx.send(()).unwrap();
  futures::executor::block_on(running).unwrap();
  shutdown_done_rx
    .recv_timeout(Duration::from_secs(5))
    .unwrap();
  start_done_rx.recv_timeout(Duration::from_secs(5)).unwrap();
  shutdown.join().unwrap();
  starter.join().unwrap();
  assert_eq!(
    old_workers.remaining(),
    0,
    "restart may begin only after every old worker exits"
  );

  let backend = controller.backend();
  assert_ne!(backend.generation(), old_generation);
  let RuntimeExecutor::MultiThread(executor) = &backend.executor else {
    panic!("restarted backend must remain MultiThread");
  };
  assert_eq!(
    executor.pool.current_num_threads(),
    controller.options().worker_threads
  );
  drop(backend);
  controller.shutdown().unwrap();
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn shutdown_from_runtime_work_is_rejected_instead_of_self_deadlocking() {
  let controller = Arc::new(multi_thread_controller("lifecycle-self-stop", 2, 1));
  let task_controller = Arc::clone(&controller);
  let handle = controller
    .try_spawn(async move {
      task_controller
        .shutdown()
        .expect_err("runtime work must not wait for its own generation")
        .to_string()
    })
    .unwrap_or_else(|_| panic!("running runtime must accept the task"));
  let message = futures::executor::block_on(handle).unwrap();
  assert!(message.contains("cannot shut down"));
  controller.shutdown().unwrap();
}
