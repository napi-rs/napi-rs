use std::cell::RefCell;
use std::sync::{
  atomic::{AtomicU32, Ordering},
  Arc,
};

use napi::bindgen_prelude::*;

#[napi]
fn get_buffer() -> Buffer {
  String::from("Hello world").as_bytes().into()
}

#[napi]
fn get_buffer_slice(env: &Env) -> Result<BufferSlice<'_>> {
  BufferSlice::from_data(env, String::from("Hello world").as_bytes().to_vec())
}

#[napi(ts_args_type = "buf: Buffer", ts_return_type = "Buffer")]
fn append_buffer(buf: Buffer) -> Buffer {
  let mut buf = Vec::<u8>::from(buf);
  buf.push(b'!');
  buf.into()
}

#[napi(object)]
pub struct BufferOverrideObject {
  #[napi(ts_type = "Buffer")]
  pub value: Buffer,
}

#[napi(
  ts_generic_types = "T extends Buffer",
  ts_args_type = "value: T",
  ts_return_type = "T"
)]
fn buffer_generic_constraint(value: Buffer) -> Buffer {
  value
}

#[napi(
  ts_generic_types = "Buffer",
  ts_args_type = "value: Buffer",
  ts_return_type = "Buffer"
)]
fn buffer_generic_shadow(value: Buffer) -> Buffer {
  value
}

#[napi(
  ts_generic_types = "T extends Record<string, unknown>",
  ts_args_type = r#"value: {
    Buffer(): "line\nnext"
    mapped: { [Buffer in keyof T]: T[Buffer] }
    external: Buffer
  }, external: Buffer"#,
  ts_return_type = r#""line\nnext" | `template\n${Buffer extends Uint8Array ? "buffer" : "other"}`"#
)]
fn buffer_complex_override(_value: Object, _external: Buffer) -> String {
  "line\nnext".to_owned()
}

#[napi(
  ts_args_type = "{ Buffer }: { Buffer: string }, value: Buffer",
  ts_return_type = "Buffer"
)]
fn buffer_destructure_binding(_value: Object, value: Buffer) -> Buffer {
  value
}

#[napi(ts_type = "(Buffer: unknown): asserts Buffer is string")]
fn buffer_assertion_target(_value: Unknown) {}

#[napi(ts_args_type = "Buffer: unknown", ts_return_type = "typeof Buffer")]
fn buffer_value_binding(value: Unknown) -> Unknown {
  value
}

#[napi]
fn get_empty_buffer() -> Buffer {
  vec![].into()
}

#[napi]
pub fn create_external_buffer_slice(env: &Env) -> Result<BufferSlice<'_>> {
  let mut data = String::from("Hello world").as_bytes().to_vec();
  let data_ptr = data.as_mut_ptr();
  let len = data.len();
  // Mock the ffi data that not managed by Rust
  std::mem::forget(data);
  unsafe {
    BufferSlice::from_external(env, data_ptr, len, data_ptr, move |_, ptr| {
      std::mem::drop(Vec::from_raw_parts(ptr, len, len));
    })
  }
}

#[napi]
pub fn create_buffer_slice_from_copied_data(env: &Env) -> Result<BufferSlice<'_>> {
  BufferSlice::copy_from(env, String::from("Hello world").as_bytes())
}

// Regression coverage for `BufferSlice::inner` pointing at the `napi_value`
// out-param instead of the buffer's data. See
// `crates/napi/src/bindgen_runtime/js_values/buffer.rs`: every constructor used
// to build `inner` from `buf`, so `Deref`/`DerefMut` addressed the V8 handle
// slot (native) or the emnapi handle id (wasm) rather than the bytes.
// `FromNapiValue` was already correct, so nothing reading an argument noticed.

const BUFFER_SLICE_PROBE: &[u8] = b"Hello world";

/// What Rust reads back through `Deref` from a freshly built `BufferSlice`.
///
/// Correct on every target and every construction path, including the
/// `napi_create_buffer_copy` fallback that Electron and threadless wasm take.
fn buffer_slice_read_back(slice: &BufferSlice<'_>) -> String {
  String::from_utf8_lossy(slice.as_ref()).into_owned()
}

