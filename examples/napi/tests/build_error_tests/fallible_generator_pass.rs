#![deny(warnings)]

use napi::bindgen_prelude::*;
use napi_derive::napi;

/// Converts to a `napi::JsError` only.
pub struct IntoJsError;

impl From<IntoJsError> for JsError {
  fn from(_: IntoJsError) -> Self {
    Error::from_reason("IntoJsError").into()
  }
}

macro_rules! iterator_class {
  ($name:ident, iterator $(, $namespace:literal)?) => {
    #[napi(iterator $(, namespace = $namespace)?)]
    pub struct $name;

    #[napi]
    impl Generator for $name {
      type Yield = u32;
      type Next = ();
      type Return = ();

      fn next(&mut self, _value: Option<Self::Next>) -> Option<Self::Yield> {
        None
      }
    }
  };
  ($name:ident, async_iterator $(, $namespace:literal)?) => {
    #[napi(async_iterator $(, namespace = $namespace)?)]
    pub struct $name;

    #[napi]
    impl AsyncGenerator for $name {
      type Yield = u32;
      type Next = ();
      type Return = ();

      fn next(
        &mut self,
        _value: Option<Self::Next>,
      ) -> impl std::future::Future<Output = Result<Option<Self::Yield>>> + Send + 'static {
        async { Ok(None) }
      }
    }
  };
}

// The error of a class outside of a namespace converts to a `napi::Error`.
macro_rules! root_class {
  ($name:ident, $kind:ident) => {
    iterator_class!($name, $kind);

    #[napi]
    impl $name {
      #[napi(constructor)]
      pub fn new() -> std::result::Result<Self, std::io::Error> {
        Ok(Self)
      }

      #[napi(factory)]
      pub fn create() -> std::result::Result<Self, std::io::Error> {
        Ok(Self)
      }

      #[napi(factory)]
      pub async fn create_later() -> Result<Self> {
        Ok(Self)
      }

      #[napi(factory)]
      pub async fn create_nested() -> Result<Result<Self>> {
        Ok(Ok(Self))
      }
    }
  };
}

#[napi(namespace = "iterators")]
pub struct Other;

// A class in a namespace accepts what a class without an iterator does.
macro_rules! namespaced_class {
  ($name:ident, $kind:ident) => {
    iterator_class!($name, $kind, "iterators");

    #[napi(namespace = "iterators")]
    impl $name {
      #[napi(constructor)]
      pub fn new() -> std::result::Result<Self, Error<String>> {
        Ok(Self)
      }

      #[napi(factory)]
      pub fn create() -> std::result::Result<Self, IntoJsError> {
        Ok(Self)
      }

      #[napi(factory)]
      pub async fn create_later() -> Result<Self> {
        Ok(Self)
      }

      #[napi(factory)]
      pub fn create_other() -> Result<Other> {
        Ok(Other)
      }
    }
  };
}

root_class!(Root, iterator);
root_class!(AsyncRoot, async_iterator);
namespaced_class!(Namespaced, iterator);
namespaced_class!(AsyncNamespaced, async_iterator);

fn main() {}
