#[cfg(all(
  any(feature = "tokio_rt", feature = "async-runtime"),
  feature = "napi4"
))]
use std::ffi::CStr;
#[cfg(all(
  any(feature = "tokio_rt", feature = "async-runtime"),
  feature = "napi4"
))]
use std::sync::atomic::{AtomicBool, Ordering};

use super::napi_register_module_v1;
use crate::sys;

#[no_mangle]
unsafe extern "C" fn napi_register_wasm_v1(
  env: sys::napi_env,
  exports: sys::napi_value,
) -> sys::napi_value {
  unsafe { napi_register_module_v1(env, exports) }
}

/// Report the Node-API module version to emnapi.
///
/// `emnapi`'s Emscripten `emnapiInit()` calls `Module._node_api_module_get_api_version_v1()`
/// without a guard, so the export must exist. It returns 8, the version Node.js and
/// `@emnapi/core` use when a module does not define this export, so Emscripten keeps the
/// same Node-API behaviour as native and WASI builds.
#[cfg(target_os = "emscripten")]
#[no_mangle]
extern "C" fn node_api_module_get_api_version_v1() -> i32 {
  8
}

/// Shut this addon's async runtime down while the WebAssembly environment can still call into
/// JavaScript.
///
/// The generated WASI loaders look this export up on the instantiated module and call it,
/// synchronously and on the main thread, as the *first* step of disposing the environment,
/// before `Context::destroy` flips emnapi's `canCallIntoJs` to `false`. It is therefore the
/// last moment at which a background task may still reach its `JsDeferred`: afterwards
/// `napi_call_threadsafe_function` reports `napi_closing`, a settle from a task that is still
/// running traps the instance, and the promise it owned can never settle.
///
/// On every target `napi_register_module_v1` registers `thread_cleanup` with
/// `napi_add_env_cleanup_hook`. Node runs that hook while the env can still call into
/// JavaScript; emnapi runs it from `Context.destroy()`, after JavaScript calls are disabled.
/// This export is the pre-teardown barrier wasm lacks, and it performs the same teardown as the
/// hook, only early enough to be useful.
///
/// # Ordering this guarantees
///
/// 1. The loader calls this export. The environment is still fully active.
/// 2. A registered `AsyncRuntime` backend's `shutdown` hook runs and, per its documented
///    contract, returns only once every backend-owned thread, task, and blocking closure has
///    quiesced.
///    Tasks dropped by that shutdown reject their promises through the cancellation callback,
///    which reaches JavaScript from here.
/// 3. This export returns. Every settle produced on *this* thread has already been delivered —
///    the promises are rejected, their `.then` handlers queued as microtasks. The set of
///    settles left waiting in the threadsafe-function queue is complete: the backend is
///    stopped, so nothing can append to it any more.
///
/// # Delivery, and the part that still needs the loader
///
/// `napi_call_threadsafe_function` only *appends* to the queue; on wasm the queue is dispatched
/// by the host, and `@emnapi/core` dispatches a main-thread call from a *macrotask*, two
/// coalescing turns later. Calling this export and `Context::destroy()` back to back — with no
/// turn of the event loop between them — would therefore strand every promise, because
/// `destroy()` runs the threadsafe function's cleanup hook, which drains the queue with a null
/// env and discards the settles.
///
/// So a settle made on this thread while this export is running does not go through the queue
/// at all: it runs straight into the promise, with the environment still fully alive. That
/// covers `wasm32-wasip1` outright, and every `wasm32-wasip1-threads` task whose cancellation
/// runs on the JavaScript thread. A host that cannot yield — a raw synchronous
/// `Context::destroy()`, a Node `process.on('exit')` handler — gets those promises settled.
///
/// What it cannot cover is a settle produced on *another* thread, which has no way to reach the
/// promise except the queue. [`napi_wasm_env_cleanup_pending`] counts exactly those. A loader
/// that can yield must, after this returns, yield real event-loop turns until that count reports
/// zero and only then destroy the environment; the generated loaders do. A host that cannot
/// yield still cannot get that half of the guarantee — it is the documented limitation of
/// `process.on('exit')`.
///
/// The built-in Tokio path keeps `shutdown_async_runtime`'s existing best-effort
/// `shutdown_background` semantics: it starts the drain here instead of
/// after teardown, but it does not join Tokio's workers. Blocking on them would be the wrong
/// trade on wasm, where this runs on the only thread that can drain the threadsafe-function
/// queue and, in a browser, may not block at all. Addons that need the hard guarantee register
/// an `AsyncRuntime` backend, whose `shutdown` contract provides it.
///
/// # The runtime stays down
///
/// Calling this declares the environment to be disposing, and that declaration outlives the
/// call: the runtime is latched against restart until a *new* environment registers this addon
/// image. Yielding to the event loop — which the drain above requires — lets arbitrary
/// JavaScript run, and an addon export called from it would otherwise restart the runtime this
/// just quiesced, behind the back of a drain that has no way to see the new work. From here on,
/// `start_async_runtime` is a no-op and every runtime-backed call returns a promise rejected
/// with [`Status::Cancelled`](crate::Status) rather than starting work the environment is about
/// to destroy.
///
/// Synchronous exports keep working, with one exception: the built-in Tokio compatibility
/// helpers (`napi::spawn`, `napi::block_on`, `napi::spawn_blocking`) hand back a `JoinHandle`
/// or the future's own output, so they have no way to answer "declined" — they panic instead of
/// accepting work the environment is about to destroy. That is what they already did in every
/// configuration whose runtime the teardown actually drained; the latch extends it to the
/// combined `async-runtime` + `tokio_rt` build, where the built-in runtime is typically never
/// constructed and a post-barrier call would otherwise construct one. See
/// `tokio_runtime::built_in_tokio::refuse_tokio_helper_during_wasm_env_disposal`.
///
/// Repeated calls are harmless — the loaders guard against them anyway, and the env cleanup hook
/// that `Context.destroy()` runs later performs the same idempotent teardown.
///
/// # The two-phase form
///
/// This export waits: step 2 above returns only once the backend has quiesced, and on
/// `wasm32-wasip1-threads` the thread it waits on is the same JavaScript thread a running
/// blocking closure may be waiting for a turn from. [`napi_prepare_wasm_env_cleanup_begin`],
/// [`napi_wasm_runtime_work_pending`] and [`napi_prepare_wasm_env_cleanup_finish`] are the same
/// teardown split so a loader can put real event-loop turns between the two halves. This export
/// is exactly `begin(); finish();` — a host that cannot yield keeps calling it and keeps
/// today's behaviour, and a loader that has not been taught the split keeps working unchanged.
/// The barrier spans both halves, so the delivery guarantee above is the same either way.
///
/// A loader must feature-detect the split (`typeof … === 'function'`) and fall back to this
/// export, for the same reason it already feature-detects this one: `napi-build` and `napi` are
/// versioned independently.
#[no_mangle]
extern "C" fn napi_prepare_wasm_env_cleanup() {
  #[cfg(all(
    any(feature = "tokio_rt", feature = "async-runtime"),
    feature = "napi4"
  ))]
  {
    // Byte for byte the sequence this export has always run, now expressed as its two halves
    // back to back with nothing in between: open the mailbox, latch, raise the barrier, shut the
    // backend down, drain the mailbox, lower the barrier. The split exports exist so a loader
    // can put event-loop turns in the middle; a host that cannot yield calls this one and gets
    // exactly today's behaviour.
    let _ = wasm_env_cleanup_begin();
    wasm_env_cleanup_finish();
  }
}