/// Lowercases the first byte through `DerefMut` so JS can observe the write
/// (`Hello world` becomes `hello world`).
///
/// Only meaningful where the buffer is genuinely zero-copy. On the
/// `napi_create_buffer_copy` fallback the bytes belong to the engine and, under
/// emnapi, the wasm-side pointer is a one-way JS-to-wasm mirror, so writes are
/// dropped - the long-standing "modifications may be lost" caveat on
/// `from_external`. That fallback is taken on native only when the engine
/// refuses external buffers (Electron), and on wasm only where the linear
/// memory is not shared, so the JS assertion on this write runs everywhere
/// except the threadless wasm lane.
fn buffer_slice_mutate(mut slice: BufferSlice<'_>) -> BufferSlice<'_> {
  if let Some(first) = slice.first_mut() {
    *first = first.to_ascii_lowercase();
  }
  slice
}

fn buffer_slice_from_external(env: &Env) -> Result<BufferSlice<'_>> {
  let mut data = BUFFER_SLICE_PROBE.to_vec();
  let data_ptr = data.as_mut_ptr();
  let len = data.len();
  // Mock the ffi data that is not managed by Rust, like `create_external_buffer_slice`.
  std::mem::forget(data);
  unsafe {
    BufferSlice::from_external(env, data_ptr, len, data_ptr, move |_, ptr| {
      std::mem::drop(Vec::from_raw_parts(ptr, len, len));
    })
  }
}

#[napi]
pub fn buffer_slice_from_data_read_back(env: &Env) -> Result<String> {
  Ok(buffer_slice_read_back(&BufferSlice::from_data(
    env,
    BUFFER_SLICE_PROBE.to_vec(),
  )?))
}

#[napi]
pub fn buffer_slice_from_external_read_back(env: &Env) -> Result<String> {
  Ok(buffer_slice_read_back(&buffer_slice_from_external(env)?))
}

#[napi]
pub fn buffer_slice_copy_from_read_back(env: &Env) -> Result<String> {
  Ok(buffer_slice_read_back(&BufferSlice::copy_from(
    env,
    BUFFER_SLICE_PROBE,
  )?))
}

#[napi]
pub fn buffer_slice_from_data_mutated(env: &Env) -> Result<BufferSlice<'_>> {
  Ok(buffer_slice_mutate(BufferSlice::from_data(
    env,
    BUFFER_SLICE_PROBE.to_vec(),
  )?))
}

#[napi]
pub fn buffer_slice_from_external_mutated(env: &Env) -> Result<BufferSlice<'_>> {
  Ok(buffer_slice_mutate(buffer_slice_from_external(env)?))
}

#[napi]
pub fn buffer_slice_copy_from_mutated(env: &Env) -> Result<BufferSlice<'_>> {
  Ok(buffer_slice_mutate(BufferSlice::copy_from(
    env,
    BUFFER_SLICE_PROBE,
  )?))
}

#[napi]
pub fn create_buffer_slice_of_size(env: &Env, kind: String, size: u32) -> Result<BufferSlice<'_>> {
  let len = size as usize;
  let data = vec![0x5au8; len];
  match kind.as_str() {
    "copy_from" => BufferSlice::copy_from(env, &data),
    "from_data" => BufferSlice::from_data(env, data),
    "from_external" => {
      let mut data = data;
      let ptr = data.as_mut_ptr();
      std::mem::forget(data);
      unsafe {
        BufferSlice::from_external(env, ptr, len, ptr, move |_, ptr| {
          std::mem::drop(Vec::from_raw_parts(ptr, len, len));
        })
      }
    }
    _ => Err(Error::new(
      Status::InvalidArg,
      format!("Unknown kind: {kind}"),
    )),
  }
}

#[napi]
fn get_empty_typed_array() -> Uint8Array {
  vec![].into()
}

#[napi]
fn convert_u32_array(input: Uint32Array) -> Vec<u32> {
  input.to_vec()
}

// `Either` tries `Uint16Array` first, so a Float64Array goes through a failed
// `Uint16Array` conversion before the `Float64Array` one succeeds.
#[napi]
fn either_uint16_or_float64_array(input: Either<Uint16Array, Float64Array>) -> String {
  match input {
    Either::A(input) => format!("Uint16Array {:?}", input.as_ref()),
    Either::B(input) => format!("Float64Array {:?}", input.as_ref()),
  }
}

#[napi]
fn create_external_typed_array() -> Uint32Array {
  Uint32Array::new(vec![1, 2, 3, 4, 5])
}

static EXTERNAL_TYPED_ARRAYS_RELEASED: AtomicU32 = AtomicU32::new(0);

