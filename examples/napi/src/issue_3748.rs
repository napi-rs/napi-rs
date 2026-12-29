//! napi-rs#3748: env teardown (a terminated worker) finalizes a class instance while an
//! `async fn` future still borrows it (`&self`, `&mut self` or a `&T` argument). The future must
//! be cancelled (dropped) first, so the finalizer frees the instance on its own thread with the
//! env alive, and no future body runs after that.
//!
//! The same holds for an `External` that a future borrows (`&External<T>`): its payload is freed
//! only after the borrow is released.
//!
//! The futures wait on a process-wide gate, or block inside one poll. Each future copies its
//! instance id before it waits, and checks the drop log before it reads `self` again, so a freed
//! instance is counted without reading freed memory.

use std::collections::HashSet;
use std::future::poll_fn;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::task::{Poll, Waker};
use std::thread::ThreadId;
use std::time::{Duration, Instant};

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
static IN_POLL: AtomicU32 = AtomicU32::new(0);
static RELEASE_POLL: AtomicBool = AtomicBool::new(false);
static RELEASE_POLL_ON_TEARDOWN: AtomicBool = AtomicBool::new(false);
static TEARDOWN_STARTED: AtomicBool = AtomicBool::new(false);
/// When the env cleanup hooks of `issue3748_mark_teardown` ran: (first, last).
static TEARDOWN_MARKS: Mutex<(Option<Instant>, Option<Instant>)> = Mutex::new((None, None));
static SPAWNED_CLEANUPS: AtomicU32 = AtomicU32::new(0);
static SPAWN_IN_DROP_PANICKED: AtomicU32 = AtomicU32::new(0);
static DISPOSE_FINALIZED: AtomicU32 = AtomicU32::new(0);
static DISPOSE_HANDLES_MADE: AtomicU32 = AtomicU32::new(0);
static LEASES_DROPPED_ON_JS_THREAD: AtomicU32 = AtomicU32::new(0);
static LEASES_DROPPED_AFTER_INSTANCE: AtomicU32 = AtomicU32::new(0);
/// The runtime of the last `Issue3748Disposable::lease` call.
static LEASE_RUNTIME: Mutex<Option<tokio::runtime::Handle>> = Mutex::new(None);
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
    IN_POLL.fetch_add(1, Ordering::SeqCst);
    let mut teardown_seen = None;
    loop {
      if RELEASE_POLL.load(Ordering::SeqCst) {
        break;
      }
      if RELEASE_POLL_ON_TEARDOWN.load(Ordering::SeqCst) && TEARDOWN_STARTED.load(Ordering::SeqCst)
      {
        // Long enough for the teardown hook of this call, which runs right after the hook that
        // started the teardown, to find the poll running; well inside its 100 ms budget. Spins
        // from here: a sleep can take 15 ms on Windows.
        let seen = *teardown_seen.get_or_insert_with(Instant::now);
        if seen.elapsed() >= Duration::from_millis(20) {
          break;
        }
        std::thread::yield_now();
        continue;
      }
      std::thread::sleep(Duration::from_millis(1));
    }
    IN_POLL.fetch_sub(1, Ordering::SeqCst);
    Poll::<()>::Pending
  })
  .await
}

/// Makes the poll blocked in `block_in_poll` return 20 ms after this env's teardown started
/// (see `issue3748_mark_teardown`).
#[napi]
pub fn issue3748_release_poll_on_teardown() {
  RELEASE_POLL_ON_TEARDOWN.store(true, Ordering::SeqCst);
}

/// Adds an env cleanup hook that records when it ran, as the first (`last == false`) or the last
/// mark. Hooks run last in, first out: one added after some calls runs before their teardown
/// hooks, one added before them runs after. The first mark also starts the poll release of
/// `issue3748_release_poll_on_teardown`.
#[napi]
pub fn issue3748_mark_teardown(env: Env, last: bool) -> Result<()> {
  env.add_env_cleanup_hook((), move |_| {
    let now = Instant::now();
    let mut marks = TEARDOWN_MARKS.lock().unwrap();
    if last {
      marks.1 = Some(now);
    } else {
      marks.0 = Some(now);
      TEARDOWN_STARTED.store(true, Ordering::SeqCst);
    }
  })?;
  Ok(())
}

