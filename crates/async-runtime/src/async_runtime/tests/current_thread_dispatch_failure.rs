use super::*;

thread_local! {
  static CURRENT_THREAD_ONE_SHOT_HOST_DISPATCHES: std::cell::Cell<usize> =
    const { std::cell::Cell::new(0) };
}

static CURRENT_THREAD_INTERLEAVED_RECOVERY_HOST_DISPATCHES: AtomicUsize = AtomicUsize::new(0);

fn accept_only_first_current_thread_host_dispatch(
  _dispatch: u64,
) -> CurrentThreadHostDispatchResult {
  if CURRENT_THREAD_ONE_SHOT_HOST_DISPATCHES.with(|dispatches| {
    let previous = dispatches.get();
    dispatches.set(previous + 1);
    previous == 0
  }) {
    CurrentThreadHostDispatchResult::Accepted
  } else {
    CurrentThreadHostDispatchResult::Unavailable
  }
}

fn reset_current_thread_one_shot_host_dispatches() {
  CURRENT_THREAD_ONE_SHOT_HOST_DISPATCHES.with(|dispatches| dispatches.set(0));
}

fn current_thread_one_shot_host_dispatches() -> usize {
  CURRENT_THREAD_ONE_SHOT_HOST_DISPATCHES.with(std::cell::Cell::get)
}

fn count_current_thread_interleaved_recovery_host_dispatch(
  _dispatch: u64,
) -> CurrentThreadHostDispatchResult {
  CURRENT_THREAD_INTERLEAVED_RECOVERY_HOST_DISPATCHES.fetch_add(1, Ordering::SeqCst);
  CurrentThreadHostDispatchResult::Accepted
}

#[test]
fn current_thread_cancelled_host_dispatch_recovers_without_a_later_wake() {
  reset_current_thread_recovery_host_dispatches();
  let metrics = Arc::new(RuntimeMetrics::default());
  let executor = Arc::new(CurrentThreadExecutor::with_task_dispatch(
    Arc::clone(&metrics),
    count_current_thread_recovery_host_dispatch,
  ));

  let scheduler = Arc::clone(&executor);
  let (runnable, task) = async_task::spawn(async { 1usize }, move |runnable| {
    scheduler.schedule(runnable)
  });
  executor.schedule(runnable);
  assert_eq!(current_thread_recovery_host_dispatches(), 1);
  let failed_dispatch = current_thread_dispatch(&executor);

  // Model the host scheduler throwing after Rust accepted the callback but
  // before JavaScript could queue a fresh turn.
  executor.cancel_host_dispatch_for_test(failed_dispatch);
  assert_eq!(
    current_thread_recovery_host_dispatches(),
    2,
    "cancellation must request one replacement without another submission"
  );
  let replacement_dispatch = current_thread_dispatch(&executor);
  assert_ne!(replacement_dispatch, failed_dispatch);
  assert_eq!(
    executor.recovery_dispatch.load(Ordering::Acquire),
    replacement_dispatch
  );

  executor.drive_host_turn_for_dispatch(replacement_dispatch);
  assert_eq!(futures::executor::block_on(task), 1);
  assert_eq!(metrics.queued_runnables.load(Ordering::Relaxed), 0);
  assert_eq!(executor.recovery_dispatch.load(Ordering::Acquire), 0);
}

