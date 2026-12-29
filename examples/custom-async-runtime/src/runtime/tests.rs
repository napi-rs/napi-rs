use std::{
  sync::{
    atomic::{AtomicBool, AtomicUsize, Ordering},
    mpsc, Arc, Mutex,
  },
  task::{Context, Poll, Waker},
  thread,
  time::Duration,
};

use super::{
  blocking_pool::{BLOCKING_QUEUE_CAPACITY, BLOCKING_WORKER_COUNT},
  task::Task,
  *,
};

fn schedule_test_future(
  runtime: &Arc<RuntimeState>,
  future: impl Future<Output = ()> + Send + 'static,
) -> Arc<Task> {
  let mut scheduler = lock(&runtime.scheduler);
  assert!(scheduler.accepting);
  let id = scheduler.reserve_task_id();
  let task = Arc::new(Task {
    id,
    generation: scheduler.generation,
    future: Mutex::new(Some(Box::pin(future))),
    runtime: Arc::downgrade(runtime),
    queued: AtomicBool::new(true),
    cancelled: AtomicBool::new(false),
  });
  scheduler.task_refs.push(Arc::downgrade(&task));
  scheduler.tasks.insert(id, Arc::clone(&task));
  scheduler.queue.push_back(Arc::clone(&task));
  task
}

#[test]
fn scheduler_start_is_idempotent() {
  let runtime = Arc::new(RuntimeState::default());
  runtime.start_scheduler().unwrap();
  let generation = lock(&runtime.scheduler).generation;

  runtime.start_scheduler().unwrap();

  assert_eq!(lock(&runtime.scheduler).generation, generation);
  runtime.shutdown_scheduler();
}

struct CapturedWakeFuture {
  polls: Arc<AtomicUsize>,
  dropped: Arc<AtomicBool>,
  waker: Arc<Mutex<Option<Waker>>>,
}

impl Future for CapturedWakeFuture {
  type Output = ();

  fn poll(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Self::Output> {
    self.polls.fetch_add(1, Ordering::SeqCst);
    *lock(&self.waker) = Some(context.waker().clone());
    Poll::Pending
  }
}

impl Drop for CapturedWakeFuture {
  fn drop(&mut self) {
    lock(&self.waker).take();
    self.dropped.store(true, Ordering::SeqCst);
  }
}

#[test]
fn shutdown_cancels_retained_tasks_and_clears_external_wakers() {
  let runtime = Arc::new(RuntimeState::default());
  runtime.start_scheduler().unwrap();
  let polls = Arc::new(AtomicUsize::new(0));
  let dropped = Arc::new(AtomicBool::new(false));
  let waker = Arc::new(Mutex::new(None));
  let task = schedule_test_future(
    &runtime,
    CapturedWakeFuture {
      polls: Arc::clone(&polls),
      dropped: Arc::clone(&dropped),
      waker: Arc::clone(&waker),
    },
  );

  runtime.drain();
  assert_eq!(polls.load(Ordering::SeqCst), 1);
  assert!(lock(&task.future).is_some());
  assert_eq!(lock(&runtime.scheduler).tasks.len(), 1);

  drop(task);
  runtime.shutdown_scheduler();
  assert!(dropped.load(Ordering::SeqCst));
  assert!(lock(&waker).is_none());
  {
    let scheduler = lock(&runtime.scheduler);
    assert!(scheduler.tasks.is_empty());
    assert!(scheduler.queue.is_empty());
  }
}

#[test]
fn stale_wake_before_shutdown_cannot_requeue_a_cancelled_task() {
  let runtime = Arc::new(RuntimeState::default());
  runtime.start_scheduler().unwrap();
  let polls = Arc::new(AtomicUsize::new(0));
  let dropped = Arc::new(AtomicBool::new(false));
  let waker = Arc::new(Mutex::new(None));
  let task = schedule_test_future(
    &runtime,
    CapturedWakeFuture {
      polls: Arc::clone(&polls),
      dropped: Arc::clone(&dropped),
      waker: Arc::clone(&waker),
    },
  );

  runtime.drain();
  assert_eq!(polls.load(Ordering::SeqCst), 1);
  let stale_waker = lock(&waker)
    .as_ref()
    .expect("future must capture its task waker")
    .clone();

  task.cancel();
  assert!(dropped.load(Ordering::SeqCst));
  assert!(lock(&waker).is_none());
  stale_waker.wake_by_ref();
  assert_eq!(polls.load(Ordering::SeqCst), 1);
  assert!(lock(&runtime.scheduler).queue.is_empty());
  drop(stale_waker);
  drop(task);

  runtime.shutdown_scheduler();
}

/// Phase 1 of the two-phase teardown has to close admission on its own.
///
/// `quiesce_scheduler` clears `SchedulerState::accepting` too, but it runs in
/// `finish_shutdown`, and the host turns its event loop between the phases: for that whole
/// window `AsyncRuntime::begin_shutdown` requires the backend to keep rejecting submissions,
/// and `register_task` — the admission gate every ordinary `spawn` goes through — reads that
/// flag, not the `RuntimeState::accepting` atomic.
#[test]
fn closing_admission_stops_the_scheduler_before_it_quiesces() {
  let runtime = Arc::new(RuntimeState::default());
  runtime.start_scheduler().unwrap();
  let polls = Arc::new(AtomicUsize::new(0));
  let dropped = Arc::new(AtomicBool::new(false));
  let waker = Arc::new(Mutex::new(None));
  let task = schedule_test_future(
    &runtime,
    CapturedWakeFuture {
      polls: Arc::clone(&polls),
      dropped: Arc::clone(&dropped),
      waker: Arc::clone(&waker),
    },
  );

  runtime.close_admission();

  assert!(
    !lock(&runtime.scheduler).accepting,
    "a closed admission must be visible to `register_task`, which gates on this flag"
  );
  runtime.drain();
  assert_eq!(
    polls.load(Ordering::SeqCst),
    0,
    "a scheduler whose admission is closed must not drain"
  );

  drop(task);
  runtime.shutdown_scheduler();
  assert!(dropped.load(Ordering::SeqCst));
}

struct BlockingPollFuture {
  started: Option<mpsc::SyncSender<()>>,
  release: mpsc::Receiver<()>,
  dropped: Arc<AtomicBool>,
}

impl Future for BlockingPollFuture {
  type Output = ();

