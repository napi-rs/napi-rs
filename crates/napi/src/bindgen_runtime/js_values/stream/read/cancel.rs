use std::{
  cell::Cell,
  ffi::{c_void, CStr},
  future::Future,
  mem, ptr,
  rc::Rc,
  sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
  },
  thread::{self, ThreadId},
};

use futures::{channel::oneshot, task::AtomicWaker};

use super::error::{into_owned_error, rejection_message, take_exception_message};
#[cfg(doc)]
use super::Reader;
#[cfg(all(feature = "napi4", not(feature = "noop")))]
use crate::bindgen_prelude::{custom_gc_handle_for_env, CustomGcHandle};
use crate::{
  bindgen_prelude::{
    Either, FromNapiValue, Function, FunctionRef, ToNapiValue, Undefined, Unknown, NAPI_AUTO_LENGTH,
  },
  check_status, sys,
  threadsafe_function::{ThreadsafeFunction, ThreadsafeFunctionCallMode},
  Env, Error, JsValue, Result, Status,
};

/// `reader.cancel` bound to its reader, callable from any thread.
///
/// `CalleeHandled` is `false` so the first argument is the cancel reason itself (with
/// `true`, napi-rs would pass `null` first and that `null` would become the reason).
type ReaderCancelFn = ThreadsafeFunction<
  Option<String>,
  Unknown<'static>,
  Either<String, Undefined>,
  Status,
  false,
  true,
>;

/// `reader.cancel` bound to its reader, held two ways.
pub(super) struct BoundCancel {
  /// For [`ReaderCancelHandle::cancel`]: callable from any thread, runs later.
  threadsafe: ReaderCancelFn,
  /// For [`ReaderCancelHandle::cancel_on_js_thread`]: called right away. The threadsafe
  /// function above already holds the same function, so this reference keeps nothing
  /// alive for longer, and `FunctionRef` can be dropped on any thread.
  js: FunctionRef<Either<String, Undefined>, Unknown<'static>>,
  /// The senders of calls through `threadsafe` that have not run yet.
  queued: Arc<QueuedCancels>,
}

/// The senders of [`ReaderCancelHandle::cancel`] calls that are queued and have not run yet.
///
/// When the environment is torn down after a call was queued but before it ran, Node.js
/// hands the call to the threadsafe function with a null env, and napi-rs then drops
/// nothing: the call's closure leaks, and a sender inside it would never be dropped, so the
/// future would stay pending. So the closure holds only a key, and the sender waits here
/// until the call runs and takes it. The threadsafe function's callback owns a
/// [`CloseOnDrop`], and that callback is dropped when the threadsafe function is finalized
/// (released, or its environment torn down), after its last call that can still run. Then
/// the senders still here are dropped, and their futures resolve to `Err`.
#[derive(Default)]
struct QueuedCancels {
  state: std::sync::Mutex<QueuedCancelsState>,
}

#[derive(Default)]
struct QueuedCancelsState {
  /// The threadsafe function was finalized: no call can be queued or run any more.
  closed: bool,
  next_key: u64,
  senders: Vec<(u64, oneshot::Sender<Result<()>>)>,
}

impl QueuedCancels {
  fn lock(&self) -> std::sync::MutexGuard<'_, QueuedCancelsState> {
    // Nothing panics while the lock is held, so the data is consistent even if poisoned.
    self
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner)
  }

  /// Keeps `sender` for the call that gets the returned key. Returns `None`, and drops
  /// `sender`, once the threadsafe function was finalized.
  fn insert(&self, sender: oneshot::Sender<Result<()>>) -> Option<u64> {
    let mut state = self.lock();
    if state.closed {
      return None;
    }
    let key = state.next_key;
    state.next_key = key.wrapping_add(1);
    state.senders.push((key, sender));
    Some(key)
  }

  /// Takes the sender for the call with `key`, if it is still here.
  fn take(&self, key: u64) -> Option<oneshot::Sender<Result<()>>> {
    let mut state = self.lock();
    let index = state.senders.iter().position(|(k, _)| *k == key)?;
    Some(state.senders.swap_remove(index).1)
  }

  /// Drops every sender still here, so that their futures resolve to `Err`, and refuses
  /// new ones.
  fn close(&self) {
    let senders = {
      let mut state = self.lock();
      state.closed = true;
      mem::take(&mut state.senders)
    };
    // Dropped after the lock is released: dropping a sender wakes its receiver's task.
    drop(senders);
  }
}