/// Phase 1 of [`napi_prepare_wasm_env_cleanup`]: shut the addon's async runtime down without
/// waiting for the work that is still running, and report whether any is.
///
/// Returns 1 while the announced stop still owes a wait — backend-owned work that is still
/// live, or a rejected submission whose destructor is still running on another thread — and 0
/// when [`napi_prepare_wasm_env_cleanup_finish`] will not block. A loader that can yield calls this,
/// then turns its event loop — polling [`napi_wasm_runtime_work_pending`] — until it reports the
/// work finished, and calls `finish` then; the poll carries no bound, because a bound would not
/// end the wait, only move it out of reach. Those turns are the whole point: on
/// `wasm32-wasip1-threads` this export is entered from the JavaScript thread, which is also the
/// only thread that can give a running blocking closure the JavaScript turn *it* is waiting for,
/// so joining inside a single call waits for work that can never finish.
///
/// Everything [`napi_prepare_wasm_env_cleanup`] documents about the barrier, the disposal latch
/// and the runtime staying down applies from here — the barrier is raised by this call and stays
/// raised until `finish`, which is what keeps the cancellations the backend produces *during the
/// host's turns* settling straight into their promises instead of into a queue a synchronous
/// `Context.destroy()` would discard.
///
/// A second call before `finish` starts no second teardown and never waits: it just re-reports
/// the poll, so a loader may call it again from a host turn. A backend that does not implement
/// [`AsyncRuntime::begin_shutdown`](crate::bindgen_prelude::AsyncRuntime::begin_shutdown)
/// performs its whole teardown here and reports 0, which is exactly the single-call behaviour.
///
/// Calling `finish` is not optional. It is the call that joins, so a loader that gives up on the
/// poll must still make it — the degradation is back to today's blocking teardown, never to a
/// stranded promise.
#[no_mangle]
extern "C" fn napi_prepare_wasm_env_cleanup_begin() -> u32 {
  #[cfg(all(
    any(feature = "tokio_rt", feature = "async-runtime"),
    feature = "napi4"
  ))]
  {
    wasm_env_cleanup_begin()
  }
  #[cfg(not(all(
    any(feature = "tokio_rt", feature = "async-runtime"),
    feature = "napi4"
  )))]
  {
    0
  }
}