/// Converts an external `Uint8Array` by value or through `&mut`. With `exception_pending`
/// the conversion fails.
#[napi(ts_return_type = "Uint8Array")]
fn convert_external_typed_array(
  env: &Env,
  length: u32,
  by_mut_ref: bool,
  exception_pending: bool,
) -> Result<Unknown<'_>> {
  let data: &mut [u8] = Box::leak(vec![7; length as usize].into_boxed_slice());
  let mut array = unsafe {
    Uint8Array::with_external_data(data.as_mut_ptr(), data.len(), |data, length| {
      drop(Box::from_raw(std::ptr::slice_from_raw_parts_mut(
        data, length,
      )));
      EXTERNAL_TYPED_ARRAYS_RELEASED.fetch_add(1, Ordering::Relaxed);
    })
  };
  if exception_pending {
    env.throw_error("already pending", None)?;
  }
  if by_mut_ref {
    (&mut array).into_unknown(env)
  } else {
    array.into_unknown(env)
  }
}

/// Too long for any runtime, so the conversion always fails.
#[napi(ts_return_type = "Uint8Array")]
fn convert_oversized_external_typed_array(env: &Env, by_mut_ref: bool) -> Result<Unknown<'_>> {
  let data = Box::into_raw(Box::new(7u8));
  let mut array = unsafe {
    Uint8Array::with_external_data(data, usize::MAX, |data, _| {
      drop(Box::from_raw(data));
      EXTERNAL_TYPED_ARRAYS_RELEASED.fetch_add(1, Ordering::Relaxed);
    })
  };
  if by_mut_ref {
    (&mut array).into_unknown(env)
  } else {
    array.into_unknown(env)
  }
}

/// Creates a `Buffer` or an `ArrayBuffer` over external bytes. The runtime refuses them, because
/// an exception is pending or because the length is too long for any runtime.
#[napi]
fn refuse_borrowed_bytes(env: &Env, as_array_buffer: bool, oversized: bool) -> Result<()> {
  let length = if oversized {
    usize::MAX
  } else {
    env.throw_error("already pending", None)?;
    1
  };
  let data = Box::into_raw(Box::new(7u8));
  let release = |_, data| unsafe {
    drop(Box::from_raw(data));
    EXTERNAL_TYPED_ARRAYS_RELEASED.fetch_add(1, Ordering::Relaxed);
  };
  unsafe {
    if as_array_buffer {
      ArrayBuffer::from_external(env, data, length, data, release).map(drop)
    } else {
      BufferSlice::from_external(env, data, length, data, release).map(drop)
    }
  }
}

/// Converts a `Vec` to a JS `Buffer` while an exception is pending, so that it fails.
#[napi]
fn refuse_owned_bytes(env: &Env, length: u32, as_slice: bool) -> Result<()> {
  let data = vec![7; length as usize];
  env.throw_error("already pending", None)?;
  if as_slice {
    BufferSlice::from_data(env, data).map(drop)
  } else {
    Buffer::from(data).into_unknown(env).map(drop)
  }
}

#[napi]
fn external_typed_arrays_released() -> u32 {
  EXTERNAL_TYPED_ARRAYS_RELEASED.load(Ordering::Relaxed)
}

#[napi]
fn mutate_typed_array(mut input: Float32Array) {
  for item in unsafe { input.as_mut() } {
    *item *= 2.0;
  }
}

#[napi]
fn deref_uint8_array(a: Uint8Array, b: Uint8ClampedArray) -> u32 {
  (a.len() + b.len()) as u32
}

#[napi]
async fn buffer_pass_through(buf: Buffer) -> Result<Buffer> {
  Ok(buf)
}

#[napi]
fn buffer_with_async_block(env: &Env, buf: Arc<Buffer>) -> Result<AsyncBlock<u32>> {
  let buf_to_dispose = buf.clone();
  AsyncBlockBuilder::with(async move { Ok(buf.len() as u32) })
    .with_dispose(move |_| {
      drop(buf_to_dispose);
      Ok(())
    })
    .build(env)
}

#[napi]
async fn array_buffer_pass_through(buf: Uint8Array) -> Result<Uint8Array> {
  Ok(buf)
}

// Repro for napi-rs#3357: unlike `*_pass_through`, these CONSUME the buffer, so the
// `Buffer`/`Uint8Array` is dropped inside the future on a tokio worker thread (a non-JS
// thread). When the owning isolate differs from the single global CUSTOM_GC_TSFN owner,
// the cross-thread drop is routed to the wrong isolate => cross-isolate napi_reference_unref.
#[napi]
async fn buffer_len_async(buf: Buffer) -> Result<u32> {
  Ok(buf.len() as u32)
}

