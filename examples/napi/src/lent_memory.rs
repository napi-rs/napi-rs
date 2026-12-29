//! JavaScript passes memory that this addon lent it back to Rust, and Rust still views it when the
//! env is torn down (a worker exits), or after JavaScript transferred it. Node runs the finalizer
//! of the memory then, whether Rust holds a reference or not: it must not free the memory under
//! the view.
//!
//! The test loads the addon itself, so these exports are not in the typings.

use std::mem::ManuallyDrop;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use napi::bindgen_prelude::*;

/// Large enough that allocators get it from the system, and give it back when it is freed: then a
/// read of freed memory crashes. Where it doesn't, the bytes are compared.
const LEN: usize = 40 * 1024 * 1024;
const BYTE: u8 = b'n';

/// Gives up on a view that is never read, so that a failure is a wrong count and not a hang.
const DEADLINE: Duration = Duration::from_secs(30);

/// A view on another thread than the JavaScript one is in use.
static VIEWED: AtomicBool = AtomicBool::new(false);
static ENV_GONE: AtomicBool = AtomicBool::new(false);
static READ: AtomicU32 = AtomicU32::new(0);
static INTACT: AtomicU32 = AtomicU32::new(0);
/// How often the callback of `with_external_data` ran.
static NOTIFIED: AtomicU32 = AtomicU32::new(0);

fn read<T>(view: &[T]) {
  // SAFETY: `T` is `u8` or `u32`.
  let bytes = unsafe { std::slice::from_raw_parts(view.as_ptr().cast::<u8>(), size_of_val(view)) };
  if !bytes.is_empty() && bytes.iter().all(|byte| *byte == BYTE) {
    INTACT.fetch_add(1, Ordering::SeqCst);
  }
  READ.fetch_add(1, Ordering::SeqCst);
}

/// Reads `view` once the env is gone. If that takes too long, `view` isn't read, and the count shows
/// it.
fn read_after_env(view: &[u8]) {
  VIEWED.store(true, Ordering::SeqCst);
  let deadline = Instant::now() + DEADLINE;
  while !ENV_GONE.load(Ordering::SeqCst) {
    if Instant::now() >= deadline {
      return;
    }
    thread::sleep(Duration::from_millis(1));
  }
  read(view);
}

/// Lends memory as `kind`.
#[napi(skip_typescript)]
pub fn lent_memory_lend<'env>(env: &'env Env, kind: String) -> Result<Unknown<'env>> {
  let bytes = vec![BYTE; LEN];
  let words = || vec![u32::from_ne_bytes([BYTE; 4]); LEN / 4];
  match kind.as_str() {
    "Buffer" => Buffer::from(bytes).into_unknown(env),
    "BufferSlice" => BufferSlice::from_data(env, bytes)?.into_unknown(env),
    "ArrayBuffer" => ArrayBuffer::from_data(env, bytes)?.into_unknown(env),
    "Uint8Array" => Uint8Array::new(bytes).into_unknown(env),
    "Uint8Array from_string" => {
      Uint8Array::from_string(String::from_utf8(bytes).unwrap()).into_unknown(env)
    }
    "Uint8Array with_external_data" => {
      let mut bytes = ManuallyDrop::new(bytes);
      unsafe {
        Uint8Array::with_external_data(bytes.as_mut_ptr(), LEN, |data, len| {
          NOTIFIED.fetch_add(1, Ordering::SeqCst);
          drop(Vec::from_raw_parts(data, len, len));
        })
      }
      .into_unknown(env)
    }
    "Uint8ClampedSlice" => Uint8ClampedSlice::from_data(env, bytes)?.into_unknown(env),
    "Uint32Array" => Uint32Array::new(words()).into_unknown(env),
    "Uint32ArraySlice" => Uint32ArraySlice::from_data(env, words())?.into_unknown(env),
    _ => Err(Error::from_reason(format!("Unknown kind {kind}"))),
  }
}

/// A view that is read when JavaScript drops it, at the latest when the env is torn down.
pub enum LentMemoryView {
  Bytes(Buffer),
  Words(Uint32Array),
}

impl Drop for LentMemoryView {
  fn drop(&mut self) {
    match self {
      Self::Bytes(view) => read(view),
      Self::Words(view) => read(view),
    }
  }
}

#[napi(skip_typescript)]
pub fn lent_memory_view(view: Buffer) -> External<LentMemoryView> {
  External::new(LentMemoryView::Bytes(view))
}

#[napi(skip_typescript)]
pub fn lent_memory_view_words(view: Uint32Array) -> External<LentMemoryView> {
  External::new(LentMemoryView::Words(view))
}

#[napi(skip_typescript)]
pub fn lent_memory_view_on_thread(view: Buffer) {
  thread::spawn(move || read_after_env(&view));
}

// Doesn't yield, so the teardown can't cancel it.
#[napi(skip_typescript)]
pub async fn lent_memory_view_async(view: Buffer) {
  read_after_env(&view);
}

#[napi(skip_typescript)]
pub async fn lent_memory_view_async_slice(view: &[u8]) {
  read_after_env(view);
}

#[napi(skip_typescript)]
pub fn lent_memory_is_viewed() -> bool {
  VIEWED.load(Ordering::SeqCst)
}

/// Call it once the env of the view is gone. Returns how many views were read, how many of them
/// had the lent bytes, and how often the callback of `with_external_data` ran.
#[napi(skip_typescript)]
pub fn lent_memory_finish() -> Vec<u32> {
  ENV_GONE.store(true, Ordering::SeqCst);
  let deadline = Instant::now() + DEADLINE;
  while READ.load(Ordering::SeqCst) == 0 && Instant::now() < deadline {
    thread::sleep(Duration::from_millis(1));
  }
  [&READ, &INTACT, &NOTIFIED]
    .map(|count| count.load(Ordering::SeqCst))
    .into()
}
