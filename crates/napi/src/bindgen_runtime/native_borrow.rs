use std::{
  cell::{Cell, RefCell},
  collections::{hash_map::Entry, HashMap},
  ffi::c_void,
  ptr,
  sync::{Arc, Mutex, MutexGuard},
  thread::{self, ThreadId},
};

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
    if self.guards.is_empty() && self.dispose_pins.is_empty() && self.roots.is_empty() {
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
    if pending_disposals.is_empty() && self.roots.is_empty() {
      return None;
    }
    let roots = std::mem::take(&mut self.roots);
    Some(TakenReleaseWork {
      roots,
      pending_disposals,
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
/// in `tokio_runtime/erased_future.rs`). A task a custom `AsyncRuntime` backend cancels drops its boxed
/// future before its cancellation callback rejects the promise, which is what runs this
/// wrapper's `release` (`AsyncRuntimeTask` in `tokio_runtime/runtime_task.rs`).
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
mod tests;
