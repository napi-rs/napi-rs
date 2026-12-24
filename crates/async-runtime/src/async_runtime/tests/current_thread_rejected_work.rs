use super::*;

static CURRENT_THREAD_WAKER_STACK_FAILURE_TASK_DRIVERS: LazyLock<CurrentThreadTaskDriverRegistry> =
  LazyLock::new(CurrentThreadTaskDriverRegistry::default);
static CURRENT_THREAD_HEALTHY_AFTER_WAKER_STACK_FAILURE_TASK_DRIVERS: LazyLock<
  CurrentThreadTaskDriverRegistry,
> = LazyLock::new(CurrentThreadTaskDriverRegistry::default);
static CURRENT_THREAD_SUBMISSION_FAILURE_TASK_DRIVERS: LazyLock<CurrentThreadTaskDriverRegistry> =
  LazyLock::new(CurrentThreadTaskDriverRegistry::default);
static CURRENT_THREAD_RETIREMENT_TURN_TASK_DRIVERS: LazyLock<CurrentThreadTaskDriverRegistry> =
  LazyLock::new(CurrentThreadTaskDriverRegistry::default);
static CURRENT_THREAD_NESTED_RETIREMENT_TASK_DRIVERS: LazyLock<CurrentThreadTaskDriverRegistry> =
  LazyLock::new(CurrentThreadTaskDriverRegistry::default);
static CURRENT_THREAD_SUSTAINED_PRODUCER_TASK_DRIVERS: LazyLock<CurrentThreadTaskDriverRegistry> =
  LazyLock::new(CurrentThreadTaskDriverRegistry::default);
static CURRENT_THREAD_RETIREMENT_RETRY_TASK_DRIVERS: LazyLock<CurrentThreadTaskDriverRegistry> =
  LazyLock::new(CurrentThreadTaskDriverRegistry::default);
static CURRENT_THREAD_FINAL_RETIREMENT_OFFER_TASK_DRIVERS: LazyLock<
  CurrentThreadTaskDriverRegistry,
> = LazyLock::new(CurrentThreadTaskDriverRegistry::default);
static CURRENT_THREAD_INLINE_FINAL_OFFER_TASK_DRIVERS: LazyLock<CurrentThreadTaskDriverRegistry> =
  LazyLock::new(CurrentThreadTaskDriverRegistry::default);

fn dispatch_waker_stack_failure_current_thread_tasks(
  dispatch: u64,
) -> CurrentThreadHostDispatchResult {
  CURRENT_THREAD_WAKER_STACK_FAILURE_TASK_DRIVERS.dispatch(dispatch)
}

fn dispatch_healthy_after_waker_stack_failure_current_thread_tasks(
  dispatch: u64,
) -> CurrentThreadHostDispatchResult {
  CURRENT_THREAD_HEALTHY_AFTER_WAKER_STACK_FAILURE_TASK_DRIVERS.dispatch(dispatch)
}

fn dispatch_submission_failure_current_thread_tasks(
  dispatch: u64,
) -> CurrentThreadHostDispatchResult {
  CURRENT_THREAD_SUBMISSION_FAILURE_TASK_DRIVERS.dispatch(dispatch)
}

fn dispatch_retirement_turn_current_thread_tasks(dispatch: u64) -> CurrentThreadHostDispatchResult {
  CURRENT_THREAD_RETIREMENT_TURN_TASK_DRIVERS.dispatch(dispatch)
}

fn dispatch_nested_retirement_current_thread_tasks(
  dispatch: u64,
) -> CurrentThreadHostDispatchResult {
  CURRENT_THREAD_NESTED_RETIREMENT_TASK_DRIVERS.dispatch(dispatch)
}

fn dispatch_sustained_producer_current_thread_tasks(
  dispatch: u64,
) -> CurrentThreadHostDispatchResult {
  CURRENT_THREAD_SUSTAINED_PRODUCER_TASK_DRIVERS.dispatch(dispatch)
}

fn dispatch_retirement_retry_current_thread_tasks(
  dispatch: u64,
) -> CurrentThreadHostDispatchResult {
  CURRENT_THREAD_RETIREMENT_RETRY_TASK_DRIVERS.dispatch(dispatch)
}

fn dispatch_final_retirement_offer_current_thread_tasks(
  dispatch: u64,
) -> CurrentThreadHostDispatchResult {
  CURRENT_THREAD_FINAL_RETIREMENT_OFFER_TASK_DRIVERS.dispatch(dispatch)
}

fn dispatch_inline_final_offer_current_thread_tasks(
  dispatch: u64,
) -> CurrentThreadHostDispatchResult {
  CURRENT_THREAD_INLINE_FINAL_OFFER_TASK_DRIVERS.dispatch(dispatch)
}

/// Accepts every delivery; once `fail` is set it also fails the accepted
/// delivery before `dispatch` returns, from a helper thread it joins, the
/// way a host whose env is tearing down reports a threadsafe-function call
/// that cannot land.
struct SynchronouslyFailingCurrentThreadTaskDriver {
  registry: &'static CurrentThreadTaskDriverRegistry,
  fail: AtomicBool,
  deliveries: Mutex<Vec<CurrentThreadTaskDelivery>>,
}

impl SynchronouslyFailingCurrentThreadTaskDriver {
  fn new(registry: &'static CurrentThreadTaskDriverRegistry) -> Self {
    Self {
      registry,
      fail: AtomicBool::new(false),
      deliveries: Mutex::default(),
    }
  }

  fn deliveries(&self) -> Vec<CurrentThreadTaskDelivery> {
    self.deliveries.lock().unwrap().clone()
  }
}

impl CurrentThreadTaskDriver for SynchronouslyFailingCurrentThreadTaskDriver {
  fn dispatch(&self, delivery: CurrentThreadTaskDelivery) -> bool {
    self.deliveries.lock().unwrap().push(delivery);
    if self.fail.load(Ordering::SeqCst) {
      let registry = self.registry;
      let completion = std::thread::spawn(move || registry.finish_delivery(delivery, true))
        .join()
        .expect("the failing helper must not panic");
      assert!(
        completion.failed_dispatches.is_empty(),
        "the failed delivery must remain provisional until its publication retires"
      );
    }
    true
  }
}

/// Accepts every delivery, and fails the first `fail_budget` of them before
/// `dispatch` returns -- from a helper thread it joins, exactly like
/// `SynchronouslyFailingCurrentThreadTaskDriver`. Once the budget is spent
/// the host is healthy again, so the retirement turn a waker-stack terminal
/// failure publishes for itself is accepted instead of lost.
/// A one-shot the test runs from inside a chosen delivery; see
/// `BoundedFailureCurrentThreadTaskDriver::during_delivery`.
type DeliveryHook = Box<dyn FnOnce() + Send>;

struct BoundedFailureCurrentThreadTaskDriver {
  registry: &'static CurrentThreadTaskDriverRegistry,
  fail_budget: AtomicUsize,
  deliveries: Mutex<Vec<CurrentThreadTaskDelivery>>,
  during_delivery: Mutex<Option<(usize, DeliveryHook)>>,
}

impl BoundedFailureCurrentThreadTaskDriver {
  fn new(registry: &'static CurrentThreadTaskDriverRegistry) -> Self {
    Self {
      registry,
      fail_budget: AtomicUsize::new(0),
      deliveries: Mutex::default(),
      during_delivery: Mutex::default(),
    }
  }

  fn deliveries(&self) -> Vec<CurrentThreadTaskDelivery> {
    self.deliveries.lock().unwrap().clone()
  }

  /// Run `hook` from inside the `index`-th delivery (0-based over every
  /// delivery this driver receives), before that delivery is failed. This is
  /// the window another thread needs to queue work while a publication is in
  /// flight.
  fn during_delivery(&self, index: usize, hook: impl FnOnce() + Send + 'static) {
    *self.during_delivery.lock().unwrap() = Some((index, Box::new(hook)));
  }
}

impl CurrentThreadTaskDriver for BoundedFailureCurrentThreadTaskDriver {
  fn dispatch(&self, delivery: CurrentThreadTaskDelivery) -> bool {
    let index = {
      let mut deliveries = self.deliveries.lock().unwrap();
      deliveries.push(delivery);
      deliveries.len() - 1
    };
    let hook = {
      let mut slot = self.during_delivery.lock().unwrap();
      if matches!(slot.as_ref(), Some((at, _)) if *at == index) {
        slot.take().map(|(_, hook)| hook)
      } else {
        None
      }
    };
    if let Some(hook) = hook {
      hook();
    }
    let budget = self.fail_budget.load(Ordering::SeqCst);
    if budget != 0 {
      self.fail_budget.store(budget - 1, Ordering::SeqCst);
      let registry = self.registry;
      let completion = std::thread::spawn(move || registry.finish_delivery(delivery, true))
        .join()
        .expect("the failing helper must not panic");
      assert!(
        completion.failed_dispatches.is_empty(),
        "the failed delivery must remain provisional until its publication retires"
      );
    }
    true
  }
}

