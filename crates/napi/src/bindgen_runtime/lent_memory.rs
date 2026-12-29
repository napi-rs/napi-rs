//! Keeps a Rust allocation that is lent to JavaScript alive while Rust still views it.
//!
//! `Buffer`, the typed arrays and the `from_data` slices give their `Vec` to JavaScript without a
//! copy: the JavaScript value points at the allocation, and its finalizer frees it. When JavaScript
//! passes such a value back, an owned `Buffer` or typed array (or a `&[T]` argument of an
//! `async fn`) views that same allocation.
//!
//! The `napi_ref` those hold on the JavaScript value is not enough to keep the bytes. At env
//! teardown (a worker exits) Node runs the finalizer of every external buffer, referenced or not,
//! and does it before the finalizers of class instances, and without waiting for native threads.
//! `ArrayBuffer.prototype.transfer()` also moves the allocation to another JavaScript value, which
//! the reference doesn't hold.
//!
//! So each view takes a [`LentShare`] of the allocation, and the finalizer hands the allocation over
//! to the shares that are left ([`finalize`]): the last one frees it, on any thread.
//!
//! Only memory that this addon lent through [`lend`] is known here. The `from_external` constructors
//! don't use it: their callback takes the `Env` and may borrow, so it can't run later.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::ffi::c_void;
use std::mem::ManuallyDrop;
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, ThreadId};

thread_local! {
  /// The allocations lent on this thread whose finalizer has not run yet, by their start address.
  ///
  /// Per thread, because an external buffer stays in the env that made it: it is lent, passed back
  /// and finalized on that env's JavaScript thread.
  static LENT: RefCell<BTreeMap<usize, Lent>> = const { RefCell::new(BTreeMap::new()) };
}

struct Lent {
  /// The address after the last lent byte.
  end: usize,
  /// Made for the first view that Rust takes back: most lent memory never comes back.
  share: Option<LentShare>,
}

/// A share in a lent allocation. While one is alive, the allocation is not freed.
///
/// Empty until the finalizer runs, which then puts the owner of the allocation in it. Dropping the
/// last share drops that owner.
#[derive(Clone, Default)]
pub(crate) struct LentShare(Arc<Mutex<Option<Box<dyn Send>>>>);

/// Records that JavaScript now holds the `byte_length` bytes at `data`.
///
/// Call it once the external value exists, with [`finalize`] in its finalizer.
pub(crate) fn lend(data: *const c_void, byte_length: usize) {
  if byte_length == 0 {
    return;
  }
  let start = data as usize;
  let lent = Lent {
    end: start + byte_length,
    share: None,
  };
  let _ = LENT.try_with(|all| all.borrow_mut().insert(start, lent));
}

/// A share in the lent allocation that `data` points into (JavaScript may pass back a part of it),
/// or `None` when this thread lent no such memory.
#[inline]
pub(crate) fn share(data: *const c_void) -> Option<LentShare> {
  LENT
    .try_with(|all| {
      let mut all = all.borrow_mut();
      if all.is_empty() {
        return None;
      }
      let address = data as usize;
      let (_, lent) = all.range_mut(..=address).next_back()?;
      (address < lent.end).then(|| lent.share.get_or_insert_with(LentShare::default).clone())
    })
    .ok()
    .flatten()
}

/// The end of the finalizer of an external value over the memory at `data`: drops `owner`, which
/// frees that memory, now or with the last [`LentShare`].
pub(crate) fn finalize<T: Send + 'static>(data: *const c_void, owner: T) {
  let share = LENT
    .try_with(|all| all.borrow_mut().remove(&(data as usize)))
    .ok()
    .flatten()
    .and_then(|lent| lent.share);
  let Some(share) = share else {
    return drop(owner);
  };
  // `share` may be the last one by now. Then `owner` drops here, with it.
  *share.0.lock().unwrap_or_else(PoisonError::into_inner) = Some(Box::new(owner));
}

/// An owner that may only drop on the thread it was made on. Dropped on another one, it leaks.
pub(crate) struct DropOnThisThread<T> {
  owner: ManuallyDrop<T>,
  thread: ThreadId,
}

impl<T> DropOnThisThread<T> {
  pub(crate) fn new(owner: T) -> Self {
    Self {
      owner: ManuallyDrop::new(owner),
      thread: thread::current().id(),
    }
  }
}

// SAFETY: `owner` is not accessible, and it is dropped only on the thread it comes from.
unsafe impl<T> Send for DropOnThisThread<T> {}