/// Milliseconds between the first and the last teardown mark, or -1.
#[napi]
pub fn issue3748_teardown_hooks_ms() -> f64 {
  match *TEARDOWN_MARKS.lock().unwrap() {
    (Some(first), Some(last)) => last.saturating_duration_since(first).as_secs_f64() * 1000.0,
    _ => -1.0,
  }
}

/// The worker threads of the async runtime: at most this many polls can block at once.
#[napi]
pub async fn issue3748_runtime_workers() -> u32 {
  tokio::runtime::Handle::current().metrics().num_workers() as u32
}

/// How many futures block inside `block_in_poll` now.
#[napi]
pub fn issue3748_in_poll() -> u32 {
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
  read_tag_after_wait(id, || pending.tag)
}

/// Reads a tag with `read` unless the value with `id` was dropped meanwhile.
fn read_tag_after_wait(id: u32, read: impl FnOnce() -> u32) -> u32 {
  if was_dropped(id) {
    // Use after free: the value is freed memory. Do not read it.
    RESUMED_AFTER_DROP.fetch_add(1, Ordering::SeqCst);
    return 0;
  }
  let tag = read();
  if tag != TAG {
    TAG_MISMATCH.fetch_add(1, Ordering::SeqCst);
  }
  RESUMED.fetch_add(1, Ordering::SeqCst);
  tag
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

/// The output of an `async fn(&self)` that still borrows its instance. Its drop counts whether the
/// instance was freed before, without reading it.
pub struct Issue3748Lease<'a> {
  id: u32,
  owner: ThreadId,
  _instance: &'a Issue3748Disposable,
}

impl Drop for Issue3748Lease<'_> {
  fn drop(&mut self) {
    if std::thread::current().id() == self.owner {
      LEASES_DROPPED_ON_JS_THREAD.fetch_add(1, Ordering::SeqCst);
    }
    if was_dropped(self.id) {
      LEASES_DROPPED_AFTER_INSTANCE.fetch_add(1, Ordering::SeqCst);
    }
  }
}

impl ToNapiValue for Issue3748Lease<'_> {
  unsafe fn to_napi_value(env: sys::napi_env, val: Self) -> Result<sys::napi_value> {
    unsafe { u32::to_napi_value(env, val.id) }
  }
}

/// Disposed (`[Symbol.dispose]()`) while an `async fn` borrows it: its finalize is deferred until
/// the borrow is released, which the env teardown does from its cleanup hook. The finalize makes
/// a handle, or returns an error (which the release throws): both need a handle scope.
#[napi(disposable, custom_finalize)]
pub struct Issue3748Disposable {
  id: u32,
  fail: bool,
  owner: ThreadId,
  teardown_started: Arc<AtomicBool>,
}

impl Drop for Issue3748Disposable {
  fn drop(&mut self) {
    DROPPED_IDS.lock().unwrap().insert(self.id);
  }
}

impl ObjectFinalize for Issue3748Disposable {
  fn finalize(self, env: Env) -> Result<()> {
    DISPOSE_FINALIZED.fetch_add(1, Ordering::SeqCst);
    if self.fail {
      return Err(Error::from_reason("Issue3748Disposable finalize failed"));
    }
    Object::new(&env)?;
    DISPOSE_HANDLES_MADE.fetch_add(1, Ordering::SeqCst);
    Ok(())
  }
}

#[napi]
impl Issue3748Disposable {
  /// `fail`: the finalize returns an error instead of making a handle.
  #[napi(constructor)]
  pub fn new(fail: bool) -> Self {
    Self {
      id: NEXT_ID.fetch_add(1, Ordering::SeqCst),
      fail,
      owner: std::thread::current().id(),
      teardown_started: Default::default(),
    }
  }