/// Closes its [`QueuedCancels`] when dropped. Owned by the callback of the threadsafe
/// function that queues the cancel calls.
struct CloseOnDrop(Arc<QueuedCancels>);

impl Drop for CloseOnDrop {
  fn drop(&mut self) {
    self.0.close();
  }
}

/// A `None` reason is passed to JavaScript as `undefined` (what `cancel()` with no
/// argument gives the source), not as `null`.
pub(super) fn cancel_reason(reason: Option<String>) -> Either<String, Undefined> {
  match reason {
    Some(reason) => Either::A(reason),
    None => Either::B(()),
  }
}

/// Binds `reader.cancel` to `reader`, wraps it in a weak threadsafe function like the bound
/// `read` above, and keeps a reference to it for calls on the JavaScript thread.
///
/// Returns `None` instead of an error when that is not possible (for example a custom
/// reader without a `cancel` method), so `ReadableStream::read` behaves exactly as it did
/// before cancel support; [`ReaderCancelHandle::cancel`] reports the missing method.
pub(super) fn bind_reader_cancel(
  env: sys::napi_env,
  reader: sys::napi_value,
) -> Option<BoundCancel> {
  let bind = || -> Result<BoundCancel> {
    let mut cancel_function = ptr::null_mut();
    check_status!(
      unsafe {
        sys::napi_get_named_property(env, reader, c"cancel".as_ptr().cast(), &mut cancel_function)
      },
      "Get cancel from ReadableStreamDefaultReader failed"
    )?;
    let mut value_type = 0;
    check_status!(
      unsafe { sys::napi_typeof(env, cancel_function, &mut value_type) },
      "Get type of ReadableStreamDefaultReader::cancel failed"
    )?;
    if value_type != sys::ValueType::napi_function {
      return Err(Error::new(
        Status::FunctionExpected,
        "ReadableStreamDefaultReader::cancel is not a function",
      ));
    }
    let reader = unsafe { Unknown::from_raw_unchecked(env, reader) };
    let unbound = unsafe {
      Function::<Either<String, Undefined>, Unknown<'static>>::from_napi_value(
        env,
        cancel_function,
      )?
    };
    let cancel_function = unbound.bind(reader)?;
    let js = cancel_function.create_ref()?;
    let queued = Arc::new(QueuedCancels::default());
    let close_on_drop = CloseOnDrop(queued.clone());
    let threadsafe = cancel_function
      .build_threadsafe_function::<Option<String>>()
      .callee_handled::<false>()
      .weak::<true>()
      .build_callback(move |ctx| {
        // Moved into this callback, which the threadsafe function's finalizer drops.
        let _ = &close_on_drop;
        Ok(cancel_reason(ctx.value))
      })?;
    Ok(BoundCancel {
      threadsafe,
      js,
      queued,
    })
  };
  match bind() {
    Ok(bound) => Some(bound),
    Err(_) => {
      // A throwing `cancel` getter leaves an exception pending; clear it so `read()` does
      // not return to JavaScript with it still set.
      let mut pending_exception = ptr::null_mut();
      unsafe {
        sys::napi_get_and_clear_last_exception(env, &mut pending_exception);
      }
      None
    }
  }
}

/// Shared by a [`Reader`] and its cancel handles. It has no type parameter, so the handle
/// needs none either, and a cancel never takes the reader's lock.
pub(super) struct CancelSignal {
  /// Set once a cancel was requested: the reader yields nothing more, and reads that
  /// settle later are dropped.
  pub(super) cancelled: AtomicBool,
  /// The task polling the reader, so that a cancel can wake it without waiting for
  /// JavaScript to settle the read in flight. `poll_next` registers the waker before it
  /// checks `cancelled`, and `cancel` sets `cancelled` before it wakes, so a cancel that
  /// races with a poll is never missed.
  pub(super) waker: AtomicWaker,
}

