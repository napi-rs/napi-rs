use std::{
  cell::{Cell, RefCell},
  collections::{hash_map::Entry, HashMap},
  ffi::c_void,
  ptr,
  sync::{Arc, Mutex, MutexGuard},
  thread::{self, ThreadId},
};

use crate::bindgen_runtime::lent_memory::{self, LentShare};
#[cfg(all(feature = "napi4", not(feature = "noop")))]
use crate::bindgen_runtime::module_register::{
  custom_gc_handle_for_env, CustomGcHandle, DeferredDisposeItem,
};
use rustc_hash::FxBuildHasher;

use crate::{sys, Error, Result, Status};

#[derive(Clone, Copy)]
enum NativeBorrowKind {
  Shared,
  Exclusive,
}

struct PendingDispose {
  ptr: *mut c_void,
  finalize: unsafe fn(sys::napi_env, *mut c_void) -> Result<()>,
  owner_env: sys::napi_env,
  owner_thread: ThreadId,
  #[cfg(all(feature = "napi4", not(feature = "noop")))]
  custom_gc: Option<Arc<CustomGcHandle>>,
}

// SAFETY: `ptr` and `owner_env` are only ever passed to `finalize` on `owner_thread`
// with a verified-live `owner_env`, or delegated to `custom_gc` which runs `finalize`
// on `owner_thread` with the live env from its TSFN / cleanup / sentinel callback.
unsafe impl Send for PendingDispose {}

#[derive(Default)]
struct NativeBorrowState {
  shared: usize,
  exclusive: bool,
  dispose_pins: usize,
  has_live_refs: bool,
  // Boxed: every borrow of every class inserts and removes one state, and only a
  // deferred `#[napi(disposable)]` disposal sets this.
  pending_dispose: Option<Box<PendingDispose>>,
}

impl NativeBorrowState {
  fn release_borrow(&mut self, kind: NativeBorrowKind) {
    match kind {
      NativeBorrowKind::Shared => {
        self.shared = self
          .shared
          .checked_sub(1)
          .expect("native shared borrow count underflow");
      }
      NativeBorrowKind::Exclusive => self.exclusive = false,
    }
  }

  fn release_dispose_pin(&mut self) {
    self.dispose_pins = self
      .dispose_pins
      .checked_sub(1)
      .expect("native dispose pin count underflow");
  }

  fn is_unheld(&self) -> bool {
    self.shared == 0 && !self.exclusive && self.dispose_pins == 0 && !self.has_live_refs
  }
}

type NativeBorrowMap = HashMap<usize, NativeBorrowState, FxBuildHasher>;

const NATIVE_BORROW_SHARDS: usize = 64;

#[repr(align(128))]
struct NativeBorrowShard(Mutex<NativeBorrowMap>);

static NATIVE_BORROWS: [NativeBorrowShard; NATIVE_BORROW_SHARDS] =
  [const { NativeBorrowShard(Mutex::new(HashMap::with_hasher(FxBuildHasher))) };
    NATIVE_BORROW_SHARDS];

fn native_borrows(key: usize) -> MutexGuard<'static, NativeBorrowMap> {
  // Hash in u64 so the 64-bit constant also fits on 32-bit targets; the shard
  // index is below `NATIVE_BORROW_SHARDS`, so the cast back cannot truncate.
  let shard = (((key as u64) >> 4).wrapping_mul(0x9E37_79B9_7F4A_7C15)
    >> (u64::BITS - NATIVE_BORROW_SHARDS.trailing_zeros())) as usize;
  NATIVE_BORROWS[shard]
    .0
    .lock()
    .unwrap_or_else(std::sync::PoisonError::into_inner)
}

type SharedStorage = Arc<Mutex<NativeBorrowStorage>>;

enum ScopeEntry {
  // Boxed so the entry, pushed and popped by every callback, stays two words;
  // only a disposable `into_instance` pin allocates it.
  #[allow(clippy::box_collection)]
  Barrier(Option<Box<Vec<(sys::napi_env, DisposePinGuard)>>>),
  Collecting(Option<SharedStorage>),
}

thread_local! {
  static NATIVE_BORROW_SCOPES: RefCell<Vec<ScopeEntry>> = const { RefCell::new(Vec::new()) };
  static DEFERRED_NATIVE_BORROW_SCOPES: RefCell<Vec<DeferredNativeBorrowScope>> =
    const { RefCell::new(Vec::new()) };
  /// Next id for [`DeferredNativeBorrowScope::id`]. A deferred scope that registered no
  /// borrow owns no storage, so its storage pointer cannot identify it.
  static DEFERRED_NATIVE_BORROW_NEXT_ID: Cell<u64> = const { Cell::new(0) };
  static DEFERRED_NATIVE_BORROW_FLOOR: Cell<usize> = const { Cell::new(0) };
  static NATIVE_BORROW_STORAGE_POOL: RefCell<Vec<SharedStorage>> =
    const { RefCell::new(Vec::new()) };
}

const NATIVE_BORROW_STORAGE_POOL_SIZE: usize = 8;
/// A pooled storage keeps its `Vec` capacity for the life of the thread, so one that grew
/// past this many entries (a large `&T` batch) is dropped instead of pooled.
const NATIVE_BORROW_STORAGE_POOL_MAX_CAPACITY: usize = 64;

fn new_storage() -> SharedStorage {
  NATIVE_BORROW_STORAGE_POOL
    .try_with(|pool| pool.borrow_mut().pop())
    .ok()
    .flatten()
    .unwrap_or_default()
}

/// The pooled storage usually belongs only to this frame. Check uniqueness
/// once for both close and recycle. A concurrent lease owns another Arc and
/// must still synchronize with close through the mutex.
fn close_and_recycle(mut storage: SharedStorage, env: Option<sys::napi_env>) {
  let Some(inner) = unique_storage(&mut storage) else {
    close_scope(&storage, env);
    return;
  };
  if let Some(work) = inner.close() {
    finish_release_work(work, env.map_or(ReleaseMode::Abandon, ReleaseMode::LiveEnv));
  }
  if !inner.guards.is_empty()
    || !inner.dispose_pins.is_empty()
    || !inner.roots.is_empty()
    || inner.open_leases != 0
  {
    return;
  }
  if inner.guards.capacity() > NATIVE_BORROW_STORAGE_POOL_MAX_CAPACITY
    || inner.dispose_pins.capacity() > NATIVE_BORROW_STORAGE_POOL_MAX_CAPACITY
    || inner.borrowed_values.capacity() > NATIVE_BORROW_STORAGE_POOL_MAX_CAPACITY
    || inner.roots.capacity() > NATIVE_BORROW_STORAGE_POOL_MAX_CAPACITY
  {
    return;
  }
  inner.borrowed_values.clear();
  inner.root_values = false;
  inner.owner_thread = None;
  inner.closed = false;
  #[cfg(all(feature = "napi4", not(feature = "noop")))]
  {
    inner.custom_gc = None;
  }
  let _ = NATIVE_BORROW_STORAGE_POOL.try_with(|pool| {
    if let Ok(mut pool) = pool.try_borrow_mut() {
      if pool.len() < NATIVE_BORROW_STORAGE_POOL_SIZE {
        pool.push(storage);
      }
    }
  });
}

#[derive(Default)]
struct NativeBorrowStorage {
  guards: Vec<NativeBorrowGuard>,
  dispose_pins: Vec<DisposePinGuard>,
  roots: Vec<NativeBorrowRoot>,
  /// The `(env, napi_value)` pairs behind each registered borrow, recorded cheaply at
  /// conversion time. They become `roots` only when an async sink claims a lease on the
  /// scope ([`NativeBorrowStorage::ensure_rooted`]); a scope released without a claim
  /// (every synchronous callback) never pays a `napi_create_reference`.
  borrowed_values: Vec<NativeBorrowedValue>,
  root_values: bool,
  owner_thread: Option<ThreadId>,
  /// Set when the scope is closed: the deferred reclaim guard at the end of return-value
  /// conversion, or `release`/`abandon`/`Drop` for a scope that was never deferred.
  /// Guards and roots are released only once the scope is closed AND `open_leases` is
  /// zero — a compound return (`Vec<AsyncTask>`, tuples mixing `AsyncTask`/`AsyncBlock`)
  /// takes one lease per async sink, and the work must stay rooted until the last one
  /// settles.
  closed: bool,
  /// Async sinks holding a claim on this scope. Incremented by
  /// [`claim_deferred_native_borrow_lease`] during return-value conversion, decremented by
  /// each lease's release/drop; the transition to zero after `closed` performs the
  /// actual release.
  open_leases: usize,
  /// The owning env's custom-GC threadsafe function, captured when the first root is
  /// created (always on the owner thread). A release that lands on a foreign thread — or
  /// on the owner thread at a point where the env may already be gone — hands the roots
  /// to that tsfn for unref+delete on the JavaScript thread instead of calling
  /// `napi_delete_reference` off-thread or leaking unconditionally.
  #[cfg(all(feature = "napi4", not(feature = "noop")))]
  custom_gc: Option<Arc<CustomGcHandle>>,
  /// The memory that this addon lent to JavaScript and an async callback got back as `&[T]`.
  /// A root alone doesn't keep it at env teardown.
  lent: Vec<LentShare>,
}

// Send + Sync so `Arc<Mutex<NativeBorrowStorage>>` can travel between the deferring
// JavaScript thread and whichever thread drops a lease or the scope. The raw pointers
// inside (`NativeBorrowGuard` keys, `napi_ref` roots, recorded `napi_value`s) are only
// ever dereferenced through Node-API on the owning JavaScript thread (`release`,
// `ensure_rooted`) or through the custom-GC threadsafe function — every off-thread path
// either mutates plain counters under the `Mutex` or hands roots to the tsfn.
unsafe impl Send for NativeBorrowStorage {}
unsafe impl Sync for NativeBorrowStorage {}

struct NativeBorrowRoot {
  env: sys::napi_env,
  reference: sys::napi_ref,
}

/// The JavaScript value a registered borrow was unwrapped from. Recorded — not rooted — so
/// the common synchronous path stays free of napi calls; a scope claimed by async work
/// upgrades them into `napi_ref` roots while the callback frame that produced them is still
/// on the stack, which is the last point where they are known to be valid.
struct NativeBorrowedValue {
  env: sys::napi_env,
  value: sys::napi_value,
}

fn unique_storage(storage: &mut SharedStorage) -> Option<&mut NativeBorrowStorage> {
  Some(
    Arc::get_mut(storage)?
      .get_mut()
      .unwrap_or_else(std::sync::PoisonError::into_inner),
  )
}

fn lock_storage(storage: &Mutex<NativeBorrowStorage>) -> MutexGuard<'_, NativeBorrowStorage> {
  storage
    .lock()
    .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[derive(Clone, Copy)]
enum ReleaseMode {
  /// Caller holds a verified-live `env` on the owning JS thread.
  LiveEnv(sys::napi_env),
  /// Caller is dropping a `!Send` collecting `NativeBorrowScope` inside its live
  /// callback frame on the owner thread (`close_scope_in_frame`).
  InFrame,
  /// Caller has no proof the owner env is live or is on a foreign thread.
  Abandon,
}

struct TakenReleaseWork {
  roots: Vec<NativeBorrowRoot>,
  pending_disposals: Vec<PendingDispose>,
  lent: Vec<LentShare>,
  owner_thread: Option<ThreadId>,
  #[cfg(all(feature = "napi4", not(feature = "noop")))]
  custom_gc: Option<Arc<CustomGcHandle>>,
}

/// Releases one hold on the state of `key` with `release`, and removes the state
/// once nothing holds the value, returning its pending disposal. One hash lookup.
/// Panics with `missing` when `key` has no state.
fn release_hold(
  borrows: &mut NativeBorrowMap,
  key: usize,
  release: impl FnOnce(&mut NativeBorrowState),
  missing: &'static str,
) -> Option<PendingDispose> {
  let Entry::Occupied(mut entry) = borrows.entry(key) else {
    panic!("{missing}");
  };
  release(entry.get_mut());
  if entry.get().is_unheld() {
    entry.remove().pending_dispose.map(|pending| *pending)
  } else {
    None
  }
}

fn complete_pending_dispose(
  pending: PendingDispose,
  mode: ReleaseMode,
  batch: &mut crate::bindgen_runtime::DeferredDisposeBatch,
  has_more: bool,
) {
  let sync_env = match mode {
    ReleaseMode::LiveEnv(env)
      if pending.owner_thread == thread::current().id() && pending.owner_env == env =>
    {
      Some(env)
    }
    ReleaseMode::InFrame if pending.owner_thread == thread::current().id() => {
      Some(pending.owner_env)
    }
    _ => None,
  };

  if let Some(env) = sync_env {
    unsafe { batch.run(env, pending.ptr, pending.finalize, has_more) };
  } else {
    #[cfg(all(feature = "napi4", not(feature = "noop")))]
    if let Some(handle) = pending.custom_gc {
      CustomGcHandle::defer_dispose(
        &handle,
        DeferredDisposeItem {
          ptr: pending.ptr,
          finalize: pending.finalize,
        },
      );
    }
  }
}

fn finish_release_work(work: TakenReleaseWork, mode: ReleaseMode) {
  // Frees the memory whose finalizer has run already.
  drop(work.lent);
  if work.roots.is_empty() && work.pending_disposals.is_empty() {
    return;
  }
  match mode {
    ReleaseMode::LiveEnv(expected_env) => {
      release_roots_direct(work.roots, work.owner_thread, Some(expected_env));
    }
    ReleaseMode::InFrame => {
      release_roots_direct(work.roots, work.owner_thread, None);
    }
    ReleaseMode::Abandon => {
      #[cfg(all(feature = "napi4", not(feature = "noop")))]
      if !work.roots.is_empty() {
        if let Some(handle) = work.custom_gc {
          for root in work.roots {
            CustomGcHandle::defer_ref(&handle, root.reference);
          }
        }
      }
      #[cfg(not(all(feature = "napi4", not(feature = "noop"))))]
      let _ = work.roots;
    }
  }

  let total = work.pending_disposals.len();
  let mut batch = crate::bindgen_runtime::DeferredDisposeBatch::new(true);
  for (idx, pending) in work.pending_disposals.into_iter().enumerate() {
    complete_pending_dispose(pending, mode, &mut batch, idx + 1 < total);
  }
  batch.finish();
}