impl<T> Drop for DropOnThisThread<T> {
  fn drop(&mut self) {
    if self.thread == thread::current().id() {
      // SAFETY: dropped once, here.
      unsafe { ManuallyDrop::drop(&mut self.owner) };
    }
  }
}

#[cfg(test)]
mod tests {
  use std::sync::atomic::{AtomicU32, Ordering};

  use super::*;

  /// Frees its bytes like the owners that the finalizers pass, and counts it.
  struct Owner {
    bytes: Vec<u8>,
    dropped: Arc<AtomicU32>,
  }

  impl Drop for Owner {
    fn drop(&mut self) {
      self.dropped.fetch_add(1, Ordering::SeqCst);
    }
  }

  fn lend_bytes(len: usize) -> (*const c_void, Owner, Arc<AtomicU32>) {
    let bytes = vec![7; len];
    let data = bytes.as_ptr().cast();
    lend(data, len);
    let dropped = Arc::new(AtomicU32::new(0));
    let owner = Owner {
      bytes,
      dropped: dropped.clone(),
    };
    (data, owner, dropped)
  }

  fn at(data: *const c_void, offset: usize) -> *const c_void {
    data.cast::<u8>().wrapping_add(offset).cast()
  }

  fn lent_count() -> usize {
    LENT.with(|all| all.borrow().len())
  }

  #[test]
  fn memory_without_a_share_is_freed_by_the_finalizer() {
    let (data, owner, dropped) = lend_bytes(8);
    finalize(data, owner);
    assert_eq!(dropped.load(Ordering::SeqCst), 1);

    // Nor does a share keep it that was dropped before.
    let (data, owner, dropped) = lend_bytes(8);
    drop(share(data).unwrap());
    finalize(data, owner);
    assert_eq!(dropped.load(Ordering::SeqCst), 1);
    assert_eq!(lent_count(), 0);
  }

  #[test]
  fn memory_is_freed_with_its_last_share() {
    let (data, owner, dropped) = lend_bytes(8);
    let first = share(data).unwrap();
    let second = share(at(data, 7)).unwrap();
    finalize(data, owner);
    assert_eq!(lent_count(), 0);
    drop(first);
    assert_eq!(dropped.load(Ordering::SeqCst), 0);
    drop(second);
    assert_eq!(dropped.load(Ordering::SeqCst), 1);
  }

  #[test]
  fn the_last_share_can_drop_on_another_thread() {
    let (data, owner, dropped) = lend_bytes(8);
    let share = share(data).unwrap();
    let address = data as usize;
    finalize(data, owner);
    thread::spawn(move || {
      let bytes = unsafe { std::slice::from_raw_parts(address as *const u8, 8) };
      assert_eq!(bytes, [7; 8]);
      drop(share);
    })
    .join()
    .unwrap();
    assert_eq!(dropped.load(Ordering::SeqCst), 1);
  }

  #[test]
  fn only_addresses_in_lent_memory_have_a_share() {
    assert!(share([1u8].as_ptr().cast()).is_none());
    let (data, mut owner, _) = lend_bytes(8);
    assert!(share(at(data, 0)).is_some());
    assert!(share(at(data, 7)).is_some());
    assert!(share(at(data, 8)).is_none());
    assert!(share(at(data, 0).wrapping_byte_sub(1)).is_none());
    // Another thread doesn't know it.
    let address = data as usize;
    assert!(
      thread::spawn(move || share(address as *const c_void).is_none())
        .join()
        .unwrap()
    );
    owner.bytes[0] = 8;
    finalize(data, owner);
    assert!(share(data).is_none());
  }

  #[test]
  fn empty_memory_is_not_recorded() {
    lend(std::ptr::dangling(), 0);
    assert_eq!(lent_count(), 0);
  }

  #[test]
  fn an_owner_bound_to_its_thread_never_drops_on_another() {
    let (data, owner, dropped) = lend_bytes(8);
    let kept = share(data).unwrap();
    finalize(data, DropOnThisThread::new(owner));
    drop(kept);
    assert_eq!(dropped.load(Ordering::SeqCst), 1);

    let (data, owner, dropped) = lend_bytes(8);
    let kept = share(data).unwrap();
    finalize(data, DropOnThisThread::new(owner));
    thread::spawn(move || drop(kept)).join().unwrap();
    assert_eq!(dropped.load(Ordering::SeqCst), 0);
  }
}
