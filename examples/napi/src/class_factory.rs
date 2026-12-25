use std::time::Duration;

use napi::{Error, Result};

use crate::error::CustomError;

async fn always_4() -> i32 {
  4
}

#[napi]
pub struct ClassWithFactory {
  pub name: String,
}

#[napi]
impl ClassWithFactory {
  #[napi(factory)]
  pub fn with_name(name: String) -> Self {
    Self { name }
  }

  #[napi(factory)]
  pub async fn with_4_name(name: String) -> Self {
    Self {
      name: format!("{name}-{}", always_4().await),
    }
  }

  #[napi(factory)]
  pub async fn with_4_name_result(name: String) -> Result<Self> {
    Ok(Self {
      name: format!("{name}-{}", always_4().await),
    })
  }

  #[napi]
  pub fn set_name(&mut self, name: String) -> &Self {
    self.name = name;
    self
  }

  #[napi]
  pub fn append_name(&mut self, suffix: String) -> &mut Self {
    self.name.push_str(&suffix);
    self
  }

  #[napi]
  pub fn append_non_empty_name(&mut self, suffix: String) -> Result<&mut Self> {
    if suffix.is_empty() {
      return Err(Error::from_reason("suffix is empty"));
    }
    Ok(self.append_name(suffix))
  }

  #[napi]
  pub fn append_short_name(&mut self, suffix: String) -> Result<&mut Self, CustomError> {
    if suffix.len() > 2 {
      return Err(Error::new(CustomError::Panic, "suffix is too long"));
    }
    Ok(self.append_name(suffix))
  }

  #[napi]
  pub async fn flush(&self) -> &Self {
    self
  }

  #[napi]
  pub async unsafe fn append_name_later(&mut self, suffix: String) -> Result<&mut Self> {
    tokio::time::sleep(Duration::from_millis(10)).await;
    self.append_non_empty_name(suffix)
  }

  #[napi]
  pub fn pick(value: &ClassWithFactory) -> &Self {
    value
  }

  #[napi]
  pub fn rename(value: &mut ClassWithFactory, name: String) -> &mut Self {
    value.name = name;
    value
  }

  #[napi]
  pub fn pick_last(values: Vec<&ClassWithFactory>) -> Result<&Self, CustomError> {
    values
      .last()
      .copied()
      .ok_or_else(|| Error::new(CustomError::Panic, "values is empty"))
  }

  #[napi]
  pub async fn pick_later(value: &ClassWithFactory) -> &Self {
    tokio::time::sleep(Duration::from_millis(10)).await;
    value
  }

  #[napi]
  pub fn pick_from_pair(pair: &ClassWithFactoryPair, second: bool) -> &Self {
    if second {
      &pair.second
    } else {
      &pair.first
    }
  }
}

/// Holds two `ClassWithFactory` that have no JavaScript object. One of them has the address of
/// the pair itself.
#[napi]
pub struct ClassWithFactoryPair {
  first: ClassWithFactory,
  second: ClassWithFactory,
}

#[napi]
impl ClassWithFactoryPair {
  #[napi(constructor)]
  pub fn new(first: String, second: String) -> Self {
    Self {
      first: ClassWithFactory { name: first },
      second: ClassWithFactory { name: second },
    }
  }
}

/// The getter and the constructor have the same property name, and the constructor wins.
#[napi]
pub struct ClassWithConstructorGetter {
  pub value: u32,
}

#[napi]
impl ClassWithConstructorGetter {
  #[napi(constructor)]
  pub fn new(value: u32) -> Self {
    Self { value }
  }

  // TypeScript allows no accessor with this name.
  #[napi(getter, js_name = "constructor", skip_typescript)]
  pub fn constructor_getter(&self) -> u32 {
    self.value
  }
}

/// The constructor is on the struct, and the factories are in the `impl`.
#[napi(constructor)]
pub struct Rectangle {
  pub width: u32,
  pub height: u32,
}

#[napi]
impl Rectangle {
  #[napi(factory)]
  pub fn square(size: u32) -> Self {
    Self {
      width: size,
      height: size,
    }
  }

  #[napi(factory)]
  pub async fn square_later(size: u32) -> Result<Self> {
    if size == 0 {
      return Err(Error::from_reason("size is zero"));
    }
    Ok(Self::square(size))
  }

  #[napi]
  pub fn area(&self) -> u32 {
    self.width * self.height
  }
}

/// Shadows names that generated code could use by accident.
mod shadowed_names {
  #![allow(dead_code, non_snake_case, non_upper_case_globals, unused_macros)]

  use super::Rectangle;

  const c: f64 = 299_792_458.0;

  fn Ok() {}

  fn Err() {}

  macro_rules! format {
    () => {};
  }

  #[napi]
  impl Rectangle {
    #[napi(factory)]
    pub async fn unit_later() -> napi::Result<Self> {
      Result::Ok(Self::square(1))
    }
  }
}
