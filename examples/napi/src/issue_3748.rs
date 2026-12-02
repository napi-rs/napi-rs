//! napi-rs#3748: env teardown (a terminated worker) finalizes a class instance while an
//! `async fn` future still borrows it (`&self`, `&mut self` or a `&T` argument). The future must
//! be cancelled (dropped) first, so the finalizer frees the instance on its own thread with the
//! env alive, and no future body runs after that.
//!
//! The futures wait on a process-wide gate, or block inside one poll. Each future copies its
//! instance id before it waits, and checks the drop log before it reads `self` again, so a freed
//! instance is counted without reading freed memory.

use std::collections::HashSet;
use std::future::poll_fn;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{LazyLock, Mutex};
use std::task::{Poll, Waker};
use std::thread::ThreadId;

use napi::bindgen_prelude::*;

const TAG: u32 = 0x00C0_FFEE;

static NEXT_ID: AtomicU32 = AtomicU32::new(1);
static STARTED: AtomicU32 = AtomicU32::new(0);
static RESUMED: AtomicU32 = AtomicU32::new(0);
static RESUMED_AFTER_DROP: AtomicU32 = AtomicU32::new(0);
static TAG_MISMATCH: AtomicU32 = AtomicU32::new(0);
static DROPPED: AtomicU32 = AtomicU32::new(0);
static FINALIZED_ON_OWNER_THREAD: AtomicU32 = AtomicU32::new(0);
static FUTURES_DROPPED: AtomicU32 = AtomicU32::new(0);
static FUTURES_DROPPED_AFTER_INSTANCE: AtomicU32 = AtomicU32::new(0);
static IN_POLL: AtomicBool = AtomicBool::new(false);
static RELEASE_POLL: AtomicBool = AtomicBool::new(false);
static RELEASE_POLL_ON_TEARDOWN: AtomicBool = AtomicBool::new(false);
static TEARDOWN_STARTED: AtomicBool = AtomicBool::new(false);
static SPAWNED_CLEANUPS: AtomicU32 = AtomicU32::new(0);
static SPAWN_IN_DROP_PANICKED: AtomicU32 = AtomicU32::new(0);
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

/// One poll that does not return until `issue3748_release_poll` is called (or, see
/// `issue3748_release_poll_on_teardown`, shortly after the env teardown started), then stays
/// pending.
async fn block_in_poll() {
  poll_fn(|_| {
    IN_POLL.store(true, Ordering::SeqCst);
    let mut teardown_seen = None;
    loop {
      if RELEASE_POLL.load(Ordering::SeqCst) {
        break;
      }
      if teardown_seen.is_none()
        && RELEASE_POLL_ON_TEARDOWN.load(Ordering::SeqCst)
        && TEARDOWN_STARTED.load(Ordering::SeqCst)
      {
        teardown_seen = Some(std::time::Instant::now());
      }
      // Long enough for the teardown hook that cancels this call to find the poll running,
      // far below the hook's 1 s wait.
      if teardown_seen.is_some_and(|seen| seen.elapsed() >= std::time::Duration::from_millis(100)) {
        break;
      }
      std::thread::sleep(std::time::Duration::from_millis(1));
    }
    IN_POLL.store(false, Ordering::SeqCst);
    Poll::<()>::Pending
  })
  .await
}

/// Makes the poll blocked in `block_in_poll` return 100 ms after this env's teardown started. The
/// env cleanup hook registered here runs before the hooks of calls made earlier (they run last
/// in, first out), so the call's own teardown hook finds the poll running and waits for it.
#[napi]
pub fn issue3748_release_poll_on_teardown(env: Env) -> Result<()> {
  RELEASE_POLL_ON_TEARDOWN.store(true, Ordering::SeqCst);
  env.add_env_cleanup_hook((), |_| {
    TEARDOWN_STARTED.store(true, Ordering::SeqCst);
  })?;
  Ok(())
}

/// Whether a future blocks inside `block_in_poll` now.
#[napi]
pub fn issue3748_in_poll() -> bool {
  IN_POLL.load(Ordering::SeqCst)
}

/// Lets the poll blocked in `block_in_poll` return.
#[napi]
pub fn issue3748_release_poll() {
  RELEASE_POLL.store(true, Ordering::SeqCst);
}

