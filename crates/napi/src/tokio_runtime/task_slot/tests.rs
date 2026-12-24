use std::future::Future;
use std::pin::Pin;
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex, RwLock};
use std::task::{Context, Poll, Wake, Waker};
use std::time::Duration;

use super::*;
use crate::js_values::{CancelOnTeardown, FinalizeCallback};
use crate::tokio_runtime::execute::TaskFuture;
use crate::Error;

/// Counts its drops and the thread it was dropped on.
struct DropLog(Arc<Mutex<Vec<std::thread::ThreadId>>>);

impl Drop for DropLog {
  fn drop(&mut self) {
    self.0.lock().unwrap().push(std::thread::current().id());
  }
}

struct CountWake(AtomicUsize);

impl Wake for CountWake {
  fn wake(self: Arc<Self>) {
    self.0.fetch_add(1, Ordering::SeqCst);
  }
}

/// A slot whose future stays pending, with a settle-time callback that counts its runs. The
/// slot only points to the callback: like the deferred, `Slot` owns it.
struct Slot {
  slot: Arc<TaskSlot>,
  _finalize: FinalizeCallback,
}

impl std::ops::Deref for Slot {
  type Target = Arc<TaskSlot>;
  fn deref(&self) -> &Arc<TaskSlot> {
    &self.slot
  }
}

fn slot_with(fut: impl Future<Output = ()> + Send + 'static) -> (Slot, Arc<AtomicUsize>) {
  let finalized = Arc::new(AtomicUsize::new(0));
  let counter = finalized.clone();
  let callback: Box<dyn FnOnce(sys::napi_env)> = Box::new(move |_| {
    counter.fetch_add(1, Ordering::SeqCst);
  });
  #[allow(clippy::arc_with_non_send_sync)]
  let finalize: FinalizeCallback = Arc::new(RwLock::new(Some(callback)));
  let erased: ErasedFuture = Box::pin(async move {
    fut.await;
    Err((Error::from_reason("unreachable"), None))
  });
  let slot = Arc::new(TaskSlot {
    state: std::sync::atomic::AtomicU8::new(0),
    fut: std::cell::UnsafeCell::new(Some(erased)),
    waker: std::cell::UnsafeCell::new(None),
    finalize: Arc::downgrade(&finalize),
    #[cfg(feature = "tokio_rt")]
    on_built_in_runtime: std::sync::atomic::AtomicBool::new(true),
  });
  (
    Slot {
      slot,
      _finalize: finalize,
    },
    finalized,
  )
}

fn task(slot: &Arc<TaskSlot>) -> TaskFuture {
  TaskFuture {
    fut: None,
    slot: Some(slot.clone()),
  }
}

#[test]
fn teardown_drops_an_idle_future_then_releases_and_wakes() {
  let drops = Arc::new(Mutex::new(Vec::new()));
  let log = DropLog(drops.clone());
  let (slot, finalized) = slot_with(async move {
    let _log = log;
    std::future::pending::<()>().await
  });
  let mut task = task(&slot);
  let wakes = Arc::new(CountWake(AtomicUsize::new(0)));
  let waker = Waker::from(wakes.clone());
  let mut cx = Context::from_waker(&waker);
  assert!(Pin::new(&mut task).poll(&mut cx).is_pending());

  slot.cancel_on_teardown(ptr::null_mut());
  assert_eq!(*drops.lock().unwrap(), [std::thread::current().id()]);
  assert_eq!(finalized.load(Ordering::SeqCst), 1);
  assert_eq!(wakes.0.load(Ordering::SeqCst), 1);
  // The woken task finishes as cancelled; the future is not touched again.
  assert!(matches!(
    Pin::new(&mut task).poll(&mut cx),
    Poll::Ready(Err(_))
  ));
  drop(task);
  assert_eq!(drops.lock().unwrap().len(), 1);
}

