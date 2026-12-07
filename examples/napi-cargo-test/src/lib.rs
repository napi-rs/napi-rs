use napi_derive::napi;

#[napi]
pub fn plus(a: i32, b: i32) -> napi::Result<i32> {
  Ok(a + b)
}

// Regression test for https://github.com/napi-rs/napi-rs/issues/1597
//
// The macro previously recognized the special-cased `Env` parameter only when
// the type was spelled as the bare identifier `Env` (matching the whole
// token stream against the literal string "Env"). Writing the fully
// qualified path `napi::Env` (as below) produced a different token stream
// and fell through to normal `FromNapiValue`-based argument extraction,
// which fails to compile because `Env` does not implement `NapiValue`.
//
// This function using the fully-qualified path must expand and compile
// successfully.
#[napi]
pub fn with_fully_qualified_env(_env: napi::Env, a: i32, b: i32) -> i32 {
  a + b
}

// Regression test: an associated type that happens to be named `Env`,
// reached through a qualified-self path (`<T as Trait>::Env`), must NOT be
// treated as napi's special environment parameter. The special-case check
// only inspects the last path segment's ident, so without also requiring
// `qself.is_none()` a qualified-self path ending in `Env` would be
// misdetected and silently skipped instead of being extracted normally via
// `FromNapiValue`. `HasEnv::Env` here is `i32`, which does implement
// `FromNapiValue`, so this only compiles if the parameter is extracted
// normally rather than treated as the special environment parameter.
pub trait HasEnv {
  type Env;
}

pub struct MyEnvHolder;

impl HasEnv for MyEnvHolder {
  type Env = i32;
}

#[napi]
pub fn with_qualified_self_env_associated_type(env: <MyEnvHolder as HasEnv>::Env) -> i32 {
  env
}

// Same guard for the *borrowed* form: `&<T as Trait>::Env` must go through
// normal `FromNapiRef` extraction in codegen (and stay a regular argument in
// the generated TypeScript), not be special-cased as the napi environment.
// `EnvHolder` is a napi class, so `&EnvHolder` implements `FromNapiRef`; this
// only compiles if the parameter is extracted as a normal class reference.
#[napi]
pub struct EnvHolder {
  pub value: i32,
}

pub trait HasEnvRef {
  type Env;
}

pub struct MyEnvRefHolder;

impl HasEnvRef for MyEnvRefHolder {
  type Env = EnvHolder;
}

#[napi]
pub fn with_qualified_self_env_ref(env: &<MyEnvRefHolder as HasEnvRef>::Env) -> i32 {
  env.value
}

#[napi]
#[derive(Debug, PartialEq, Eq)]
pub enum MyEnum {
  A,
  B,
}

#[napi(object)]
#[derive(Debug, PartialEq, Eq)]
pub struct MyObject {
  pub a: i32,
  pub b: i32,
}

// Two DISTINCT Rust classes that deliberately share the SAME `js_name` AND the
// SAME namespace. A tag derived only from js_name/namespace/crate/version would
// be identical for both — a blind-cast collision. The content-derived tag keys
// on `crate@version::module_path::ClassName` instead, and each class's
// `module_path::ident` differs (`SameNameOne` vs `SameNameTwo`), so they get
// distinct tags. Module registration is never triggered under `cargo test`, so
// the duplicate js_name+namespace is harmless here.
#[napi(namespace = "dup_tag", js_name = "SameName")]
pub struct SameNameOne {
  pub value: i32,
}

#[napi(namespace = "dup_tag", js_name = "SameName")]
pub struct SameNameTwo {
  pub value: i32,
}

#[doc(hidden)]
#[cfg(not(feature = "noop"))]
pub mod static_receiver_compile_fail_doctests {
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
}

#[cfg(test)]
mod tests {
  use super::*;

  // A class that opts into a crate-unique salt via `#[napi(type_tag = "...")]`.
  // Its tag must be derived from the salt, NOT from `crate@version`, while
  // `module_path!()::ClassName` still disambiguates it. Defined inside this
  // module so the class's derive and the assertions below share the same
  // `module_path!()` — the salt override is the only moving part under test.
  #[napi(type_tag = "fixed-salt-uuid")]
  pub struct SaltOverrideClass {
    pub value: i32,
  }

  // Same shape but WITHOUT the salt override: its tag uses the default
  // `crate@version::module_path::ClassName` derivation.
  #[napi]
  pub struct SaltDefaultClass {
    pub value: i32,
  }

  #[test]
  fn test_plus() {
    let result = plus(1, 2).unwrap();
    assert_eq!(result, 3i32);
  }

  #[test]
  fn type_tag_override_is_salted_and_deterministic() {
    use napi::bindgen_prelude::{type_tag_from_ident, TypeTag};

    let tag = <SaltOverrideClass as TypeTag>::type_tag();
    // The override replaces the `crate@version` identity component with the
    // salt; `module_path!()::ClassName` still applies.
    assert_eq!(
      tag,
      type_tag_from_ident(concat!(
        "fixed-salt-uuid",
        "::",
        module_path!(),
        "::",
        "SaltOverrideClass"
      )),
      "type_tag override must derive from the salt (not crate@version)"
    );
    // Compile-time constant, so it is identical on repeat (stable across
    // reload / dual-load).
    assert_eq!(
      tag,
      <SaltOverrideClass as TypeTag>::type_tag(),
      "salted type_tag() must return the same value on repeat"
    );
  }

  #[test]
  fn type_tag_override_differs_from_non_override() {
    use napi::bindgen_prelude::{type_tag_from_ident, TypeTag};

    let salted = <SaltOverrideClass as TypeTag>::type_tag();
    // Differs from an otherwise-comparable non-override class.
    assert_ne!(
      salted,
      <SaltDefaultClass as TypeTag>::type_tag(),
      "salted class must not collide with a non-override class"
    );
    // And prove the SALT (not merely the differing class name) drives it: the
    // salted tag also differs from what SaltOverrideClass would derive WITHOUT
    // the override (the default `crate@version::module_path::ClassName` form).
    let default_form = type_tag_from_ident(concat!(
      env!("CARGO_PKG_NAME"),
      "@",
      env!("CARGO_PKG_VERSION"),
      "::",
      module_path!(),
      "::",
      "SaltOverrideClass"
    ));
    assert_ne!(
      salted, default_form,
      "salt override must change the derived identity vs the default crate@version form"
    );
  }

  #[test]
  fn same_js_name_and_namespace_classes_get_distinct_tags() {
    use napi::bindgen_prelude::TypeTag;

    let one = <SameNameOne as TypeTag>::type_tag();
    let two = <SameNameTwo as TypeTag>::type_tag();
    // Distinct Rust types must get distinct tags even though js_name/namespace/
    // crate/version are identical — they differ by `module_path::ident`.
    assert_ne!(
      one, two,
      "distinct classes sharing js_name+namespace must get distinct tags"
    );
  }

  #[test]
  fn derived_type_tag_is_deterministic() {
    use napi::bindgen_prelude::TypeTag;

    assert_eq!(
      <SameNameOne as TypeTag>::type_tag(),
      <SameNameOne as TypeTag>::type_tag(),
      "type_tag() must return the same value on repeat"
    );
  }

  #[test]
  fn test_enum() {
    let result = MyEnum::A;
    assert_eq!(result, MyEnum::A);
  }

  #[test]
  fn test_struct() {
    let result = MyObject { a: 1, b: 2 };
    assert_eq!(result, MyObject { a: 1, b: 2 });
  }
}