fn release_roots_direct(
  roots: Vec<NativeBorrowRoot>,
  owner_thread: Option<ThreadId>,
  expected_env: Option<sys::napi_env>,
) {
  if roots.is_empty() {
    return;
  }
  if owner_thread != Some(thread::current().id()) {
    std::process::abort();
  }
  for root in roots {
    if expected_env.is_some_and(|expected_env| expected_env != root.env) {
      std::process::abort();
    }
    let mut ref_count = 0;
    let unref_status =
      unsafe { sys::napi_reference_unref(root.env, root.reference, &mut ref_count) };
    let delete_status = unsafe { sys::napi_delete_reference(root.env, root.reference) };
    if cfg!(debug_assertions)
      && (unref_status != sys::Status::napi_ok || delete_status != sys::Status::napi_ok)
    {
      crate::bindgen_runtime::catch_unwind_safely(|| {
        eprintln!(
          "Failed to release generated native borrow root: unref={}, delete={}",
          Status::from(unref_status),
          Status::from(delete_status)
        );
      });
    }
  }
}

impl NativeBorrowStorage {
  /// The last outstanding lease owns release if the scope closes first.
  fn close(&mut self) -> Option<TakenReleaseWork> {
    self.closed = true;
    if self.open_leases != 0 {
      return None;
    }
    self.take_release_work()
  }

  /// Drains all guards, dispose pins, and roots while preserving `Vec` capacities
  /// for storage pooling. Every `NATIVE_BORROWS` shard lock is dropped before
  /// returning, and the caller MUST drop the `storage` lock before calling
  /// [`finish_release_work`].
  ///
  /// `None` when nothing is left to do once the guards and pins are released (no
  /// roots and no disposal became ready): the common synchronous callback, which
  /// then costs no more than dropping its guards.
  fn take_release_work(&mut self) -> Option<TakenReleaseWork> {
    self.borrowed_values.clear();
    if self.guards.is_empty()
      && self.dispose_pins.is_empty()
      && self.roots.is_empty()
      && self.lent.is_empty()
    {
      return None;
    }
    let mut pending_disposals = Vec::new();
    for guard in self.guards.drain(..) {
      if let Some(pending) = guard.release_inner() {
        pending_disposals.push(pending);
      }
    }
    if !self.dispose_pins.is_empty() {
      for pin in self.dispose_pins.drain(..) {
        if let Some(pending) = pin.release_inner() {
          pending_disposals.push(pending);
        }
      }
    }
    if pending_disposals.is_empty() && self.roots.is_empty() && self.lent.is_empty() {
      return None;
    }
    let roots = std::mem::take(&mut self.roots);
    Some(TakenReleaseWork {
      roots,
      pending_disposals,
      lent: std::mem::take(&mut self.lent),
      owner_thread: self.owner_thread,
      #[cfg(all(feature = "napi4", not(feature = "noop")))]
      custom_gc: self.custom_gc.clone(),
    })
  }

  /// Record the exact source for lazy rooting if an async sink claims a lease.
  fn record_sync(&mut self, guard: NativeBorrowGuard, env: sys::napi_env, value: sys::napi_value) {
    if !value.is_null() {
      self
        .borrowed_values
        .push(NativeBorrowedValue { env, value });
    }
    self.guards.push(guard);
  }

  /// Upgrades the recorded borrowed values into `napi_ref` roots.
  ///
  /// Runs at lease-claim time — inside the same callback frame, on the JavaScript owner
  /// thread, while the recorded `napi_value`s are still valid — so any return spelling
  /// that reaches an async sink (`Option<AsyncTask>`, a `Vec<AsyncTask>`, a type alias,
  /// a tuple member) is protected without generated code having to recognize the return
  /// type. Scopes that are never claimed (every purely synchronous callback) never pay
  /// for the references. Idempotent: the first claim roots, later claims see
  /// `root_values` already set.
  fn ensure_rooted(&mut self) -> Result<()> {
    self.ensure_rooted_with(
      |env, value| {
        let mut reference = ptr::null_mut();
        let status = unsafe { sys::napi_create_reference(env, value, 1, &mut reference) };
        if status != sys::Status::napi_ok {
          Err(Error::new(
            Status::from(status),
            "Failed to root JavaScript value for a native borrow".to_owned(),
          ))
        } else {
          Ok(reference)
        }
      },
      |root| {
        let mut ref_count = 0;
        let _ = unsafe { sys::napi_reference_unref(root.env, root.reference, &mut ref_count) };
        let _ = unsafe { sys::napi_delete_reference(root.env, root.reference) };
      },
    )
  }

  fn ensure_rooted_with(
    &mut self,
    mut create_ref: impl FnMut(sys::napi_env, sys::napi_value) -> Result<sys::napi_ref>,
    mut rollback_ref: impl FnMut(NativeBorrowRoot),
  ) -> Result<()> {
    if self.root_values {
      return Ok(());
    }
    let mut created = Vec::with_capacity(self.borrowed_values.len());
    for borrowed in &self.borrowed_values {
      match create_ref(borrowed.env, borrowed.value) {
        Ok(reference) => created.push(NativeBorrowRoot {
          env: borrowed.env,
          reference,
        }),
        Err(err) => {
          for root in created {
            rollback_ref(root);
          }
          return Err(err);
        }
      }
    }
    for root in &created {
      self.capture_custom_gc(root.env);
    }
    self.root_values = true;
    self.owner_thread = Some(thread::current().id());
    self.borrowed_values.clear();
    self.roots.extend(created);
    Ok(())
  }

  #[cfg(all(feature = "napi4", not(feature = "noop")))]
  fn capture_custom_gc(&mut self, env: sys::napi_env) {
    // The caller is on the owning JavaScript thread (root creation only ever happens
    // there), and `env` is the env the root was created in.
    if self.custom_gc.is_none() {
      self.custom_gc = custom_gc_handle_for_env(env);
    }
  }

  #[cfg(not(all(feature = "napi4", not(feature = "noop"))))]
  fn capture_custom_gc(&mut self, _env: sys::napi_env) {}
}

/// Closes a scope and releases its storage if no lease still holds it. `settle_env` is
/// the env a settle path runs against (live, on the owner thread); `None` marks a drop
/// on an unknown thread, which delegates or leaks the roots instead of calling napi.
fn close_scope(storage: &Mutex<NativeBorrowStorage>, settle_env: Option<sys::napi_env>) {
  // Drop the lock before a finalizer can re-enter.
  let work = lock_storage(storage).close();
  let Some(work) = work else { return };
  let mode = match settle_env {
    Some(env) => ReleaseMode::LiveEnv(env),
    None => ReleaseMode::Abandon,
  };
  finish_release_work(work, mode);
}

/// Closes a scope dropped while still collecting — reachable only on the owner thread
/// inside the live callback frame that created it, because `NativeBorrowScope` is
/// `!Send`. The env behind every recorded root is provably alive here, so roots
/// unref+delete directly instead of leaking on pre-napi4 builds, which have no
/// custom-GC delegate to offload the release to.
fn close_scope_in_frame(storage: &Mutex<NativeBorrowStorage>) {
  // Drop the lock before a finalizer can re-enter.
  let work = lock_storage(storage).close();
  let Some(work) = work else { return };
  finish_release_work(work, ReleaseMode::InFrame);
}

/// Releases one lease; the transition to zero leases on a closed scope performs the
/// scope's release — directly when `settle_env` names the live env on the owner
/// thread, through the custom-GC delegate otherwise.
fn release_lease(storage: &Mutex<NativeBorrowStorage>, settle_env: Option<sys::napi_env>) {
  let work = {
    let mut storage = lock_storage(storage);
    debug_assert!(
      storage.open_leases != 0,
      "native borrow lease released more times than it was claimed"
    );
    storage.open_leases = storage.open_leases.saturating_sub(1);
    if !storage.closed || storage.open_leases != 0 {
      return;
    }
    let Some(work) = storage.take_release_work() else {
      return;
    };
    work
  };
  let mode = match settle_env {
    Some(env) => ReleaseMode::LiveEnv(env),
    None => ReleaseMode::Abandon,
  };
  finish_release_work(work, mode);
}

/// Prevents a reentrant callback from registering native references in an outer
/// conversion scope, and from claiming an outer deferred borrow scope.
///
/// The deferred half matters for the zero-argument fast path: such a callback skips
/// `CallbackInfo` and the defer emit entirely, so an `AsyncTask`/`AsyncBlock` it returns
/// converts with no scope of its own — and without the barrier it would claim the
/// OUTER deferred scope still armed for the outer callback's in-flight return-value
/// conversion (a `Function`/`Promise`/container conversion that ran JavaScript).
#[doc(hidden)]
pub struct NativeBorrowBarrier {
  // The outer callback's deferred scopes stay below the floor while this frame runs.
  // Claims inside the barrier observe only deferred scopes the reentrant frame itself
  // pushed.
  saved_floor: usize,
  _not_send: std::marker::PhantomData<std::rc::Rc<()>>,
}

impl NativeBorrowBarrier {
  #[doc(hidden)]
  pub fn new() -> Self {
    NATIVE_BORROW_SCOPES.with(|scopes| scopes.borrow_mut().push(ScopeEntry::Barrier(None)));
    let len = DEFERRED_NATIVE_BORROW_SCOPES.with(|scopes| scopes.borrow().len());
    Self {
      saved_floor: DEFERRED_NATIVE_BORROW_FLOOR.with(|floor| floor.replace(len)),
      _not_send: std::marker::PhantomData,
    }
  }
}

impl Drop for NativeBorrowBarrier {
  fn drop(&mut self) {
    let barrier_pins = NATIVE_BORROW_SCOPES.with(|scopes| {
      let barrier = scopes
        .borrow_mut()
        .pop()
        .expect("native borrow barriers must be dropped in stack order");
      match barrier {
        ScopeEntry::Barrier(pins) => pins,
        ScopeEntry::Collecting(_) => {
          panic!("native borrow barriers must not overlap conversion scopes")
        }
      }
    });
    let floor = DEFERRED_NATIVE_BORROW_FLOOR.with(|floor| floor.replace(self.saved_floor));
    // A well-formed reentrant frame pops every scope it deferred through its own
    // reclaim guards. Anything left belongs to a frame that unwound past them;
    // dropping it takes the teardown-safe abandon path rather than leaking it back
    // into the restored outer stack.
    let leftover = DEFERRED_NATIVE_BORROW_SCOPES.with(|scopes| {
      let mut scopes = scopes.borrow_mut();
      if scopes.len() > floor {
        scopes.split_off(floor)
      } else {
        Vec::new()
      }
    });
    drop(leftover);
    // Release any disposable `into_instance` pins acquired in this callback frame
    // AFTER popping the barrier from TLS so deferred finalizers can freely re-enter.
    // Throw only after running the whole batch so an earlier error cannot fail
    // later finalizers' Node-API calls with `PendingException`.
    if let Some(pins) = barrier_pins {
      let mut pending_disposals = Vec::new();
      for (env, pin) in *pins {
        if let Some(pending) = pin.release_inner() {
          pending_disposals.push((env, pending));
        }
      }
      let total = pending_disposals.len();
      let mut batch = crate::bindgen_runtime::DeferredDisposeBatch::new(true);
      for (idx, (env, pending)) in pending_disposals.into_iter().enumerate() {
        complete_pending_dispose(
          pending,
          ReleaseMode::LiveEnv(env),
          &mut batch,
          idx + 1 < total,
        );
      }
      batch.finish();
    }
  }
}

/// Collects native borrows created while generated code converts callback arguments.
///
/// The scope is collecting — and `!Send` — until [`NativeBorrowScope::finish`] pops it
/// from this thread's conversion stack. Collecting ties the scope to the creating
/// thread: its storage is owned by the `ScopeEntry::Collecting` entry at `depth` in that
/// thread's TLS stack, and `finish` takes it back from there. `!Send` is what stops
/// `finish`/`Drop` from running on another thread, where they would pop that thread's
/// stack (a panic, or another scope's entry when the depths happen to match). Only the
/// finished form, [`FinishedNativeBorrowScope`], is allowed to travel.
#[doc(hidden)]
pub struct NativeBorrowScope {
  // `Arc` because deferred scopes share the storage with every lease claimed during
  // conversion: the storage must outlive the callback frame and stay put whichever
  // handle moves. The `Mutex` serializes the lease counter against scope close and
  // release-vs-release across threads; it is never held across a napi call that can
  // reenter this storage.
  storage: Option<SharedStorage>,
  depth: usize,
  collecting: bool,
  // `!Send` while collecting; `finish_sendable` is the only way to move the scope's
  // storage into a thread-crossing handle.
  _not_send: std::marker::PhantomData<std::rc::Rc<()>>,
}

impl NativeBorrowScope {
  /// Starts collecting native borrows created by generated callback argument conversion.
  ///
  /// # Safety
  ///
  /// The scope must only be created by callback glue that owns every reference produced while the
  /// scope is collecting. It must remain alive until those references have been dropped.
  #[doc(hidden)]
  pub unsafe fn new() -> Self {
    unsafe { Self::new_inner(false) }
  }

  /// Starts collecting native borrows and exact JavaScript roots for an async callback.
  ///
  /// # Safety
  ///
  /// The scope must be released on the JavaScript owner thread after the generated future has
  /// destroyed every reference produced while the scope is collecting.
  #[doc(hidden)]
  pub unsafe fn new_async() -> Self {
    unsafe { Self::new_inner(true) }
  }

  unsafe fn new_inner(root_values: bool) -> Self {
    let storage = root_values.then(|| {
      Arc::new(Mutex::new(NativeBorrowStorage {
        root_values,
        owner_thread: Some(thread::current().id()),
        ..Default::default()
      }))
    });
    let depth = NATIVE_BORROW_SCOPES.with(|scopes| {
      let mut scopes = scopes.borrow_mut();
      scopes.push(ScopeEntry::Collecting(storage));
      scopes.len() - 1
    });
    Self {
      storage: None,
      depth,
      collecting: true,
      _not_send: std::marker::PhantomData,
    }
  }

  fn collecting_storage(&self) -> SharedStorage {
    NATIVE_BORROW_SCOPES.with(|scopes| match scopes.borrow_mut().get_mut(self.depth) {
      Some(ScopeEntry::Collecting(storage)) => storage.get_or_insert_with(new_storage).clone(),
      _ => panic!("native borrow scope is not on the conversion stack"),
    })
  }

  /// Roots `value` in this async scope, with no borrow guard.
  ///
  /// Generated `async fn` glue calls it once for each referenced argument (`&T`, `&mut T`,
  /// typed slices, `This`, `Vec<&T>`), before `finish`. The root then has the scope's
  /// lifetime: the settle deletes it on the JavaScript thread, and a settle callback dropped
  /// unrun (an abandoned deferred, env teardown) hands it to the custom-GC handle. A `?` later
  /// in the same frame deletes it at once.
  ///
  /// A class argument is rooted twice: once here and once by its borrow registration. Both
  /// roots are freed the same way.
  ///
  /// # Safety
  ///
  /// Call it on the callback's JavaScript thread, inside the callback, with a live `value` of
  /// `env`.
  #[doc(hidden)]
  pub unsafe fn root_value(&mut self, env: sys::napi_env, value: sys::napi_value) -> Result<()> {
    if value.is_null() {
      return Err(Error::new(
        Status::InvalidArg,
        "referenced ptr is null".to_owned(),
      ));
    }
    if !self.collecting {
      return Err(Error::new(
        Status::GenericFailure,
        "Only a collecting async native borrow scope can root a value".to_owned(),
      ));
    }
    let shared = self.collecting_storage();
    let mut storage = lock_storage(&shared);
    if !storage.root_values {
      return Err(Error::new(
        Status::GenericFailure,
        "Only a collecting async native borrow scope can root a value".to_owned(),
      ));
    }
    let mut reference = ptr::null_mut();
    let status = unsafe { sys::napi_create_reference(env, value, 1, &mut reference) };
    if status != sys::Status::napi_ok {
      return Err(Error::new(
        Status::from(status),
        "failed to create napi ref".to_owned(),
      ));
    }
    storage.capture_custom_gc(env);
    storage.roots.push(NativeBorrowRoot { env, reference });
    Ok(())
  }