#[test]
fn teardown_takes_a_slot_whose_poll_finished_at_the_deadline() {
  let (slot, _) = slot_with(std::future::pending::<()>());
  // A poll that returned ready leaves `SLOT_BUSY | SLOT_DONE`: the future is gone.
  slot.state.store(SLOT_BUSY | SLOT_DONE, Ordering::SeqCst);
  assert!(slot.stop_waiting());
  // A poll that still runs keeps the future.
  let (slot, _) = slot_with(std::future::pending::<()>());
  slot.state.store(SLOT_BUSY, Ordering::SeqCst);
  assert!(!slot.stop_waiting());
  assert_eq!(slot.state.load(Ordering::SeqCst), SLOT_BUSY | SLOT_GAVE_UP);
  // A free slot is taken.
  let (slot, _) = slot_with(std::future::pending::<()>());
  assert!(slot.stop_waiting());
  assert_eq!(slot.state.load(Ordering::SeqCst), SLOT_GAVE_UP | SLOT_DONE);
}

#[test]
fn teardown_waits_for_a_poll_on_another_thread() {
  let drops = Arc::new(Mutex::new(Vec::new()));
  let log = DropLog(drops.clone());
  let (entered_tx, entered_rx) = mpsc::channel();
  let release = Arc::new(AtomicBool::new(false));
  let release_in_poll = release.clone();
  let (slot, finalized) = slot_with(async move {
    let _log = log;
    std::future::poll_fn(move |_| {
      let _ = entered_tx.send(());
      while !release_in_poll.load(Ordering::SeqCst) {
        std::thread::sleep(Duration::from_millis(1));
      }
      Poll::<()>::Pending
    })
    .await
  });
  let mut task = task(&slot);
  let poller = std::thread::spawn(move || {
    let mut cx = Context::from_waker(Waker::noop());
    let first = Pin::new(&mut task).poll(&mut cx).is_pending();
    (first, task)
  });
  entered_rx.recv().unwrap();
  // The poll returns only once the hook found it running. The long wait stands for "until the
  // poll returns": a slow machine must not turn this into the give-up case.
  let mut saw_busy = false;
  let deadline = std::time::Instant::now() + Duration::from_secs(60);
  assert!(slot.claim_until(
    || deadline,
    || {
      if !saw_busy {
        saw_busy = true;
        release.store(true, Ordering::SeqCst);
      }
    }
  ));
  assert!(saw_busy);
  slot.cancel_claimed(ptr::null_mut());
  // The poll returned the future to the slot, and the hook dropped it here.
  assert_eq!(*drops.lock().unwrap(), [std::thread::current().id()]);
  assert_eq!(finalized.load(Ordering::SeqCst), 1);
  let (first, task) = poller.join().unwrap();
  assert!(first);
  drop(task);
  assert_eq!(drops.lock().unwrap().len(), 1);
}

#[test]
fn teardown_gives_up_on_a_poll_that_does_not_return() {
  let drops = Arc::new(Mutex::new(Vec::new()));
  let log = DropLog(drops.clone());
  let (entered_tx, entered_rx) = mpsc::channel();
  let release = Arc::new(AtomicBool::new(false));
  let release_in_poll = release.clone();
  let (slot, finalized) = slot_with(async move {
    let _log = log;
    std::future::poll_fn(move |_| {
      let _ = entered_tx.send(());
      while !release_in_poll.load(Ordering::SeqCst) {
        std::thread::sleep(Duration::from_millis(1));
      }
      Poll::<()>::Pending
    })
    .await
  });
  let mut task = task(&slot);
  let poller = std::thread::spawn(move || {
    let mut cx = Context::from_waker(Waker::noop());
    let poll = Pin::new(&mut task).poll(&mut cx);
    (
      matches!(poll, Poll::Ready(Err(_))),
      std::thread::current().id(),
    )
  });
  entered_rx.recv().unwrap();
  slot.cancel_on_teardown(ptr::null_mut());
  // Gave up: the borrows stay held, the future alive.
  assert!(drops.lock().unwrap().is_empty());
  assert_eq!(finalized.load(Ordering::SeqCst), 0);
  release.store(true, Ordering::SeqCst);
  let (cancelled, poller_thread) = poller.join().unwrap();
  // The poll dropped the future when it returned, on its thread.
  assert!(cancelled);
  assert_eq!(*drops.lock().unwrap(), [poller_thread]);
  assert_eq!(finalized.load(Ordering::SeqCst), 0);
}

