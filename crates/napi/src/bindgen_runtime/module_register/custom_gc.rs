//! Per-env custom-GC infrastructure (#3357). One `CustomGcHandle` is created per env (per load of
//! this addon) in `create_custom_gc`. Every Buffer/TypedArray/Error/FunctionRef/native-borrow
//! reference released off its env's JS thread goes through it.
//!
//! References never travel through the TSFN: they wait in `pending`, and the TSFN only wakes the
//! JS thread, with at most one wake in flight (`wake`). Node-API is called on `pending` only on
//! the env's JS thread with the env alive, from three places:
//!   1. the TSFN callback (`custom_gc`), while the env runs, at most `MAX_DRAIN` references per
//!      call;
//!   2. the registration record's cleanup hook (`CustomGcHandle::close`), which also moves the
//!      phase to `Closing`;
//!   3. the late sentinel's finalizer (`custom_gc_sentinel_finalize`), which moves the phase to
//!      `Dead`.
//!
//! A reference is either with its owner or in `pending`, never both.
//!
//! Why not through the TSFN: at env teardown Node's `RunCleanup` first runs `CleanupHandles`,
//! whose `uv_run(UV_RUN_ONCE)` still delivers queued TSFN items (up to 999 per dispatch) with a
//! live env. Only then do the cleanup hooks run, and the TSFN's own hook hands every item still
//! queued to the callback with a null env, where nothing can be deleted. One reference per item
//! leaked all of that overflow (48 B each on Node). Now only a wake token can be queued, and the
//! record's hook, which runs before the TSFN's, deletes what is pending.
//!
//! The late sentinel is for references released after the hook, while Node finalizes the env's
//! wrapped objects: a `#[napi]` class instance whose field holds a Buffer or TypedArray drops it
//! in its finalizer, on the JS thread, at env teardown. The sentinel is a plain object wrapped
//! with `napi_wrap` and kept by a strong reference, so its finalizer runs only at env teardown.
//! It is created before any module-init code, so it is older than every entry that code adds to
//! the env's finalizer list. Node runs that list newest first (`RefTracker::Link` inserts at the
//! head, and `FinalizeAll` finalizes from the head), so the sentinel's finalizer runs after every
//! class instance finalizer, and before Node resets the plain references, so deleting them is
//! still allowed. Bun runs its finalizers last first too (`NapiEnv::runFinalizers`). That order
//! is not documented. If a runtime runs the sentinel earlier, or never, the references released
//! after it leak, as they did before: nothing is ever deleted twice, or after the env is gone, so
//! it is the old leak, never a crash. It is a wrapped object kept by a strong reference, not an
//! external: Node frees an external's `ExternalWrapper` only from a GC weak callback, which never
//! runs for an external still alive at env teardown, so an external would leak 48 B per env.
//!
//! What still leaks, 48 B per reference on Node:
//! * a value still held when its env is freed (an `async fn` future still running, a static
//!   cache, a value sent to another thread): after that no Node-API call can free it. Closing
//!   that needs a registry of every live reference per env on the hot path, or a reference API
//!   whose references the env frees at teardown (Node has none today).
//! * on Bun, a value held in instance data: Bun finalizes instance data after every finalizer,
//!   so after the sentinel.
//! * on Deno, every reference still held at worker teardown. Deno runs the cleanup hook when a
//!   worker exits or is terminated while idle, but finalizes no wrapped object there, so neither
//!   the class instances nor the sentinel are finalized; a worker terminated while its JavaScript
//!   runs does not run the hook either, so the references waiting in `pending` leak too. The
//!   sentinel's own wrap, wrap data (a `Weak` and an `Arc`, about 40 B) and reference stay with
//!   Deno's env.
//! * on wasm, references released after the hook: there is no sentinel, because a strongly
//!   referenced object would keep the whole emnapi instance alive.
//!
//! The env's registration record (`env_registration`) holds a strong `Arc` until its cleanup
//! hook runs. After that, the first reference that waits for the sentinel hands one to the handle
//! itself (`teardown_keep_alive`), which the sentinel takes back, so the handle and `pending`
//! outlive every class instance finalizer. The sentinel's wrap data (`CustomGcSentinel`) holds
//! only a `Weak` of the handle, and nothing waits for a sentinel that never runs unless a
//! reference was released after the hook, so on Deno nothing keeps the handle alive longer than
//! before. The wrap data also shares the sentinel's strong reference with the handle, so the
//! finalizer deletes that reference even when the handle is already gone, which is the usual
//! case: no value holds the handle after the hook. Otherwise every env would leak that reference
//! (48 B on Node), because Node never frees a reference the addon created, not even at teardown.