  /// Stops argument conversion from adding guards while retaining all acquired borrows.
  #[doc(hidden)]
  pub fn finish(&mut self) {
    if !self.collecting {
      return;
    }
    let entry = NATIVE_BORROW_SCOPES.with(|scopes| {
      let mut scopes = scopes.borrow_mut();
      assert_eq!(
        scopes.len(),
        self.depth + 1,
        "native borrow scopes must be finished in stack order"
      );
      scopes
        .pop()
        .expect("native borrow scopes must be finished in stack order")
    });
    let ScopeEntry::Collecting(storage) = entry else {
      panic!("native borrow scopes must not overlap");
    };
    self.storage = storage;
    self.collecting = false;
  }

  /// Finishes the scope and moves its storage into the `Send`-able finished form.
  ///
  /// Consumed on the creating thread: popping this thread's conversion stack is only
  /// legal here. Anything the finished scope may still do on another thread —
  /// `Drop`/`abandon` delegating roots to the custom-GC tsfn — never touches TLS.
  pub(crate) fn finish_sendable(self) -> FinishedNativeBorrowScope {
    // Skip `Drop`: the finished form owns the close from here on.
    let mut this = std::mem::ManuallyDrop::new(self);
    this.finish();
    // Move the `Arc` out wholesale — a clone + forgotten original would strand one
    // strong reference forever.
    let storage = this.storage.take();
    FinishedNativeBorrowScope { storage }
  }

  /// Releases collected alias guards and exact JavaScript roots on their owner thread.
  ///
  /// For a deferred scope with outstanding leases this only closes the scope; the last
  /// lease release performs the actual cleanup. Kept for callback glue generated by
  /// released `napi-derive` versions; current glue routes through
  /// `defer_native_borrow_scope`/`NativeBorrowScopeRelease` instead.
  #[doc(hidden)]
  pub fn release(mut self, env: sys::napi_env) {
    self.finish();
    if let Some(storage) = self.storage.take() {
      close_scope(&storage, Some(env));
    }
  }
}

/// The `Send`-able form of [`NativeBorrowScope`] once collecting is done.
///
/// Everything a finished scope does is safe on any thread: `release` performs its napi
/// calls on the owner thread against the live env it is handed, while `Drop`/`abandon`
/// touch no TLS and hand roots to the custom-GC threadsafe function — or leak them —
/// rather than unref-ing through a possibly-dead env from a foreign thread.
#[doc(hidden)]
pub struct FinishedNativeBorrowScope {
  storage: Option<SharedStorage>,
}

/// A deferred scope and the id its reclaim guard pops it by.
struct DeferredNativeBorrowScope {
  id: u64,
  scope: FinishedNativeBorrowScope,
}

impl FinishedNativeBorrowScope {
  /// Releases collected alias guards and exact JavaScript roots on their owner thread.
  /// With outstanding leases this only closes the scope; the last lease release
  /// performs the actual cleanup.
  #[doc(hidden)]
  pub fn release(mut self, env: sys::napi_env) {
    if let Some(storage) = self.storage.take() {
      close_and_recycle(storage, Some(env));
    }
  }

  /// Drops the scope without an owner-thread release: the alias guards are released
  /// (that only needs the global borrow map) and any JavaScript roots are handed to the
  /// owning env's custom-GC threadsafe function — or deliberately leaked when no handle
  /// was captured or the env is already gone.
  ///
  /// This is the teardown-safe abandonment path. It exists for scopes whose owning
  /// environment is unreachable from the dropping thread — a settle callback that never
  /// ran because the threadsafe function was torn down, or a closure dropped on a
  /// runtime worker thread. Unref-ing roots requires the owner env on its own thread,
  /// so off-thread the only options are the custom-GC delegate or a leak.
  pub(crate) fn abandon(self) {
    // Drop closes and recycles exactly once, without a live env.
    drop(self);
  }
}

impl Drop for FinishedNativeBorrowScope {
  fn drop(&mut self) {
    if let Some(storage) = self.storage.take() {
      close_and_recycle(storage, None);
    }
  }
}

impl Drop for NativeBorrowScope {
  fn drop(&mut self) {
    if self.collecting {
      // Still collecting: this drop is inside the callback frame on the owner thread
      // (`!Send` guarantees the scope cannot have left it), so the recorded env is
      // live and roots unref+delete directly. `finish` first — it pops this thread's
      // conversion stack, and it panics if the scope is not the current top.
      self.finish();
      if let Some(storage) = &self.storage {
        close_scope_in_frame(storage);
      }
    } else if let Some(storage) = &self.storage {
      // Finished without being deferred or wrapped: no env is in hand, so take the
      // delegate-or-leak path. Generated glue always routes finished scopes through
      // `defer_native_borrow_scope`/`NativeBorrowScopeRelease` first.
      close_scope(storage, None);
    }
  }
}

/// One async consumer's hold on a deferred borrow scope.
///
/// Claimed inside `AsyncTask`/`AsyncBlock` conversion via
/// [`claim_deferred_native_borrow_lease`]. The scope's guards and roots release only
/// after the scope is closed (end of return-value conversion) and every lease has been
/// released — so a compound return keeps its wrappers rooted until the slowest task
/// settles. Each holder releases on the JavaScript owner thread in its settle path
/// (`AsyncWork::complete_impl`, the `AsyncBlock` deferred's settle callback). A lease
/// dropped anywhere else — a failed queue dropping the `AsyncWork` box, a settle
/// closure discarded uninvoked during env teardown — releases through
/// `Drop`, which delegates the roots to the owner env's custom-GC threadsafe
/// function rather than calling napi on the wrong thread.
#[doc(hidden)]
pub struct NativeBorrowLease {
  storage: Option<Arc<Mutex<NativeBorrowStorage>>>,
}

impl NativeBorrowLease {
  /// Releases this lease on the JavaScript owner thread against `env`.
  #[doc(hidden)]
  pub fn release(mut self, env: sys::napi_env) {
    if let Some(storage) = self.storage.take() {
      release_lease(&storage, Some(env));
    }
  }
}

// The lease only observes the shared storage's counters off-thread; napi is touched
// either on the owner thread in `release` or not at all (the custom-GC delegate makes
// `napi_call_threadsafe_function`, which is legal from any thread).
unsafe impl Send for NativeBorrowLease {}

impl Drop for NativeBorrowLease {
  fn drop(&mut self) {
    if let Some(storage) = self.storage.take() {
      release_lease(&storage, None);
    }
  }
}

/// Reclaims a deferred borrow scope once return-value conversion is done.
///
/// A deferred scope can only ever be observed while its own callback's return value is
/// being converted. The scope stays on the stack for the whole conversion so every
/// async sink reached can claim a lease on it (peek, not pop); this guard's drop then
/// pops it and releases it against the callback's live env. With no leases the scope
/// releases in place; with leases, the last one out performs the release.
#[doc(hidden)]
pub struct DeferredNativeBorrowScopeGuard {
  id: u64,
  env: sys::napi_env,
}

/// Defers a finished borrow scope until the async work produced by the callback claims it.
///
/// Generated synchronous glue calls this after the native call produced its return value
/// and before that value is converted — unconditionally, for every return spelling,
/// because rooting is lazy: a scope that no async sink claims costs no napi calls at
/// all, and the claim inside `AsyncTask`/`AsyncBlock` conversion is what upgrades the
/// recorded borrowed values into roots. Arming the stack during conversion, not during
/// the call, is what makes the claim unambiguous: async sinks (`Env::spawn_future`, a
/// nested `AsyncBlockBuilder::build`, a reentrant `#[napi]` conversion) invoked inside
/// the callback body always observe an empty stack and can never claim a scope that is
/// not theirs. The scope is leased by every async sink the conversion reaches — each
/// element of a `Vec<AsyncTask>`, a returned `AsyncBlock`, a tuple member — and its
/// guards and roots release only once the scope is closed and every lease has been
/// released on the JavaScript owner thread. The returned guard releases the scope
/// itself when nothing claims it (a synchronous return value, an `Err` return, a throw,
/// or a panic unwinding out of the callback). `env` is the callback's live env: the
/// reclaim guard releases an unclaimed scope against it directly — the only release
/// path that touches napi on pre-napi4 builds, which have no custom-GC delegate.
#[doc(hidden)]
pub fn defer_native_borrow_scope(
  scope: NativeBorrowScope,
  env: sys::napi_env,
) -> DeferredNativeBorrowScopeGuard {
  let scope = scope.finish_sendable();
  let id = DEFERRED_NATIVE_BORROW_NEXT_ID.with(|next| {
    let id = next.get();
    next.set(id.wrapping_add(1));
    id
  });
  DEFERRED_NATIVE_BORROW_SCOPES.with(|scopes| {
    scopes
      .borrow_mut()
      .push(DeferredNativeBorrowScope { id, scope })
  });
  DeferredNativeBorrowScopeGuard { id, env }
}

/// Claims a lease on the most recently deferred borrow scope, if any.
///
/// Claiming is what turns a deferred scope into an async one: the recorded borrowed
/// values are upgraded to `napi_ref` roots here, on the JavaScript owner thread and
/// inside the callback frame that produced them. The scope is peeked — not popped — so
/// every async sink reached while the conversion runs (each element of a
/// `Vec<AsyncTask>`, a returned `AsyncBlock` alongside a task) takes its own lease on
/// the same scope; the reclaim guard closes the scope at the end of the conversion and
/// the last lease released performs the actual cleanup. A conversion with no deferred
/// scope (the task came from `Env::spawn`, `spawn_future`, user code) yields `None`.
pub(crate) fn claim_deferred_native_borrow_lease() -> Result<Option<NativeBorrowLease>> {
  let floor = DEFERRED_NATIVE_BORROW_FLOOR.with(Cell::get);
  let storage = DEFERRED_NATIVE_BORROW_SCOPES.with(|scopes| {
    let mut scopes = scopes.borrow_mut();
    if scopes.len() > floor {
      scopes.last_mut().map(|deferred| {
        deferred
          .scope
          .storage
          .get_or_insert_with(new_storage)
          .clone()
      })
    } else {
      None
    }
  });
  match storage {
    Some(storage) => {
      {
        let mut storage = lock_storage(&storage);
        storage.ensure_rooted()?;
        storage.open_leases += 1;
      }
      Ok(Some(NativeBorrowLease {
        storage: Some(storage),
      }))
    }
    None => Ok(None),
  }
}

impl Drop for DeferredNativeBorrowScopeGuard {
  fn drop(&mut self) {
    // Pop first, release after the TLS borrow is gone: releasing roots may run wrapper
    // finalizers — re-entrant JavaScript that could reach this TLS again.
    let scope = DEFERRED_NATIVE_BORROW_SCOPES.with(|scopes| {
      let mut scopes = scopes.borrow_mut();
      // Only this guard's own scope: a barrier may have dropped it already, and a later
      // scope can sit at the same depth.
      if scopes.last().is_some_and(|deferred| deferred.id == self.id) {
        scopes.pop().map(|deferred| deferred.scope)
      } else {
        None
      }
    });
    if let Some(scope) = scope {
      // This thread is the callback's thread and `env` is its live env, so an
      // unclaimed scope releases in place here; a claimed one merely closes and the
      // last lease out performs the release.
      scope.release(self.env);
    }
  }
}

/// Wraps a scope so an uninvoked settle callback abandons it instead of releasing it.
///
/// `JsDeferred` stores its settle callback as `Box<dyn FnOnce(napi_env)>` behind a
/// shared slot; generated async glue installs `move |env| releaser.release(env)` into
/// it. When the environment tears down before the deferred settles, that closure can be
/// dropped without ever running — on a worker thread (the future's last `JsDeferred`
/// clone dropped there) or on the owner thread while the null-env teardown drain
/// discards queued settles. Either way `Drop` abandons the scope: the alias guards are
/// released and the JavaScript roots go through the custom-GC delegate when the env is
/// still reachable, or leak when it is gone — never a direct unref through a dead
/// environment or from a foreign thread. It holds the `Send`-able finished form:
/// `new` finishes the collecting scope eagerly on the owner thread so a drop on any
/// thread can never touch the creator's TLS conversion stack.
///
/// The scope's roots are the only roots of an `async fn`'s referenced arguments, so this
/// wrapper must not drop while the future still holds those references: the built-in tokio
/// task drops its future before the deferred that owns the settle callback (`fut_then_settle`
/// in `tokio_runtime.rs`). A task a custom `AsyncRuntime` backend cancels drops its boxed
/// future before its cancellation callback rejects the promise, which is what runs this
/// wrapper's `release` (`AsyncRuntimeTask` in `tokio_runtime.rs`).
#[doc(hidden)]
pub struct NativeBorrowScopeRelease {
  scope: Option<FinishedNativeBorrowScope>,
}

impl NativeBorrowScopeRelease {
  #[doc(hidden)]
  pub fn new(scope: NativeBorrowScope) -> Self {
    Self {
      scope: Some(scope.finish_sendable()),
    }
  }

  /// Releases the scope's guards and roots against `env`. Consumes the wrapper so the
  /// `Drop` abandonment below can only fire when this never ran.
  #[doc(hidden)]
  pub fn release(mut self, env: sys::napi_env) {
    if let Some(scope) = self.scope.take() {
      scope.release(env);
    }
  }
}

impl Drop for NativeBorrowScopeRelease {
  fn drop(&mut self) {
    if let Some(scope) = self.scope.take() {
      scope.abandon();
    }
  }
}

#[doc(hidden)]
pub struct NativeBorrowGuard {
  key: usize,
  kind: NativeBorrowKind,
  /// The live env a ready disposal completes against when this guard drops, or null
  /// (no env known: the disposal is handed to the custom-GC delegate).
  release_env: sys::napi_env,
}

impl NativeBorrowGuard {
  fn acquire<T>(value: *mut T, kind: NativeBorrowKind) -> Result<Self> {
    Self::acquire_inner(value, kind, ptr::null_mut())
  }