/// A waker whose `wake` panics, or whose drop panics when it is the last one.
struct PanickingWake {
  on_wake: bool,
}

impl Wake for PanickingWake {
  fn wake(self: Arc<Self>) {
    if self.on_wake {
      panic!("executor wake panicked");
    }
  }
}

impl Drop for PanickingWake {
  fn drop(&mut self) {
    if !self.on_wake {
      panic!("executor waker drop panicked");
    }
  }
}

#[test]
fn teardown_contains_a_panicking_wake() {
  let (slot, finalized) = slot_with(std::future::pending::<()>());
  let mut task = task(&slot);
  let waker = Waker::from(Arc::new(PanickingWake { on_wake: true }));
  assert!(Pin::new(&mut task)
    .poll(&mut Context::from_waker(&waker))
    .is_pending());
  // Would unwind into the `extern "C"` hook, and abort.
  let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
    slot.cancel_on_teardown(ptr::null_mut())
  }));
  assert!(result.is_ok());
  assert_eq!(finalized.load(Ordering::SeqCst), 1);
}

#[test]
fn a_panicking_waker_drop_still_marks_the_slot_done() {
  let drops = Arc::new(Mutex::new(Vec::new()));
  let log = DropLog(drops.clone());
  let (slot, _) = slot_with(async move {
    let _log = log;
    std::future::pending::<()>().await
  });
  let mut task = task(&slot);
  let waker = Waker::from(Arc::new(PanickingWake { on_wake: false }));
  assert!(Pin::new(&mut task)
    .poll(&mut Context::from_waker(&waker))
    .is_pending());
  // The slot now holds the last waker.
  let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || drop(waker)));
  assert!(result.is_ok());
  let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || drop(task)));
  assert!(result.is_ok());
  assert_eq!(drops.lock().unwrap().len(), 1);
  assert_ne!(slot.state.load(Ordering::SeqCst) & SLOT_DONE, 0);
}

/// The hooks of one env teardown share one budget: 8 stuck polls make it wait about one
/// budget, not 8. Every hook gives up, and the stuck polls keep their futures.
#[test]
fn stuck_polls_of_one_env_share_one_budget() {
  const K: usize = 8;
  let env = 0x6000usize as sys::napi_env;
  let registration = crate::bindgen_runtime::env_registration::register_for_test(env);
  let release = Arc::new(AtomicBool::new(false));
  let mut slots = Vec::new();
  let mut pollers = Vec::new();
  for _ in 0..K {
    let (entered_tx, entered_rx) = mpsc::channel();
    let release_in_poll = release.clone();
    let (slot, finalized) = slot_with(async move {
      std::future::poll_fn(move |_| {
        let _ = entered_tx.send(());
        while !release_in_poll.load(Ordering::SeqCst) {
          std::thread::sleep(Duration::from_millis(1));
        }
        Poll::<()>::Pending
      })
      .await
    });
    let mut task = task(&slot);
    pollers.push(std::thread::spawn(move || {
      let mut cx = Context::from_waker(Waker::noop());
      matches!(Pin::new(&mut task).poll(&mut cx), Poll::Ready(Err(_)))
    }));
    entered_rx.recv().unwrap();
    slots.push((slot, finalized));
  }
  let start = std::time::Instant::now();
  for (slot, _) in &slots {
    slot.cancel_on_teardown(env);
  }
  let waited = start.elapsed();
  release.store(true, Ordering::SeqCst);
  for poller in pollers {
    // Each poll found the hook gone and dropped its future.
    assert!(poller.join().unwrap());
  }
  crate::bindgen_runtime::env_registration::unregister_for_test(registration);
  for (_, finalized) in &slots {
    assert_eq!(finalized.load(Ordering::SeqCst), 0);
  }
  assert!(waited >= TEARDOWN_CANCEL_BUDGET, "{waited:?}");
  // K budgets would be 800 ms.
  assert!(waited < TEARDOWN_CANCEL_BUDGET * 4, "{waited:?}");
}