#[napi]
async fn array_buffer_len_async(buf: Uint8Array) -> Result<u32> {
  Ok(buf.len() as u32)
}

// Same-thread post-teardown Drop coverage for napi-rs#3357 (must_fix #1): a JS-origin Buffer
// stashed in a Rust thread_local on the OWNER JS thread drops at worker thread-exit, AFTER the
// env teardown that sets the per-handle `aborted` flag. The fixed Drop must no-op (not UAF).
thread_local! {
  static STASHED_BUFFERS: RefCell<Vec<Buffer>> = const { RefCell::new(Vec::new()) };
}

#[napi]
fn stash_buffer_in_thread_local(buf: Buffer) {
  STASHED_BUFFERS.with(|c| c.borrow_mut().push(buf));
}

thread_local! {
  static STASHED_TYPED_ARRAYS: RefCell<Vec<Uint8Array>> = const { RefCell::new(Vec::new()) };
}

#[napi]
fn stash_typed_array_in_thread_local(buf: Uint8Array) {
  STASHED_TYPED_ARRAYS.with(|c| c.borrow_mut().push(buf));
}

#[napi]
fn accept_slice(fixture: &[u8]) -> usize {
  fixture.len()
}

#[napi]
fn accept_arraybuffer(fixture: ArrayBuffer) -> Result<usize> {
  Ok(fixture.len())
}

#[napi]
fn create_arraybuffer(env: &Env) -> Result<ArrayBuffer<'_>> {
  let buf = ArrayBuffer::from_data(env, vec![1, 2, 3, 4])?;
  Ok(buf)
}

#[napi]
fn u8_array_to_array(input: &[u8]) -> Vec<u8> {
  input.to_vec()
}

#[napi]
fn i8_array_to_array(input: &[i8]) -> Vec<i8> {
  input.to_vec()
}

#[napi]
fn u16_array_to_array(input: &[u16]) -> Vec<u16> {
  input.to_vec()
}

#[napi]
fn i16_array_to_array(input: &[i16]) -> Vec<i16> {
  input.to_vec()
}

#[napi]
fn u32_array_to_array(input: &[u32]) -> Vec<u32> {
  input.to_vec()
}

#[napi]
fn i32_array_to_array(input: &[i32]) -> Vec<i32> {
  input.to_vec()
}

#[napi]
fn f32_array_to_array(input: &[f32]) -> Vec<f32> {
  input.to_vec()
}

#[napi]
fn f64_array_to_array(input: &[f64]) -> Vec<f64> {
  input.to_vec()
}

#[napi]
fn u64_array_to_array(input: &[u64]) -> Vec<u64> {
  input.to_vec()
}

#[napi]
fn i64_array_to_array(input: &[i64]) -> Vec<i64> {
  input.to_vec()
}

#[napi]
fn accept_uint8_clamped_slice(input: Uint8ClampedSlice) -> usize {
  input.len()
}

#[napi]
fn accept_uint8_clamped_slice_and_buffer_slice(a: BufferSlice, b: Uint8ClampedSlice) -> usize {
  a.len() + b.len()
}

/// Takes a `*ArraySlice` argument (the `acceptSlice` `&[u8]` argument goes
/// through a different `FromNapiValue` impl).
#[napi]
fn accept_uint8_array_slice(input: Uint8ArraySlice) -> usize {
  input.len()
}

/// `Option<&[u8]>` converts through `FromNapiValue for &[u8]`.
#[napi]
fn accept_optional_u8_slice(input: Option<&[u8]>) -> Option<u32> {
  input.map(|input| input.len() as u32)
}

struct AsyncBuffer {
  buf: Buffer,
}

#[napi]
impl Task for AsyncBuffer {
  type Output = u32;
  type JsValue = u32;

  fn compute(&mut self) -> Result<Self::Output> {
    Ok(self.buf.iter().fold(0u32, |a, b| a + *b as u32))
  }

  fn resolve(&mut self, _env: Env, output: Self::Output) -> Result<Self::JsValue> {
    Ok(output)
  }
}

#[napi]
fn async_reduce_buffer(buf: Buffer) -> Result<AsyncTask<AsyncBuffer>> {
  Ok(AsyncTask::new(AsyncBuffer { buf }))
}