/// Accepts every delivery and, while `fail` is set, fails it synchronously
/// from inside `dispatch` on the calling thread -- the option
/// [`CurrentThreadTaskDriver::dispatch`] documents for an SPI host. While a
/// producer is armed it also rendezvouses with the producer thread from
/// inside every delivery, so exactly one runnable is queued while each
/// publication is in flight.
struct SustainedProducerGate {
  remaining: usize,
  queue_one: std::sync::mpsc::Sender<()>,
  queued: std::sync::mpsc::Receiver<()>,
}

struct SustainedProducerCurrentThreadTaskDriver {
  registry: &'static CurrentThreadTaskDriverRegistry,
  /// Deliveries still to be failed: `usize::MAX` fails every one of them,
  /// `n` fails the next `n` and is healthy after, `0` is healthy.
  fail_budget: AtomicUsize,
  deliveries: Mutex<Vec<CurrentThreadTaskDelivery>>,
  producer: Mutex<Option<SustainedProducerGate>>,
}

impl SustainedProducerCurrentThreadTaskDriver {
  fn new(registry: &'static CurrentThreadTaskDriverRegistry) -> Self {
    Self {
      registry,
      fail_budget: AtomicUsize::new(0),
      deliveries: Mutex::default(),
      producer: Mutex::default(),
    }
  }

  fn deliveries(&self) -> Vec<CurrentThreadTaskDelivery> {
    self.deliveries.lock().unwrap().clone()
  }

  fn arm_producer(
    &self,
    remaining: usize,
    queue_one: std::sync::mpsc::Sender<()>,
    queued: std::sync::mpsc::Receiver<()>,
  ) {
    *self.producer.lock().unwrap() = Some(SustainedProducerGate {
      remaining,
      queue_one,
      queued,
    });
  }

  /// Close the gate and report how many submissions the producer was still
  /// willing to make.
  fn disarm_producer(&self) -> usize {
    self
      .producer
      .lock()
      .unwrap()
      .take()
      .map_or(0, |gate| gate.remaining)
  }
}

impl CurrentThreadTaskDriver for SustainedProducerCurrentThreadTaskDriver {
  fn dispatch(&self, delivery: CurrentThreadTaskDelivery) -> bool {
    self.deliveries.lock().unwrap().push(delivery);
    {
      let mut slot = self.producer.lock().unwrap();
      if let Some(gate) = slot.as_mut()
        && gate.remaining != 0
      {
        gate.remaining -= 1;
        gate.queue_one.send(()).expect("the producer must be live");
        gate
          .queued
          .recv_timeout(std::time::Duration::from_secs(5))
          .expect("the producer must queue one runnable per publication");
      }
    }
    let budget = self.fail_budget.load(Ordering::SeqCst);
    if budget != 0 {
      if budget != usize::MAX {
        self.fail_budget.store(budget - 1, Ordering::SeqCst);
      }
      let completion = self.registry.finish_delivery(delivery, true);
      assert!(
        completion.failed_dispatches.is_empty(),
        "the failed delivery must remain provisional until its publication retires"
      );
    }
    true
  }
}

/// Regression test for the terminal-failure sibling of the two hazards
/// above. Task B awaits a `futures::Shared` and parks. Completing the Shared
/// wakes B from inside its notifier, which holds `wakers`, and `schedule`
/// publishes a host dispatch on that same stack. The host fails the
/// delivery before `dispatch` returns, and fails the one replacement the
/// same way, so the terminal failure transition runs while the waker's
/// stack is still under `wakers`. Nothing may be dropped there: B's future
/// owns a clone of the same `Shared`, whose destructor re-locks `wakers`.
/// The transition moves B aside and reopens; the next host turn cancels B.
#[cfg(napi_runtime_os_threads)]
#[test]
fn current_thread_synchronous_dispatch_failure_does_not_sweep_on_the_waker_stack() {
  use std::{sync::mpsc, time::Duration};

  let (done_tx, done_rx) = mpsc::channel();
  std::thread::spawn(move || {
    {
      let state = CURRENT_THREAD_WAKER_STACK_FAILURE_TASK_DRIVERS
        .state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
      assert!(state.entries.is_empty());
      assert!(state.dispatches.is_empty());
    }
    let driver = Arc::new(SynchronouslyFailingCurrentThreadTaskDriver::new(
      &CURRENT_THREAD_WAKER_STACK_FAILURE_TASK_DRIVERS,
    ));
    let registration = CURRENT_THREAD_WAKER_STACK_FAILURE_TASK_DRIVERS
      .register(Arc::clone(&driver) as Arc<dyn CurrentThreadTaskDriver>);
    let metrics = Arc::new(RuntimeMetrics::default());
    let executor = Arc::new(CurrentThreadExecutor::with_task_dispatch_registry(
      Arc::clone(&metrics),
      dispatch_waker_stack_failure_current_thread_tasks,
      &CURRENT_THREAD_WAKER_STACK_FAILURE_TASK_DRIVERS,
    ));

    // Task B awaits a clone of a Shared and parks after its first poll.
    let (tx, rx) = futures::channel::oneshot::channel::<()>();
    let shared = rx.map(|_| ()).boxed().shared();
    let shared_for_b = shared.clone();
    let scheduler_b = Arc::clone(&executor);
    let (runnable_b, task_b) = async_task::spawn(
      async move {
        shared_for_b.await;
      },
      move |runnable| scheduler_b.schedule(runnable),
    );
    executor.schedule(runnable_b);

    // Service the accepted delivery the way `drive_current_thread_tasks`
    // and `acknowledge_current_thread_task_delivery` do.
    let delivery = driver.deliveries()[0];
    let dispatch = CURRENT_THREAD_WAKER_STACK_FAILURE_TASK_DRIVERS
      .claim_delivery(delivery.capability())
      .expect("the accepted delivery must be claimable");
    let mut host_turn = executor
      .try_admit_host_turn(dispatch)
      .expect("the claimed delivery must be admitted");
    CURRENT_THREAD_WAKER_STACK_FAILURE_TASK_DRIVERS.mark_serviced(dispatch);
    host_turn.drive();
    drop(host_turn);
    let completion =
      CURRENT_THREAD_WAKER_STACK_FAILURE_TASK_DRIVERS.finish_delivery(delivery, false);
    assert!(completion.failed_dispatches.is_empty());
    assert!(!completion.redispatch);
    assert_eq!(
      metrics.queued_runnables.load(Ordering::Relaxed),
      0,
      "B must be parked and unscheduled after its first poll"
    );

    // From now on every accepted delivery fails before `dispatch` returns.
    driver.fail.store(true, Ordering::SeqCst);
    // Completing the Shared wakes B from inside its notifier, under
    // `wakers`; B's schedule publishes the dispatch and its replacement on
    // this stack, both fail, and the terminal transition runs here.
    tx.send(()).expect("B must still hold its Shared clone");
    assert_eq!(
      driver.deliveries().len(),
      // The initial service, the wake's dispatch and its one replacement,
      // then the retirement turns and the final offer -- this host refuses
      // every one of them.
      1 + 2 + CurrentThreadExecutor::REJECTED_WORK_RETIREMENT_ATTEMPTS + 1,
      "the wake must publish the dispatch, its one replacement, and the \
       retirement turns the terminal transition owes itself"
    );
    assert!(
      !executor.cancelling_failed_dispatch.load(Ordering::Acquire),
      "the terminal failure must reopen the executor before the waker returns"
    );
    assert!(
      executor.has_rejected_work(),
      "B must be moved aside, not dropped on the waker's stack"
    );
    assert_eq!(
      metrics.queued_runnables.load(Ordering::Relaxed),
      0,
      "the moved runnable carries its queued debit"
    );
    let mut task_b = task_b.fallible();
    assert!(
      poll_ready_within(&mut task_b, Duration::ZERO).is_none(),
      "B must still be pending: nothing may be dropped on the waker's stack"
    );

    // The next host turn (what `drive_current_thread_tasks` runs for the
    // delivery a later submission publishes) cancels B on its own stack.
    executor.drive_host_turn();
    assert!(!executor.has_rejected_work());
    assert_eq!(metrics.queued_runnables.load(Ordering::Relaxed), 0);
    assert!(
      poll_ready_within(&mut task_b, Duration::from_secs(5))
        .expect("the host turn must cancel B")
        .is_none(),
      "the terminal failure must still cancel B"
    );
    drop(shared);

    CURRENT_THREAD_WAKER_STACK_FAILURE_TASK_DRIVERS.unregister(registration);
    let state = CURRENT_THREAD_WAKER_STACK_FAILURE_TASK_DRIVERS
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    assert!(state.entries.is_empty());
    assert!(state.dispatches.is_empty());
    done_tx.send(()).unwrap();
  });
  done_rx
    .recv_timeout(Duration::from_secs(5))
    .expect("terminal cancellation deadlocked: the sweep ran on the waker's stack");
}

