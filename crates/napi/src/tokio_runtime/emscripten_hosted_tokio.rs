//! Hosted Tokio `LocalEventLoop` integration for single-threaded
//! `wasm32-unknown-emscripten` builds compiled with
//! `--cfg=tokio_unstable --cfg=napi_unstable_emscripten_tokio`.
//!
//! Experimental: needs `Builder::build_local_event_loop` from
//! tokio-rs/tokio#8479, which is merged but not released yet.
//!
//! The adapter attaches Tokio's host-driven `LocalEventLoop` directly to
//! Emscripten's JavaScript host loop (`emscripten_epoll_listener_add`,
//! `emscripten_set_timeout`, and `emscripten_set_immediate`), so Tokio
//! tasks, timers, and `tokio::net` I/O make progress on Node.js, browsers,
//! and serverless runtimes without worker threads or JSPI. Ticks only run from
//! host callbacks, never on the caller's stack, so a spawned task never runs
//! before `spawn` returns. Shutting down or dropping a loop from inside a tick
//! finishes once the tick returns.

use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::future::Future;
use std::io;
use std::os::fd::RawFd;
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicPtr, Ordering::Relaxed};
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::runtime::event_loop::LocalEventLoop;
use tokio::runtime::{Builder, Handle, Id};
use tokio::task::JoinHandle;

type Callback = extern "C" fn(*mut c_void);
type EpollCallback = extern "C" fn(i32, *mut c_void);

extern "C" {
  fn emscripten_set_timeout(cb: Callback, msecs: f64, user_data: *mut c_void) -> i32;
  fn emscripten_clear_timeout(id: i32);
  fn emscripten_set_immediate(cb: Callback, user_data: *mut c_void) -> i32;
  fn emscripten_clear_immediate(id: i32);
  fn emscripten_epoll_listener_add(epfd: i32, cb: EpollCallback, user_data: *mut c_void) -> i32;
  fn emscripten_epoll_listener_remove(epfd: i32, cb: EpollCallback, user_data: *mut c_void) -> i32;
}

/// Tasks polled per tick: matches Tokio's default `event_interval`.
const BATCH: usize = 61;

/// JS `setTimeout` clamps delays above 32-bit signed milliseconds; cap here
/// and let the early wakeup re-arm the remainder.
const MAX_TIMEOUT_MS: f64 = i32::MAX as f64;

/// Avoid churning host timers when the wheel deadline has not meaningfully moved.
const DEADLINE_SLACK: Duration = Duration::from_micros(500);

thread_local! {
  /// This thread's lazily-created ambient hosted event loop.
  static AMBIENT: RefCell<Option<EmscriptenEventLoop>> = const { RefCell::new(None) };
  /// Live loops indexed by Tokio runtime [`Id`] so [`EmscriptenEventLoop::current`]
  /// resolves back to the calling task's own loop. Dead entries are pruned on insert.
  static LOOPS: RefCell<Vec<(Id, Weak<Host>)>> = const { RefCell::new(Vec::new()) };
  /// Active ticks on this thread.
  static DRIVING: Cell<usize> = const { Cell::new(0) };
  /// Loops whose host callback fired during another tick; they tick once it
  /// ends. Emscripten delivers host callbacks from a microtask or an
  /// immediate, so this needs a tick that yields to the JavaScript event loop.
  static DEFERRED: RefCell<Vec<Weak<Host>>> = const { RefCell::new(Vec::new()) };
}

struct Driving;

impl Driving {
  fn enter() -> Self {
    DRIVING.set(DRIVING.get() + 1);
    Self
  }

  fn any() -> bool {
    DRIVING.get() > 0
  }
}

impl Drop for Driving {
  fn drop(&mut self) {
    DRIVING.set(DRIVING.get() - 1);
    resume_deferred();
  }
}

fn resume_deferred() {
  if Driving::any() || DEFERRED.with(|deferred| deferred.borrow().is_empty()) {
    return;
  }
  for host in DEFERRED.take() {
    if let Some(host) = host.upgrade() {
      let _ = host.listen(true);
      host.schedule();
    }
  }
}