#[cfg(all(feature = "napi4", not(feature = "noop")))]
use std::ptr;
#[cfg(all(feature = "napi4", not(feature = "noop")))]
use std::sync::{
  atomic::{AtomicBool, Ordering},
  RwLock,
};

#[cfg(all(feature = "napi4", not(feature = "noop")))]
use crate::{check_status_or_throw, sys, Result};

#[cfg(all(feature = "napi4", not(feature = "noop")))]
pub(crate) struct DeferredDisposeItem {
  pub(crate) ptr: *mut std::ffi::c_void,
  pub(crate) finalize: unsafe fn(sys::napi_env, *mut std::ffi::c_void) -> Result<()>,
}

// SAFETY: `DeferredDisposeItem` is only ever invoked on its owning env's JS thread
// while that env is alive (`drain_while_running`, `close`, `finish_teardown`).
#[cfg(all(feature = "napi4", not(feature = "noop")))]
unsafe impl Send for DeferredDisposeItem {}

#[cfg(all(feature = "napi4", not(feature = "noop")))]
pub(crate) struct CustomGcHandle {
  /// Null once the TSFN is released.
  tsfn: std::sync::atomic::AtomicPtr<sys::napi_threadsafe_function__>,
  /// Only moves forward. A drop holds the read lock while it adds to `pending` and calls the
  /// TSFN, so a phase change (under the write lock) waits for it, and nothing is added between
  /// taking `pending` and changing the phase.
  phase: RwLock<CustomGcPhase>,
  /// References released off the JS thread, as addresses, waiting for the JS thread.
  pending: std::sync::Mutex<Vec<usize>>,
  /// Deferred disposable class finalizers released off-thread or after scope abandonment,
  /// waiting for the env's JS thread.
  pending_disposals: std::sync::Mutex<Vec<DeferredDisposeItem>>,
  /// Whether a wake is in flight. The callback clears it, under the `pending` lock, when it takes
  /// the last references, so a reference added after that sends a new wake.
  wake: AtomicBool,
  /// Strong reference to the late sentinel, shared with the sentinel's wrap data. Null when
  /// there is none (creating it failed, or it was given up at registration), and once its
  /// finalizer ran. Whoever swaps it out deletes it.
  #[cfg(not(target_family = "wasm"))]
  sentinel_ref: std::sync::Arc<std::sync::atomic::AtomicPtr<sys::napi_ref__>>,
  /// The handle itself, from the first reference that waits for the sentinel to the sentinel's
  /// finalizer.
  #[cfg(not(target_family = "wasm"))]
  teardown_keep_alive: std::sync::Mutex<Option<std::sync::Arc<CustomGcHandle>>>,
}

#[cfg(all(feature = "napi4", not(feature = "noop")))]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum CustomGcPhase {
  /// The env runs. A drop on its JS thread deletes its reference right away; a drop anywhere
  /// else adds it to `pending` and wakes the JS thread.
  Open,
  /// The registration record's cleanup hook ran (or, as a backstop, Node closed the TSFN): the
  /// TSFN is released. A drop on any thread, the JS thread too, adds its reference to `pending`,
  /// for the late sentinel. Without a sentinel it leaks the reference instead, as in `Dead`.
  Closing,
  /// The late sentinel ran: the env is about to be freed. A drop leaks its reference: env
  /// teardown resets the reference's V8 handle, but Node frees only references it owns, so the
  /// `napi_ref` box (48 B on Node) stays.
  Dead,
}

/// The most references one custom-GC callback deletes (Node's TSFN dispatch also stops after
/// 1000 items, `kMaxIterationCount`), so each callback stays short. A larger backlog wakes the JS
/// thread again. That wake is sent from inside the callback, and Node runs it in the same
/// dispatch, after the callback's microtasks (`Send` while the dispatch runs only sets
/// `kDispatchPending`). So this bounds one callback, not one event-loop turn: one dispatch runs
/// up to 999 callbacks, about a million references. Measured in a Node 26 worker, a backlog of 1e6
/// references dropped off-thread is deleted in one turn of about 13 ms; one TSFN item per
/// reference spread it over many turns of about 1 to 2 ms, but cost about 70 ms in all.
#[cfg(all(feature = "napi4", not(feature = "noop")))]
const MAX_DRAIN: usize = 1000;

static REFS_DELETED_RUNNING: std::sync::atomic::AtomicUsize =
  std::sync::atomic::AtomicUsize::new(0);
static REFS_DELETED_AT_TEARDOWN: std::sync::atomic::AtomicUsize =
  std::sync::atomic::AtomicUsize::new(0);
