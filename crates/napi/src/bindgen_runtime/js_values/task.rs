use std::cell::RefCell;
use std::collections::HashSet;
use std::ffi::c_void;
use std::marker::PhantomData;
use std::ptr;
use std::rc::Rc;
use std::sync::{LazyLock, Mutex};
use std::{cell::Cell, panic::UnwindSafe};

use crate::{
  async_work,
  bindgen_prelude::{
    FnArgs, FromNapiValue, Function, JsObjectValue, ToNapiValue, TypeName, Unknown,
  },
  check_status,
  error::clear_pending_exception,
  sys, type_of, Env, Error, JsError, JsValue, ScopedTask, Status, Value, ValueType,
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
/// The JavaScript signal's `reason`, shared with the task that rejects with it. `None` until the
/// signal aborts, and for a signal that has no `reason`.
pub(crate) type AbortReason = Rc<RefCell<Option<Rc<Error>>>>;
/// Arguments of `signal.addEventListener('abort', listener)`.
type AddEventListenerArgs<'env> = FnArgs<(&'env str, Function<'env, (), Unknown<'env>>)>;

/// <https://developer.mozilla.org/zh-CN/docs/Web/API/AbortController>
pub struct AbortSignal {
  raw_work: Rc<Cell<sys::napi_async_work>>,
  status: Rc<Cell<u8>>,
  /// Whether the JavaScript signal has aborted: it was already aborted when it was converted,
  /// or its `abort` event has fired since.
  aborted: Rc<Cell<bool>>,
  reason: AbortReason,
  abort: AbortCallback,
}