/// The `Host` that Tokio's `on_work_available` schedules a tick on, or null
/// once it shuts down. Set only when there is no I/O driver: with one, Tokio
/// makes the epoll descriptor readable instead.
#[derive(Default)]
struct Wake(AtomicPtr<Host>);

impl Wake {
  fn work_available(&self) {
    let host = self.0.load(Relaxed);
    if !host.is_null() {
      // SAFETY: set in `Host::attach` to the `Host` inside its `Rc` and cleared
      // in `Host::shutdown`, which its `Drop` runs. Single-threaded Emscripten
      // ensures this runs on the loop's thread.
      unsafe { &*host }.schedule();
    }
  }
}

struct Host {
  this: Weak<Host>,
  id: Id,
  handle: Handle,
  rt: RefCell<Option<LocalEventLoop>>,
  epfd: Option<RawFd>,
  listening: Cell<bool>,
  closed: Cell<bool>,
  deadline: Cell<Option<(i32, Instant)>>,
  immediate: Cell<Option<i32>>,
  wake: Arc<Wake>,
}

impl Host {
  fn attach(builder: &mut Builder) -> io::Result<Rc<Self>> {
    let wake = Arc::new(Wake::default());
    let rt = builder
      .on_work_available({
        let wake = wake.clone();
        move || wake.work_available()
      })
      .build_local_event_loop(Default::default())?;
    let handle = rt.handle().clone();
    let id = handle.id();
    let epfd = rt.event_fd();
    let host = Rc::new_cyclic(|this| Self {
      this: this.clone(),
      id,
      handle,
      rt: RefCell::new(Some(rt)),
      epfd,
      listening: Cell::new(false),
      closed: Cell::new(false),
      deadline: Cell::new(None),
      immediate: Cell::new(None),
      wake,
    });
    if epfd.is_none() {
      host.wake.0.store(Rc::as_ptr(&host).cast_mut(), Relaxed);
    }
    host.listen(true)?;
    Ok(host)
  }

  fn turn(&self) {
    let _driving = Driving::enter();
    if self.closed.get() {
      return;
    }
    if let Ok(mut slot) = self.rt.try_borrow_mut() {
      if let Some(rt) = slot.as_mut() {
        rt.tick(BATCH);
        if self.closed.get() {
          let rt = slot.take();
          drop(slot);
          if let Some(rt) = rt {
            rt.shutdown_background();
          }
        } else {
          self.after_turn(rt);
        }
      }
    }
  }

  fn shutdown(&self) {
    self.closed.set(true);
    self.disarm();
    if let Some(id) = self.immediate.take() {
      // SAFETY: pending immediate id created by `schedule()`.
      unsafe { emscripten_clear_immediate(id) };
    }
    let _ = self.listen(false);
    self.wake.0.store(std::ptr::null_mut(), Relaxed);
    // If `turn()` currently holds `self.rt`, it observes `self.closed` as
    // soon as `rt.tick(BATCH)` returns and runs `shutdown_background()` then.
    if let Ok(mut slot) = self.rt.try_borrow_mut() {
      if let Some(rt) = slot.take() {
        drop(slot);
        rt.shutdown_background();
      }
    }
  }

  fn after_turn(&self, rt: &LocalEventLoop) {
    match rt.next_sleep() {
      Some(Duration::ZERO) => self.schedule(),
      Some(sleep) => self.arm(sleep),
      None => self.disarm(),
    }
  }

  fn arm(&self, sleep: Duration) {
    let Some(at) = Instant::now().checked_add(sleep) else {
      return self.disarm();
    };
    if let Some((_, armed)) = self.deadline.get() {
      let moved = if at > armed { at - armed } else { armed - at };
      if moved < DEADLINE_SLACK {
        return;
      }
    }
    self.disarm();
    let ms = (sleep.as_secs_f64() * 1000.0).ceil().min(MAX_TIMEOUT_MS);
    // SAFETY: `user_data` points to `self`; cleared in `Drop`.
    let id = unsafe { emscripten_set_timeout(deadline_cb, ms, self.user_data()) };
    self.deadline.set(Some((id, at)));
  }

  fn disarm(&self) {
    if let Some((id, _)) = self.deadline.take() {
      // SAFETY: pending timeout id created by `arm()`.
      unsafe { emscripten_clear_timeout(id) };
    }
  }

