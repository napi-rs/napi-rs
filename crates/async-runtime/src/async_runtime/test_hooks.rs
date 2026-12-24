#[cfg(napi_runtime_os_threads)]
use super::*;

#[cfg(all(test, napi_runtime_os_threads))]
thread_local! {
  pub(super) static DEPENDENCY_CLAIM_TEST_HOOK: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
    const { std::cell::RefCell::new(None) };
  pub(super) static CURRENT_THREAD_DISPATCH_CLAIM_TEST_HOOK:
    std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
      const { std::cell::RefCell::new(None) };
  pub(super) static CURRENT_THREAD_DISPATCH_PUBLICATION_BLOCKED_TEST_HOOK:
    std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
      const { std::cell::RefCell::new(None) };
  pub(super) static CURRENT_THREAD_DISPATCH_RECOVERY_TEST_HOOK:
    std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
      const { std::cell::RefCell::new(None) };
  pub(super) static CURRENT_THREAD_FAILED_PUBLICATION_RETIRED_TEST_HOOK:
    std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
      const { std::cell::RefCell::new(None) };
  pub(super) static CURRENT_THREAD_DISPATCH_CALL_TEST_HOOK:
    std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
      const { std::cell::RefCell::new(None) };
  pub(super) static CURRENT_THREAD_DISPATCH_RETURNED_TEST_HOOK:
    std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
      const { std::cell::RefCell::new(None) };
  pub(super) static CURRENT_THREAD_BLOCKING_CLAIM_TEST_HOOK:
    std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
      const { std::cell::RefCell::new(None) };
  pub(super) static CURRENT_THREAD_RUNNABLE_CLAIM_TEST_HOOK:
    std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
      const { std::cell::RefCell::new(None) };
  pub(super) static MULTI_THREAD_WORK_CLAIMED_TEST_HOOK:
    std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
      const { std::cell::RefCell::new(None) };
  pub(super) static MULTI_THREAD_WORK_STARTED_TEST_HOOK:
    std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
      const { std::cell::RefCell::new(None) };
  pub(super) static DEPENDENCY_PREDICATE_TEST_HOOK: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
    const { std::cell::RefCell::new(None) };
  pub(super) static BEFORE_OWNED_BLOCKING_QUEUE_CLAIM_TEST_HOOK:
    std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
      const { std::cell::RefCell::new(None) };
  pub(super) static WORKER_TLS_DROP_PROBE: std::cell::RefCell<Option<WorkerTlsDropProbe>> =
    const { std::cell::RefCell::new(None) };
}

#[cfg(all(test, napi_runtime_os_threads))]
pub(super) struct WorkerTlsDropProbe {
  pub(super) action: Option<WorkerTlsDropAction>,
}

// LOADER-LOCK RULE for every probe action below: TLS destructors run at
// thread exit -- on Windows inside `LdrShutdownThread`, which HOLDS the
// process loader lock while walking TLS callbacks. Any cross-thread wait
// here (condvar, channel recv, barrier, joining a thread) therefore freezes
// every other `thread::spawn` and thread-exit in the process -- and, with
// RUST_BACKTRACE=1, even panic reporting (dbghelp loads DLLs under the same
// lock). A previous `Wait { entered, release }` action parked the FIRST
// exiting worker's destructor on a condvar; the SECOND worker then could not
// even enter its destructor (loader lock), the release condition (both
// entered) became unsatisfiable, and the whole test suite went silent until
// the CI step timeout (Windows x64 jobs, runs 29195160953 / 86662331487).
// Destructor actions may only RECORD (atomic stores, non-blocking sends);
// ordering invariants are asserted from OUTSIDE, after `shutdown()` returns.
#[cfg(all(test, napi_runtime_os_threads))]
// `ReenterLifecycle`'s only constructor re-execs the test binary, which WASI
// cannot do, so on wasm the variant is declared but never built.
#[cfg_attr(target_family = "wasm", allow(dead_code))]
pub(super) enum WorkerTlsDropAction {
  /// Record-only: bump the shared counter so the harness can assert -- the
  /// instant `shutdown()` returns -- that every worker TLS destructor had
  /// already completed (the join barrier includes destructor completion).
  Record { completed: Arc<AtomicUsize> },
  ReenterLifecycle {
    controller: Arc<RuntimeController>,
    completed: std::sync::mpsc::Sender<(Result<(), String>, Result<(), String>)>,
  },
}