impl AbortSignal {
  /// Registers `cb` to run when the signal aborts. A signal that has already aborted never
  /// fires `abort` again, so `cb` then runs at once.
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

/// What a conversion wraps onto the JavaScript signal.
struct AbortSignalStack {
  /// One entry per conversion of the signal.
  entries: Vec<AbortSignal>,
  /// Whether `on_abort` listens on the signal. One listener serves every entry.
  listening: bool,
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

fn register_stack(ptr: *mut AbortSignalStack) {
  ABORT_SIGNAL_STACKS.lock().unwrap().insert(ptr as usize);
}

fn unregister_stack(ptr: *mut AbortSignalStack) {
  ABORT_SIGNAL_STACKS.lock().unwrap().remove(&(ptr as usize));
}

fn is_registered_stack(ptr: *const AbortSignalStack) -> bool {
  ABORT_SIGNAL_STACKS
    .lock()
    .unwrap()
    .contains(&(ptr as usize))
}

/// The stack that a conversion by this addon binary wrapped onto `value`, if there is one.
fn wrapped_stack(env: sys::napi_env, value: sys::napi_value) -> Option<*mut AbortSignalStack> {
  let mut stack = ptr::null_mut();
  let status = unsafe { sys::napi_unwrap(env, value, &mut stack) };
  if status != sys::Status::napi_ok || stack.is_null() || !is_registered_stack(stack.cast()) {
    return None;
  }
  Some(stack.cast())
}

/// Listens with `addEventListener` rather than assigning `onabort`, so an `onabort` handler set
/// by the caller keeps working. The listener stays registered, so a synthetic `abort` event can't
/// remove it; `on_abort` ignores events while the signal hasn't aborted.
fn listen_for_abort(env: &Env, signal: Object) -> crate::Result<()> {
  let add_event_listener: Function<AddEventListenerArgs, Unknown> =
    signal.get_named_property("addEventListener")?;
  add_event_listener.apply(
    signal,
    FnArgs::from((
      "abort",
      env.create_function::<(), Unknown>("onabort", on_abort)?,
    )),
  )?;
  Ok(())
}

/// The `reason` of an aborted signal, retained as is: it can be any JavaScript value. `None` where
/// signals have no `reason`, as before Node.js 17.2 and in some `AbortController` polyfills, and
/// where reading it throws: the task must be cancelled even then.
fn abort_reason(signal: &Object) -> Option<Rc<Error>> {
  let Ok(reason) = signal.get_named_property_unchecked::<Unknown>("reason") else {
    clear_pending_exception(signal.0.env);
    return None;
  };
  match reason.get_type() {
    Ok(ValueType::Undefined) | Err(_) => None,
    Ok(_) => Some(Rc::new(Error::from_unknown_without_coercion(reason))),
  }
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
    let reason = AbortReason::default();
    let abort_cbs = Rc::new(RefCell::new(vec![]));
    let abort_signal = AbortSignal {
      raw_work: async_work_inner.clone(),
      status: task_status.clone(),
      aborted: aborted.clone(),
      reason: reason.clone(),
      abort: abort_cbs.clone(),
    };
    let js_env = Env::from_raw(env);

    // If the object is already wrapped, its payload may only be read as an
    // `AbortSignalStack` when a conversion by THIS addon binary registered
    // it. A `#[napi]` class instance wraps a bare `*mut T`; casting that is a
    // type confusion.
    //
    // Two deliberate consequences:
    // - A recognized stack is only BORROWED to push onto it: ownership,
    //   finalizer, and registry entry stay with the wrap's installer.
    //   Detaching and re-wrapping would leave the installer's registry entry
    //   stale after the new owner's finalizer frees the stack.
    // - A wrap made by a SIBLING addon binary is rejected too: mutating
    //   another binary's Rust `Vec` (or dropping its `Rc` contents) crosses
    //   allocator and ABI boundaries that Rust does not stabilize.
    let mut maybe_stack = ptr::null_mut();
    let unwrap_status = unsafe { sys::napi_unwrap(env, signal.0.value, &mut maybe_stack) };
    let stack_ptr: *mut AbortSignalStack = if unwrap_status == sys::Status::napi_ok {
      if maybe_stack.is_null() || !is_registered_stack(maybe_stack.cast()) {
        return Err(Error::new(
          Status::InvalidArg,
          "Value is not an AbortSignal".to_owned(),
        ));
      }
      maybe_stack.cast()
    } else {
      let stack_ptr = Box::into_raw(Box::new(AbortSignalStack {
        entries: vec![],
        listening: false,
      }));
      let wrap_status = unsafe {
        sys::napi_wrap(
          env,
          signal.0.value,
          stack_ptr.cast(),
          Some(async_task_abort_controller_finalize),
          ptr::null_mut(),
          ptr::null_mut(),
        )
      };
      if wrap_status != sys::Status::napi_ok {
        // The finalizer will never run; reclaim the box here.
        drop(unsafe { Box::from_raw(stack_ptr) });
        return Err(Error::new(
          Status::from(wrap_status),
          "Wrap AbortSignal failed".to_owned(),
        ));
      }
      register_stack(stack_ptr);
      stack_ptr
    };
    // `addEventListener` can be missing or throw. The signal stays wrapped then, so record that
    // nothing listens yet: the next conversion tries again instead of returning a signal that can
    // never cancel its task.
    // SAFETY: `napi_val` keeps the signal alive, and the signal owns the stack. No reference into
    // the stack is held while `listen_for_abort` runs JavaScript, which can convert this signal
    // again.
    if unsafe { !(*stack_ptr).listening } {
      unsafe { (*stack_ptr).listening = true };
      if let Err(err) = listen_for_abort(&js_env, signal) {
        unsafe { (*stack_ptr).listening = false };
        return Err(err);
      }
    }
    // An already-aborted signal never fires `abort` again, so mark the task cancelled immediately.
    // The listener has nothing to do for it then, so it needs no entry.
    if signal
      .get_named_property_unchecked::<Unknown>("aborted")?
      .coerce_to_bool()?
    {
      reason.replace(abort_reason(&signal));
      aborted.set(true);
      task_status.set(2);
    } else {
      unsafe { &mut *stack_ptr }.entries.push(abort_signal);
    }
    Ok(AbortSignal {
      raw_work: async_work_inner,
      status: task_status,
      aborted,
      reason,
      abort: abort_cbs,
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
    // before any more JavaScript runs. A callback can convert this signal again, which pushes onto
    // the stack, and a `reason` getter can dispatch another `abort` event, which would reject the
    // tasks with the reason it reads. A repeated `abort` event finds nothing to do.
    let entries = std::mem::take(&mut (*stack).entries);
    // Cancel before reading `reason` or running a callback: either can take a while, and a task
    // that is still queued could start in the meantime.
    for abort_controller in entries.iter() {
      // Mark every entry aborted before any callback runs: a callback can register on another
      // entry of the same signal, and that registration must run at once too.
      abort_controller.aborted.set(true);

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
        // it without computing it and it rejects with the abort reason.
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
    // A cancelled task rejects on a later turn of the event loop, so the reason is there by then.
    if !entries.is_empty() {
      let reason = abort_reason(&signal);
      for abort_controller in entries.iter() {
        abort_controller.reason.replace(reason.clone());
      }
    }
    for abort_controller in entries.iter() {
      // call abort callback
      for cb in abort_controller.abort.borrow().iter() {
        cb();
      }
    }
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
    if let Some(abort_signal) = val.abort_signal {
      let async_promise = async_work::run(
        env,
        val.inner,
        Some(abort_signal.status.clone()),
        Some(abort_signal.reason.clone()),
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
  _env: sys::napi_env,
  finalize_data: *mut c_void,
  _finalize_hint: *mut c_void,
) {
  unregister_stack(finalize_data.cast());
  drop(unsafe { Box::from_raw(finalize_data as *mut AbortSignalStack) });
}
