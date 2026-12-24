use super::*;

#[cfg(napi_runtime_os_threads)]
struct PanickingJoinAwaiter {
  wakes: Arc<AtomicUsize>,
  drops: Arc<AtomicUsize>,
}

#[cfg(napi_runtime_os_threads)]
impl std::task::Wake for PanickingJoinAwaiter {
  fn wake(self: Arc<Self>) {
    self.wakes.fetch_add(1, Ordering::SeqCst);
    panic!("intentional JoinHandle awaiter wake panic");
  }

  fn wake_by_ref(self: &Arc<Self>) {
    self.wakes.fetch_add(1, Ordering::SeqCst);
    panic!("intentional JoinHandle awaiter wake-by-ref panic");
  }
}

#[cfg(napi_runtime_os_threads)]
impl Drop for PanickingJoinAwaiter {
  fn drop(&mut self) {
    self.drops.fetch_add(1, Ordering::SeqCst);
    panic!("intentional JoinHandle awaiter destructor panic");
  }
}

#[cfg(napi_runtime_os_threads)]
fn panicking_join_awaiter_waker(wakes: Arc<AtomicUsize>, drops: Arc<AtomicUsize>) -> Waker {
  Waker::from(Arc::new(PanickingJoinAwaiter { wakes, drops }))
}

#[cfg(napi_runtime_os_threads)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum JoinAwaiterWakerEventKind {
  Clone,
  Wake,
  WakeByRef,
  Drop,
}

#[cfg(napi_runtime_os_threads)]
struct JoinAwaiterWakerState {
  events: Mutex<Vec<(JoinAwaiterWakerEventKind, Option<u64>)>>,
}

#[cfg(napi_runtime_os_threads)]
impl JoinAwaiterWakerState {
  fn record(&self, kind: JoinAwaiterWakerEventKind) {
    self
      .events
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner)
      .push((kind, active_runtime_generation()));
  }

  fn clear(&self) {
    self
      .events
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner)
      .clear();
  }

  fn snapshot(&self) -> Vec<(JoinAwaiterWakerEventKind, Option<u64>)> {
    self
      .events
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner)
      .clone()
  }
}

#[cfg(napi_runtime_os_threads)]
struct JoinAwaiterWakerToken {
  state: Arc<JoinAwaiterWakerState>,
}

#[cfg(napi_runtime_os_threads)]
unsafe fn clone_join_awaiter_waker(data: *const ()) -> std::task::RawWaker {
  let token = unsafe { &*data.cast::<JoinAwaiterWakerToken>() };
  token.state.record(JoinAwaiterWakerEventKind::Clone);
  let clone = Box::new(JoinAwaiterWakerToken {
    state: Arc::clone(&token.state),
  });
  std::task::RawWaker::new(Box::into_raw(clone).cast(), &JOIN_AWAITER_WAKER_VTABLE)
}

#[cfg(napi_runtime_os_threads)]
unsafe fn wake_join_awaiter_waker(data: *const ()) {
  let token = unsafe { Box::from_raw(data.cast_mut().cast::<JoinAwaiterWakerToken>()) };
  token.state.record(JoinAwaiterWakerEventKind::Wake);
}

#[cfg(napi_runtime_os_threads)]
unsafe fn wake_join_awaiter_waker_by_ref(data: *const ()) {
  let token = unsafe { &*data.cast::<JoinAwaiterWakerToken>() };
  token.state.record(JoinAwaiterWakerEventKind::WakeByRef);
}

#[cfg(napi_runtime_os_threads)]
unsafe fn drop_join_awaiter_waker(data: *const ()) {
  let token = unsafe { Box::from_raw(data.cast_mut().cast::<JoinAwaiterWakerToken>()) };
  token.state.record(JoinAwaiterWakerEventKind::Drop);
}

#[cfg(napi_runtime_os_threads)]
static JOIN_AWAITER_WAKER_VTABLE: std::task::RawWakerVTable = std::task::RawWakerVTable::new(
  clone_join_awaiter_waker,
  wake_join_awaiter_waker,
  wake_join_awaiter_waker_by_ref,
  drop_join_awaiter_waker,
);

#[cfg(napi_runtime_os_threads)]
fn join_awaiter_waker(state: Arc<JoinAwaiterWakerState>) -> Waker {
  let token = Box::new(JoinAwaiterWakerToken { state });
  let raw = std::task::RawWaker::new(Box::into_raw(token).cast(), &JOIN_AWAITER_WAKER_VTABLE);
  unsafe { Waker::from_raw(raw) }
}