impl CancelSignal {
  fn cancel(&self) {
    self.cancelled.store(true, Ordering::SeqCst);
    self.waker.wake();
  }

  pub(super) fn is_cancelled(&self) -> bool {
    self.cancelled.load(Ordering::SeqCst)
  }

  /// Drops the waker of the task that polled last, once the reader has ended or is
  /// dropped. No poll waits for a cancel then, and a later poll registers again before it
  /// checks `cancelled`. Without this, a cancel handle kept after the reader ended would
  /// keep that task's allocation alive.
  pub(super) fn release_waker(&self) {
    drop(self.waker.take());
  }
}

// `AtomicWaker` holds an `UnsafeCell`, so without this `CancelSignal` is not
// `RefUnwindSafe`, and `Reader<T>` (through its `Arc`s) would lose `RefUnwindSafe` and
// `UnwindSafe`, which it had before cancel support. A panic cannot leave a broken
// `CancelSignal` behind for a later user: `cancelled` is an atomic, and `AtomicWaker`
// guards its cell with its own atomic state. At worst a panicking `Waker::clone` inside
// `register` makes later wakes do nothing, and `poll_next` still checks `cancelled`.
// napi-rs does the same for `AbortSignal`.
impl std::panic::RefUnwindSafe for CancelSignal {}

/// The environment a [`Reader`] was made in, for the check in
/// [`ReaderCancelHandle::cancel_on_js_thread`].
#[derive(Clone)]
pub(super) struct ReaderEnv {
  /// The `napi_env`, as an address. It is only compared, never used to call Node-API.
  address: usize,
  /// The environment's JavaScript thread. A `ThreadId` is never reused in a process, so an
  /// environment on another thread does not pass, even when it got the address of a dead
  /// one (a new worker, for example).
  thread: ThreadId,
  /// The custom-GC handle of this env when the `Reader` was made, which tells whether the
  /// env is torn down.
  #[cfg(all(feature = "napi4", not(feature = "noop")))]
  custom_gc: Option<Arc<CustomGcHandle>>,
}

impl ReaderEnv {
  /// Runs on the JavaScript thread of `env`.
  pub(super) fn current(env: sys::napi_env) -> Self {
    Self {
      address: env as usize,
      thread: thread::current().id(),
      #[cfg(all(feature = "napi4", not(feature = "noop")))]
      custom_gc: custom_gc_handle_for_env(env),
    }
  }

  /// Whether `env` is this environment, the current thread is its JavaScript thread, and
  /// the environment is not torn down.
  fn is_current(&self, env: &Env) -> bool {
    if self.address != env.raw() as usize || self.thread != thread::current().id() {
      return false;
    }
    #[cfg(all(feature = "napi4", not(feature = "noop")))]
    if let Some(custom_gc) = &self.custom_gc {
      return custom_gc.is_open();
    }
    // No custom-GC handle (a `noop` build, or none for this env): the address
    // and the thread are all that is checked.
    true
  }
}

/// Cancels the stream behind a [`Reader`]. Get one with [`Reader::cancel_handle`]; it can be
/// cloned and sent to other threads.
#[derive(Clone)]
pub struct ReaderCancelHandle {
  /// `None` when the reader had no usable `cancel` method.
  pub(super) cancel_fn: Option<Arc<BoundCancel>>,
  pub(super) signal: Arc<CancelSignal>,
  pub(super) env: ReaderEnv,
}

