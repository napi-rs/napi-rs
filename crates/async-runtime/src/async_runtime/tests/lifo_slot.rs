use super::*;

#[cfg(napi_runtime_os_threads)]
#[test]
fn lifo_slot_same_worker_schedule_runs_before_older_fifo_work() {
  // LIFO locality invariant: a runnable scheduled from a pool worker of the SAME
  // executor lands in that worker's LIFO slot (no FIFO push, no wake) and is
  // run by the next drain/run_one iteration BEFORE older shared-FIFO work.
  let options = RuntimeOptions {
    flavor: RuntimeFlavor::MultiThread,
    worker_threads: 2,
    max_blocking_tasks: 2,
    thread_name_prefix: "lifo-order".to_string(),
    park_deadline: None,
    drain_linger: DEFAULT_DRAIN_LINGER,
  };
  let executor =
    Arc::new(MultiThreadExecutor::new(&options, Arc::new(RuntimeMetrics::default())).unwrap());
  let order = Arc::new(Mutex::new(Vec::<&'static str>::new()));

  // Older work, pushed RAW onto the FIFO (so no drainer is spawned that
  // could race the manual `run_one` calls below).
  let old_order = Arc::clone(&order);
  let sched = Arc::clone(&executor);
  let (old_runnable, old_task) = async_task::spawn(
    async move {
      old_order.lock().unwrap().push("old");
    },
    move |r| sched.schedule(r),
  );
  executor.metrics.runnable_scheduled(); // keep the raw push's accounting balanced
  executor.push_fifo_raw(old_runnable);
  old_task.detach();

  // Simulate being on this executor's pool worker: the schedule below must
  // take the slot path (which never touches the FIFO nor spawns a drainer).
  let _on_pool = OnPoolWorkerGuard::enter(executor.id);
  let new_order = Arc::clone(&order);
  let sched = Arc::clone(&executor);
  let (new_runnable, new_task) = async_task::spawn(
    async move {
      new_order.lock().unwrap().push("new");
    },
    move |r| sched.schedule(r),
  );
  executor.schedule(new_runnable);
  new_task.detach();
  assert_eq!(
    executor.injector.len(),
    1,
    "the slot-path schedule must not push to the shared FIFO"
  );

  assert!(executor.run_one(), "run_one must pop the slot first");
  assert!(executor.run_one(), "run_one must then pop the FIFO");
  assert!(!executor.run_one(), "no work must remain");
  assert_eq!(
    *order.lock().unwrap(),
    vec!["new", "old"],
    "the slot runnable (newest) must run before older FIFO work"
  );
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn drain_fifo_runnable_does_not_inherit_blocking_owner() {
  let options = RuntimeOptions {
    flavor: RuntimeFlavor::MultiThread,
    worker_threads: 2,
    max_blocking_tasks: 1,
    thread_name_prefix: "fifo-owner".to_string(),
    park_deadline: None,
    drain_linger: DEFAULT_DRAIN_LINGER,
  };
  let executor =
    Arc::new(MultiThreadExecutor::new(&options, Arc::new(RuntimeMetrics::default())).unwrap());
  let observed_owner = Arc::new(Mutex::new(None));
  let observed = Arc::clone(&observed_owner);
  let (runnable, task) = async_task::spawn(
    async move {
      *observed.lock().unwrap() = Some(BLOCKING_OWNER.with(std::cell::Cell::get));
    },
    |_| {},
  );
  task.detach();
  executor.metrics.runnable_scheduled();
  executor.push_fifo_raw(runnable);
  executor.active_drainers.store(1, Ordering::Release);

  let owner = executor.fresh_owner_token();
  let _owner_guard = BlockingOwnerGuard::enter(Some(owner));
  Arc::clone(&executor).drain();

  assert_eq!(
    *observed_owner.lock().unwrap(),
    Some(None),
    "FIFO runnables must not borrow a blocking closure's over-cap privilege"
  );
  assert_eq!(
    BLOCKING_OWNER.with(std::cell::Cell::get),
    Some(owner),
    "the ambient blocking owner must be restored after the runnable"
  );
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn lifo_slot_drain_runs_slot_before_older_fifo_work() {
  // Drain integration: with one worker, task P scheduling
  // child C mid-drain must see C run IMMEDIATELY after P (via the slot),
  // jumping ahead of the older queued T1/T2.
  use std::sync::mpsc;
  use std::time::Duration;

  let (done_tx, done_rx) = mpsc::channel();
  let runner = std::thread::spawn(move || {
    let options = RuntimeOptions {
      flavor: RuntimeFlavor::MultiThread,
      worker_threads: 1,
      max_blocking_tasks: 1,
      thread_name_prefix: "lifo-drain".to_string(),
      park_deadline: None,
      drain_linger: DEFAULT_DRAIN_LINGER,
    };
    let executor =
      Arc::new(MultiThreadExecutor::new(&options, Arc::new(RuntimeMetrics::default())).unwrap());
    let order = Arc::new(Mutex::new(Vec::<&'static str>::new()));

    let p_exec = Arc::clone(&executor);
    let p_order = Arc::clone(&order);
    let p_body = async move {
      p_order.lock().unwrap().push("P");
      // Scheduled from the pool worker mid-drain: must land in the slot.
      let c_order = Arc::clone(&p_order);
      let sched = Arc::clone(&p_exec);
      let (c_runnable, c_task) = async_task::spawn(
        async move {
          c_order.lock().unwrap().push("C");
        },
        move |r| sched.schedule(r),
      );
      p_exec.schedule(c_runnable);
      c_task.detach();
    };

    // Push P, T1, T2 RAW (deterministic FIFO order, exactly one drainer),
    // mirroring the `runnable_scheduled` accounting a real schedule does so
    // the queued-runnables counter stays balanced.
    let mut tasks = Vec::new();
    let sched = Arc::clone(&executor);
    let (p_runnable, p_task) = async_task::spawn(p_body, move |r| sched.schedule(r));
    executor.metrics.runnable_scheduled();
    executor.push_fifo_raw(p_runnable);
    tasks.push(p_task);
    for name in ["T1", "T2"] {
      let t_order = Arc::clone(&order);
      let sched = Arc::clone(&executor);
      let (t_runnable, t_task) = async_task::spawn(
        async move {
          t_order.lock().unwrap().push(name);
        },
        move |r| sched.schedule(r),
      );
      executor.metrics.runnable_scheduled();
      executor.push_fifo_raw(t_runnable);
      tasks.push(t_task);
    }
    executor.ensure_drainer();

    for task in tasks {
      futures::executor::block_on(task);
    }
    wait_until("the detached child C ran", || {
      order.lock().unwrap().len() == 4
    });
    assert_eq!(
      *order.lock().unwrap(),
      vec!["P", "C", "T1", "T2"],
      "the slot child C must run right after its scheduler P, ahead of older FIFO work"
    );
    let _ = done_tx.send(());
  });

  match done_rx.recv_timeout(Duration::from_secs(10)) {
    Ok(()) => runner.join().unwrap(),
    Err(error) => panic!("LIFO drain-order test did not complete ({error})"),
  }
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn lifo_slot_displaced_occupant_falls_back_to_fifo() {
  // Single-slot displacement invariant: two same-executor schedules from one worker -- the
  // NEWEST takes the slot; the displaced occupant must land on the shared
  // FIFO (with a wake), never be dropped. `active_drainers` is saturated so
  // the displacement wake cannot spawn a real drainer racing the manual
  // `run_one` calls.
  let options = RuntimeOptions {
    flavor: RuntimeFlavor::MultiThread,
    worker_threads: 2,
    max_blocking_tasks: 2,
    thread_name_prefix: "lifo-displace".to_string(),
    park_deadline: None,
    drain_linger: DEFAULT_DRAIN_LINGER,
  };
  let executor =
    Arc::new(MultiThreadExecutor::new(&options, Arc::new(RuntimeMetrics::default())).unwrap());
  executor
    .active_drainers
    .store(executor.max_drainers, Ordering::SeqCst);
  let order = Arc::new(Mutex::new(Vec::<&'static str>::new()));

  let _on_pool = OnPoolWorkerGuard::enter(executor.id);
  for name in ["a", "b"] {
    let n_order = Arc::clone(&order);
    let sched = Arc::clone(&executor);
    let (runnable, task) = async_task::spawn(
      async move {
        n_order.lock().unwrap().push(name);
      },
      move |r| sched.schedule(r),
    );
    executor.schedule(runnable);
    task.detach();
  }
  assert_eq!(
    executor.injector.len(),
    1,
    "the displaced occupant (a) must have been pushed to the shared FIFO"
  );

  assert!(executor.run_one(), "run_one must pop the slot (b) first");
  assert!(
    executor.run_one(),
    "run_one must then pop the displaced (a) from the FIFO"
  );
  assert!(!executor.run_one(), "no work must remain");
  assert_eq!(
    *order.lock().unwrap(),
    vec!["b", "a"],
    "the newest schedule must win the slot; the displaced one must survive via the FIFO"
  );
  executor.active_drainers.store(0, Ordering::SeqCst);
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn lifo_slot_is_executor_scoped() {
  // Executor-scoping invariant: the slot is tagged with the executor id (mirroring the
  // ON_POOL_WORKER / BlockingOwnerToken scoping). A worker of executor A
  // scheduling onto executor B must bypass the slot (B's FIFO); and with
  // A's runnable IN the slot, B must neither pop nor displace it.
  let options = RuntimeOptions {
    flavor: RuntimeFlavor::MultiThread,
    worker_threads: 2,
    max_blocking_tasks: 2,
    thread_name_prefix: "lifo-scope".to_string(),
    park_deadline: None,
    drain_linger: DEFAULT_DRAIN_LINGER,
  };
  let exec1 =
    Arc::new(MultiThreadExecutor::new(&options, Arc::new(RuntimeMetrics::default())).unwrap());
  let exec2 =
    Arc::new(MultiThreadExecutor::new(&options, Arc::new(RuntimeMetrics::default())).unwrap());
  assert_ne!(exec1.id, exec2.id, "executors must get distinct ids");
  exec1
    .active_drainers
    .store(exec1.max_drainers, Ordering::SeqCst);
  exec2
    .active_drainers
    .store(exec2.max_drainers, Ordering::SeqCst);
  let order = Arc::new(Mutex::new(Vec::<&'static str>::new()));

  // As exec1's worker: r1 goes to the slot, tagged exec1.
  let _on_pool1 = OnPoolWorkerGuard::enter(exec1.id);
  let r1_order = Arc::clone(&order);
  let sched = Arc::clone(&exec1);
  let (r1, t1) = async_task::spawn(
    async move {
      r1_order.lock().unwrap().push("one");
    },
    move |r| sched.schedule(r),
  );
  exec1.schedule(r1);
  t1.detach();
  assert!(
    exec1.injector.is_empty(),
    "r1 must sit in the slot, not exec1's FIFO"
  );

  {
    // Nested: now act as exec2's worker while exec1's runnable occupies the
    // slot. exec2 must not displace the foreign entry; r2 goes to its FIFO.
    let _on_pool2 = OnPoolWorkerGuard::enter(exec2.id);
    let r2_order = Arc::clone(&order);
    let sched = Arc::clone(&exec2);
    let (r2, t2) = async_task::spawn(
      async move {
        r2_order.lock().unwrap().push("two");
      },
      move |r| sched.schedule(r),
    );
    exec2.schedule(r2);
    t2.detach();
    assert_eq!(
      exec2.injector.len(),
      1,
      "a foreign-occupied slot must route exec2's schedule to exec2's FIFO"
    );
    assert!(
      exec2.pop_lifo_slot().is_none(),
      "exec2 must not pop exec1's slot entry (executor-scoped pop)"
    );
    assert!(exec2.run_one(), "exec2 must drive r2 from its own FIFO");
  }

  // Back as exec1's worker: its slot entry is intact and runnable.
  assert!(
    exec1.run_one(),
    "exec1's slot entry must have survived the foreign activity"
  );
  assert_eq!(*order.lock().unwrap(), vec!["two", "one"]);
  exec1.active_drainers.store(0, Ordering::SeqCst);
  exec2.active_drainers.store(0, Ordering::SeqCst);
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn lifo_slot_flushed_on_budget_exhaustion_completes_long_chains() {
  // LIFO chain flush invariant: a 200-link chain in which each task schedules the
  // next FROM the pool worker (every link lands in the slot) crosses
  // multiple RUNNABLE_BUDGET windows. At each exhaustion the slot MUST be
  // flushed to the FIFO before `finish_draining` (so its re-check sees the
  // runnable and re-arms a drainer); a missing flush strands the chain at
  // the first budget boundary (lost task + queued_runnables leak).
  use std::sync::mpsc;
  use std::time::Duration;

  const CHAIN: u64 = 200; // > RUNNABLE_BUDGET (64)

  fn spawn_link(
    executor: &Arc<MultiThreadExecutor>,
    remaining: u64,
    counter: Arc<AtomicU64>,
    done: mpsc::Sender<()>,
  ) {
    let body_exec = Arc::clone(executor);
    let body = async move {
      counter.fetch_add(1, Ordering::SeqCst);
      if remaining > 0 {
        spawn_link(&body_exec, remaining - 1, counter, done);
      } else {
        done.send(()).unwrap();
      }
    };
    let sched = Arc::clone(executor);
    let (runnable, task) = async_task::spawn(body, move |r| sched.schedule(r));
    executor.schedule(runnable);
    task.detach();
  }

  let (done_tx, done_rx) = mpsc::channel();
  let runner = std::thread::spawn(move || {
    let metrics = Arc::new(RuntimeMetrics::default());
    let options = RuntimeOptions {
      flavor: RuntimeFlavor::MultiThread,
      worker_threads: 1,
      max_blocking_tasks: 1,
      thread_name_prefix: "lifo-budget".to_string(),
      park_deadline: None,
      drain_linger: DEFAULT_DRAIN_LINGER,
    };
    let executor = Arc::new(MultiThreadExecutor::new(&options, Arc::clone(&metrics)).unwrap());

    let counter = Arc::new(AtomicU64::new(0));
    let (chain_tx, chain_rx) = mpsc::channel();
    spawn_link(&executor, CHAIN - 1, Arc::clone(&counter), chain_tx);

    chain_rx
      .recv_timeout(Duration::from_secs(10))
      .expect("the slot chain stalled at a budget boundary: slot not flushed on drain exit");
    assert_eq!(
      counter.load(Ordering::SeqCst),
      CHAIN,
      "every chain link must have run"
    );
    wait_until("runnable counters settle to zero (no slot leak)", || {
      metrics.queued_runnables.load(Ordering::Relaxed) == 0
        && metrics.active_runnables.load(Ordering::Relaxed) == 0
    });
    let _ = done_tx.send(());
  });

  match done_rx.recv_timeout(Duration::from_secs(15)) {
    Ok(()) => runner.join().unwrap(),
    Err(error) => panic!("LIFO budget-flush chain test did not complete ({error})"),
  }
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn lifo_slot_flush_moves_slot_runnable_to_shared_fifo() {
  // Direct flush primitive test: pin the flush behavior used at drain
  // exits, before cooperative parks and by the unwind guard -- a
  // slot-resident runnable moves to the shared FIFO with its task still
  // completable, never dropped. (The pre-park call is defensive: `run_one`
  // pops the slot before any park is reachable, so this primitive is its
  // only observable seam.)
  let options = RuntimeOptions {
    flavor: RuntimeFlavor::MultiThread,
    worker_threads: 2,
    max_blocking_tasks: 2,
    thread_name_prefix: "lifo-flush".to_string(),
    park_deadline: None,
    drain_linger: DEFAULT_DRAIN_LINGER,
  };
  let executor =
    Arc::new(MultiThreadExecutor::new(&options, Arc::new(RuntimeMetrics::default())).unwrap());
  executor
    .active_drainers
    .store(executor.max_drainers, Ordering::SeqCst);
  let ran = Arc::new(AtomicBool::new(false));

  let _on_pool = OnPoolWorkerGuard::enter(executor.id);
  let ran_flag = Arc::clone(&ran);
  let sched = Arc::clone(&executor);
  let (runnable, task) = async_task::spawn(
    async move {
      ran_flag.store(true, Ordering::SeqCst);
    },
    move |r| sched.schedule(r),
  );
  executor.schedule(runnable);
  task.detach();
  assert!(
    executor.injector.is_empty(),
    "the runnable must start in the slot"
  );

  executor.flush_lifo_slot();
  assert!(
    executor.pop_lifo_slot().is_none(),
    "the slot must be empty after a flush"
  );
  assert_eq!(
    executor.injector.len(),
    1,
    "the flushed runnable must be on the shared FIFO"
  );
  assert!(executor.run_one(), "the flushed runnable must still run");
  assert!(
    ran.load(Ordering::SeqCst),
    "the flushed task must complete, not be dropped"
  );
  executor.active_drainers.store(0, Ordering::SeqCst);
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn lifo_slot_runnable_does_not_inherit_blocking_owner() {
  // Blocking-owner isolation must cover the LIFO slot path: a runnable
  // popped from the slot runs with BLOCKING_OWNER cleared, so it cannot
  // borrow the driving owner frame's over-cap privilege; the ambient owner
  // is restored afterwards.
  let options = RuntimeOptions {
    flavor: RuntimeFlavor::MultiThread,
    worker_threads: 2,
    max_blocking_tasks: 2,
    thread_name_prefix: "lifo-owner".to_string(),
    park_deadline: None,
    drain_linger: DEFAULT_DRAIN_LINGER,
  };
  let executor =
    Arc::new(MultiThreadExecutor::new(&options, Arc::new(RuntimeMetrics::default())).unwrap());
  let observed = Arc::new(Mutex::new(None::<Option<BlockingOwnerToken>>));

  let _on_pool = OnPoolWorkerGuard::enter(executor.id);

  // Install the slot entry from RUNNABLE context (no ambient owner), the
  // only context that may use the slot because schedules issued under an
  // owner frame are diverted to the shared FIFO.
  let observed_slot = Arc::clone(&observed);
  let sched = Arc::clone(&executor);
  let (runnable, task) = async_task::spawn(
    async move {
      *observed_slot.lock().unwrap() = Some(BLOCKING_OWNER.with(std::cell::Cell::get));
    },
    move |r| sched.schedule(r),
  );
  executor.schedule(runnable);
  task.detach();
  assert!(
    executor.injector.is_empty(),
    "the runnable must sit in the slot"
  );

  // The POP can still happen while an owner frame is ambient (a cooperative
  // `block_on` entered from a blocking closure drives `run_one` with the
  // closure's token on the stack); the slot branch must clear it.
  let token = executor.fresh_owner_token();
  let _owner = BlockingOwnerGuard::enter(Some(token));
  assert!(executor.run_one(), "the slot runnable must run");
  assert_eq!(
    *observed.lock().unwrap(),
    Some(None),
    "a slot runnable must observe a CLEARED blocking owner"
  );
  assert_eq!(
    BLOCKING_OWNER.with(std::cell::Cell::get),
    Some(token),
    "the ambient owner frame must be restored after the slot runnable"
  );
}

// Shared ping-pong probe for the LIFO fairness tests: two tasks that wake
// each other on every poll. Scheduled from a pool worker, each wake lands in
// that worker's LIFO slot, keeping the slot hot indefinitely. A task
// finishes when `stop` is raised (or `stop_after` polls happened), releasing
// its partner's stored waker so both complete.
#[cfg(napi_runtime_os_threads)]
struct PingPongShared {
  count: AtomicU64,
  stop: AtomicBool,
  stop_after: u64,
  wakers: Mutex<[Option<std::task::Waker>; 2]>,
}

#[cfg(napi_runtime_os_threads)]
struct PingPong {
  shared: Arc<PingPongShared>,
  me: usize,
}

#[cfg(napi_runtime_os_threads)]
impl Future for PingPong {
  type Output = ();
  fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
    let shared = &self.shared;
    let polls = shared.count.fetch_add(1, Ordering::SeqCst);
    if shared.stop.load(Ordering::SeqCst) || polls >= shared.stop_after {
      let partner = shared.wakers.lock().unwrap()[1 - self.me].take();
      if let Some(partner) = partner {
        partner.wake();
      }
      return Poll::Ready(());
    }
    let mut wakers = shared.wakers.lock().unwrap();
    wakers[self.me] = Some(cx.waker().clone());
    if let Some(partner) = wakers[1 - self.me].take() {
      drop(wakers);
      partner.wake();
    }
    Poll::Pending
  }
}

#[cfg(napi_runtime_os_threads)]
fn spawn_ping_pong_pair(
  executor: &Arc<MultiThreadExecutor>,
  shared: &Arc<PingPongShared>,
) -> Vec<Task<()>> {
  let mut tasks = Vec::new();
  for me in 0..2 {
    let sched = Arc::clone(executor);
    let (runnable, task) = async_task::spawn(
      PingPong {
        shared: Arc::clone(shared),
        me,
      },
      move |r| sched.schedule(r),
    );
    executor.schedule(runnable);
    tasks.push(task);
  }
  tasks
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn lifo_slot_ping_pong_does_not_starve_queued_fifo_task() {
  // LIFO streak-cap invariant: slot pops share `drain`'s RUNNABLE_BUDGET, so
  // a hot wake/await pair holds a worker for at most one budget window
  // before the slot is flushed and the FIFO gets its turn. With ONE worker,
  // a third task queued behind an unbounded ping-pong pair must still run;
  // if slot pops bypassed the budget the drain would never exit and T3
  // would starve forever (caught by the bounded timeout).
  use std::sync::mpsc;
  use std::time::Duration;

  let (done_tx, done_rx) = mpsc::channel();
  let runner = std::thread::spawn(move || {
    let options = RuntimeOptions {
      flavor: RuntimeFlavor::MultiThread,
      worker_threads: 1,
      max_blocking_tasks: 0,
      thread_name_prefix: "lifo-streak".to_string(),
      park_deadline: None,
      drain_linger: DEFAULT_DRAIN_LINGER,
    };
    let executor =
      Arc::new(MultiThreadExecutor::new(&options, Arc::new(RuntimeMetrics::default())).unwrap());

    let shared = Arc::new(PingPongShared {
      count: AtomicU64::new(0),
      stop: AtomicBool::new(false),
      stop_after: u64::MAX,
      wakers: Mutex::new([None, None]),
    });
    let pair = spawn_ping_pong_pair(&executor, &shared);

    // T3: queued on the shared FIFO behind the hot pair.
    let (t3_tx, t3_rx) = mpsc::channel::<()>();
    let sched = Arc::clone(&executor);
    let (t3_runnable, t3_task) = async_task::spawn(
      async move {
        t3_tx.send(()).unwrap();
      },
      move |r| sched.schedule(r),
    );
    executor.schedule(t3_runnable);

    t3_rx
      .recv_timeout(Duration::from_secs(10))
      .expect("a hot LIFO pair starved the FIFO: the budget streak cap is broken");
    assert!(
      shared.count.load(Ordering::SeqCst) >= 32,
      "the pair must have been bouncing through the slot before T3 got its turn"
    );

    // Teardown: stop the pair and release whichever side is waiting.
    shared.stop.store(true, Ordering::SeqCst);
    let stored: Vec<_> = shared
      .wakers
      .lock()
      .unwrap()
      .iter_mut()
      .filter_map(Option::take)
      .collect();
    for waker in stored {
      waker.wake();
    }
    for task in pair {
      futures::executor::block_on(task);
    }
    futures::executor::block_on(t3_task);
    let _ = done_tx.send(());
  });

  match done_rx.recv_timeout(Duration::from_secs(15)) {
    Ok(()) => runner.join().unwrap(),
    Err(error) => panic!("LIFO streak-cap test did not complete ({error})"),
  }
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn multi_thread_hot_lifo_pair_does_not_wedge_queued_blocking_job() {
  // Runnable/blocking fairness invariant: runnables (slot included) outrank blocking work per
  // drain iteration -- unchanged from the FIFO-only drain -- but a hot LIFO
  // pair must not turn that priority into a permanent wedge. The budget
  // flush keeps the drain exiting, `finish_draining` keeps re-checking the
  // blocking queue, and the queued blocking job completes once the pair
  // finishes its (long) run on the SOLE worker.
  use std::sync::mpsc;
  use std::time::Duration;

  const BOUNCES: u64 = 2_000; // ~31 budget windows on one worker

  let (done_tx, done_rx) = mpsc::channel();
  let runner = std::thread::spawn(move || {
    let options = RuntimeOptions {
      flavor: RuntimeFlavor::MultiThread,
      worker_threads: 1,
      max_blocking_tasks: 1,
      thread_name_prefix: "lifo-blocking".to_string(),
      park_deadline: None,
      drain_linger: DEFAULT_DRAIN_LINGER,
    };
    let executor =
      Arc::new(MultiThreadExecutor::new(&options, Arc::new(RuntimeMetrics::default())).unwrap());

    let shared = Arc::new(PingPongShared {
      count: AtomicU64::new(0),
      stop: AtomicBool::new(false),
      stop_after: BOUNCES,
      wakers: Mutex::new([None, None]),
    });
    let pair = spawn_ping_pong_pair(&executor, &shared);

    // Queued while the pair keeps the slot hot on the only worker.
    let blocking = executor.schedule_blocking(|| 11usize);

    assert_eq!(
      futures::executor::block_on(blocking).unwrap(),
      11,
      "the queued blocking job must complete despite the hot LIFO pair"
    );
    for task in pair {
      futures::executor::block_on(task);
    }
    assert!(
      shared.count.load(Ordering::SeqCst) >= BOUNCES,
      "the pair must have actually run its full bounce quota"
    );
    let _ = done_tx.send(());
  });

  match done_rx.recv_timeout(Duration::from_secs(15)) {
    Ok(()) => runner.join().unwrap(),
    Err(error) => panic!("LIFO blocking-fairness test did not complete ({error})"),
  }
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn infinite_hot_runnable_yields_to_blocking_fifo() {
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
    worker_threads: 2,
    max_blocking_tasks: 1,
    thread_name_prefix: "blocking-fairness".to_string(),
    park_deadline: None,
    drain_linger: DEFAULT_DRAIN_LINGER,
  };
  let executor =
    Arc::new(MultiThreadExecutor::new(&options, Arc::new(RuntimeMetrics::default())).unwrap());
  let stop = Arc::new(AtomicBool::new(false));
  let scheduler = Arc::clone(&executor);
  let (runnable, task) = async_task::spawn(
    HotFuture {
      stop: Arc::clone(&stop),
    },
    move |r| scheduler.schedule(r),
  );
  task.detach();
  let (blocking_tx, blocking_rx) = mpsc::sync_channel(1);
  executor
    .blocking_queue
    .lock()
    .unwrap()
    .push(QueuedBlocking {
      id: BlockingJobId(u64::MAX),
      run: Box::new(move || blocking_tx.send(()).unwrap()),
    });

  let _driver = OnPoolWorkerGuard::enter(executor.id);
  executor.schedule(runnable);
  let mut runnable_streak = 0;
  for _ in 0..=MultiThreadExecutor::RUNNABLE_FAIRNESS_QUANTUM {
    assert!(executor.run_one_fair(&mut runnable_streak));
  }
  blocking_rx
    .try_recv()
    .expect("an infinite self-waker must yield a bounded quantum to blocking work");

  stop.store(true, Ordering::SeqCst);
  assert!(executor.run_one_fair(&mut runnable_streak));
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn cooperative_exit_flushes_slot_work_spawned_by_final_poll() {
  // Final-poll slot-flush invariant: the awaited future's FINAL poll can
  // schedule same-executor work, which lands in THIS worker's LIFO slot --
  // no FIFO push, no wake. The Ready exit of
  // `cooperative_block_on` must flush the slot: the caller may wait on that
  // child synchronously (and the enclosing drain frame can be arbitrarily
  // far away -- here it does not exist at all, via the fake on-pool
  // marker), so a stranded slot entry is an invisible, dead task.
  use std::sync::mpsc;
  use std::time::Duration;

  struct SpawnOnReady {
    executor: Arc<MultiThreadExecutor>,
    child_tx: Option<mpsc::Sender<u64>>,
  }
  impl Future for SpawnOnReady {
    type Output = ();
    fn poll(mut self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<()> {
      let child_tx = self.child_tx.take().expect("polled once");
      let sched = Arc::clone(&self.executor);
      let (runnable, task) = async_task::spawn(
        async move {
          child_tx.send(21).unwrap();
        },
        move |r| sched.schedule(r),
      );
      // On-pool + same executor + no ambient owner: lands in the slot.
      self.executor.schedule(runnable);
      task.detach();
      Poll::Ready(())
    }
  }

  let (done_tx, done_rx) = mpsc::channel();
  let runner = std::thread::spawn(move || {
    let options = RuntimeOptions {
      flavor: RuntimeFlavor::MultiThread,
      worker_threads: 2,
      max_blocking_tasks: 2,
      thread_name_prefix: "exit-flush".to_string(),
      park_deadline: None,
      drain_linger: DEFAULT_DRAIN_LINGER,
    };
    let executor =
      Arc::new(MultiThreadExecutor::new(&options, Arc::new(RuntimeMetrics::default())).unwrap());

    let (child_tx, child_rx) = mpsc::channel::<u64>();
    {
      // The test-only on-pool marker runs the cooperative branch on THIS
      // thread, with NO enclosing drain loop to bail the slot out.
      let _on_pool = OnPoolWorkerGuard::enter(executor.id);
      let mut future = std::pin::pin!(SpawnOnReady {
        executor: Arc::clone(&executor),
        child_tx: Some(child_tx)
      });
      executor.block_on(future.as_mut() as Pin<&mut dyn Future<Output = ()>>);
    }

    // Synchronous bounded wait, NOT via the executor: only the exit flush
    // (slot -> shared FIFO -> wake/ensure_drainer -> pool worker) can
    // complete the child.
    let value = child_rx
      .recv_timeout(Duration::from_secs(5))
      .expect("the child scheduled by the final poll was stranded in the LIFO slot");
    assert_eq!(value, 21);
    let _ = done_tx.send(());
  });

  match done_rx.recv_timeout(Duration::from_secs(10)) {
    Ok(()) => runner.join().unwrap(),
    Err(error) => panic!("cooperative-exit slot-flush test did not complete ({error})"),
  }
}

/// Perpetual same-executor chain: each link schedules its successor from
/// the pool worker (so every link lands in the LIFO slot) until `stop` is
/// raised. `hops` counts executed links.
#[cfg(napi_runtime_os_threads)]
fn spawn_hot_chain(
  executor: &Arc<MultiThreadExecutor>,
  stop: Arc<AtomicBool>,
  hops: Arc<AtomicU64>,
) {
  if stop.load(Ordering::SeqCst) {
    return;
  }
  let link_exec = Arc::clone(executor);
  let body = async move {
    hops.fetch_add(1, Ordering::SeqCst);
    spawn_hot_chain(&link_exec, stop, hops);
  };
  let sched = Arc::clone(executor);
  let (runnable, task) = async_task::spawn(body, move |r| sched.schedule(r));
  executor.schedule(runnable);
  task.detach();
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn cooperative_block_on_budget_prevents_slot_chain_starving_fifo() {
  // Runnable-budget invariant: `cooperative_block_on`'s loop must mirror
  // `drain`'s RUNNABLE_BUDGET streak cap. `run_one` pops the slot before
  // the FIFO, so a hot chain (every link schedules its successor into the
  // slot) keeps run_one succeeding forever and the FIFO is never reached
  // from this thread. On the direct 1-worker test topology a FIFO task that
  // completes the awaited future then never runs: deadlock. The budgeted
  // loop must flush the slot every RUNNABLE_BUDGET runs so the FIFO task
  // gets its turn.
  use std::sync::mpsc;
  use std::time::Duration;

  let (done_tx, done_rx) = mpsc::channel();
  let runner = std::thread::spawn(move || {
    let options = RuntimeOptions {
      flavor: RuntimeFlavor::MultiThread,
      worker_threads: 1,
      // This locality test intentionally bypasses RuntimeOptions::validate
      // to isolate one physical worker without admitting blocking work.
      max_blocking_tasks: 0,
      thread_name_prefix: "coop-budget".to_string(),
      park_deadline: None,
      drain_linger: DEFAULT_DRAIN_LINGER,
    };
    let executor =
      Arc::new(MultiThreadExecutor::new(&options, Arc::new(RuntimeMetrics::default())).unwrap());

    let stop = Arc::new(AtomicBool::new(false));
    let hops = Arc::new(AtomicU64::new(0));

    // M runs on the sole worker: it queues F (the task that completes the
    // awaited future) on the FIFO, heats the slot with the chain, then
    // block_on's the value F produces.
    let m_exec = Arc::clone(&executor);
    let m_stop = Arc::clone(&stop);
    let m_hops = Arc::clone(&hops);
    let m_body = async move {
      let (tx, rx) = oneshot::channel::<u64>();
      // Schedule F first: it takes the slot momentarily...
      let sched_f = Arc::clone(&m_exec);
      let (f_runnable, f_task) = async_task::spawn(
        async move {
          let _ = tx.send(7);
        },
        move |r| sched_f.schedule(r),
      );
      m_exec.schedule(f_runnable);
      f_task.detach();
      // ...then the chain starter displaces it to the FIFO and keeps the
      // slot hot from here on.
      spawn_hot_chain(&m_exec, Arc::clone(&m_stop), m_hops);

      let mut inner = std::pin::pin!(async move {
        assert_eq!(
          rx.await.unwrap(),
          7,
          "F must run and complete the awaited future"
        );
      });
      m_exec.block_on(inner.as_mut());
      m_stop.store(true, Ordering::SeqCst);
    };
    let sched_m = Arc::clone(&executor);
    let (m_runnable, m_task) = async_task::spawn(m_body, move |r| sched_m.schedule(r));
    executor.schedule(m_runnable);

    futures::executor::block_on(m_task);
    assert!(
      hops.load(Ordering::SeqCst) >= 64,
      "the chain must have been genuinely hot (>= one budget window) before F ran"
    );
    let _ = done_tx.send(());
  });

  match done_rx.recv_timeout(Duration::from_secs(10)) {
    Ok(()) => runner.join().unwrap(),
    Err(error) => panic!(
      "cooperative block_on starved the FIFO behind a hot slot chain ({error}): the loop needs the RUNNABLE_BUDGET streak cap"
    ),
  }
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn cooperative_budget_forces_fifo_after_future_refills_lifo_slot() {
  use std::sync::mpsc;

  struct RefillLifo {
    executor: Arc<MultiThreadExecutor>,
    fifo_ran: Arc<AtomicBool>,
  }

  impl Future for RefillLifo {
    type Output = ();

    fn poll(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<()> {
      if self.fifo_ran.load(Ordering::SeqCst) {
        return Poll::Ready(());
      }
      let scheduler = Arc::clone(&self.executor);
      let (runnable, task) =
        async_task::spawn(async {}, move |runnable| scheduler.schedule(runnable));
      self.executor.schedule(runnable);
      task.detach();
      Poll::Pending
    }
  }

  let (done_tx, done_rx) = mpsc::channel();
  let runner = std::thread::spawn(move || {
    let options = RuntimeOptions {
      flavor: RuntimeFlavor::MultiThread,
      worker_threads: 1,
      max_blocking_tasks: 0,
      thread_name_prefix: "forced-fifo".to_string(),
      park_deadline: None,
      drain_linger: DEFAULT_DRAIN_LINGER,
    };
    let executor =
      Arc::new(MultiThreadExecutor::new(&options, Arc::new(RuntimeMetrics::default())).unwrap());
    executor
      .active_drainers
      .store(executor.max_drainers, Ordering::SeqCst);

    let fifo_ran = Arc::new(AtomicBool::new(false));
    let fifo_flag = Arc::clone(&fifo_ran);
    let scheduler = Arc::clone(&executor);
    let (fifo, task) = async_task::spawn(
      async move {
        fifo_flag.store(true, Ordering::SeqCst);
      },
      move |runnable| scheduler.schedule(runnable),
    );
    task.detach();
    executor.metrics.runnable_scheduled();
    executor.push_fifo_raw(fifo);

    {
      let _driver = OnPoolWorkerGuard::enter(executor.id);
      let mut future = std::pin::pin!(RefillLifo {
        executor: Arc::clone(&executor),
        fifo_ran: Arc::clone(&fifo_ran)
      });
      executor.block_on(future.as_mut());
      while executor.run_one() {}
    }
    executor.active_drainers.store(0, Ordering::SeqCst);
    assert!(fifo_ran.load(Ordering::SeqCst));
    done_tx.send(()).unwrap();
  });
  done_rx
    .recv_timeout(Duration::from_secs(3))
    .expect("a refilled LIFO slot starved the forced shared-FIFO turn");
  runner.join().unwrap();
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn blocking_closure_spawn_is_not_stranded_in_slot() {
  // Blocking-closure scheduling invariant: ON_POOL_WORKER spans the whole
  // drain frame, INCLUDING blocking-closure bodies. A closure that spawns a
  // same-executor task and then waits for it synchronously would deadlock if
  // the child were slotted because the slot only drains after the closure
  // returns. `schedule` must bypass the slot while BLOCKING_OWNER is set and
  // push to the shared FIFO with a wake.
  use std::sync::mpsc;
  use std::time::Duration;

  let (done_tx, done_rx) = mpsc::channel();
  let runner = std::thread::spawn(move || {
    let options = RuntimeOptions {
      flavor: RuntimeFlavor::MultiThread,
      worker_threads: 2,
      max_blocking_tasks: 2,
      thread_name_prefix: "blk-spawn-wait".to_string(),
      park_deadline: None,
      drain_linger: DEFAULT_DRAIN_LINGER,
    };
    let executor =
      Arc::new(MultiThreadExecutor::new(&options, Arc::new(RuntimeMetrics::default())).unwrap());

    // Closure spawns a child and BLOCKS on the channel the child must fill.
    // A spare worker exists; only a real FIFO push + wake can reach it.
    let blk_exec = Arc::clone(&executor);
    let handle = executor.schedule_blocking(move || {
      let (tx, rx) = mpsc::channel::<u64>();
      let sched = Arc::clone(&blk_exec);
      let (runnable, task) = async_task::spawn(
        async move {
          tx.send(21).unwrap();
        },
        move |r| sched.schedule(r),
      );
      blk_exec.schedule(runnable);
      task.detach();
      rx.recv_timeout(Duration::from_secs(5))
        .expect("child spawned by a blocking closure was stranded in the worker's LIFO slot")
    });
    assert_eq!(futures::executor::block_on(handle).unwrap(), 21);

    // Variant: the closure exits WITHOUT waiting; the child must still
    // complete promptly (no stranding on the closure-exit path either).
    let (v_tx, v_rx) = mpsc::channel::<u64>();
    let v_exec = Arc::clone(&executor);
    let v_handle = executor.schedule_blocking(move || {
      let sched = Arc::clone(&v_exec);
      let (runnable, task) = async_task::spawn(
        async move {
          v_tx.send(42).unwrap();
        },
        move |r| sched.schedule(r),
      );
      v_exec.schedule(runnable);
      task.detach();
      1u64
    });
    assert_eq!(futures::executor::block_on(v_handle).unwrap(), 1);
    assert_eq!(
      v_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("fire-and-forget child must complete"),
      42
    );
    let _ = done_tx.send(());
  });

  match done_rx.recv_timeout(Duration::from_secs(15)) {
    Ok(()) => runner.join().unwrap(),
    Err(error) => panic!("blocking-closure spawn test did not complete ({error})"),
  }
}
