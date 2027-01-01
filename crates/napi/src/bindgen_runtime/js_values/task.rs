use std::cell::RefCell;
use std::collections::{BTreeMap, HashSet};
use std::ffi::c_void;
use std::marker::PhantomData;
use std::ptr;
use std::rc::{Rc, Weak};
use std::sync::{LazyLock, Mutex};
use std::{cell::Cell, panic::UnwindSafe};

use crate::{
  async_work,
  bindgen_prelude::{
    FnArgs, FromNapiValue, Function, JsObjectValue, ToNapiValue, TypeName, Unknown,
  },
  check_status, sys, type_of, Env, Error, JsError, JsValue, ScopedTask, Status, Value, ValueType,
};

use super::Object;

pub struct AsyncTask<T: for<'task> ScopedTask<'task>> {
  inner: T,
  abort_signal: Option<AbortSignal>,
}

impl<T: for<'task> ScopedTask<'task>> TypeName for T {
  fn type_name() -> &'static str {
    "AsyncTask"
  }

  fn value_type() -> crate::ValueType {
    crate::ValueType::Object
  }
}

impl<T: for<'task> ScopedTask<'task>> AsyncTask<T> {
  pub fn new(task: T) -> Self {
    Self {
      inner: task,
      abort_signal: None,
    }
  }

  pub fn with_signal(task: T, signal: AbortSignal) -> Self {
    Self {
      inner: task,
      abort_signal: Some(signal),
    }
  }

  pub fn with_optional_signal(task: T, signal: Option<AbortSignal>) -> Self {
    Self {
      inner: task,
      abort_signal: signal,
    }
  }
}

type AbortCallback = Rc<RefCell<Vec<Box<dyn Fn()>>>>;
/// Arguments of `signal.addEventListener('abort', listener)` and `signal.removeEventListener`.
type AbortListenerArgs<'env> = FnArgs<(&'env str, Function<'env, (), Unknown<'env>>)>;

/// <https://developer.mozilla.org/zh-CN/docs/Web/API/AbortController>
pub struct AbortSignal {
  raw_work: Rc<Cell<sys::napi_async_work>>,
  status: Rc<Cell<u8>>,
  /// Whether the JavaScript signal has aborted: it was already aborted when it was converted,
  /// or its `abort` event has fired since.
  aborted: Rc<Cell<bool>>,
  abort: AbortCallback,
  /// This conversion's entry on the signal. `None` in the entry itself, and for a signal that
  /// had already aborted.
  registration: Option<AbortRegistration>,
}

impl AbortSignal {
  /// Registers `cb` to run when the signal aborts. A signal that has already aborted never
  /// fires `abort` again, so `cb` then runs at once.
  ///
  /// When this `AbortSignal` is given to an [`AsyncTask`], `cb` is dropped once the task has
  /// completed: a later abort does not run it. Otherwise `cb` stays until the signal aborts or
  /// is garbage collected.
  pub fn on_abort<F: Fn() + 'static>(&self, cb: F) {
    if self.aborted.get() {
      cb();
      return;
    }
    self.abort.borrow_mut().push(Box::new(cb));
  }
}

impl UnwindSafe for AbortSignal {}
impl std::panic::RefUnwindSafe for AbortSignal {}

/// What a conversion wraps onto the JavaScript signal. The wrap holds one strong `Rc`, which its
/// finalizer drops. JavaScript can convert, abort or release the same signal again while one of
/// these methods calls into it, so no `RefCell` borrow is held across a call or a drop.
struct AbortSignalStack {
  env: sys::napi_env,
  /// `env`'s registration, which tells whether `env` still runs.
  #[cfg(not(feature = "noop"))]
  env_registration: Option<crate::bindgen_runtime::env_registration::RegistrationId>,
  /// One entry per conversion of the signal that an abort still has to reach, oldest first.
  entries: RefCell<BTreeMap<u64, AbortSignal>>,
  next_id: Cell<u64>,
  /// Whether `on_abort` listens on the signal. One listener serves every entry.
  listening: Cell<bool>,
  /// Weak reference to the listener, which the signal keeps alive. Null while `listening` is
  /// `false` or the listener is being added.
  listener: Cell<sys::napi_ref>,
  /// Weak reference to the signal, which `removeEventListener` needs.
  signal: Cell<sys::napi_ref>,
}