  fn listen(&self, on: bool) -> io::Result<()> {
    if on && self.closed.get() {
      return Ok(());
    }
    let Some(epfd) = self.epfd else {
      return Ok(());
    };
    if self.listening.get() == on {
      return Ok(());
    }
    // SAFETY: `epfd` belongs to the live `LocalEventLoop`; removed in `shutdown()`
    // before `LocalEventLoop` is shut down.
    let rc = unsafe {
      if on {
        emscripten_epoll_listener_add(epfd, ready_cb, self.user_data())
      } else {
        emscripten_epoll_listener_remove(epfd, ready_cb, self.user_data())
      }
    };
    if rc != 0 {
      return Err(io::Error::from_raw_os_error(rc));
    }
    self.listening.set(on);
    Ok(())
  }

  fn schedule(&self) {
    if self.closed.get() || self.immediate.get().is_some() {
      return;
    }
    // SAFETY: `user_data` points to `self`; cleared in `shutdown()`.
    self.immediate.set(Some(unsafe {
      emscripten_set_immediate(immediate_cb, self.user_data())
    }));
  }

  fn user_data(&self) -> *mut c_void {
    self as *const Self as *mut c_void
  }

  /// Recover a strong `Rc<Host>` for the duration of a host callback.
  ///
  /// # Safety
  ///
  /// `user_data` must have been registered by a live `Host` whose `Drop`
  /// removes every callback before deallocation.
  unsafe fn from_callback(user_data: *mut c_void) -> Rc<Self> {
    let host = unsafe { &*(user_data as *const Self) };
    host
      .this
      .upgrade()
      .expect("registered Emscripten host callback outlived its LocalEventLoop")
  }

  fn host_tick(self: Rc<Self>) {
    if Driving::any() {
      let _ = self.listen(false);
      DEFERRED.with(|deferred| deferred.borrow_mut().push(self.this.clone()));
      return;
    }
    self.turn();
  }
}

impl Drop for Host {
  fn drop(&mut self) {
    self.shutdown();
  }
}

extern "C" fn ready_cb(_epfd: i32, user_data: *mut c_void) {
  // SAFETY: registered by `Host::listen(true)`, removed in `Host::drop`.
  let host = unsafe { Host::from_callback(user_data) };
  host.host_tick();
}

extern "C" fn deadline_cb(user_data: *mut c_void) {
  // SAFETY: registered by `Host::arm()`, cleared in `Host::drop`.
  let host = unsafe { Host::from_callback(user_data) };
  host.deadline.set(None);
  host.host_tick();
}

extern "C" fn immediate_cb(user_data: *mut c_void) {
  // SAFETY: registered by `Host::schedule()`, cleared in `Host::drop`.
  let host = unsafe { Host::from_callback(user_data) };
  host.immediate.set(None);
  host.host_tick();
}

/// A single-threaded Tokio [`LocalEventLoop`] hosted on Emscripten's
/// JavaScript event loop, shared by its clones.
///
/// Experimental: needs tokio-rs/tokio#8479, which is merged but not released yet.
///
/// Every `#[napi] async fn` root and every task started with
/// [`EmscriptenEventLoop::spawn_local`], `napi::spawn`, or
/// `napi::spawn_blocking` holds a clone of its loop, so an isolated loop
/// created with [`EmscriptenEventLoop::new`] stays alive until its work
/// settles and then detaches cleanly. Multiplexed hosts (such as concurrent
/// requests or per-instance contexts sharing one isolate) can isolate each
/// context by calling exports inside [`EmscriptenEventLoop::enter`].
///
/// Unlike native builds, a pending Tokio timer uses a normal host
/// `setTimeout`, so a background task that keeps sleeping (for example an
/// interval loop started with `napi::spawn`) keeps Node.js alive until it
/// ends or the runtime shuts down.
#[doc(hidden)]
#[derive(Clone)]
pub struct EmscriptenEventLoop(Rc<Host>);

impl EmscriptenEventLoop {
  /// Create a fresh isolated event loop with all enabled Tokio drivers.
  #[allow(clippy::new_without_default)]
  pub fn new() -> Self {
    let mut builder = Builder::new_current_thread();
    builder.enable_all();
    Self::from_builder(&mut builder).expect("Create hosted Emscripten tokio LocalEventLoop failed")
  }

