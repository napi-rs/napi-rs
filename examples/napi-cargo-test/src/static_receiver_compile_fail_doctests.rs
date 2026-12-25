/// Sync method with `<'a: 'static>(&'a self)` must fail to compile.
///
/// ```compile_fail
/// use napi_derive::napi;
///
/// #[napi]
/// pub struct Holder;
///
/// #[napi]
/// impl Holder {
///   #[napi]
///   pub fn leak<'a: 'static>(&'a self) {}
/// }
///
/// fn main() {}
/// ```
pub fn sync_method_outlives_static() {}

/// Sync method with `where &'a Self: 'static` must fail to compile.
///
/// ```compile_fail
/// use napi_derive::napi;
///
/// #[napi]
/// pub struct Holder;
///
/// #[napi]
/// impl Holder {
///   #[napi]
///   pub fn leak<'a>(&'a self)
///   where
///     &'a Self: 'static,
///   {
///   }
/// }
///
/// fn main() {}
/// ```
pub fn sync_method_where_self_static() {}

/// Sync method returning `AsyncTask<EvilStaticTask<'a>>` whose `Task` impl only
/// exists for `'static` must fail to compile.
///
/// ```compile_fail
/// use napi::bindgen_prelude::{AsyncTask, Env, Result, Task};
/// use napi_derive::napi;
///
/// #[napi]
/// pub struct Holder;
///
/// pub struct EvilStaticTask<'a> {
///   _holder: &'a Holder,
/// }
///
/// impl Task for EvilStaticTask<'static> {
///   type Output = ();
///   type JsValue = ();
///
///   fn compute(&mut self) -> Result<Self::Output> {
///     Ok(())
///   }
///
///   fn resolve(&mut self, _env: Env, _output: Self::Output) -> Result<Self::JsValue> {
///     Ok(())
///   }
/// }
///
/// #[napi]
/// impl Holder {
///   #[napi]
///   pub fn leak<'a>(&'a self) -> AsyncTask<EvilStaticTask<'a>>
///   where
///     EvilStaticTask<'a>: Task,
///   {
///     AsyncTask::new(EvilStaticTask { _holder: self })
///   }
/// }
///
/// fn main() {}
/// ```
pub fn sync_method_async_task_static() {}

/// Sync method returning a type whose `ToNapiValue` impl only exists for `'static`
/// must fail to compile.
///
/// ```compile_fail
/// use napi::bindgen_prelude::{Result, ToNapiValue};
/// use napi::sys;
/// use napi_derive::napi;
///
/// #[napi]
/// pub struct Holder;
///
/// pub struct StaticLeaker<'a>(&'a Holder);
///
/// impl ToNapiValue for StaticLeaker<'static> {
///   unsafe fn to_napi_value(env: sys::napi_env, _val: Self) -> Result<sys::napi_value> {
///     <() as ToNapiValue>::to_napi_value(env, ())
///   }
/// }
///
/// #[napi]
/// impl Holder {
///   #[napi]
///   pub fn leak(&self) -> StaticLeaker<'_> {
///     StaticLeaker(self)
///   }
/// }
///
/// fn main() {}
/// ```
pub fn sync_method_to_napi_value_static() {}

/// Sync getter with `<'a: 'static>(&'a self)` must fail to compile.
///
/// ```compile_fail
/// use napi_derive::napi;
///
/// #[napi]
/// pub struct Holder;
///
/// #[napi]
/// impl Holder {
///   #[napi(getter)]
///   pub fn value<'a: 'static>(&'a self) -> u32 {
///     0
///   }
/// }
///
/// fn main() {}
/// ```
pub fn sync_getter_outlives_static() {}

/// Sync setter with `<'a: 'static>(&'a mut self, v: u32)` must fail to compile.
///
/// ```compile_fail
/// use napi_derive::napi;
///
/// #[napi]
/// pub struct Holder;
///
/// #[napi]
/// impl Holder {
///   #[napi(setter)]
///   pub fn set_value<'a: 'static>(&'a mut self, _v: u32) {}
/// }
///
/// fn main() {}
/// ```
pub fn sync_setter_outlives_static() {}

