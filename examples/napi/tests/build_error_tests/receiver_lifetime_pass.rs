use napi::bindgen_prelude::{
  AsyncTask, BufferSlice, Env, FromNapiValue, Reference, Result, Task, This, ToNapiValue,
};
use napi::sys;
use napi_derive::napi;

pub struct ParametricBorrower<'a>(&'a ReceiverCases);

impl<'a> ToNapiValue for ParametricBorrower<'a> {
  unsafe fn to_napi_value(env: sys::napi_env, _val: Self) -> Result<sys::napi_value> {
    <() as ToNapiValue>::to_napi_value(env, ())
  }
}

pub struct ParametricErr<'a>(std::marker::PhantomData<&'a ()>);

impl<'a> ParametricErr<'a> {
  fn borrow<T: ?Sized>(_: &'a T) -> Self {
    Self(std::marker::PhantomData)
  }
}

impl<'a> From<ParametricErr<'a>> for napi::Error {
  fn from(_: ParametricErr<'a>) -> Self {
    napi::Error::from_reason("parametric")
  }
}

impl<'a> From<ParametricErr<'a>> for napi::JsError {
  fn from(err: ParametricErr<'a>) -> Self {
    napi::JsError::from(napi::Error::from(err))
  }
}

pub struct ParametricField;

impl FromNapiValue for ParametricField {
  unsafe fn from_napi_value(_env: sys::napi_env, _val: sys::napi_value) -> Result<Self> {
    Ok(ParametricField)
  }
}

impl<'a> ToNapiValue for &'a mut ParametricField {
  unsafe fn to_napi_value(env: sys::napi_env, _val: Self) -> Result<sys::napi_value> {
    <() as ToNapiValue>::to_napi_value(env, ())
  }
}

pub struct ParametricTask<'a> {
  owner: &'a ReceiverCases,
}

pub struct InvariantGuard<'a>(std::marker::PhantomData<fn(&'a ()) -> &'a ()>);

impl Drop for InvariantGuard<'_> {
  fn drop(&mut self) {}
}

impl FromNapiValue for InvariantGuard<'_> {
  unsafe fn from_napi_value(_env: sys::napi_env, _val: sys::napi_value) -> Result<Self> {
    Ok(Self(std::marker::PhantomData))
  }
}

pub struct ParametricSink<'a>(fn(&'a ReceiverCases));

impl<'a> FromNapiValue for ParametricSink<'a> {
  unsafe fn from_napi_value(_env: sys::napi_env, _val: sys::napi_value) -> Result<Self> {
    Ok(Self(|_| {}))
  }
}

#[napi]
impl<'task> Task for ParametricTask<'task> {
  type Output = u32;
  type JsValue = u32;

  fn compute(&mut self) -> Result<Self::Output> {
    Ok(self.owner.count)
  }

  fn resolve(&mut self, _env: Env, output: Self::Output) -> Result<Self::JsValue> {
    Ok(output)
  }
}

#[napi]
pub struct ReceiverCases {
  pub count: u32,
  pub label: String,
  pub optional_label: Option<String>,
  pub custom_field: ParametricField,
  bytes: Vec<u8>,
}

#[napi]
impl ReceiverCases {
  #[napi(constructor)]
  pub fn new(count: u32, label: String) -> Self {
    Self {
      count,
      label,
      optional_label: None,
      custom_field: ParametricField,
      bytes: vec![1, 2, 3],
    }
  }

  #[napi]
  pub fn read_ref(&self) -> u32 {
    self.count
  }

  #[napi]
  pub fn write_mut(&mut self, next: u32) {
    self.count = next;
  }

