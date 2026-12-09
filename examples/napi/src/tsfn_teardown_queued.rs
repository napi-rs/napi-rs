use std::sync::atomic::{AtomicU32, Ordering};

use napi::{bindgen_prelude::*, threadsafe_function::ThreadsafeFunctionCallMode};

// Calls still queued on a threadsafe function when it is torn down are handed
// back by Node-API: `call_js_cb` gets each one's data with a null env, for it
// to be freed. That data used to be leaked, together with the payload it
// carried. Aborting a threadsafe function with calls queued tears it down so.

static DROPPED: AtomicU32 = AtomicU32::new(0);
static DELIVERED: AtomicU32 = AtomicU32::new(0);

struct QueuedPayload;

impl Drop for QueuedPayload {
  fn drop(&mut self) {
    DROPPED.fetch_add(1, Ordering::SeqCst);
  }
}

fn delivered<T>(_: T) -> Result<()> {
  DELIVERED.fetch_add(1, Ordering::SeqCst);
  Ok(())
}

/// How many payloads queued by `tsfnQueueCallsThenAbort` were dropped, and how
/// many were delivered to the callback after all (none should be), in this
/// process.
#[napi]
pub fn tsfn_queued_payloads() -> Vec<u32> {
  vec![
    DROPPED.load(Ordering::SeqCst),
    DELIVERED.load(Ordering::SeqCst),
  ]
}

/// Queues `count` calls on a new threadsafe function, then aborts it. The
/// JavaScript thread is busy until this returns, so the calls are still
/// queued when Node-API tears the threadsafe function down, on a later turn
/// of the event loop.
#[napi]
pub fn tsfn_queue_calls_then_abort(
  callback: Function<(), ()>,
  count: u32,
  callee_handled: bool,
) -> Result<()> {
  if callee_handled {
    let tsfn = callback
      .build_threadsafe_function::<QueuedPayload>()
      .callee_handled::<true>()
      .build_callback(delivered)?;
    for _ in 0..count {
      queued(tsfn.call(Ok(QueuedPayload), ThreadsafeFunctionCallMode::NonBlocking))?;
    }
    #[allow(deprecated)]
    tsfn.abort()
  } else {
    let tsfn = callback
      .build_threadsafe_function::<QueuedPayload>()
      .build_callback(delivered)?;
    for _ in 0..count {
      queued(tsfn.call(QueuedPayload, ThreadsafeFunctionCallMode::NonBlocking))?;
    }
    #[allow(deprecated)]
    tsfn.abort()
  }
}

fn queued(status: Status) -> Result<()> {
  if status == Status::Ok {
    Ok(())
  } else {
    Err(Error::new(status, "The call was not queued"))
  }
}