impl ReaderCancelHandle {
  /// Calls `reader.cancel(reason)` on the JavaScript reader, from any thread. `None` passes
  /// `undefined`, as `reader.cancel()` does.
  ///
  /// What happens:
  ///
  /// - The call is queued to the JavaScript thread through a threadsafe function when this
  ///   method is called (not when the future is first polled), and it runs on a later turn
  ///   of the event loop. That is also true when this method is called on the JavaScript
  ///   thread: the underlying source's `cancel` then runs after the current JavaScript call
  ///   has returned. To run it inside the current call, use
  ///   [`ReaderCancelHandle::cancel_on_js_thread`].
  /// - The threadsafe function does not keep Node.js running. If nothing else does (a
  ///   timer, a socket, other pending work), the process can exit before the queued call
  ///   runs, and then the source's `cancel` never runs.
  /// - The future does not have to be awaited: the cancel is already sent, and dropping the
  ///   future only drops the result. The compiler's warning that futures do nothing unless
  ///   polled is wrong here; drop it with `drop(handle.cancel(None));` (Clippy warns on
  ///   `let _ =` with a future). Do not block the JavaScript thread on the future: it can
  ///   only settle once that thread runs.
  /// - The [`Reader`] ends right away, without waiting for JavaScript: a task waiting for
  ///   its next chunk is woken, its next poll returns `None`, and any chunk that was read
  ///   but not yet yielded is dropped. This also holds when the JavaScript read never
  ///   settles, for example with a custom reader whose `cancel` is missing or throws. With
  ///   a standard `ReadableStream`, a read in flight is settled by the stream as done; that
  ///   result, like any read result that arrives later, is dropped.
  /// - The stream stays locked to the reader (the lock is not released), as in
  ///   JavaScript.
  /// - Calling it again is fine: a standard `ReadableStream` is already canceled then, so
  ///   the JavaScript call resolves and the underlying source's `cancel` is not called a
  ///   second time.
  ///
  /// What `reader.cancel` returned is followed exactly as `await` follows a value, by an
  /// `await` that runs on the JavaScript thread:
  ///
  /// - A native Promise (its `constructor` is the built-in `Promise`) is observed directly.
  ///   No `then` is looked up, so its own `then`, or a replaced `Promise.prototype.then` or
  ///   `Promise.prototype.catch`, makes no difference.
  /// - Any other value with a callable `then` (a custom thenable, or a Promise whose
  ///   `constructor` was changed) is adopted by calling that `then` in a microtask. A
  ///   `then`, or a `then` getter, that throws counts as a rejection.
  /// - Any other value (a custom reader's `cancel` may return `undefined`) counts as
  ///   fulfilled, because the cancel did run.
  ///
  /// The future resolves to `Ok(())` when the value fulfills, and to `Err` with the
  /// rejection's message when it rejects (for example the stream had errored, or the
  /// source's `cancel` threw); the rejection is handled, as with `await`. The future also
  /// resolves to `Err` if `cancel` throws, if the reader has no `cancel` method, or if the
  /// call cannot be queued because the environment is shutting down. Under WebAssembly
  /// (emnapi), the `await` is compiled through the global `eval`; where `eval` is blocked
  /// (a Content Security Policy without `'unsafe-eval'`), the future resolves to `Err` and
  /// the value is not followed.
  ///
  /// If the value never settles, the future stays pending. If in addition nothing can
  /// settle it any more (nobody holds its `resolve` or `reject`) and it is
  /// garbage-collected, the future resolves to `Err("ReadableStream cancel was dropped
  /// before it settled")`. If the environment shuts down (a worker exits, for example)
  /// after the call was queued but before it ran, or while the value is pending, the future
  /// resolves to `Err` as well.
  pub fn cancel(
    &self,
    reason: Option<String>,
  ) -> impl Future<Output = Result<()>> + Send + 'static {
    self.signal.cancel();
    let receiver = match &self.cancel_fn {
      None => Err(no_cancel_method()),
      Some(bound) => {
        let (sender, receiver) = oneshot::channel::<Result<()>>();
        // The sender waits in `queued` until the call runs (see `QueuedCancels`).
        match bound.queued.insert(sender) {
          None => Err(Error::new(
            Status::Closing,
            "Failed to schedule ReadableStream cancel",
          )),
          Some(key) => {
            let queued = bound.queued.clone();
            let status = bound.threadsafe.call_with_return_value(
              reason,
              ThreadsafeFunctionCallMode::NonBlocking,
              move |returned, env| {
                // Always there: the senders are only dropped once no call can run.
                if let Some(sender) = queued.take(key) {
                  settle_cancel(returned, env, sender);
                }
                // Never return an error from here: it would go to `napi_fatal_exception`.
                Ok(())
              },
            );
            if status == Status::Ok {
              Ok(receiver)
            } else {
              // Not queued, so no call will take the sender.
              drop(bound.queued.take(key));
              Err(Error::new(
                status,
                "Failed to schedule ReadableStream cancel",
              ))
            }
          }
        }
      }
    };
    cancel_outcome(receiver)
  }

  /// Calls `reader.cancel(reason)` on the JavaScript reader right away. Call it on the
  /// JavaScript thread, with the `Env` of the current call, for example in a `close()`
  /// method. `None` passes `undefined`.
  ///
  /// Unlike [`ReaderCancelHandle::cancel`], nothing is queued: with a standard
  /// `ReadableStream`, the underlying source's `cancel(reason)` has run when this method
  /// returns, as when `ImageDecoder.close()` cancels its stream in a browser. No lock is
  /// held while JavaScript runs, so the source's `cancel` may call back into the addon,
  /// even into this handle. Do not call it from a finalizer, where JavaScript cannot run.
  ///
  /// It first checks that it runs on the stream's JavaScript thread, with the stream's
  /// `env`. If not, it returns `Err` and does nothing else: the [`Reader`] keeps going and
  /// no JavaScript runs. This catches a worker that got this handle, and a handle whose
  /// environment is gone, also when a new environment got the same address. The check
  /// comes before everything else, also for a reader without a `cancel` method.
  ///
  /// After the check, the [`Reader`] ends first, as with [`ReaderCancelHandle::cancel`],
  /// and stays ended even when this returns `Err`. The stream stays locked, and calling it
  /// again is fine. A read already queued to the JavaScript thread can still call
  /// `reader.read()` after this returns; a standard `ReadableStream` answers it with done,
  /// without calling the source, and the `Reader` drops the result.
  ///
  /// It returns `Err` right away if `cancel` throws, or if the reader has no `cancel`
  /// method. Otherwise it returns a future that resolves the way the future of
  /// [`ReaderCancelHandle::cancel`] does: what `reader.cancel` returned is followed exactly
  /// as `await` follows it, including what happens when it never settles. The future is
  /// `Send + 'static` (await it on any runtime, or turn it into a JavaScript Promise). It
  /// does not have to be awaited: the cancel has already run, so
  /// `let _ = handle.cancel_on_js_thread(env, None);` is fine when the outcome does not
  /// matter.
  pub fn cancel_on_js_thread(
    &self,
    env: &Env,
    reason: Option<String>,
  ) -> Result<impl Future<Output = Result<()>> + Send + 'static> {
    // First, so that with a wrong or dead env nothing else happens.
    if !self.env.is_current(env) {
      return Err(Error::new(
        Status::InvalidArg,
        "ReaderCancelHandle::cancel_on_js_thread must be called on the stream's JavaScript thread, with its env",
      ));
    }
    self.signal.cancel();
    let Some(bound) = &self.cancel_fn else {
      return Err(no_cancel_method());
    };
    let raw_env = env.raw();
    let cancel_function = bound.js.borrow_back(env)?;
    let reason = unsafe { ToNapiValue::to_napi_value(raw_env, cancel_reason(reason))? };
    // The function is bound to the reader, so `this` does not matter.
    let mut this = ptr::null_mut();
    check_status!(
      unsafe { sys::napi_get_undefined(raw_env, &mut this) },
      "Get undefined failed"
    )?;
    let mut returned = ptr::null_mut();
    let status = unsafe {
      sys::napi_call_function(
        raw_env,
        this,
        cancel_function.value,
        1,
        [reason].as_ptr(),
        &mut returned,
      )
    };
    if status == sys::Status::napi_pending_exception {
      let reason = take_exception_message(raw_env)
        .unwrap_or_else(|| "ReadableStream reader cancel threw".to_owned());
      return Err(Error::new(Status::GenericFailure, reason));
    }
    check_status!(status, "Call ReadableStream reader cancel failed")?;
    let (sender, receiver) = oneshot::channel::<Result<()>>();
    settle_cancel(
      Ok(unsafe { Unknown::from_raw_unchecked(raw_env, returned) }),
      *env,
      sender,
    );
    Ok(cancel_outcome(Ok(receiver)))
  }
}

