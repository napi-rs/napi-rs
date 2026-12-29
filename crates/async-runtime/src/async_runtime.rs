//! Shared async/CPU/blocking scheduler.
//! See the implementation notes in this crate's README.

// The submodules get these imports through `use super::*`.
use std::{
  any::Any,
  collections::VecDeque,
  fmt,
  future::Future,
  mem::ManuallyDrop,
  panic::{AssertUnwindSafe, catch_unwind, resume_unwind},
  pin::Pin,
  sync::{
    Arc, LazyLock, Weak,
    atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering},
  },
  task::{Context, Poll, Waker},
  time::{Duration, Instant},
};

use arc_swap::ArcSwapOption;
use rustc_hash::{FxHashMap, FxHashSet};

use crate::MAX_ASYNC_RUNTIME_WORKER_THREADS;
use crate::sync::{BoundedWaits, Condvar, Mutex, MutexExt, MutexGuard, UnboundedCondvar};
// Both users are MultiThread pool tests.
#[cfg(all(test, napi_runtime_os_threads))]
use async_task::Task;
use async_task::{FallibleTask, Runnable};
use futures::{
  FutureExt,
  future::{AbortHandle, AbortRegistration, Abortable},
};

#[cfg(napi_runtime_os_threads)]
use crossbeam_deque::{Injector, Steal};
#[cfg(napi_runtime_os_threads)]
use futures::channel::oneshot;
#[cfg(all(test, napi_runtime_os_threads))]
use rayon::max_num_threads;
#[cfg(napi_runtime_os_threads)]
use rayon::{ThreadPool, ThreadPoolBuilder};

mod api;
mod backend;
mod blocking;
mod containment;
mod controller;
mod current_thread;
#[cfg(napi_runtime_os_threads)]
mod dependency;
mod error;
mod generation;
mod join_handle;
mod metrics;
#[cfg(napi_runtime_os_threads)]
mod multi_thread;
mod options;
mod parker;
mod platform;
mod task_driver;
#[cfg(test)]
mod test_hooks;
mod timer;

pub use api::*;
use backend::*;
use blocking::*;
use containment::*;
use controller::*;
pub use current_thread::*;
#[cfg(napi_runtime_os_threads)]
use dependency::*;
pub use error::*;
use generation::*;
pub use join_handle::*;
pub use metrics::*;
#[cfg(napi_runtime_os_threads)]
use multi_thread::*;
pub use options::*;
use parker::*;
use platform::*;
pub use task_driver::*;
#[cfg(test)]
use test_hooks::*;
pub use timer::*;

/// Stable scheduler identities are equality capabilities. Exhaustion must fail
/// before reuse can authorize a stale handle or collide in an indexed queue.
fn next_unique_id(counter: &AtomicU64, exhausted: &'static str) -> u64 {
  counter
    .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |id| id.checked_add(1))
    .expect(exhausted)
}

fn run_runnable(metrics: &RuntimeMetrics, runnable: Runnable) {
  on_thread_handoff();
  let _active = metrics.runnable_started();
  let _ = catch_unwind_contained(|| runnable.run());
}

static NEXT_RUNTIME_EXECUTOR_ID: AtomicU64 = AtomicU64::new(1);

#[cfg(test)]
// The wasm lanes gate out whole classes of tests (see the gate rules at the top
// of `tests/mod.rs`), which strands their helper fns, statics and driver
// registries. That is the point of the gates, not a defect, and 100+ dead-code
// warnings would bury a real one in the `cargo check --tests` guard CI runs on
// both WASI triples.
#[cfg_attr(target_family = "wasm", allow(dead_code, unused_imports))]
mod tests;
