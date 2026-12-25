use std::time::Duration;

use napi::{Error, Result};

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
  pub fn pick_last(values: Vec<&ClassWithFactory>) -> Result<&Self> {
    values
      .last()
      .copied()
      .ok_or_else(|| Error::from_reason("values is empty"))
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