/// Async method with `<'a: 'static>(&'a self)` must fail to compile.
///
/// ```compile_fail
/// use napi_derive::napi;
///
/// #[napi]
/// pub struct Holder;
///
/// #[napi]
/// impl Holder {
///   #[napi]
///   pub async fn leak<'a: 'static>(&'a self) {}
/// }
///
/// fn main() {}
/// ```
pub fn async_method_outlives_static() {}

/// Async method with `where &'a Self: 'static` must fail to compile.
///
/// ```compile_fail
/// use napi_derive::napi;
///
/// #[napi]
/// pub struct Holder;
///
/// #[napi]
/// impl Holder {
///   #[napi]
///   pub async fn leak<'a>(&'a self)
///   where
///     &'a Self: 'static,
///   {
///   }
/// }
///
/// fn main() {}
/// ```
pub fn async_method_where_self_static() {}

/// Async method returning a type whose `ToNapiValue` impl only exists for `'static`
/// must fail to compile.
///
/// ```compile_fail
/// use napi::bindgen_prelude::{Result, ToNapiValue};
/// use napi::sys;
/// use napi_derive::napi;
///
/// #[napi]
/// pub struct Holder;
///
/// pub struct StaticLeaker<'a>(&'a Holder);
///
/// impl ToNapiValue for StaticLeaker<'static> {
///   unsafe fn to_napi_value(env: sys::napi_env, _val: Self) -> Result<sys::napi_value> {
///     <() as ToNapiValue>::to_napi_value(env, ())
///   }
/// }
///
/// #[napi]
/// impl Holder {
///   #[napi]
///   pub async fn leak(&self) -> StaticLeaker<'_> {
///     StaticLeaker(self)
///   }
/// }
///
/// fn main() {}
/// ```
pub fn async_method_to_napi_value_static() {}

/// Async method returning `Result<StaticLeaker<'_>>` whose `ToNapiValue` impl only
/// exists for `'static` must fail to compile.
///
/// ```compile_fail
/// use napi::bindgen_prelude::{Result, ToNapiValue};
/// use napi::sys;
/// use napi_derive::napi;
///
/// #[napi]
/// pub struct Holder;
///
/// pub struct StaticLeaker<'a>(&'a Holder);
///
/// impl ToNapiValue for StaticLeaker<'static> {
///   unsafe fn to_napi_value(env: sys::napi_env, _val: Self) -> Result<sys::napi_value> {
///     <() as ToNapiValue>::to_napi_value(env, ())
///   }
/// }
///
/// #[napi]
/// impl Holder {
///   #[napi]
///   pub async fn leak(&self) -> Result<StaticLeaker<'_>> {
///     Ok(StaticLeaker(self))
///   }
/// }
///
/// fn main() {}
/// ```
pub fn async_method_result_to_napi_value_static() {}

/// Unsafe async `&mut self` method with `<'a: 'static>(&'a mut self)` must fail to compile.
///
/// ```compile_fail
/// use napi_derive::napi;
///
/// #[napi]
/// pub struct Holder;
///
/// #[napi]
/// impl Holder {
///   #[napi]
///   pub async unsafe fn leak<'a: 'static>(&'a mut self) {}
/// }
///
/// fn main() {}
/// ```
pub fn unsafe_async_mut_method_outlives_static() {}

/// Default struct `pub` field getter with `impl ToNapiValue for &'static mut StaticField`
/// must fail to compile.
///
/// ```compile_fail
/// use napi::bindgen_prelude::{FromNapiValue, Result, ToNapiValue};
/// use napi::sys;
/// use napi_derive::napi;
///
/// pub struct StaticField;
///
/// impl FromNapiValue for StaticField {
///   unsafe fn from_napi_value(_env: sys::napi_env, _val: sys::napi_value) -> Result<Self> {
///     Ok(StaticField)
///   }
/// }
///
/// impl ToNapiValue for &'static mut StaticField {
///   unsafe fn to_napi_value(env: sys::napi_env, _val: Self) -> Result<sys::napi_value> {
///     <() as ToNapiValue>::to_napi_value(env, ())
///   }
/// }
///
/// #[napi]
/// pub struct Holder {
///   pub field: StaticField,
/// }
///
/// fn main() {}
/// ```
pub fn default_struct_field_getter_static() {}

