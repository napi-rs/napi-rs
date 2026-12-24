use super::*;

static CURRENT_THREAD_ADMISSION_HOST_DISPATCHES: AtomicUsize = AtomicUsize::new(0);

static CURRENT_THREAD_BLOCKING_BUDGET_HOST_DISPATCHES: AtomicUsize = AtomicUsize::new(0);
static CURRENT_THREAD_BUDGET_HOST_DISPATCHES: AtomicUsize = AtomicUsize::new(0);

static CURRENT_THREAD_STOPPED_HOST_DISPATCHES: AtomicUsize = AtomicUsize::new(0);

fn reject_current_thread_host_dispatch(_dispatch: u64) -> CurrentThreadHostDispatchResult {
  CurrentThreadHostDispatchResult::Unavailable
}

fn count_current_thread_budget_host_dispatch(_dispatch: u64) -> CurrentThreadHostDispatchResult {
  CURRENT_THREAD_BUDGET_HOST_DISPATCHES.fetch_add(1, Ordering::SeqCst);
  CurrentThreadHostDispatchResult::Accepted
}

fn count_current_thread_blocking_budget_host_dispatch(
  _dispatch: u64,
) -> CurrentThreadHostDispatchResult {
  CURRENT_THREAD_BLOCKING_BUDGET_HOST_DISPATCHES.fetch_add(1, Ordering::SeqCst);
  CurrentThreadHostDispatchResult::Accepted
}

fn count_current_thread_admission_host_dispatch(_dispatch: u64) -> CurrentThreadHostDispatchResult {
  CURRENT_THREAD_ADMISSION_HOST_DISPATCHES.fetch_add(1, Ordering::SeqCst);
  CurrentThreadHostDispatchResult::Accepted
}

fn count_current_thread_stopped_host_dispatch(_dispatch: u64) -> CurrentThreadHostDispatchResult {
  CURRENT_THREAD_STOPPED_HOST_DISPATCHES.fetch_add(1, Ordering::SeqCst);
  CurrentThreadHostDispatchResult::Accepted
}