#[napi]
fn async_buffer_to_array(buf: ArrayBuffer) -> Result<Vec<u8>> {
  Ok(buf.to_vec())
}

#[napi]
async fn u_init8_array_from_string() -> Uint8Array {
  Uint8Array::from_string("Hello world".to_owned())
}

struct AsyncReader {}

struct OutputBuffer {}

impl OutputBuffer {
  fn into_buffer_slice(self, env: &Env) -> Result<BufferSlice<'_>> {
    BufferSlice::from_data(env, String::from("Hello world"))
  }
}

#[napi]
impl Task for AsyncReader {
  type Output = OutputBuffer;
  type JsValue = Buffer;

  fn compute(&mut self) -> Result<Self::Output> {
    Ok(OutputBuffer {})
  }

  fn resolve(&mut self, env: Env, output: Self::Output) -> Result<Self::JsValue> {
    output
      .into_buffer_slice(&env)
      .and_then(|slice| slice.into_buffer(&env))
  }
}

#[napi(constructor)]
pub struct Reader {}

#[napi]
impl Reader {
  #[napi]
  pub fn read<'env>(&'env self, env: &'env Env) -> Result<BufferSlice<'env>> {
    let output = AsyncReader {}.compute()?;
    output.into_buffer_slice(env)
  }
}

#[napi]
pub fn create_uint8_clamped_array_from_data(env: &Env) -> Result<Uint8ClampedSlice<'_>> {
  Uint8ClampedSlice::from_data(env, b"Hello world")
}

/// Sets `this.clamped` to `input` and returns it. `assign_to_this` ties the
/// slice it returns to `This`, not to `input`, so it can be returned here.
#[napi]
pub fn assign_uint8_clamped_slice_to_this<'this>(
  this: This<'this>,
  input: Uint8ClampedSlice,
) -> Result<Uint8ClampedSlice<'this>> {
  input.assign_to_this(this, "clamped")
}

#[napi]
pub fn create_uint8_clamped_array_from_external(env: &Env) -> Result<Uint8ClampedSlice<'_>> {
  let mut data = b"Hello world".to_vec();
  let data_ptr = data.as_mut_ptr();
  let len = data.len();
  std::mem::forget(data);
  unsafe {
    Uint8ClampedSlice::from_external(env, data_ptr, len, data_ptr, move |_, ptr| {
      // Overwrite before freeing so a stale slice can never observe the
      // original bytes, no matter how the allocator recycles the chunk.
      let mut source = Vec::from_raw_parts(ptr, len, len);
      source.fill(0xFF);
    })
  }
}

#[napi]
pub fn array_buffer_from_data(env: &Env) -> Result<ArrayBuffer<'_>> {
  ArrayBuffer::from_data(env, b"Hello world")
}

#[napi]
pub fn array_buffer_from_external(env: &Env) -> Result<ArrayBuffer<'_>> {
  let mut data = b"Hello world from external".to_vec();
  let data_ptr = data.as_mut_ptr();
  let len = data.len();
  std::mem::forget(data);
  unsafe {
    ArrayBuffer::from_external(env, data_ptr, len, data_ptr, move |_, ptr| {
      // See create_uint8_clamped_array_from_external.
      let mut source = Vec::from_raw_parts(ptr, len, len);
      source.fill(0xFF);
    })
  }
}

#[napi]
pub fn uint8_array_from_data(env: &Env) -> Result<Uint8ArraySlice<'_>> {
  Uint8ArraySlice::from_data(env, b"Hello world")
}

#[napi]
pub fn uint8_array_from_external(env: &Env) -> Result<Uint8ArraySlice<'_>> {
  let mut data = b"Hello world".to_vec();
  let data_ptr = data.as_mut_ptr();
  let len = data.len();
  std::mem::forget(data);
  unsafe {
    Uint8ArraySlice::from_external(env, data_ptr, len, data_ptr, move |_, ptr| {
      // See create_uint8_clamped_array_from_external.
      let mut source = Vec::from_raw_parts(ptr, len, len);
      source.fill(0xFF);
    })
  }
}

#[napi]
pub fn create_i32_array_from_external(env: &Env) -> Result<Int32ArraySlice<'_>> {
  let mut data = vec![-1, -2, 30000, -40, 5];
  unsafe {
    Int32ArraySlice::from_external(env, data.as_mut_ptr(), data.len(), data, |_, d| {
      drop(d);
    })
  }
}