static REFS_LEAKED_AFTER_CLOSE: std::sync::atomic::AtomicUsize =
  std::sync::atomic::AtomicUsize::new(0);
static REFS_LEFT_PENDING: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static DRAIN_CALLBACKS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static LARGEST_DRAIN: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static SENTINEL_REFS_DELETED: std::sync::atomic::AtomicUsize =
  std::sync::atomic::AtomicUsize::new(0);

/// What happened to the references released through the custom-GC handles of this process, on
/// every env and every load of this addon. See [`custom_gc_ref_counters`].
#[doc(hidden)]
#[derive(Clone, Copy, Debug, Default)]
pub struct CustomGcRefCounters {
  /// Deleted by the custom-GC callback while their env ran.
  pub deleted_while_running: usize,
  /// Deleted at env teardown.
  pub deleted_at_teardown: usize,
  /// Released too late in env teardown to be deleted: leaked (48 B each on Node).
  pub leaked_at_teardown: usize,
  /// Still waiting when their handle was freed: leaked.
  pub left_pending: usize,
  /// Custom-GC callbacks that deleted references.
  pub drain_callbacks: usize,
  /// The most references one custom-GC callback deleted.
  pub largest_drain: usize,
  /// Strong references to late sentinels deleted (one per env that had a sentinel, at its
  /// teardown or when it was given up at registration).
  pub sentinel_refs_deleted: usize,
}

/// Introspection hook for napi-rs' own tests. No stability guarantee.
#[doc(hidden)]
pub fn custom_gc_ref_counters() -> CustomGcRefCounters {
  CustomGcRefCounters {
    deleted_while_running: REFS_DELETED_RUNNING.load(std::sync::atomic::Ordering::Relaxed),
    deleted_at_teardown: REFS_DELETED_AT_TEARDOWN.load(std::sync::atomic::Ordering::Relaxed),
    leaked_at_teardown: REFS_LEAKED_AFTER_CLOSE.load(std::sync::atomic::Ordering::Relaxed),
    left_pending: REFS_LEFT_PENDING.load(std::sync::atomic::Ordering::Relaxed),
    drain_callbacks: DRAIN_CALLBACKS.load(std::sync::atomic::Ordering::Relaxed),
    largest_drain: LARGEST_DRAIN.load(std::sync::atomic::Ordering::Relaxed),
    sentinel_refs_deleted: SENTINEL_REFS_DELETED.load(std::sync::atomic::Ordering::Relaxed),
  }
}

#[cfg(all(feature = "napi4", not(feature = "noop")))]
impl Drop for CustomGcHandle {
  fn drop(&mut self) {
    // Only counts what was never deleted; there is no env to delete it with.
    let left = self.pending.get_mut().map_or_else(
      |poisoned| poisoned.into_inner().len(),
      |pending| pending.len(),
    );
    if left != 0 {
      REFS_LEFT_PENDING.fetch_add(left, Ordering::Relaxed);
    }
  }
}

#[cfg(all(feature = "napi4", not(feature = "noop")))]
impl CustomGcHandle {
  pub(crate) fn new() -> Self {
    Self {
      tsfn: std::sync::atomic::AtomicPtr::new(ptr::null_mut()),
      phase: RwLock::new(CustomGcPhase::Open),
      pending: std::sync::Mutex::new(Vec::new()),
      pending_disposals: std::sync::Mutex::new(Vec::new()),
      wake: AtomicBool::new(false),
      #[cfg(not(target_family = "wasm"))]
      sentinel_ref: std::sync::Arc::new(std::sync::atomic::AtomicPtr::new(ptr::null_mut())),
      #[cfg(not(target_family = "wasm"))]
      teardown_keep_alive: std::sync::Mutex::new(None),
    }
  }