#[cfg(all(test, napi_runtime_os_threads))]
impl Drop for WorkerTlsDropProbe {
  fn drop(&mut self) {
    match self
      .action
      .take()
      .expect("worker TLS drop probe action already consumed")
    {
      WorkerTlsDropAction::Record { completed } => {
        completed.fetch_add(1, Ordering::SeqCst);
      }
      // Both lifecycle re-entries FAIL FAST from a stopping-generation worker
      // (short state-mutex acquisitions, no cross-thread wait), and the send
      // is non-blocking -- loader-lock safe. The owning test additionally
      // isolates itself in a watchdogged subprocess.
      WorkerTlsDropAction::ReenterLifecycle {
        controller,
        completed,
      } => {
        let start = controller.start().map_err(|error| error.to_string());
        let shutdown = controller.shutdown().map_err(|error| error.to_string());
        let _ = completed.send((start, shutdown));
      }
    }
  }
}

/// Whether `std` runs `thread_local!` destructors when a spawned thread exits
/// on this target. `std` documents wasm as "for now we just leak everything",
/// and Rust 1.99.0 widened that arm to `wasm32-wasip1-threads`
/// (rust-lang/rust#163748), so a join barrier that "includes destructor
/// completion" has nothing to include there. Probed at runtime rather than
/// keyed on a toolchain version so the assertion comes back by itself once
/// the toolchain runs them again.
#[cfg(all(test, napi_runtime_os_threads))]
pub(super) fn platform_runs_thread_local_destructors() -> bool {
  struct Bump(Arc<AtomicUsize>);
  impl Drop for Bump {
    fn drop(&mut self) {
      self.0.fetch_add(1, Ordering::SeqCst);
    }
  }
  thread_local! {
    static PROBE: std::cell::Cell<Option<Bump>> = const { std::cell::Cell::new(None) };
  }
  let ran = Arc::new(AtomicUsize::new(0));
  let probe = Arc::clone(&ran);
  std::thread::spawn(move || PROBE.with(|slot| slot.set(Some(Bump(probe)))))
    .join()
    .expect("TLS destructor probe thread must not panic");
  ran.load(Ordering::SeqCst) == 1
}

#[cfg(all(test, napi_runtime_os_threads))]
pub(super) fn run_dependency_claim_test_hook() {
  if let Some(hook) = DEPENDENCY_CLAIM_TEST_HOOK.with(|slot| slot.borrow_mut().take()) {
    hook();
  }
}

#[cfg(all(test, napi_runtime_os_threads))]
pub(super) fn run_current_thread_dispatch_claim_test_hook() {
  if let Some(hook) = CURRENT_THREAD_DISPATCH_CLAIM_TEST_HOOK.with(|slot| slot.borrow_mut().take())
  {
    hook();
  }
}

#[cfg(all(test, napi_runtime_os_threads))]
pub(super) fn run_current_thread_dispatch_publication_blocked_test_hook() {
  if let Some(hook) =
    CURRENT_THREAD_DISPATCH_PUBLICATION_BLOCKED_TEST_HOOK.with(|slot| slot.borrow_mut().take())
  {
    hook();
  }
}

#[cfg(all(test, napi_runtime_os_threads))]
pub(super) fn run_current_thread_dispatch_recovery_test_hook() {
  if let Some(hook) =
    CURRENT_THREAD_DISPATCH_RECOVERY_TEST_HOOK.with(|slot| slot.borrow_mut().take())
  {
    hook();
  }
}

#[cfg(all(test, napi_runtime_os_threads))]
pub(super) fn run_current_thread_failed_publication_retired_test_hook() {
  if let Some(hook) =
    CURRENT_THREAD_FAILED_PUBLICATION_RETIRED_TEST_HOOK.with(|slot| slot.borrow_mut().take())
  {
    hook();
  }
}

#[cfg(all(test, napi_runtime_os_threads))]
pub(super) fn run_current_thread_dispatch_call_test_hook() {
  if let Some(hook) = CURRENT_THREAD_DISPATCH_CALL_TEST_HOOK.with(|slot| slot.borrow_mut().take()) {
    hook();
  }
}

#[cfg(all(test, napi_runtime_os_threads))]
pub(super) fn run_current_thread_dispatch_returned_test_hook() {
  if let Some(hook) =
    CURRENT_THREAD_DISPATCH_RETURNED_TEST_HOOK.with(|slot| slot.borrow_mut().take())
  {
    hook();
  }
}

#[cfg(all(test, napi_runtime_os_threads))]
pub(super) fn run_current_thread_blocking_claim_test_hook() {
  if let Some(hook) = CURRENT_THREAD_BLOCKING_CLAIM_TEST_HOOK.with(|slot| slot.borrow_mut().take())
  {
    hook();
  }
}