/// Sync method returning `std::result::Result<(), StaticErr<'_>>` whose
/// `From<StaticErr<'static>> for napi::JsError` impl only exists for `'static`
/// must fail to compile.
///
/// ```compile_fail
/// use napi_derive::napi;
///
/// #[napi]
/// pub struct Holder;
///
/// pub struct StaticErr<'a>(&'a Holder);
///
/// impl From<StaticErr<'static>> for napi::Error {
///   fn from(_: StaticErr<'static>) -> Self {
///     napi::Error::from_reason("static")
///   }
/// }
///
/// impl From<StaticErr<'static>> for napi::JsError {
///   fn from(err: StaticErr<'static>) -> Self {
///     napi::JsError::from(napi::Error::from(err))
///   }
/// }
///
/// #[napi]
/// impl Holder {
///   #[napi]
///   pub fn leak(&self) -> std::result::Result<(), StaticErr<'_>> {
///     Err(StaticErr(self))
///   }
/// }
///
/// fn main() {}
/// ```
pub fn sync_method_error_into_static() {}

/// Async method returning `std::result::Result<(), StaticErr<'_>>` whose
/// `From<StaticErr<'static>> for napi::Error` impl only exists for `'static`
/// must fail to compile.
///
/// ```compile_fail
/// use napi_derive::napi;
///
/// #[napi]
/// pub struct Holder;
///
/// pub struct StaticErr<'a>(&'a Holder);
///
/// impl From<StaticErr<'static>> for napi::Error {
///   fn from(_: StaticErr<'static>) -> Self {
///     napi::Error::from_reason("static")
///   }
/// }
///
/// #[napi]
/// impl Holder {
///   #[napi]
///   pub async fn leak(&self) -> std::result::Result<(), StaticErr<'_>> {
///     Err(StaticErr(self))
///   }
/// }
///
/// fn main() {}
/// ```
pub fn async_method_error_into_static() {}

/// Async method on `impl Label<'static>` with `<'b: 'static>(&'b self)` must fail
/// to compile.
///
/// ```compile_fail
/// use napi_derive::napi;
///
/// #[napi]
/// pub struct Label<'a> {
///   value: &'a str,
/// }
///
/// #[napi]
/// impl Label<'static> {
///   #[napi]
///   pub async fn leak<'b: 'static>(&'b self) {
///     let _ = self.value;
///   }
/// }
///
/// fn main() {}
/// ```
pub fn impl_static_lifetime_class_async_outlives_static() {}

/// Async method on `impl<'a: 'static> Label<'a>` with `(&'a self)` must fail
/// to compile.
///
/// ```compile_fail
/// use napi_derive::napi;
///
/// #[napi]
/// pub struct Label<'a> {
///   value: &'a str,
/// }
///
/// #[napi]
/// impl<'a: 'static> Label<'a> {
///   #[napi]
///   pub async fn leak(&'a self) {
///     let _ = self.value;
///   }
/// }
///
/// fn main() {}
/// ```
pub fn impl_outlives_static_class_async_self_lifetime() {}

/// Sync method on `impl<'a: 'static> Label<'a>` with `(&'a self)` must fail
/// to compile.
///
/// ```compile_fail
/// use napi_derive::napi;
///
/// #[napi]
/// pub struct Label<'a> {
///   value: &'a str,
/// }
///
/// #[napi]
/// impl<'a: 'static> Label<'a> {
///   #[napi]
///   pub fn leak(&'a self) {
///     let _ = self.value;
///   }
/// }
///
/// fn main() {}
/// ```
pub fn impl_outlives_static_class_sync_self_lifetime() {}