  /// Waits at the gate, then reads `self`.
  #[napi]
  pub async fn wait(&self) -> u32 {
    let id = self.id;
    let _guard = FutureGuard(id);
    STARTED.fetch_add(1, Ordering::SeqCst);
    pass_gate().await;
    if was_dropped(id) {
      RESUMED_AFTER_DROP.fetch_add(1, Ordering::SeqCst);
      return 0;
    }
    RESUMED.fetch_add(1, Ordering::SeqCst);
    self.id
  }

  // The methods below hold `self` until the env teardown in other ways, for
  // `dispose-at-teardown.js`. They are not in the typings.

  /// An `AsyncBlock` that never settles. It borrows `self` until the async runtime drops it, which
  /// it does when the last env that has the addon loaded is torn down.
  #[napi(skip_typescript)]
  pub fn wait_in_block(&self, env: &Env) -> Result<AsyncBlock<()>> {
    AsyncBlockBuilder::new(async {
      STARTED.fetch_add(1, Ordering::SeqCst);
      std::future::pending().await
    })
    .build(env)
  }

  /// Blocks in its only poll until `mark_teardown_start`'s hook ran, then returns ready.
  #[napi(skip_typescript)]
  pub async fn complete_in_teardown(&self) -> u32 {
    STARTED.fetch_add(1, Ordering::SeqCst);
    poll_fn(|_| {
      while !self.teardown_started.load(Ordering::SeqCst) {
        std::thread::sleep(Duration::from_millis(1));
      }
      Poll::Ready(self.id)
    })
    .await
  }

  /// Hooks run last in, first out: called after `complete_in_teardown`, this adds one that runs
  /// right before the teardown hook of that call.
  #[napi(skip_typescript)]
  pub fn mark_teardown_start(&self, env: &Env) -> Result<()> {
    env.add_env_cleanup_hook(self.teardown_started.clone(), |started| {
      started.store(true, Ordering::SeqCst)
    })?;
    Ok(())
  }

  /// Waits at the gate, then returns an output that borrows `self`.
  #[napi(skip_typescript)]
  pub async fn lease(&self) -> Issue3748Lease<'_> {
    *LEASE_RUNTIME.lock().unwrap() = Some(tokio::runtime::Handle::current());
    STARTED.fetch_add(1, Ordering::SeqCst);
    pass_gate().await;
    Issue3748Lease {
      id: self.id,
      owner: self.owner,
      _instance: self,
    }
  }

  /// Hooks run last in, first out: called after `leases` calls of `lease`, this adds one that runs
  /// right before their teardown hooks. It opens the gate and returns once the async runtime has
  /// no task left: every output is then queued to JavaScript, which does not run any more.
  #[napi(skip_typescript)]
  pub fn queue_leases_in_teardown(env: &Env, leases: u32) -> Result<()> {
    env.add_env_cleanup_hook(leases, |leases| {
      issue3748_open_gate(leases);
      let runtime = LEASE_RUNTIME.lock().unwrap().take().unwrap();
      let started = Instant::now();
      while runtime.metrics().num_alive_tasks() > 0 && started.elapsed() < Duration::from_secs(10) {
        std::thread::sleep(Duration::from_millis(1));
      }
    })?;
    Ok(())
  }

  /// How many outputs of `lease` were dropped on the JavaScript thread of their instance.
  #[napi(skip_typescript)]
  pub fn leases_dropped_on_js_thread() -> u32 {
    LEASES_DROPPED_ON_JS_THREAD.load(Ordering::SeqCst)
  }

  /// How many outputs of `lease` were dropped after the instance they borrow.
  #[napi(skip_typescript)]
  pub fn leases_dropped_after_instance() -> u32 {
    LEASES_DROPPED_AFTER_INSTANCE.load(Ordering::SeqCst)
  }

  /// Keeps a `Reference` to this instance in an env cleanup hook, which drops it.
  #[napi(skip_typescript)]
  pub fn hold_until_teardown(
    &self,
    env: &Env,
    reference: Reference<Issue3748Disposable>,
  ) -> Result<()> {
    env.add_env_cleanup_hook(reference, drop)?;
    Ok(())
  }
}