/// Poll `future` with a no-op waker until it is ready or `timeout` passes.
/// The tests below drive the executor by hand, so readiness is produced on
/// this thread and a wait can only fail by design, never by scheduling.
#[cfg(napi_runtime_os_threads)]
fn poll_ready_within<F: Future + Unpin>(
  future: &mut F,
  timeout: std::time::Duration,
) -> Option<F::Output> {
  let deadline = std::time::Instant::now() + timeout;
  let mut cx = Context::from_waker(futures::task::noop_waker_ref());
  loop {
    if let Poll::Ready(output) = Pin::new(&mut *future).poll(&mut cx) {
      return Some(output);
    }
    if std::time::Instant::now() >= deadline {
      return None;
    }
    std::thread::sleep(std::time::Duration::from_millis(1));
  }
}

/// Liveness regression test for the transition above. After the waker-stack
/// terminal failure the driver stays registered and becomes healthy again.
/// Work submitted from then on is new work: its schedule must publish a
/// fresh delivery, and the host turn that services it cancels the work that
/// was queued when the failure happened (B) before it runs the new task.
/// Nothing else prompts the executor: no drain request, no re-registration,
/// no shutdown.
#[cfg(napi_runtime_os_threads)]
#[test]
fn current_thread_submission_after_waker_stack_failure_is_delivered_to_a_healthy_host() {
  use std::{sync::mpsc, time::Duration};

  const WAIT: Duration = Duration::from_secs(5);
  let (done_tx, done_rx) = mpsc::channel();
  std::thread::spawn(move || {
    let registry = &*CURRENT_THREAD_HEALTHY_AFTER_WAKER_STACK_FAILURE_TASK_DRIVERS;
    {
      let state = registry
        .state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
      assert!(state.entries.is_empty());
      assert!(state.dispatches.is_empty());
    }
    let driver = Arc::new(SynchronouslyFailingCurrentThreadTaskDriver::new(registry));
    let registration = registry.register(Arc::clone(&driver) as Arc<dyn CurrentThreadTaskDriver>);
    let metrics = Arc::new(RuntimeMetrics::default());
    let executor = Arc::new(CurrentThreadExecutor::with_task_dispatch_registry(
      Arc::clone(&metrics),
      dispatch_healthy_after_waker_stack_failure_current_thread_tasks,
      registry,
    ));

    // Service one accepted delivery the way the host does.
    let service = |index: usize| {
      let delivery = driver.deliveries()[index];
      let dispatch = registry
        .claim_delivery(delivery.capability())
        .expect("the accepted delivery must be claimable");
      let mut host_turn = executor
        .try_admit_host_turn(dispatch)
        .expect("the claimed delivery must be admitted");
      registry.mark_serviced(dispatch);
      host_turn.drive();
      drop(host_turn);
      let completion = registry.finish_delivery(delivery, false);
      assert!(completion.failed_dispatches.is_empty());
      assert!(!completion.redispatch);
    };

    // Task B awaits a clone of a Shared and parks after its first poll.
    let (tx, rx) = futures::channel::oneshot::channel::<()>();
    let shared = rx.map(|_| ()).boxed().shared();
    let shared_for_b = shared.clone();
    let scheduler_b = Arc::clone(&executor);
    let (runnable_b, task_b) = async_task::spawn(
      async move {
        shared_for_b.await;
      },
      move |runnable| scheduler_b.schedule(runnable),
    );
    executor.schedule(runnable_b);
    service(0);
    assert_eq!(metrics.queued_runnables.load(Ordering::Relaxed), 0);

    // The waker-stack terminal failure: the wake's dispatch and its one
    // replacement both fail before `dispatch` returns.
    driver.fail.store(true, Ordering::SeqCst);
    tx.send(()).expect("B must still hold its Shared clone");
    // The dispatch, its one replacement, and the retirement turns the
    // transition publishes for itself -- which this still-failing host
    // loses too, down to the final offer.
    const AFTER_WAKE: usize = 1 + 2 + CurrentThreadExecutor::REJECTED_WORK_RETIREMENT_ATTEMPTS + 1;
    assert_eq!(driver.deliveries().len(), AFTER_WAKE);
    let mut task_b = task_b.fallible();
    assert!(
      poll_ready_within(&mut task_b, Duration::ZERO).is_none(),
      "B must still be pending: nothing may be dropped on the waker's stack"
    );

    // The host is healthy again and still registered. A later submission
    // must publish a delivery on its own.
    driver.fail.store(false, Ordering::SeqCst);
    let scheduler_later = Arc::clone(&executor);
    let (runnable_later, task_later) = async_task::spawn(async { 42usize }, move |runnable| {
      scheduler_later.schedule(runnable)
    });
    executor.schedule(runnable_later);
    assert_eq!(
      driver.deliveries().len(),
      AFTER_WAKE + 1,
      "a submission after the terminal failure must publish a fresh delivery"
    );
    assert!(
      !executor.cancelling_failed_dispatch.load(Ordering::Acquire),
      "the executor must be open for the healthy host"
    );

    // The host services that delivery: the pre-failure work is cancelled
    // and the new task runs.
    service(AFTER_WAKE);
    let mut task_later = task_later.fallible();
    assert_eq!(
      poll_ready_within(&mut task_later, WAIT).expect("the later task must have run"),
      Some(42),
      "the later task must complete on the delivered host turn"
    );
    assert!(
      poll_ready_within(&mut task_b, WAIT)
        .expect("B must have been cancelled by the host turn")
        .is_none(),
      "the terminal failure must still cancel the work queued when it happened"
    );
    assert_eq!(metrics.queued_runnables.load(Ordering::Relaxed), 0);
    drop(shared);

    registry.unregister(registration);
    let state = registry
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    assert!(state.entries.is_empty());
    assert!(state.dispatches.is_empty());
    done_tx.send(()).unwrap();
  });
  done_rx
    .recv_timeout(WAIT)
    .expect("the healthy host never got a delivery for the later submission");
}

/// Regression test for the continuation a WAKE owes itself.
///
/// `6d452174` gave an ordinary submission its own continuation, but a
/// genuine wake still had none. B parks on a `futures::Shared`; completing
/// the Shared wakes B from inside its notifier, which holds `wakers`, so
/// `schedule` publishes on a stack where nothing may be destroyed. The host
/// loses that publication and the one replacement before `dispatch`
/// returns, and the terminal transition moves B into `queue.rejected` and
/// reopens -- correctly dropping nothing.
///
/// What was missing is what happens next. The transition consumed the
/// executor's one outstanding host request and left the queue empty, so
/// `has_serviceable_work` is false and nothing published again: during
/// normal operation there is no generation idle waiter, no host turn
/// follows the failed publications, and B's `JoinHandle` and
/// `GenerationWorkGuard` stayed live forever. Nothing in this test supplies
/// an unrelated entry -- no later submission, no drain request, no
/// unregistration, no shutdown. The host only services the delivery the
/// transition published for ITSELF.
#[cfg(napi_runtime_os_threads)]
#[test]
fn current_thread_waker_stack_failure_publishes_its_own_retirement_turn() {
  use std::{sync::mpsc, time::Duration};

  const WAIT: Duration = Duration::from_secs(5);
  let (done_tx, done_rx) = mpsc::channel();
  std::thread::spawn(move || {
    let registry = &*CURRENT_THREAD_RETIREMENT_TURN_TASK_DRIVERS;
    {
      let state = registry
        .state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
      assert!(state.entries.is_empty());
      assert!(state.dispatches.is_empty());
    }
    let driver = Arc::new(BoundedFailureCurrentThreadTaskDriver::new(registry));
    let registration = registry.register(Arc::clone(&driver) as Arc<dyn CurrentThreadTaskDriver>);
    let metrics = Arc::new(RuntimeMetrics::default());
    let executor = Arc::new(CurrentThreadExecutor::with_task_dispatch_registry(
      Arc::clone(&metrics),
      dispatch_retirement_turn_current_thread_tasks,
      registry,
    ));

    // Service one accepted delivery the way the host does.
    let service = |index: usize| {
      let delivery = driver.deliveries()[index];
      let dispatch = registry
        .claim_delivery(delivery.capability())
        .expect("the accepted delivery must be claimable");
      let mut host_turn = executor
        .try_admit_host_turn(dispatch)
        .expect("the claimed delivery must be admitted");
      registry.mark_serviced(dispatch);
      host_turn.drive();
      drop(host_turn);
      let completion = registry.finish_delivery(delivery, false);
      assert!(completion.failed_dispatches.is_empty());
      assert!(!completion.redispatch);
    };

    // Task B awaits a clone of a Shared and parks after its first poll.
    let (tx, rx) = futures::channel::oneshot::channel::<()>();
    let shared = rx.map(|_| ()).boxed().shared();
    let shared_for_b = shared.clone();
    let scheduler_b = Arc::clone(&executor);
    let (runnable_b, task_b) = async_task::spawn(
      async move {
        shared_for_b.await;
      },
      move |runnable| scheduler_b.schedule(runnable),
    );
    executor.schedule(runnable_b);
    service(0);
    assert_eq!(
      metrics.queued_runnables.load(Ordering::Relaxed),
      0,
      "B must be parked and unscheduled after its first poll"
    );

    // Exactly the wake's publication and its one replacement are lost; the
    // host is healthy again from the third delivery on.
    driver.fail_budget.store(2, Ordering::SeqCst);
    tx.send(()).expect("B must still hold its Shared clone");

    assert_eq!(
      driver.deliveries().len(),
      4,
      "the wake must publish the dispatch, its one replacement, and the \
       retirement turn the terminal transition owes itself; without that \
       third publication no host turn ever follows and B stays pending \
       forever"
    );
    assert!(
      !executor.cancelling_failed_dispatch.load(Ordering::Acquire),
      "the terminal failure must reopen the executor before the waker returns"
    );
    assert!(
      executor.has_rejected_work(),
      "B must be moved aside, not dropped on the waker's stack"
    );
    assert_eq!(
      metrics.queued_runnables.load(Ordering::Relaxed),
      0,
      "the moved runnable carries its queued debit"
    );
    let mut task_b = task_b.fallible();
    assert!(
      poll_ready_within(&mut task_b, Duration::ZERO).is_none(),
      "B must still be pending: nothing may be dropped on the waker's stack"
    );

    // The ONLY continuation: the host serves the turn the transition asked
    // for. No submission, no drain request, no unregistration, no shutdown.
    service(3);
    assert!(
      !executor.has_rejected_work(),
      "the retirement turn must cancel the moved work on its own stack"
    );
    assert!(
      poll_ready_within(&mut task_b, WAIT)
        .expect("the retirement turn must cancel B")
        .is_none(),
      "the terminal failure must still cancel the work queued when it happened"
    );
    assert_eq!(metrics.queued_runnables.load(Ordering::Relaxed), 0);
    drop(shared);

    registry.unregister(registration);
    let state = registry
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    assert!(state.entries.is_empty());
    assert!(state.dispatches.is_empty());
    done_tx.send(()).unwrap();
  });
  done_rx.recv_timeout(WAIT).expect(
    "a waker-stack terminal failure published no retirement turn: B's runnable stayed in \
     `queue.rejected` and its JoinHandle never settled",
  );
}