/// Whether the announced stop still owes a wait that
/// [`napi_prepare_wasm_env_cleanup_finish`] would have to make — backend-owned work that is
/// still live, or a rejected submission whose destructor is still running on another thread:
/// 1 yes, 0 no.
///
/// The poll for the window between the two phases. Never blocks and is safe to call at any
/// time, including before any `begin` and after `finish` — it then answers for the runtime as it
/// stands. Never blocking includes locks: the backend answers 1 while a lock its answer is read
/// under is held elsewhere (see
/// [`AsyncRuntime::shutdown_work_pending`](crate::bindgen_prelude::AsyncRuntime::shutdown_work_pending)),
/// so a worker that trapped while holding one costs the loader another turn, in which it sees
/// the crash, instead of parking the JavaScript thread for good. It reports the *runtime's*
/// work, which is a different question from
/// [`napi_wasm_env_cleanup_pending`] (settlements already queued for dispatch) and from
/// [`napi_wasm_async_work_pending`] (`napi_async_work` items); a full disposal drains all three.
#[no_mangle]
extern "C" fn napi_wasm_runtime_work_pending() -> u32 {
  #[cfg(all(
    any(feature = "tokio_rt", feature = "async-runtime"),
    feature = "napi4"
  ))]
  {
    wasm_env_cleanup_work_pending()
  }
  #[cfg(not(all(
    any(feature = "tokio_rt", feature = "async-runtime"),
    feature = "napi4"
  )))]
  {
    0
  }
}

