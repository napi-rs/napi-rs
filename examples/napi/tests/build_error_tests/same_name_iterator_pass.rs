use napi::bindgen_prelude::Generator;

// A struct with the same name in a module, between a struct and its `impl`, says nothing about
// whether instances of the class are iterable.

#[napi_derive::napi]
pub struct Numbers {
  pub last: u32,
}

mod iterable {
  use super::*;

  #[napi_derive::napi(js_name = "IterableNumbers", iterator)]
  pub struct Numbers {
    pub last: u32,
  }

  #[napi_derive::napi]
  impl Generator for Numbers {
    type Yield = u32;
    type Next = ();
    type Return = ();

    fn next(&mut self, _value: Option<Self::Next>) -> Option<Self::Yield> {
      self.last += 1;
      Some(self.last)
    }
  }

  #[napi_derive::napi]
  impl Numbers {
    #[napi(constructor)]
    pub fn new() -> Self {
      Self { last: 0 }
    }
  }
}

#[napi_derive::napi]
impl Numbers {
  #[napi(constructor)]
  pub fn new() -> Self {
    Self { last: 0 }
  }
}

// The struct is in a namespace and its `impl` is not, so they are two classes. The one of the `impl`
// is not an iterator, and its factory can return another class.
#[napi_derive::napi(namespace = "elsewhere", iterator)]
pub struct Elsewhere;

#[napi_derive::napi]
impl Generator for Elsewhere {
  type Yield = u32;
  type Next = ();
  type Return = ();

  fn next(&mut self, _value: Option<Self::Next>) -> Option<Self::Yield> {
    None
  }
}

#[napi_derive::napi]
impl Elsewhere {
  #[napi(factory)]
  pub fn numbers() -> Numbers {
    Numbers { last: 0 }
  }
}

fn main() {}