impl AbortSignalStack {
  /// Adds `entry`, and returns what removes it again.
  fn register(self: &Rc<Self>, entry: AbortSignal) -> AbortRegistration {
    let id = self.next_id.get();
    self.next_id.set(id + 1);
    self.entries.borrow_mut().insert(id, entry);
    AbortRegistration {
      stack: Rc::downgrade(self),
      id,
      in_task: false,
    }
  }

  /// Whether `env` can still be called. A drop can come as late as its teardown.
  fn env_is_running(&self) -> bool {
    #[cfg(not(feature = "noop"))]
    return self.env_registration.is_some_and(|id| {
      crate::bindgen_runtime::env_registration::is_registration_alive(id, self.env)
    });
    #[cfg(feature = "noop")]
    false
  }

  /// Listens for `abort`, unless `on_abort` does already.
  ///
  /// `addEventListener` can be missing or throw. The signal stays wrapped then, so record that
  /// nothing listens: the next conversion tries again instead of returning a signal that can
  /// never cancel its task.
  fn listen(&self, signal: Object) -> crate::Result<()> {
    if self.listening.replace(true) {
      return Ok(());
    }
    match listen_for_abort(&Env::from_raw(self.env), signal) {
      Ok(listener) => {
        self.listener.set(weak_reference(self.env, listener));
        Ok(())
      }
      Err(err) => {
        self.listening.set(false);
        Err(err)
      }
    }
  }

  /// Stops listening once no entry needs the listener. An `abort` listener keeps some signals
  /// alive: Node.js holds on to an `AbortSignal.any()` signal that has one for as long as any of
  /// its source signals lives, and everything the listener reaches with it.
  fn stop_listening_if_idle(&self) {
    if !self.entries.borrow().is_empty() || !self.listening.get() || !self.env_is_running() {
      return;
    }
    let listener = self.listener.replace(ptr::null_mut());
    if listener.is_null() {
      // The listener is being added right now, or its reference could not be made.
      return;
    }
    // A conversion that runs inside `removeEventListener` adds its own listener.
    self.listening.set(false);
    let removed = quietly(self.env, || {
      let (Some(signal), Some(listener)) = (
        referenced_value(self.env, self.signal.get()),
        referenced_value(self.env, listener),
      ) else {
        // Collected, so the signal can't abort anymore.
        return Ok(());
      };
      let signal = Object::from_raw(self.env, signal);
      let remove_event_listener: Function<AbortListenerArgs, Unknown> =
        signal.get_named_property("removeEventListener")?;
      let listener = unsafe { Function::from_napi_value(self.env, listener) }?;
      remove_event_listener.apply(signal, FnArgs::from(("abort", listener)))?;
      Ok(())
    });
    if removed.is_err() && !self.listening.get() {
      // Some polyfills have no `removeEventListener`. The listener still serves later entries.
      self.listening.set(true);
      self.listener.set(listener);
    } else {
      unsafe { sys::napi_delete_reference(self.env, listener) };
    }
  }
}

/// Removes an entry from its signal when dropped, and the listener with the last entry.
///
/// An entry with [`AbortSignal::on_abort`] callbacks and no task outlives the `AbortSignal`: an
/// abort must still run them.
pub(crate) struct AbortRegistration {
  /// Dead once the signal is garbage collected.
  stack: Weak<AbortSignalStack>,
  id: u64,
  /// An `AsyncTask` owns this now, so the entry has nothing to do once it is dropped.
  in_task: bool,
}