#[napi]
pub fn accept_untyped_typed_array(input: TypedArray) -> usize {
  input.arraybuffer.len()
}

#[napi]
pub fn accept_untyped_typed_array_bytes(input: TypedArray) -> Vec<u8> {
  input.arraybuffer.to_vec()
}

// Regression coverage for the `napi_no_external_buffers_allowed` fallback in
// the `from_external` constructors (`ArrayBuffer`, `*ArraySlice`,
// `Uint8ClampedSlice`): the fallback copies into an engine-owned
// `ArrayBuffer`, runs `finalize` (which reclaims the caller's data), and the
// returned slice must then point at the copy, not the freed pointer. Native
// Node takes the zero-copy external path, so these read-backs only exercise
// the fallback on engines without external buffers (Electron); there a stale
// pointer reads freed memory instead of the probe bytes.
//
// The fixture finalizers overwrite the source bytes with 0xFF before freeing,
// so on the fallback a stale pointer deterministically fails to observe the
// original contents regardless of how the allocator recycles the chunk.

#[napi]
pub fn array_buffer_from_external_read_back(env: &Env) -> Result<String> {
  Ok(String::from_utf8_lossy(&array_buffer_from_external(env)?).into_owned())
}

#[napi]
pub fn uint8_array_slice_from_external_read_back(env: &Env) -> Result<String> {
  Ok(String::from_utf8_lossy(uint8_array_from_external(env)?.as_ref()).into_owned())
}

#[napi]
pub fn uint8_clamped_slice_from_external_read_back(env: &Env) -> Result<String> {
  Ok(String::from_utf8_lossy(create_uint8_clamped_array_from_external(env)?.as_ref()).into_owned())
}

#[napi]
pub fn mutate_arraybuffer(mut buf: ArrayBuffer) {
  for item in unsafe { buf.as_mut() } {
    *item *= 2;
  }
}

// `copy_from` must copy its input into the new JS value. Each fixture zeroes
// its input after the copy, so an output that still pointed at the input would
// read 0.

#[napi]
pub fn uint8_array_slice_copy_from(env: &Env, mut data: Vec<u8>) -> Result<Uint8ArraySlice<'_>> {
  let output = Uint8ArraySlice::copy_from(env, &data)?;
  data.fill(0);
  Ok(output)
}

#[napi]
pub fn uint16_array_slice_copy_from(env: &Env, mut data: Vec<u16>) -> Result<Uint16ArraySlice<'_>> {
  let output = Uint16ArraySlice::copy_from(env, &data)?;
  data.fill(0);
  Ok(output)
}

#[napi]
pub fn uint8_clamped_slice_copy_from(
  env: &Env,
  mut data: Vec<u8>,
) -> Result<Uint8ClampedSlice<'_>> {
  let output = Uint8ClampedSlice::copy_from(env, &data)?;
  data.fill(0);
  Ok(output)
}

#[napi]
pub fn array_buffer_copy_from(env: &Env, mut data: Vec<u8>) -> Result<ArrayBuffer<'_>> {
  let output = ArrayBuffer::copy_from(env, &data)?;
  data.fill(0);
  Ok(output)
}

#[napi]
pub fn float64_array_slice_copy_from(
  env: &Env,
  mut data: Vec<f64>,
) -> Result<Float64ArraySlice<'_>> {
  let output = Float64ArraySlice::copy_from(env, &data)?;
  data.fill(0.0);
  Ok(output)
}

// On wasm, `as_mut()` writes reach the JS view only through `sync()`.

#[napi]
pub fn uint16_array_sync(_env: &Env, mut data: Uint16Array) {
  unsafe { data.as_mut() }.fill(0x1234);
  #[cfg(target_family = "wasm")]
  data.sync(_env);
}

#[napi]
pub fn float64_array_sync(_env: &Env, mut data: Float64Array) {
  unsafe { data.as_mut() }.fill(-2.25);
  #[cfg(target_family = "wasm")]
  data.sync(_env);
}

// Runs `callback` between the `as_mut()` write and `sync()`, so JS can resize
// the buffer under the view in between.
#[napi]
pub fn uint16_array_sync_after_callback(
  _env: &Env,
  mut data: Uint16Array,
  callback: Function<(), ()>,
) -> Result<()> {
  unsafe { data.as_mut() }.fill(0x1234);
  callback.call(())?;
  #[cfg(target_family = "wasm")]
  data.sync(_env);
  Ok(())
}