/// Regression test for the continuation a NESTED terminal failure owes.
///
/// `fc4d8e3b` gave a waker-stack terminal failure a continuation of its own:
/// it publishes one fresh host dispatch, and the host turn that services it
/// is the clean stack that retires the moved work. That publication calls
/// the host driver again, so a one-shot bounds it -- and the one-shot used
/// to DISCARD the nested request instead of handing it back:
///
///   thread W (waker)                     | thread T (producer)
///   -------------------------------------+---------------------------
///   Shared notifier wakes B -> schedule  |
///   publish D1 .. host fails             |
///   publish D2 (replacement) .. fails    |
///   terminal: B -> queue.rejected, reopen|
///   retirement scope ENTER, publish D3 --+--> schedule(C) -> queue.runnables
///                                        |    request_drain -> Coalesced
///   host fails D3, sees C serviceable    |
///   publish D4 (replacement) .. fails    |
///   terminal: C -> queue.rejected, reopen|
///   retirement scope already ACTIVE      |
///     -> returned, publishing NOTHING    |
///
/// Four deliveries during the wake, every one of them lost, no host turn at
/// all, and both B and C sat in `queue.rejected` with their `JoinHandle`s
/// pending and their `GenerationWorkGuard`s live -- even though the host is
/// healthy for its very next delivery. The nested request now goes back to
/// the frame that owns the publication, which publishes a fifth delivery for
/// it once D3 has unwound. Nothing in this test supplies an unrelated entry:
/// no later submission, no drain request, no unregistration, no shutdown.
#[cfg(napi_runtime_os_threads)]
#[test]
fn current_thread_nested_retirement_failure_keeps_its_continuation() {
  use std::{sync::mpsc, time::Duration};

  const WAIT: Duration = Duration::from_secs(5);
  let (done_tx, done_rx) = mpsc::channel();
  std::thread::spawn(move || {
    let registry = &*CURRENT_THREAD_NESTED_RETIREMENT_TASK_DRIVERS;
    {
      let state = registry
        .state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
      assert!(state.entries.is_empty());
      assert!(state.dispatches.is_empty());
    }
    let driver = Arc::new(BoundedFailureCurrentThreadTaskDriver::new(registry));
    let registration = registry.register(Arc::clone(&driver) as Arc<dyn CurrentThreadTaskDriver>);
    let metrics = Arc::new(RuntimeMetrics::default());
    let executor = Arc::new(CurrentThreadExecutor::with_task_dispatch_registry(
      Arc::clone(&metrics),
      dispatch_nested_retirement_current_thread_tasks,
      registry,
    ));

    // Service one accepted delivery the way the host does.
    let service = |index: usize| {
      let delivery = driver.deliveries()[index];
      let dispatch = registry
        .claim_delivery(delivery.capability())
        .expect("the accepted delivery must be claimable");
      let mut host_turn = executor
        .try_admit_host_turn(dispatch)
        .expect("the claimed delivery must be admitted");
      registry.mark_serviced(dispatch);
      host_turn.drive();
      drop(host_turn);
      let completion = registry.finish_delivery(delivery, false);
      assert!(completion.failed_dispatches.is_empty());
      assert!(!completion.redispatch);
    };

    // Task B awaits a clone of a Shared and parks after its first poll, so
    // its wake arrives from inside the notifier's `wakers` lock.
    let (tx, rx) = futures::channel::oneshot::channel::<()>();
    let shared = rx.map(|_| ()).boxed().shared();
    let shared_for_b = shared.clone();
    let scheduler_b = Arc::clone(&executor);
    let (runnable_b, task_b) = async_task::spawn(
      async move {
        shared_for_b.await;
      },
      move |runnable| scheduler_b.schedule(runnable),
    );
    executor.schedule(runnable_b);
    service(0);
    assert_eq!(
      metrics.queued_runnables.load(Ordering::Relaxed),
      0,
      "B must be parked and unscheduled after its first poll"
    );

    // Task C is queued by ANOTHER thread, from inside the retirement turn's
    // publication. The executor is reopened by then, so C lands in
    // `queue.runnables`; the publication already owns `dispatch_pending`, so
    // C's own drain request coalesces and adds no delivery of its own.
    let scheduler_c = Arc::clone(&executor);
    let (runnable_c, task_c) = async_task::spawn(async {}, move |runnable| {
      scheduler_c.schedule(runnable);
    });
    let (gate_tx, gate_rx) = mpsc::channel::<Runnable>();
    let (queued_tx, queued_rx) = mpsc::channel::<()>();
    let producer_executor = Arc::clone(&executor);
    let producer = std::thread::spawn(move || {
      let runnable = gate_rx
        .recv()
        .expect("the retirement turn must open the window");
      producer_executor.schedule(runnable);
      queued_tx.send(()).expect("W must still be waiting");
    });
    driver.during_delivery(3, move || {
      gate_tx.send(runnable_c).expect("the producer must be live");
      queued_rx
        .recv_timeout(WAIT)
        .expect("the producer must queue C before the retirement turn fails");
    });

    // Every delivery of the interleaving is lost: the wake's publication,
    // its one replacement, the retirement turn the terminal transition
    // publishes for itself, and the replacement that turn's failure reserves
    // once it sees C queued. The host is healthy again from the sixth.
    driver.fail_budget.store(4, Ordering::SeqCst);
    tx.send(()).expect("B must still hold its Shared clone");
    producer.join().expect("the producer must not panic");

    assert_eq!(
      driver.deliveries().len(),
      6,
      "the nested terminal transition may not publish on this stack, but the \
       retirement request it hands back must be serviced after the outer \
       publication unwinds; without that sixth delivery no host turn ever \
       follows and both B and C stay pending forever"
    );
    assert!(
      !executor.cancelling_failed_dispatch.load(Ordering::Acquire),
      "both terminal failures must reopen the executor before the waker returns"
    );
    assert!(
      executor.has_rejected_work(),
      "B and C must be moved aside, not dropped on the waker's stack"
    );
    assert_eq!(
      metrics.queued_runnables.load(Ordering::Relaxed),
      0,
      "the moved runnables carry their queued debit"
    );
    let mut task_b = task_b.fallible();
    let mut task_c = task_c.fallible();
    assert!(
      poll_ready_within(&mut task_b, Duration::ZERO).is_none(),
      "B must still be pending: nothing may be dropped on the waker's stack"
    );
    assert!(
      poll_ready_within(&mut task_c, Duration::ZERO).is_none(),
      "C must still be pending: nothing may be dropped on the waker's stack"
    );

    // The ONLY continuation: the host serves the delivery the retirement
    // request produced. No submission, no drain request, no unregistration,
    // no shutdown.
    service(5);
    assert!(
      !executor.has_rejected_work(),
      "the retirement turn must cancel both moved runnables on its own stack"
    );
    assert!(
      poll_ready_within(&mut task_b, WAIT)
        .expect("the retirement turn must cancel B")
        .is_none(),
      "the terminal failure must still cancel the work queued when it happened"
    );
    assert!(
      poll_ready_within(&mut task_c, WAIT)
        .expect("the retirement turn must cancel C")
        .is_none(),
      "the nested terminal failure must cancel the work it moved aside too"
    );
    assert_eq!(metrics.queued_runnables.load(Ordering::Relaxed), 0);
    drop(shared);

    registry.unregister(registration);
    let state = registry
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    assert!(state.entries.is_empty());
    assert!(state.dispatches.is_empty());
    done_tx.send(()).unwrap();
  });
  done_rx.recv_timeout(WAIT).expect(
    "a nested waker-stack terminal failure discarded its retirement request: B's and C's \
     runnables stayed in `queue.rejected` and neither JoinHandle ever settled",
  );
}

