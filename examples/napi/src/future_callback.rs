//! The JavaScript side of a future: the callback of `Env::spawn_future_with_callback`, the `map` of
//! `AsyncBlockBuilder::build_with_map` and the `dispose` of `AsyncBlockBuilder::with_dispose`.
//! None of them has to be `Send`, so each must be called and dropped on the thread it was made on,
//! however the future ends, and `dispose` must run however it ends.
//!
//! The test reads the exports from the addon itself, so they are not in the typings.

use std::rc::Rc;
use std::sync::Mutex;
use std::thread::{self, ThreadId};

use napi::bindgen_prelude::*;

/// What happened, each with the id of the call it happened to.
static EVENTS: Mutex<Vec<(u32, &'static str)>> = Mutex::new(Vec::new());

fn record(id: u32, event: &'static str) {
  EVENTS.lock().unwrap().push((id, event));
}

/// Takes the events of the call `id`. Any env can read them: a worker is gone when its events
/// are complete.
#[napi(skip_typescript)]
pub fn future_callback_take_events(id: u32) -> Vec<String> {
  let mut taken = Vec::new();
  EVENTS.lock().unwrap().retain(|(owner, event)| {
    if *owner == id {
      taken.push(event.to_string());
    }
    *owner != id
  });
  taken
}

/// What a callback captures. Not `Send`, as a `Reference<T>` or an `Rc` is not.
struct Capture {
  id: u32,
  thread: ThreadId,
  panics: bool,
  _not_send: Rc<()>,
}

impl Capture {
  fn new(id: u32) -> Self {
    Self {
      id,
      thread: thread::current().id(),
      panics: false,
      _not_send: Rc::new(()),
    }
  }

  fn record(&self, here: &'static str, elsewhere: &'static str) {
    let same = thread::current().id() == self.thread;
    record(self.id, if same { here } else { elsewhere });
  }
}

impl Drop for Capture {
  fn drop(&mut self) {
    self.record("dropped", "dropped on another thread");
    if self.panics {
      panic!("the capture panics when it is dropped");
    }
  }
}

/// A future that ends as `end` says.
async fn future(id: u32, end: String) -> Result<u32> {
  match end.as_str() {
    "resolve" => {
      record(id, "future done");
      Ok(id)
    }
    "reject" => Err(Error::new(Status::InvalidArg, "the future failed")),
    "panic" => panic!("the future panicked"),
    _ => {
      record(id, "future pending");
      std::future::pending().await
    }
  }
}

#[napi(skip_typescript)]
pub fn future_callback_spawn<'env>(
  env: &'env Env,
  id: u32,
  end: String,
  capture_panics: bool,
) -> Result<PromiseRaw<'env, u32>> {
  let mut capture = Capture::new(id);
  capture.panics = capture_panics;
  env.spawn_future_with_callback(future(id, end), move |_env, value| {
    capture.record("called", "called on another thread");
    Ok(value)
  })
}

#[napi(skip_typescript)]
pub fn future_callback_map(env: &Env, id: u32, end: String) -> Result<AsyncBlock<u32>> {
  let capture = Capture::new(id);
  AsyncBlockBuilder::build_with_map(env, future(id, end), move |_env, value| {
    capture.record("called", "called on another thread");
    Ok(value)
  })
}

/// An output that JavaScript never gets.
pub struct Inconvertible;

impl TypeName for Inconvertible {
  fn type_name() -> &'static str {
    "Inconvertible"
  }
  fn value_type() -> ValueType {
    ValueType::Unknown
  }
}

impl ToNapiValue for Inconvertible {
  unsafe fn to_napi_value(
    _env: napi::sys::napi_env,
    _value: Self,
  ) -> Result<napi::sys::napi_value> {
    Err(Error::new(Status::InvalidArg, "the conversion failed"))
  }
}

/// `dispose` is what the closure does after it recorded its run: `throw` leaves a JavaScript
/// exception pending, `fail` returns an error, `panic` panics.
fn dispose(id: u32, how: String) -> impl FnOnce(Env) -> Result<()> + 'static {
  let capture = Capture::new(id);
  move |env| {
    capture.record("disposed", "disposed on another thread");
    match how.as_str() {
      "throw" => env.throw_error("dispose threw", None),
      "fail" => Err(Error::from_reason("dispose failed")),
      "panic" => panic!("dispose panicked"),
      _ => Ok(()),
    }
  }
}

#[napi(skip_typescript)]
pub fn future_callback_dispose(
  env: &Env,
  id: u32,
  end: String,
  how: String,
) -> Result<AsyncBlock<u32>> {
  AsyncBlockBuilder::with(future(id, end))
    .with_dispose(dispose(id, how))
    .build(env)
}

#[napi(skip_typescript)]
pub fn future_callback_dispose_inconvertible(
  env: &Env,
  id: u32,
) -> Result<AsyncBlock<Inconvertible>> {
  AsyncBlockBuilder::with(async { Ok(Inconvertible) })
    .with_dispose(dispose(id, String::new()))
    .build(env)
}