  #[napi]
  pub fn borrow_explicit<'a>(&'a self) -> &'a str {
    self.label.as_str()
  }

  #[napi]
  pub fn spawn_parametric_task<'a>(&'a self) -> AsyncTask<ParametricTask<'a>> {
    AsyncTask::new(ParametricTask { owner: self })
  }

  #[napi]
  pub fn buffer_slice<'env>(&'env self, env: &'env Env) -> Result<BufferSlice<'env>> {
    BufferSlice::copy_from(env, &self.bytes)
  }

  #[napi]
  pub fn return_this<'scope>(&'scope self, this: This<'scope>) -> This<'scope> {
    this
  }

  #[napi]
  pub fn return_self_ref(&self) -> &Self {
    self
  }

  #[napi]
  pub fn return_mut_self_as_self(&mut self) -> &Self {
    self
  }

  #[napi]
  pub fn return_mut_self_result(&mut self) -> Result<&Self> {
    Ok(self)
  }

  #[napi(async_runtime)]
  pub fn sync_in_async_runtime(&self) -> &str {
    self.label.as_str()
  }

  #[napi(async_runtime)]
  pub fn sync_mut_in_async_runtime(&mut self, next: u32) -> u32 {
    self.count = next;
    self.count
  }

  #[napi(catch_unwind)]
  pub fn sync_catch_unwind(&self) -> &str {
    self.label.as_str()
  }

  #[napi(catch_unwind)]
  pub fn sync_mut_catch_unwind(&mut self, next: u32) {
    self.count = next;
  }

  #[napi(getter)]
  pub fn sync_getter(&self) -> &str {
    self.label.as_str()
  }

  #[napi(setter)]
  pub fn set_sync_getter(&mut self, label: String) {
    self.label = label;
  }

  #[napi(getter, catch_unwind)]
  pub fn sync_getter_catch_unwind(&self) -> &str {
    self.label.as_str()
  }

  #[napi(setter, catch_unwind)]
  pub fn set_sync_setter_catch_unwind(&mut self, label: String) {
    self.label = label;
  }

  #[napi(getter, async_runtime)]
  pub fn sync_getter_async_runtime(&self) -> &str {
    self.label.as_str()
  }

  #[napi]
  pub async fn async_u32(&self) -> u32 {
    self.count
  }

  #[napi]
  pub async fn async_borrowed_str(&self) -> &str {
    self.label.as_str()
  }

  #[napi]
  pub async fn async_result_borrowed_str(&self) -> Result<&str> {
    Ok(self.label.as_str())
  }

  #[napi]
  pub async fn async_static_str(&self) -> &'static str {
    "ok"
  }

  #[napi]
  pub async unsafe fn async_mut_increment(&mut self, delta: u32) -> u32 {
    self.count += delta;
    self.count
  }

  #[napi]
  pub async fn async_return_self_ref(&self) -> &Self {
    self
  }

  #[napi]
  pub async unsafe fn async_return_mut_self_ref(&mut self) -> &mut Self {
    self
  }

  #[napi]
  pub async fn async_return_self_ref_result(
    &self,
  ) -> std::result::Result<&Self, ParametricErr<'_>> {
    Ok(self)
  }

  #[napi(getter)]
  pub async fn async_getter(&self) -> u32 {
    self.count
  }

  #[napi(setter)]
  pub async unsafe fn set_async_setter(&mut self, value: u32) {
    self.count = value;
  }

  #[napi]
  pub fn with_self_reference(
    &self,
    reference: Reference<ReceiverCases>,
  ) -> Reference<ReceiverCases> {
    reference
  }

  #[napi]
  pub fn sync_parametric_borrower(&self) -> ParametricBorrower<'_> {
    ParametricBorrower(self)
  }

  #[napi]
  pub async fn async_parametric_borrower(&self) -> ParametricBorrower<'_> {
    ParametricBorrower(self)
  }

  #[napi]
  pub async fn async_result_parametric_borrower(&self) -> Result<ParametricBorrower<'_>> {
    Ok(ParametricBorrower(self))
  }

  #[napi]
  pub fn sync_parametric_err(&self) -> std::result::Result<u32, ParametricErr<'_>> {
    Err(ParametricErr::borrow(self))
  }

  #[napi]
  pub async fn async_parametric_err(&self) -> std::result::Result<u32, ParametricErr<'_>> {
    Err(ParametricErr::borrow(self))
  }

  #[napi]
  pub fn compare_with_other(&self, other: &ReceiverCases) -> bool {
    self.count == other.count
  }

  #[napi]
  pub fn use_guard<'a>(&'a self, _guard: InvariantGuard<'a>) -> u32 {
    self.count
  }

  #[napi]
  pub fn use_guard_mut<'a>(&'a mut self, _guard: InvariantGuard<'a>) -> u32 {
    self.count
  }

  #[napi(setter)]
  pub fn set_guard<'a>(&'a mut self, _guard: InvariantGuard<'a>) {}

  #[napi(async_runtime)]
  pub fn use_guard_rt<'a>(&'a self, _guard: InvariantGuard<'a>) -> u32 {
    self.count
  }

  #[napi]
  pub async fn async_use_guard<'a>(&'a self, _guard: InvariantGuard<'a>) -> u32 {
    self.count
  }

  #[napi]
  pub fn accept_parametric_sink_sync<'a>(&'a self, sink: ParametricSink<'a>) {
    (sink.0)(self);
  }

  #[napi]
  pub fn accept_this_parametric_sink_sync<'a>(&'a self, sink: This<ParametricSink<'a>>) {
    (sink.0)(self);
  }

  #[napi]
  pub fn accept_this_ref_sync(&self, this: This<&ReceiverCases>) -> u32 {
    self.count + this.count
  }

  #[napi]
  pub async fn accept_parametric_sink<'a>(&'a self, sink: ParametricSink<'a>) {
    (sink.0)(self);
  }

  #[napi]
  pub async fn accept_slice(&self, slice: &[u8]) -> u32 {
    self.count + slice.len() as u32
  }

  #[napi]
  pub async fn accept_other_ref<'a>(&'a self, other: &'a ReceiverCases) -> u32 {
    self.count + other.count
  }

  #[napi]
  pub async fn accept_vec_ref<'a>(&'a self, others: Vec<&'a ReceiverCases>) -> u32 {
    self.count + others.len() as u32
  }

  #[napi]
  pub async fn accept_opt_ref<'a>(&'a self, other: Option<&'a ReceiverCases>) -> u32 {
    self.count + other.map_or(0, |o| o.count)
  }
}