/// Regression test for the BOUND on the retirement turns `e2a8ed9c` opened.
///
/// That commit made the frame owning a waker-stack retirement publication
/// loop while nested terminal transitions kept handing work back. Its
/// termination argument -- every turn consumes one distinct live task --
/// bounds the turns by the live tasks, which is no bound at all in wall
/// clock: a producer that keeps submitting keeps supplying the runnable each
/// nested transition needs.
///
///   thread W (waker)                     | thread T (producer)
///   -------------------------------------+---------------------------
///   Shared notifier wakes B -> schedule  |
///   publish D1 --------------------------+--> schedule(C1) -> runnables
///   host fails D1 synchronously          |    request_drain -> Coalesced
///   publish D2 (replacement) ------------+--> schedule(C2)
///   host fails D2 synchronously          |
///   terminal: C1,C2 -> rejected, reopen  |
///   retirement turn 1: publish D3 -------+--> schedule(C3)   ... and so on
///
/// Every turn is two more host callbacks and two more producer submissions,
/// so the turns ran for exactly as long as the producer did: measured on
/// `e2a8ed9c`, 32768 submissions produced 32769 deliveries inside one wake,
/// and a producer left running for 400ms held this single `schedule`
/// callback -- and `futures::Shared`'s `wakers` mutex under it -- for 432ms.
///
/// The owner frame now takes at most `REJECTED_WORK_RETIREMENT_ATTEMPTS`
/// turns a producer can interleave with, and then makes the one offer a
/// producer cannot inflate (`publish_final_rejected_work_retirement`). This
/// host refuses that one too, so what is left is the honest end state for a
/// host that never accepts: the work waits, undropped, for a depth-0 entry.
/// Nothing here supplies one until `wait_until_idle` -- no submission, no
/// drain request, no unregistration -- and that is what
/// `current_thread_final_retirement_offer_outlives_a_producer_that_spends_the_budget`
/// pins from the other side, where the host accepts the final offer.
#[cfg(napi_runtime_os_threads)]
#[test]
fn current_thread_rejected_work_retirement_is_bounded_under_a_sustained_producer() {
  use std::{sync::mpsc, time::Duration};

  const WAIT: Duration = Duration::from_secs(5);
  /// Far more submissions than the turns may ever spend, so what stops them
  /// is the executor's budget and not the producer running dry.
  const PRODUCER_BUDGET: usize = 4096;
  /// One publication and its one replacement for the wake itself, two more
  /// for each retirement turn, and the single final offer.
  const BOUNDED_DELIVERIES: usize =
    2 + 2 * CurrentThreadExecutor::REJECTED_WORK_RETIREMENT_ATTEMPTS + 1;

  let (done_tx, done_rx) = mpsc::channel();
  std::thread::spawn(move || {
    let registry = &*CURRENT_THREAD_SUSTAINED_PRODUCER_TASK_DRIVERS;
    {
      let state = registry
        .state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
      assert!(state.entries.is_empty());
      assert!(state.dispatches.is_empty());
    }
    let driver = Arc::new(SustainedProducerCurrentThreadTaskDriver::new(registry));
    let registration = registry.register(Arc::clone(&driver) as Arc<dyn CurrentThreadTaskDriver>);
    let metrics = Arc::new(RuntimeMetrics::default());
    let executor = Arc::new(CurrentThreadExecutor::with_task_dispatch_registry(
      Arc::clone(&metrics),
      dispatch_sustained_producer_current_thread_tasks,
      registry,
    ));
    let backend =
      RuntimeBackend::from_executor(RuntimeExecutor::CurrentThread(Arc::clone(&executor)));

    // Service one accepted delivery the way the host does.
    let service = |index: usize| {
      let delivery = driver.deliveries()[index];
      let dispatch = registry
        .claim_delivery(delivery.capability())
        .expect("the accepted delivery must be claimable");
      let mut host_turn = executor
        .try_admit_host_turn(dispatch)
        .expect("the claimed delivery must be admitted");
      registry.mark_serviced(dispatch);
      host_turn.drive();
      drop(host_turn);
      let completion = registry.finish_delivery(delivery, false);
      assert!(completion.failed_dispatches.is_empty());
      assert!(!completion.redispatch);
    };

    // B awaits a clone of a Shared and parks after its first poll, so its
    // wake arrives from inside the notifier's `wakers` lock. It is a
    // registered task, so its `GenerationWorkGuard` is observable.
    let (tx, rx) = futures::channel::oneshot::channel::<()>();
    let shared = rx.map(|_| ()).boxed().shared();
    let shared_for_b = shared.clone();
    let work_registration = backend
      .work
      .try_register_async()
      .expect("the backend must accept work");
    let task_b = spawn_registered(
      &backend,
      Arc::clone(&metrics),
      async move {
        shared_for_b.await;
      },
      work_registration,
    );
    service(0);
    assert_eq!(
      metrics.queued_runnables.load(Ordering::Relaxed),
      0,
      "B must be parked and unscheduled after its first poll"
    );
    assert_eq!(backend.work.state.lock().unwrap().active, 1);

    // The producer queues one runnable from inside every publication. The
    // publication already owns `dispatch_pending`, so each of those drain
    // requests coalesces and adds no delivery of its own -- every delivery
    // below is one the waker's stack published.
    let (queue_one_tx, queue_one_rx) = mpsc::channel::<()>();
    let (queued_tx, queued_rx) = mpsc::channel::<()>();
    let producer_executor = Arc::clone(&executor);
    let producer = std::thread::spawn(move || {
      let mut submissions = 0usize;
      while queue_one_rx.recv().is_ok() {
        let scheduler = Arc::clone(&producer_executor);
        let (runnable, task) = async_task::spawn(std::future::pending::<()>(), move |runnable| {
          scheduler.schedule(runnable);
        });
        task.detach();
        producer_executor.schedule(runnable);
        submissions += 1;
        if queued_tx.send(()).is_err() {
          break;
        }
      }
      submissions
    });
    driver.arm_producer(PRODUCER_BUDGET, queue_one_tx, queued_rx);

    // From here the host fails every delivery synchronously, on the calling
    // thread, and never recovers.
    driver.fail_budget.store(usize::MAX, Ordering::SeqCst);
    let before = driver.deliveries().len();
    tx.send(()).expect("B must still hold its Shared clone");
    let during_wake = driver.deliveries().len() - before;
    let unspent = driver.disarm_producer();
    let submissions = producer.join().expect("the producer must not panic");

    assert_eq!(
      during_wake, BOUNDED_DELIVERIES,
      "the retirement must take at most REJECTED_WORK_RETIREMENT_ATTEMPTS turns \
       on the waker's stack plus its one final offer; without a budget it \
       services the producer's stream instead and this wake never returns"
    );
    assert_eq!(
      submissions, during_wake,
      "the producer must have queued a runnable during every publication"
    );
    assert!(
      unspent > 0,
      "the producer must still have been willing to submit when the turns stopped"
    );
    assert!(
      !executor.cancelling_failed_dispatch.load(Ordering::Acquire),
      "every terminal failure, and the final offer, must reopen the executor \
       before the waker returns"
    );
    assert!(
      executor.has_rejected_work(),
      "the moved work must be parked, not dropped on the waker's stack"
    );
    assert_eq!(
      executor.dispatch_pending.load(Ordering::Acquire),
      0,
      "a host that refused every offer including the final one leaves none \
       outstanding: this is the documented end state for a host that never accepts"
    );
    assert_eq!(
      metrics.queued_runnables.load(Ordering::Relaxed),
      0,
      "the moved runnables carry their queued debit"
    );
    let mut task_b = Box::pin(task_b);
    assert!(
      poll_ready_within(&mut task_b, Duration::ZERO).is_none(),
      "B must still be pending: nothing may be dropped on the waker's stack"
    );
    assert_eq!(
      backend.work.state.lock().unwrap().active,
      1,
      "B's generation guard rides with its parked runnable"
    );

    // The first depth-0 entry retires it, and no `GenerationWorkGuard`
    // outlives that wait. Nothing above supplied this entry: no submission,
    // no drain request, no unregistration.
    backend.wait_until_idle();
    assert!(!executor.has_rejected_work());
    assert_eq!(backend.work.state.lock().unwrap().active, 0);
    assert_eq!(metrics.queued_runnables.load(Ordering::Relaxed), 0);
    assert!(
      poll_ready_within(&mut task_b, WAIT)
        .expect("the idle wait must cancel B")
        .is_err(),
      "the terminal failure must still cancel the work queued when it happened"
    );
    drop(shared);

    registry.unregister(registration);
    let state = registry
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    assert!(state.entries.is_empty());
    assert!(state.dispatches.is_empty());
    done_tx.send(()).unwrap();
  });
  done_rx.recv_timeout(WAIT).expect(
    "an unbounded retirement loop serviced the producer's stream on the waker's stack: \
     the wake never returned",
  );
}