#[test]
fn current_thread_second_host_dispatch_failure_cancels_work_and_reopens() {
  reset_current_thread_recovery_host_dispatches();
  let metrics = Arc::new(RuntimeMetrics::default());
  let executor = Arc::new(CurrentThreadExecutor::with_task_dispatch(
    Arc::clone(&metrics),
    count_current_thread_recovery_host_dispatch,
  ));
  let backend =
    RuntimeBackend::from_executor(RuntimeExecutor::CurrentThread(Arc::clone(&executor)));

  let registration = backend
    .work
    .try_register_async()
    .expect("the backend must accept work");
  let task = spawn_registered(
    &backend,
    Arc::clone(&metrics),
    std::future::pending::<()>(),
    registration,
  );
  let failed_dispatch = current_thread_dispatch(&executor);
  executor.cancel_host_dispatch_for_test(failed_dispatch);
  let replacement_dispatch = current_thread_dispatch(&executor);

  executor.cancel_host_dispatch_for_test(replacement_dispatch);

  assert_eq!(
    current_thread_recovery_host_dispatches(),
    2,
    "a second scheduler failure must not create an unbounded retry loop"
  );
  assert_eq!(executor.dispatch_pending.load(Ordering::Acquire), 0);
  assert_eq!(executor.recovery_dispatch.load(Ordering::Acquire), 0);
  assert_eq!(metrics.queued_runnables.load(Ordering::Relaxed), 0);
  assert_eq!(
    futures::executor::block_on(task).unwrap_err().to_string(),
    "async runtime stopped before the task completed",
    "terminal host failure must settle the original operation as cancelled"
  );
  assert_eq!(backend.work.state.lock().unwrap().active, 0);

  let later_registration = backend
    .work
    .try_register_async()
    .expect("terminal cancellation must reopen acceptance");
  let later_task = spawn_registered(
    &backend,
    Arc::clone(&metrics),
    async { 2usize },
    later_registration,
  );
  assert_eq!(
    current_thread_recovery_host_dispatches(),
    3,
    "terminal cancellation must not permanently close the executor"
  );
  executor.drive_host_turn();
  assert_eq!(futures::executor::block_on(later_task).unwrap(), 2);
}

/// Regression test for the hazard shape rolldown hit when a `worker_threads`
/// Worker running watch mode is torn down on the CurrentThread flavor: the
/// cleanup-hook dispatch failure cancels the queued coordinator runnable,
/// whose JoinHandle is wrapped in `futures::Shared`. `Shared`'s notifier
/// wakes its awaiters while holding its `wakers` mutex; the parked awaiter's
/// schedule is rejected by the cancellation sweep, and dropping that
/// runnable inline destroys the awaiter's `Shared` clone, whose destructor
/// re-locks `wakers` on the same thread.
#[cfg(napi_runtime_os_threads)]
#[test]
fn current_thread_failed_dispatch_cancellation_does_not_drop_rejected_runnable_inline() {
  use std::{sync::mpsc, time::Duration};

  let (done_tx, done_rx) = mpsc::channel();
  std::thread::spawn(move || {
    let metrics = Arc::new(RuntimeMetrics::default());
    let executor = Arc::new(CurrentThreadExecutor::with_task_dispatch(
      Arc::clone(&metrics),
      accept_current_thread_host_dispatch,
    ));

    // Task A: its JoinHandle is shared, exactly like a watcher close handle.
    let scheduler_a = Arc::clone(&executor);
    let (runnable_a, task_a) = async_task::spawn(std::future::pending::<()>(), move |runnable| {
      scheduler_a.schedule(runnable)
    });
    let shared = async move { task_a.fallible().await }.boxed().shared();
    let shared_for_b = shared.clone();

    // Task B: awaits a clone of that Shared and parks after one poll.
    let scheduler_b = Arc::clone(&executor);
    let (runnable_b, task_b) = async_task::spawn(
      async move {
        shared_for_b.await;
      },
      move |runnable| scheduler_b.schedule(runnable),
    );
    executor.schedule(runnable_b);
    executor.drive_host_turn();
    assert_eq!(
      metrics.queued_runnables.load(Ordering::Relaxed),
      0,
      "B must be parked and unscheduled after its first poll"
    );

    // A's runnable is queued (woken, not yet polled) when the host dispatch
    // fails twice, so the terminal cancellation sweep drops it.
    executor.schedule(runnable_a);
    let failed_dispatch = current_thread_dispatch(&executor);
    executor.cancel_host_dispatch_for_test(failed_dispatch);
    let replacement_dispatch = current_thread_dispatch(&executor);
    executor.cancel_host_dispatch_for_test(replacement_dispatch);

    assert!(
      !executor.cancelling_failed_dispatch.load(Ordering::Acquire),
      "the cancellation sweep must reopen the executor"
    );
    assert_eq!(metrics.queued_runnables.load(Ordering::Relaxed), 0);
    assert!(
      futures::executor::block_on(task_b.fallible()).is_none(),
      "B's rejected wake must still cancel B"
    );
    drop(shared);
    done_tx.send(()).unwrap();
  });
  done_rx
    .recv_timeout(Duration::from_secs(5))
    .expect("teardown deadlocked: inline runnable drop re-entered a waker lock");
}

