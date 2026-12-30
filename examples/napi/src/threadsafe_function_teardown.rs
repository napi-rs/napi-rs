//! The last handle of a `ThreadsafeFunction` is dropped on a native thread while the env that
//! owns it is torn down (a worker exits). The finalizer has to wait for a release that already
//! started: Node may free the threadsafe function as soon as the finalizer returns.
//!
//! `threadsafe_function_teardown_start` makes `count` threadsafe functions and gives them to one
//! native thread. The teardown finalizes them one after another, in creation order, and the
//! thread drops handle `i` right after finalizer `i - 1` ran, so that each drop meets its own
//! finalizer.
//!
//! The test loads the addon itself, so these exports are not in the typings.

use std::hint::spin_loop;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Mutex;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use napi::bindgen_prelude::*;

/// Gives up on a finalizer that never runs, so that a failure is a wrong count and not a hang.
const DEADLINE: Duration = Duration::from_secs(30);

static FINALIZED: AtomicU32 = AtomicU32::new(0);
static DROPPER: Mutex<Option<JoinHandle<u32>>> = Mutex::new(None);

/// Owned by the callback of a threadsafe function, which the finalizer drops.
struct CountOnFinalize;

impl Drop for CountOnFinalize {
  fn drop(&mut self) {
    FINALIZED.fetch_add(1, Ordering::Release);
  }
}

/// Call it on the worker, once per worker, then let the worker exit.
#[napi(skip_typescript)]
pub fn threadsafe_function_teardown_start(callback: Function<(), ()>, count: u32) -> Result<()> {
  let mut handles = Vec::with_capacity(count as usize);
  for _ in 0..count {
    let on_finalize = CountOnFinalize;
    handles.push(
      callback
        .build_threadsafe_function::<()>()
        // Doesn't keep the worker alive.
        .weak::<true>()
        .build_callback(move |_| {
          let _ = &on_finalize;
          Ok(())
        })?,
    );
  }
  FINALIZED.store(0, Ordering::Release);

  let dropper = thread::spawn(move || {
    let deadline = Instant::now() + DEADLINE;
    let mut dropped = 0;
    for (index, handle) in (0u32..).zip(handles) {
      while FINALIZED.load(Ordering::Acquire) < index && Instant::now() < deadline {
        spin_loop();
      }
      // The time until the next finalizer runs depends on the machine: sweep over it.
      for _ in 0..index % 64 {
        spin_loop();
      }
      drop(handle);
      dropped += 1;
    }
    dropped
  });
  *DROPPER.lock().unwrap() = Some(dropper);
  Ok(())
}

/// Call it on the main thread after the worker exited. Returns how many handles the native thread
/// dropped, and how many threadsafe functions the teardown finalized.
#[napi(skip_typescript)]
pub fn threadsafe_function_teardown_finish() -> Result<Vec<u32>> {
  let dropper = DROPPER
    .lock()
    .unwrap()
    .take()
    .ok_or_else(|| Error::from_reason("threadsafe_function_teardown_start was not called"))?;
  let dropped = dropper
    .join()
    .map_err(|_| Error::from_reason("The native thread panicked"))?;
  Ok(vec![dropped, FINALIZED.load(Ordering::Acquire)])
}