/// Regression test for the offer the attempt budget may not swallow -- the
/// reviewer's interleaving, with a FINITE producer.
///
/// `fd471429` capped the retirement turns at
/// `REJECTED_WORK_RETIREMENT_ATTEMPTS` and argued that exhausting the budget
/// strands nothing, because the producer that drove it to exhaustion
/// supplies the next continuation itself with its next ordinary submission.
/// It does not, if it has just made its last one:
///
///   thread W (waker)                     | thread T (producer, budget 18)
///   -------------------------------------+---------------------------
///   ... turns 1..7 ...                   | ... C3..C16 ...
///   turn 8: publish D17 -----------------+--> schedule(C17)
///   host fails D17, sees C17 serviceable |
///   publish D18 (replacement) -----------+--> schedule(C18)  <- last one
///   host fails D18                       |    (producer now quiescent)
///   terminal #9: C18 -> rejected, reopen |
///   budget spent -> turns stop           |
///
/// The host is healthy from its next delivery and stays registered, but no
/// dispatch is outstanding, `queue.rejected` holds B and every C, and
/// nothing publishes again. Measured on `fd471429`: 18 deliveries during the
/// wake, `dispatch_pending` 0, `queued_runnables` 0, B's `JoinHandle`
/// pending, its future never dropped, its `GenerationWorkGuard` still
/// active, and no delivery afterwards.
///
/// The budget bounds what a producer can inflate; it may not swallow the
/// continuation itself. After it, one final offer is made with the
/// terminal-cancellation claim held, so nothing can interleave with it and
/// it needs no budget of its own -- and this host accepts it. That host turn
/// is the depth-0 stack that retires everything the wake moved aside.
/// Nothing here supplies any other entry: no submission after the wake, no
/// drain request, no unregistration, no shutdown.
#[cfg(napi_runtime_os_threads)]
#[test]
fn current_thread_final_retirement_offer_outlives_a_producer_that_spends_the_budget() {
  use std::{sync::mpsc, time::Duration};

  const WAIT: Duration = Duration::from_secs(5);
  /// Every delivery the budget can pay for, and not one more: the producer's
  /// last runnable is queued inside the last of them and it then goes
  /// quiescent.
  const BUDGETED_DELIVERIES: usize =
    2 + 2 * CurrentThreadExecutor::REJECTED_WORK_RETIREMENT_ATTEMPTS;

  let (done_tx, done_rx) = mpsc::channel();
  std::thread::spawn(move || {
    struct DropFlag(Arc<AtomicBool>);
    impl Drop for DropFlag {
      fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
      }
    }

    let registry = &*CURRENT_THREAD_FINAL_RETIREMENT_OFFER_TASK_DRIVERS;
    {
      let state = registry
        .state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
      assert!(state.entries.is_empty());
      assert!(state.dispatches.is_empty());
    }
    let driver = Arc::new(SustainedProducerCurrentThreadTaskDriver::new(registry));
    let registration = registry.register(Arc::clone(&driver) as Arc<dyn CurrentThreadTaskDriver>);
    let metrics = Arc::new(RuntimeMetrics::default());
    let executor = Arc::new(CurrentThreadExecutor::with_task_dispatch_registry(
      Arc::clone(&metrics),
      dispatch_final_retirement_offer_current_thread_tasks,
      registry,
    ));
    let backend =
      RuntimeBackend::from_executor(RuntimeExecutor::CurrentThread(Arc::clone(&executor)));

    let service = |index: usize| {
      let delivery = driver.deliveries()[index];
      let dispatch = registry
        .claim_delivery(delivery.capability())
        .expect("the accepted delivery must be claimable");
      let mut host_turn = executor
        .try_admit_host_turn(dispatch)
        .expect("the claimed delivery must be admitted");
      registry.mark_serviced(dispatch);
      host_turn.drive();
      drop(host_turn);
      let completion = registry.finish_delivery(delivery, false);
      assert!(completion.failed_dispatches.is_empty());
      assert!(!completion.redispatch);
    };

    let dropped = Arc::new(AtomicBool::new(false));
    let flag = DropFlag(Arc::clone(&dropped));
    let (tx, rx) = futures::channel::oneshot::channel::<()>();
    let shared = rx.map(|_| ()).boxed().shared();
    let shared_for_b = shared.clone();
    let work_registration = backend
      .work
      .try_register_async()
      .expect("the backend must accept work");
    let task_b = spawn_registered(
      &backend,
      Arc::clone(&metrics),
      async move {
        let _flag = flag;
        shared_for_b.await;
      },
      work_registration,
    );
    service(0);
    assert_eq!(metrics.queued_runnables.load(Ordering::Relaxed), 0);
    assert_eq!(backend.work.state.lock().unwrap().active, 1);

    let (queue_one_tx, queue_one_rx) = mpsc::channel::<()>();
    let (queued_tx, queued_rx) = mpsc::channel::<()>();
    let producer_executor = Arc::clone(&executor);
    let producer = std::thread::spawn(move || {
      let mut submissions = 0usize;
      while queue_one_rx.recv().is_ok() {
        let scheduler = Arc::clone(&producer_executor);
        let (runnable, task) = async_task::spawn(std::future::pending::<()>(), move |runnable| {
          scheduler.schedule(runnable);
        });
        task.detach();
        producer_executor.schedule(runnable);
        submissions += 1;
        if queued_tx.send(()).is_err() {
          break;
        }
      }
      submissions
    });
    // The producer feeds exactly the deliveries the budget can pay for, and
    // the host refuses exactly those: it is healthy from the next one.
    driver.arm_producer(BUDGETED_DELIVERIES, queue_one_tx, queued_rx);
    driver
      .fail_budget
      .store(BUDGETED_DELIVERIES, Ordering::SeqCst);

    let before = driver.deliveries().len();
    tx.send(()).expect("B must still hold its Shared clone");
    let during_wake = driver.deliveries().len() - before;
    let unspent = driver.disarm_producer();
    let submissions = producer.join().expect("the producer must not panic");

    assert_eq!(
      during_wake,
      BUDGETED_DELIVERIES + 1,
      "the budget must be followed by the one offer a producer cannot \
       inflate; without it the wake stops after {BUDGETED_DELIVERIES} \
       deliveries and never asks the host that would have accepted"
    );
    assert_eq!(
      submissions, BUDGETED_DELIVERIES,
      "the producer must have queued a runnable during every budgeted \
       publication and gone quiescent before the final offer"
    );
    assert_eq!(
      unspent, 0,
      "the producer must have run dry exactly as the budget ran out"
    );
    assert_eq!(
      driver.fail_budget.load(Ordering::SeqCst),
      0,
      "the host must have refused every budgeted delivery and no more"
    );
    assert!(
      !executor.cancelling_failed_dispatch.load(Ordering::Acquire),
      "the final offer must reopen the executor before the waker returns"
    );
    assert!(
      executor.has_rejected_work(),
      "nothing may be dropped on the waker's stack"
    );
    assert_ne!(
      executor.dispatch_pending.load(Ordering::Acquire),
      0,
      "the wake must leave a dispatch outstanding: that accepted delivery is \
       the continuation the parked work has"
    );
    let mut task_b = Box::pin(task_b);
    assert!(poll_ready_within(&mut task_b, Duration::ZERO).is_none());
    assert!(!dropped.load(Ordering::SeqCst));
    assert_eq!(backend.work.state.lock().unwrap().active, 1);

    // The ONLY continuation: the host serves the final offer. No submission,
    // no drain request, no unregistration, no shutdown.
    service(driver.deliveries().len() - 1);
    assert!(
      !executor.has_rejected_work(),
      "that host turn is a depth-0 stack and must retire everything the wake \
       moved aside"
    );
    assert!(
      poll_ready_within(&mut task_b, WAIT)
        .expect("the final offer's host turn must cancel B")
        .is_err()
    );
    assert!(
      dropped.load(Ordering::SeqCst),
      "B's future must be destroyed, on the host's stack and not the waker's"
    );
    assert_eq!(metrics.queued_runnables.load(Ordering::Relaxed), 0);
    assert_eq!(
      backend.work.state.lock().unwrap().active,
      0,
      "no GenerationWorkGuard may outlive the retirement"
    );
    drop(shared);

    registry.unregister(registration);
    let state = registry
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    assert!(state.entries.is_empty());
    assert!(state.dispatches.is_empty());
    done_tx.send(()).unwrap();
  });
  done_rx.recv_timeout(WAIT).expect(
    "the retirement turns never returned, or the final offer deadlocked on the waker's stack",
  );
}