#[cfg(all(test, napi_runtime_os_threads))]
pub(super) fn run_current_thread_runnable_claim_test_hook() {
  if let Some(hook) = CURRENT_THREAD_RUNNABLE_CLAIM_TEST_HOOK.with(|slot| slot.borrow_mut().take())
  {
    hook();
  }
}

#[cfg(all(test, napi_runtime_os_threads))]
pub(super) fn run_multi_thread_work_claimed_test_hook() {
  if let Some(hook) = MULTI_THREAD_WORK_CLAIMED_TEST_HOOK.with(|slot| slot.borrow_mut().take()) {
    hook();
  }
}

#[cfg(all(test, napi_runtime_os_threads))]
pub(super) fn run_multi_thread_work_started_test_hook() {
  if let Some(hook) = MULTI_THREAD_WORK_STARTED_TEST_HOOK.with(|slot| slot.borrow_mut().take()) {
    hook();
  }
}

#[cfg(all(test, napi_runtime_os_threads))]
pub(super) fn run_dependency_predicate_test_hook() {
  if let Some(hook) = DEPENDENCY_PREDICATE_TEST_HOOK.with(|slot| slot.borrow_mut().take()) {
    hook();
  }
}

#[cfg(all(test, napi_runtime_os_threads))]
pub(super) fn run_before_owned_blocking_queue_claim_test_hook() {
  if let Some(hook) =
    BEFORE_OWNED_BLOCKING_QUEUE_CLAIM_TEST_HOOK.with(|slot| slot.borrow_mut().take())
  {
    hook();
  }
}

