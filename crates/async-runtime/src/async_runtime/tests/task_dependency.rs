use super::*;

#[cfg(napi_runtime_os_threads)]
#[test]
fn blocking_dependency_propagates_through_async_join_lineage() {
  use std::sync::mpsc;

  let (done_tx, done_rx) = mpsc::channel();
  let runner = std::thread::spawn(move || {
    let controller = Arc::new(multi_thread_controller("blocking-lineage", 2, 1));
    let owner_controller = Arc::clone(&controller);
    let (child_tx, child_rx) = mpsc::channel();
    let outer = controller
      .try_spawn_blocking(move || {
        let async_controller = Arc::clone(&owner_controller);
        let async_child = owner_controller
          .try_spawn(async move {
            async_controller
              .try_spawn_blocking(move || {
                child_tx.send(()).unwrap();
                23usize
              })
              .unwrap_or_else(|_| panic!("runtime must accept the descendant blocking job"))
              .await
              .unwrap()
          })
          .unwrap_or_else(|_| panic!("runtime must accept the async descendant"));
        let mut value = None;
        {
          let mut future = std::pin::pin!(async {
            value = Some(async_child.await.unwrap());
          });
          owner_controller.block_on(future.as_mut());
        }
        value.unwrap()
      })
      .unwrap_or_else(|_| panic!("runtime must accept the blocking owner"));

    child_rx
      .recv_timeout(Duration::from_secs(2))
      .expect("the async descendant's exact blocking dependency must inherit the owner lane");
    assert_eq!(futures::executor::block_on(outer).unwrap(), 23);
    controller.shutdown().unwrap();
    done_tx.send(()).unwrap();
  });
  done_rx
    .recv_timeout(Duration::from_secs(5))
    .expect("blocking dependency lineage deadlocked");
  runner.join().unwrap();
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn blocking_dependency_does_not_escape_a_serviced_runnable() {
  use std::sync::mpsc;

  let controller = Arc::new(multi_thread_controller("blocking-lineage-isolation", 2, 1));
  let outer_controller = Arc::clone(&controller);
  let (child_queued_tx, child_queued_rx) = mpsc::channel();
  let (unrelated_ran_tx, unrelated_ran_rx) = mpsc::channel();
  let (release_outer_tx, release_outer_rx) = oneshot::channel();
  let outer = controller
    .try_spawn_blocking(move || {
      let child_controller = Arc::clone(&outer_controller);
      let child = outer_controller
        .try_spawn(async move {
          let blocking = child_controller
            .try_spawn_blocking(move || {
              unrelated_ran_tx.send(()).unwrap();
              31usize
            })
            .unwrap_or_else(|_| panic!("runtime must accept the unrelated blocking job"));
          child_queued_tx.send(()).unwrap();
          blocking.await.unwrap()
        })
        .unwrap_or_else(|_| panic!("runtime must accept the serviced async task"));
      let mut released = false;
      {
        let mut future = std::pin::pin!(async {
          release_outer_rx.await.unwrap();
          released = true;
        });
        outer_controller.block_on(future.as_mut());
      }
      assert!(released);
      child
    })
    .unwrap_or_else(|_| panic!("runtime must accept the blocking owner"));

  child_queued_rx
    .recv_timeout(Duration::from_secs(2))
    .expect("the cooperative driver must service the unrelated async runnable");
  assert!(
    unrelated_ran_rx
      .recv_timeout(Duration::from_millis(200))
      .is_err(),
    "an unrelated serviced runnable leaked its blocking job into the owner's over-cap lineage"
  );

  release_outer_tx.send(()).unwrap();
  let child = futures::executor::block_on(outer).unwrap();
  unrelated_ran_rx
    .recv_timeout(Duration::from_secs(2))
    .expect("the unrelated blocking job must run after the owner releases its counted slot");
  assert_eq!(futures::executor::block_on(child).unwrap(), 31);
  controller.shutdown().unwrap();
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn dropping_pending_join_handle_clears_parent_blocking_dependency() {
  let parent = Arc::new(TaskDependency::default());
  let _context = TaskDependencyGuard::enter(&parent);
  let dependency = BlockingDependency {
    job: BlockingJobId(u64::MAX),
    owner: None,
  };
  let (sender, receiver) = oneshot::channel::<Result<ContainedTaskOutput<()>, JoinError>>();
  let mut handle = JoinHandle(JoinHandleInner::Blocking {
    receiver,
    dependency,
    published: PublishedBlockingDependencies::default(),
  });
  let waker = futures::task::noop_waker();
  let mut cx = Context::from_waker(&waker);

  assert!(Pin::new(&mut handle).poll(&mut cx).is_pending());
  assert_eq!(parent.get_dependency(), Some(dependency));
  drop(handle);
  assert_eq!(
    parent.get_dependency(),
    None,
    "an abandoned JoinHandle must clear stale dependency lineage"
  );
  drop(sender);
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn dropping_owner_enriched_blocking_handle_clears_parent_dependency() {
  let owner = BlockingOwnerToken {
    executor_id: u64::MAX - 40,
    frame: u64::MAX - 41,
  };
  let parent = Arc::new(TaskDependency::new(u64::MAX, Some(owner)));
  let _context = TaskDependencyGuard::enter(&parent);
  let dependency = BlockingDependency {
    job: BlockingJobId(u64::MAX - 42),
    owner: None,
  };
  let (sender, receiver) = oneshot::channel::<Result<ContainedTaskOutput<()>, JoinError>>();
  let mut handle = JoinHandle(JoinHandleInner::Blocking {
    receiver,
    dependency,
    published: PublishedBlockingDependencies::default(),
  });
  let waker = futures::task::noop_waker();
  let mut cx = Context::from_waker(&waker);

  assert!(Pin::new(&mut handle).poll(&mut cx).is_pending());
  assert_eq!(
    parent.get_dependency(),
    Some(BlockingDependency {
      owner: Some(owner),
      ..dependency
    }),
    "the ambient task owner must enrich an untagged direct blocking dependency"
  );
  drop(handle);
  assert_eq!(
    parent.get_dependency(),
    None,
    "detach cleanup must match the stable job id after owner enrichment"
  );
  drop(sender);
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn one_poll_preserves_every_observed_blocking_dependency() {
  let parent = Arc::new(TaskDependency::default());
  let _context = TaskDependencyGuard::enter(&parent);
  let first = BlockingDependency {
    job: BlockingJobId(u64::MAX - 60),
    owner: None,
  };
  let second = BlockingDependency {
    job: BlockingJobId(u64::MAX - 61),
    owner: None,
  };
  let (first_sender, first_receiver) =
    oneshot::channel::<Result<ContainedTaskOutput<()>, JoinError>>();
  let (second_sender, second_receiver) =
    oneshot::channel::<Result<ContainedTaskOutput<()>, JoinError>>();
  let mut first_handle = JoinHandle(JoinHandleInner::Blocking {
    receiver: first_receiver,
    dependency: first,
    published: PublishedBlockingDependencies::default(),
  });
  let mut second_handle = JoinHandle(JoinHandleInner::Blocking {
    receiver: second_receiver,
    dependency: second,
    published: PublishedBlockingDependencies::default(),
  });
  let waker = futures::task::noop_waker();
  let mut cx = Context::from_waker(&waker);

  assert!(Pin::new(&mut first_handle).poll(&mut cx).is_pending());
  assert!(Pin::new(&mut second_handle).poll(&mut cx).is_pending());
  assert_eq!(
    parent.get_dependencies(),
    vec![first, second],
    "publishing a later dependency in one user poll must not replace an earlier dependency"
  );

  drop(first_handle);
  drop(second_handle);
  drop(first_sender);
  drop(second_sender);
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn double_polled_then_detached_handle_does_not_outrank_a_live_dependency() {
  let owner = BlockingOwnerToken {
    executor_id: u64::MAX - 900,
    frame: u64::MAX - 901,
  };
  let parent = Arc::new(TaskDependency::new(u64::MAX, Some(owner)));
  let _context = TaskDependencyGuard::enter(&parent);
  let waker = futures::task::noop_waker();
  let mut cx = Context::from_waker(&waker);

  let j1 = BlockingDependency {
    job: BlockingJobId(u64::MAX - 910),
    owner: Some(owner),
  };
  let j2 = BlockingDependency {
    job: BlockingJobId(u64::MAX - 911),
    owner: Some(owner),
  };

  let (s1, r1) = oneshot::channel::<Result<ContainedTaskOutput<()>, JoinError>>();
  let (s2, r2) = oneshot::channel::<Result<ContainedTaskOutput<()>, JoinError>>();

  let mut h1 = JoinHandle(JoinHandleInner::Blocking {
    receiver: r1,
    dependency: j1,
    published: PublishedBlockingDependencies::default(),
  });
  // TWO Pending polls in one pass. Each publishes, so without coalescing the
  // handle leaves two live entries for J1 and can retire only the newer one.
  assert!(Pin::new(&mut h1).poll(&mut cx).is_pending());
  assert!(Pin::new(&mut h1).poll(&mut cx).is_pending());
  let entries_after_double_poll = parent
    .state
    .lock()
    .unwrap_or_else(std::sync::PoisonError::into_inner)
    .current
    .len();
  drop(h1);

  let mut h2 = JoinHandle(JoinHandleInner::Blocking {
    receiver: r2,
    dependency: j2,
    published: PublishedBlockingDependencies::default(),
  });
  assert!(Pin::new(&mut h2).poll(&mut cx).is_pending());

  assert_eq!(
    entries_after_double_poll, 1,
    "a repeat Pending poll must supersede the handle's own previous publication"
  );
  let selected = parent
    .select_for_owner(owner)
    .expect("a live dependency must be selectable");
  assert_eq!(
    selected.publication.dependency.job, j2.job,
    "a DETACHED job must not be selected for owner lending ahead of the live one"
  );
  drop((s1, s2));
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn handle_polled_under_a_nested_frame_retires_both_publications() {
  let owner = BlockingOwnerToken {
    executor_id: u64::MAX - 920,
    frame: u64::MAX - 921,
  };
  let outer = Arc::new(TaskDependency::new(u64::MAX, Some(owner)));
  let inner = Arc::new(TaskDependency::new(u64::MAX, Some(owner)));
  let waker = futures::task::noop_waker();
  let mut cx = Context::from_waker(&waker);

  let j1 = BlockingDependency {
    job: BlockingJobId(u64::MAX - 930),
    owner: Some(owner),
  };
  let j2 = BlockingDependency {
    job: BlockingJobId(u64::MAX - 931),
    owner: Some(owner),
  };
  let (s1, r1) = oneshot::channel::<Result<ContainedTaskOutput<()>, JoinError>>();
  let (s2, r2) = oneshot::channel::<Result<ContainedTaskOutput<()>, JoinError>>();
  let mut h1 = JoinHandle(JoinHandleInner::Blocking {
    receiver: r1,
    dependency: j1,
    published: Default::default(),
  });

  {
    let _outer_ctx = TaskDependencyGuard::enter(&outer);
    // A handle can publish into more than one frame: once here, and again
    // under a nested re-entrant frame. Detaching must retire BOTH, or the
    // forgotten entry keeps a detached job selectable for owner lending.
    assert!(Pin::new(&mut h1).poll(&mut cx).is_pending());
    {
      let _inner_ctx = TaskDependencyGuard::enter(&inner);
      assert!(Pin::new(&mut h1).poll(&mut cx).is_pending());
    }
    drop(h1);
    assert!(
      outer.get_dependencies().is_empty(),
      "detaching must retire the publication made in the outer frame too"
    );
    let mut h2 = JoinHandle(JoinHandleInner::Blocking {
      receiver: r2,
      dependency: j2,
      published: Default::default(),
    });
    assert!(Pin::new(&mut h2).poll(&mut cx).is_pending());
    let selected = outer.select_for_owner(owner).expect("selectable");
    assert_eq!(
      selected.publication.dependency.job, j2.job,
      "a detached job published in an outer frame must not outrank a live one"
    );
    drop(h2);
  }
  drop((s1, s2));
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn a_pending_handle_does_not_retain_the_frames_it_has_left() {
  const FRAME_COUNT: usize = 64;
  let waker = futures::task::noop_waker();
  let mut cx = Context::from_waker(&waker);
  let (sender, receiver) = oneshot::channel::<Result<ContainedTaskOutput<()>, JoinError>>();
  let mut handle = JoinHandle(JoinHandleInner::Blocking {
    receiver,
    dependency: BlockingDependency {
      job: BlockingJobId(u64::MAX - 940),
      owner: None,
    },
    published: PublishedBlockingDependencies::default(),
  });
  let mut frames = Vec::new();
  for _ in 0..FRAME_COUNT {
    let frame = Arc::new(TaskDependency::default());
    frames.push(Arc::downgrade(&frame));
    let _context = TaskDependencyGuard::enter(&frame);
    assert!(Pin::new(&mut handle).poll(&mut cx).is_pending());
  }
  // A handle carried through a sequence of completed frames must not keep
  // any of them alive: it remembers each publication by `Weak`, and prunes
  // the expired tokens on its next publication, so the history stays at the
  // live frame count instead of growing with every frame ever seen.
  let retained = frames
    .iter()
    .filter(|frame| frame.strong_count() > 0)
    .count();
  assert_eq!(
    retained, 0,
    "a completed frame must not be kept alive by a pending handle's publication history"
  );
  drop(handle);
  drop(sender);
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn repolling_a_handle_does_not_reorder_it_behind_a_later_dependency() {
  // H1 -> H2 -> H1 in one poll pass. `select_for_owner` picks the LOWEST live
  // sequence, so H1 must keep the position its FIRST poll gave it: if
  // re-polling appended a replacement at the tail, H2 would be lent first,
  // and an H2 that waits on H1 would deadlock the owner's single lane.
  let owner = BlockingOwnerToken {
    executor_id: u64::MAX - 950,
    frame: u64::MAX - 951,
  };
  let parent = Arc::new(TaskDependency::new(u64::MAX, Some(owner)));
  let _context = TaskDependencyGuard::enter(&parent);
  let waker = futures::task::noop_waker();
  let mut cx = Context::from_waker(&waker);

  let j1 = BlockingDependency {
    job: BlockingJobId(u64::MAX - 960),
    owner: Some(owner),
  };
  let j2 = BlockingDependency {
    job: BlockingJobId(u64::MAX - 961),
    owner: Some(owner),
  };
  let (s1, r1) = oneshot::channel::<Result<ContainedTaskOutput<()>, JoinError>>();
  let (s2, r2) = oneshot::channel::<Result<ContainedTaskOutput<()>, JoinError>>();
  let mut h1 = JoinHandle(JoinHandleInner::Blocking {
    receiver: r1,
    dependency: j1,
    published: PublishedBlockingDependencies::default(),
  });
  let mut h2 = JoinHandle(JoinHandleInner::Blocking {
    receiver: r2,
    dependency: j2,
    published: PublishedBlockingDependencies::default(),
  });

  assert!(Pin::new(&mut h1).poll(&mut cx).is_pending());
  assert!(Pin::new(&mut h2).poll(&mut cx).is_pending());
  assert!(Pin::new(&mut h1).poll(&mut cx).is_pending());

  let selected = parent
    .select_for_owner(owner)
    .expect("a live dependency must be selectable");
  assert_eq!(
    selected.publication.dependency.job, j1.job,
    "re-polling a handle must not push its dependency behind one published later"
  );
  drop((h1, h2, s1, s2));
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn a_handle_carried_through_reused_frames_keeps_a_bounded_history() {
  // Frames here are RETAINED (as a completed task's `JoinHandle` retains its
  // `TaskDependency`) but each drains `current` at the start of its poll,
  // which is what a real task poll does. A drained frame no longer holds the
  // entry, so its token stops standing and is dropped on the next
  // publication: the history tracks frames that still hold an entry, not
  // every frame the handle has ever been polled under.
  const FRAME_COUNT: usize = 256;
  let waker = futures::task::noop_waker();
  let mut cx = Context::from_waker(&waker);
  let (sender, receiver) = oneshot::channel::<Result<ContainedTaskOutput<()>, JoinError>>();
  let mut handle = JoinHandle(JoinHandleInner::Blocking {
    receiver,
    dependency: BlockingDependency {
      job: BlockingJobId(u64::MAX - 970),
      owner: None,
    },
    published: PublishedBlockingDependencies::default(),
  });
  let mut retained = Vec::new();
  for _ in 0..FRAME_COUNT {
    let frame = Arc::new(TaskDependency::default());
    retained.push(Arc::clone(&frame));
    let _context = TaskDependencyGuard::enter(&frame);
    assert!(Pin::new(&mut handle).poll(&mut cx).is_pending());
    // The frame's next poll drains what the previous one published.
    frame.begin_poll();
  }
  let JoinHandle(JoinHandleInner::Blocking { published, .. }) = &handle else {
    panic!("the handle must still be a blocking handle");
  };
  let remembered = usize::from(published.first.is_some()) + published.rest.len();
  assert!(
    remembered <= 2,
    "a drained frame must not stay in the publication history, remembered={remembered}"
  );
  drop(handle);
  drop(sender);
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn mass_detach_of_pending_blocking_handles_stays_linear() {
  // A cancelled fan-out: N blocking handles are polled Pending inside ONE
  // poll pass -- so `begin_poll` never runs to drain `current` and all N
  // entries are simultaneously registered and still pending -- and are then
  // dropped together. Retiring a handle's own entry is O(1) and
  // `prune_stale_prefix` is amortised, so the whole detach is O(N).
  //
  // This is the shape that made an earlier attempt at this optimisation
  // quadratic: it replaced the job index with a scan of `current` on every
  // drop, which costs exactly N(N+1)/2 entry visits here, all of it under
  // the dependency mutex.
  const HANDLE_COUNT: usize = 512;

  let parent = Arc::new(TaskDependency::default());
  let _context = TaskDependencyGuard::enter(&parent);
  let waker = futures::task::noop_waker();
  let mut cx = Context::from_waker(&waker);

  let mut senders = Vec::with_capacity(HANDLE_COUNT);
  let mut handles = Vec::with_capacity(HANDLE_COUNT);
  for index in 0..HANDLE_COUNT {
    let (sender, receiver) = oneshot::channel::<Result<ContainedTaskOutput<()>, JoinError>>();
    senders.push(sender);
    handles.push(JoinHandle(JoinHandleInner::Blocking {
      receiver,
      dependency: BlockingDependency {
        job: BlockingJobId(u64::MAX - 300_000 - index as u64),
        owner: None,
      },
      published: PublishedBlockingDependencies::default(),
    }));
  }
  for handle in &mut handles {
    assert!(Pin::new(handle).poll(&mut cx).is_pending());
  }
  assert_eq!(
    parent
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner)
      .current
      .len(),
    HANDLE_COUNT,
    "every handle must be registered and still pending before the detach"
  );

  parent.reset_entry_visits();
  drop(handles);

  assert!(
    parent.entry_visits() <= HANDLE_COUNT * 4,
    "mass-detach must visit O(n) entries across n handles, visits={}",
    parent.entry_visits()
  );
  assert_eq!(
    parent.get_dependency(),
    None,
    "every detached handle must have retired its own publication"
  );
  drop(senders);
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn dependency_tls_borrow_is_released_before_reentrant_wake() {
  use std::sync::mpsc;

  struct ReenterDependencyContext {
    dependency: Arc<TaskDependency>,
    woke: mpsc::Sender<()>,
  }

  impl std::task::Wake for ReenterDependencyContext {
    fn wake(self: Arc<Self>) {
      let _context = TaskDependencyGuard::enter(&self.dependency);
      self.woke.send(()).unwrap();
    }
  }

  let parent = Arc::new(TaskDependency::default());
  let nested = Arc::new(TaskDependency::default());
  let (woke_tx, woke_rx) = mpsc::channel();
  let waiter = Waker::from(Arc::new(ReenterDependencyContext {
    dependency: Arc::clone(&nested),
    woke: woke_tx,
  }));
  parent.register_waiter(&waiter);
  let blocking = BlockingDependency {
    job: BlockingJobId(u64::MAX - 62),
    owner: None,
  };

  let _context = TaskDependencyGuard::enter(&parent);
  let mut published = PublishedBlockingDependencies::default();
  record_blocking_dependency(&mut published, blocking);
  woke_rx
    .recv_timeout(Duration::from_secs(1))
    .expect("dependency notification must permit reentrant TLS context access");

  parent.register_waiter(&waiter);
  clear_blocking_dependency(published);
  woke_rx
    .recv_timeout(Duration::from_secs(1))
    .expect("dependency clearing must permit reentrant TLS context access");
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn dependency_free_begin_poll_does_not_lock_state() {
  use std::sync::mpsc;

  let dependency = Arc::new(TaskDependency::default());
  let state = dependency.state.lock().unwrap();
  let (completed_tx, completed_rx) = mpsc::channel();
  let polling_dependency = Arc::clone(&dependency);
  let polling = std::thread::spawn(move || {
    polling_dependency.begin_poll();
    completed_tx.send(()).unwrap();
  });

  let completed_without_lock = completed_rx
    .recv_timeout(Duration::from_millis(200))
    .is_ok();
  drop(state);
  polling.join().unwrap();
  assert!(
    completed_without_lock,
    "a task with no published dependency must skip the dependency-state mutex"
  );
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn deep_dependency_liveness_chain_is_iterative() {
  if run_in_subprocess(
    deep_dependency_liveness_chain_is_iterative,
    "deep dependency liveness traversal must not overflow the stack",
  ) {
    const DEPTH: usize = 100_000;

    let mut links = Vec::with_capacity(DEPTH + 1);
    links.push(DependencyLink::root());
    for _ in 0..DEPTH {
      links.push(DependencyLink::derived(links.last().unwrap()));
    }
    assert!(links.last().unwrap().is_live());
    links[0].cancel();
    assert!(!links.last().unwrap().is_live());
  }
}

#[cfg(all(napi_runtime_os_threads, panic = "unwind"))]
#[test]
fn task_dependency_set_contains_panicking_waiter() {
  struct PanicWake;
  impl std::task::Wake for PanicWake {
    fn wake(self: Arc<Self>) {
      panic!("intentional TaskDependency::set waiter panic");
    }
  }

  let dependency = TaskDependency::default();
  let blocking = BlockingDependency {
    job: BlockingJobId(u64::MAX),
    owner: None,
  };
  dependency.register_waiter(&Waker::from(Arc::new(PanicWake)));

  let result = catch_unwind(AssertUnwindSafe(|| dependency.set_owned(blocking)));
  assert!(
    result.is_ok(),
    "set notification must not unwind its caller"
  );
  assert_eq!(
    dependency.get_dependency(),
    Some(blocking),
    "set must commit before notifying its waiter"
  );
}

#[cfg(all(napi_runtime_os_threads, panic = "unwind"))]
#[test]
fn task_dependency_clear_contains_panicking_waiter() {
  struct PanicWake;
  impl std::task::Wake for PanicWake {
    fn wake(self: Arc<Self>) {
      panic!("intentional TaskDependency::clear waiter panic");
    }
  }

  let dependency = TaskDependency::default();
  dependency.set_owned(BlockingDependency {
    job: BlockingJobId(u64::MAX),
    owner: None,
  });
  dependency.register_waiter(&Waker::from(Arc::new(PanicWake)));

  let result = catch_unwind(AssertUnwindSafe(|| dependency.clear()));
  assert!(
    result.is_ok(),
    "clear notification must not unwind its caller"
  );
  assert_eq!(
    dependency.get_dependency(),
    None,
    "clear must commit before notifying its waiter"
  );
}

#[cfg(all(napi_runtime_os_threads, panic = "unwind"))]
#[test]
fn task_dependency_clear_if_contains_panicking_waiter() {
  struct PanicWake;
  impl std::task::Wake for PanicWake {
    fn wake(self: Arc<Self>) {
      panic!("intentional TaskDependency::clear_if waiter panic");
    }
  }

  let dependency = TaskDependency::default();
  let blocking = BlockingDependency {
    job: BlockingJobId(u64::MAX),
    owner: None,
  };
  let sequence = dependency.set_owned(blocking);
  dependency.register_waiter(&Waker::from(Arc::new(PanicWake)));

  let result = catch_unwind(AssertUnwindSafe(|| dependency.retire(sequence)));
  assert!(
    result.is_ok(),
    "retire notification must not unwind its caller"
  );
  assert_eq!(
    dependency.get_dependency(),
    None,
    "retire must commit before notifying its waiter"
  );
}

#[cfg(all(napi_runtime_os_threads, panic = "unwind"))]
#[test]
fn task_dependency_waiter_replacement_contains_panicking_drop() {
  use std::sync::mpsc;

  const GENERATION: u64 = u64::MAX - 20;

  struct PanicOnDropWake {
    dropped: mpsc::Sender<Option<u64>>,
  }

  #[expect(
    clippy::manual_noop_waker,
    reason = "the test observes the waker payload's Drop"
  )]
  impl std::task::Wake for PanicOnDropWake {
    fn wake(self: Arc<Self>) {}
  }

  impl Drop for PanicOnDropWake {
    fn drop(&mut self) {
      self
        .dropped
        .send(ACTIVE_RUNTIME_GENERATION.with(std::cell::Cell::get))
        .unwrap();
      panic!("intentional replaced dependency waiter destructor panic");
    }
  }

  let dependency = TaskDependency::new(GENERATION, None);
  let (dropped_tx, dropped_rx) = mpsc::channel();
  let waiter = Waker::from(Arc::new(PanicOnDropWake {
    dropped: dropped_tx,
  }));
  dependency.register_waiter(&waiter);
  drop(waiter);

  let replacement = futures::task::noop_waker();
  let result = catch_unwind(AssertUnwindSafe(|| {
    dependency.register_waiter(&replacement)
  }));
  assert!(
    result.is_ok(),
    "replacing a hostile waiter must not unwind registration"
  );
  assert_eq!(
    dropped_rx.recv_timeout(Duration::from_secs(1)).unwrap(),
    Some(GENERATION),
    "the replaced waiter must be destroyed under its runtime generation"
  );
}

#[cfg(all(napi_runtime_os_threads, panic = "unwind"))]
#[test]
fn task_dependency_retirement_contains_stored_waiter_drop() {
  use std::sync::mpsc;

  const GENERATION: u64 = u64::MAX - 21;

  struct PanicOnDropWake {
    dropped: mpsc::Sender<Option<u64>>,
  }

  #[expect(
    clippy::manual_noop_waker,
    reason = "the test observes the waker payload's Drop"
  )]
  impl std::task::Wake for PanicOnDropWake {
    fn wake(self: Arc<Self>) {}
  }

  impl Drop for PanicOnDropWake {
    fn drop(&mut self) {
      self
        .dropped
        .send(ACTIVE_RUNTIME_GENERATION.with(std::cell::Cell::get))
        .unwrap();
      panic!("intentional stored dependency waiter destructor panic");
    }
  }

  let dependency = TaskDependency::new(GENERATION, None);
  let (dropped_tx, dropped_rx) = mpsc::channel();
  let waiter = Waker::from(Arc::new(PanicOnDropWake {
    dropped: dropped_tx,
  }));
  dependency.register_waiter(&waiter);
  drop(waiter);

  let result = catch_unwind(AssertUnwindSafe(|| drop(dependency)));
  assert!(
    result.is_ok(),
    "retiring a hostile stored waiter must not unwind"
  );
  assert_eq!(
    dropped_rx.recv_timeout(Duration::from_secs(1)).unwrap(),
    Some(GENERATION),
    "the retained waiter must be destroyed under its runtime generation"
  );
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn detaching_task_clears_dependency_waiter_parent_retention() {
  struct RetainingWake {
    retained_parent: Arc<()>,
  }

  impl std::task::Wake for RetainingWake {
    fn wake(self: Arc<Self>) {
      let _ = &self.retained_parent;
    }
  }

  let dependency = Arc::new(TaskDependency::default());
  let retained_parent = Arc::new(());
  let retained_parent_weak = Arc::downgrade(&retained_parent);
  let waiter = Waker::from(Arc::new(RetainingWake {
    retained_parent: Arc::clone(&retained_parent),
  }));
  dependency.register_waiter(&waiter);
  drop(waiter);
  drop(retained_parent);
  assert!(
    retained_parent_weak.upgrade().is_some(),
    "the stored dependency waiter must retain its parent before detachment"
  );

  let (runnable, task) = async_task::spawn(
    futures::future::pending::<Result<ContainedTaskOutput<()>, JoinError>>(),
    |_| {},
  );
  drop(JoinHandle(JoinHandleInner::Task {
    task: task.fallible(),
    awaiter: None,
    dependency: Arc::clone(&dependency),
  }));
  assert!(
    retained_parent_weak.upgrade().is_none(),
    "detachment must clear the dependency waiter instead of retaining its parent task"
  );
  drop(runnable);
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn detaching_task_clears_many_parent_publications_linearly() {
  const PUBLICATION_COUNT: usize = 1024;

  struct CountWake(Arc<AtomicUsize>);

  impl std::task::Wake for CountWake {
    fn wake(self: Arc<Self>) {
      self.0.fetch_add(1, Ordering::SeqCst);
    }
  }

  fn latest_publication(dependency: &TaskDependency) -> DependencyPublication {
    dependency
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner)
      .current
      .back()
      .expect("the sentinel publication must be appended")
      .publication
      .clone()
  }

  let owner = BlockingOwnerToken {
    executor_id: u64::MAX - 300,
    frame: u64::MAX - 301,
  };
  let other_owner = BlockingOwnerToken {
    executor_id: u64::MAX - 302,
    frame: u64::MAX - 303,
  };
  let child = Arc::new(TaskDependency::default());
  for index in 0..PUBLICATION_COUNT {
    child.set_owned(BlockingDependency {
      job: BlockingJobId(1_000_000 + index as u64),
      owner: (index % 2 == 0).then_some(owner),
    });
  }
  let child_publications = child.snapshot_all_live();
  let source = child_publications[0].clone();

  let parent = Arc::new(TaskDependency::default());
  let _context = TaskDependencyGuard::enter(&parent);
  let (runnable, task) = async_task::spawn(
    futures::future::pending::<Result<ContainedTaskOutput<()>, JoinError>>(),
    |_| {},
  );
  let mut handle = JoinHandle(JoinHandleInner::Task {
    task: task.fallible(),
    awaiter: None,
    dependency: Arc::clone(&child),
  });
  let waker = futures::task::noop_waker();
  let mut cx = Context::from_waker(&waker);
  assert!(Pin::new(&mut handle).poll(&mut cx).is_pending());
  assert_eq!(
    parent.get_dependencies().len(),
    PUBLICATION_COUNT,
    "polling the child handle must propagate every current publication"
  );

  let mut wrong_claim_source = source.clone();
  wrong_claim_source.claim = Arc::new(DependencyClaim::new());
  parent.set_borrowed(&wrong_claim_source);
  let wrong_claim_publication = latest_publication(&parent);

  let mut wrong_job_source = source.clone();
  wrong_job_source.dependency.job = BlockingJobId(u64::MAX - 304);
  parent.set_borrowed(&wrong_job_source);
  let wrong_job_publication = latest_publication(&parent);

  let wrong_immediate_source = source.derived(None);
  parent.set_borrowed(&wrong_immediate_source);
  let wrong_immediate_publication = latest_publication(&parent);

  let wakes = Arc::new(AtomicUsize::new(0));
  parent.register_waiter(&Waker::from(Arc::new(CountWake(Arc::clone(&wakes)))));
  parent.reset_entry_visits();
  drop(handle);

  assert_eq!(
    wakes.load(Ordering::SeqCst),
    1,
    "one batched parent cleanup must emit one waiter notification"
  );
  assert!(
    parent.entry_visits() <= PUBLICATION_COUNT * 2 + 8,
    "detach must hash child sources once, scan the parent once, and reclaim at most one stale prefix; visits={}",
    parent.entry_visits()
  );
  assert!(
    wrong_claim_publication.is_live(),
    "claim identity must remain part of the match"
  );
  assert!(
    wrong_job_publication.is_live(),
    "job identity must remain part of the match"
  );
  assert!(
    wrong_immediate_publication.is_live(),
    "only an exact immediate-parent link may be retired"
  );

  {
    let state = parent
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    assert_eq!(state.current.len(), 3);
    // The `job_sequences` index is gone -- a blocking handle retires its own
    // entry by sequence -- so "the index retains no stale sequence" is
    // structurally impossible rather than something to assert. The
    // substantive property that assertion protected, that only the three
    // NON-matching sentinels survived the clear, is checked directly on the
    // authoritative structure.
    assert!(
      state
        .current
        .iter()
        .all(|entry| entry.publication.is_live()),
      "only the three non-matching sentinels may remain, all still live"
    );
    assert!(state.unowned_sequences.is_empty());
    assert_eq!(state.owner_sequences.len(), 1);
    assert_eq!(
      state.owner_sequences.get(&owner).map(VecDeque::len),
      Some(3)
    );
  }
  assert!(parent.has_live_owner_dependency(owner, OwnerDependencyMode::Exact));
  assert!(
    !parent.has_live_owner_dependency(other_owner, OwnerDependencyMode::Available),
    "cancelled unowned publications must not survive in availability predicates"
  );
  drop(runnable);
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn dependency_waker_and_buffered_result_drop_panics_are_independently_contained() {
  if run_in_subprocess(
    dependency_waker_and_buffered_result_drop_panics_are_independently_contained,
    "dependency cleanup and buffered result destruction must not double-panic",
  ) {
    struct PanicWake;
    impl std::task::Wake for PanicWake {
      fn wake(self: Arc<Self>) {
        panic!("intentional dependency waker panic");
      }
    }

    struct PanicOnDrop;
    impl Drop for PanicOnDrop {
      fn drop(&mut self) {
        panic!("intentional buffered blocking result destructor panic");
      }
    }

    let parent = Arc::new(TaskDependency::default());
    let dependency = BlockingDependency {
      job: BlockingJobId(u64::MAX - 1),
      owner: None,
    };
    // The handle is built by hand rather than by polling, so hand it the
    // publication token a Pending poll would have recorded; detach retires
    // the entry by sequence.
    let sequence = parent.set_owned(dependency);
    parent.register_waiter(&Waker::from(Arc::new(PanicWake)));
    let _context = TaskDependencyGuard::enter(&parent);
    let (sender, receiver) = oneshot::channel();
    let _ = sender.send(Ok::<ContainedTaskOutput<PanicOnDrop>, JoinError>(
      ContainedTaskOutput::new(PanicOnDrop, u64::MAX),
    ));
    drop(JoinHandle(JoinHandleInner::Blocking {
      receiver,
      dependency,
      published: PublishedBlockingDependencies {
        first: Some(PublishedBlockingDependency {
          state: Arc::downgrade(&parent),
          sequence,
        }),
        rest: Vec::new(),
      },
    }));
    assert_eq!(parent.get_dependency(), None);
  }
}
