//! napi-rs#3748: env teardown (a terminated worker) must not free a class instance while an
//! `async fn` future still borrows it (`&self`, `&mut self` or a `&T` argument).
//!
//! The futures wait on a process-wide gate. The test terminates the worker while they wait,
//! then opens the gate. Each future copies its instance id before it waits, and after the gate
//! it checks the drop log before it reads `self` again, so a freed instance is counted without
//! reading freed memory.

use std::collections::HashSet;
use std::future::poll_fn;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{LazyLock, Mutex};
use std::task::{Poll, Waker};

const TAG: u32 = 0x00C0_FFEE;

static NEXT_ID: AtomicU32 = AtomicU32::new(1);
static STARTED: AtomicU32 = AtomicU32::new(0);
static RESUMED: AtomicU32 = AtomicU32::new(0);
static RESUMED_AFTER_DROP: AtomicU32 = AtomicU32::new(0);
static TAG_MISMATCH: AtomicU32 = AtomicU32::new(0);
static DROPPED: AtomicU32 = AtomicU32::new(0);
static DROPPED_IDS: LazyLock<Mutex<HashSet<u32>>> = LazyLock::new(Default::default);

/// Permits and the wakers of the futures that wait for one.
static GATE: Mutex<(u32, Vec<Waker>)> = Mutex::new((0, Vec::new()));

async fn pass_gate() {
  poll_fn(|cx| {
    let mut gate = GATE.lock().unwrap();
    if gate.0 > 0 {
      gate.0 -= 1;
      Poll::Ready(())
    } else {
      gate.1.push(cx.waker().clone());
      Poll::Pending
    }
  })
  .await
}

/// Lets `permits` waiting futures go on.
#[napi]
pub fn issue3748_open_gate(permits: u32) {
  let wakers = {
    let mut gate = GATE.lock().unwrap();
    gate.0 += permits;
    std::mem::take(&mut gate.1)
  };
  for waker in wakers {
    waker.wake();
  }
}

fn was_dropped(id: u32) -> bool {
  DROPPED_IDS.lock().unwrap().contains(&id)
}

/// Waits at the gate, then reads `pending` unless it was dropped meanwhile.
async fn wait_then_read(id: u32, pending: &Issue3748Pending) -> u32 {
  STARTED.fetch_add(1, Ordering::SeqCst);
  pass_gate().await;
  if was_dropped(id) {
    // Use after free: `pending` points to freed memory. Do not read it.
    RESUMED_AFTER_DROP.fetch_add(1, Ordering::SeqCst);
    return 0;
  }
  if pending.tag != TAG {
    TAG_MISMATCH.fetch_add(1, Ordering::SeqCst);
  }
  RESUMED.fetch_add(1, Ordering::SeqCst);
  pending.tag
}

#[napi]
pub struct Issue3748Pending {
  id: u32,
  tag: u32,
  count: u32,
  _pad: [u64; 6],
}

impl Drop for Issue3748Pending {
  fn drop(&mut self) {
    DROPPED_IDS.lock().unwrap().insert(self.id);
    DROPPED.fetch_add(1, Ordering::SeqCst);
  }
}

#[napi]
impl Issue3748Pending {
  #[napi(constructor)]
  pub fn new() -> Self {
    Self {
      id: NEXT_ID.fetch_add(1, Ordering::SeqCst),
      tag: TAG,
      count: 0,
      _pad: [0; 6],
    }
  }

  #[napi]
  pub async fn wait(&self) -> u32 {
    let id = self.id;
    wait_then_read(id, self).await
  }

  #[napi]
  pub async unsafe fn wait_mut(&mut self) -> u32 {
    let id = self.id;
    let tag = wait_then_read(id, self).await;
    if tag == TAG {
      self.count += 1;
    }
    tag
  }

  /// A synchronous `&mut self` call: fails while another borrow of this address is active.
  #[napi]
  pub fn bump(&mut self) -> u32 {
    self.count += 1;
    self.count
  }
}

#[napi]
pub async fn issue3748_wait_arg(pending: &Issue3748Pending) -> u32 {
  let id = pending.id;
  wait_then_read(id, pending).await
}

#[napi(object)]
pub struct Issue3748Counters {
  pub started: u32,
  pub resumed: u32,
  pub resumed_after_drop: u32,
  pub tag_mismatch: u32,
  pub dropped: u32,
}

#[napi]
pub fn issue3748_counters() -> Issue3748Counters {
  Issue3748Counters {
    started: STARTED.load(Ordering::SeqCst),
    resumed: RESUMED.load(Ordering::SeqCst),
    resumed_after_drop: RESUMED_AFTER_DROP.load(Ordering::SeqCst),
    tag_mismatch: TAG_MISMATCH.load(Ordering::SeqCst),
    dropped: DROPPED.load(Ordering::SeqCst),
  }
}