fn no_cancel_method() -> Error {
  Error::new(
    Status::FunctionExpected,
    "ReadableStream reader has no cancel method",
  )
}

/// What the future of both cancel methods resolves to: the outcome `settle_cancel` sends,
/// or the error that kept the call from being made.
async fn cancel_outcome(receiver: Result<oneshot::Receiver<Result<()>>>) -> Result<()> {
  receiver?.await.unwrap_or_else(|_| {
    Err(Error::new(
      Status::GenericFailure,
      "ReadableStream cancel was dropped before it settled",
    ))
  })
}

/// Runs on the JavaScript thread with what the bound `reader.cancel(reason)` returned.
/// Sends the outcome through `sender` exactly once, always as an owned error that holds
/// no `napi_ref` (the receiver may drop it on any thread).
///
/// The value is followed by a real `await` in a small async function
/// ([`FOLLOW_LIKE_AWAIT`]), so it settles exactly as `await value` would: a native Promise
/// is observed through the engine's own reaction, without looking up `then`, and any other
/// thenable is adopted through its `then`. The function is compiled on each call; the
/// engine caches the compiled code, and nothing is kept per env, so there is nothing to
/// look after when the addon is loaded again or a worker ends. If the value never settles
/// and becomes garbage, or the env is torn down, the finalizers of the two callbacks drop
/// the sender.
fn settle_cancel(returned: Result<Unknown<'_>>, env: Env, sender: oneshot::Sender<Result<()>>) {
  let raw_env = env.raw();
  // Both callbacks share the sender; only the first call sends. They run on this thread.
  let slot: CancelSlot = Rc::new(Cell::new(Some(sender)));
  let setup = (|| -> Result<()> {
    // `Err` here: `cancel` threw synchronously (or its result could not be read).
    let returned = returned?;
    let follow = compile_follow_like_await(raw_env)?;
    let fulfilled = settle_function(raw_env, c"fulfilled", settle_fulfilled, slot.clone())?;
    let rejected = settle_function(raw_env, c"rejected", settle_rejected, slot.clone())?;
    let mut this = ptr::null_mut();
    check_status!(
      unsafe { sys::napi_get_undefined(raw_env, &mut this) },
      "Get undefined failed"
    )?;
    // The async function returns a Promise that always fulfills (its callbacks never
    // throw), so it is dropped here.
    let mut settled = ptr::null_mut();
    check_status!(
      unsafe {
        sys::napi_call_function(
          raw_env,
          this,
          follow,
          3,
          [returned.raw(), fulfilled, rejected].as_ptr(),
          &mut settled,
        )
      },
      "Follow what ReadableStream reader cancel returned failed"
    )?;
    Ok(())
  })();
  if let Err(err) = setup {
    // If an exception was left pending (for example when compiling the async function
    // failed), its message is the one to report.
    let err = match take_exception_message(raw_env) {
      Some(reason) => {
        drop(err);
        Error::new(Status::GenericFailure, reason)
      }
      None => into_owned_error(raw_env, err, "ReadableStream cancel failed"),
    };
    send_outcome(&slot, Err(err));
  }
}