#[napi]
pub async fn issue3748_wait_arg(pending: &Issue3748Pending) -> u32 {
  let id = pending.id;
  wait_then_read(id, pending).await
}

/// The payload of an `External` that an `async fn` or an `ExternalRef` borrows. Its drop is
/// logged like an `Issue3748Pending` drop, and counted as on the owner thread when it runs there.
pub struct Issue3748Payload {
  id: u32,
  tag: u32,
  owner: ThreadId,
}

impl Issue3748Payload {
  fn new() -> Self {
    Self {
      id: NEXT_ID.fetch_add(1, Ordering::SeqCst),
      tag: TAG,
      owner: std::thread::current().id(),
    }
  }
}

impl Drop for Issue3748Payload {
  fn drop(&mut self) {
    DROPPED_IDS.lock().unwrap().insert(self.id);
    DROPPED.fetch_add(1, Ordering::SeqCst);
    if std::thread::current().id() == self.owner {
      FINALIZED_ON_OWNER_THREAD.fetch_add(1, Ordering::SeqCst);
    }
  }
}

#[napi(ts_return_type = "ExternalObject<unknown>")]
pub fn issue3748_create_external() -> External<Issue3748Payload> {
  External::new(Issue3748Payload::new())
}

/// Waits at the gate, then reads the payload.
#[napi(ts_args_type = "ext: ExternalObject<unknown>")]
pub async fn issue3748_wait_external(ext: &External<Issue3748Payload>) -> u32 {
  let id = ext.id;
  let _guard = FutureGuard(id);
  STARTED.fetch_add(1, Ordering::SeqCst);
  pass_gate().await;
  read_tag_after_wait(id, || ext.tag)
}

/// Blocks a runtime thread inside its first poll until `issue3748_release_poll`, then reads the
/// payload in the same poll and completes.
#[napi(ts_args_type = "ext: ExternalObject<unknown>")]
pub async fn issue3748_read_external_in_poll(ext: &External<Issue3748Payload>) -> u32 {
  let id = ext.id;
  let _guard = FutureGuard(id);
  STARTED.fetch_add(1, Ordering::SeqCst);
  IN_POLL.fetch_add(1, Ordering::SeqCst);
  while !RELEASE_POLL.load(Ordering::SeqCst) {
    std::thread::sleep(Duration::from_millis(1));
  }
  IN_POLL.fetch_sub(1, Ordering::SeqCst);
  read_tag_after_wait(id, || ext.tag)
}

/// Holds an `ExternalRef` made after the instance. Env teardown finalizes the newer external
/// first, while the `ExternalRef` in this instance still borrows it.
#[napi]
pub struct Issue3748ExternalHolder {
  ext: Option<ExternalRef<Issue3748Payload>>,
}

#[napi]
impl Issue3748ExternalHolder {
  #[napi(constructor)]
  pub fn new() -> Self {
    Self { ext: None }
  }

  #[napi]
  pub fn hold(&mut self, env: &Env) -> Result<()> {
    self.ext = Some(ExternalRef::new(env, Issue3748Payload::new())?);
    STARTED.fetch_add(1, Ordering::SeqCst);
    Ok(())
  }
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
  pub dispose_finalized: u32,
  pub dispose_handles_made: u32,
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
    dispose_finalized: DISPOSE_FINALIZED.load(Ordering::SeqCst),
    dispose_handles_made: DISPOSE_HANDLES_MADE.load(Ordering::SeqCst),
  }
}