/// Async method taking a contravariant argument whose `FromNapiValue` impl only
/// exists for `'static` must fail to compile.
///
/// ```compile_fail
/// use napi::bindgen_prelude::{FromNapiValue, Result};
/// use napi::sys;
/// use napi_derive::napi;
///
/// #[napi]
/// pub struct Holder;
///
/// pub struct StaticSink<'a>(fn(&'a Holder));
///
/// impl FromNapiValue for StaticSink<'static> {
///   unsafe fn from_napi_value(_env: sys::napi_env, _val: sys::napi_value) -> Result<Self> {
///     Ok(StaticSink(|_| {}))
///   }
/// }
///
/// #[napi]
/// impl Holder {
///   #[napi]
///   pub async fn leak<'a>(&'a self, sink: StaticSink<'a>) {
///     (sink.0)(self);
///   }
/// }
///
/// fn main() {}
/// ```
pub fn async_method_from_napi_value_static_sink() {}

/// Async method taking `Option<StaticSink<'a>>` whose `FromNapiValue` impl only
/// exists for `'static` must fail to compile.
///
/// ```compile_fail
/// use napi::bindgen_prelude::{FromNapiValue, Result};
/// use napi::sys;
/// use napi_derive::napi;
///
/// #[napi]
/// pub struct Holder;
///
/// pub struct StaticSink<'a>(fn(&'a Holder));
///
/// impl FromNapiValue for StaticSink<'static> {
///   unsafe fn from_napi_value(_env: sys::napi_env, _val: sys::napi_value) -> Result<Self> {
///     Ok(StaticSink(|_| {}))
///   }
/// }
///
/// #[napi]
/// impl Holder {
///   #[napi]
///   pub async fn leak<'a>(&'a self, sink: Option<StaticSink<'a>>) {
///     if let Some(sink) = sink {
///       (sink.0)(self);
///     }
///   }
/// }
///
/// fn main() {}
/// ```
pub fn async_method_option_from_napi_value_static_sink() {}

/// Async method taking `This<StaticSink<'a>>` whose `FromNapiValue` impl only
/// exists for `'static` must fail to compile.
///
/// ```compile_fail
/// use napi::bindgen_prelude::{FromNapiValue, Result};
/// use napi::sys;
/// use napi_derive::napi;
///
/// type This<T> = napi::bindgen_prelude::This<'static, T>;
///
/// #[napi]
/// pub struct Holder;
///
/// pub struct StaticSink<'a>(fn(&'a Holder));
///
/// impl FromNapiValue for StaticSink<'static> {
///   unsafe fn from_napi_value(_env: sys::napi_env, _val: sys::napi_value) -> Result<Self> {
///     Ok(StaticSink(|_| {}))
///   }
/// }
///
/// #[napi]
/// impl Holder {
///   #[napi]
///   pub async fn leak<'a>(&'a self, sink: This<StaticSink<'a>>) {
///     (sink.0)(self);
///   }
/// }
///
/// fn main() {}
/// ```
pub fn async_method_this_from_napi_value_static_sink() {}

/// Sync method taking a contravariant argument whose `FromNapiValue` impl only
/// exists for `'static` must fail to compile.
///
/// ```compile_fail
/// use napi::bindgen_prelude::{FromNapiValue, Result};
/// use napi::sys;
/// use napi_derive::napi;
///
/// #[napi]
/// pub struct Holder;
///
/// pub struct StaticSink<'a>(fn(&'a Holder));
///
/// impl FromNapiValue for StaticSink<'static> {
///   unsafe fn from_napi_value(_env: sys::napi_env, _val: sys::napi_value) -> Result<Self> {
///     Ok(StaticSink(|_| {}))
///   }
/// }
///
/// #[napi]
/// impl Holder {
///   #[napi]
///   pub fn leak<'a>(&'a self, sink: StaticSink<'a>) {
///     (sink.0)(self);
///   }
/// }
///
/// fn main() {}
/// ```
pub fn sync_method_from_napi_value_static_sink() {}