#[cfg(test)]
thread_local! {
  pub(super) static RUNTIME_METRICS_HIGH_WATER_TEST_HOOK:
    std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
      const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
pub(super) fn run_runtime_metrics_high_water_test_hook() {
  if let Some(hook) = RUNTIME_METRICS_HIGH_WATER_TEST_HOOK.with(|slot| slot.borrow_mut().take()) {
    hook();
  }
}

// Test-only injection seam for the deadline-expiry race: fired on the driver
// thread immediately after
// `park_with_deadline` reports `Expired`, while the parker is STILL
// REGISTERED in `parked_drivers` and before the expiry decision runs -- the
// exact window in which a racing `wake_one` can pop the parker, store its
// permit and report the wake as delivered. Lets a test interleave that race
// deterministically instead of wall-clock lottery.
#[cfg(all(test, napi_runtime_os_threads))]
thread_local! {
  pub(super) static DEADLINE_EXPIRY_TEST_HOOK: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
    const { std::cell::RefCell::new(None) };
}

#[cfg(all(test, napi_runtime_os_threads))]
pub(super) fn run_deadline_expiry_test_hook() {
  if let Some(hook) = DEADLINE_EXPIRY_TEST_HOOK.with(|slot| slot.borrow_mut().take()) {
    hook();
  }
}

// Second test-only injection seam for the enqueue/verdict race: fired AFTER
// the expiry decision's permit and queued-work re-checks both came up
// empty (parker already deregistered) and BEFORE the final fingerprint
// verdict -- the window in which an enqueue is invisible to every earlier
// re-check and only its ENQUEUE counter in the fingerprint can prevent a
// false BlockOnDeadlock.
#[cfg(all(test, napi_runtime_os_threads))]
thread_local! {
  pub(super) static DEADLINE_VERDICT_TEST_HOOK: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
    const { std::cell::RefCell::new(None) };
}

#[cfg(all(test, napi_runtime_os_threads))]
pub(super) fn run_deadline_verdict_test_hook() {
  if let Some(hook) = DEADLINE_VERDICT_TEST_HOOK.with(|slot| slot.borrow_mut().take()) {
    hook();
  }
}

// Final test-only injection seam: fired after every permit/queue/fingerprint/
// timer check from the legacy verdict and immediately before the synchronized
// admission gate closes. A separate OS thread can complete a publication here
// to prove the final verdict recheck has a real cross-thread ordering edge.
#[cfg(all(test, napi_runtime_os_threads))]
thread_local! {
  pub(super) static DEADLINE_FINAL_VERDICT_TEST_HOOK:
    std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
      const { std::cell::RefCell::new(None) };
}

#[cfg(all(test, napi_runtime_os_threads))]
pub(super) fn run_deadline_final_verdict_test_hook() {
  if let Some(hook) = DEADLINE_FINAL_VERDICT_TEST_HOOK.with(|slot| slot.borrow_mut().take()) {
    hook();
  }
}

// Fired after the synchronized verdict gate has closed and before the verdict
// takes the stop-publication mutex for its final rechecks. A test can pause
// here while shutdown publishes generation stop and its abort wake reaches the
// closed admission gate.
#[cfg(all(test, napi_runtime_os_threads))]
thread_local! {
  pub(super) static DEADLINE_GATED_VERDICT_TEST_HOOK:
    std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
      const { std::cell::RefCell::new(None) };
}

#[cfg(all(test, napi_runtime_os_threads))]
pub(super) fn run_deadline_gated_verdict_test_hook() {
  if let Some(hook) = DEADLINE_GATED_VERDICT_TEST_HOOK.with(|slot| slot.borrow_mut().take()) {
    hook();
  }
}

// Fired after the final verdict has acquired the stop-publication mutex. A
// shutdown test can retain that guard while another thread reaches the
// lifecycle -> stop-publication lock edge.
#[cfg(all(test, napi_runtime_os_threads))]
thread_local! {
  pub(super) static DEADLINE_SYNCHRONIZED_STOP_TEST_HOOK:
    std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
      const { std::cell::RefCell::new(None) };
}

#[cfg(all(test, napi_runtime_os_threads))]
pub(super) fn run_deadline_synchronized_stop_test_hook() {
  if let Some(hook) = DEADLINE_SYNCHRONIZED_STOP_TEST_HOOK.with(|slot| slot.borrow_mut().take()) {
    hook();
  }
}

// Fired after the final verdict owns exact-owner publication and before it
// checks handoff/lane predicates. Tests can remove unrelated saving predicates
// while retaining the synchronized owner state under examination.
#[cfg(all(test, napi_runtime_os_threads))]
type DeadlineExactOwnerVerdictTestHook = Box<dyn FnOnce(&DriverParker)>;

#[cfg(all(test, napi_runtime_os_threads))]
thread_local! {
  pub(super) static DEADLINE_EXACT_OWNER_VERDICT_TEST_HOOK:
    std::cell::RefCell<Option<DeadlineExactOwnerVerdictTestHook>> =
      const { std::cell::RefCell::new(None) };
}

#[cfg(all(test, napi_runtime_os_threads))]
pub(super) fn run_deadline_exact_owner_verdict_test_hook(parker: &DriverParker) {
  if let Some(hook) = DEADLINE_EXACT_OWNER_VERDICT_TEST_HOOK.with(|slot| slot.borrow_mut().take()) {
    hook(parker);
  }
}

// Fired immediately before a test thread takes the stop-publication mutex.
// Installed only on the shutdown thread, this proves the controller still
// holds the lifecycle in Running while waiting for a verdict-owned guard.
#[cfg(all(test, napi_runtime_os_threads))]
thread_local! {
  pub(super) static BEFORE_GENERATION_STOP_PUBLICATION_LOCK_TEST_HOOK:
    std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
      const { std::cell::RefCell::new(None) };
}

#[cfg(all(test, napi_runtime_os_threads))]
pub(super) fn run_before_generation_stop_publication_lock_test_hook() {
  if let Some(hook) =
    BEFORE_GENERATION_STOP_PUBLICATION_LOCK_TEST_HOOK.with(|slot| slot.borrow_mut().take())
  {
    hook();
  }
}

// Fired on an admission thread after it observes a closed verdict gate. The
// hook is thread-local so a shutdown test can prove that an abort wake reached
// this exact wait without affecting unrelated scheduler threads.
#[cfg(all(test, napi_runtime_os_threads))]
thread_local! {
  pub(super) static DEADLOCK_CLOSED_GATE_ADMISSION_TEST_HOOK:
    std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
      const { std::cell::RefCell::new(None) };
}

#[cfg(all(test, napi_runtime_os_threads))]
pub(super) fn run_deadlock_closed_gate_admission_test_hook() {
  if let Some(hook) = DEADLOCK_CLOSED_GATE_ADMISSION_TEST_HOOK.with(|slot| slot.borrow_mut().take())
  {
    hook();
  }
}

// Timer registration enters the shared verdict admission before this seam.
// Tests can pause there to prove the timer remains an announced publication
// until its heap entry becomes visible.
#[cfg(all(test, napi_runtime_os_threads))]
thread_local! {
  pub(super) static TIMER_REGISTRATION_ADMISSION_TEST_HOOK:
    std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
      const { std::cell::RefCell::new(None) };
}

#[cfg(all(test, napi_runtime_os_threads))]
pub(super) fn run_timer_registration_admission_test_hook() {
  if let Some(hook) = TIMER_REGISTRATION_ADMISSION_TEST_HOOK.with(|slot| slot.borrow_mut().take()) {
    hook();
  }
}

#[cfg(all(test, napi_runtime_os_threads))]
thread_local! {
  pub(super) static OWNER_HANDOFF_SELECTED_TEST_HOOK:
    std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
      const { std::cell::RefCell::new(None) };
}

#[cfg(all(test, napi_runtime_os_threads))]
pub(super) fn run_owner_handoff_selected_test_hook() {
  if let Some(hook) = OWNER_HANDOFF_SELECTED_TEST_HOOK.with(|slot| slot.borrow_mut().take()) {
    hook();
  }
}

#[cfg(test)]
thread_local! {
  pub(super) static BEFORE_RUNTIME_SUBMISSION_LOCK_TEST_HOOK:
    std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };
  pub(super) static AFTER_ASYNC_WORK_REGISTRATION_TEST_HOOK:
    std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };
  pub(super) static AFTER_BLOCKING_WORK_REGISTRATION_TEST_HOOK:
    std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };
  pub(super) static AFTER_CURRENT_THREAD_HOST_ADMISSION_TEST_HOOK:
    std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };
  pub(super) static BEFORE_INITIAL_START_WAIT_TEST_HOOK:
    std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };
  pub(super) static AFTER_GENERATION_STOP_PUBLICATION_TEST_HOOK:
    std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };
  pub(super) static AFTER_SHUTDOWN_DRAIN_TAKEN_TEST_HOOK:
    std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };
  pub(super) static BETWEEN_SHUTDOWN_PHASES_TEST_HOOK:
    std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };
  pub(super) static FAIL_NEXT_RUNTIME_BACKEND_CREATION:
    std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