/// Raises the flag the JavaScript thread's cleanup waits check, on `wasm32-wasip1-threads`: a
/// wasm thread of this instance died.
///
/// A pool thread that traps unwinds nothing, so a lock it held stays held and work it was
/// running never retires. [`napi_prepare_wasm_env_cleanup_begin`],
/// [`napi_prepare_wasm_env_cleanup_finish`] and [`napi_prepare_wasm_env_cleanup`] would then
/// wait on the JavaScript thread for good, where the loader cannot see the crash. With the flag
/// up, the `napi-async-runtime` backend's shutdown waits there (they wait in short slices) trap
/// instead, and the loader turns the throw into its crash rejection.
///
/// The generated worker raises the flag through [`napi_wasm_thread_crash_flag_address`] and
/// calls this only when it has no view of that word but has an instance. Either way it does so
/// after it raised the loader's own crash flag, so the loader sees that flag once the trap
/// reaches it.
///
/// Safe to call from the thread that just trapped: it stores one atomic, with no lock and no
/// allocation.
#[cfg(napi_wasi_threads)]
#[no_mangle]
extern "C" fn napi_wasm_thread_crashed() {
  napi_sys::wasi_thread_crash::mark_thread_crashed();
}

/// The address in linear memory of the flag [`napi_wasm_thread_crashed`] raises: one 4-byte,
/// 4-aligned word, 0 until a wasm thread of this instance dies.
///
/// The loader reads it once, on the JavaScript thread, and gives each pool worker an
/// `Int32Array` over that word of the shared memory. A worker raises the flag with
/// `Atomics.store`, which needs no instance, so a worker that fails while it loads — after the
/// thread spawn that created it already returned — raises it too; the export above needs the
/// instance that worker never got. The loader and worker feature-detect this export, so an addon
/// built against an older napi keeps the unbounded waits.
#[cfg(napi_wasi_threads)]
#[no_mangle]
extern "C" fn napi_wasm_thread_crash_flag_address() -> *const std::sync::atomic::AtomicI32 {
  napi_sys::wasi_thread_crash::thread_crash_flag()
}

/// Phase 2 of [`napi_prepare_wasm_env_cleanup`]: join what
/// [`napi_prepare_wasm_env_cleanup_begin`] left running, replay the cancellations that were
/// parked for this thread, and lower the barrier.
///
/// This is the call that delivers the quiescence guarantee, so it may block — a loader that
/// exhausted its poll budget still has to make it, and simply blocks as a single-call teardown
/// would have. Afterwards the addon is in exactly the state one `napi_prepare_wasm_env_cleanup`
/// leaves it in, and the loader continues with the settlement drain
/// ([`napi_wasm_env_cleanup_pending`]) and `Context.destroy()`.
///
/// Idempotent: a `finish` with no `begin` outstanding is a no-op — it tears nothing down,
/// replays nothing and lowers no barrier — so an unpaired or repeated call cannot leave the
/// barrier counter below zero or shut a restarted runtime down behind a loader's back.
#[no_mangle]
extern "C" fn napi_prepare_wasm_env_cleanup_finish() {
  #[cfg(all(
    any(feature = "tokio_rt", feature = "async-runtime"),
    feature = "napi4"
  ))]
  {
    wasm_env_cleanup_finish();
  }
}

/// Whether a [`wasm_env_cleanup_begin`] is outstanding — that is, whether the barrier is raised
/// and a [`wasm_env_cleanup_finish`] is owed.
///
/// A plain static rather than a thread local: the cleanup exports are entered from the
/// JavaScript thread only (emnapi runs module registration, and therefore the whole disposal
/// handshake, on the main thread), and this also has to be observable from the module
/// registration that releases it.
#[cfg(all(
  any(feature = "tokio_rt", feature = "async-runtime"),
  feature = "napi4"
))]
static WASM_ENV_CLEANUP_BEGUN: AtomicBool = AtomicBool::new(false);