  fn read_phase(&self) -> std::sync::RwLockReadGuard<'_, CustomGcPhase> {
    self
      .phase
      .read()
      .unwrap_or_else(std::sync::PoisonError::into_inner)
  }

  fn write_phase(&self) -> std::sync::RwLockWriteGuard<'_, CustomGcPhase> {
    self
      .phase
      .write()
      .unwrap_or_else(std::sync::PoisonError::into_inner)
  }

  fn lock_pending(&self) -> std::sync::MutexGuard<'_, Vec<usize>> {
    self
      .pending
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner)
  }

  fn lock_pending_disposals(&self) -> std::sync::MutexGuard<'_, Vec<DeferredDisposeItem>> {
    self
      .pending_disposals
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner)
  }

  /// Whether the env is not torn down yet: its cleanup hook has not run.
  #[cfg(feature = "web_stream")]
  pub(crate) fn is_open(&self) -> bool {
    *self.read_phase() == CustomGcPhase::Open
  }

  /// Releases `reference`, created in this handle's env at refcount 1. On the env's JS thread
  /// while the env runs, calls `direct`, which must unref and delete it right now. Anywhere
  /// else, it waits for the env's JS thread.
  pub(crate) fn release_ref(
    handle: &std::sync::Arc<Self>,
    reference: sys::napi_ref,
    direct: impl FnOnce(),
  ) {
    let phase = handle.read_phase();
    match *phase {
      CustomGcPhase::Open if current_thread_owns_custom_gc(handle) => direct(),
      phase => handle.defer(phase, reference),
    }
  }

  /// Like [`Self::release_ref`], but never deletes right away, even on the env's JS thread.
  pub(crate) fn defer_ref(handle: &std::sync::Arc<Self>, reference: sys::napi_ref) {
    let phase = handle.read_phase();
    handle.defer(*phase, reference);
  }

  /// Queues a deferred disposable class finalizer to run on `handle`'s JS thread while the
  /// env is alive (`drain_while_running`, `close`, or `finish_teardown`).
  pub(crate) fn defer_dispose(handle: &std::sync::Arc<Self>, item: DeferredDisposeItem) {
    let phase = handle.read_phase();
    match *phase {
      CustomGcPhase::Open => {
        handle.lock_pending_disposals().push(item);
        if !handle.wake.swap(true, Ordering::SeqCst) && !handle.send_wake() {
          handle.wake.store(false, Ordering::SeqCst);
        }
      }
      CustomGcPhase::Closing if handle.has_sentinel() => {
        handle.lock_pending_disposals().push(item);
        handle.keep_alive_until_sentinel();
      }
      CustomGcPhase::Closing | CustomGcPhase::Dead => {
        // Env is already gone / unreachable: cannot safely invoke `finalize(env)`.
      }
    }
  }

  /// The caller holds the phase read lock, and `phase` is what it read.
  fn defer(self: &std::sync::Arc<Self>, phase: CustomGcPhase, reference: sys::napi_ref) {
    match phase {
      CustomGcPhase::Open => {
        self.lock_pending().push(reference as usize);
        if !self.wake.swap(true, Ordering::SeqCst) && !self.send_wake() {
          // The reference waits for the next wake or for the cleanup hook.
          self.wake.store(false, Ordering::SeqCst);
        }
      }
      CustomGcPhase::Closing if self.has_sentinel() => {
        self.lock_pending().push(reference as usize);
        self.keep_alive_until_sentinel();
      }
      CustomGcPhase::Closing | CustomGcPhase::Dead => {
        REFS_LEAKED_AFTER_CLOSE.fetch_add(1, Ordering::Relaxed);
      }
    }
  }

  /// Keeps the handle, and so `pending`, alive until the sentinel's finalizer takes it back.
  fn keep_alive_until_sentinel(self: &std::sync::Arc<Self>) {
    #[cfg(not(target_family = "wasm"))]
    self
      .teardown_keep_alive
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner)
      .get_or_insert_with(|| self.clone());
  }

  fn has_sentinel(&self) -> bool {
    #[cfg(not(target_family = "wasm"))]
    return !self.sentinel_ref.load(Ordering::SeqCst).is_null();
    #[cfg(target_family = "wasm")]
    false
  }

  /// Queues one wake. The caller holds the phase read lock, in `Open`, so the TSFN is not
  /// released meanwhile. The token is a `Weak`, consumed by the callback on every path.
  fn send_wake(self: &std::sync::Arc<Self>) -> bool {
    let tsfn = self.tsfn.load(Ordering::SeqCst);
    if tsfn.is_null() {
      return false;
    }
    let token = std::sync::Arc::downgrade(self).into_raw();
    let status = unsafe {
      sys::napi_call_threadsafe_function(
        tsfn,
        token.cast_mut().cast(),
        sys::ThreadsafeFunctionCallMode::nonblocking,
      )
    };
    if status != sys::Status::napi_ok {
      drop(unsafe { std::sync::Weak::from_raw(token) });
      return false;
    }
    true
  }

  /// From the custom-GC callback: deletes up to [`MAX_DRAIN`] pending references, runs any
  /// queued deferred disposals, and wakes the JS thread again when more are left. On `env`'s
  /// JS thread, env alive.
  fn drain_while_running(self: &std::sync::Arc<Self>, env: sys::napi_env) {
    let (batch, disposals) = {
      let phase = self.read_phase();
      if *phase == CustomGcPhase::Dead {
        return;
      }
      let mut pending = self.lock_pending();
      let mut pending_disposals = self.lock_pending_disposals();
      let disposals = std::mem::take(&mut *pending_disposals);
      let batch = if pending.len() <= MAX_DRAIN {
        // Under both locks: any reference or disposal added after this sends a new wake.
        self.wake.store(false, Ordering::SeqCst);
        std::mem::take(&mut *pending)
      } else {
        let keep = pending.len() - MAX_DRAIN;
        let batch = pending.split_off(keep);
        drop(pending_disposals);
        drop(pending);
        // `wake` stays set while the next wake is in flight. In `Closing` no wake is sent; the
        // sentinel deletes the rest.
        if *phase != CustomGcPhase::Open || !self.send_wake() {
          self.wake.store(false, Ordering::SeqCst);
        }
        batch
      };
      (batch, disposals)
    };
    if !batch.is_empty() {
      let deleted = delete_refs(env, batch);
      REFS_DELETED_RUNNING.fetch_add(deleted, Ordering::Relaxed);
      DRAIN_CALLBACKS.fetch_add(1, Ordering::Relaxed);
      LARGEST_DRAIN.fetch_max(deleted, Ordering::Relaxed);
    }
    run_deferred_disposals(env, disposals, true);
  }

  /// Moves the phase to `Closing`, releases the TSFN's only thread count with `mode`, and
  /// deletes every pending reference. Called from the registration record's cleanup hook, or
  /// right at registration when there is no record (after [`Self::give_up_sentinel`]).
  ///
  /// It must run before Node closes the TSFN at env teardown: the record's hook runs before the
  /// TSFN's own (hooks run newest first), so the release only drops the thread count to 0.
  /// Taking the write lock waits for any drop that is calling the TSFN right now, and no drop
  /// calls it afterwards. The pointer is swapped out under the lock, so the release happens at
  /// most once. Returns the release status, or `napi_ok` when there was nothing left to release.
  ///
  /// # Safety
  ///
  /// On `env`'s JS thread, while `env` can still delete references.
  pub(crate) unsafe fn close(
    &self,
    env: sys::napi_env,
    mode: sys::napi_threadsafe_function_release_mode,
  ) -> sys::napi_status {
    let (tsfn, refs, disposals) = {
      let mut phase = self.write_phase();
      if *phase != CustomGcPhase::Dead {
        *phase = CustomGcPhase::Closing;
      }
      (
        self.tsfn.swap(ptr::null_mut(), Ordering::SeqCst),
        std::mem::take(&mut *self.lock_pending()),
        std::mem::take(&mut *self.lock_pending_disposals()),
      )
    };
    let status = if tsfn.is_null() {
      sys::Status::napi_ok
    } else {
      unsafe { sys::napi_release_threadsafe_function(tsfn, mode) }
    };
    let deleted = delete_refs(env, refs);
    REFS_DELETED_AT_TEARDOWN.fetch_add(deleted, Ordering::Relaxed);
    run_deferred_disposals(env, disposals, false);
    status
  }

  /// Backstop for when Node closes the TSFN: no drop calls it again.
  fn mark_closing(&self) {
    let mut phase = self.write_phase();
    if *phase == CustomGcPhase::Open {
      *phase = CustomGcPhase::Closing;
    }
  }

  /// Deletes the sentinel's strong reference, so it is collected as an ordinary object and does
  /// nothing then. For a handle no registration record owns: nothing would keep it alive.
  ///
  /// # Safety
  ///
  /// On `env`'s JS thread, env alive.
  pub(crate) unsafe fn give_up_sentinel(&self, env: sys::napi_env) {
    #[cfg(not(target_family = "wasm"))]
    {
      let sentinel_ref = self.sentinel_ref.swap(ptr::null_mut(), Ordering::SeqCst);
      if !sentinel_ref.is_null() {
        delete_sentinel_ref(env, sentinel_ref);
      }
    }
    #[cfg(target_family = "wasm")]
    let _ = env;
  }

  /// From the late sentinel's finalizer, after it took the sentinel's reference: moves the phase
  /// to `Dead` and deletes every pending reference. On `env`'s JS thread, at env teardown.
  #[cfg(not(target_family = "wasm"))]
  fn finish_teardown(&self, env: sys::napi_env) {
    let (refs, disposals, keep_alive) = {
      let mut phase = self.write_phase();
      *phase = CustomGcPhase::Dead;
      (
        std::mem::take(&mut *self.lock_pending()),
        std::mem::take(&mut *self.lock_pending_disposals()),
        self
          .teardown_keep_alive
          .lock()
          .unwrap_or_else(std::sync::PoisonError::into_inner)
          .take(),
      )
    };
    let deleted = delete_refs(env, refs);
    REFS_DELETED_AT_TEARDOWN.fetch_add(deleted, Ordering::Relaxed);
    run_deferred_disposals(env, disposals, false);
    drop(keep_alive);
  }
}

