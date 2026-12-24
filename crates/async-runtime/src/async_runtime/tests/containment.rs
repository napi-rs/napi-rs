use super::*;

#[cfg(panic = "unwind")]
#[test]
fn caught_panic_payload_destructor_runs() {
  struct DropSignal(Arc<AtomicBool>);

  impl Drop for DropSignal {
    fn drop(&mut self) {
      self.0.store(true, Ordering::SeqCst);
    }
  }

  let dropped = Arc::new(AtomicBool::new(false));
  let payload = DropSignal(Arc::clone(&dropped));

  assert!(
    catch_unwind_contained(|| -> () { std::panic::panic_any(payload) }).is_none(),
    "the original panic must remain contained"
  );
  assert!(
    dropped.load(Ordering::SeqCst),
    "an ordinary caught panic payload must be destroyed"
  );
}

#[cfg(panic = "unwind")]
#[test]
fn hostile_caught_panic_payload_destructor_remains_contained() {
  struct PanicOnDrop(Arc<AtomicBool>);

  impl Drop for PanicOnDrop {
    fn drop(&mut self) {
      self.0.store(true, Ordering::SeqCst);
      panic!("caught panic payload destructor escaped");
    }
  }

  let dropped = Arc::new(AtomicBool::new(false));
  let payload = PanicOnDrop(Arc::clone(&dropped));
  let result = catch_unwind(AssertUnwindSafe(|| {
    catch_unwind_contained(|| -> () { std::panic::panic_any(payload) })
  }));

  assert!(
    result.is_ok(),
    "the payload destructor's nested panic must remain contained"
  );
  assert!(
    result.unwrap().is_none(),
    "the original panic must remain contained"
  );
  assert!(
    dropped.load(Ordering::SeqCst),
    "the hostile payload destructor must be attempted"
  );
}

#[cfg(panic = "unwind")]
#[test]
fn contained_waker_separates_wake_and_drop_panics() {
  struct PanicWakeAndDrop;

  impl std::task::Wake for PanicWakeAndDrop {
    fn wake(self: Arc<Self>) {
      panic!("intentional consuming wake panic");
    }

    fn wake_by_ref(self: &Arc<Self>) {
      panic!("intentional borrowed wake panic");
    }
  }

  impl Drop for PanicWakeAndDrop {
    fn drop(&mut self) {
      panic!("intentional RawWaker destructor panic");
    }
  }

  wake_waker_contained(Waker::from(Arc::new(PanicWakeAndDrop)));
}