/// Regression test for the turn a REFUSED offer owes, with no producer at
/// all.
///
/// Until this commit the turns were driven by a thread-local flag that only
/// a NESTED terminal transition set. An offer the host simply refused with
/// an empty queue reserves no replacement, so it reached no transition and
/// set no flag, and the owner frame returned after a single offer with seven
/// attempts unspent -- the same stranded state the budget's exhaustion
/// leaves, reached with nothing racing at all. Measured before: 3 deliveries
/// during the wake, `dispatch_pending` 0, B parked in `queue.rejected` with
/// its guard held, and a host that was healthy for its very next delivery
/// never asked for one.
///
/// What a turn owes is executor state, not a message: work parked and no
/// dispatch outstanding. Reading that instead of a flag makes both routes
/// one route, and this host -- which refuses the wake's publication, its
/// replacement and the first offer, and accepts the second -- is served.
#[cfg(napi_runtime_os_threads)]
#[test]
fn current_thread_rejected_work_retirement_offers_again_when_the_host_refuses() {
  use std::{sync::mpsc, time::Duration};

  const WAIT: Duration = Duration::from_secs(5);
  let (done_tx, done_rx) = mpsc::channel();
  std::thread::spawn(move || {
    struct DropFlag(Arc<AtomicBool>);
    impl Drop for DropFlag {
      fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
      }
    }

    let registry = &*CURRENT_THREAD_RETIREMENT_RETRY_TASK_DRIVERS;
    {
      let state = registry
        .state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
      assert!(state.entries.is_empty());
      assert!(state.dispatches.is_empty());
    }
    let driver = Arc::new(BoundedFailureCurrentThreadTaskDriver::new(registry));
    let registration = registry.register(Arc::clone(&driver) as Arc<dyn CurrentThreadTaskDriver>);
    let metrics = Arc::new(RuntimeMetrics::default());
    let executor = Arc::new(CurrentThreadExecutor::with_task_dispatch_registry(
      Arc::clone(&metrics),
      dispatch_retirement_retry_current_thread_tasks,
      registry,
    ));
    let backend =
      RuntimeBackend::from_executor(RuntimeExecutor::CurrentThread(Arc::clone(&executor)));

    let service = |index: usize| {
      let delivery = driver.deliveries()[index];
      let dispatch = registry
        .claim_delivery(delivery.capability())
        .expect("the accepted delivery must be claimable");
      let mut host_turn = executor
        .try_admit_host_turn(dispatch)
        .expect("the claimed delivery must be admitted");
      registry.mark_serviced(dispatch);
      host_turn.drive();
      drop(host_turn);
      let completion = registry.finish_delivery(delivery, false);
      assert!(completion.failed_dispatches.is_empty());
      assert!(!completion.redispatch);
    };

    let dropped = Arc::new(AtomicBool::new(false));
    let flag = DropFlag(Arc::clone(&dropped));
    let (tx, rx) = futures::channel::oneshot::channel::<()>();
    let shared = rx.map(|_| ()).boxed().shared();
    let shared_for_b = shared.clone();
    let work_registration = backend
      .work
      .try_register_async()
      .expect("the backend must accept work");
    let task_b = spawn_registered(
      &backend,
      Arc::clone(&metrics),
      async move {
        let _flag = flag;
        shared_for_b.await;
      },
      work_registration,
    );
    service(0);
    assert_eq!(metrics.queued_runnables.load(Ordering::Relaxed), 0);
    assert_eq!(backend.work.state.lock().unwrap().active, 1);

    // The wake's publication, its one replacement, and the first retirement
    // offer are lost. The host is healthy from the second offer on, and no
    // producer ever runs: every offer after the first is refused with an
    // empty queue, which reserves no replacement and reaches no transition.
    let before = driver.deliveries().len();
    driver.fail_budget.store(3, Ordering::SeqCst);
    tx.send(()).expect("B must still hold its Shared clone");
    let during_wake = driver.deliveries().len() - before;

    assert_eq!(
      during_wake, 4,
      "a refused offer owes another turn just as a nested transition does: \
       work is parked and no dispatch is outstanding"
    );
    assert_ne!(
      executor.dispatch_pending.load(Ordering::Acquire),
      0,
      "the accepted second offer is the continuation the parked work has"
    );
    assert!(executor.has_rejected_work());
    assert_eq!(metrics.queued_runnables.load(Ordering::Relaxed), 0);
    let mut task_b = Box::pin(task_b);
    assert!(poll_ready_within(&mut task_b, Duration::ZERO).is_none());
    assert!(!dropped.load(Ordering::SeqCst));

    // The ONLY continuation: the host serves the offer it accepted.
    service(driver.deliveries().len() - 1);
    assert!(!executor.has_rejected_work());
    assert!(
      poll_ready_within(&mut task_b, WAIT)
        .expect("the accepted offer's host turn must cancel B")
        .is_err()
    );
    assert!(dropped.load(Ordering::SeqCst));
    assert_eq!(metrics.queued_runnables.load(Ordering::Relaxed), 0);
    assert_eq!(backend.work.state.lock().unwrap().active, 0);
    drop(shared);

    registry.unregister(registration);
    let state = registry
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    assert!(state.entries.is_empty());
    assert!(state.dispatches.is_empty());
    done_tx.send(()).unwrap();
  });
  done_rx
    .recv_timeout(WAIT)
    .expect("a refused retirement offer left B stranded with a healthy host");
}