#[cfg(all(feature = "napi4", not(feature = "noop")))]
fn run_deferred_disposals(
  env: sys::napi_env,
  disposals: Vec<DeferredDisposeItem>,
  throw_on_err: bool,
) {
  let total = disposals.len();
  let mut batch = crate::bindgen_runtime::DeferredDisposeBatch::new(throw_on_err);
  for (idx, item) in disposals.into_iter().enumerate() {
    unsafe { batch.run(env, item.ptr, item.finalize, idx + 1 < total) };
  }
  batch.finish();
}

/// Deletes the sentinel's strong reference, which the caller swapped out of `sentinel_ref`, so it
/// is deleted once. On `env`'s JS thread, env alive or tearing down: the reference is on the env's
/// plain-reference list, which Node finalizes after the list of wrapped objects
/// (`napi_env__::DeleteMe`), so deleting it from the sentinel's finalizer is allowed.
#[cfg(all(feature = "napi4", not(feature = "noop"), not(target_family = "wasm")))]
fn delete_sentinel_ref(env: sys::napi_env, sentinel_ref: sys::napi_ref) {
  if unsafe { sys::napi_delete_reference(env, sentinel_ref) } == sys::Status::napi_ok {
    SENTINEL_REFS_DELETED.fetch_add(1, Ordering::Relaxed);
  }
}

