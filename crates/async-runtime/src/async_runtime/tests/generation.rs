use super::*;

/// A waker that records, when its last reference drops, whether `work`'s
/// state lock was free at that moment. `Abortable` parks the waker it is
/// polled with in the abort state its handles share, so the waker drops
/// exactly where the last `AbortHandle` of that task does.
struct GenerationStateLockProbe {
  work: Weak<GenerationWork>,
  dropped_with_lock_free: Arc<Mutex<Option<bool>>>,
}

#[expect(
  clippy::manual_noop_waker,
  reason = "the test observes the waker payload's Drop"
)]
impl std::task::Wake for GenerationStateLockProbe {
  fn wake(self: Arc<Self>) {}
}

impl Drop for GenerationStateLockProbe {
  fn drop(&mut self) {
    let lock_free = self
      .work
      .upgrade()
      .is_some_and(|work| work.state.try_lock().is_ok());
    *self.dropped_with_lock_free.lock().unwrap() = Some(lock_free);
  }
}

/// Register one async task on `work` and leave the handle `work` keeps as
/// the only owner of its abort state, with a [`GenerationStateLockProbe`]
/// parked in it.
fn register_task_with_state_lock_probe(
  work: &Arc<GenerationWork>,
) -> (GenerationWorkGuard, Arc<Mutex<Option<bool>>>) {
  let (registration, guard) = work
    .try_register_async()
    .expect("an open generation must accept the task");
  let dropped_with_lock_free = Arc::new(Mutex::new(None));
  let waker = Waker::from(Arc::new(GenerationStateLockProbe {
    work: Arc::downgrade(work),
    dropped_with_lock_free: Arc::clone(&dropped_with_lock_free),
  }));
  let mut task = std::pin::pin!(Abortable::new(std::future::pending::<()>(), registration));
  assert!(
    task
      .as_mut()
      .poll(&mut Context::from_waker(&waker))
      .is_pending()
  );
  (guard, dropped_with_lock_free)
}

#[cfg(panic = "unwind")]
#[test]
fn unique_ids_fail_before_wraparound() {
  let counter = AtomicU64::new(u64::MAX - 1);
  assert_eq!(
    next_unique_id(&counter, "test id space exhausted"),
    u64::MAX - 1
  );

  let exhausted = catch_unwind(AssertUnwindSafe(|| {
    next_unique_id(&counter, "test id space exhausted");
  }));
  assert!(exhausted.is_err());
  assert_eq!(counter.load(Ordering::Relaxed), u64::MAX);
}

#[cfg(panic = "unwind")]
#[test]
fn generation_task_ids_fail_before_reusing_an_abort_handle_key() {
  let work = GenerationWork::new();
  {
    let mut state = work.state.lock().unwrap();
    state.next_task_id = u64::MAX;
  }

  let exhausted = catch_unwind(AssertUnwindSafe(|| work.try_register_async()));
  assert!(exhausted.is_err());

  let state = work.state.lock().unwrap();
  assert_eq!(state.next_task_id, u64::MAX);
  assert_eq!(state.active, 0);
  assert!(state.abort_handles.is_empty());
}

#[test]
fn generation_work_guard_drops_its_abort_handle_outside_the_state_lock() {
  // The last `AbortHandle` of a task frees its abort state and the waker
  // parked there, and a waker's drop is foreign code. Under the state lock,
  // anything that goes wrong in there -- on `wasm32-wasip1-threads`, a trap
  // in the allocator unwinds nothing -- leaves the lock held for good.
  let work = GenerationWork::new();
  let (guard, dropped_with_lock_free) = register_task_with_state_lock_probe(&work);
  assert_eq!(
    *dropped_with_lock_free.lock().unwrap(),
    None,
    "the handle the generation keeps must still own the abort state"
  );

  drop(guard);
  assert_eq!(
    *dropped_with_lock_free.lock().unwrap(),
    Some(true),
    "the guard must drop the handle it removed after releasing the state lock"
  );
}

#[test]
fn close_and_abort_takes_the_abort_handles_out_of_the_state() {
  // `abort` consumes the parked waker, so what is left to free is the abort
  // state itself. Taking the handles out at close frees it after the lock
  // is released, and a guard retiring later finds nothing to free under it.
  let work = GenerationWork::new();
  let (registration, guard) = work
    .try_register_async()
    .expect("an open generation must accept the task");
  let task = Abortable::new(std::future::pending::<()>(), registration);

  work.close_and_abort();
  assert!(task.is_aborted(), "close must abort the registered task");
  assert!(
    work.state.lock().unwrap().abort_handles.is_empty(),
    "close must take the handles out of the state, not leave them for the guards"
  );
  drop(task);
  drop(guard);
  assert_eq!(work.state.lock().unwrap().active, 0);
}