/// The shared body of `napi_prepare_wasm_env_cleanup_begin` and the first half of
/// `napi_prepare_wasm_env_cleanup`.
#[cfg(all(
  any(feature = "tokio_rt", feature = "async-runtime"),
  feature = "napi4"
))]
fn wasm_env_cleanup_begin() -> u32 {
  // A second phase 1 re-reports the poll and does nothing else: it must not raise the barrier
  // again (the matching `finish` lowers it once), must not re-open the mailbox, and must not
  // start a second backend teardown over the one already outstanding.
  if WASM_ENV_CLEANUP_BEGUN.load(Ordering::SeqCst) {
    return wasm_env_cleanup_work_pending();
  }
  // Park, then replay on this thread: a backend that drops a cancelled task on one of its own
  // worker threads (the `napi-async-runtime` crate's MultiThread flavor on
  // `wasm32-wasip1-threads` routinely does) would otherwise reject that task's promise from
  // the worker, where the settle can only go into the threadsafe-function queue — and a host
  // that calls the raw, synchronous `Context.destroy()` drains that queue with a null env and
  // discards it. Opening before the shutdown covers every cancellation it produces; draining in
  // `finish`, still inside the barrier, is what makes each of those rejections settle its
  // promise directly. See `tokio_runtime::wasm_disposal::WASM_CANCEL_MAILBOX`.
  #[cfg(feature = "async-runtime")]
  crate::tokio_runtime::open_wasm_cancel_mailbox();
  // Latch *before* the shutdown, and leave it latched after this returns: the drain that
  // follows is an event loop, so the rejections this shutdown delivers run their JavaScript
  // handlers while the environment is still alive, and an addon export called from one of them
  // would otherwise restart the very runtime that just quiesced — behind the back of a drain
  // that cannot see the restarted work. Runtime-backed calls made from here on reject with a
  // defined error instead.
  crate::tokio_runtime::latch_wasm_env_disposal();
  // Deliver, do not queue: for as long as the barrier is raised, a `JsDeferred` settled on this
  // thread settles its promise directly instead of appending to a queue the host dispatches two
  // macrotasks later — which a caller that destroys the environment synchronously never
  // reaches. It stays raised across the host's turns and is lowered by `finish`, so ordinary
  // settles after the teardown go back through the queue.
  crate::js_values::enter_wasm_env_cleanup_barrier();
  // Record the outstanding phase BEFORE the backend call: that call runs cancellation callbacks,
  // and anything they reach must see a handshake in progress.
  WASM_ENV_CLEANUP_BEGUN.store(true, Ordering::SeqCst);
  u32::from(crate::tokio_runtime::begin_shutdown_async_runtime())
}

/// The shared body of `napi_wasm_runtime_work_pending`.
#[cfg(all(
  any(feature = "tokio_rt", feature = "async-runtime"),
  feature = "napi4"
))]
fn wasm_env_cleanup_work_pending() -> u32 {
  u32::from(crate::tokio_runtime::async_runtime_work_pending())
}

/// The shared body of `napi_prepare_wasm_env_cleanup_finish` and the second half of
/// `napi_prepare_wasm_env_cleanup`.
#[cfg(all(
  any(feature = "tokio_rt", feature = "async-runtime"),
  feature = "napi4"
))]
fn wasm_env_cleanup_finish() {
  // No phase 1 outstanding: tear nothing down and, crucially, lower no barrier — the counter
  // this would decrement belongs to whoever raised it.
  if !WASM_ENV_CLEANUP_BEGUN.swap(false, Ordering::SeqCst) {
    return;
  }
  crate::tokio_runtime::finish_shutdown_async_runtime();
  // Still inside the barrier, so every parked rejection settles its promise directly.
  #[cfg(feature = "async-runtime")]
  crate::tokio_runtime::drain_wasm_cancel_mailbox();
  crate::js_values::leave_wasm_env_cleanup_barrier();
}