/// Unrefs each reference and deletes it at refcount 0, as each was created at refcount 1. Returns
/// how many were deleted. On `env`'s JS thread, env alive. Neither call has a `NAPI_PREAMBLE`, on
/// Node or on emnapi, so this works while the env refuses JavaScript.
#[cfg(all(feature = "napi4", not(feature = "noop")))]
fn delete_refs(env: sys::napi_env, refs: Vec<usize>) -> usize {
  let mut deleted = 0;
  for reference in refs {
    let reference = reference as sys::napi_ref;
    let mut ref_count = 0;
    if unsafe { sys::napi_reference_unref(env, reference, &mut ref_count) } == sys::Status::napi_ok
      && ref_count == 0
      && unsafe { sys::napi_delete_reference(env, reference) } == sys::Status::napi_ok
    {
      deleted += 1;
    }
  }
  deleted
}

/// The custom-GC handle of `env`, to capture when a value takes a reference in `env`. Call it on
/// `env`'s JS thread.
///
/// Keyed by env, not by thread: one addon image can be registered into several live envs on one
/// thread (`process.dlopen` twice, a hardlinked `.node`, Electron frames), and each load has its
/// own TSFN that is released at its own env's teardown. `None` when `env` has no live
/// registration record (registration failed, or teardown already ran).
#[cfg(all(feature = "napi4", not(feature = "noop")))]
pub(crate) fn custom_gc_handle_for_env(
  env: sys::napi_env,
) -> Option<std::sync::Arc<CustomGcHandle>> {
  // clone = one refcount inc, at from_napi_value capture
  crate::bindgen_runtime::env_registration::custom_gc(env)
}

/// Whether the current thread is the JS thread of `handle`'s env and that env is not torn down:
/// a live registration record on this thread holds this exact handle. Compares allocations, so it
/// is immune to env-pointer reuse.
#[cfg(all(feature = "napi4", not(feature = "noop")))]
pub(crate) fn current_thread_owns_custom_gc(handle: &std::sync::Arc<CustomGcHandle>) -> bool {
  crate::bindgen_runtime::env_registration::holds_custom_gc(handle)
}