/// Regression test for the continuation the FINAL offer owes when the host
/// services it from inside `dispatch`.
///
/// `6cfe2002` makes one last offer after the attempt budget with the
/// terminal-cancellation claim held, so nothing can inflate it, and then
/// reopens and returns. A driver may claim, drive and acknowledge a delivery
/// inside `dispatch` -- the registry supports that synchronous completion,
/// and `RacingTaskDriver` in this module drives one inline -- and such a turn
/// on THIS offer can do nothing at all:
/// `retire_rejected_work_off_waker_stack` returns at nonzero schedule depth,
/// and `take_runnable` returns `None` while `cancelling_failed_dispatch` is
/// held. It only consumes `dispatch_pending`. The offer then returned with
/// the executor reopened, no dispatch outstanding and `queue.rejected` still
/// holding B. Measured before this commit: 11 deliveries during the wake,
/// `dispatch_pending` 0, `queued_runnables` 0, B's `JoinHandle` pending, its
/// future never dropped, its `GenerationWorkGuard` still active -- and not
/// one delivery afterwards, with the driver registered and healthy.
///
/// An offer the host ACCEPTED but could not act on leaves exactly the state
/// a refused one leaves, and the invariant is the one this branch already
/// reads off the executor: while work is parked in `queue.rejected` and no
/// dispatch is outstanding, this stack still owes a continuation. So the
/// offer reports whether the host accepted it, and an accepted offer whose
/// dispatch was consumed is followed by ONE ordinary publication -- the
/// executor is open again, so that is the path `5857092f` reopened it for.
/// It is one publication and not a loop, and a nested terminal transition
/// inside it finds `CURRENT_THREAD_RETIRING_REJECTED_WORK` held and
/// publishes nothing.
///
/// Nothing here supplies any other entry: no submission after the wake, no
/// drain request, no unregistration, no shutdown.
#[cfg(napi_runtime_os_threads)]
#[test]
fn current_thread_final_retirement_offer_serviced_inside_dispatch_leaves_a_continuation() {
  use std::{sync::mpsc, time::Duration};

  const WAIT: Duration = Duration::from_secs(5);
  /// The wake's publication, its one replacement, and every budgeted turn.
  const REFUSED_DELIVERIES: usize = 2 + CurrentThreadExecutor::REJECTED_WORK_RETIREMENT_ATTEMPTS;

  let (done_tx, done_rx) = mpsc::channel();
  std::thread::spawn(move || {
    struct DropFlag(Arc<AtomicBool>);
    impl Drop for DropFlag {
      fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
      }
    }

    let registry = &*CURRENT_THREAD_INLINE_FINAL_OFFER_TASK_DRIVERS;
    {
      let state = registry
        .state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
      assert!(state.entries.is_empty());
      assert!(state.dispatches.is_empty());
    }
    let driver = Arc::new(BoundedFailureCurrentThreadTaskDriver::new(registry));
    let registration = registry.register(Arc::clone(&driver) as Arc<dyn CurrentThreadTaskDriver>);
    let metrics = Arc::new(RuntimeMetrics::default());
    let executor = Arc::new(CurrentThreadExecutor::with_task_dispatch_registry(
      Arc::clone(&metrics),
      dispatch_inline_final_offer_current_thread_tasks,
      registry,
    ));
    let backend =
      RuntimeBackend::from_executor(RuntimeExecutor::CurrentThread(Arc::clone(&executor)));

    let service = |index: usize| {
      let delivery = driver.deliveries()[index];
      let dispatch = registry
        .claim_delivery(delivery.capability())
        .expect("the accepted delivery must be claimable");
      let mut host_turn = executor
        .try_admit_host_turn(dispatch)
        .expect("the claimed delivery must be admitted");
      registry.mark_serviced(dispatch);
      host_turn.drive();
      drop(host_turn);
      let completion = registry.finish_delivery(delivery, false);
      assert!(completion.failed_dispatches.is_empty());
      assert!(!completion.redispatch);
    };

    let dropped = Arc::new(AtomicBool::new(false));
    let flag = DropFlag(Arc::clone(&dropped));
    let (tx, rx) = futures::channel::oneshot::channel::<()>();
    let shared = rx.map(|_| ()).boxed().shared();
    let shared_for_b = shared.clone();
    let work_registration = backend
      .work
      .try_register_async()
      .expect("the backend must accept work");
    let task_b = spawn_registered(
      &backend,
      Arc::clone(&metrics),
      async move {
        let _flag = flag;
        shared_for_b.await;
      },
      work_registration,
    );
    service(0);
    assert_eq!(metrics.queued_runnables.load(Ordering::Relaxed), 0);
    assert_eq!(backend.work.state.lock().unwrap().active, 1);

    // The wake's publication, its one replacement and every budgeted turn
    // are refused. The delivery right after them is the final offer, and the
    // host claims, drives and acknowledges THAT one from inside `dispatch`:
    // on the waker's stack, with the terminal-cancellation claim held.
    let before = driver.deliveries().len();
    let serviced_inline = Arc::new(AtomicBool::new(false));
    {
      let executor = Arc::clone(&executor);
      let hook_driver = Arc::clone(&driver);
      let serviced_inline = Arc::clone(&serviced_inline);
      driver.during_delivery(before + REFUSED_DELIVERIES, move || {
        let delivery = *hook_driver
          .deliveries()
          .last()
          .expect("the final offer must be recorded before the hook runs");
        let dispatch = registry
          .claim_delivery(delivery.capability())
          .expect("the final offer must be claimable");
        let mut host_turn = executor
          .try_admit_host_turn(dispatch)
          .expect("the claimed final offer must be admitted");
        registry.mark_serviced(dispatch);
        host_turn.drive();
        drop(host_turn);
        let completion = registry.finish_delivery(delivery, false);
        assert!(completion.failed_dispatches.is_empty());
        serviced_inline.store(true, Ordering::SeqCst);
      });
    }
    driver
      .fail_budget
      .store(REFUSED_DELIVERIES, Ordering::SeqCst);
    tx.send(()).expect("B must still hold its Shared clone");
    let during_wake = driver.deliveries().len() - before;

    assert!(
      serviced_inline.load(Ordering::SeqCst),
      "the host must have claimed, driven and acknowledged the final offer inside `dispatch`"
    );
    assert_eq!(
      during_wake,
      REFUSED_DELIVERIES + 2,
      "an accepted offer whose host turn could not act owes the same continuation a refused \
       one owes: work parked and no dispatch outstanding"
    );
    assert_ne!(
      executor.dispatch_pending.load(Ordering::Acquire),
      0,
      "the publication that follows the consumed offer is the continuation the parked work has"
    );
    assert!(executor.has_rejected_work());
    assert_eq!(metrics.queued_runnables.load(Ordering::Relaxed), 0);
    let mut task_b = Box::pin(task_b);
    assert!(poll_ready_within(&mut task_b, Duration::ZERO).is_none());
    assert!(!dropped.load(Ordering::SeqCst));

    // The ONLY continuation: the host serves it on a clean stack.
    service(driver.deliveries().len() - 1);
    assert!(!executor.has_rejected_work());
    assert!(
      poll_ready_within(&mut task_b, WAIT)
        .expect("the host turn that follows the consumed offer must cancel B")
        .is_err()
    );
    assert!(dropped.load(Ordering::SeqCst));
    assert_eq!(metrics.queued_runnables.load(Ordering::Relaxed), 0);
    assert_eq!(backend.work.state.lock().unwrap().active, 0);
    drop(shared);

    registry.unregister(registration);
    let state = registry
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    assert!(state.entries.is_empty());
    assert!(state.dispatches.is_empty());
    done_tx.send(()).unwrap();
  });
  done_rx.recv_timeout(WAIT).expect(
    "a final offer serviced inside `dispatch` left B stranded with a registered, healthy host",
  );
}

/// Regression test for the continuation an ordinary `spawn` owes itself.
/// `async-task` runs one scheduler callback for two different things: a
/// wake, which any `Waker` can raise from any stack, and the first schedule
/// of a freshly submitted task, which `spawn` makes on its caller's own
/// stack. Only the wake can arrive under a foreign lock. When the host fails
/// a submission's publication and its one replacement synchronously, the
/// terminal transition is that submission's ONLY continuation: it produced
/// no host turn, `complete_current_thread_task_delivery` has already run,
/// and nothing else will reach `retire_rejected_work`. Treating the frame as
/// a waker's parked the runnable in `queue.rejected` with the driver
/// registered and healthy again, so the `JoinHandle` stayed pending forever
/// and its `GenerationWorkGuard` stayed active. Nothing here supplies a
/// later entry: no drain request, no host turn, no unregistration, no
/// shutdown.
#[cfg(napi_runtime_os_threads)]
#[test]
fn current_thread_submission_dispatch_failure_cancels_on_the_submitter_stack() {
  use std::time::Duration;

  let registry = &*CURRENT_THREAD_SUBMISSION_FAILURE_TASK_DRIVERS;
  {
    let state = registry
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    assert!(state.entries.is_empty());
    assert!(state.dispatches.is_empty());
  }
  let driver = Arc::new(SynchronouslyFailingCurrentThreadTaskDriver::new(registry));
  let registration = registry.register(Arc::clone(&driver) as Arc<dyn CurrentThreadTaskDriver>);
  let metrics = Arc::new(RuntimeMetrics::default());
  let executor = Arc::new(CurrentThreadExecutor::with_task_dispatch_registry(
    Arc::clone(&metrics),
    dispatch_submission_failure_current_thread_tasks,
    registry,
  ));
  let backend =
    RuntimeBackend::from_executor(RuntimeExecutor::CurrentThread(Arc::clone(&executor)));

  // Every accepted delivery fails before `dispatch` returns, the way a
  // closing threadsafe function does.
  driver.fail.store(true, Ordering::SeqCst);

  let work_registration = backend
    .work
    .try_register_async()
    .expect("the backend must accept work");
  let task = spawn_registered(
    &backend,
    Arc::clone(&metrics),
    std::future::pending::<()>(),
    work_registration,
  );

  assert_eq!(
    driver.deliveries().len(),
    2,
    "the submission must publish the dispatch and exactly one replacement"
  );
  assert!(
    !executor.cancelling_failed_dispatch.load(Ordering::Acquire),
    "the terminal failure must reopen the executor"
  );
  assert!(
    !executor.has_rejected_work(),
    "a submission's own stack is not a waker's: the rejected work must be        cancelled here, because nothing else will"
  );
  assert_eq!(metrics.queued_runnables.load(Ordering::Relaxed), 0);
  assert_eq!(backend.work.state.lock().unwrap().active, 0);

  let mut task = Box::pin(task);
  assert_eq!(
    poll_ready_within(&mut task, Duration::ZERO)
      .expect("the submission must settle without any later entry")
      .unwrap_err()
      .to_string(),
    "async runtime stopped before the task completed",
    "terminal host failure must settle the submitted operation as cancelled"
  );

  registry.unregister(registration);
  let state = registry
    .state
    .lock()
    .unwrap_or_else(std::sync::PoisonError::into_inner);
  assert!(state.entries.is_empty());
  assert!(state.dispatches.is_empty());
}