/// Unwind a phase 1 whose phase 2 never ran, at the only point where a new environment can take
/// over this image: [`napi_register_module_v1`].
///
/// Phase 1 leaves four pieces of state behind — [`WASM_ENV_CLEANUP_BEGUN`], the registry's phase
/// (`begin_deactivate` does not reset it; only `finish_deactivate` does), the cancel mailbox and
/// the cleanup barrier on this thread. A host that walked away between the phases and then
/// registered a new environment over the same linear memory would otherwise inherit all four:
/// its first dispatch would spawn into a backend that already stopped and that nothing will
/// start again, every `JsDeferred` settled on this thread would bypass the threadsafe-function
/// queue for the rest of the process, and the next teardown's drain would invoke cancellation
/// callbacks belonging to the environment that went away.
///
/// # Two outcomes, and neither of them joins
///
/// Registration must never block. It runs on the JavaScript thread with no host turn available
/// until it returns, which is the very thing phase 2 may need: on `wasm32-wasip1-threads` the
/// backend work phase 1 left running can be waiting for a JavaScript turn of its own (see
/// `examples/custom-async-runtime/src/lib.rs`, `begin_shutdown`). Joining here would wait for
/// work that only this thread could release — the deadlock the two-phase split exists to avoid.
/// So the poll decides:
///
/// * **[`crate::tokio_runtime::async_runtime_work_pending`] reads false** — phase 2 has nothing
///   to wait for, so run it. It delivers the quiescence the abandoned disposal owed and resets
///   the registry to `Idle`, which is what lets the new environment start the backend again.
///   Registration continues normally.
/// * **It reads true** — do not join. Lower the barrier, take the mailbox out of the way, leave
///   the registry phase, the owed `finish` ([`WASM_ENV_CLEANUP_BEGUN`] stays set) and the
///   disposal latch exactly as phase 1 left them, and refuse the registration with an error
///   naming the call the host skipped. The image stays in the state a loader can still finish:
///   once the work is released, `napi_prepare_wasm_env_cleanup_finish` joins it from a real host
///   turn and the next registration takes the branch above.
///
/// The barrier comes down in both, and neither replays what is parked: see
/// [`crate::tokio_runtime::discard_wasm_cancel_mailbox`].
///
/// Runs on the JavaScript thread: emnapi registers modules on the main thread only, which is the
/// same thread phase 1 ran on, so the barrier lowered here is the one that was raised — and the
/// same thread the cleanup exports are entered from, so the non-atomic read/write pair below
/// races with nobody.
#[cfg(all(
  any(feature = "tokio_rt", feature = "async-runtime"),
  feature = "napi4"
))]
pub(super) fn unwind_abandoned_wasm_env_cleanup() -> std::result::Result<(), &'static CStr> {
  if !WASM_ENV_CLEANUP_BEGUN.load(Ordering::SeqCst) {
    return Ok(());
  }
  // Lower the barrier *first*, before anything below can produce a single cancellation. A
  // cancellation raised on this thread while the barrier is up is invoked on the spot
  // (`tokio_runtime::wasm_disposal::park_cancel_for_js_thread`), and "on the spot" now means rejecting a
  // deferred whose environment is gone. With the barrier down, a cancellation from any thread
  // is parked in the still-open mailbox instead — and taken out of the way below.
  crate::js_values::reset_wasm_env_cleanup_barrier();
  if crate::tokio_runtime::async_runtime_work_pending() {
    // The abandoned teardown still owes a join, and this is the one place that must not perform
    // it. Everything that outlives this call is left standing on purpose: the registry phase, so
    // a later `finish` still joins the real backend; `WASM_ENV_CLEANUP_BEGUN`, so that `finish`
    // is not a no-op; and the disposal latch, so nothing restarts a runtime that is still
    // stopping. Only the mailbox goes, because its entries belong to the environment that walked
    // away.
    #[cfg(feature = "async-runtime")]
    crate::tokio_runtime::discard_wasm_cancel_mailbox();
    return Err(c"Cannot register a new environment over this addon image: the previous environment's two-phase wasm env cleanup was abandoned with async runtime work still pending, and finishing it here would join work that is waiting for a JavaScript turn this registration is holding. Call napi_prepare_wasm_env_cleanup_finish (once napi_wasm_runtime_work_pending reads 0) before re-registering.");
  }
  // Phase 2 for real — it cannot wait, because nothing is pending — and the handshake is over.
  WASM_ENV_CLEANUP_BEGUN.store(false, Ordering::SeqCst);
  crate::tokio_runtime::finish_shutdown_async_runtime();
  #[cfg(feature = "async-runtime")]
  crate::tokio_runtime::discard_wasm_cancel_mailbox();
  Ok(())
}