/// Creates this env's custom-GC TSFN and its handle. Publishes nothing and adds no hook: the
/// caller hands the handle to the env's registration record, whose cleanup hook releases the
/// TSFN. `None` when the TSFN could not be created (an exception is then pending).
#[cfg(all(feature = "napi4", not(feature = "noop")))]
pub(super) fn create_custom_gc(env: sys::napi_env) -> Option<std::sync::Arc<CustomGcHandle>> {
  // Per-env custom-GC TSFN (#3357): created for EVERY env. It is `napi_unref`'d so it never pins
  // the event loop (worker terminate/exit cannot hang), and passes null for `func` because
  // `custom_gc` never invokes a JS callback — avoiding an unused JS function allocation and
  // strong root per load on modern runtimes (Node >= 10.17 / >= 12.6, Bun, Deno, emnapi).
  // Early Node-API 4 hosts (Node 10.6–10.16, 12.0–12.5) reject a null `func` with
  // `napi_invalid_arg`, so we fall back to a dummy JS function only on that error. Its initial
  // thread count of 1 is released by the registration record's cleanup hook; Node then closes it
  // at env teardown and calls `custom_gc_handle_finalize`.
  let mut async_resource_name = ptr::null_mut();
  check_status_or_throw!(
    env,
    unsafe { sys::napi_create_string_utf8(env, c"CustomGC".as_ptr(), 8, &mut async_resource_name) },
    "Create async resource string in napi_register_module_v1"
  );
  let handle = std::sync::Arc::new(CustomGcHandle::new());
  let weak_ptr = std::sync::Arc::downgrade(&handle).into_raw();
  let mut custom_gc_tsfn = ptr::null_mut();
  let mut status = unsafe {
    sys::napi_create_threadsafe_function(
      env,
      ptr::null_mut(),
      ptr::null_mut(),
      async_resource_name,
      0,
      1,
      weak_ptr.cast_mut().cast(),
      Some(custom_gc_handle_finalize),
      ptr::null_mut(),
      Some(custom_gc),
      &mut custom_gc_tsfn,
    )
  };
  if status == sys::Status::napi_invalid_arg {
    let mut is_pending = false;
    if unsafe { sys::napi_is_exception_pending(env, &mut is_pending) } == sys::Status::napi_ok
      && !is_pending
    {
      let mut custom_gc_fn = ptr::null_mut();
      if unsafe {
        sys::napi_create_function(
          env,
          c"custom_gc".as_ptr(),
          9,
          Some(empty),
          ptr::null_mut(),
          &mut custom_gc_fn,
        )
      } == sys::Status::napi_ok
      {
        custom_gc_tsfn = ptr::null_mut();
        status = unsafe {
          sys::napi_create_threadsafe_function(
            env,
            custom_gc_fn,
            ptr::null_mut(),
            async_resource_name,
            0,
            1,
            weak_ptr.cast_mut().cast(),
            Some(custom_gc_handle_finalize),
            ptr::null_mut(),
            Some(custom_gc),
            &mut custom_gc_tsfn,
          )
        };
      }
    }
  }
  if status != sys::Status::napi_ok || custom_gc_tsfn.is_null() {
    // reclaim the leaked weak count before bailing
    drop(unsafe { std::sync::Weak::from_raw(weak_ptr) });
    check_status_or_throw!(
      env,
      status,
      "Create Custom GC ThreadsafeFunction in napi_register_module_v1 failed"
    );
    // `napi_create_threadsafe_function` only fails under resource exhaustion;
    // `check_status_or_throw!` above leaves a pending exception. Values captured in this env then
    // record no handle.
    return None;
  }
  handle
    .tsfn
    .store(custom_gc_tsfn, std::sync::atomic::Ordering::SeqCst);
  // Unreachable in practice: Node and emnapi (with threads) both return `napi_ok` for a TSFN
  // they just created. The handle is still returned, so the record releases the TSFN at teardown.
  check_status_or_throw!(
    env,
    unsafe { sys::napi_unref_threadsafe_function(env, custom_gc_tsfn) },
    "Unref Custom GC ThreadsafeFunction in napi_register_module_v1 failed"
  );
  #[cfg(not(target_family = "wasm"))]
  create_custom_gc_sentinel(env, &handle);
  Some(handle)
}

/// Wrap data of a late sentinel.
#[cfg(all(feature = "napi4", not(feature = "noop"), not(target_family = "wasm")))]
struct CustomGcSentinel {
  /// Only a `Weak`: the sentinel must not keep the handle alive (on Deno it is never finalized).
  handle: std::sync::Weak<CustomGcHandle>,
  /// The handle's `sentinel_ref`. The finalizer deletes the reference through it even when the
  /// handle is gone.
  sentinel_ref: std::sync::Arc<std::sync::atomic::AtomicPtr<sys::napi_ref__>>,
}