/// Follows `value` exactly as `await` does, because it is `await`: for a native Promise
/// whose `constructor` is the built-in `Promise`, `await` uses the engine's own reaction
/// and looks up no `then`; any other value with a callable `then` is adopted through that
/// `then` (one that throws rejects); any other value fulfills. Both callbacks are native
/// functions that never throw, so the Promise this function returns never rejects.
const FOLLOW_LIKE_AWAIT: &CStr = c"(async (value, fulfilled, rejected) => {\
  try { await value } catch (error) { rejected(error); return }\
  fulfilled();\
})";

/// The sender of one cancel's outcome, shared by the two callbacks of `settle_cancel`.
type CancelSlot = Rc<Cell<Option<oneshot::Sender<Result<()>>>>>;

fn send_outcome(slot: &CancelSlot, result: Result<()>) {
  if let Some(sender) = slot.take() {
    // The receiver is gone only when the caller dropped the future.
    let _ = sender.send(result);
  }
}

/// Compiles and runs [`FOLLOW_LIKE_AWAIT`], which evaluates to the async function. In
/// Node.js, `napi_run_script` compiles directly (it works even with
/// `--disallow-code-generation-from-strings`); emnapi (WebAssembly) runs it through the
/// global `eval`.
fn compile_follow_like_await(env: sys::napi_env) -> Result<sys::napi_value> {
  let mut source = ptr::null_mut();
  check_status!(
    unsafe {
      sys::napi_create_string_utf8(
        env,
        FOLLOW_LIKE_AWAIT.as_ptr(),
        NAPI_AUTO_LENGTH,
        &mut source,
      )
    },
    "Create the source of the ReadableStream cancel follower failed"
  )?;
  let mut follow = ptr::null_mut();
  check_status!(
    unsafe { sys::napi_run_script(env, source, &mut follow) },
    "Compile the ReadableStream cancel follower failed"
  )?;
  Ok(follow)
}