  fn acquire_with_env<T>(
    env: sys::napi_env,
    value: *mut T,
    kind: NativeBorrowKind,
  ) -> Result<Self> {
    Self::acquire_inner(value, kind, env)
  }

  fn acquire_inner<T>(
    value: *mut T,
    kind: NativeBorrowKind,
    release_env: sys::napi_env,
  ) -> Result<Self> {
    if value.is_null() {
      return Err(Error::new(
        Status::InvalidArg,
        "Cannot borrow a null native value".to_owned(),
      ));
    }
    let key = value as usize;
    let mut borrows = native_borrows(key);
    let state = borrows.entry(key).or_default();
    let conflict = match kind {
      NativeBorrowKind::Shared => state.exclusive,
      NativeBorrowKind::Exclusive => state.exclusive || state.shared != 0,
    };
    if conflict {
      return Err(Error::new(
        Status::InvalidArg,
        "The same native value cannot be borrowed mutably while another borrow is active"
          .to_owned(),
      ));
    }
    match kind {
      NativeBorrowKind::Shared => {
        state.shared = state
          .shared
          .checked_add(1)
          .expect("native shared borrow count overflow");
      }
      NativeBorrowKind::Exclusive => state.exclusive = true,
    }
    Ok(Self {
      key,
      kind,
      release_env,
    })
  }

  fn release_inner(self) -> Option<PendingDispose> {
    // Released here, so `Drop` must not run.
    let this = std::mem::ManuallyDrop::new(self);
    let (key, kind) = (this.key, this.kind);
    if key == 0 {
      return None;
    }
    release_hold(
      &mut native_borrows(key),
      key,
      |state| state.release_borrow(kind),
      "native borrow guard must have a registered state",
    )
  }
}

impl Drop for NativeBorrowGuard {
  fn drop(&mut self) {
    let key = std::mem::replace(&mut self.key, 0);
    if key == 0 {
      return;
    }
    let kind = self.kind;
    let pending = release_hold(
      &mut native_borrows(key),
      key,
      |state| state.release_borrow(kind),
      "native borrow guard must have a registered state",
    );
    if let Some(pending) = pending {
      let mode = if self.release_env.is_null() {
        ReleaseMode::Abandon
      } else {
        ReleaseMode::LiveEnv(self.release_env)
      };
      let mut batch = crate::bindgen_runtime::DeferredDisposeBatch::new(true);
      complete_pending_dispose(pending, mode, &mut batch, false);
      batch.finish();
    }
  }
}

struct DisposePinGuard {
  key: usize,
}

impl DisposePinGuard {
  fn acquire(value: *mut c_void) -> Result<Self> {
    if value.is_null() {
      return Err(Error::new(
        Status::InvalidArg,
        "Cannot pin a null native value".to_owned(),
      ));
    }
    let key = value as usize;
    let mut borrows = native_borrows(key);
    let state = borrows.entry(key).or_default();
    state.dispose_pins = state
      .dispose_pins
      .checked_add(1)
      .expect("native dispose pin count overflow");
    Ok(Self { key })
  }

  fn release_inner(mut self) -> Option<PendingDispose> {
    let key = std::mem::replace(&mut self.key, 0);
    if key == 0 {
      return None;
    }
    release_hold(
      &mut native_borrows(key),
      key,
      NativeBorrowState::release_dispose_pin,
      "native dispose pin guard must have a registered state",
    )
  }
}

impl Drop for DisposePinGuard {
  fn drop(&mut self) {
    let key = std::mem::replace(&mut self.key, 0);
    if key == 0 {
      return;
    }
    let pending = release_hold(
      &mut native_borrows(key),
      key,
      NativeBorrowState::release_dispose_pin,
      "native dispose pin guard must have a registered state",
    );
    if let Some(pending) = pending {
      let mut batch = crate::bindgen_runtime::DeferredDisposeBatch::new(true);
      complete_pending_dispose(pending, ReleaseMode::Abandon, &mut batch, false);
      batch.finish();
    }
  }
}

/// Registers a generated callback argument borrow in the current conversion scope.
#[doc(hidden)]
pub fn register_native_borrow<T>(value: *mut T, mutable: bool) -> Result<()> {
  let scope = current_native_borrow_scope()?;
  let guard = NativeBorrowGuard::acquire(value, native_borrow_kind(mutable))?;
  lock_storage(&scope).guards.push(guard);
  Ok(())
}

/// Registers a generated callback argument borrow and roots its exact source JavaScript value.
///
/// # Safety
///
/// `env` and `napi_val` must be a valid same-environment Node-API value for the active callback,
/// and `value` must point to the native allocation represented by that JavaScript value for the
/// full generated borrow scope.
#[doc(hidden)]
pub unsafe fn register_native_borrow_with_value<T>(
  env: sys::napi_env,
  napi_val: sys::napi_value,
  value: *mut T,
  mutable: bool,
) -> Result<()> {
  // Generated `FromNapiRef` / `FromNapiMutRef` for `#[napi]` classes call this
  // with the `napi_unwrap` result before handing out `&T` / `&mut T`. Reject a
  // pointer wrapped for another class on builds without type tags (#3608).
  // On napi8 native the generated code checks the type tag, and this only
  // rejects the sentinel of a disposed `#[napi(disposable)]` instance.
  super::check_class_identity::<T>(value.cast(), super::class_identity::short_type_name::<T>)?;
  unsafe { register_native_borrow_with_value_in_scope(env, napi_val, value, mutable) }
}

/// Registers a receiver already validated by `unwrap_inherited_receiver`.
///
/// Unlike `register_native_borrow_with_value` this does not repeat the class
/// check: without type tags that check is exact and would reject a descendant.
/// The borrow is keyed by address, and the parent sits at offset zero, so a
/// borrow taken through any ancestor conflicts with one taken through the child.
///
/// # Safety
/// `value` must be the pointer `unwrap_inherited_receiver` returned for `napi_val`
/// in this callback. It is borrowed only; the child stays owned by its finalizer.
#[doc(hidden)]
pub unsafe fn register_inherited_borrow_with_value<T>(
  env: sys::napi_env,
  napi_val: sys::napi_value,
  value: *mut T,
  mutable: bool,
) -> Result<()> {
  unsafe { register_native_borrow_with_value_in_scope(env, napi_val, value, mutable) }
}

/// Registers a native borrow when a generated scope is active, while keeping legacy callbacks
/// (compat-mode `#[js_function]` and older `napi-derive` output without a scope) working.
///
/// An explicit barrier still rejects conversion so a callback body, promise handler, closure
/// trampoline, or re-entrant callback cannot bypass the borrow rules or attach local handles to
/// an outer callback's scope. Current generated `#[napi]` callbacks always take the scoped path.
///
/// # Safety
///
/// `env` and `napi_val` must be a valid same-environment Node-API value, and `value` must point to
/// the native allocation represented by that JavaScript value for the callback invocation.
pub(crate) unsafe fn register_legacy_native_borrow_with_value<T>(
  env: sys::napi_env,
  napi_val: sys::napi_value,
  value: *mut T,
  mutable: bool,
) -> Result<()> {
  if current_native_borrow_scope_entry().is_none() {
    return Ok(());
  }
  unsafe { register_native_borrow_with_value_in_scope(env, napi_val, value, mutable) }
}

unsafe fn register_native_borrow_with_value_in_scope<T>(
  env: sys::napi_env,
  napi_val: sys::napi_value,
  value: *mut T,
  mutable: bool,
) -> Result<()> {
  // Collecting synchronous scopes usually own their storage exclusively.
  // The global borrow map still arbitrates every alias. Only the per-scope
  // Arc clone and mutex lock can be skipped. Never call Node-API while
  // borrowing the TLS stack, even when an async scope is uniquely owned.
  let shared = NATIVE_BORROW_SCOPES.with(|scopes| {
    let mut scopes = scopes.borrow_mut();
    let Some(ScopeEntry::Collecting(slot)) = scopes.last_mut() else {
      return Err(missing_native_borrow_scope_error());
    };
    let scope = slot.get_or_insert_with(new_storage);
    if let Some(storage) = unique_storage(scope).filter(|storage| !storage.root_values) {
      let guard = NativeBorrowGuard::acquire_with_env(env, value, native_borrow_kind(mutable))?;
      storage.record_sync(guard, env, napi_val);
      Ok(None)
    } else {
      Ok(Some(scope.clone()))
    }
  })?;
  let Some(scope) = shared else { return Ok(()) };
  let guard = NativeBorrowGuard::acquire_with_env(env, value, native_borrow_kind(mutable))?;
  let mut storage = lock_storage(&scope);
  if storage.root_values {
    // Async callbacks root eagerly: their scope leaves this thread inside the generated
    // future's finalize closure before any claim could upgrade it.
    if napi_val.is_null() {
      return Err(Error::new(
        Status::InvalidArg,
        "Cannot root a null JavaScript value for a native borrow".to_owned(),
      ));
    }
    let mut reference = ptr::null_mut();
    let status = unsafe { sys::napi_create_reference(env, napi_val, 1, &mut reference) };
    if status != sys::Status::napi_ok {
      return Err(Error::new(
        Status::from(status),
        "Failed to root JavaScript value for a native borrow".to_owned(),
      ));
    }
    storage.capture_custom_gc(env);
    storage.roots.push(NativeBorrowRoot { env, reference });
    storage.guards.push(guard);
  } else {
    storage.record_sync(guard, env, napi_val);
  }
  Ok(())
}

/// Keeps the memory at `data` until the current scope is released, when it belongs to an async
/// callback and this addon lent that memory to JavaScript. A synchronous callback returns before
/// the memory can be finalized.
pub(crate) fn keep_lent_memory_in_async_scope(data: *const c_void) {
  NATIVE_BORROW_SCOPES.with(|scopes| {
    if let Some(ScopeEntry::Collecting(Some(storage))) = scopes.borrow().last() {
      let mut storage = lock_storage(storage);
      if storage.root_values {
        storage.lent.extend(lent_memory::share(data));
      }
    }
  });
}

/// Copies a `#[napi(copy)]` class instance without entering a `NativeBorrowScope`.
///
/// Verifies class identity (and rejects disposed sentinels), ensures `value` is
/// non-null and aligned for `T`, and checks under the shard lock that no active
/// exclusive (`&mut`) borrow exists while reading `*value`.
///
/// # Safety
///
/// `value` must come from a validated `napi_unwrap` of a live `T` instance
/// (after `validate_type_tag` on `napi8` native builds).
pub(crate) unsafe fn read_native_copy<T: Copy>(
  value: *const T,
  class_name: fn() -> &'static str,
) -> Result<T> {
  super::check_class_identity_strict::<T>(value.cast_mut().cast(), class_name)?;
  let addr = value as usize;
  if addr == 0 || (addr & (std::mem::align_of::<T>() - 1)) != 0 {
    return Err(Error::new(
      Status::InvalidArg,
      format!("Failed to recover `{}` type from napi value", class_name()),
    ));
  }
  let borrows = native_borrows(addr);
  if borrows.get(&addr).is_some_and(|state| state.exclusive) {
    return Err(Error::new(
      Status::InvalidArg,
      "The same native value cannot be borrowed mutably while another borrow is active".to_owned(),
    ));
  }
  // Safety:
  // - `value` is non-null and aligned for `T`.
  // - `validate_type_tag` (on `napi8` native) and `check_class_identity_strict`
  //   verified that `value` points to a live `T` (not another class, foreign
  //   wrap, or disposed sentinel).
  // - Holding `borrows` prevents concurrent threads from acquiring an
  //   exclusive borrow or starting disposal while `*value` is read.
  // - `T: Copy` performs a pure bitwise read with no user code or re-entrancy.
  Ok(unsafe { *value })
}

unsafe fn pin_disposable_in_collecting_scope(
  scope: SharedStorage,
  env: sys::napi_env,
  napi_val: sys::napi_value,
  value: *mut c_void,
) -> Result<()> {
  let pin = DisposePinGuard::acquire(value)?;
  let mut storage = lock_storage(&scope);
  if storage.root_values {
    if !napi_val.is_null() {
      let mut reference = ptr::null_mut();
      let status = unsafe { sys::napi_create_reference(env, napi_val, 1, &mut reference) };
      if status != sys::Status::napi_ok {
        drop(storage);
        drop(pin);
        return Err(Error::new(
          Status::from(status),
          "Failed to root JavaScript value for a disposable ClassInstance".to_owned(),
        ));
      }
      storage.capture_custom_gc(env);
      storage.roots.push(NativeBorrowRoot { env, reference });
    }
  } else if !napi_val.is_null() {
    storage.borrowed_values.push(NativeBorrowedValue {
      env,
      value: napi_val,
    });
  }
  storage.dispose_pins.push(pin);
  Ok(())
}

/// Pins a disposable class instance in the currently collecting borrow scope.
/// Used by `ClassInstance<T>::from_napi_value` so re-entrant `[Symbol.dispose]()`
/// defers until the callback finishes, and rejects extraction outside generated
/// callback argument conversion (empty stack or behind a `NativeBorrowBarrier`)
/// so no unpinned `ClassInstance` can escape.
pub(crate) unsafe fn pin_disposable_in_scope(
  env: sys::napi_env,
  napi_val: sys::napi_value,
  value: *mut c_void,
) -> Result<()> {
  let scope = current_native_borrow_scope().map_err(|_| {
    Error::new(
      Status::InvalidArg,
      "Disposable `ClassInstance` can only be extracted during generated callback argument conversion; use `Reference<T>` instead"
        .to_owned(),
    )
  })?;
  unsafe { pin_disposable_in_collecting_scope(scope, env, napi_val, value) }
}

/// Pins a disposable class instance in the active `#[napi]` callback frame
/// (either a collecting argument-conversion scope or the active callback's
/// `NativeBorrowBarrier`). Used by generated `JavaScriptClassExt::into_instance`
/// for `#[napi(disposable)]` classes so re-entrant `[Symbol.dispose]()` during
/// the callback defers drop until the frame exits.
///
/// # Safety
///
/// `env` must be a live `napi_env` on the owning JS thread, `napi_val` must be
/// the wrapped JS object in `env` (or null in unit tests), and `value` must be
/// the wrapped native pointer.
#[doc(hidden)]
pub unsafe fn pin_disposable_in_active_frame(
  env: sys::napi_env,
  napi_val: sys::napi_value,
  value: *mut c_void,
) -> Result<()> {
  enum ActiveFrame {
    Collecting(SharedStorage),
    Barrier,
    None,
  }
  let frame = NATIVE_BORROW_SCOPES.with(|scopes| match scopes.borrow_mut().last_mut() {
    Some(ScopeEntry::Collecting(storage)) => {
      ActiveFrame::Collecting(storage.get_or_insert_with(new_storage).clone())
    }
    Some(ScopeEntry::Barrier(_)) => ActiveFrame::Barrier,
    None => ActiveFrame::None,
  });
  match frame {
    ActiveFrame::Collecting(scope) => {
      unsafe { pin_disposable_in_collecting_scope(scope, env, napi_val, value) }
    }
    ActiveFrame::Barrier => {
      let pin = DisposePinGuard::acquire(value)?;
      NATIVE_BORROW_SCOPES.with(|scopes| {
        if let Some(ScopeEntry::Barrier(pins)) = scopes.borrow_mut().last_mut() {
          pins.get_or_insert_with(Default::default).push((env, pin));
        } else {
          unreachable!("active native borrow barrier disappeared during pin acquisition");
        }
      });
      Ok(())
    }
    ActiveFrame::None => Err(Error::new(
      Status::InvalidArg,
      "Disposable `into_instance` requires an active `#[napi]` callback frame; return the value directly or use `into_reference` instead"
        .to_owned(),
    )),
  }
}