  /// Create an event loop from a custom `Builder::new_current_thread()`.
  /// This installs `on_work_available` on the builder so Tokio wakes the host,
  /// so do not call `build()` or `build_local()` on it afterwards: Tokio panics there.
  pub fn from_builder(builder: &mut Builder) -> io::Result<Self> {
    let host = Host::attach(builder)?;
    LOOPS.with(|loops| {
      let mut loops = loops.borrow_mut();
      loops.retain(|(_, weak)| weak.strong_count() > 0);
      loops.push((host.id, Rc::downgrade(&host)));
    });
    Ok(Self(host))
  }

  /// Return this thread's ambient event loop, initializing it lazily.
  pub fn ambient() -> Self {
    AMBIENT.with(|slot| {
      if let Some(loop_ref) = slot.borrow().as_ref().filter(|l| !l.0.closed.get()) {
        return loop_ref.clone();
      }
      let created = Self::new();
      *slot.borrow_mut() = Some(created.clone());
      created
    })
  }

  /// Return the active event loop: the loop whose Tokio context is entered
  /// (inside [`Self::enter`], or the calling task's own loop inside a hosted
  /// task), else [`Self::ambient`].
  pub fn current() -> Self {
    if let Ok(handle) = Handle::try_current() {
      let id = handle.id();
      let task_loop = LOOPS.with(|loops| {
        loops
          .borrow()
          .iter()
          .find(|(loop_id, _)| *loop_id == id)
          .and_then(|(_, weak)| weak.upgrade())
          .filter(|host| !host.closed.get())
      });
      if let Some(host) = task_loop {
        return Self(host);
      }
    }
    Self::ambient()
  }

  /// Run `f` with `self` as the current event loop and Tokio context, so
  /// `#[napi] async fn`, `napi::spawn`, Tokio calls in `f`, and
  /// [`Self::current`] target `self`. Restores the previous loop when `f`
  /// returns or unwinds.
  pub fn enter<R>(&self, f: impl FnOnce() -> R) -> R {
    let _context = self.0.handle.enter();
    f()
  }

  /// Spawn a `!Send` future on this event loop, holding a clone of the loop
  /// alive until the future finishes (suitable for background / `waitUntil`
  /// work on an isolated loop). The future first runs on a later host tick.
  pub fn spawn_local<F>(&self, future: F) -> JoinHandle<F::Output>
  where
    F: Future + 'static,
    F::Output: 'static,
  {
    assert!(
      !self.0.closed.get(),
      "Cannot spawn on a shut-down EmscriptenEventLoop"
    );
    let hold = self.clone();
    let _context = self.0.handle.enter();
    tokio::task::spawn_local(async move {
      let out = future.await;
      drop(hold);
      out
    })
  }

  /// Return a Tokio [`Handle`] to this event loop.
  pub fn handle(&self) -> Handle {
    self.0.handle.clone()
  }
}

/// Tokio's `Handle::block_on` parks the thread and never drives this loop's
/// timers or I/O, so a pending future would hang (or trap without JSPI).
/// Only a future that is ready on its first poll is supported.
pub(super) fn block_on<F: Future>(fut: F) -> F::Output {
  let handle = EmscriptenEventLoop::current().handle();
  let _enter = handle.enter();
  let mut fut = std::pin::pin!(fut);
  let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
  match fut.as_mut().poll(&mut cx) {
    std::task::Poll::Ready(out) => out,
    std::task::Poll::Pending => panic!(
      "napi::block_on is not supported with the hosted Tokio event loop on wasm32-unknown-emscripten: the future is not ready. Use a #[napi] async fn or napi::spawn instead."
    ),
  }
}

pub(super) fn shutdown() {
  drop(AMBIENT.with(|slot| slot.borrow_mut().take()));
  let live_loops: Vec<Rc<Host>> = LOOPS.with(|loops| {
    loops
      .borrow_mut()
      .drain(..)
      .filter_map(|(_, weak)| weak.upgrade())
      .collect()
  });
  for host in live_loops {
    host.shutdown();
  }
}
