use std::{
  marker::PhantomData,
  mem::ManuallyDrop,
  thread::{self, ThreadId},
};

use crate::{sys, Error, Result, Status};

/// A resolver that can be moved to another thread, for example inside a future that your own
/// runtime polls, and called back on the JavaScript thread that made it.
///
/// The resolver does not have to be `Send`, because only the thread that called
/// [`SendableResolver::new`] calls or drops it. On any other thread, [`SendableResolver::resolve`]
/// returns an error and dropping leaks the resolver, even if the resolver is `Send`.
pub struct SendableResolver<
  Data: 'static + Send,
  R: 'static + FnOnce(sys::napi_env, Data) -> Result<sys::napi_value>,
> {
  inner: ManuallyDrop<R>,
  owner: ThreadId,
  _data: PhantomData<Data>,
}

// SAFETY: `resolve` and `drop` call or drop `inner` on `owner`, the thread it was made on, only.
unsafe impl<Data: 'static + Send, R: 'static + FnOnce(sys::napi_env, Data) -> Result<sys::napi_value>>
  Send for SendableResolver<Data, R>
{
}

impl<Data: 'static + Send, R: 'static + FnOnce(sys::napi_env, Data) -> Result<sys::napi_value>>
  SendableResolver<Data, R>
{
  pub fn new(inner: R) -> Self {
    Self {
      inner: ManuallyDrop::new(inner),
      owner: thread::current().id(),
      _data: PhantomData,
    }
  }

  pub fn resolve(self, env: sys::napi_env, data: Data) -> Result<sys::napi_value> {
    if thread::current().id() != self.owner {
      return Err(Error::new(
        Status::GenericFailure,
        "SendableResolver must be resolved on the thread that created it",
      ));
    }
    let mut this = ManuallyDrop::new(self);
    // SAFETY: `this` is never dropped, so `inner` is taken once.
    let inner = unsafe { ManuallyDrop::take(&mut this.inner) };
    inner(env, data)
  }
}

impl<Data: 'static + Send, R: 'static + FnOnce(sys::napi_env, Data) -> Result<sys::napi_value>> Drop
  for SendableResolver<Data, R>
{
  fn drop(&mut self) {
    if thread::current().id() == self.owner {
      // SAFETY: `resolve` skips this `drop`, so `inner` is still here.
      unsafe { ManuallyDrop::drop(&mut self.inner) };
    }
  }
}

#[cfg(test)]
mod tests {
  use std::{ptr, rc::Rc, thread};

  use super::*;

  fn resolver(
    rc: Rc<i32>,
  ) -> SendableResolver<i32, impl FnOnce(sys::napi_env, i32) -> Result<sys::napi_value>> {
    SendableResolver::new(move |_env, data| {
      assert_eq!(*rc, data);
      Ok(ptr::null_mut())
    })
  }

  #[test]
  fn comes_back_to_its_thread() {
    let rc = Rc::new(42);
    let resolver = resolver(rc.clone());
    let resolver = thread::spawn(move || resolver).join().unwrap();
    assert!(resolver.resolve(ptr::null_mut(), 42).unwrap().is_null());
    assert_eq!(Rc::strong_count(&rc), 1);
  }

  #[test]
  fn dropped_on_its_thread() {
    let rc = Rc::new(42);
    drop(resolver(rc.clone()));
    assert_eq!(Rc::strong_count(&rc), 1);
  }

  #[test]
  fn another_thread_neither_drops_nor_calls_it() {
    let rc = Rc::new(42);
    let dropped = resolver(rc.clone());
    let resolved = resolver(rc.clone());
    let refused = thread::spawn(move || {
      drop(dropped);
      resolved.resolve(ptr::null_mut(), 42).is_err()
    });
    assert!(refused.join().unwrap());
    assert_eq!(Rc::strong_count(&rc), 3);
  }
}