/// Coordinates explicit `[Symbol.dispose]()` with active borrows, `ClassInstance`
/// pins, and live `Reference<T>` handles under `NATIVE_BORROWS[shard]`.
///
/// Returns `false` when nothing holds `ptr` alive — the caller may finalize `ptr`
/// immediately with no locks held. Returns `true` when disposal was deferred and
/// `PendingDispose` has been stored under `NATIVE_BORROWS[shard]`.
pub(crate) fn schedule_or_defer_dispose(
  env: sys::napi_env,
  ptr: *mut c_void,
  has_live_refs: bool,
  finalize: unsafe fn(sys::napi_env, *mut c_void) -> Result<()>,
) -> bool {
  let key = ptr as usize;
  let mut borrows = native_borrows(key);
  let has_active_holds = has_live_refs
    || borrows
      .get(&key)
      .is_some_and(|state| state.shared > 0 || state.exclusive || state.dispose_pins > 0);
  if !has_active_holds {
    return false;
  }
  let state = borrows.entry(key).or_default();
  state.has_live_refs = has_live_refs;
  state.pending_dispose = Some(Box::new(PendingDispose {
    ptr,
    finalize,
    owner_env: env,
    owner_thread: thread::current().id(),
    #[cfg(all(feature = "napi4", not(feature = "noop")))]
    custom_gc: custom_gc_handle_for_env(env),
  }));
  true
}

/// Coordinates the wrap finalizer of a `#[napi]` class instance with active
/// borrows and `ClassInstance` pins under `NATIVE_BORROWS[shard]` (#3748).
///
/// While the env runs, a borrowed instance is never finalized: the generated glue
/// keeps its JS object alive until the borrows are released. Env teardown
/// (a terminated worker, process exit) finalizes every wrapped object anyway, also
/// one that a pending `async fn` future still borrows through `&self`, `&mut self`
/// or a `&T` argument. Freeing it then would leave the future on freed memory, and
/// its borrow state keyed on a freed address.
///
/// The env teardown hook of each `async fn` call drops its future and releases its
/// borrows first (`CancelOnTeardown`), so this is only the safety net for what that
/// does not cover: a poll that does not return within the hook's wait, a host that
/// finalizes without running the cleanup hooks first, a `ClassInstance` pin, and
/// `AsyncTask`/`AsyncBlock` leases (their work is not cancelled).
///
/// Returns `false` when nothing holds `ptr`: the caller finalizes it now. Returns
/// `true` when the finalize was stored as a `PendingDispose` instead: the last
/// release runs it on this thread while this env is alive, or hands it to the env's
/// custom-GC handle, which runs it only on this thread with the env alive. When
/// neither is possible (the env is gone, the usual case at teardown) the instance is
/// leaked, never dropped on another thread or against a dead env. The borrow state
/// is removed by the last release either way, so it never outlives the instance.
///
/// `Reference<T>` handles do not defer the finalize (`has_live_refs` is not read
/// here). They are `!Send`, so at teardown they live on this dying thread, mostly in
/// other instances finalized in the same teardown, in no fixed order: deferring for
/// them would leak every instance another instance refers to.
///
/// The `napi_create_external` finalizer (`finalize_external_payload`) uses it the
/// same way for `External<T>` payloads, borrowed by `&External<T>` arguments and by
/// `ExternalRef<T>`. An `ExternalRef<T>` releases its borrow with its env, so one
/// that an instance finalized later in the same teardown holds drops the payload
/// there. One kept past its env on the env's thread (a `thread_local` dropped at
/// thread exit) drops the payload against the freed env, as its own
/// `napi_delete_reference` does: that use is not supported.
pub(crate) fn defer_finalize_while_held(
  env: sys::napi_env,
  ptr: *mut c_void,
  finalize: unsafe fn(sys::napi_env, *mut c_void) -> Result<()>,
) -> bool {
  let key = ptr as usize;
  let mut borrows = native_borrows(key);
  let Some(state) = borrows.get_mut(&key) else {
    return false;
  };
  if state.pending_dispose.is_some() {
    // Unreachable for a wrapped instance: a deferred `[Symbol.dispose]()` removed
    // the wrap, and with it this finalizer. An external is finalized once. The
    // stored finalize owns `ptr`.
    return true;
  }
  if state.shared == 0 && !state.exclusive && state.dispose_pins == 0 {
    return false;
  }
  state.pending_dispose = Some(Box::new(PendingDispose {
    ptr,
    finalize,
    owner_env: env,
    owner_thread: thread::current().id(),
    #[cfg(all(feature = "napi4", not(feature = "noop")))]
    custom_gc: custom_gc_handle_for_env(env),
  }));
  true
}

/// Called by `Reference<T>::drop` when the last `Reference<T>` for a disposable
/// class drops (`Arc::strong_count == 2` before dropping its `Arc` field).
pub(crate) fn release_disposable_ref_count(env: sys::napi_env, ptr: *mut c_void) {
  if ptr.is_null() {
    return;
  }
  let key = ptr as usize;
  let pending = {
    let mut borrows = native_borrows(key);
    if borrows.contains_key(&key) {
      release_hold(
        &mut borrows,
        key,
        |state| state.has_live_refs = false,
        "native borrow state disappeared under its shard lock",
      )
    } else {
      None
    }
  };
  if let Some(pending) = pending {
    let mut batch = crate::bindgen_runtime::DeferredDisposeBatch::new(true);
    complete_pending_dispose(pending, ReleaseMode::LiveEnv(env), &mut batch, false);
    batch.finish();
  }
}

fn current_native_borrow_scope() -> Result<SharedStorage> {
  NATIVE_BORROW_SCOPES.with(|scopes| match scopes.borrow_mut().last_mut() {
    Some(ScopeEntry::Collecting(storage)) => Ok(storage.get_or_insert_with(new_storage).clone()),
    _ => Err(missing_native_borrow_scope_error()),
  })
}

fn current_native_borrow_scope_entry() -> Option<()> {
  NATIVE_BORROW_SCOPES.with(|scopes| scopes.borrow().last().map(|_| ()))
}

fn missing_native_borrow_scope_error() -> Error {
  Error::new(
    Status::InvalidArg,
    "Native references can only be created by generated callback argument conversion".to_owned(),
  )
}

fn native_borrow_kind(mutable: bool) -> NativeBorrowKind {
  if mutable {
    NativeBorrowKind::Exclusive
  } else {
    NativeBorrowKind::Shared
  }
}

/// Acquires a native borrow for a closure-based public API.
#[doc(hidden)]
pub fn acquire_native_borrow<T>(value: *mut T, mutable: bool) -> Result<NativeBorrowGuard> {
  NativeBorrowGuard::acquire(value, native_borrow_kind(mutable))
}