  fn poll(mut self: Pin<&mut Self>, _context: &mut Context<'_>) -> Poll<Self::Output> {
    self
      .started
      .take()
      .expect("blocking future is polled only once")
      .send(())
      .unwrap();
    self.release.recv().unwrap();
    Poll::Pending
  }
}

impl Drop for BlockingPollFuture {
  fn drop(&mut self) {
    self.dropped.store(true, Ordering::SeqCst);
  }
}

#[test]
fn shutdown_waits_for_active_poll_and_drain_to_exit() {
  let runtime = Arc::new(RuntimeState::default());
  runtime.start_scheduler().unwrap();
  let (started_tx, started_rx) = mpsc::sync_channel(0);
  let (release_tx, release_rx) = mpsc::sync_channel(0);
  let dropped = Arc::new(AtomicBool::new(false));
  schedule_test_future(
    &runtime,
    BlockingPollFuture {
      started: Some(started_tx),
      release: release_rx,
      dropped: Arc::clone(&dropped),
    },
  );

  let drain_runtime = Arc::clone(&runtime);
  let drain = std::thread::spawn(move || drain_runtime.drain());
  started_rx.recv_timeout(Duration::from_secs(5)).unwrap();

  let shutdown_runtime = Arc::clone(&runtime);
  let (shutdown_tx, shutdown_rx) = mpsc::channel();
  let shutdown = std::thread::spawn(move || {
    shutdown_runtime.shutdown_scheduler();
    shutdown_tx.send(()).unwrap();
  });
  assert!(
    shutdown_rx.recv_timeout(Duration::from_millis(50)).is_err(),
    "shutdown returned while a task poll was still active"
  );

  release_tx.send(()).unwrap();
  shutdown_rx
    .recv_timeout(Duration::from_secs(5))
    .expect("shutdown did not finish after the active poll exited");
  drain.join().unwrap();
  shutdown.join().unwrap();
  assert!(dropped.load(Ordering::SeqCst));
}

struct NotifyOnDropFuture(Option<mpsc::Sender<()>>);

impl Future for NotifyOnDropFuture {
  type Output = ();