#[test]
fn current_thread_executor_drives_spawned_tasks() {
  let metrics = Arc::new(RuntimeMetrics::default());
  let executor = Arc::new(CurrentThreadExecutor::new(Arc::clone(&metrics)));
  let scheduler = Arc::clone(&executor);
  let (runnable, task) = async_task::spawn(async { 42 }, move |runnable| {
    scheduler.schedule(runnable);
  });

  executor.schedule(runnable);

  let mut output = None;
  {
    let mut future = std::pin::pin!(async {
      output = Some(task.await);
    });
    executor.block_on(future.as_mut());
  }
  assert_eq!(output, Some(42));
  assert_eq!(metrics.runnable_polls.load(Ordering::Relaxed), 1);
  assert_eq!(metrics.active_runnables.load(Ordering::Relaxed), 0);
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn current_thread_shutdown_wake_does_not_repoll_user_future() {
  use std::sync::mpsc;

  let executor = Arc::new(CurrentThreadExecutor::with_detection(
    Arc::new(RuntimeMetrics::default()),
    false,
    None,
  ));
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
    "a shutdown wake must be checked before the next CurrentThread user poll"
  );
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn current_thread_admitted_host_turn_does_not_poll_after_stop_publication() {
  use std::sync::mpsc;

  let metrics = Arc::new(RuntimeMetrics::default());
  let executor = Arc::new(CurrentThreadExecutor::with_task_dispatch(
    Arc::clone(&metrics),
    accept_current_thread_host_dispatch,
  ));
  let polls = Arc::new(AtomicUsize::new(0));
  let task_polls = Arc::clone(&polls);
  let (runnable, task) = async_task::spawn(
    async move {
      task_polls.fetch_add(1, Ordering::SeqCst);
    },
    |_| {},
  );
  executor.schedule(runnable);
  let dispatch = current_thread_dispatch(&executor);

  let (claim_locked_tx, claim_locked_rx) = mpsc::channel();
  let (release_claim_tx, release_claim_rx) = mpsc::channel();
  let driver_executor = Arc::clone(&executor);
  let driver = std::thread::spawn(move || {
    CURRENT_THREAD_RUNNABLE_CLAIM_TEST_HOOK.with(|slot| {
      *slot.borrow_mut() = Some(Box::new(move || {
        claim_locked_tx.send(()).unwrap();
        release_claim_rx.recv().unwrap();
      }));
    });
    driver_executor.drive_host_turn_for_dispatch(dispatch);
  });
  claim_locked_rx
    .recv_timeout(Duration::from_secs(2))
    .expect("the admitted host turn must pause before its runnable claim");

  executor.stop.publish_stopping();
  release_claim_tx.send(()).unwrap();
  driver.join().unwrap();

  assert_eq!(
    polls.load(Ordering::SeqCst),
    0,
    "stop publication must outrank a later runnable claim by an already-admitted host turn"
  );
  assert_eq!(metrics.queued_runnables.load(Ordering::Relaxed), 1);

  executor.begin_shutdown();
  assert!(
    futures::executor::block_on(task.fallible()).is_none(),
    "shutdown must cancel the runnable rejected by the stopped claim"
  );
  assert_eq!(metrics.queued_runnables.load(Ordering::Relaxed), 0);
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn current_thread_terminal_dispatch_cancellation_outranks_runnable_claim() {
  use std::sync::mpsc;

  let metrics = Arc::new(RuntimeMetrics::default());
  let executor = Arc::new(CurrentThreadExecutor::with_task_dispatch(
    Arc::clone(&metrics),
    accept_current_thread_host_dispatch,
  ));
  let polls = Arc::new(AtomicUsize::new(0));
  let task_polls = Arc::clone(&polls);
  let (runnable, task) = async_task::spawn(
    async move {
      task_polls.fetch_add(1, Ordering::SeqCst);
    },
    |_| {},
  );
  executor.schedule(runnable);

  let queue = executor
    .queue
    .lock()
    .unwrap_or_else(std::sync::PoisonError::into_inner);
  let (cancellation_published_tx, cancellation_published_rx) = mpsc::channel();
  let (cancellation_done_tx, cancellation_done_rx) = mpsc::channel();
  let cancelling_executor = Arc::clone(&executor);
  let cancellation = std::thread::spawn(move || {
    let scheduler = cancelling_executor
      .scheduler_idle_lock
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    let cancelling = cancelling_executor
      .begin_failed_dispatch_cancellation()
      .expect("the test must publish terminal dispatch cancellation");
    drop(scheduler);
    cancellation_published_tx.send(()).unwrap();
    cancelling_executor.cancel_work_after_host_dispatch_failure(cancelling);
    cancellation_done_tx.send(()).unwrap();
  });
  cancellation_published_rx
    .recv_timeout(Duration::from_secs(2))
    .expect("terminal dispatch cancellation must publish before queue draining");

  let claimant_executor = Arc::clone(&executor);
  let claimant = std::thread::spawn(move || claimant_executor.drain_one());
  assert!(
    !claimant.join().unwrap(),
    "a runnable claim after terminal cancellation publication must be rejected"
  );
  assert_eq!(polls.load(Ordering::SeqCst), 0);
  assert_eq!(metrics.queued_runnables.load(Ordering::Relaxed), 1);
  assert!(
    matches!(
      cancellation_done_rx.try_recv(),
      Err(mpsc::TryRecvError::Empty)
    ),
    "terminal cancellation must still be waiting to drain the queued runnable"
  );

  drop(queue);
  cancellation_done_rx
    .recv_timeout(Duration::from_secs(2))
    .expect("terminal cancellation must drain the rejected runnable");
  cancellation.join().unwrap();
  assert!(
    futures::executor::block_on(task.fallible()).is_none(),
    "terminal cancellation must cancel the runnable it prevented from starting"
  );
  assert_eq!(metrics.queued_runnables.load(Ordering::Relaxed), 0);
}

#[test]
fn current_thread_pending_dispatch_does_not_allocate_another_capability() {
  let executor = Arc::new(CurrentThreadExecutor::with_task_dispatch(
    Arc::new(RuntimeMetrics::default()),
    accept_current_thread_host_dispatch,
  ));
  let pending = u64::MAX - 1;
  executor.dispatch_pending.store(pending, Ordering::Release);
  let mut allocations = 0;

  executor.request_drain_with(|| {
    allocations += 1;
    u64::MAX
  });

  assert_eq!(allocations, 0);
  assert_eq!(executor.dispatch_pending.load(Ordering::Acquire), pending);
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn current_thread_stopped_dispatch_claim_is_rejected_under_scheduler_lock() {
  use std::sync::mpsc;

  let executor = Arc::new(CurrentThreadExecutor::with_task_dispatch(
    Arc::new(RuntimeMetrics::default()),
    accept_current_thread_host_dispatch,
  ));
  let dispatch = current_thread_dispatch(&executor);
  let scheduler = executor
    .scheduler_idle_lock
    .lock()
    .unwrap_or_else(std::sync::PoisonError::into_inner);
  let (claiming_tx, claiming_rx) = mpsc::channel();
  let (claimed_tx, claimed_rx) = mpsc::channel();
  let claiming_executor = Arc::clone(&executor);
  let claimant = std::thread::spawn(move || {
    claiming_tx.send(()).unwrap();
    claimed_tx
      .send(claiming_executor.try_admit_host_turn(dispatch).is_some())
      .unwrap();
  });
  claiming_rx.recv_timeout(Duration::from_secs(2)).unwrap();

  executor.stop.begin_shutdown();
  drop(scheduler);

  assert!(
    !claimed_rx.recv_timeout(Duration::from_secs(2)).unwrap(),
    "an old-generation dispatch must not claim a host turn after stop becomes visible"
  );
  claimant.join().unwrap();
  assert_eq!(
    executor.dispatch_pending.load(Ordering::Acquire),
    dispatch,
    "rejecting the stopped claim must not consume its stale capability"
  );
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn current_thread_stopped_dispatch_publication_is_rejected_under_scheduler_lock() {
  use std::sync::mpsc;

  CURRENT_THREAD_STOPPED_HOST_DISPATCHES.store(0, Ordering::SeqCst);
  let metrics = Arc::new(RuntimeMetrics::default());
  let executor = Arc::new(CurrentThreadExecutor::with_task_dispatch(
    Arc::clone(&metrics),
    count_current_thread_stopped_host_dispatch,
  ));
  let scheduler = executor
    .scheduler_idle_lock
    .lock()
    .unwrap_or_else(std::sync::PoisonError::into_inner);
  let (publication_blocked_tx, publication_blocked_rx) = mpsc::channel();
  let scheduling_executor = Arc::clone(&executor);
  let scheduling = std::thread::spawn(move || {
    CURRENT_THREAD_DISPATCH_PUBLICATION_BLOCKED_TEST_HOOK.with(|slot| {
      *slot.borrow_mut() = Some(Box::new(move || {
        publication_blocked_tx.send(()).unwrap();
      }));
    });
    let scheduler = Arc::clone(&scheduling_executor);
    let (runnable, task) = async_task::spawn(std::future::pending::<()>(), move |runnable| {
      scheduler.schedule(runnable);
    });
    task.detach();
    scheduling_executor.schedule(runnable);
  });

  publication_blocked_rx
    .recv_timeout(Duration::from_secs(2))
    .expect("dispatch publication must block behind the scheduler-idle mutex");
  executor.begin_shutdown();
  drop(scheduler);
  scheduling.join().unwrap();
  executor.wait_until_scheduler_idle();

  assert_eq!(
    CURRENT_THREAD_STOPPED_HOST_DISPATCHES.load(Ordering::SeqCst),
    0,
    "a publication that reaches the scheduler-idle barrier after stop must not call the host"
  );
  assert_eq!(executor.dispatch_pending.load(Ordering::Acquire), 0);
  assert_eq!(metrics.queued_runnables.load(Ordering::Relaxed), 0);
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn current_thread_host_dispatch_does_not_poll_inline_from_shared_wake() {
  use std::{sync::mpsc, time::Duration};

  let metrics = Arc::new(RuntimeMetrics::default());
  let executor = Arc::new(CurrentThreadExecutor::with_task_dispatch(
    Arc::clone(&metrics),
    accept_current_thread_host_dispatch,
  ));
  let scheduler = Arc::clone(&executor);
  let completed = Arc::new(AtomicBool::new(false));
  let completed_task = Arc::clone(&completed);
  let (wake_tx, wake_rx) = futures::channel::oneshot::channel::<()>();
  let shared = async move {
    wake_rx.await.expect("wake sender dropped");
  }
  .boxed()
  .shared();
  let (runnable, task) = async_task::spawn(
    async move {
      shared.await;
      completed_task.store(true, Ordering::SeqCst);
    },
    move |runnable| scheduler.schedule(runnable),
  );

  executor.schedule(runnable);
  assert!(
    !completed.load(Ordering::SeqCst),
    "accepted host dispatch must defer the first poll"
  );
  executor.drive_host_turn();

  let (send_returned_tx, send_returned_rx) = mpsc::sync_channel(1);
  std::thread::spawn(move || {
    wake_tx.send(()).expect("shared wake receiver dropped");
    send_returned_tx.send(()).unwrap();
  });
  send_returned_rx
    .recv_timeout(Duration::from_secs(1))
    .expect("Shared wake re-entered its own waker mutex through inline polling");
  assert!(
    !completed.load(Ordering::SeqCst),
    "the wake must remain queued until a fresh host turn"
  );

  executor.drive_host_turn();
  futures::executor::block_on(task);
  assert!(completed.load(Ordering::SeqCst));
  assert_eq!(metrics.queued_runnables.load(Ordering::Relaxed), 0);
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn current_thread_hostless_wake_is_enqueue_only() {
  use std::{sync::mpsc, time::Duration};

  struct LockOnSecondPoll {
    gate: Arc<Mutex<()>>,
    first: bool,
    waker: Option<mpsc::Sender<Waker>>,
    completed: Arc<AtomicBool>,
  }

  impl Future for LockOnSecondPoll {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
      if self.first {
        self.first = false;
        self.waker.take().unwrap().send(cx.waker().clone()).unwrap();
        return Poll::Pending;
      }
      drop(self.gate.lock().unwrap());
      self.completed.store(true, Ordering::SeqCst);
      Poll::Ready(())
    }
  }

  let metrics = Arc::new(RuntimeMetrics::default());
  let executor = Arc::new(CurrentThreadExecutor::new(metrics));
  let gate = Arc::new(Mutex::new(()));
  let completed = Arc::new(AtomicBool::new(false));
  let (waker_tx, waker_rx) = mpsc::channel();
  let scheduler = Arc::clone(&executor);
  let (runnable, task) = async_task::spawn(
    LockOnSecondPoll {
      gate: Arc::clone(&gate),
      first: true,
      waker: Some(waker_tx),
      completed: Arc::clone(&completed),
    },
    move |runnable| scheduler.schedule(runnable),
  );
  executor.schedule(runnable);
  executor.drive_host_turn();
  let waker = waker_rx.recv_timeout(Duration::from_secs(1)).unwrap();

  let (returned_tx, returned_rx) = mpsc::channel();
  let wake_gate = Arc::clone(&gate);
  let waking = std::thread::spawn(move || {
    let _held = wake_gate.lock().unwrap();
    waker.wake();
    returned_tx.send(()).unwrap();
  });
  returned_rx
    .recv_timeout(Duration::from_secs(1))
    .expect("hostless wake must enqueue without polling under the caller's lock");
  waking.join().unwrap();
  assert!(!completed.load(Ordering::SeqCst));

  executor.drive_host_turn();
  futures::executor::block_on(task);
  assert!(completed.load(Ordering::SeqCst));
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn current_thread_hostless_submission_wakes_sleeping_block_on_driver() {
  use std::sync::mpsc;

  let controller = Arc::new(current_thread_controller(
    "current-thread-hostless-late-work",
  ));
  let backend = controller.backend();
  let RuntimeExecutor::CurrentThread(executor) = &backend.executor else {
    panic!("configured CurrentThread backend must create a CurrentThread executor");
  };
  let executor = Arc::clone(executor);
  drop(backend);

  let (value_tx, value_rx) = oneshot::channel();
  let (done_tx, done_rx) = mpsc::channel();
  let block_on_controller = Arc::clone(&controller);
  let runner = std::thread::spawn(move || {
    let mut output = None;
    let outcome = {
      let mut future = std::pin::pin!(async {
        output = Some(value_rx.await.expect("scheduled sender must deliver"));
      });
      block_on_controller.block_on(future.as_mut())
    };
    done_tx.send((outcome, output)).unwrap();
  });

  wait_until(
    "the hostless CurrentThread block_on driver to sleep",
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

  controller
    .try_spawn_detached(async move {
      value_tx
        .send(37usize)
        .expect("block_on receiver must remain alive");
    })
    .unwrap_or_else(|_| panic!("the running CurrentThread runtime must accept late work"));

  let (outcome, output) = done_rx
    .recv_timeout(Duration::from_secs(2))
    .expect("queue publication must wake the sleeping explicit driver");
  assert_eq!(outcome, BlockOnOutcome::Completed);
  assert_eq!(output, Some(37));
  runner.join().unwrap();
  controller.shutdown().unwrap();
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn current_thread_submission_wakes_older_driver_when_newer_is_blocked_in_poll() {
  use std::sync::mpsc;

  struct BlockingPoll {
    entered: Option<mpsc::Sender<()>>,
    release: mpsc::Receiver<()>,
  }

  impl Future for BlockingPoll {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<()> {
      self.entered.take().unwrap().send(()).unwrap();
      self.release.recv().unwrap();
      Poll::Ready(())
    }
  }

  let executor = Arc::new(CurrentThreadExecutor::with_task_dispatch(
    Arc::new(RuntimeMetrics::default()),
    reject_current_thread_host_dispatch,
  ));
  let (value_tx, value_rx) = oneshot::channel();
  let (older_done_tx, older_done_rx) = mpsc::channel();
  let older_executor = Arc::clone(&executor);
  let older = std::thread::spawn(move || {
    let mut value = None;
    {
      let mut future = std::pin::pin!(async {
        value = Some(value_rx.await.unwrap());
      });
      assert_eq!(
        older_executor.block_on(future.as_mut()),
        BlockOnOutcome::Completed
      );
    }
    older_done_tx.send(value.unwrap()).unwrap();
  });
  wait_until("the older CurrentThread driver to sleep", || {
    executor
      .stop
      .parkers
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner)
      .iter()
      .filter_map(Weak::upgrade)
      .any(|parker| parker.state.load(Ordering::SeqCst) == PARKER_SLEEPING)
  });

  let (newer_entered_tx, newer_entered_rx) = mpsc::channel();
  let (release_newer_tx, release_newer_rx) = mpsc::channel();
  let newer_executor = Arc::clone(&executor);
  let newer = std::thread::spawn(move || {
    let mut future = std::pin::pin!(BlockingPoll {
      entered: Some(newer_entered_tx),
      release: release_newer_rx
    });
    assert_eq!(
      newer_executor.block_on(future.as_mut()),
      BlockOnOutcome::Completed
    );
  });
  newer_entered_rx
    .recv_timeout(Duration::from_secs(1))
    .expect("the newer driver must be blocked inside its poll");

  let scheduler = Arc::clone(&executor);
  let (runnable, task) = async_task::spawn(
    async move {
      value_tx.send(41usize).unwrap();
    },
    move |runnable| scheduler.schedule(runnable),
  );
  task.detach();
  executor.schedule(runnable);

  assert_eq!(
    older_done_rx
      .recv_timeout(Duration::from_secs(2))
      .expect("queue publication must also wake the older sleeping driver"),
    41
  );
  release_newer_tx.send(()).unwrap();
  older.join().unwrap();
  newer.join().unwrap();
}

#[test]
fn current_thread_shutdown_cancels_host_queued_task() {
  use std::sync::mpsc;

  struct DropSignal(mpsc::Sender<()>);

  impl Drop for DropSignal {
    fn drop(&mut self) {
      self.0.send(()).unwrap();
    }
  }

  let metrics = Arc::new(RuntimeMetrics::default());
  let executor = Arc::new(CurrentThreadExecutor::with_task_dispatch(
    Arc::clone(&metrics),
    accept_current_thread_host_dispatch,
  ));
  let scheduler = Arc::clone(&executor);
  let (dropped_tx, dropped_rx) = mpsc::channel();
  let signal = DropSignal(dropped_tx);
  let (runnable, task) = async_task::spawn(
    async move {
      let _signal = signal;
      futures::future::pending::<()>().await;
    },
    move |runnable| scheduler.schedule(runnable),
  );

  executor.schedule(runnable);
  assert_eq!(metrics.queued_runnables.load(Ordering::Relaxed), 1);
  executor.begin_shutdown();

  dropped_rx
    .recv_timeout(Duration::from_secs(1))
    .expect("shutdown must drop a task queued behind a host turn");
  assert_eq!(metrics.queued_runnables.load(Ordering::Relaxed), 0);
  assert!(
    futures::executor::block_on(task.fallible()).is_none(),
    "the queued task handle must resolve as cancelled"
  );
}

#[test]
fn current_thread_new_host_republishes_the_existing_dispatch_capability() {
  reset_current_thread_recovery_host_dispatches();
  let metrics = Arc::new(RuntimeMetrics::default());
  let executor = Arc::new(CurrentThreadExecutor::with_task_dispatch(
    Arc::clone(&metrics),
    count_current_thread_recovery_host_dispatch,
  ));
  let scheduler = Arc::clone(&executor);
  let completed = Arc::new(AtomicBool::new(false));
  let completed_task = Arc::clone(&completed);
  let (runnable, task) = async_task::spawn(
    async move {
      completed_task.store(true, Ordering::SeqCst);
    },
    move |runnable| scheduler.schedule(runnable),
  );

  executor.schedule(runnable);
  assert_eq!(current_thread_recovery_host_dispatches(), 1);
  let lost_dispatch = current_thread_dispatch(&executor);

  // Model another host registering while the first host still owns an
  // accepted delivery. The executor capability stays stable; the host
  // registry gives the new registration a distinct delivery token.
  executor.request_drain_if_queued();
  assert_eq!(
    current_thread_recovery_host_dispatches(),
    2,
    "the newly registered host must receive the pending executor dispatch"
  );
  assert_eq!(current_thread_dispatch(&executor), lost_dispatch);
  executor.drive_host_turn_for_dispatch(lost_dispatch);
  futures::executor::block_on(task);
  assert!(completed.load(Ordering::SeqCst));
  assert_eq!(metrics.queued_runnables.load(Ordering::Relaxed), 0);

  let second_completed = Arc::new(AtomicBool::new(false));
  let second_completed_task = Arc::clone(&second_completed);
  let second_scheduler = Arc::clone(&executor);
  let (second_runnable, second_task) = async_task::spawn(
    async move {
      second_completed_task.store(true, Ordering::SeqCst);
    },
    move |runnable| second_scheduler.schedule(runnable),
  );
  executor.schedule(second_runnable);
  assert_eq!(
    current_thread_recovery_host_dispatches(),
    3,
    "work queued after the stale callback must receive a new dispatch"
  );
  let third_dispatch = current_thread_dispatch(&executor);

  // The already-consumed capability remains stale relative to dispatch 2 and
  // cannot service its work.
  executor.drive_host_turn_for_dispatch(lost_dispatch);
  assert!(!second_completed.load(Ordering::SeqCst));
  executor.drive_host_turn_for_dispatch(third_dispatch);
  futures::executor::block_on(second_task);
  assert!(second_completed.load(Ordering::SeqCst));

  let third_scheduler = Arc::clone(&executor);
  let (third_runnable, third_task) =
    async_task::spawn(async {}, move |runnable| third_scheduler.schedule(runnable));
  executor.schedule(third_runnable);
  assert_eq!(
    current_thread_recovery_host_dispatches(),
    4,
    "a stale callback must not leave the dispatch latch stuck"
  );
  executor.drive_host_turn();
  futures::executor::block_on(third_task);
}

#[test]
fn current_thread_new_host_joins_an_existing_recovery_dispatch() {
  let metrics = Arc::new(RuntimeMetrics::default());
  let executor = Arc::new(CurrentThreadExecutor::with_task_dispatch(
    Arc::clone(&metrics),
    accept_current_thread_host_dispatch,
  ));
  let scheduler = Arc::clone(&executor);
  let (runnable, task) = async_task::spawn(async { 17usize }, move |runnable| {
    scheduler.schedule(runnable)
  });

  executor.schedule(runnable);
  let failed_dispatch = current_thread_dispatch(&executor);
  executor.cancel_host_dispatch_for_test(failed_dispatch);
  let recovery_dispatch = current_thread_dispatch(&executor);
  assert_eq!(
    executor.recovery_dispatch.load(Ordering::Acquire),
    recovery_dispatch
  );

  executor.request_drain_if_queued();
  let new_host_dispatch = current_thread_dispatch(&executor);
  assert_eq!(new_host_dispatch, recovery_dispatch);
  assert_eq!(
    executor.recovery_dispatch.load(Ordering::Acquire),
    recovery_dispatch
  );
  assert_eq!(metrics.queued_runnables.load(Ordering::Relaxed), 1);

  executor.drive_host_turn_for_dispatch(new_host_dispatch);
  assert_eq!(futures::executor::block_on(task), 17);
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn current_thread_host_admission_serializes_dispatch_publication() {
  use std::sync::mpsc;

  CURRENT_THREAD_ADMISSION_HOST_DISPATCHES.store(0, Ordering::SeqCst);
  let metrics = Arc::new(RuntimeMetrics::default());
  let executor = Arc::new(CurrentThreadExecutor::with_task_dispatch(
    Arc::clone(&metrics),
    count_current_thread_admission_host_dispatch,
  ));
  let first_scheduler = Arc::clone(&executor);
  let (first_runnable, first_task) =
    async_task::spawn(async {}, move |runnable| first_scheduler.schedule(runnable));
  first_task.detach();
  executor.schedule(first_runnable);
  let dispatch = current_thread_dispatch(&executor);
  assert_eq!(
    CURRENT_THREAD_ADMISSION_HOST_DISPATCHES.load(Ordering::SeqCst),
    1
  );

  let (claimed_tx, claimed_rx) = mpsc::channel();
  let (release_tx, release_rx) = mpsc::channel();
  let driver_executor = Arc::clone(&executor);
  let driver = std::thread::spawn(move || {
    CURRENT_THREAD_DISPATCH_CLAIM_TEST_HOOK.with(|slot| {
      *slot.borrow_mut() = Some(Box::new(move || {
        claimed_tx.send(()).unwrap();
        release_rx.recv().unwrap();
      }));
    });
    driver_executor.drive_host_turn_for_dispatch(dispatch);
  });
  claimed_rx.recv_timeout(Duration::from_secs(2)).unwrap();

  let second_ran = Arc::new(AtomicBool::new(false));
  let second_ran_task = Arc::clone(&second_ran);
  let scheduling_executor = Arc::clone(&executor);
  let (publication_blocked_tx, publication_blocked_rx) = mpsc::channel();
  let (scheduled_tx, scheduled_rx) = mpsc::channel();
  let scheduling = std::thread::spawn(move || {
    CURRENT_THREAD_DISPATCH_PUBLICATION_BLOCKED_TEST_HOOK.with(|slot| {
      *slot.borrow_mut() = Some(Box::new(move || {
        publication_blocked_tx.send(()).unwrap();
      }));
    });
    let scheduler = Arc::clone(&scheduling_executor);
    let (runnable, task) = async_task::spawn(
      async move {
        second_ran_task.store(true, Ordering::SeqCst);
      },
      move |runnable| scheduler.schedule(runnable),
    );
    task.detach();
    scheduling_executor.schedule(runnable);
    scheduled_tx.send(()).unwrap();
  });

  publication_blocked_rx
    .recv_timeout(Duration::from_secs(2))
    .unwrap();
  assert!(
    matches!(scheduled_rx.try_recv(), Err(mpsc::TryRecvError::Empty)),
    "dispatch publication must wait until host admission publishes its draining role"
  );
  assert_eq!(
    CURRENT_THREAD_ADMISSION_HOST_DISPATCHES.load(Ordering::SeqCst),
    1,
    "the admission gap must not publish a duplicate host dispatch"
  );

  release_tx.send(()).unwrap();
  scheduled_rx.recv_timeout(Duration::from_secs(2)).unwrap();
  scheduling.join().unwrap();
  driver.join().unwrap();
  if !second_ran.load(Ordering::SeqCst) {
    executor.drive_host_turn();
  }
  assert!(second_ran.load(Ordering::SeqCst));
  assert_eq!(metrics.queued_runnables.load(Ordering::Relaxed), 0);
}

#[test]
fn current_thread_host_turn_yields_after_runnable_budget() {
  struct SelfWakingFuture {
    remaining: usize,
  }

  impl Future for SelfWakingFuture {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
      if self.remaining == 0 {
        return Poll::Ready(());
      }
      self.remaining -= 1;
      cx.waker().wake_by_ref();
      Poll::Pending
    }
  }

  CURRENT_THREAD_BUDGET_HOST_DISPATCHES.store(0, Ordering::SeqCst);
  let metrics = Arc::new(RuntimeMetrics::default());
  let executor = Arc::new(CurrentThreadExecutor::with_task_dispatch(
    Arc::clone(&metrics),
    count_current_thread_budget_host_dispatch,
  ));
  let scheduler = Arc::clone(&executor);
  let (runnable, task) = async_task::spawn(
    SelfWakingFuture {
      remaining: CurrentThreadExecutor::HOST_TURN_RUNNABLE_BUDGET + 1,
    },
    move |runnable| scheduler.schedule(runnable),
  );

  executor.schedule(runnable);
  executor.drive_host_turn();

  assert_eq!(
    metrics.runnable_polls.load(Ordering::Relaxed),
    CurrentThreadExecutor::HOST_TURN_RUNNABLE_BUDGET as u64
  );
  assert_eq!(
    CURRENT_THREAD_BUDGET_HOST_DISPATCHES.load(Ordering::SeqCst),
    2,
    "remaining hot work must continue through a fresh host turn"
  );

  executor.drive_host_turn();
  futures::executor::block_on(task);
  assert_eq!(metrics.queued_runnables.load(Ordering::Relaxed), 0);
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn current_thread_host_turn_yields_after_inline_blocking_releases_queued_fifo() {
  const QUEUED_BLOCKING_JOBS: usize = CurrentThreadExecutor::HOST_TURN_RUNNABLE_BUDGET + 1;

  CURRENT_THREAD_BLOCKING_BUDGET_HOST_DISPATCHES.store(0, Ordering::SeqCst);
  let metrics = Arc::new(RuntimeMetrics::default());
  let executor = Arc::new(CurrentThreadExecutor::with_task_dispatch(
    Arc::clone(&metrics),
    count_current_thread_blocking_budget_host_dispatch,
  ));
  let work = GenerationWork::new();
  let observed = Arc::new(Mutex::new(Vec::new()));

  let task_executor = Arc::clone(&executor);
  let wake_executor = Arc::clone(&executor);
  let producer_executor = Arc::clone(&executor);
  let producer_work = Arc::clone(&work);
  let producer_observed = Arc::clone(&observed);
  let outer_registration = work
    .try_register_work()
    .expect("the outer blocking job must be accepted");
  let (runnable, task) = async_task::spawn(
    async move {
      let queued = task_executor
        .schedule_blocking(
          move || {
            std::thread::spawn(move || {
              (0..QUEUED_BLOCKING_JOBS)
                .map(|index| {
                  let registration = producer_work
                    .try_register_work()
                    .expect("queued blocking work must be accepted");
                  let observed = Arc::clone(&producer_observed);
                  producer_executor.schedule_blocking(
                    move || {
                      observed
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .push(index);
                    },
                    registration,
                  )
                })
                .collect::<Vec<_>>()
            })
            .join()
            .expect("the blocking producer must finish")
          },
          outer_registration,
        )
        .await
        .expect("the inline blocking job must finish");
      for handle in queued {
        handle.await.expect("queued blocking work must finish");
      }
    },
    move |runnable| wake_executor.schedule(runnable),
  );

  executor.schedule(runnable);
  executor.drive_host_turn();

  let first_turn = observed
    .lock()
    .unwrap_or_else(std::sync::PoisonError::into_inner)
    .clone();
  assert!(
    !first_turn.is_empty(),
    "the first host turn must service queued blocking work"
  );
  assert!(
    first_turn.len() < QUEUED_BLOCKING_JOBS,
    "inline lane release must not drain the entire blocking FIFO in one host turn"
  );
  assert_eq!(first_turn, (0..first_turn.len()).collect::<Vec<_>>());
  assert_eq!(
    CURRENT_THREAD_BLOCKING_BUDGET_HOST_DISPATCHES.load(Ordering::SeqCst),
    2,
    "remaining blocking work must continue through a fresh host turn"
  );

  let mut continuation_turns = 0;
  while observed
    .lock()
    .unwrap_or_else(std::sync::PoisonError::into_inner)
    .len()
    < QUEUED_BLOCKING_JOBS
  {
    continuation_turns += 1;
    assert!(
      continuation_turns <= QUEUED_BLOCKING_JOBS,
      "queued blocking work failed to make bounded host-turn progress"
    );
    executor.drive_host_turn();
  }
  executor.drive_host_turn();
  futures::executor::block_on(task);

  assert_eq!(
    *observed
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner),
    (0..QUEUED_BLOCKING_JOBS).collect::<Vec<_>>(),
    "blocking jobs must preserve FIFO order across host turns"
  );
  assert_eq!(metrics.queued_runnables.load(Ordering::Relaxed), 0);
}