impl Drop for AbortRegistration {
  fn drop(&mut self) {
    let Some(stack) = self.stack.upgrade() else {
      return;
    };
    let mut entries = stack.entries.borrow_mut();
    if !self.in_task
      && entries
        .get(&self.id)
        .is_some_and(|entry| !entry.abort.borrow().is_empty())
    {
      return;
    }
    let entry = entries.remove(&self.id);
    drop(entries);
    // Can drop callbacks, and so run any code.
    drop(entry);
    stack.stop_listening_if_idle();
  }
}

/// A weak reference to `value`, or null when it can't be made.
fn weak_reference(env: sys::napi_env, value: sys::napi_value) -> sys::napi_ref {
  let mut reference = ptr::null_mut();
  if unsafe { sys::napi_create_reference(env, value, 0, &mut reference) } != sys::Status::napi_ok {
    return ptr::null_mut();
  }
  reference
}

/// The value of a weak reference. `None` once it is collected, or for a null `reference`.
fn referenced_value(env: sys::napi_env, reference: sys::napi_ref) -> Option<sys::napi_value> {
  let mut value = ptr::null_mut();
  if reference.is_null()
    || unsafe { sys::napi_get_reference_value(env, reference, &mut value) } != sys::Status::napi_ok
    || value.is_null()
  {
    return None;
  }
  Some(value)
}

/// Runs `cleanup`, which can call JavaScript, where nobody can handle what it throws: in a drop.
/// An exception that was pending before stays pending. `cleanup` needs no open handle scope.
fn quietly<T>(env: sys::napi_env, cleanup: impl FnOnce() -> crate::Result<T>) -> crate::Result<T> {
  let mut scope = ptr::null_mut();
  check_status!(unsafe { sys::napi_open_handle_scope(env, &mut scope) })?;
  let pending = async_work::take_pending_exception(env);
  let result = cleanup();
  async_work::take_pending_exception(env);
  if let Some(pending) = pending {
    unsafe { sys::napi_throw(env, pending) };
  }
  unsafe { sys::napi_close_handle_scope(env, scope) };
  result
}

/// Registry of live `AbortSignalStack` allocations. `napi_unwrap` and
/// `napi_remove_wrap` return an untyped payload pointer, so before casting a
/// wrapped object's payload to `AbortSignalStack` the pointer must be in this
/// set. Pure-JS code has no way to insert into it, which makes the check
/// unforgeable on every N-API version and on wasm, where object type tags are
/// unavailable (GHSA-qr54-xrr9-7575). Entries are inserted after a successful
/// `napi_wrap` and removed by the wrap finalizer.
static ABORT_SIGNAL_STACKS: LazyLock<Mutex<HashSet<usize>>> =
  LazyLock::new(|| Mutex::new(HashSet::new()));

fn register_stack(ptr: *const AbortSignalStack) {
  ABORT_SIGNAL_STACKS.lock().unwrap().insert(ptr as usize);
}

fn unregister_stack(ptr: *const AbortSignalStack) {
  ABORT_SIGNAL_STACKS.lock().unwrap().remove(&(ptr as usize));
}

fn is_registered_stack(ptr: *const AbortSignalStack) -> bool {
  ABORT_SIGNAL_STACKS
    .lock()
    .unwrap()
    .contains(&(ptr as usize))
}

/// The stack at `ptr`, the payload of a wrapped object, if a conversion by this addon binary
/// wrapped it.
fn registered_stack(ptr: *mut c_void) -> Option<Rc<AbortSignalStack>> {
  let ptr = ptr.cast_const().cast::<AbortSignalStack>();
  if ptr.is_null() || !is_registered_stack(ptr) {
    return None;
  }
  // SAFETY: a registered stack came from `Rc::into_raw`, and the wrap still holds its `Rc`.
  unsafe {
    Rc::increment_strong_count(ptr);
    Some(Rc::from_raw(ptr))
  }
}