/// Adds the late sentinel of `handle` (see `CustomGcHandle`): a plain object wrapped with
/// `napi_wrap`, whose wrap data is a `CustomGcSentinel`, kept by a strong reference. Called
/// before any module-init code. Best effort: without it, references released after the cleanup
/// hook leak, as they did before.
#[cfg(all(feature = "napi4", not(feature = "noop"), not(target_family = "wasm")))]
fn create_custom_gc_sentinel(env: sys::napi_env, handle: &std::sync::Arc<CustomGcHandle>) {
  let mut object = ptr::null_mut();
  if unsafe { sys::napi_create_object(env, &mut object) } != sys::Status::napi_ok {
    return;
  }
  let data = Box::into_raw(Box::new(CustomGcSentinel {
    handle: std::sync::Arc::downgrade(handle),
    sentinel_ref: handle.sentinel_ref.clone(),
  }));
  if unsafe {
    sys::napi_wrap(
      env,
      object,
      data.cast(),
      Some(custom_gc_sentinel_finalize),
      ptr::null_mut(),
      ptr::null_mut(),
    )
  } != sys::Status::napi_ok
  {
    drop(unsafe { Box::from_raw(data) });
    return;
  }
  let mut sentinel_ref = ptr::null_mut();
  // Without the reference the object is collected some time later, and its finalizer, finding no
  // `sentinel_ref`, does nothing.
  if unsafe { sys::napi_create_reference(env, object, 1, &mut sentinel_ref) }
    == sys::Status::napi_ok
  {
    handle.sentinel_ref.store(sentinel_ref, Ordering::SeqCst);
  }
}

/// Finalizer of the late sentinel. Kept by a strong reference, it runs at env teardown, on the
/// env's JS thread, while the env can still delete references. `data` is the `CustomGcSentinel`.
#[cfg(all(feature = "napi4", not(feature = "noop"), not(target_family = "wasm")))]
unsafe extern "C" fn custom_gc_sentinel_finalize(
  env: sys::napi_env,
  data: *mut std::ffi::c_void,
  _hint: *mut std::ffi::c_void,
) {
  if data.is_null() {
    return;
  }
  let sentinel = unsafe { Box::from_raw(data.cast::<CustomGcSentinel>()) };
  // Taken first, as before the phase change: a drop that finds no sentinel leaks its reference
  // instead of waiting. Null when the sentinel was given up at registration and then collected
  // as an ordinary object, or never got its reference: nothing to do.
  let sentinel_ref = sentinel
    .sentinel_ref
    .swap(ptr::null_mut(), Ordering::SeqCst);
  if sentinel_ref.is_null() {
    return;
  }
  if let Some(handle) = sentinel.handle.upgrade() {
    handle.finish_teardown(env);
  }
  // Deleted whether or not the handle is still alive.
  delete_sentinel_ref(env, sentinel_ref);
}

#[cfg(all(feature = "napi4", not(feature = "noop")))]
unsafe extern "C" fn empty(_env: sys::napi_env, _info: sys::napi_callback_info) -> sys::napi_value {
  ptr::null_mut()
}

// Per-env custom-GC finalize (#3357): moves the handle to `Closing` when Node closes the TSFN.
// `CustomGcHandle::close` (from the registration record's cleanup hook, or right at registration
// when there is no record) has already done it; this is a backstop. `finalize_data` is the
// `Weak<CustomGcHandle>` smuggled in via `thread_finalize_data`; we reclaim that weak count here.
// It stays a `Weak`, so a runtime that never runs TSFN finalizers (Deno at worker terminate) does
// not leak the handle.
#[cfg(all(feature = "napi4", not(feature = "noop")))]
unsafe extern "C" fn custom_gc_handle_finalize(
  _env: sys::napi_env,
  finalize_data: *mut std::ffi::c_void,
  _finalize_hint: *mut std::ffi::c_void,
) {
  if finalize_data.is_null() {
    return;
  }
  if let Some(handle) =
    unsafe { std::sync::Weak::<CustomGcHandle>::from_raw(finalize_data.cast()) }.upgrade()
  {
    handle.mark_closing();
  }
  // temp Weak dropped here -> reclaims the weak count
}

#[cfg(all(feature = "napi4", not(feature = "noop")))]
// The custom-GC TSFN's wake: deletes pending references on the env's JS thread. `data` is a
// `Weak<CustomGcHandle>` token, one per wake, consumed on every path (a `Weak` drop needs no env).
extern "C" fn custom_gc(
  env: sys::napi_env,
  _js_callback: sys::napi_value,
  _context: *mut std::ffi::c_void,
  data: *mut std::ffi::c_void,
) {
  if data.is_null() {
    return;
  }
  let token = unsafe { std::sync::Weak::<CustomGcHandle>::from_raw(data.cast()) };
  // A null env: Node empties the queue while it closes the TSFN at env teardown (mirrors the
  // generic call_js_cb guard in threadsafe_function.rs). Nothing is lost: references wait in
  // `pending`, never in the queue, for the cleanup hook (which ran before) or the sentinel.
  if env.is_null() {
    return;
  }
  if let Some(handle) = token.upgrade() {
    handle.drain_while_running(env);
  }
}
