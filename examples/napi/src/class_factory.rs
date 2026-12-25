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
}