/// The stack that a conversion by this addon binary wrapped onto `value`, if there is one.
fn wrapped_stack(env: sys::napi_env, value: sys::napi_value) -> Option<Rc<AbortSignalStack>> {
  let mut stack = ptr::null_mut();
  let status = unsafe { sys::napi_unwrap(env, value, &mut stack) };
  if status != sys::Status::napi_ok {
    return None;
  }
  registered_stack(stack)
}

/// Listens with `addEventListener` rather than assigning `onabort`, so an `onabort` handler set
/// by the caller keeps working. Returns the listener. It stays registered when it is called, so a
/// synthetic `abort` event can't remove it; `on_abort` ignores events while the signal hasn't
/// aborted.
fn listen_for_abort(env: &Env, signal: Object) -> crate::Result<sys::napi_value> {
  let add_event_listener: Function<AbortListenerArgs, Unknown> =
    signal.get_named_property("addEventListener")?;
  let listener = env.create_function::<(), Unknown>("onabort", on_abort)?;
  let value = listener.value;
  add_event_listener.apply(signal, FnArgs::from(("abort", listener)))?;
  Ok(value)
}

impl FromNapiValue for AbortSignal {
  unsafe fn from_napi_value(env: sys::napi_env, napi_val: sys::napi_value) -> crate::Result<Self> {
    let signal = Object(
      Value {
        env,
        value: napi_val,
        value_type: ValueType::Object,
      },
      PhantomData,
    );
    let async_work_inner: Rc<Cell<sys::napi_async_work>> = Rc::new(Cell::new(ptr::null_mut()));
    let task_status = Rc::new(Cell::new(0));
    let aborted = Rc::new(Cell::new(false));
    let abort_cbs = Rc::new(RefCell::new(vec![]));
    let abort_signal = AbortSignal {
      raw_work: async_work_inner.clone(),
      status: task_status.clone(),
      aborted: aborted.clone(),
      abort: abort_cbs.clone(),
      registration: None,
    };

    // If the object is already wrapped, its payload may only be read as an
    // `AbortSignalStack` when a conversion by THIS addon binary registered
    // it. A `#[napi]` class instance wraps a bare `*mut T`; casting that is a
    // type confusion.
    //
    // Two deliberate consequences:
    // - A recognized stack is only BORROWED to add to it: the wrap's share,
    //   finalizer, and registry entry stay with the wrap's installer.
    //   Detaching and re-wrapping would leave the installer's registry entry
    //   stale after the new owner's finalizer frees the stack.
    // - A wrap made by a SIBLING addon binary is rejected too: mutating
    //   another binary's Rust collections (or dropping its `Rc` contents)
    //   crosses allocator and ABI boundaries that Rust does not stabilize.
    let mut maybe_stack = ptr::null_mut();
    let unwrap_status = unsafe { sys::napi_unwrap(env, signal.0.value, &mut maybe_stack) };
    let stack = if unwrap_status == sys::Status::napi_ok {
      registered_stack(maybe_stack)
        .ok_or_else(|| Error::new(Status::InvalidArg, "Value is not an AbortSignal".to_owned()))?
    } else {
      let stack = Rc::new(AbortSignalStack {
        env,
        #[cfg(not(feature = "noop"))]
        env_registration: match crate::bindgen_runtime::env_registration::env_state(env) {
          crate::bindgen_runtime::env_registration::EnvState::Live(id) => Some(id),
          _ => None,
        },
        entries: RefCell::new(BTreeMap::new()),
        next_id: Cell::new(0),
        listening: Cell::new(false),
        listener: Cell::new(ptr::null_mut()),
        signal: Cell::new(ptr::null_mut()),
      });
      let stack_ptr = Rc::into_raw(stack.clone());
      let wrap_status = unsafe {
        sys::napi_wrap(
          env,
          signal.0.value,
          stack_ptr.cast_mut().cast(),
          Some(async_task_abort_controller_finalize),
          ptr::null_mut(),
          ptr::null_mut(),
        )
      };
      if wrap_status != sys::Status::napi_ok {
        // The finalizer will never run; reclaim its `Rc` here.
        drop(unsafe { Rc::from_raw(stack_ptr) });
        return Err(Error::new(
          Status::from(wrap_status),
          "Wrap AbortSignal failed".to_owned(),
        ));
      }
      register_stack(stack_ptr);
      stack.signal.set(weak_reference(env, signal.0.value));
      stack
    };
    // Add the entry first: it keeps the listener in place while the JavaScript below runs, which
    // can convert or release this signal again. Every early return drops `registration`, which
    // removes the entry.
    let registration = stack.register(abort_signal);
    stack.listen(signal)?;
    // An already-aborted signal never fires `abort` again, so mark the task cancelled immediately.
    // The listener has nothing to do for it then, so it needs no entry.
    let registration = if signal
      .get_named_property_unchecked::<Unknown>("aborted")?
      .coerce_to_bool()?
    {
      aborted.set(true);
      task_status.set(2);
      None
    } else {
      Some(registration)
    };
    Ok(AbortSignal {
      raw_work: async_work_inner,
      status: task_status,
      aborted,
      abort: abort_cbs,
      registration,
    })
  }
}