#[test]
fn a_dropped_task_drops_its_future_at_once() {
  let drops = Arc::new(Mutex::new(Vec::new()));
  let log = DropLog(drops.clone());
  let (slot, finalized) = slot_with(async move {
    let _log = log;
    std::future::pending::<()>().await
  });
  let mut task = task(&slot);
  let mut cx = Context::from_waker(Waker::noop());
  assert!(Pin::new(&mut task).poll(&mut cx).is_pending());
  drop(task);
  // Not when the hook's `Arc` goes: the deferred drops after the task.
  assert_eq!(drops.lock().unwrap().len(), 1);
  // A later teardown finds the slot empty, and releases the borrows.
  slot.cancel_on_teardown(ptr::null_mut());
  assert_eq!(drops.lock().unwrap().len(), 1);
  assert_eq!(finalized.load(Ordering::SeqCst), 1);
}

/// A slot whose future returned ready, and that output, which the settle has not handed off
/// yet: the hook finds the slot done.
fn ready_slot() -> (Slot, Arc<AtomicUsize>, Poll<ErasedOutput>) {
  let (slot, finalized) = slot_with(std::future::ready(()));
  let mut task = task(&slot);
  let output = Pin::new(&mut task).poll(&mut Context::from_waker(Waker::noop()));
  assert!(output.is_ready());
  assert_eq!(
    slot.state.load(Ordering::SeqCst),
    SLOT_BUSY | SLOT_READY | SLOT_DONE
  );
  let no_deadline = || -> std::time::Instant { unreachable!("the slot is done: no wait") };
  assert!(slot.claim_until(no_deadline, || unreachable!("no poll runs")));
  (slot, finalized, output)
}

#[test]
fn teardown_releases_after_the_output_of_a_ready_future_is_handed_off() {
  let (slot, finalized, output) = ready_slot();
  let mut waits = 0;
  let deadline = std::time::Instant::now() + Duration::from_secs(60);
  slot.cancel_claimed_until(
    ptr::null_mut(),
    || deadline,
    || {
      waits += 1;
      // The output may still borrow the instance: nothing is released yet.
      assert_eq!(finalized.load(Ordering::SeqCst), 0);
      // The settle queues (or drops) the output.
      slot.state.fetch_or(SLOT_HANDED_OFF, Ordering::SeqCst);
    },
  );
  assert_eq!(waits, 1);
  assert_eq!(finalized.load(Ordering::SeqCst), 1);
  drop(output);

  // Handed off before the hook came: released at once.
  let (slot, finalized, output) = ready_slot();
  drop(output);
  slot.state.fetch_or(SLOT_HANDED_OFF, Ordering::SeqCst);
  slot.cancel_claimed_until(
    ptr::null_mut(),
    || -> std::time::Instant { unreachable!("handed off: no wait") },
    || unreachable!("handed off: no wait"),
  );
  assert_eq!(finalized.load(Ordering::SeqCst), 1);
}

#[test]
fn teardown_leaves_the_borrows_held_when_the_hand_off_misses_the_budget() {
  let (slot, finalized, output) = ready_slot();
  let mut waits = 0;
  // The budget is spent: the hook does not wait, and does not release.
  slot.cancel_claimed_until(ptr::null_mut(), std::time::Instant::now, || waits += 1);
  assert_eq!(waits, 1);
  assert_eq!(finalized.load(Ordering::SeqCst), 0);
  drop(output);
}
