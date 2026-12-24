use super::*;

#[test]
fn lifo_slot_same_worker_schedule_runs_before_older_fifo_work() {
  // A runnable that is scheduled from a pool worker of the same executor goes
  // into that worker's LIFO slot (no FIFO push, no wake), and the next drain or
  // `run_one` iteration runs it before older FIFO work.
  let executor = multi_thread_executor("lifo-order", 2, 2);
  let order = Arc::new(Mutex::new(Vec::<&'static str>::new()));

  // Older work, pushed straight onto the FIFO so that no drainer starts and
  // races the manual `run_one` calls below.
  let old_order = Arc::clone(&order);
  let (old_runnable, old_task) = task_on(&executor, async move {
    old_order.lock().unwrap().push("old");
  });
  executor.metrics.runnable_scheduled(); // keep the raw push's accounting balanced
  executor.push_fifo_raw(old_runnable);
  old_task.detach();

  // Act as this executor's pool worker: the schedule below must take the slot,
  // which neither touches the FIFO nor spawns a drainer.
  let _on_pool = OnPoolWorkerGuard::enter(executor.id);
  let new_order = Arc::clone(&order);
  let new_task = spawn_on(&executor, async move {
    new_order.lock().unwrap().push("new");
  });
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

#[test]
fn drain_fifo_runnable_does_not_inherit_blocking_owner() {
  let executor = multi_thread_executor("fifo-owner", 2, 1);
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

#[test]
fn lifo_slot_drain_runs_slot_before_older_fifo_work() {
  // With one worker, child C that task P schedules mid-drain must run right
  // after P, through the slot, ahead of the older T1 and T2.
  use std::time::Duration;

  run_within(Duration::from_secs(10), move || {
    let executor = multi_thread_executor("lifo-drain", 1, 1);
    let order = Arc::new(Mutex::new(Vec::<&'static str>::new()));

    let p_exec = Arc::clone(&executor);
    let p_order = Arc::clone(&order);
    let p_body = async move {
      p_order.lock().unwrap().push("P");
      // Scheduled from the pool worker mid-drain: must land in the slot.
      let c_order = Arc::clone(&p_order);
      let c_task = spawn_on(&p_exec, async move {
        c_order.lock().unwrap().push("C");
      });
      c_task.detach();
    };

    // Push P, T1 and T2 straight onto the FIFO, for a fixed order and exactly
    // one drainer. Count them as `schedule` does, so that the queued-runnables
    // counter stays balanced.
    let mut tasks = Vec::new();
    let (p_runnable, p_task) = task_on(&executor, p_body);
    executor.metrics.runnable_scheduled();
    executor.push_fifo_raw(p_runnable);
    tasks.push(p_task);
    for name in ["T1", "T2"] {
      let t_order = Arc::clone(&order);
      let (t_runnable, t_task) = task_on(&executor, async move {
        t_order.lock().unwrap().push(name);
      });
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
  })
  .expect("LIFO drain-order test did not complete");
}

#[test]
fn lifo_slot_displaced_occupant_falls_back_to_fifo() {
  // Of two same-executor schedules from one worker the newest takes the slot,
  // and the displaced one must go to the shared FIFO with a wake, never be
  // dropped. `active_drainers` is saturated so that this wake cannot spawn a
  // drainer that races the manual `run_one` calls.
  let executor = multi_thread_executor("lifo-displace", 2, 2);
  executor
    .active_drainers
    .store(executor.max_drainers, Ordering::SeqCst);
  let order = Arc::new(Mutex::new(Vec::<&'static str>::new()));

  let _on_pool = OnPoolWorkerGuard::enter(executor.id);
  for name in ["a", "b"] {
    let n_order = Arc::clone(&order);
    let task = spawn_on(&executor, async move {
      n_order.lock().unwrap().push(name);
    });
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

#[test]
fn lifo_slot_is_executor_scoped() {
  // The slot is tagged with the executor id. A worker of executor A that
  // schedules onto executor B must use B's FIFO, and B must neither pop nor
  // displace A's runnable in the slot.
  let options = multi_thread_options("lifo-scope", 2, 2);
  let exec1 = multi_thread_executor_with(&options);
  let exec2 = multi_thread_executor_with(&options);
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
  let t1 = spawn_on(&exec1, async move {
    r1_order.lock().unwrap().push("one");
  });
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
    let t2 = spawn_on(&exec2, async move {
      r2_order.lock().unwrap().push("two");
    });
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

#[test]
fn lifo_slot_flushed_on_budget_exhaustion_completes_long_chains() {
  // In this 200-link chain each task schedules the next from the pool worker,
  // so every link lands in the slot and the chain crosses several
  // RUNNABLE_BUDGET windows. When a budget runs out the slot must be flushed to
  // the FIFO before `finish_draining`, whose re-check then re-arms a drainer.
  // Without the flush the chain is stranded at the first boundary: a lost task
  // and a leaked queued_runnables count.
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
    let task = spawn_on(executor, body);
    task.detach();
  }

  run_within(Duration::from_secs(15), move || {
    let executor = multi_thread_executor("lifo-budget", 1, 1);
    let metrics = Arc::clone(&executor.metrics);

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
  })
  .expect("LIFO budget-flush chain test did not complete");
}

#[test]
fn lifo_slot_flush_moves_slot_runnable_to_shared_fifo() {
  // The flush at drain exits, before cooperative parks and in the unwind guard
  // moves a runnable from the slot to the shared FIFO with its task still
  // completable. Tested directly because the flush before a park has no other
  // observable seam: `run_one` pops the slot before any park is reachable.
  let executor = multi_thread_executor("lifo-flush", 2, 2);
  executor
    .active_drainers
    .store(executor.max_drainers, Ordering::SeqCst);
  let ran = Arc::new(AtomicBool::new(false));

  let _on_pool = OnPoolWorkerGuard::enter(executor.id);
  let ran_flag = Arc::clone(&ran);
  let task = spawn_on(&executor, async move {
    ran_flag.store(true, Ordering::SeqCst);
  });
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

#[test]
fn lifo_slot_runnable_does_not_inherit_blocking_owner() {
  // A runnable popped from the slot runs with BLOCKING_OWNER cleared, so that
  // it cannot borrow the over-cap privilege of the owner frame that drives it.
  // The ambient owner is restored afterwards.
  let executor = multi_thread_executor("lifo-owner", 2, 2);
  let observed = Arc::new(Mutex::new(None::<Option<BlockingOwnerToken>>));

  let _on_pool = OnPoolWorkerGuard::enter(executor.id);

  // Fill the slot from runnable context (no ambient owner): schedules issued
  // under an owner frame go to the shared FIFO.
  let observed_slot = Arc::clone(&observed);
  let task = spawn_on(&executor, async move {
    *observed_slot.lock().unwrap() = Some(BLOCKING_OWNER.with(std::cell::Cell::get));
  });
  task.detach();
  assert!(
    executor.injector.is_empty(),
    "the runnable must sit in the slot"
  );

  // The pop can still happen under an ambient owner: a cooperative `block_on`
  // entered from a blocking closure drives `run_one` with the closure's token
  // on the stack.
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

// Two tasks that wake each other on every poll. Scheduled from a pool worker,
// each wake lands in that worker's LIFO slot and keeps it hot. A task finishes
// when `stop` is raised (or after `stop_after` polls) and then releases its
// partner's stored waker, so that both complete.
struct PingPongShared {
  count: AtomicU64,
  stop: AtomicBool,
  stop_after: u64,
  wakers: Mutex<[Option<std::task::Waker>; 2]>,
}

struct PingPong {
  shared: Arc<PingPongShared>,
  me: usize,
}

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

fn spawn_ping_pong_pair(
  executor: &Arc<MultiThreadExecutor>,
  shared: &Arc<PingPongShared>,
) -> Vec<Task<()>> {
  let mut tasks = Vec::new();
  for me in 0..2 {
    let task = spawn_on(
      executor,
      PingPong {
        shared: Arc::clone(shared),
        me,
      },
    );
    tasks.push(task);
  }
  tasks
}

#[test]
fn lifo_slot_ping_pong_does_not_starve_queued_fifo_task() {
  // Slot pops share `drain`'s RUNNABLE_BUDGET, so a hot wake/await pair holds a
  // worker for at most one budget window before the slot is flushed and the
  // FIFO gets its turn. If slot pops bypassed the budget, the drain on the only
  // worker would never exit, and T3, queued behind an endless pair, would
  // starve.
  use std::sync::mpsc;
  use std::time::Duration;

  run_within(Duration::from_secs(15), move || {
    let executor = multi_thread_executor("lifo-streak", 1, 0);

    let shared = Arc::new(PingPongShared {
      count: AtomicU64::new(0),
      stop: AtomicBool::new(false),
      stop_after: u64::MAX,
      wakers: Mutex::new([None, None]),
    });
    let pair = spawn_ping_pong_pair(&executor, &shared);

    // T3: queued on the shared FIFO behind the hot pair.
    let (t3_tx, t3_rx) = mpsc::channel::<()>();
    let t3_task = spawn_on(&executor, async move {
      t3_tx.send(()).unwrap();
    });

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
  })
  .expect("LIFO streak-cap test did not complete");
}

#[test]
fn multi_thread_hot_lifo_pair_does_not_wedge_queued_blocking_job() {
  // Runnables, the slot included, go before blocking work in each drain
  // iteration, but a hot LIFO pair must not turn that priority into starvation:
  // the budget flush makes the drain exit, `finish_draining` re-checks the
  // blocking queue, and the queued blocking job completes once the pair has
  // finished its long run on the only worker.
  use std::time::Duration;

  const BOUNCES: u64 = 2_000; // ~31 budget windows on one worker

  run_within(Duration::from_secs(15), move || {
    let executor = multi_thread_executor("lifo-blocking", 1, 1);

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
  })
  .expect("LIFO blocking-fairness test did not complete");
}

#[test]
fn infinite_hot_runnable_yields_to_blocking_fifo() {
  use std::sync::mpsc;

  let executor = multi_thread_executor("blocking-fairness", 2, 1);
  let stop = Arc::new(AtomicBool::new(false));
  let (runnable, task) = task_on(
    &executor,
    HotFuture {
      stop: Arc::clone(&stop),
    },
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

#[test]
fn cooperative_exit_flushes_slot_work_spawned_by_final_poll() {
  // The awaited future's final poll can schedule same-executor work, which goes
  // into this worker's LIFO slot with no FIFO push and no wake. The Ready exit
  // of `cooperative_block_on` must flush the slot: the caller may wait for that
  // child synchronously, and the enclosing drain frame can be arbitrarily far
  // away (here there is none, only the on-pool marker).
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
      // On-pool + same executor + no ambient owner: lands in the slot.
      let task = spawn_on(&self.executor, async move {
        child_tx.send(21).unwrap();
      });
      task.detach();
      Poll::Ready(())
    }
  }

  run_within(Duration::from_secs(10), move || {
    let executor = multi_thread_executor("exit-flush", 2, 2);

    let (child_tx, child_rx) = mpsc::channel::<u64>();
    {
      // The on-pool marker runs the cooperative branch on this thread, with no
      // drain loop around it that would flush the slot.
      let _on_pool = OnPoolWorkerGuard::enter(executor.id);
      let mut future = std::pin::pin!(SpawnOnReady {
        executor: Arc::clone(&executor),
        child_tx: Some(child_tx)
      });
      executor.block_on(future.as_mut() as Pin<&mut dyn Future<Output = ()>>);
    }

    // A synchronous wait, not through the executor: only the exit flush lets a
    // pool worker complete the child.
    let value = child_rx
      .recv_timeout(Duration::from_secs(5))
      .expect("the child scheduled by the final poll was stranded in the LIFO slot");
    assert_eq!(value, 21);
  })
  .expect("cooperative-exit slot-flush test did not complete");
}

/// An endless chain on one executor: each link schedules the next from the pool
/// worker, so into the LIFO slot, until `stop` is raised. `hops` counts the
/// links that ran.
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
  let task = spawn_on(executor, body);
  task.detach();
}

#[test]
fn cooperative_block_on_budget_prevents_slot_chain_starving_fifo() {
  // `cooperative_block_on` must cap its streak at RUNNABLE_BUDGET as `drain`
  // does. `run_one` pops the slot before the FIFO, so a hot chain would keep
  // this thread from ever reaching the FIFO task that completes the awaited
  // future: a deadlock on one worker.
  use std::time::Duration;

  run_within(Duration::from_secs(10), move || {
    let executor = multi_thread_executor("coop-budget", 1, 0);

    let stop = Arc::new(AtomicBool::new(false));
    let hops = Arc::new(AtomicU64::new(0));

    // M runs on the sole worker: it queues F, which completes the awaited
    // future, heats the slot with the chain, then calls `block_on` for F's
    // value.
    let m_exec = Arc::clone(&executor);
    let m_stop = Arc::clone(&stop);
    let m_hops = Arc::clone(&hops);
    let m_body = async move {
      let (tx, rx) = oneshot::channel::<u64>();
      // Schedule F first: it takes the slot momentarily...
      let f_task = spawn_on(&m_exec, async move {
        let _ = tx.send(7);
      });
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
    let m_task = spawn_on(&executor, m_body);

    futures::executor::block_on(m_task);
    assert!(
      hops.load(Ordering::SeqCst) >= 64,
      "the chain must have been genuinely hot (>= one budget window) before F ran"
    );
  })
  .expect("cooperative block_on starved the FIFO behind a hot slot chain: the loop needs the RUNNABLE_BUDGET streak cap");
}

#[test]
fn cooperative_budget_forces_fifo_after_future_refills_lifo_slot() {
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
      let task = spawn_on(&self.executor, async {});
      task.detach();
      Poll::Pending
    }
  }

  run_within(Duration::from_secs(3), move || {
    let executor = multi_thread_executor("forced-fifo", 1, 0);
    executor
      .active_drainers
      .store(executor.max_drainers, Ordering::SeqCst);

    let fifo_ran = Arc::new(AtomicBool::new(false));
    let fifo_flag = Arc::clone(&fifo_ran);
    let (fifo, task) = task_on(&executor, async move {
      fifo_flag.store(true, Ordering::SeqCst);
    });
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
  })
  .expect("a refilled LIFO slot starved the forced shared-FIFO turn");
}

#[test]
fn blocking_closure_spawn_is_not_stranded_in_slot() {
  // ON_POOL_WORKER spans the whole drain frame, blocking-closure bodies
  // included. If a closure spawned a same-executor task into the slot and then
  // waited for it synchronously, it would deadlock, because the slot drains
  // only after the closure returns. So `schedule` must bypass the slot while
  // BLOCKING_OWNER is set and push to the shared FIFO with a wake.
  use std::sync::mpsc;
  use std::time::Duration;

  run_within(Duration::from_secs(15), move || {
    let executor = multi_thread_executor("blk-spawn-wait", 2, 2);

    // The closure spawns a child and blocks on the channel that the child must
    // fill. A spare worker exists, but only a FIFO push with a wake can reach
    // it.
    let blk_exec = Arc::clone(&executor);
    let handle = executor.schedule_blocking(move || {
      let (tx, rx) = mpsc::channel::<u64>();
      let task = spawn_on(&blk_exec, async move {
        tx.send(21).unwrap();
      });
      task.detach();
      rx.recv_timeout(Duration::from_secs(5))
        .expect("child spawned by a blocking closure was stranded in the worker's LIFO slot")
    });
    assert_eq!(futures::executor::block_on(handle).unwrap(), 21);

    // Variant: the closure exits without waiting. The child must still complete
    // promptly.
    let (v_tx, v_rx) = mpsc::channel::<u64>();
    let v_exec = Arc::clone(&executor);
    let v_handle = executor.schedule_blocking(move || {
      let task = spawn_on(&v_exec, async move {
        v_tx.send(42).unwrap();
      });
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
  })
  .expect("blocking-closure spawn test did not complete");
}