extern "C" fn on_abort(
  env: sys::napi_env,
  callback_info: sys::napi_callback_info,
) -> sys::napi_value {
  match on_abort_impl(env, callback_info) {
    Err(err) => {
      let js_err = JsError::from(err);
      unsafe { js_err.throw_into(env) };
      ptr::null_mut()
    }
    Ok(undefined) => undefined,
  }
}

fn on_abort_impl(
  env: sys::napi_env,
  callback_info: sys::napi_callback_info,
) -> Result<sys::napi_value, Error> {
  let mut this = ptr::null_mut();
  let mut event = ptr::null_mut();
  let mut argc = 1;
  unsafe {
    check_status!(
      sys::napi_get_cb_info(
        env,
        callback_info,
        &mut argc,
        &mut event,
        &mut this,
        ptr::null_mut(),
      ),
      "Get callback info in AbortController abort callback failed"
    )?;
    // The listener is an ordinary function value: it can be extracted and called with an arbitrary
    // receiver and event. Only values whose payload this addon binary registered are genuine
    // AbortSignal stacks.
    let mut signal = this;
    let mut stack = wrapped_stack(env, signal);
    if stack.is_none() && type_of!(env, event)? == ValueType::Object {
      // Some `AbortController` polyfills, like `node-abort-controller`, call listeners with their
      // internal event emitter as `this`. The signal is the event's target there.
      signal = Object::from_raw(env, event)
        .get_named_property_unchecked::<Unknown>("target")?
        .0
        .value;
      stack = wrapped_stack(env, signal);
    }
    let Some(stack) = stack else {
      return Err(Error::new(
        Status::InvalidArg,
        "Value is not an AbortSignal".to_owned(),
      ));
    };
    // A synthetic `abort` event, as from `signal.dispatchEvent(new Event('abort'))`, must not
    // cancel anything while the signal itself hasn't aborted.
    let signal = Object(
      Value {
        env,
        value: signal,
        value_type: ValueType::Object,
      },
      PhantomData,
    );
    if !signal
      .get_named_property_unchecked::<Unknown>("aborted")?
      .coerce_to_bool()?
    {
      let mut undefined = ptr::null_mut();
      check_status!(
        sys::napi_get_undefined(env, &mut undefined),
        "Get undefined in AbortSignal::on_abort callback failed"
      )?;
      return Ok(undefined);
    }
    // The signal aborts only once, so its entries are done after this. Take them out of the stack
    // before any callback runs: a callback can run JavaScript that converts this signal again,
    // which adds to the stack. A repeated `abort` event finds no callback to run twice.
    let entries = stack.entries.take();
    // Mark every entry aborted before any callback runs: a callback can register on another
    // entry of the same signal, and that registration must run at once too.
    for abort_controller in entries.values() {
      abort_controller.aborted.set(true);
    }
    for abort_controller in entries.values() {
      // call abort callback
      for cb in abort_controller.abort.borrow().iter() {
        cb();
      }

      // This entry's task has completed or is already cancelled, so there is nothing to cancel.
      // Cancelling a work again while its completion callback runs would complete it twice. Other
      // tasks that share the signal still need their cancellation.
      if abort_controller.status.get() != 0 {
        continue;
      }
      let raw_async_work = abort_controller.raw_work.get();
      if raw_async_work.is_null() {
        // No work is queued for this entry yet: the signal aborted while the `#[napi]` function
        // that took it was still running. Mark the task cancelled, so `async_work::run` queues
        // it without computing it and it rejects with `AbortError`.
        abort_controller.status.set(2);
        continue;
      }
      let status = sys::napi_cancel_async_work(env, raw_async_work);
      // async work is already started, so we can't cancel it
      if status != sys::Status::napi_ok {
        abort_controller.status.set(0);
      } else {
        // abort function must be called from JavaScript main thread, so Relaxed Ordering is ok.
        abort_controller.status.set(2);
      }
    }
    // The entries are gone, and an aborted signal gets no new one.
    stack.stop_listening_if_idle();
    let mut undefined = ptr::null_mut();
    check_status!(
      sys::napi_get_undefined(env, &mut undefined),
      "Get undefined in AbortSignal::on_abort callback failed"
    )?;
    Ok(undefined)
  }
}