pub(super) fn run_before_runtime_submission_lock_test_hook() {
  if let Some(hook) = BEFORE_RUNTIME_SUBMISSION_LOCK_TEST_HOOK.with(|slot| slot.borrow_mut().take())
  {
    hook();
  }
}

#[cfg(test)]
pub(super) fn run_after_async_work_registration_test_hook() {
  if let Some(hook) = AFTER_ASYNC_WORK_REGISTRATION_TEST_HOOK.with(|slot| slot.borrow_mut().take())
  {
    hook();
  }
}

#[cfg(test)]
pub(super) fn run_after_blocking_work_registration_test_hook() {
  if let Some(hook) =
    AFTER_BLOCKING_WORK_REGISTRATION_TEST_HOOK.with(|slot| slot.borrow_mut().take())
  {
    hook();
  }
}

#[cfg(test)]
pub(super) fn run_after_current_thread_host_admission_test_hook() {
  if let Some(hook) =
    AFTER_CURRENT_THREAD_HOST_ADMISSION_TEST_HOOK.with(|slot| slot.borrow_mut().take())
  {
    hook();
  }
}

#[cfg(test)]
pub(super) fn run_before_initial_start_wait_test_hook() {
  if let Some(hook) = BEFORE_INITIAL_START_WAIT_TEST_HOOK.with(|slot| slot.borrow_mut().take()) {
    hook();
  }
}

#[cfg(test)]
pub(super) fn run_after_generation_stop_publication_test_hook() {
  if let Some(hook) =
    AFTER_GENERATION_STOP_PUBLICATION_TEST_HOOK.with(|slot| slot.borrow_mut().take())
  {
    hook();
  }
}

/// Runs on the thread that TOOK the outstanding phase 1, after the handoff is
/// out of the state and before it waits: anything a test starts from here
/// provably arrives at the handshake second.
#[cfg(test)]
pub(super) fn run_after_shutdown_drain_taken_test_hook() {
  if let Some(hook) = AFTER_SHUTDOWN_DRAIN_TAKEN_TEST_HOOK.with(|slot| slot.borrow_mut().take()) {
    hook();
  }
}

/// Runs inside the single-call `shutdown`, in the window between its two
/// halves where it holds no lock: this is exactly where a racing `start` can
/// land and drop the handoff phase 1 parked.
#[cfg(test)]
pub(super) fn run_between_shutdown_phases_test_hook() {
  if let Some(hook) = BETWEEN_SHUTDOWN_PHASES_TEST_HOOK.with(|slot| slot.borrow_mut().take()) {
    hook();
  }
}
