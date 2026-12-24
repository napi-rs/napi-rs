use super::*;

#[test]
fn blocking_backend_creation_failure_preserves_diagnostic() {
  let controller = current_thread_controller("blocking-backend-creation-failure");
  let ran = Arc::new(AtomicBool::new(false));
  let work_ran = Arc::clone(&ran);

  FAIL_NEXT_RUNTIME_BACKEND_CREATION.with(|fail| fail.set(true));
  let Err((error, work)) = controller.try_spawn_blocking(move || {
    work_ran.store(true, Ordering::SeqCst);
    17usize
  }) else {
    panic!("the injected backend creation failure must reject blocking work");
  };
  assert_eq!(
    error.to_string(),
    "injected async runtime backend creation failure"
  );
  assert!(
    !ran.load(Ordering::SeqCst),
    "rejected blocking work must not run"
  );
  assert_eq!(
    work(),
    17,
    "the rejected blocking closure must remain usable"
  );
  assert!(ran.load(Ordering::SeqCst));

  FAIL_NEXT_RUNTIME_BACKEND_CREATION.with(|fail| fail.set(true));
  let error = futures::executor::block_on(controller.spawn_blocking(|| 23usize))
    .expect_err("infallible blocking submission must return a failed join handle");
  assert_eq!(
    error.to_string(),
    "injected async runtime backend creation failure"
  );

  let handle = controller
    .try_spawn_blocking(|| 31usize)
    .unwrap_or_else(|_| panic!("a later blocking backend creation retry must succeed"));
  assert_eq!(futures::executor::block_on(handle).unwrap(), 31);
  controller.shutdown().unwrap();
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn try_block_on_dyn_rejects_stopped_runtime_without_polling() {
  if run_in_subprocess(
    try_block_on_dyn_rejects_stopped_runtime_without_polling,
    "stopped try_block_on_dyn must preserve the unpolled future",
  ) {
    struct PollProbe {
      polls: Arc<AtomicUsize>,
    }

    impl Future for PollProbe {
      type Output = ();

      fn poll(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<()> {
        self.polls.fetch_add(1, Ordering::SeqCst);
        Poll::Ready(())
      }
    }

    shutdown().expect("the isolated runtime must stop before block_on admission");
    let polls = Arc::new(AtomicUsize::new(0));
    let mut future = std::pin::pin!(PollProbe {
      polls: Arc::clone(&polls)
    });
    let error = try_block_on_dyn(future.as_mut())
      .expect_err("the stopped runtime must reject the borrowed future");
    assert_eq!(
      error.to_string(),
      "the async runtime is stopped; call start before submitting work"
    );
    assert_eq!(
      polls.load(Ordering::SeqCst),
      0,
      "rejected block_on must not poll its future"
    );

    start().expect("the isolated runtime must restart");
    try_block_on_dyn(future.as_mut()).expect("restart must accept the same borrowed future");
    assert_eq!(polls.load(Ordering::SeqCst), 1);
    shutdown().expect("the restarted isolated runtime must stop");
  }
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn try_block_on_dyn_reports_concurrent_shutdown() {
  if run_in_subprocess(
    try_block_on_dyn_reports_concurrent_shutdown,
    "try_block_on_dyn must return the shutdown diagnostic",
  ) {
    use std::sync::mpsc;

    struct PendingProbe {
      entered: Option<mpsc::Sender<()>>,
      complete: Arc<AtomicBool>,
    }

    impl Future for PendingProbe {
      type Output = ();

      fn poll(mut self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<()> {
        if let Some(entered) = self.entered.take() {
          entered.send(()).unwrap();
        }
        if self.complete.load(Ordering::SeqCst) {
          Poll::Ready(())
        } else {
          Poll::Pending
        }
      }
    }

    configure(RuntimeOptions {
      flavor: RuntimeFlavor::CurrentThread,
      worker_threads: 1,
      max_blocking_tasks: 1,
      thread_name_prefix: "try-block-on-dyn-shutdown".to_string(),
      park_deadline: None,
      drain_linger: DEFAULT_DRAIN_LINGER,
    })
    .expect("the isolated runtime must accept CurrentThread configuration");
    start().expect("the isolated runtime must start");

    let (entered_tx, entered_rx) = mpsc::channel();
    let (error_tx, error_rx) = mpsc::channel();
    let (retry_tx, retry_rx) = mpsc::channel();
    let complete = Arc::new(AtomicBool::new(false));
    let future_complete = Arc::clone(&complete);
    let runner = std::thread::spawn(move || {
      let mut future = std::pin::pin!(PendingProbe {
        entered: Some(entered_tx),
        complete: future_complete
      });
      let error = try_block_on_dyn(future.as_mut())
        .expect_err("concurrent shutdown must interrupt the borrowed future")
        .to_string();
      error_tx.send(error).unwrap();
      retry_rx.recv().unwrap();
      try_block_on_dyn(future.as_mut())
        .expect("restart must accept the same interrupted borrowed future");
    });
    entered_rx
      .recv_timeout(Duration::from_secs(2))
      .expect("the borrowed future must be polled before shutdown");
    shutdown().expect("shutdown must wait for the active block_on scope to retire");
    assert_eq!(
      error_rx.recv_timeout(Duration::from_secs(2)).unwrap(),
      "the async runtime stopped before block_on completed its future"
    );
    start().expect("the isolated runtime must restart after the interrupted drive");
    complete.store(true, Ordering::SeqCst);
    retry_tx.send(()).unwrap();
    runner.join().unwrap();
    shutdown().expect("the retried isolated runtime must stop");
  }
}

#[test]
fn initial_lifecycle_start_preserves_lazy_configuration() {
  let controller = RuntimeController::new();
  controller
    .start()
    .expect("initial lifecycle start must succeed");
  controller
    .configure(RuntimeOptions {
      flavor: RuntimeFlavor::CurrentThread,
      worker_threads: 1,
      max_blocking_tasks: 1,
      thread_name_prefix: "lifecycle-initial-start".to_string(),
      park_deadline: None,
      drain_linger: DEFAULT_DRAIN_LINGER,
    })
    .expect("module-registration start must not consume the configuration window");

  let state = controller
    .state
    .lock()
    .unwrap_or_else(std::sync::PoisonError::into_inner);
  assert!(matches!(&state.lifecycle, RuntimeLifecycle::Initial));
}

#[test]
fn zero_work_lifecycle_cycles_preserve_lazy_configuration() {
  let controller = RuntimeController::new();

  for _ in 0..3 {
    controller
      .start()
      .expect("zero-work lifecycle start must succeed");
    assert!(matches!(
      &controller
        .state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .lifecycle,
      RuntimeLifecycle::Initial
    ));

    controller
      .shutdown()
      .expect("zero-work lifecycle shutdown must succeed");
    assert!(matches!(
      &controller
        .state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .lifecycle,
      RuntimeLifecycle::StoppedBeforeFirstUse
    ));
  }

  controller
    .start()
    .expect("a later zero-work restart must remain lazy");
  controller
    .configure(RuntimeOptions {
      flavor: RuntimeFlavor::CurrentThread,
      worker_threads: 1,
      max_blocking_tasks: 1,
      thread_name_prefix: "lifecycle-zero-work-config".to_string(),
      park_deadline: None,
      drain_linger: DEFAULT_DRAIN_LINGER,
    })
    .expect("zero-work lifecycle cycles must not consume the configuration window");

  let state = controller
    .state
    .lock()
    .unwrap_or_else(std::sync::PoisonError::into_inner);
  assert!(matches!(&state.lifecycle, RuntimeLifecycle::Initial));
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn failed_initial_submission_destruction_blocks_retry_and_shutdown() {
  use std::sync::mpsc;

  struct BlockingDropFuture {
    entered: mpsc::Sender<()>,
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
      self.entered.send(()).unwrap();
      self.release.recv().unwrap();
    }
  }

  let controller = Arc::new(current_thread_controller("failed-initial-submission-drop"));
  let (drop_entered_tx, drop_entered_rx) = mpsc::channel();
  let (release_drop_tx, release_drop_rx) = mpsc::channel();
  let submit_controller = Arc::clone(&controller);
  let submitter = std::thread::spawn(move || {
    FAIL_NEXT_RUNTIME_BACKEND_CREATION.with(|fail| fail.set(true));
    let result = futures::executor::block_on(submit_controller.spawn(BlockingDropFuture {
      entered: drop_entered_tx,
      release: release_drop_rx,
    }));
    assert!(
      result.is_err(),
      "the injected backend creation failure must reject the submission"
    );
  });
  drop_entered_rx
    .recv_timeout(Duration::from_secs(2))
    .expect("the rejected future destructor must start");

  let retry_ran = Arc::new(AtomicBool::new(false));
  let retry_ran_task = Arc::clone(&retry_ran);
  let Err(retry) = controller.try_spawn_detached(async move {
    retry_ran_task.store(true, Ordering::SeqCst);
  }) else {
    panic!("backend creation must remain closed during rejected destruction");
  };
  drop(retry);
  assert!(!retry_ran.load(Ordering::SeqCst));

  let (shutdown_tx, shutdown_rx) = mpsc::channel();
  let shutdown_controller = Arc::clone(&controller);
  let shutdown = std::thread::spawn(move || {
    shutdown_tx.send(shutdown_controller.shutdown()).unwrap();
  });
  wait_until("initial shutdown to close runtime admission", || {
    matches!(
      controller
        .state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .lifecycle,
      RuntimeLifecycle::StoppingWithoutBackend(ZeroBackendShutdownTarget::StoppedBeforeFirstUse)
    )
  });
  assert!(
    shutdown_rx
      .recv_timeout(Duration::from_millis(200))
      .is_err(),
    "initial shutdown must wait for rejected user state destruction"
  );
  assert!(
    controller.try_spawn_detached(async {}).is_err(),
    "shutdown must keep first-generation admission closed while it waits"
  );

  let (start_tx, start_rx) = mpsc::channel();
  let start_controller = Arc::clone(&controller);
  let starter = std::thread::spawn(move || {
    start_tx.send(start_controller.start()).unwrap();
  });
  assert!(
    start_rx.recv_timeout(Duration::from_millis(200)).is_err(),
    "start must wait for the zero-backend shutdown transition to finish"
  );

  release_drop_tx.send(()).unwrap();
  submitter.join().unwrap();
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

  let ran = Arc::new(AtomicBool::new(false));
  let ran_task = Arc::clone(&ran);
  controller
    .try_spawn_detached(async move {
      ran_task.store(true, Ordering::SeqCst);
    })
    .unwrap_or_else(|_| panic!("submission after rejected destruction must create the backend"));
  let dispatch = controller_current_thread_dispatch(&controller);
  controller.drive_current_thread_dispatch(dispatch, false);
  assert!(ran.load(Ordering::SeqCst));
  controller.shutdown().unwrap();
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn stopped_shutdown_blocks_restart_until_rejected_destruction_retires() {
  use std::sync::mpsc;

  struct BlockingDropFuture {
    entered: mpsc::Sender<()>,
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
      self.entered.send(()).unwrap();
      self.release.recv().unwrap();
    }
  }

  let controller = Arc::new(current_thread_controller("stopped-submission-drop"));
  let old_generation = controller.backend().generation();
  controller.shutdown().unwrap();

  let (drop_entered_tx, drop_entered_rx) = mpsc::channel();
  let (release_drop_tx, release_drop_rx) = mpsc::channel();
  let submit_controller = Arc::clone(&controller);
  let submitter = std::thread::spawn(move || {
    let result = futures::executor::block_on(submit_controller.spawn(BlockingDropFuture {
      entered: drop_entered_tx,
      release: release_drop_rx,
    }));
    assert!(
      result.is_err(),
      "the stopped runtime must reject the submission"
    );
  });
  drop_entered_rx
    .recv_timeout(Duration::from_secs(2))
    .unwrap();

  let (shutdown_tx, shutdown_rx) = mpsc::channel();
  let shutdown_controller = Arc::clone(&controller);
  let shutdown = std::thread::spawn(move || {
    shutdown_tx.send(shutdown_controller.shutdown()).unwrap();
  });
  wait_until(
    "stopped shutdown to enter its zero-backend transition",
    || {
      matches!(
        controller
          .state
          .lock()
          .unwrap_or_else(std::sync::PoisonError::into_inner)
          .lifecycle,
        RuntimeLifecycle::StoppingWithoutBackend(ZeroBackendShutdownTarget::Stopped)
      )
    },
  );

  let (start_tx, start_rx) = mpsc::channel();
  let start_controller = Arc::clone(&controller);
  let starter = std::thread::spawn(move || {
    start_tx.send(start_controller.start()).unwrap();
  });
  assert!(
    shutdown_rx
      .recv_timeout(Duration::from_millis(200))
      .is_err(),
    "stopped shutdown must wait for rejected destruction"
  );
  assert!(
    start_rx.recv_timeout(Duration::from_millis(200)).is_err(),
    "restart must wait for the stopped zero-backend transition"
  );

  release_drop_tx.send(()).unwrap();
  submitter.join().unwrap();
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

  let new_generation = controller.backend().generation();
  assert_ne!(new_generation, old_generation);
  controller.shutdown().unwrap();
}

#[test]
fn failed_initial_submission_destructor_cannot_reenter_shutdown() {
  use std::sync::mpsc;

  struct ShutdownOnDrop {
    controller: Arc<RuntimeController>,
    result: mpsc::Sender<Result<(), RuntimeConfigError>>,
  }

  impl Future for ShutdownOnDrop {
    type Output = ();

    fn poll(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<()> {
      Poll::Pending
    }
  }

  impl Drop for ShutdownOnDrop {
    fn drop(&mut self) {
      self.result.send(self.controller.shutdown()).unwrap();
    }
  }

  let controller = Arc::new(current_thread_controller(
    "failed-initial-reentrant-shutdown",
  ));
  let (result_tx, result_rx) = mpsc::channel();
  FAIL_NEXT_RUNTIME_BACKEND_CREATION.with(|fail| fail.set(true));
  let rejected = futures::executor::block_on(controller.spawn(ShutdownOnDrop {
    controller: Arc::clone(&controller),
    result: result_tx,
  }));
  assert!(rejected.is_err());

  let error = result_rx
    .recv_timeout(Duration::from_secs(1))
    .expect("the rejected destructor must not self-deadlock")
    .expect_err("rejected destruction cannot wait for its own shutdown");
  assert!(error.to_string().contains("rejected submission"));
  {
    let state = controller
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    assert!(matches!(&state.lifecycle, RuntimeLifecycle::Initial));
    assert_eq!(state.rejected_drops, 0);
  }

  let handle = controller
    .try_spawn(async { 23usize })
    .unwrap_or_else(|_| panic!("a later backend creation retry must succeed"));
  let dispatch = controller_current_thread_dispatch(&controller);
  controller.drive_current_thread_dispatch(dispatch, false);
  assert_eq!(futures::executor::block_on(handle).unwrap(), 23);
  controller.shutdown().unwrap();
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn failed_initial_submission_destructor_cannot_reenter_start() {
  use std::sync::mpsc;

  struct StartOnDrop {
    controller: Arc<RuntimeController>,
    result: mpsc::Sender<Result<(), RuntimeConfigError>>,
    release: mpsc::Receiver<()>,
  }

  impl Future for StartOnDrop {
    type Output = ();

    fn poll(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<()> {
      Poll::Pending
    }
  }

  impl Drop for StartOnDrop {
    fn drop(&mut self) {
      self.result.send(self.controller.start()).unwrap();
      self.release.recv().unwrap();
    }
  }

  let controller = Arc::new(current_thread_controller("failed-initial-reentrant-start"));
  let (result_tx, result_rx) = mpsc::channel();
  let (release_drop_tx, release_drop_rx) = mpsc::channel();
  let (submission_tx, submission_rx) = mpsc::channel();
  let submit_controller = Arc::clone(&controller);
  let submitter = std::thread::spawn(move || {
    FAIL_NEXT_RUNTIME_BACKEND_CREATION.with(|fail| fail.set(true));
    let rejected = futures::executor::block_on(submit_controller.spawn(StartOnDrop {
      controller: Arc::clone(&submit_controller),
      result: result_tx,
      release: release_drop_rx,
    }));
    submission_tx.send(rejected).unwrap();
  });

  let error = result_rx
    .recv_timeout(Duration::from_secs(1))
    .expect("the rejected destructor must not self-deadlock")
    .expect_err("rejected destruction must not report a successful runtime start");
  assert!(error.to_string().contains("rejected submission"));
  {
    let state = controller
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    assert!(matches!(&state.lifecycle, RuntimeLifecycle::Initial));
    assert_eq!(state.rejected_drops, 1);
  }

  let (wait_entered_tx, wait_entered_rx) = mpsc::channel();
  let (external_start_tx, external_start_rx) = mpsc::channel();
  let start_controller = Arc::clone(&controller);
  let starter = std::thread::spawn(move || {
    BEFORE_INITIAL_START_WAIT_TEST_HOOK.with(|slot| {
      *slot.borrow_mut() = Some(Box::new(move || {
        wait_entered_tx.send(()).unwrap();
      }));
    });
    external_start_tx.send(start_controller.start()).unwrap();
  });
  wait_entered_rx
    .recv_timeout(Duration::from_secs(1))
    .expect("external start must reach the Initial rejected-destruction wait");
  assert!(
    external_start_rx.try_recv().is_err(),
    "external start must not return while rejected destruction remains active"
  );

  release_drop_tx.send(()).unwrap();
  assert!(
    submission_rx
      .recv_timeout(Duration::from_secs(2))
      .unwrap()
      .is_err()
  );
  submitter.join().unwrap();
  external_start_rx
    .recv_timeout(Duration::from_secs(2))
    .unwrap()
    .unwrap();
  starter.join().unwrap();

  {
    let state = controller
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    assert!(matches!(&state.lifecycle, RuntimeLifecycle::Initial));
    assert_eq!(state.rejected_drops, 0);
  }

  let handle = controller
    .try_spawn(async { 31usize })
    .unwrap_or_else(|_| panic!("a later backend creation retry must succeed"));
  let dispatch = controller_current_thread_dispatch(&controller);
  controller.drive_current_thread_dispatch(dispatch, false);
  assert_eq!(futures::executor::block_on(handle).unwrap(), 31);
  controller.shutdown().unwrap();
}

#[cfg(panic = "unwind")]
#[test]
fn failed_initial_block_on_destruction_blocks_retry_and_shutdown() {
  use std::sync::mpsc;

  struct BlockingDropFuture {
    controller: Arc<RuntimeController>,
    entered: mpsc::Sender<(Option<u64>, Result<(), RuntimeConfigError>)>,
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
      let generation = ACTIVE_RUNTIME_GENERATION.with(std::cell::Cell::get);
      self
        .entered
        .send((generation, self.controller.shutdown()))
        .unwrap();
      self.release.recv().unwrap();
    }
  }

  let controller = Arc::new(current_thread_controller("failed-initial-block-on-drop"));
  let (drop_entered_tx, drop_entered_rx) = mpsc::channel();
  let (release_drop_tx, release_drop_rx) = mpsc::channel();
  let (runner_done_tx, runner_done_rx) = mpsc::channel();
  let runner_controller = Arc::clone(&controller);
  let runner = std::thread::spawn(move || {
    FAIL_NEXT_RUNTIME_BACKEND_CREATION.with(|fail| fail.set(true));
    let result = catch_unwind(AssertUnwindSafe(|| {
      block_on_with_controller(
        &runner_controller,
        BlockingDropFuture {
          controller: Arc::clone(&runner_controller),
          entered: drop_entered_tx,
          release: release_drop_rx,
        },
      );
    }));
    runner_done_tx.send(result.is_err()).unwrap();
  });

  let (generation, reentrant_shutdown) = drop_entered_rx
    .recv_timeout(Duration::from_secs(2))
    .expect("failed block_on acquisition must destroy its owned future");
  assert_eq!(generation, None, "no runtime generation was created");
  let error =
    reentrant_shutdown.expect_err("rejected block_on destruction cannot wait for its own shutdown");
  assert!(error.to_string().contains("rejected submission"));

  let Err(retry_error) = controller.try_backend() else {
    panic!("backend retry must remain closed during rejected block_on destruction");
  };
  assert!(retry_error.to_string().contains("rejected submission"));

  let (shutdown_tx, shutdown_rx) = mpsc::channel();
  let shutdown_controller = Arc::clone(&controller);
  let shutdown = std::thread::spawn(move || {
    shutdown_tx.send(shutdown_controller.shutdown()).unwrap();
  });
  assert!(
    shutdown_rx
      .recv_timeout(Duration::from_millis(200))
      .is_err(),
    "initial shutdown must wait for rejected block_on destruction"
  );

  release_drop_tx.send(()).unwrap();
  assert!(
    runner_done_rx.recv_timeout(Duration::from_secs(2)).unwrap(),
    "block_on must preserve its infallible panic contract after contained cleanup"
  );
  runner.join().unwrap();
  shutdown_rx
    .recv_timeout(Duration::from_secs(2))
    .unwrap()
    .unwrap();
  shutdown.join().unwrap();

  controller
    .start()
    .expect("zero-generation shutdown must remain restartable");
  let ran = Arc::new(AtomicBool::new(false));
  let ran_task = Arc::clone(&ran);
  controller
    .try_spawn_detached(async move {
      ran_task.store(true, Ordering::SeqCst);
    })
    .unwrap_or_else(|_| panic!("backend creation must succeed after rejected cleanup retires"));
  let dispatch = controller_current_thread_dispatch(&controller);
  controller.drive_current_thread_dispatch(dispatch, false);
  assert!(ran.load(Ordering::SeqCst));
  controller.shutdown().unwrap();
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn public_block_on_contains_poll_and_drop_double_panic() {
  if run_in_subprocess(
    public_block_on_contains_poll_and_drop_double_panic,
    "a block_on poll panic plus future destructor panic must not abort the process",
  ) {
    struct PanicInPollAndDrop;

    impl Future for PanicInPollAndDrop {
      type Output = ();

      fn poll(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<()> {
        panic!("intentional block_on poll panic");
      }
    }

    impl Drop for PanicInPollAndDrop {
      fn drop(&mut self) {
        panic!("intentional block_on future destructor panic");
      }
    }

    let controller = current_thread_controller("block-on-double-panic");
    assert!(
      catch_unwind(AssertUnwindSafe(|| {
        block_on_with_controller(&controller, PanicInPollAndDrop);
      }))
      .is_err(),
      "the original poll panic must still reach the caller"
    );
    controller
      .shutdown()
      .expect("contained future destruction must not strand the runtime");
  }
}

#[test]
fn real_generation_after_zero_work_cycle_keeps_frozen_restart_semantics() {
  let controller = RuntimeController::new();
  controller
    .start()
    .expect("initial lifecycle start must succeed");
  controller
    .shutdown()
    .expect("zero-work lifecycle shutdown must succeed");
  controller
    .start()
    .expect("zero-work lifecycle restart must remain lazy");
  controller
    .configure(RuntimeOptions {
      flavor: RuntimeFlavor::CurrentThread,
      worker_threads: 1,
      max_blocking_tasks: 1,
      thread_name_prefix: "lifecycle-zero-work-real-generation".to_string(),
      park_deadline: None,
      drain_linger: DEFAULT_DRAIN_LINGER,
    })
    .expect("configuration before first real async use must succeed");

  let first_generation = controller.backend().generation();
  controller
    .shutdown()
    .expect("the first real generation must stop");
  assert!(matches!(
    &controller
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner)
      .lifecycle,
    RuntimeLifecycle::Stopped
  ));
  let error = controller
    .configure(RuntimeOptions::default())
    .expect_err("a real generation must permanently freeze configuration");
  assert_eq!(
    error.to_string(),
    "the async runtime configuration is frozen; configure it before the first async call"
  );

  controller
    .start()
    .expect("the stopped real generation must restart");
  let restarted_generation = {
    let state = controller
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    let RuntimeLifecycle::Running(backend) = &state.lifecycle else {
      panic!("a real generation restart must eagerly create its replacement backend");
    };
    backend.generation()
  };
  assert_ne!(
    restarted_generation, first_generation,
    "a real generation restart must not reuse the retired backend"
  );
  controller
    .shutdown()
    .expect("the replacement generation must stop");
}

#[test]
fn runtime_controller_rejects_submissions_after_shutdown() {
  let controller = current_thread_controller("lifecycle-reject");
  controller.start().expect("runtime must start");
  drop(controller.backend());
  controller.shutdown().expect("runtime must stop");

  let async_ran = Arc::new(AtomicBool::new(false));
  let async_ran_task = Arc::clone(&async_ran);
  let Err(rejected_future) = controller.try_spawn_detached(async move {
    async_ran_task.store(true, Ordering::SeqCst);
  }) else {
    panic!("shutdown must reject async work");
  };
  assert!(
    !async_ran.load(Ordering::SeqCst),
    "a rejected future must not be polled"
  );
  futures::executor::block_on(rejected_future);
  assert!(
    async_ran.load(Ordering::SeqCst),
    "the original future must remain usable"
  );

  let blocking_ran = Arc::new(AtomicBool::new(false));
  let blocking_ran_task = Arc::clone(&blocking_ran);
  let Err((blocking_error, rejected_work)) = controller.try_spawn_blocking(move || {
    blocking_ran_task.store(true, Ordering::SeqCst);
    7
  }) else {
    panic!("shutdown must reject blocking work");
  };
  assert_eq!(
    blocking_error.to_string(),
    "the async runtime is stopped; call start before submitting work"
  );
  assert!(
    !blocking_ran.load(Ordering::SeqCst),
    "rejected blocking work must not run"
  );
  assert_eq!(
    rejected_work(),
    7,
    "the original closure must remain usable"
  );

  let config_error = controller
    .configure(RuntimeOptions::default())
    .expect_err("shutdown must not make runtime configuration mutable again");
  assert_eq!(
    config_error.to_string(),
    "the async runtime configuration is frozen; configure it before the first async call"
  );

  let state = controller
    .state
    .lock()
    .unwrap_or_else(std::sync::PoisonError::into_inner);
  assert!(matches!(&state.lifecycle, RuntimeLifecycle::Stopped));
}

#[test]
fn rejected_future_can_be_resubmitted_after_restart() {
  let controller = current_thread_controller("lifecycle-retry-future");
  controller.start().expect("runtime must start");
  drop(controller.backend());
  controller.shutdown().expect("runtime must stop");

  let runs = Arc::new(AtomicUsize::new(0));
  let runs_task = Arc::clone(&runs);
  let future = async move {
    runs_task.fetch_add(1, Ordering::SeqCst);
    23
  };
  let Err((error, future)) = controller.try_spawn(future) else {
    panic!("stopped runtime must reject the future");
  };
  assert!(error.to_string().contains("runtime is stopped"));
  assert_eq!(runs.load(Ordering::SeqCst), 0);

  controller.start().expect("runtime must restart");
  let handle = controller
    .try_spawn(future)
    .unwrap_or_else(|_| panic!("restart must accept retained future"));
  let dispatch = controller_current_thread_dispatch(&controller);
  controller.drive_current_thread_dispatch(dispatch, false);
  assert_eq!(
    futures::executor::block_on(handle).expect("retained future must complete"),
    23
  );
  assert_eq!(runs.load(Ordering::SeqCst), 1);
  controller
    .shutdown()
    .expect("replacement runtime must stop");
}

#[test]
fn runtime_controller_start_after_shutdown_accepts_work() {
  let controller = current_thread_controller("lifecycle-restart");
  controller.start().expect("runtime must start");
  drop(controller.backend());
  controller.shutdown().expect("runtime must stop");
  controller.start().expect("runtime must restart");

  let async_ran = Arc::new(AtomicBool::new(false));
  let async_ran_task = Arc::clone(&async_ran);
  controller
    .try_spawn_detached(async move {
      async_ran_task.store(true, Ordering::SeqCst);
    })
    .unwrap_or_else(|_| panic!("restarted runtime must accept async work"));
  assert!(
    !async_ran.load(Ordering::SeqCst),
    "hostless CurrentThread submission must remain enqueue-only"
  );
  let dispatch = controller_current_thread_dispatch(&controller);
  controller.drive_current_thread_dispatch(dispatch, false);
  assert!(
    async_ran.load(Ordering::SeqCst),
    "restarted runtime must poll submitted work"
  );

  let Ok(handle) = controller.try_spawn_blocking(|| 11) else {
    panic!("restarted runtime must accept blocking work");
  };
  assert_eq!(
    futures::executor::block_on(handle).expect("blocking work must complete after restart"),
    11
  );
}

#[test]
fn stale_current_thread_host_callback_cannot_drive_a_restarted_generation() {
  let controller = current_thread_controller("stale-host-generation");
  let old_generation = controller.backend().generation();
  let old_dispatch = controller_current_thread_dispatch(&controller);
  controller.shutdown().unwrap();
  controller.start().unwrap();
  let new_generation = controller.backend().generation();
  assert_ne!(new_generation, old_generation);

  let ran = Arc::new(AtomicBool::new(false));
  let ran_task = Arc::clone(&ran);
  controller
    .try_spawn_detached(async move {
      ran_task.store(true, Ordering::SeqCst);
    })
    .unwrap_or_else(|_| panic!("the restarted runtime must accept work"));
  let new_dispatch = controller_current_thread_dispatch(&controller);
  assert_ne!(new_dispatch, old_dispatch);

  controller.drive_current_thread_dispatch(old_dispatch, false);
  assert!(
    !ran.load(Ordering::SeqCst),
    "a callback from the retired generation must not touch the restarted executor"
  );
  controller.drive_current_thread_dispatch(new_dispatch, false);
  assert!(ran.load(Ordering::SeqCst));
  controller.shutdown().unwrap();
}

#[test]
fn stale_current_thread_dispatch_cancellation_cannot_clear_a_restarted_generation() {
  let controller = current_thread_controller("stale-host-cancellation");
  let old_generation = controller.backend().generation();
  let old_dispatch = controller_current_thread_dispatch(&controller);
  controller.shutdown().unwrap();
  controller.start().unwrap();
  let backend = controller.backend();
  let new_generation = backend.generation();
  assert_ne!(new_generation, old_generation);
  let RuntimeExecutor::CurrentThread(executor) = &backend.executor else {
    panic!("configured CurrentThread backend must create a CurrentThread executor");
  };
  let new_dispatch = current_thread_dispatch(executor);
  assert_ne!(new_dispatch, old_dispatch);

  controller.cancel_current_thread_dispatch_for_test(old_dispatch);
  assert_eq!(
    executor.dispatch_pending.load(Ordering::Acquire),
    new_dispatch,
    "a delayed failure from the retired generation must not release the replacement latch"
  );

  controller.cancel_current_thread_dispatch_for_test(new_dispatch);
  assert_eq!(
    executor.dispatch_pending.load(Ordering::Acquire),
    0,
    "the live generation must be able to cancel its accepted dispatch"
  );
  drop(backend);
  controller.shutdown().unwrap();
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn retained_current_thread_outputs_cannot_access_a_restarted_generation() {
  use std::sync::mpsc;

  type ProbeResult = (
    &'static str,
    Option<u64>,
    Result<(), String>,
    Result<(), String>,
    Result<(), String>,
  );

  struct StaleGenerationProbe {
    label: &'static str,
    controller: Arc<RuntimeController>,
    result: mpsc::Sender<ProbeResult>,
  }

  impl Drop for StaleGenerationProbe {
    fn drop(&mut self) {
      let generation = active_runtime_generation();
      let submission = match self.controller.try_spawn(async {}) {
        Ok(handle) => {
          drop(handle);
          Ok(())
        }
        Err((error, future)) => {
          drop(future);
          Err(error.to_string())
        }
      };
      let start = self.controller.start().map_err(|error| error.to_string());
      let shutdown = self
        .controller
        .shutdown()
        .map_err(|error| error.to_string());
      self
        .result
        .send((self.label, generation, submission, start, shutdown))
        .unwrap();
    }
  }

  let controller = Arc::new(current_thread_controller("retained-current-thread-output"));
  let old_generation = controller.backend().generation();
  let (result_tx, result_rx) = mpsc::channel();

  let async_controller = Arc::clone(&controller);
  let async_result = result_tx.clone();
  let async_handle = controller
    .try_spawn(async move {
      StaleGenerationProbe {
        label: "async",
        controller: async_controller,
        result: async_result,
      }
    })
    .unwrap_or_else(|_| panic!("the first generation must accept the async output"));
  let old_dispatch = controller_current_thread_dispatch(&controller);
  controller.drive_current_thread_dispatch(old_dispatch, false);

  let ready_controller = Arc::clone(&controller);
  let ready_handle = controller
    .try_spawn_blocking(move || StaleGenerationProbe {
      label: "ready",
      controller: ready_controller,
      result: result_tx,
    })
    .unwrap_or_else(|_| panic!("the first generation must accept the immediate output"));

  controller.shutdown().unwrap();
  controller.start().unwrap();
  let new_generation = controller.backend().generation();
  assert_ne!(new_generation, old_generation);

  drop(async_handle);
  let async_result = result_rx
    .recv_timeout(Duration::from_secs(2))
    .expect("the retained async output must be destroyed without waiting on the replacement");
  drop(ready_handle);
  let ready_result = result_rx
    .recv_timeout(Duration::from_secs(2))
    .expect("the retained immediate output must be destroyed without touching the replacement");

  for (expected_label, result) in [("async", async_result), ("ready", ready_result)] {
    let (label, generation, submission, start, shutdown) = result;
    assert_eq!(label, expected_label);
    assert_eq!(generation, Some(old_generation));
    for error in [submission, start, shutdown] {
      assert!(
        error
          .expect_err("retired-generation output destruction must be rejected")
          .contains("retired generation")
      );
    }
  }

  let survivor = controller
    .try_spawn(async { 29usize })
    .unwrap_or_else(|_| panic!("the replacement generation must remain usable"));
  let new_dispatch = controller_current_thread_dispatch(&controller);
  controller.drive_current_thread_dispatch(new_dispatch, false);
  assert_eq!(futures::executor::block_on(survivor).unwrap(), 29);
  controller.shutdown().unwrap();
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn retained_blocking_output_cannot_wait_on_replacement_shutdown() {
  use std::sync::mpsc;

  struct ShutdownOnDrop {
    controller: Arc<RuntimeController>,
    result: mpsc::Sender<(Option<u64>, Result<(), RuntimeConfigError>)>,
  }

  impl Drop for ShutdownOnDrop {
    fn drop(&mut self) {
      self
        .result
        .send((active_runtime_generation(), self.controller.shutdown()))
        .unwrap();
    }
  }

  let controller = Arc::new(multi_thread_controller("retained-blocking-output", 2, 1));
  let old_generation = controller.backend().generation();
  let (result_tx, result_rx) = mpsc::channel();
  let old_handle = controller
    .try_spawn_blocking({
      let controller = Arc::clone(&controller);
      move || ShutdownOnDrop {
        controller,
        result: result_tx,
      }
    })
    .unwrap_or_else(|_| panic!("the first generation must accept the blocking output"));
  wait_until(
    "the first-generation blocking result to be buffered",
    || {
      controller
        .metrics
        .blocking_tasks_completed
        .load(Ordering::Acquire)
        == 1
    },
  );
  controller.shutdown().unwrap();
  controller.start().unwrap();
  let new_generation = controller.backend().generation();
  assert_ne!(new_generation, old_generation);

  let (holder_started_tx, holder_started_rx) = mpsc::channel();
  let (release_holder_tx, release_holder_rx) = mpsc::channel();
  let holder = controller
    .try_spawn_blocking(move || {
      holder_started_tx.send(()).unwrap();
      release_holder_rx.recv().unwrap();
    })
    .unwrap_or_else(|_| panic!("the replacement generation must accept the blocking holder"));
  holder_started_rx
    .recv_timeout(Duration::from_secs(2))
    .unwrap();

  let (shutdown_tx, shutdown_rx) = mpsc::channel();
  let shutdown_controller = Arc::clone(&controller);
  let shutdown = std::thread::spawn(move || {
    shutdown_tx.send(shutdown_controller.shutdown()).unwrap();
  });
  wait_until("the replacement generation to enter Stopping", || {
    matches!(
      controller.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner).lifecycle,
      RuntimeLifecycle::Stopping(identity) if identity.generation == new_generation
    )
  });

  let dropper = std::thread::spawn(move || drop(old_handle));
  let (observed_generation, reentrant_shutdown) =
    match result_rx.recv_timeout(Duration::from_secs(2)) {
      Ok(result) => result,
      Err(error) => {
        release_holder_tx.send(()).unwrap();
        let _ = shutdown_rx.recv_timeout(Duration::from_secs(2));
        let _ = dropper.join();
        let _ = shutdown.join();
        panic!("retained first-generation output waited on replacement shutdown: {error}");
      }
    };
  assert_eq!(observed_generation, Some(old_generation));
  let error = reentrant_shutdown
    .expect_err("a retained first-generation output must not control replacement shutdown");
  assert!(error.to_string().contains("retired generation"));

  release_holder_tx.send(()).unwrap();
  shutdown_rx
    .recv_timeout(Duration::from_secs(2))
    .unwrap()
    .unwrap();
  dropper.join().unwrap();
  shutdown.join().unwrap();
  futures::executor::block_on(holder).unwrap();
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn admitted_current_thread_host_turn_holds_shutdown_until_it_retires() {
  use std::sync::mpsc;

  let controller = Arc::new(current_thread_controller("host-admission-shutdown"));
  let generation = controller.backend().generation();
  let dispatch = controller_current_thread_dispatch(&controller);
  let (admitted_tx, admitted_rx) = mpsc::channel();
  let (release_tx, release_rx) = mpsc::channel();
  let driver_controller = Arc::clone(&controller);
  let driver = std::thread::spawn(move || {
    AFTER_CURRENT_THREAD_HOST_ADMISSION_TEST_HOOK.with(|slot| {
      *slot.borrow_mut() = Some(Box::new(move || {
        admitted_tx.send(()).unwrap();
        release_rx.recv().unwrap();
      }));
    });
    driver_controller.drive_current_thread_dispatch(dispatch, false);
  });
  admitted_rx
    .recv_timeout(Duration::from_secs(2))
    .expect("the host turn must claim its scheduler role before execution");

  let (shutdown_tx, shutdown_rx) = mpsc::channel();
  let shutdown_controller = Arc::clone(&controller);
  let shutdown = std::thread::spawn(move || {
    shutdown_tx.send(shutdown_controller.shutdown()).unwrap();
  });
  wait_until(
    "shutdown to close the admitted CurrentThread generation",
    || {
      let state = controller
        .state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
      matches!(
        &state.lifecycle,
        RuntimeLifecycle::Stopping(identity) if identity.generation == generation
      )
    },
  );
  assert!(
    shutdown_rx
      .recv_timeout(Duration::from_millis(200))
      .is_err(),
    "shutdown must wait for an admitted host callback even before it starts draining"
  );

  release_tx.send(()).unwrap();
  driver.join().unwrap();
  shutdown_rx
    .recv_timeout(Duration::from_secs(2))
    .unwrap()
    .unwrap();
  shutdown.join().unwrap();
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn spawn_racing_shutdown_cannot_recreate_backend() {
  use std::sync::mpsc;

  let controller = Arc::new(current_thread_controller("lifecycle-race"));
  controller.start().expect("runtime must start");
  drop(controller.backend());

  let (at_hook_tx, at_hook_rx) = mpsc::channel();
  let (release_tx, release_rx) = mpsc::channel();
  let ran = Arc::new(AtomicBool::new(false));
  let ran_task = Arc::clone(&ran);
  let worker_controller = Arc::clone(&controller);
  let worker = std::thread::spawn(move || {
    BEFORE_RUNTIME_SUBMISSION_LOCK_TEST_HOOK.with(|slot| {
      *slot.borrow_mut() = Some(Box::new(move || {
        at_hook_tx
          .send(())
          .expect("test coordinator must still be listening");
        release_rx
          .recv()
          .expect("test coordinator must release the submission");
      }));
    });

    let future = async move {
      ran_task.store(true, Ordering::SeqCst);
    };
    match worker_controller.try_spawn_detached(future) {
      Ok(()) => panic!("a submission linearized after shutdown must be rejected"),
      Err(future) => drop(future),
    }
  });

  at_hook_rx
    .recv_timeout(Duration::from_secs(5))
    .expect("submitting thread must stop before taking the controller lock");
  controller.shutdown().expect("runtime must stop");
  release_tx
    .send(())
    .expect("submitting thread must still be waiting");
  worker.join().expect("submitting thread must not panic");

  assert!(
    !ran.load(Ordering::SeqCst),
    "the rejected task must never run"
  );
  let state = controller
    .state
    .lock()
    .unwrap_or_else(std::sync::PoisonError::into_inner);
  assert!(
    matches!(&state.lifecycle, RuntimeLifecycle::Stopped),
    "the rejected submission must not lazily recreate a backend"
  );
}