impl<T: for<'task> ScopedTask<'task>> ToNapiValue for AsyncTask<T> {
  unsafe fn to_napi_value(env: sys::napi_env, val: Self) -> crate::Result<sys::napi_value> {
    // Only the value actually converted into the JavaScript promise may claim a lease on
    // the borrow scope that generated glue deferred for `&T`/`&self` arguments captured
    // by the task. The glue arms the deferred stack while converting its return value —
    // after the native call — so a conversion reaching this point is the one the scope
    // was deferred for. Claiming upgrades the recorded borrows into `napi_ref` roots
    // (idempotently: every element of a `Vec<AsyncTask>` takes its own lease on the
    // same scope) and a conversion with no deferred scope (the task came from
    // `Env::spawn`, `spawn_future`, user code) yields `None`.
    let borrow_lease = crate::bindgen_runtime::claim_deferred_native_borrow_lease()?;
    if let Some(mut abort_signal) = val.abort_signal {
      // The work drops the registration once it has completed, or when it can't be queued.
      let abort_registration = abort_signal.registration.take().map(|mut registration| {
        registration.in_task = true;
        registration
      });
      let async_promise = async_work::run(
        env,
        val.inner,
        Some(abort_signal.status.clone()),
        abort_registration,
        borrow_lease,
      )?;
      abort_signal.raw_work.set(async_promise.napi_async_work);
      Ok(async_promise.promise_object().inner)
    } else {
      let async_promise = async_work::run(env, val.inner, None, None, borrow_lease)?;
      Ok(async_promise.promise_object().inner)
    }
  }
}

unsafe extern "C" fn async_task_abort_controller_finalize(
  env: sys::napi_env,
  finalize_data: *mut c_void,
  _finalize_hint: *mut c_void,
) {
  let stack_ptr = finalize_data.cast_const().cast::<AbortSignalStack>();
  unregister_stack(stack_ptr);
  // SAFETY: the share that `napi_wrap` was given.
  let stack = unsafe { Rc::from_raw(stack_ptr) };
  for reference in [&stack.signal, &stack.listener] {
    let reference = reference.replace(ptr::null_mut());
    if !reference.is_null() {
      unsafe { sys::napi_delete_reference(env, reference) };
    }
  }
}