fn was_dropped(id: u32) -> bool {
  DROPPED_IDS.lock().unwrap().contains(&id)
}

/// Counts the drop of the future that owns it, and whether its instance was freed before.
struct FutureGuard(u32);

impl Drop for FutureGuard {
  fn drop(&mut self) {
    if was_dropped(self.0) {
      FUTURES_DROPPED_AFTER_INSTANCE.fetch_add(1, Ordering::SeqCst);
    }
    FUTURES_DROPPED.fetch_add(1, Ordering::SeqCst);
  }
}

/// Like a pooled connection: its drop spawns a task on the async runtime that returns it to the
/// pool, which needs a runtime context on the dropping thread.
struct SpawnOnDrop;

impl Drop for SpawnOnDrop {
  fn drop(&mut self) {
    let spawned = std::panic::catch_unwind(|| {
      tokio::spawn(async {
        SPAWNED_CLEANUPS.fetch_add(1, Ordering::SeqCst);
      });
    });
    if spawned.is_err() {
      SPAWN_IN_DROP_PANICKED.fetch_add(1, Ordering::SeqCst);
    }
  }
}

/// Reads `pending` unless it was dropped meanwhile.
fn read_after_wait(id: u32, pending: &Issue3748Pending) -> u32 {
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

/// Waits at the gate, then reads `pending`.
async fn wait_then_read(id: u32, pending: &Issue3748Pending) -> u32 {
  let _guard = FutureGuard(id);
  STARTED.fetch_add(1, Ordering::SeqCst);
  pass_gate().await;
  read_after_wait(id, pending)
}

#[napi(custom_finalize)]
pub struct Issue3748Pending {
  id: u32,
  tag: u32,
  count: u32,
  owner: ThreadId,
}

impl Drop for Issue3748Pending {
  fn drop(&mut self) {
    DROPPED_IDS.lock().unwrap().insert(self.id);
    DROPPED.fetch_add(1, Ordering::SeqCst);
  }
}

impl ObjectFinalize for Issue3748Pending {
  fn finalize(self, env: Env) -> Result<()> {
    if !env.raw().is_null() && std::thread::current().id() == self.owner {
      FINALIZED_ON_OWNER_THREAD.fetch_add(1, Ordering::SeqCst);
    }
    Ok(())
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
      owner: std::thread::current().id(),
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

  /// Holds a value whose drop spawns a task, and waits at the gate.
  #[napi]
  pub async fn wait_spawning_on_drop(&self) -> u32 {
    let _conn = SpawnOnDrop;
    let id = self.id;
    wait_then_read(id, self).await
  }

  /// Blocks a runtime thread inside one poll (see `issue3748_release_poll`).
  #[napi]
  pub async fn wait_in_poll(&self) -> u32 {
    let id = self.id;
    let _guard = FutureGuard(id);
    STARTED.fetch_add(1, Ordering::SeqCst);
    block_in_poll().await;
    read_after_wait(id, self)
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
  pub finalized_on_owner_thread: u32,
  pub futures_dropped: u32,
  pub futures_dropped_after_instance: u32,
  pub spawned_cleanups: u32,
  pub spawn_in_drop_panicked: u32,
}

#[napi]
pub fn issue3748_counters() -> Issue3748Counters {
  Issue3748Counters {
    started: STARTED.load(Ordering::SeqCst),
    resumed: RESUMED.load(Ordering::SeqCst),
    resumed_after_drop: RESUMED_AFTER_DROP.load(Ordering::SeqCst),
    tag_mismatch: TAG_MISMATCH.load(Ordering::SeqCst),
    dropped: DROPPED.load(Ordering::SeqCst),
    finalized_on_owner_thread: FINALIZED_ON_OWNER_THREAD.load(Ordering::SeqCst),
    futures_dropped: FUTURES_DROPPED.load(Ordering::SeqCst),
    futures_dropped_after_instance: FUTURES_DROPPED_AFTER_INSTANCE.load(Ordering::SeqCst),
    spawned_cleanups: SPAWNED_CLEANUPS.load(Ordering::SeqCst),
    spawn_in_drop_panicked: SPAWN_IN_DROP_PANICKED.load(Ordering::SeqCst),
  }
}