// Builds the `JoinHandleInner::Task` literal directly, whose `dependency`
// field only exists where the MultiThread machinery is compiled in.
#[cfg(napi_runtime_os_threads)]
#[test]
fn dropping_join_handle_detaches_task_like_tokio() {
  let completed = Arc::new(AtomicBool::new(false));
  let completed_task = Arc::clone(&completed);
  let (runnable, task) = async_task::spawn(
    async move {
      completed_task.store(true, Ordering::SeqCst);
      Ok::<ContainedTaskOutput<()>, JoinError>(ContainedTaskOutput::new((), u64::MAX))
    },
    |_| {},
  );
  let handle = JoinHandle(JoinHandleInner::Task {
    task: task.fallible(),
    awaiter: None,
    dependency: Arc::new(TaskDependency::default()),
  });

  drop(handle);
  runnable.run();
  assert!(completed.load(Ordering::SeqCst));
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn join_handle_completion_contains_panicking_awaiter_wake_and_drop() {
  if run_in_subprocess(
    join_handle_completion_contains_panicking_awaiter_wake_and_drop,
    "a panicking JoinHandle completion awaiter must not abort the process",
  ) {
    let wakes = Arc::new(AtomicUsize::new(0));
    let drops = Arc::new(AtomicUsize::new(0));
    let (runnable, task) = async_task::spawn(
      async { Ok::<ContainedTaskOutput<()>, JoinError>(ContainedTaskOutput::new((), u64::MAX)) },
      |_| {},
    );
    let mut handle = JoinHandle(JoinHandleInner::Task {
      task: task.fallible(),
      awaiter: None,
      dependency: Arc::new(TaskDependency::default()),
    });
    let waker = panicking_join_awaiter_waker(Arc::clone(&wakes), Arc::clone(&drops));
    {
      let mut cx = Context::from_waker(&waker);
      assert!(Pin::new(&mut handle).poll(&mut cx).is_pending());
    }
    drop(waker);

    runnable.run();

    let waker = futures::task::noop_waker();
    let mut cx = Context::from_waker(&waker);
    assert!(matches!(
      Pin::new(&mut handle).poll(&mut cx),
      Poll::Ready(Ok(()))
    ));
    assert_eq!(
      drops.load(Ordering::SeqCst),
      1,
      "a completed handle must not retain the caller's awaiter"
    );
    drop(handle);
    assert!(wakes.load(Ordering::SeqCst) >= 1);
    assert_eq!(drops.load(Ordering::SeqCst), 1);
  }
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn join_handle_shutdown_contains_panicking_awaiter_wake_and_drop() {
  if run_in_subprocess(
    join_handle_shutdown_contains_panicking_awaiter_wake_and_drop,
    "a panicking JoinHandle shutdown awaiter must not abort the process",
  ) {
    let controller = multi_thread_controller("join-awaiter-shutdown", 2, 1);
    let wakes = Arc::new(AtomicUsize::new(0));
    let drops = Arc::new(AtomicUsize::new(0));
    let mut handle = controller.spawn(std::future::pending::<()>());
    let waker = panicking_join_awaiter_waker(Arc::clone(&wakes), Arc::clone(&drops));
    {
      let mut cx = Context::from_waker(&waker);
      assert!(Pin::new(&mut handle).poll(&mut cx).is_pending());
    }
    drop(waker);

    controller
      .shutdown()
      .expect("shutdown must survive the hostile awaiter");
    drop(handle);
    assert!(wakes.load(Ordering::SeqCst) >= 1);
    assert_eq!(drops.load(Ordering::SeqCst), 1);
  }
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn join_handle_awaiter_completion_retains_its_registered_generation_after_restart() {
  let controller = multi_thread_controller("join-awaiter-completion-generation", 2, 1);
  let mut handle = controller.spawn(std::future::pending::<()>());
  let old_generation = controller.backend().generation();
  let state = Arc::new(JoinAwaiterWakerState {
    events: Mutex::new(Vec::new()),
  });
  let waker = {
    let _generation = RuntimeGenerationGuard::enter(old_generation);
    join_awaiter_waker(Arc::clone(&state))
  };
  {
    let _generation = RuntimeGenerationGuard::enter(old_generation);
    let mut cx = Context::from_waker(&waker);
    assert!(Pin::new(&mut handle).poll(&mut cx).is_pending());
  }
  {
    let _generation = RuntimeGenerationGuard::enter(old_generation);
    drop(waker);
  }

  controller
    .shutdown()
    .expect("the first generation must stop");
  controller.start().expect("the runtime must restart");
  let new_generation = controller.backend().generation();
  assert_ne!(new_generation, old_generation);
  state.clear();

  let replacement = futures::task::noop_waker();
  {
    let _generation = RuntimeGenerationGuard::enter(new_generation);
    let mut cx = Context::from_waker(&replacement);
    assert!(matches!(
      Pin::new(&mut handle).poll(&mut cx),
      Poll::Ready(Err(_))
    ));
  }

  let events = state.snapshot();
  assert!(
    !events.is_empty(),
    "completion must retire the registered awaiter waker"
  );
  assert!(
    events.iter().all(|(kind, generation)| {
      *kind == JoinAwaiterWakerEventKind::Drop && *generation == Some(old_generation)
    }),
    "old-generation awaiter retirement escaped its generation: {events:?}"
  );
  controller
    .shutdown()
    .expect("the replacement generation must stop");
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn dropping_join_handle_retains_awaiter_generation_after_restart() {
  let controller = multi_thread_controller("join-awaiter-drop-generation", 2, 1);
  let mut handle = controller.spawn(std::future::pending::<()>());
  let old_generation = controller.backend().generation();
  let state = Arc::new(JoinAwaiterWakerState {
    events: Mutex::new(Vec::new()),
  });
  let waker = {
    let _generation = RuntimeGenerationGuard::enter(old_generation);
    join_awaiter_waker(Arc::clone(&state))
  };
  {
    let _generation = RuntimeGenerationGuard::enter(old_generation);
    let mut cx = Context::from_waker(&waker);
    assert!(Pin::new(&mut handle).poll(&mut cx).is_pending());
  }
  {
    let _generation = RuntimeGenerationGuard::enter(old_generation);
    drop(waker);
  }

  controller
    .shutdown()
    .expect("the first generation must stop");
  controller.start().expect("the runtime must restart");
  let new_generation = controller.backend().generation();
  assert_ne!(new_generation, old_generation);
  state.clear();

  {
    let _generation = RuntimeGenerationGuard::enter(new_generation);
    drop(handle);
  }

  let events = state.snapshot();
  assert!(
    !events.is_empty(),
    "handle drop must retire the registered awaiter waker"
  );
  assert!(
    events.iter().all(|(kind, generation)| {
      *kind == JoinAwaiterWakerEventKind::Drop && *generation == Some(old_generation)
    }),
    "old-generation awaiter destruction escaped its generation: {events:?}"
  );
  controller
    .shutdown()
    .expect("the replacement generation must stop");
}