/// Acquires a native borrow tied to a live `env` on its owning JS thread so a
/// re-entrant `[Symbol.dispose]()` completes synchronously when this guard drops.
#[doc(hidden)]
pub fn acquire_native_borrow_with_env<T>(
  env: sys::napi_env,
  value: *mut T,
  mutable: bool,
) -> Result<NativeBorrowGuard> {
  NativeBorrowGuard::acquire_with_env(env, value, native_borrow_kind(mutable))
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn native_borrows_reject_aliasing_and_release_on_drop() {
    let mut value = 1u32;
    let value_ptr = &mut value as *mut u32;
    let shared = acquire_native_borrow(value_ptr, false).unwrap();
    let second_shared = acquire_native_borrow(value_ptr, false).unwrap();
    assert!(acquire_native_borrow(value_ptr, true).is_err());
    drop(second_shared);
    drop(shared);

    let exclusive = acquire_native_borrow(value_ptr, true).unwrap();
    assert!(acquire_native_borrow(value_ptr, false).is_err());
    assert!(acquire_native_borrow(value_ptr, true).is_err());
    drop(exclusive);

    assert!(acquire_native_borrow(value_ptr, true).is_ok());
  }

  struct TestRecordedClassGuard {
    #[cfg(not(all(feature = "napi8", not(target_family = "wasm"))))]
    ptr: *mut c_void,
  }

  impl TestRecordedClassGuard {
    fn register<T: 'static>(ptr: *mut T) -> Self {
      #[cfg(not(all(feature = "napi8", not(target_family = "wasm"))))]
      {
        let raw = ptr.cast::<c_void>();
        let class_id = crate::bindgen_runtime::class_id_of::<T>().unwrap();
        crate::bindgen_runtime::REFERENCE_MAP.with(|cell| {
          cell.borrow_mut(|map| {
            map.insert(
              raw,
              crate::bindgen_runtime::RefEntry {
                info: (raw, ptr::null_mut(), ptr::null()),
                class_id,
                disposed: false,
              },
            );
          });
        });
        Self { ptr: raw }
      }
      #[cfg(all(feature = "napi8", not(target_family = "wasm")))]
      {
        let _ = ptr;
        Self {}
      }
    }
  }

  impl Drop for TestRecordedClassGuard {
    fn drop(&mut self) {
      #[cfg(not(all(feature = "napi8", not(target_family = "wasm"))))]
      crate::bindgen_runtime::REFERENCE_MAP.with(|cell| {
        cell.borrow_mut(|map| {
          map.remove(&self.ptr);
        });
      });
    }
  }

  #[test]
  fn read_native_copy_works_without_scope_and_behind_barrier() {
    let mut value = 42u32;
    let value_ptr = &mut value as *mut u32;
    let _recorded = TestRecordedClassGuard::register(value_ptr);

    // Empty TLS stack (outside any callback scope).
    let copied = unsafe { read_native_copy(value_ptr, || "CopyU32") }.unwrap();
    assert_eq!(copied, 42);

    // Behind a NativeBorrowBarrier (default ctor, field setter, callback body, Promise, etc.).
    let _barrier = NativeBorrowBarrier::new();
    let copied = unsafe { read_native_copy(value_ptr, || "CopyU32") }.unwrap();
    assert_eq!(copied, 42);
    // Leaves no borrow active, so an exclusive borrow succeeds immediately.
    let exclusive = acquire_native_borrow(value_ptr, true).unwrap();
    drop(exclusive);
  }

  #[test]
  fn read_native_copy_respects_borrows_and_does_not_mutate_scope() {
    let mut value = 17u32;
    let value_ptr = &mut value as *mut u32;
    let _recorded = TestRecordedClassGuard::register(value_ptr);

    // Sync scope: does not allocate storage or register any guard/value.
    {
      let _sync_scope = unsafe { NativeBorrowScope::new() };
      let copied = unsafe { read_native_copy(value_ptr, || "CopyU32") }.unwrap();
      assert_eq!(copied, 17);
      let storage_is_unallocated = NATIVE_BORROW_SCOPES
        .with(|scopes| matches!(scopes.borrow().last(), Some(ScopeEntry::Collecting(None))));
      assert!(storage_is_unallocated);
    }

    // Async scope: does not register a guard, root, or capture custom_gc.
    let _scope = unsafe { NativeBorrowScope::new_async() };
    let copied = unsafe { read_native_copy(value_ptr, || "CopyU32") }.unwrap();
    assert_eq!(copied, 17);
    {
      let scope = current_native_borrow_scope().unwrap();
      let storage = lock_storage(&scope);
      assert!(storage.guards.is_empty());
      assert!(storage.borrowed_values.is_empty());
      assert!(storage.roots.is_empty());
    }

    // Works alongside an existing shared borrow and leaves that shared borrow active.
    let shared = acquire_native_borrow(value_ptr, false).unwrap();
    let copied = unsafe { read_native_copy(value_ptr, || "CopyU32") }.unwrap();
    assert_eq!(copied, 17);
    assert!(acquire_native_borrow(value_ptr, true).is_err());
    drop(shared);

    // Rejects when an exclusive borrow is active, then succeeds after release.
    let exclusive = acquire_native_borrow(value_ptr, true).unwrap();
    let err = unsafe { read_native_copy(value_ptr, || "CopyU32") }.unwrap_err();
    assert_eq!(err.status, Status::InvalidArg);
    assert!(err.reason.contains("cannot be borrowed mutably"));
    drop(exclusive);

    let copied = unsafe { read_native_copy(value_ptr, || "CopyU32") }.unwrap();
    assert_eq!(copied, 17);
  }

  #[test]
  fn read_native_copy_rejects_null_misaligned_and_disposed_sentinel() {
    #[repr(align(16))]
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    struct AlignedZst;

    let err = unsafe { read_native_copy(ptr::null::<u32>(), || "CopyU32") }.unwrap_err();
    assert_eq!(err.status, Status::InvalidArg);

    let err = unsafe { read_native_copy(ptr::null::<AlignedZst>(), || "AlignedZst") }.unwrap_err();
    assert_eq!(err.status, Status::InvalidArg);

    let misaligned = ptr::without_provenance::<u32>(0x1002);
    let err = unsafe { read_native_copy(misaligned, || "CopyU32") }.unwrap_err();
    assert_eq!(err.status, Status::InvalidArg);

    let misaligned_zst = ptr::without_provenance::<AlignedZst>(0x1004);
    let err = unsafe { read_native_copy(misaligned_zst, || "AlignedZst") }.unwrap_err();
    assert_eq!(err.status, Status::InvalidArg);

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    struct UnitZst;

    // Odd pointer in 3..=0xfff is a disposed sentinel; rejected by
    // `check_class_identity_strict` even for an align-1 ZST (where alignment passes).
    let sentinel = ptr::without_provenance::<UnitZst>(3);
    let err = unsafe { read_native_copy(sentinel, || "UnitZst") }.unwrap_err();
    assert_eq!(err.status, Status::InvalidArg);
    assert!(err.reason.contains("Value is not an instance of class"));

    // Valid heap placeholder from `alloc_class_value` succeeds for an over-aligned ZST.
    let placeholder = crate::bindgen_runtime::alloc_class_value(AlignedZst);
    let recorded = TestRecordedClassGuard::register(placeholder);
    let copied = unsafe { read_native_copy(placeholder, || "AlignedZst") }.unwrap();
    assert_eq!(copied, AlignedZst);
    drop(recorded);
    unsafe { crate::bindgen_runtime::drop_unadopted_class_value::<AlignedZst>(placeholder.cast()) };
  }

  #[cfg(not(all(feature = "napi8", not(target_family = "wasm"))))]
  #[test]
  fn read_native_copy_rejects_untracked_and_wrong_recorded_class() {
    #[derive(Debug, Clone, Copy)]
    #[allow(dead_code)]
    struct ExpectedCopy(u32);
    #[derive(Debug, Clone, Copy)]
    struct ExpectedZst;
    #[allow(dead_code)]
    struct OtherClass(u32);

    // Untracked non-ZST wrap (e.g. `Object::wrap` or foreign addon) is rejected.
    let untracked = ExpectedCopy(11);
    let err = unsafe { read_native_copy(&untracked, || "ExpectedCopy") }.unwrap_err();
    assert_eq!(err.status, Status::InvalidArg);
    assert!(err.reason.contains("ExpectedCopy"));

    // Untracked ZST wrap is also rejected.
    let untracked_zst = crate::bindgen_runtime::alloc_class_value(ExpectedZst);
    let err = unsafe { read_native_copy(untracked_zst, || "ExpectedZst") }.unwrap_err();
    unsafe {
      crate::bindgen_runtime::drop_unadopted_class_value::<ExpectedZst>(untracked_zst.cast())
    };
    assert_eq!(err.status, Status::InvalidArg);
    assert!(err.reason.contains("ExpectedZst"));

    // Pointer recorded under another class is rejected.
    let mut other = OtherClass(99);
    let other_ptr = &mut other as *mut OtherClass;
    let _recorded_other = TestRecordedClassGuard::register(other_ptr);
    let err =
      unsafe { read_native_copy(other_ptr.cast::<ExpectedCopy>(), || "ExpectedCopy") }.unwrap_err();
    assert_eq!(err.status, Status::InvalidArg);
    assert!(err.reason.contains("ExpectedCopy"));
  }

  #[test]
  fn generated_native_borrows_require_a_scope() {
    let mut value = 1u32;
    let error = register_native_borrow(&mut value, false).unwrap_err();
    assert_eq!(error.status, Status::InvalidArg);
    assert!(error
      .reason
      .contains("generated callback argument conversion"));
  }

  #[test]
  fn legacy_native_borrows_allow_an_absent_scope() {
    let mut value = 1u32;
    unsafe {
      register_legacy_native_borrow_with_value(ptr::null_mut(), ptr::null_mut(), &mut value, false)
    }
    .unwrap();

    assert!(acquire_native_borrow(&mut value, true).is_ok());
  }

  #[test]
  fn legacy_native_borrows_join_an_active_scope() {
    let mut value = 1u32;
    let scope = unsafe { NativeBorrowScope::new() };
    unsafe {
      register_legacy_native_borrow_with_value(ptr::null_mut(), ptr::null_mut(), &mut value, false)
    }
    .unwrap();

    assert!(acquire_native_borrow(&mut value, true).is_err());
    drop(scope);
    assert!(acquire_native_borrow(&mut value, true).is_ok());
  }

  #[test]
  fn legacy_native_borrows_respect_callback_barriers() {
    let mut outer_value = 1u32;
    let mut reentrant_value = 2u32;
    let outer_scope = unsafe { NativeBorrowScope::new() };
    register_native_borrow(&mut outer_value, false).unwrap();

    {
      let _barrier = NativeBorrowBarrier::new();
      let error = unsafe {
        register_legacy_native_borrow_with_value(
          ptr::null_mut(),
          ptr::null_mut(),
          &mut reentrant_value,
          false,
        )
      }
      .unwrap_err();

      assert_eq!(error.status, Status::InvalidArg);
      assert!(error
        .reason
        .contains("generated callback argument conversion"));
    }

    assert!(register_native_borrow(&mut outer_value, false).is_ok());
    drop(outer_scope);
  }

  #[test]
  fn callback_barrier_hides_outer_conversion_scope() {
    let mut outer_value = 1u32;
    let mut inner_value = 2u32;
    let mut outer_scope = unsafe { NativeBorrowScope::new() };
    register_native_borrow(&mut outer_value, false).unwrap();

    {
      let _barrier = NativeBorrowBarrier::new();
      assert!(register_native_borrow(&mut inner_value, false).is_err());

      let mut inner_scope = unsafe { NativeBorrowScope::new() };
      register_native_borrow(&mut inner_value, false).unwrap();
      inner_scope.finish();
    }

    register_native_borrow(&mut outer_value, false).unwrap();
    outer_scope.finish();
  }

  #[test]
  fn deferred_scope_lease_outlives_guard_reclaim() {
    let mut value = 1u32;
    let mut scope = unsafe { NativeBorrowScope::new() };
    register_native_borrow(&mut value, false).unwrap();
    scope.finish();

    let guard = defer_native_borrow_scope(scope, ptr::null_mut());
    let lease = claim_deferred_native_borrow_lease()
      .unwrap()
      .expect("deferred scope must lease");
    // Closing the scope must not release while a lease is outstanding.
    drop(guard);
    assert!(acquire_native_borrow(&mut value, true).is_err());
    drop(lease);
    assert!(acquire_native_borrow(&mut value, true).is_ok());
    assert!(claim_deferred_native_borrow_lease().unwrap().is_none());
  }

  #[test]
  fn deferred_scope_serves_multiple_leases_until_last_release() {
    let mut value = 1u32;
    let mut scope = unsafe { NativeBorrowScope::new() };
    register_native_borrow(&mut value, false).unwrap();
    scope.finish();

    let guard = defer_native_borrow_scope(scope, ptr::null_mut());
    // A compound return (`Vec<AsyncTask>`, a tuple) claims one lease per async sink on
    // the same deferred scope.
    let first = claim_deferred_native_borrow_lease()
      .unwrap()
      .expect("first sink must lease");
    let second = claim_deferred_native_borrow_lease()
      .unwrap()
      .expect("second sink must lease the same scope");

    drop(guard);
    // The first task settling — `lease.release(env)` in `complete_impl` — must not
    // release the scope's borrows while the second task still runs.
    drop(first);
    assert!(acquire_native_borrow(&mut value, true).is_err());
    drop(second);
    assert!(acquire_native_borrow(&mut value, true).is_ok());
    assert!(claim_deferred_native_borrow_lease().unwrap().is_none());
  }

  #[test]
  fn lease_released_with_env_still_waits_for_scope_close() {
    let mut value = 1u32;
    let mut scope = unsafe { NativeBorrowScope::new() };
    register_native_borrow(&mut value, false).unwrap();
    scope.finish();

    let guard = defer_native_borrow_scope(scope, ptr::null_mut());
    let lease = claim_deferred_native_borrow_lease()
      .unwrap()
      .expect("deferred scope must lease");
    // A settle that somehow runs before conversion ends releases its lease but cannot
    // finish the scope: the reclaim guard still has to close it.
    lease.release(ptr::null_mut());
    assert!(acquire_native_borrow(&mut value, true).is_err());
    drop(guard);
    assert!(acquire_native_borrow(&mut value, true).is_ok());
  }

  #[test]
  fn last_lease_dropped_on_foreign_thread_releases_guards() {
    let mut value = 1u32;
    let mut scope = unsafe { NativeBorrowScope::new() };
    register_native_borrow(&mut value, false).unwrap();
    scope.finish();

    let guard = defer_native_borrow_scope(scope, ptr::null_mut());
    let lease = claim_deferred_native_borrow_lease()
      .unwrap()
      .expect("deferred scope must lease");
    drop(guard);
    // The AsyncWork box reclaimed on a foreign thread (a failed queue, a runtime
    // teardown dropping a settle payload): the last lease's `Drop` must release the
    // alias guards without napi calls.
    std::thread::spawn(move || drop(lease))
      .join()
      .expect("foreign-thread lease drop must not panic or abort");
    assert!(acquire_native_borrow(&mut value, true).is_ok());
  }

  #[test]
  fn rooted_last_lease_dropped_on_foreign_thread_delegates_roots() {
    let mut value = 1u32;
    let mut scope = unsafe { NativeBorrowScope::new() };
    register_native_borrow(&mut value, false).unwrap();
    scope.finish();
    // Simulate a claimed+rooted scope: a JavaScript root owned by this thread. The fake
    // ref is never dereferenced — with no captured custom-GC handle the delegate can
    // only leak it, and that must make no napi calls at all.
    {
      let mut storage = lock_storage(scope.storage.as_ref().unwrap());
      storage.roots.push(NativeBorrowRoot {
        env: ptr::null_mut(),
        reference: ptr::null_mut(),
      });
      storage.owner_thread = Some(thread::current().id());
    }

    let guard = defer_native_borrow_scope(scope, ptr::null_mut());
    let lease = claim_deferred_native_borrow_lease()
      .unwrap()
      .expect("deferred scope must lease");
    drop(guard);
    std::thread::spawn(move || drop(lease))
      .join()
      .expect("foreign-thread lease drop must not panic or abort");
    assert!(acquire_native_borrow(&mut value, true).is_ok());
  }

  #[test]
  fn unclaimed_deferred_scope_is_reclaimed_by_guard() {
    let mut value = 1u32;
    let mut scope = unsafe { NativeBorrowScope::new() };
    register_native_borrow(&mut value, false).unwrap();
    scope.finish();

    let guard = defer_native_borrow_scope(scope, ptr::null_mut());
    drop(guard);
    assert!(claim_deferred_native_borrow_lease().unwrap().is_none());
    assert!(acquire_native_borrow(&mut value, true).is_ok());
  }

  #[test]
  fn callback_barrier_hides_outer_deferred_scope() {
    // A nested `#[napi]` callback invoked while the outer callback's return value is
    // still converting — a `Function` call inside a `ToNapiValue` — must not see the
    // outer deferred scope. The zero-argument fast path emits the barrier but no scope
    // of its own, so without the barrier its returned `AsyncTask` would claim the
    // outer scope and hold the outer callback's argument roots until it settled.
    let mut outer_value = 1u32;
    let mut outer_scope = unsafe { NativeBorrowScope::new() };
    register_native_borrow(&mut outer_value, false).unwrap();
    outer_scope.finish();
    let outer_guard = defer_native_borrow_scope(outer_scope, ptr::null_mut());

    {
      let _barrier = NativeBorrowBarrier::new();
      // The zero-arg fast path: no scope, no defer — the claim must see nothing.
      assert!(claim_deferred_native_borrow_lease().unwrap().is_none());

      // A nested callback WITH arguments still defers and claims its own scope.
      let mut inner_scope = unsafe { NativeBorrowScope::new() };
      inner_scope.finish();
      let inner_guard = defer_native_borrow_scope(inner_scope, ptr::null_mut());
      let inner_lease = claim_deferred_native_borrow_lease()
        .unwrap()
        .expect("inner scope must lease");
      drop(inner_guard);
      drop(inner_lease);
      // The inner guard already reclaimed the inner scope; the barrier restores the
      // outer stack on drop.
      assert!(claim_deferred_native_borrow_lease().unwrap().is_none());
    }

    let outer_lease = claim_deferred_native_borrow_lease()
      .unwrap()
      .expect("outer scope must lease after the barrier drops");
    drop(outer_guard);
    drop(outer_lease);
    assert!(acquire_native_borrow(&mut outer_value, true).is_ok());
    assert!(claim_deferred_native_borrow_lease().unwrap().is_none());
  }

  #[test]
  fn deferred_scopes_reclaim_in_lifo_order() {
    let mut first_value = 1u32;
    let mut second_value = 2u32;

    let mut outer_scope = unsafe { NativeBorrowScope::new() };
    register_native_borrow(&mut first_value, false).unwrap();
    outer_scope.finish();
    let outer_guard = defer_native_borrow_scope(outer_scope, ptr::null_mut());

    let mut inner_scope = unsafe { NativeBorrowScope::new() };
    register_native_borrow(&mut second_value, false).unwrap();
    inner_scope.finish();
    let inner_guard = defer_native_borrow_scope(inner_scope, ptr::null_mut());

    // Claims observe only the inner (top) scope; the outer scope stays deferred under
    // it. The inner guard then closes its scope while the lease keeps the storage
    // alive until it is released.
    let inner_lease = claim_deferred_native_borrow_lease()
      .unwrap()
      .expect("inner scope must lease");
    drop(inner_guard);
    assert!(acquire_native_borrow(&mut second_value, true).is_err());
    drop(inner_lease);
    assert!(acquire_native_borrow(&mut second_value, true).is_ok());
    assert!(acquire_native_borrow(&mut first_value, true).is_err());

    // Reclaiming the outer scope pops it off the stack.
    drop(outer_guard);
    assert!(acquire_native_borrow(&mut first_value, true).is_ok());
    assert!(claim_deferred_native_borrow_lease().unwrap().is_none());
  }

  #[test]
  fn rooted_scope_dropped_on_foreign_thread_abandons() {
    let mut value = 1u32;
    let mut scope = unsafe { NativeBorrowScope::new() };
    register_native_borrow(&mut value, false).unwrap();
    scope.finish();
    // Simulate a claimed scope: a JavaScript root owned by this thread. The fake ref is
    // never dereferenced — abandonment must not call napi at all.
    {
      let mut storage = lock_storage(scope.storage.as_ref().unwrap());
      storage.roots.push(NativeBorrowRoot {
        env: ptr::null_mut(),
        reference: ptr::null_mut(),
      });
      storage.owner_thread = Some(thread::current().id());
    }
    // Only the finished form may cross threads: `finish_sendable` drains this thread's
    // TLS entry before the scope's storage travels.
    let scope = scope.finish_sendable();

    // The env-teardown case: the settle callback carrying the scope dies on a runtime
    // worker thread. Dropping it there must abandon — release the alias guards and
    // delegate-or-leak the roots — instead of aborting the process.
    std::thread::spawn(move || drop(scope))
      .join()
      .expect("foreign-thread drop must not panic or abort");
    assert!(acquire_native_borrow(&mut value, true).is_ok());
  }

  #[test]
  fn only_finished_scopes_are_send() {
    // `NativeBorrowScope` stays `!Send` while collecting (its `Rc` marker); the finished
    // form and the lease are the handles that legitimately cross to worker threads.
    fn assert_send<T: Send>() {}
    assert_send::<FinishedNativeBorrowScope>();
    assert_send::<NativeBorrowLease>();
    assert_send::<NativeBorrowScopeRelease>();
  }

  #[test]
  fn finish_sendable_drains_the_collecting_stack() {
    let mut value = 1u32;
    let scope = unsafe { NativeBorrowScope::new() };
    register_native_borrow(&mut value, false).unwrap();
    // Consume via `finish_sendable` — the way `defer_native_borrow_scope` and
    // `NativeBorrowScopeRelease::new` take the scope — and confirm the conversion
    // stack is empty afterwards.
    let finished = scope.finish_sendable();
    assert!(current_native_borrow_scope_entry().is_none());
    drop(finished);
    assert!(acquire_native_borrow(&mut value, true).is_ok());
  }

  #[test]
  fn uninvoked_scope_release_abandons_instead_of_calling_napi() {
    let mut value = 1u32;
    let mut scope = unsafe { NativeBorrowScope::new() };
    register_native_borrow(&mut value, false).unwrap();
    scope.finish();
    {
      let mut storage = lock_storage(scope.storage.as_ref().unwrap());
      storage.roots.push(NativeBorrowRoot {
        env: ptr::null_mut(),
        reference: ptr::null_mut(),
      });
      storage.owner_thread = Some(thread::current().id());
    }

    // Dropped without `release` ever running — the null-env teardown drain case. The
    // roots go to the custom-GC delegate when the env is reachable and leak when it is
    // confirmed gone — never a direct unref through a possibly-dead env.
    drop(NativeBorrowScopeRelease::new(scope));
    assert!(acquire_native_borrow(&mut value, true).is_ok());
  }

  #[test]
  fn deferred_scope_with_values_claim_upgrades_and_release_clears_guards() {
    // `register_native_borrow` records no JavaScript value, so claiming this scope is a
    // no-op upgrade — the napi-rooting side of `ensure_rooted` needs a live env and is
    // covered by the examples suite instead.
    let mut value = 1u32;
    let mut scope = unsafe { NativeBorrowScope::new() };
    register_native_borrow(&mut value, false).unwrap();
    scope.finish();

    let guard = defer_native_borrow_scope(scope, ptr::null_mut());
    let lease = claim_deferred_native_borrow_lease()
      .unwrap()
      .expect("deferred scope must lease");
    drop(guard);
    drop(lease);
    assert!(acquire_native_borrow(&mut value, true).is_ok());
  }

  #[test]
  fn async_scopes_keep_lent_memory_until_release() {
    let bytes = vec![7u8; 8];
    let data: *const c_void = bytes.as_ptr().cast();
    lent_memory::lend(data, bytes.len());
    let owner = Arc::new(bytes);
    let alive = Arc::downgrade(&owner);

    // Not a synchronous one, nor one behind a barrier.
    let sync = unsafe { NativeBorrowScope::new() };
    keep_lent_memory_in_async_scope(data);
    assert!(lock_storage(&sync.collecting_storage()).lent.is_empty());
    drop(sync);

    let scope = unsafe { NativeBorrowScope::new_async() };
    {
      let _barrier = NativeBorrowBarrier::new();
      keep_lent_memory_in_async_scope(data);
    }
    assert!(lock_storage(&scope.collecting_storage()).lent.is_empty());
    keep_lent_memory_in_async_scope(data);
    let scope = scope.finish_sendable();

    lent_memory::finalize(data, owner);
    assert!(alive.upgrade().is_some());
    std::thread::spawn(move || drop(scope)).join().unwrap();
    assert!(alive.upgrade().is_none());
  }

  /// Runs `f` on a new thread, so the thread-local storage pool starts empty.
  fn on_fresh_thread(f: impl FnOnce() + Send + 'static) {
    std::thread::spawn(f).join().expect("test thread panicked");
  }

  fn pooled_storages() -> Vec<SharedStorage> {
    NATIVE_BORROW_STORAGE_POOL.with(|pool| pool.borrow().clone())
  }

  /// A recorded source value; synchronous scopes never dereference it.
  const FAKE_NAPI_VALUE: sys::napi_value = 0x1000usize as sys::napi_value;

  #[test]
  fn sync_borrows_record_only_successful_registrations() {
    let env = 0x2000usize as sys::napi_env;
    let other = 0x3000usize as sys::napi_value;
    let mut value = 1u32;
    let scope = unsafe { NativeBorrowScope::new() };
    // No lease is claimed, so the fake handles are only recorded.
    let mut register = |source, mutable| unsafe {
      register_native_borrow_with_value_in_scope(env, source, &mut value, mutable)
    };

    register(FAKE_NAPI_VALUE, false).unwrap();
    assert!(register(other, true).is_err());

    // Holding a second Arc switches registration to the locked path.
    let shared = scope.collecting_storage();
    register(other, false).unwrap();
    assert!(register(FAKE_NAPI_VALUE, true).is_err());

    let guard = defer_native_borrow_scope(scope, env);
    {
      let storage = lock_storage(&shared);
      assert_eq!(storage.guards.len(), 2);
      assert!(storage.roots.is_empty());
      let sources = &storage.borrowed_values;
      assert_eq!(sources.len(), 2);
      assert_eq!((sources[0].env, sources[0].value), (env, FAKE_NAPI_VALUE));
      assert_eq!((sources[1].env, sources[1].value), (env, other));
    }
    assert!(acquire_native_borrow(&mut value, true).is_err());
    drop(guard);
    assert!(acquire_native_borrow(&mut value, true).is_ok());
  }

  #[test]
  fn storage_grown_by_a_large_batch_is_not_pooled() {
    on_fresh_thread(|| {
      let mut values = vec![0u32; NATIVE_BORROW_STORAGE_POOL_MAX_CAPACITY * 16];
      let mut scope = unsafe { NativeBorrowScope::new() };
      for value in &mut values {
        unsafe {
          register_legacy_native_borrow_with_value(ptr::null_mut(), FAKE_NAPI_VALUE, value, false)
        }
        .unwrap();
      }
      scope.finish();
      drop(defer_native_borrow_scope(scope, ptr::null_mut()));
      for value in &mut values {
        assert!(acquire_native_borrow(value, true).is_ok());
      }
      for storage in pooled_storages() {
        let storage = lock_storage(&storage);
        assert!(storage.guards.capacity() <= NATIVE_BORROW_STORAGE_POOL_MAX_CAPACITY);
        assert!(storage.borrowed_values.capacity() <= NATIVE_BORROW_STORAGE_POOL_MAX_CAPACITY);
        assert!(storage.roots.capacity() <= NATIVE_BORROW_STORAGE_POOL_MAX_CAPACITY);
      }

      // A small scope is still pooled.
      let mut value = 1u32;
      let mut scope = unsafe { NativeBorrowScope::new() };
      register_native_borrow(&mut value, false).unwrap();
      scope.finish();
      drop(defer_native_borrow_scope(scope, ptr::null_mut()));
      assert_eq!(pooled_storages().len(), 1);
    });
  }

  #[test]
  fn explicit_release_recycles_finished_storage_once() {
    on_fresh_thread(|| {
      let mut value = 1u32;
      let scope = unsafe { NativeBorrowScope::new() };
      register_native_borrow(&mut value, false).unwrap();
      let finished = scope.finish_sendable();
      let storage = Arc::as_ptr(finished.storage.as_ref().unwrap());

      finished.release(ptr::null_mut());

      assert!(acquire_native_borrow(&mut value, true).is_ok());
      assert_eq!(pooled_storages().len(), 1);
      assert_eq!(Arc::as_ptr(&new_storage()), storage);
    });
  }

  #[test]
  fn pooled_storage_is_fully_reset() {
    on_fresh_thread(|| {
      let mut value = 1u32;
      let mut scope = unsafe { NativeBorrowScope::new() };
      unsafe {
        register_legacy_native_borrow_with_value(
          ptr::null_mut(),
          FAKE_NAPI_VALUE,
          &mut value,
          false,
        )
      }
      .unwrap();
      scope.finish();
      #[cfg(all(feature = "napi4", not(feature = "noop")))]
      let handle = Arc::new(CustomGcHandle::new());
      let storage_ptr = {
        let shared = scope.storage.as_ref().unwrap();
        let mut storage = lock_storage(shared);
        assert_eq!(storage.guards.len(), 1);
        assert_eq!(storage.borrowed_values.len(), 1);
        // A fake root: the drop below hands it to `handle`, which has no tsfn and only
        // queues it, or leaks it without a handle. It is never dereferenced.
        storage.roots.push(NativeBorrowRoot {
          env: ptr::null_mut(),
          reference: ptr::null_mut(),
        });
        storage.root_values = true;
        storage.owner_thread = Some(thread::current().id());
        #[cfg(all(feature = "napi4", not(feature = "noop")))]
        {
          storage.custom_gc = Some(handle.clone());
        }
        Arc::as_ptr(shared)
      };
      drop(scope.finish_sendable());
      assert!(acquire_native_borrow(&mut value, true).is_ok());

      let pool = pooled_storages();
      assert_eq!(pool.len(), 1);
      assert!(ptr::eq(Arc::as_ptr(&pool[0]), storage_ptr));
      {
        let storage = lock_storage(&pool[0]);
        assert!(storage.guards.is_empty());
        assert!(storage.borrowed_values.is_empty());
        assert!(storage.roots.is_empty());
        assert!(!storage.root_values);
        assert!(storage.owner_thread.is_none());
        assert!(!storage.closed);
        assert_eq!(storage.open_leases, 0);
        #[cfg(all(feature = "napi4", not(feature = "noop")))]
        assert!(storage.custom_gc.is_none());
      }
      drop(pool);
      #[cfg(all(feature = "napi4", not(feature = "noop")))]
      assert_eq!(Arc::strong_count(&handle), 1);
      // The next scope reuses it.
      assert!(ptr::eq(Arc::as_ptr(&new_storage()), storage_ptr));
    });
  }

  #[test]
  fn barrier_restores_the_floor_and_releases_a_forgotten_inner_scope() {
    on_fresh_thread(|| {
      let mut outer_value = 1u32;
      let mut inner_value = 2u32;
      let mut outer_scope = unsafe { NativeBorrowScope::new() };
      register_native_borrow(&mut outer_value, false).unwrap();
      outer_scope.finish();
      let outer_guard = defer_native_borrow_scope(outer_scope, ptr::null_mut());

      {
        let _barrier = NativeBorrowBarrier::new();
        let mut inner_scope = unsafe { NativeBorrowScope::new() };
        register_native_borrow(&mut inner_value, false).unwrap();
        inner_scope.finish();
        // The reentrant frame unwinds past its reclaim guard.
        std::mem::forget(defer_native_borrow_scope(inner_scope, ptr::null_mut()));
        assert!(acquire_native_borrow(&mut inner_value, true).is_err());
      }

      assert_eq!(DEFERRED_NATIVE_BORROW_FLOOR.with(Cell::get), 0);
      assert!(acquire_native_borrow(&mut inner_value, true).is_ok());
      let outer_lease = claim_deferred_native_borrow_lease()
        .unwrap()
        .expect("outer scope must lease after the barrier drops");
      drop(outer_guard);
      drop(outer_lease);
      assert!(acquire_native_borrow(&mut outer_value, true).is_ok());
      assert!(claim_deferred_native_borrow_lease().unwrap().is_none());
    });
  }

  #[test]
  fn reclaim_guard_does_not_pop_a_later_scope_at_the_same_depth() {
    on_fresh_thread(|| {
      let mut first_value = 1u32;
      let mut second_value = 2u32;
      let first_guard = {
        let _barrier = NativeBorrowBarrier::new();
        let mut scope = unsafe { NativeBorrowScope::new() };
        register_native_borrow(&mut first_value, false).unwrap();
        scope.finish();
        // The barrier drops before this guard and takes its scope with it.
        defer_native_borrow_scope(scope, ptr::null_mut())
      };
      let mut scope = unsafe { NativeBorrowScope::new() };
      register_native_borrow(&mut second_value, false).unwrap();
      scope.finish();
      let second_guard = defer_native_borrow_scope(scope, ptr::null_mut());

      drop(first_guard);
      // The second scope, now at the first one's depth, still holds its borrow.
      assert!(acquire_native_borrow(&mut second_value, true).is_err());
      assert_eq!(
        DEFERRED_NATIVE_BORROW_SCOPES.with(|scopes| scopes.borrow().len()),
        1
      );
      drop(second_guard);
      assert!(acquire_native_borrow(&mut second_value, true).is_ok());
      assert_eq!(
        DEFERRED_NATIVE_BORROW_SCOPES.with(|scopes| scopes.borrow().len()),
        0
      );
    });
  }

  #[test]
  fn failed_ensure_rooted_rolls_back_and_retries_on_later_claim() {
    let mut storage = NativeBorrowStorage::default();
    let val1 = 0x1000usize as sys::napi_value;
    let val2 = 0x2000usize as sys::napi_value;
    storage.borrowed_values.push(NativeBorrowedValue {
      env: ptr::null_mut(),
      value: val1,
    });
    storage.borrowed_values.push(NativeBorrowedValue {
      env: ptr::null_mut(),
      value: val2,
    });

    let mut rolled_back = Vec::new();
    let mut attempts = 0usize;
    let err = storage
      .ensure_rooted_with(
        |_, value| {
          attempts += 1;
          if attempts == 1 {
            Ok(value as sys::napi_ref)
          } else {
            Err(Error::new(
              Status::GenericFailure,
              "simulated root failure".to_owned(),
            ))
          }
        },
        |root| rolled_back.push(root.reference as usize),
      )
      .unwrap_err();
    assert_eq!(err.status, Status::GenericFailure);
    assert_eq!(rolled_back, vec![val1 as usize]);
    assert!(!storage.root_values);
    assert!(storage.roots.is_empty());
    assert_eq!(storage.borrowed_values.len(), 2);

    // A later claim retries rooting all pending values instead of succeeding with missing roots.
    storage
      .ensure_rooted_with(|_, value| Ok(value as sys::napi_ref), |_| {})
      .unwrap();
    assert!(storage.root_values);
    assert!(storage.borrowed_values.is_empty());
    assert_eq!(storage.roots.len(), 2);
    assert_eq!(storage.roots[0].reference as usize, val1 as usize);
    assert_eq!(storage.roots[1].reference as usize, val2 as usize);
    // Clear synthetic pointers so Drop does not invoke Node-API.
    storage.roots.clear();
  }

  #[test]
  fn dispose_is_immediate_without_holds_and_deferred_under_shared_or_exclusive_borrows() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    unsafe fn count_finalize(_env: sys::napi_env, ptr: *mut c_void) -> Result<()> {
      let counter = unsafe { &*(ptr as *const AtomicUsize) };
      counter.fetch_add(1, Ordering::SeqCst);
      Ok(())
    }

    let env = 0x2000usize as sys::napi_env;
    let counter = AtomicUsize::new(0);
    let ptr = (&counter as *const AtomicUsize).cast_mut().cast::<c_void>();

    // No active holds -> immediate dispose (returns false).
    assert!(!schedule_or_defer_dispose(env, ptr, false, count_finalize));
    assert_eq!(counter.load(Ordering::SeqCst), 0);

    // Overlapping shared borrows: dispose waits until the LAST shared borrow drops.
    let g1 = acquire_native_borrow_with_env(env, ptr, false).unwrap();
    let g2 = acquire_native_borrow_with_env(env, ptr, false).unwrap();
    assert!(schedule_or_defer_dispose(env, ptr, false, count_finalize));
    assert_eq!(counter.load(Ordering::SeqCst), 0);
    drop(g1);
    assert_eq!(counter.load(Ordering::SeqCst), 0);
    drop(g2);
    assert_eq!(counter.load(Ordering::SeqCst), 1);

    // Exclusive borrow (field getter/setter path): completes synchronously on guard drop.
    let ex = acquire_native_borrow_with_env(env, ptr, true).unwrap();
    assert!(schedule_or_defer_dispose(env, ptr, false, count_finalize));
    assert_eq!(counter.load(Ordering::SeqCst), 1);
    drop(ex);
    assert_eq!(counter.load(Ordering::SeqCst), 2);
  }

  #[test]
  fn release_work_is_skipped_only_when_nothing_is_pending() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    unsafe fn count_finalize(_env: sys::napi_env, ptr: *mut c_void) -> Result<()> {
      let counter = unsafe { &*(ptr as *const AtomicUsize) };
      counter.fetch_add(1, Ordering::SeqCst);
      Ok(())
    }

    let env = 0x2000usize as sys::napi_env;
    let mut plain = 1u32;
    let plain_ptr = &mut plain as *mut u32;
    let counter = AtomicUsize::new(0);
    let disposable_ptr = (&counter as *const AtomicUsize).cast_mut().cast::<c_void>();
    let mut storage = NativeBorrowStorage::default();

    assert!(storage.take_release_work().is_none());

    // Plain borrows only, as in every call on a class that is not disposable:
    // the guards are released and no release work is built.
    storage.guards.push(
      NativeBorrowGuard::acquire_with_env(env, plain_ptr, NativeBorrowKind::Exclusive).unwrap(),
    );
    storage.borrowed_values.push(NativeBorrowedValue {
      env,
      value: ptr::null_mut(),
    });
    assert!(storage.take_release_work().is_none());
    assert!(storage.guards.is_empty());
    assert!(storage.borrowed_values.is_empty());
    let key = plain_ptr as usize;
    assert!(!native_borrows(key).contains_key(&key));

    // Releasing a borrow that makes a deferred disposal ready is still release work.
    storage.guards.push(
      NativeBorrowGuard::acquire_with_env(env, disposable_ptr, NativeBorrowKind::Shared).unwrap(),
    );
    assert!(schedule_or_defer_dispose(
      env,
      disposable_ptr,
      false,
      count_finalize
    ));
    let work = storage
      .take_release_work()
      .expect("a ready disposal is release work");
    assert_eq!(work.pending_disposals.len(), 1);
    assert_eq!(counter.load(Ordering::SeqCst), 0);
    finish_release_work(work, ReleaseMode::LiveEnv(env));
    assert_eq!(counter.load(Ordering::SeqCst), 1);
    let key = disposable_ptr as usize;
    assert!(!native_borrows(key).contains_key(&key));
  }

  #[test]
  fn dispose_respects_class_instance_pins_and_barriers() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    unsafe fn count_finalize(_env: sys::napi_env, ptr: *mut c_void) -> Result<()> {
      let counter = unsafe { &*(ptr as *const AtomicUsize) };
      counter.fetch_add(1, Ordering::SeqCst);
      Ok(())
    }

    let env = 0x2000usize as sys::napi_env;
    let counter = AtomicUsize::new(0);
    let ptr = (&counter as *const AtomicUsize).cast_mut().cast::<c_void>();

    // Outside a collecting scope or behind a barrier: extraction is rejected.
    let err = unsafe { pin_disposable_in_scope(env, ptr::null_mut(), ptr) }.unwrap_err();
    assert_eq!(err.status, Status::InvalidArg);
    assert!(!schedule_or_defer_dispose(env, ptr, false, count_finalize));

    {
      let mut scope = unsafe { NativeBorrowScope::new() };
      unsafe { pin_disposable_in_scope(env, ptr::null_mut(), ptr) }.unwrap();
      scope.finish();

      {
        let _barrier = NativeBorrowBarrier::new();
        // Inside a barrier, `ClassInstance::from_napi_value` rejects extraction instead of
        // silently leaving an unpinned handle or pinning into the outer scope.
        let other = AtomicUsize::new(0);
        let other_ptr = (&other as *const AtomicUsize).cast_mut().cast::<c_void>();
        let err = unsafe { pin_disposable_in_scope(env, ptr::null_mut(), other_ptr) }.unwrap_err();
        assert_eq!(err.status, Status::InvalidArg);
        assert!(!schedule_or_defer_dispose(
          env,
          other_ptr,
          false,
          count_finalize
        ));
      }

      // Deferred while the pinned scope is alive.
      assert!(schedule_or_defer_dispose(env, ptr, false, count_finalize));
      assert_eq!(counter.load(Ordering::SeqCst), 0);

      let guard = defer_native_borrow_scope(scope, env);
      assert_eq!(counter.load(Ordering::SeqCst), 0);
      drop(guard);
      assert_eq!(counter.load(Ordering::SeqCst), 1);
    }

    // Collecting scope dropped in-frame (e.g. arg conversion `?` early return) completes synchronously.
    {
      let scope = unsafe { NativeBorrowScope::new() };
      unsafe { pin_disposable_in_scope(env, ptr::null_mut(), ptr) }.unwrap();
      assert!(schedule_or_defer_dispose(env, ptr, false, count_finalize));
      assert_eq!(counter.load(Ordering::SeqCst), 1);
      drop(scope);
      assert_eq!(counter.load(Ordering::SeqCst), 2);
    }
  }

  #[test]
  fn pin_disposable_in_active_frame_pins_barrier_and_collecting_scope() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    unsafe fn reentrant_finalize(_env: sys::napi_env, ptr: *mut c_void) -> Result<()> {
      // Finalizer runs after barrier is popped from TLS and locks are released.
      let _inner = NativeBorrowBarrier::new();
      let reentrant = acquire_native_borrow(ptr, true).unwrap();
      let counter = unsafe { &*(ptr as *const AtomicUsize) };
      counter.fetch_add(1, Ordering::SeqCst);
      drop(reentrant);
      Ok(())
    }

    let env = 0x2000usize as sys::napi_env;
    let counter = AtomicUsize::new(0);
    let ptr = (&counter as *const AtomicUsize).cast_mut().cast::<c_void>();

    // Empty stack is rejected.
    let err = unsafe { pin_disposable_in_active_frame(env, ptr::null_mut(), ptr) }.unwrap_err();
    assert_eq!(err.status, Status::InvalidArg);

    // Active barrier pins the instance and runs deferred finalize synchronously on barrier drop.
    {
      let barrier = NativeBorrowBarrier::new();
      unsafe { pin_disposable_in_active_frame(env, ptr::null_mut(), ptr) }.unwrap();
      assert!(schedule_or_defer_dispose(
        env,
        ptr,
        false,
        reentrant_finalize
      ));
      assert_eq!(counter.load(Ordering::SeqCst), 0);
      drop(barrier);
      assert_eq!(counter.load(Ordering::SeqCst), 1);
    }

    // Active collecting scope pins into the collecting scope.
    {
      let mut scope = unsafe { NativeBorrowScope::new() };
      unsafe { pin_disposable_in_active_frame(env, ptr::null_mut(), ptr) }.unwrap();
      scope.finish();
      assert!(schedule_or_defer_dispose(
        env,
        ptr,
        false,
        reentrant_finalize
      ));
      assert_eq!(counter.load(Ordering::SeqCst), 1);
      let guard = defer_native_borrow_scope(scope, env);
      drop(guard);
      assert_eq!(counter.load(Ordering::SeqCst), 2);
    }
  }

  #[test]
  fn dispose_coordinates_live_refs_and_borrows_in_both_completion_orders() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    unsafe fn count_finalize(_env: sys::napi_env, ptr: *mut c_void) -> Result<()> {
      let counter = unsafe { &*(ptr as *const AtomicUsize) };
      counter.fetch_add(1, Ordering::SeqCst);
      Ok(())
    }

    let env = 0x2000usize as sys::napi_env;
    let counter = AtomicUsize::new(0);
    let ptr = (&counter as *const AtomicUsize).cast_mut().cast::<c_void>();

    // Order 1: borrow drops first, then last Reference<T> drops.
    let borrow = acquire_native_borrow_with_env(env, ptr, false).unwrap();
    assert!(schedule_or_defer_dispose(env, ptr, true, count_finalize));
    drop(borrow);
    assert_eq!(counter.load(Ordering::SeqCst), 0);
    release_disposable_ref_count(env, ptr);
    assert_eq!(counter.load(Ordering::SeqCst), 1);

    // Order 2: last Reference<T> drops first, then borrow drops.
    let borrow = acquire_native_borrow_with_env(env, ptr, false).unwrap();
    assert!(schedule_or_defer_dispose(env, ptr, true, count_finalize));
    release_disposable_ref_count(env, ptr);
    assert_eq!(counter.load(Ordering::SeqCst), 1);
    drop(borrow);
    assert_eq!(counter.load(Ordering::SeqCst), 2);

    // Reference-only hold (no active borrows): completes on last Reference<T> drop.
    assert!(schedule_or_defer_dispose(env, ptr, true, count_finalize));
    assert_eq!(counter.load(Ordering::SeqCst), 2);
    release_disposable_ref_count(env, ptr);
    assert_eq!(counter.load(Ordering::SeqCst), 3);
  }

  #[test]
  fn deferred_finalize_can_reenter_same_borrow_shard_without_deadlocking() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    unsafe fn reentrant_finalize(_env: sys::napi_env, ptr: *mut c_void) -> Result<()> {
      // Touch the exact same key (and thus exact same shard) while finalizing.
      let reentrant = acquire_native_borrow(ptr, true).unwrap();
      let counter = unsafe { &*(ptr as *const AtomicUsize) };
      counter.fetch_add(1, Ordering::SeqCst);
      drop(reentrant);
      Ok(())
    }

    let env = 0x2000usize as sys::napi_env;
    let counter = AtomicUsize::new(0);
    let ptr = (&counter as *const AtomicUsize).cast_mut().cast::<c_void>();

    // Via standalone NativeBorrowGuard drop:
    let guard = acquire_native_borrow_with_env(env, ptr, true).unwrap();
    assert!(schedule_or_defer_dispose(
      env,
      ptr,
      false,
      reentrant_finalize
    ));
    drop(guard);
    assert_eq!(counter.load(Ordering::SeqCst), 1);

    // Via NativeBorrowScope deferred release:
    let mut scope = unsafe { NativeBorrowScope::new() };
    register_native_borrow(ptr, false).unwrap();
    scope.finish();
    assert!(schedule_or_defer_dispose(
      env,
      ptr,
      false,
      reentrant_finalize
    ));
    let defer_guard = defer_native_borrow_scope(scope, env);
    drop(defer_guard);
    assert_eq!(counter.load(Ordering::SeqCst), 2);

    // Via Reference<T> release:
    assert!(schedule_or_defer_dispose(
      env,
      ptr,
      true,
      reentrant_finalize
    ));
    release_disposable_ref_count(env, ptr);
    assert_eq!(counter.load(Ordering::SeqCst), 3);
  }

  unsafe fn count_finalize_3748(_env: sys::napi_env, ptr: *mut c_void) -> Result<()> {
    let counter = unsafe { &*(ptr as *const std::sync::atomic::AtomicUsize) };
    counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    Ok(())
  }

  #[test]
  fn wrap_finalizer_waits_for_the_last_borrow_or_pin() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let env = 0x2000usize as sys::napi_env;
    let counter = AtomicUsize::new(0);
    let ptr = (&counter as *const AtomicUsize).cast_mut().cast::<c_void>();
    let key = ptr as usize;

    // Nothing holds the instance: the finalizer frees it now.
    assert!(!defer_finalize_while_held(env, ptr, count_finalize_3748));
    assert!(!native_borrows(key).contains_key(&key));

    // Shared borrows: the last release on the owner thread, with the env, finalizes.
    let g1 = acquire_native_borrow_with_env(env, ptr, false).unwrap();
    let g2 = acquire_native_borrow_with_env(env, ptr, false).unwrap();
    assert!(defer_finalize_while_held(env, ptr, count_finalize_3748));
    // A second call finds the stored finalize and does not replace it.
    assert!(defer_finalize_while_held(env, ptr, count_finalize_3748));
    drop(g1);
    assert_eq!(counter.load(Ordering::SeqCst), 0);
    drop(g2);
    assert_eq!(counter.load(Ordering::SeqCst), 1);
    assert!(!native_borrows(key).contains_key(&key));

    // An exclusive borrow.
    let ex = acquire_native_borrow_with_env(env, ptr, true).unwrap();
    assert!(defer_finalize_while_held(env, ptr, count_finalize_3748));
    drop(ex);
    assert_eq!(counter.load(Ordering::SeqCst), 2);
    assert!(!native_borrows(key).contains_key(&key));

    // A disposable `ClassInstance` pin.
    let pin = DisposePinGuard::acquire(ptr).unwrap();
    assert!(defer_finalize_while_held(env, ptr, count_finalize_3748));
    let pending = pin
      .release_inner()
      .expect("the pin release runs the finalize");
    let mut batch = crate::bindgen_runtime::DeferredDisposeBatch::new(true);
    complete_pending_dispose(pending, ReleaseMode::LiveEnv(env), &mut batch, false);
    batch.finish();
    assert_eq!(counter.load(Ordering::SeqCst), 3);
    assert!(!native_borrows(key).contains_key(&key));
  }

  /// Env teardown with an `async fn` still pending: the finalizer defers, and the
  /// future's scope is abandoned later on a runtime thread. The env is gone then (no
  /// custom-GC handle), so the instance is leaked, never finalized off its thread, and
  /// the borrow state is removed with the last release.
  #[test]
  fn wrap_finalizer_deferred_at_teardown_leaks_on_a_foreign_release() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let env = 0x2000usize as sys::napi_env;
    let counter: &'static AtomicUsize = Box::leak(Box::new(AtomicUsize::new(0)));
    let ptr = (counter as *const AtomicUsize).cast_mut().cast::<c_void>();
    let key = ptr as usize;

    let mut scope = unsafe { NativeBorrowScope::new() };
    register_native_borrow(ptr, false).unwrap();
    scope.finish();
    let release = NativeBorrowScopeRelease::new(scope);

    assert!(defer_finalize_while_held(env, ptr, count_finalize_3748));
    // The borrow is still active: an exclusive borrow of the kept instance conflicts.
    assert!(acquire_native_borrow(ptr, true).is_err());

    std::thread::spawn(move || drop(release)).join().unwrap();
    assert_eq!(counter.load(Ordering::SeqCst), 0);
    assert!(!native_borrows(key).contains_key(&key));
    assert!(acquire_native_borrow(ptr, true).is_ok());
  }
}