/// Regression test for the closed-queue sibling of the hazard above. A wake
/// can be in flight on any thread when shutdown starts: `async-task` marks
/// the task `SCHEDULED` before it invokes the schedule closure, so the abort
/// that `close_and_abort` issues for that task coalesces with the in-flight
/// wake and returns, `begin_shutdown` closes the queue without waiting for
/// the closure to land, and the resumed closure is rejected by the closed
/// queue. That rejection must not drop the runnable inline either: the
/// waker here is still inside `futures::Shared`'s notifier, holding its
/// `wakers` mutex, and the rejected future owns a clone of the same `Shared`.
#[cfg(napi_runtime_os_threads)]
#[test]
fn current_thread_shutdown_does_not_drop_in_flight_rejected_runnable_inline() {
  use std::{
    sync::{Barrier, mpsc},
    time::Duration,
  };

  let (done_tx, done_rx) = mpsc::channel();
  std::thread::spawn(move || {
    let metrics = Arc::new(RuntimeMetrics::default());
    let executor = Arc::new(CurrentThreadExecutor::with_task_dispatch(
      Arc::clone(&metrics),
      accept_current_thread_host_dispatch,
    ));
    let backend =
      RuntimeBackend::from_executor(RuntimeExecutor::CurrentThread(Arc::clone(&executor)));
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
    executor.schedule(runnable_b);
    executor.drive_host_turn();
    assert_eq!(
      metrics.queued_runnables.load(Ordering::Relaxed),
      0,
      "B must be parked and unscheduled after its first poll"
    );

    // Cancel A on another thread: closing A notifies its awaiter, and the
    // Shared notifier wakes B while holding `wakers`. B's schedule closure
    // then parks at the barrier with that lock still held.
    let waker_thread = std::thread::spawn(move || drop(runnable_a));
    wake_in_flight.wait();

    // Shutdown: `close_and_abort` aborts B, which is already SCHEDULED, so
    // the abort wake is a no-op; the queue then closes.
    backend.begin_shutdown();
    wake_release.wait();
    backend.wait_until_idle();

    waker_thread
      .join()
      .expect("the waker thread must not panic");
    assert_eq!(metrics.queued_runnables.load(Ordering::Relaxed), 0);
    assert!(
      futures::executor::block_on(task_b.fallible()).is_none(),
      "B's rejected wake must still cancel B"
    );
    assert_eq!(backend.work.state.lock().unwrap().active, 0);
    drop(shared);
    done_tx.send(()).unwrap();
  });
  done_rx
    .recv_timeout(Duration::from_secs(5))
    .expect("shutdown deadlocked: inline runnable drop re-entered a waker lock");
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn current_thread_recovery_reservation_blocks_new_host_publication() {
  use std::sync::mpsc;

  CURRENT_THREAD_INTERLEAVED_RECOVERY_HOST_DISPATCHES.store(0, Ordering::SeqCst);
  let metrics = Arc::new(RuntimeMetrics::default());
  let executor = Arc::new(CurrentThreadExecutor::with_task_dispatch(
    Arc::clone(&metrics),
    count_current_thread_interleaved_recovery_host_dispatch,
  ));
  let backend =
    RuntimeBackend::from_executor(RuntimeExecutor::CurrentThread(Arc::clone(&executor)));

  let registration = backend
    .work
    .try_register_async()
    .expect("the backend must accept work");
  let task = spawn_registered(
    &backend,
    Arc::clone(&metrics),
    std::future::pending::<()>(),
    registration,
  );
  let failed_dispatch = current_thread_dispatch(&executor);
  assert_eq!(
    CURRENT_THREAD_INTERLEAVED_RECOVERY_HOST_DISPATCHES.load(Ordering::SeqCst),
    1
  );

  let (recovery_cleared_tx, recovery_cleared_rx) = mpsc::channel();
  let (release_recovery_tx, release_recovery_rx) = mpsc::channel();
  let cancelling_executor = Arc::clone(&executor);
  let cancellation = std::thread::spawn(move || {
    CURRENT_THREAD_DISPATCH_RECOVERY_TEST_HOOK.with(|slot| {
      *slot.borrow_mut() = Some(Box::new(move || {
        recovery_cleared_tx.send(()).unwrap();
        release_recovery_rx.recv().unwrap();
      }));
    });
    cancelling_executor.cancel_host_dispatch_for_test(failed_dispatch);
  });
  recovery_cleared_rx
    .recv_timeout(Duration::from_secs(2))
    .expect("failed dispatch cancellation must pause after consuming the old capability");

  let (publication_blocked_tx, publication_blocked_rx) = mpsc::channel();
  let (publication_done_tx, publication_done_rx) = mpsc::channel();
  let publishing_executor = Arc::clone(&executor);
  let publication = std::thread::spawn(move || {
    CURRENT_THREAD_DISPATCH_PUBLICATION_BLOCKED_TEST_HOOK.with(|slot| {
      *slot.borrow_mut() = Some(Box::new(move || {
        publication_blocked_tx.send(()).unwrap();
      }));
    });
    publishing_executor.request_drain_if_queued();
    publication_done_tx.send(()).unwrap();
  });

  if let Err(error) = publication_blocked_rx.recv_timeout(Duration::from_secs(2)) {
    release_recovery_tx.send(()).unwrap();
    cancellation.join().unwrap();
    publication.join().unwrap();
    panic!("a newly registered host must wait for recovery reservation: {error}");
  }
  assert!(
    matches!(
      publication_done_rx.try_recv(),
      Err(mpsc::TryRecvError::Empty)
    ),
    "the new host must not publish in the consumed-to-recovery gap"
  );
  release_recovery_tx.send(()).unwrap();

  cancellation.join().unwrap();
  publication_done_rx
    .recv_timeout(Duration::from_secs(2))
    .unwrap();
  publication.join().unwrap();

  let replacement_dispatch = current_thread_dispatch(&executor);
  assert_ne!(replacement_dispatch, failed_dispatch);
  assert_eq!(
    executor.recovery_dispatch.load(Ordering::Acquire),
    replacement_dispatch
  );
  assert_eq!(
    CURRENT_THREAD_INTERLEAVED_RECOVERY_HOST_DISPATCHES.load(Ordering::SeqCst),
    3,
    "the original publication and two host attempts for its one replacement must run"
  );

  executor.cancel_host_dispatch_for_test(replacement_dispatch);

  assert_eq!(
    CURRENT_THREAD_INTERLEAVED_RECOVERY_HOST_DISPATCHES.load(Ordering::SeqCst),
    3,
    "failure of the tagged replacement must cancel work without a second replacement"
  );
  assert_eq!(executor.dispatch_pending.load(Ordering::Acquire), 0);
  assert_eq!(executor.recovery_dispatch.load(Ordering::Acquire), 0);
  assert_eq!(metrics.queued_runnables.load(Ordering::Relaxed), 0);
  assert_eq!(
    futures::executor::block_on(task).unwrap_err().to_string(),
    "async runtime stopped before the task completed"
  );

  let later_registration = backend
    .work
    .try_register_async()
    .expect("terminal cancellation must reopen acceptance");
  let later_task = spawn_registered(
    &backend,
    Arc::clone(&metrics),
    async { 2usize },
    later_registration,
  );
  assert_eq!(
    CURRENT_THREAD_INTERLEAVED_RECOVERY_HOST_DISPATCHES.load(Ordering::SeqCst),
    4
  );
  executor.drive_host_turn();
  assert_eq!(futures::executor::block_on(later_task).unwrap(), 2);
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn current_thread_terminal_dispatch_failure_keeps_blocking_capture_registered_until_drop() {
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

  reset_current_thread_recovery_host_dispatches();
  let metrics = Arc::new(RuntimeMetrics::default());
  let executor = Arc::new(CurrentThreadExecutor::with_task_dispatch(
    Arc::clone(&metrics),
    count_current_thread_recovery_host_dispatch,
  ));
  let backend =
    RuntimeBackend::from_executor(RuntimeExecutor::CurrentThread(Arc::clone(&executor)));

  let holder_registration = backend
    .work
    .try_register_work()
    .expect("the backend must accept the blocking holder");
  let (holder_started_tx, holder_started_rx) = mpsc::channel();
  let (release_holder_tx, release_holder_rx) = mpsc::channel();
  let holder_executor = Arc::clone(&executor);
  let holder = std::thread::spawn(move || {
    let handle = holder_executor.schedule_blocking(
      move || {
        holder_started_tx.send(()).unwrap();
        release_holder_rx.recv().unwrap();
      },
      holder_registration,
    );
    futures::executor::block_on(handle).unwrap();
  });
  holder_started_rx
    .recv_timeout(Duration::from_secs(2))
    .expect("the first blocking call must hold the CurrentThread lane");

  let cancelled_registration = backend
    .work
    .try_register_work()
    .expect("the backend must accept queued blocking work");
  let (drop_entered_tx, drop_entered_rx) = mpsc::channel();
  let (release_drop_tx, release_drop_rx) = mpsc::channel();
  let blocking_drop = BlockingDrop {
    entered: drop_entered_tx,
    release: release_drop_rx,
  };
  let cancelled = executor.schedule_blocking(
    move || {
      let _blocking_drop = blocking_drop;
    },
    cancelled_registration,
  );

  let async_registration = backend
    .work
    .try_register_async()
    .expect("the backend must accept queued async work");
  let pending = spawn_registered(
    &backend,
    Arc::clone(&metrics),
    std::future::pending::<()>(),
    async_registration,
  );
  let failed_dispatch = current_thread_dispatch(&executor);
  executor.cancel_host_dispatch_for_test(failed_dispatch);
  let replacement_dispatch = current_thread_dispatch(&executor);

  let (cancel_done_tx, cancel_done_rx) = mpsc::channel();
  let cancelling_executor = Arc::clone(&executor);
  let cancellation = std::thread::spawn(move || {
    cancelling_executor.cancel_host_dispatch_for_test(replacement_dispatch);
    cancel_done_tx.send(()).unwrap();
  });
  drop_entered_rx
    .recv_timeout(Duration::from_secs(2))
    .expect("terminal dispatch cancellation must destroy the queued blocking capture");
  let active_during_drop = backend.work.state.lock().unwrap().active;
  let cancellation_blocked = cancel_done_rx.try_recv().is_err();

  release_drop_tx.send(()).unwrap();
  cancel_done_rx.recv_timeout(Duration::from_secs(2)).unwrap();
  cancellation.join().unwrap();

  assert_eq!(
    active_during_drop, 2,
    "the blocking capture's work registration must remain active until its destructor returns"
  );
  assert!(
    cancellation_blocked,
    "terminal cancellation must wait for capture destruction"
  );
  assert!(futures::executor::block_on(cancelled).is_err());
  assert!(futures::executor::block_on(pending).is_err());
  assert_eq!(backend.work.state.lock().unwrap().active, 1);

  release_holder_tx.send(()).unwrap();
  holder.join().unwrap();
  assert_eq!(backend.work.state.lock().unwrap().active, 0);
}

#[test]
fn current_thread_unavailable_recovery_dispatch_cancels_original_work() {
  reset_current_thread_one_shot_host_dispatches();
  let metrics = Arc::new(RuntimeMetrics::default());
  let executor = Arc::new(CurrentThreadExecutor::with_task_dispatch(
    Arc::clone(&metrics),
    accept_only_first_current_thread_host_dispatch,
  ));

  let scheduler = Arc::clone(&executor);
  let (runnable, task) = async_task::spawn(std::future::pending::<()>(), move |runnable| {
    scheduler.schedule(runnable)
  });
  executor.schedule(runnable);
  let failed_dispatch = current_thread_dispatch(&executor);

  executor.cancel_host_dispatch_for_test(failed_dispatch);

  assert_eq!(
    current_thread_one_shot_host_dispatches(),
    2,
    "the original and its one bounded replacement must be attempted"
  );
  assert_eq!(executor.dispatch_pending.load(Ordering::Acquire), 0);
  assert_eq!(executor.recovery_dispatch.load(Ordering::Acquire), 0);
  assert_eq!(metrics.queued_runnables.load(Ordering::Relaxed), 0);
  assert!(
    futures::executor::block_on(task.fallible()).is_none(),
    "an unavailable replacement host must settle the original task as cancelled"
  );
}