  fn poll(self: Pin<&mut Self>, _context: &mut Context<'_>) -> Poll<Self::Output> {
    Poll::Pending
  }
}

impl Drop for NotifyOnDropFuture {
  fn drop(&mut self) {
    if let Some(dropped) = self.0.take() {
      let _ = dropped.send(());
    }
  }
}

#[test]
fn shutdown_cancels_scheduler_before_joining_blocking_workers() {
  let runtime = Arc::new(RuntimeState::default());
  runtime.start_scheduler().unwrap();
  runtime.start_blocking_pool().unwrap();

  let (future_dropped_tx, future_dropped_rx) = mpsc::channel();
  drop(schedule_test_future(
    &runtime,
    NotifyOnDropFuture(Some(future_dropped_tx)),
  ));

  let (blocking_started_tx, blocking_started_rx) = mpsc::channel();
  let (observed_cancellation_tx, observed_cancellation_rx) = mpsc::channel();
  assert!(runtime
    .submit_blocking_work(Box::new(move || {
      blocking_started_tx.send(()).unwrap();
      observed_cancellation_tx
        .send(
          future_dropped_rx
            .recv_timeout(Duration::from_secs(1))
            .is_ok(),
        )
        .unwrap();
    }))
    .is_ok());
  blocking_started_rx
    .recv_timeout(Duration::from_secs(5))
    .expect("blocking worker did not start");

  TestRuntime {
    state: Arc::clone(&runtime),
  }
  .shutdown()
  .unwrap();

  assert!(
    observed_cancellation_rx
      .recv_timeout(Duration::from_secs(5))
      .expect("blocking worker did not report scheduler cancellation"),
    "blocking workers must observe scheduler cancellation before shutdown joins them"
  );
}

#[test]
fn blocking_pool_is_bounded_and_restartable() {
  let runtime = Arc::new(RuntimeState::default());
  runtime.start_blocking_pool().unwrap();
  let release = Arc::new((Mutex::new(false), Condvar::new()));
  let (started_tx, started_rx) = mpsc::channel();

  for _ in 0..BLOCKING_WORKER_COUNT {
    let started_tx = started_tx.clone();
    let release = Arc::clone(&release);
    assert!(runtime
      .submit_blocking_work(Box::new(move || {
        started_tx.send(()).unwrap();
        let (released, ready) = &*release;
        let mut released = lock(released);
        while !*released {
          released = ready
            .wait(released)
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
      }))
      .is_ok());
  }
  drop(started_tx);
  for _ in 0..BLOCKING_WORKER_COUNT {
    started_rx.recv_timeout(Duration::from_secs(5)).unwrap();
  }

  let queued_runs = Arc::new(AtomicUsize::new(0));
  for _ in 0..BLOCKING_QUEUE_CAPACITY {
    let queued_runs = Arc::clone(&queued_runs);
    assert!(runtime
      .submit_blocking_work(Box::new(move || {
        queued_runs.fetch_add(1, Ordering::SeqCst);
      }))
      .is_ok());
  }
  let rejected = runtime
    .submit_blocking_work(Box::new(|| {}))
    .expect_err("the bounded blocking queue must reject excess work");
  drop(rejected);

  let shutdown_runtime = Arc::clone(&runtime);
  let (shutdown_tx, shutdown_rx) = mpsc::channel();
  let shutdown = thread::spawn(move || {
    shutdown_runtime.shutdown_blocking_pool().unwrap();
    shutdown_tx.send(()).unwrap();
  });
  assert!(
    shutdown_rx.recv_timeout(Duration::from_millis(50)).is_err(),
    "blocking pool shutdown returned while workers were still active"
  );

  let (released, ready) = &*release;
  *lock(released) = true;
  ready.notify_all();
  shutdown_rx
    .recv_timeout(Duration::from_secs(5))
    .expect("blocking pool shutdown did not join released workers");
  shutdown.join().unwrap();
  assert_eq!(queued_runs.load(Ordering::SeqCst), 0);

  runtime.start_blocking_pool().unwrap();
  let (ran_tx, ran_rx) = mpsc::channel();
  assert!(runtime
    .submit_blocking_work(Box::new(move || ran_tx.send(()).unwrap()))
    .is_ok());
  ran_rx
    .recv_timeout(Duration::from_secs(5))
    .expect("restarted blocking worker did not run accepted work");
  runtime.shutdown_blocking_pool().unwrap();
}