/// How many promise settlements are queued in the threadsafe-function queue and have not been
/// dispatched back into JavaScript yet.
///
/// This is the settlement half of the [`napi_prepare_wasm_env_cleanup`] handshake. The barrier
/// makes the queued set complete; this export makes it observable, so the generated loaders can
/// yield event-loop turns until it reads zero and destroy the environment only then. Without
/// it a loader could only guess a turn count, and the guess would be wrong the moment
/// `@emnapi/core` changed how it coalesces wakeups — or the moment the settle came from a
/// `wasm32-wasip1-threads` worker, whose wakeup needs a `postMessage` round trip first.
///
/// It counts only settles that are already in the queue, never promises that are merely
/// pending, so a long-running task that shutdown did not cancel cannot make a loader spin.
///
/// Loaders must still bound their wait: this reaching zero is the success condition, not a
/// promise that it always will.
#[no_mangle]
extern "C" fn napi_wasm_env_cleanup_pending() -> u32 {
  #[cfg(feature = "napi4")]
  {
    crate::js_values::pending_deferred_settles()
  }
  #[cfg(not(feature = "napi4"))]
  {
    0
  }
}

/// How many `napi_async_work` this addon has queued that have not completed yet.
///
/// The async-work half of the same teardown handshake as
/// [`napi_wasm_env_cleanup_pending`]. That counter covers promise settlements sitting in the
/// threadsafe-function queue; it says nothing about `napi_async_work`, which
/// [`napi_prepare_wasm_env_cleanup`] does not touch at all. A loader that destroys the
/// environment — or terminates the pool threads — with a work still outstanding strands it:
/// the completion callback can no longer run, so the promise never settles and the emnapi
/// waiting-request counter that brackets the work never returns to zero, which on Node keeps a
/// `MessageChannel` port referenced and the process alive.
///
/// So the generated loaders drain first: cancel with
/// [`napi_wasm_cancel_pending_async_work`], then poll this until it reads zero, and only then
/// run the barrier and destroy. Unlike the settlement drain this one has no bound — reaching
/// zero is not merely the success condition, it is the only outcome that is not the stranding
/// it exists to prevent, and a task whose `execute` never returns would keep an *undisposed*
/// process alive in exactly the same way.
///
/// Counts work that is merely queued as well as work already executing: both still owe a
/// completion callback.
#[no_mangle]
extern "C" fn napi_wasm_async_work_pending() -> u32 {
  crate::async_work::pending_async_work()
}

/// Cancels every outstanding `napi_async_work`, and answers how many cancellations were
/// accepted.
///
/// The cancelling half of the handshake above, so that a drain waits only for work that is
/// actually running. `napi_cancel_async_work` succeeds only for a work no thread has started;
/// its completion callback then runs with `napi_cancelled`, which this crate turns into a
/// promise rejected with an `AbortError`. A refused cancellation means the work is already
/// executing and is left to finish normally — which it can, because a loader calls this before
/// terminating anything.
///
/// Either way the work reaches the same completion callback as an ordinary one, so the
/// registry behind [`napi_wasm_async_work_pending`] and the emnapi waiting-request counter
/// balance themselves. The return value is informational; a loader still polls the count.
#[no_mangle]
extern "C" fn napi_wasm_cancel_pending_async_work() -> u32 {
  crate::async_work::cancel_pending_async_work()
}
