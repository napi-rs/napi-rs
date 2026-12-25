/// True on builds where no second thread can EVER deliver a wake to a parked
/// `block_on`: every wasm build except the threaded WASI target (i.e. the
/// single-thread `wasm32-wasip1` build and `wasm32-unknown-unknown`). On such
/// a build a CurrentThread park decision with an empty queue and no pending
/// wake token is a PROVABLE deadlock. The threaded wasi build
/// (`wasm32-wasip1-threads`) has real OS threads, so its parks are not
/// provably dead and fall under the optional deadline detection instead, like
/// native builds.
///
/// `napi_runtime_wasi_threads` is emitted by this crate's build.rs for the exact
/// `wasm32-wasip1-threads` cargo TARGET. It is NOT derivable from built-in
/// cfgs: on current rustc the two WASI targets expose identical cfg sets --
/// `cfg!(target_feature = "atomics")` is false even on the threads target
/// (verified empirically; embedders needing the same discrimination use the
/// same build.rs mechanism).
pub(super) const THREADLESS_BUILD: bool =
  cfg!(all(target_family = "wasm", not(napi_runtime_wasi_threads)));

/// Threaded WASI: refresh this thread's view of the shared memory size where
/// work that another thread built starts or resumes on it. A no-op on every
/// other target.
///
/// V8 updates a shared wasm memory's size only on the thread that grew it.
/// The other threads keep checking `memory.fill`, `memory.copy` and atomics
/// (and, without V8's trap handler, every load and store) against their old
/// size, so they trap on pages another thread grew. napi's allocator
/// wrappers refresh under their lock, which covers a block the thread
/// allocates itself, but not one handed over from another thread: a task
/// that allocated on one worker and resumes on another, or a blocking
/// closure whose captures the submitter built. The receiving thread may fill
/// or copy into that memory without allocating first. So this runs at every
/// handoff:
///
/// - before each `Runnable::run`, in both flavors: every task poll, and
///   async-task's header atomics, which run before the future's own `poll`;
/// - before each `block_on` poll (CurrentThread, and MultiThread's parking
///   and cooperative loops): the caller parks between polls while other
///   threads grow the memory and finish the awaited work;
/// - at the start of `RegisteredBlockingFunction::run`: every queued
///   blocking closure, in both flavors;
/// - before the CurrentThread inline blocking closure. It runs on the
///   submitting thread, so there is no handoff, but that thread may be
///   behind all the same.
///
/// The check is one atomic load and one thread-local load, and it calls
/// `memory.grow(0)` only when another thread has seen a larger memory
/// (`napi_sys::wasi_heap_sync::refresh_if_behind`, which also counts those
/// refreshes). The state lives in napi-sys because napi's allocator writes it
/// and napi cannot depend on this crate (a cargo cycle through the default
/// `napi` feature). There is no public API: hosts get the refresh by running
/// work on this scheduler.
#[cfg(napi_runtime_wasi_threads)]
#[inline(always)]
pub(super) fn on_thread_handoff() {
  napi_sys::wasi_heap_sync::refresh_if_behind();
}

/// See the threaded-WASI version above; nothing to refresh here.
#[cfg(not(napi_runtime_wasi_threads))]
#[inline(always)]
pub(super) fn on_thread_handoff() {}