pub mod async_this_cases {
  use napi::bindgen_prelude::{FromNapiValue, Result};
  use napi::sys;
  use napi_derive::napi;

  // `async fn` forbids implicit elided lifetimes in `napi::bindgen_prelude::This<T>`
  // (E0726), so alias `This<T>` with `'static` to exercise the macro's `This<T>` /
  // `This<&T>` / `This<&mut T>` codegen branches on async methods.
  type This<T> = napi::bindgen_prelude::This<'static, T>;

  pub struct AsyncParametricSink<'a>(fn(&'a AsyncThisHolder));

  impl<'a> FromNapiValue for AsyncParametricSink<'a> {
    unsafe fn from_napi_value(_env: sys::napi_env, _val: sys::napi_value) -> Result<Self> {
      Ok(Self(|_| {}))
    }
  }

  #[napi]
  pub struct AsyncThisHolder {
    pub count: u32,
  }

  #[napi]
  impl AsyncThisHolder {
    #[napi]
    pub async fn accept_this_ref(&self, this: This<&AsyncThisHolder>) -> u32 {
      self.count + this.count
    }

    #[napi]
    pub async unsafe fn accept_this_mut_ref(&self, mut this: This<&mut AsyncThisHolder>) -> u32 {
      this.count += 1;
      self.count + this.count
    }

    #[napi]
    pub async fn accept_this_parametric_sink<'a>(&'a self, sink: This<AsyncParametricSink<'a>>) {
      (sink.0)(self);
    }
  }
}

#[napi]
pub struct StaticLabel<'a> {
  value: &'a str,
}

#[napi]
impl StaticLabel<'static> {
  #[napi]
  pub fn len(&self) -> u32 {
    self.value.len() as u32
  }

  #[napi]
  pub async fn async_len(&self) -> u32 {
    self.value.len() as u32
  }

  #[napi]
  pub async fn async_value(&self) -> &'static str {
    self.value
  }

  #[napi]
  pub async fn async_parametric_err(&self) -> std::result::Result<u32, ParametricErr<'_>> {
    Err(ParametricErr::borrow(self))
  }
}

#[napi]
pub struct GenericLabel<'a> {
  value: &'a str,
}

#[napi]
impl<'a> GenericLabel<'a> {
  #[napi]
  pub fn len(&self) -> u32 {
    self.value.len() as u32
  }

  #[napi]
  pub async fn async_len(&self) -> u32 {
    self.value.len() as u32
  }

  #[napi]
  pub async fn async_borrow_inner(&'a self) -> u32 {
    self.value.len() as u32
  }

  #[napi]
  pub async fn async_return_self_ref(&self) -> &Self {
    self
  }
}

#[napi]
pub struct OutlivesLabel<'a> {
  value: &'a str,
}

#[napi]
impl<'a: 'static> OutlivesLabel<'a> {
  #[napi]
  pub fn len(&self) -> u32 {
    self.value.len() as u32
  }

  #[napi]
  pub async fn async_len(&self) -> u32 {
    self.value.len() as u32
  }
}

// An `impl` can have static methods on a type that is not a `#[napi]` class.
pub struct NotAClass;

#[napi]
impl NotAClass {
  #[napi]
  pub fn return_field(holder: &NotAClassHolder) -> &Self {
    &holder.field
  }
}

#[napi]
pub struct NotAClassHolder {
  field: NotAClass,
}

fn main() {
  let _ = ReceiverCases::new(1, "hello".to_owned());
  let _ = async_this_cases::AsyncThisHolder { count: 1 };
  let _ = StaticLabel { value: "static" };
  let _ = GenericLabel { value: "generic" };
  let _ = OutlivesLabel { value: "outlives" };
  let _ = NotAClassHolder { field: NotAClass };
}