/// A JavaScript function that runs `callback` with `slot`. The box holding `slot` belongs
/// to a `napi_wrap` finalizer on the function, so it lives as long as the function can be
/// called, and is dropped when the function is garbage-collected or the env is torn down.
fn settle_function(
  env: sys::napi_env,
  name: &CStr,
  callback: unsafe extern "C" fn(sys::napi_env, sys::napi_callback_info) -> sys::napi_value,
  slot: CancelSlot,
) -> Result<sys::napi_value> {
  let data = Box::into_raw(Box::new(slot));
  let mut function = ptr::null_mut();
  let mut status = unsafe {
    sys::napi_create_function(
      env,
      name.as_ptr(),
      NAPI_AUTO_LENGTH,
      Some(callback),
      data.cast(),
      &mut function,
    )
  };
  if status == sys::Status::napi_ok {
    status = unsafe {
      sys::napi_wrap(
        env,
        function,
        data.cast(),
        Some(drop_cancel_slot),
        ptr::null_mut(),
        ptr::null_mut(),
      )
    };
  }
  if status != sys::Status::napi_ok {
    // The finalizer does not own the box. The function, if it was made, is never handed
    // out, so nothing can call it with `data`.
    drop(unsafe { Box::from_raw(data) });
  }
  check_status!(status, "Create a ReadableStream cancel callback failed")?;
  Ok(function)
}

/// `fulfilled()`: sends `Ok`. Never throws.
unsafe extern "C" fn settle_fulfilled(
  env: sys::napi_env,
  info: sys::napi_callback_info,
) -> sys::napi_value {
  let mut data = ptr::null_mut();
  let status = unsafe {
    sys::napi_get_cb_info(
      env,
      info,
      ptr::null_mut(),
      ptr::null_mut(),
      ptr::null_mut(),
      &mut data,
    )
  };
  if status == sys::Status::napi_ok && !data.is_null() {
    // The box is owned by the finalizer, which cannot run while the function runs.
    send_outcome(unsafe { &*data.cast::<CancelSlot>() }, Ok(()));
  }
  ptr::null_mut()
}

/// `rejected(error)`: sends `Err` with the error's message. Never throws:
/// `rejection_message` clears what a throwing `message` getter or `toString` leaves pending.
unsafe extern "C" fn settle_rejected(
  env: sys::napi_env,
  info: sys::napi_callback_info,
) -> sys::napi_value {
  let mut argc = 1;
  let mut argv = [ptr::null_mut(); 1];
  let mut data = ptr::null_mut();
  let status = unsafe {
    sys::napi_get_cb_info(
      env,
      info,
      &mut argc,
      argv.as_mut_ptr(),
      ptr::null_mut(),
      &mut data,
    )
  };
  if status == sys::Status::napi_ok && !data.is_null() {
    let reason = rejection_message(unsafe { Unknown::from_raw_unchecked(env, argv[0]) });
    // The box is owned by the finalizer, which cannot run while the function runs.
    send_outcome(
      unsafe { &*data.cast::<CancelSlot>() },
      Err(Error::new(Status::GenericFailure, reason)),
    );
  }
  ptr::null_mut()
}

extern "C" fn drop_cancel_slot(
  _env: sys::napi_env,
  finalize_data: *mut c_void,
  _finalize_hint: *mut c_void,
) {
  drop(unsafe { Box::from_raw(finalize_data.cast::<CancelSlot>()) });
}
