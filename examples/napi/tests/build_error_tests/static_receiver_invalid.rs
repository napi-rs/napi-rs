use napi_derive::napi;

#[napi]
pub struct StaticReceiver {}

#[napi]
impl StaticReceiver {
  #[napi]
  pub fn sync_ref(&'static self) {}
}

#[napi]
impl StaticReceiver {
  #[napi]
  pub fn sync_mut(&'static mut self) {}
}

#[napi]
impl StaticReceiver {
  #[napi]
  pub async fn async_ref(&'static self) {}
}

#[napi]
impl StaticReceiver {
  #[napi]
  pub async fn async_mut(&'static mut self) {}
}

#[napi]
impl StaticReceiver {
  #[napi]
  pub unsafe fn unsafe_sync_ref(&'static self) {}
}

#[napi]
impl StaticReceiver {
  #[napi]
  pub unsafe fn unsafe_sync_mut(&'static mut self) {}
}

#[napi]
impl StaticReceiver {
  #[napi]
  pub async unsafe fn unsafe_async_ref(&'static self) {}
}

#[napi]
impl StaticReceiver {
  #[napi]
  pub async unsafe fn unsafe_async_mut(&'static mut self) {}
}

#[napi]
impl StaticReceiver {
  #[napi(getter)]
  pub fn sync_getter_ref(&'static self) -> u32 {
    0
  }
}

#[napi]
impl StaticReceiver {
  #[napi(getter)]
  pub fn sync_getter_mut(&'static mut self) -> u32 {
    0
  }
}

#[napi]
impl StaticReceiver {
  #[napi(setter)]
  pub fn set_sync_setter_ref(&'static self, _v: u32) {}
}

#[napi]
impl StaticReceiver {
  #[napi(setter)]
  pub fn set_sync_setter_mut(&'static mut self, _v: u32) {}
}

#[napi]
impl StaticReceiver {
  #[napi(getter)]
  pub async fn async_getter_ref(&'static self) -> u32 {
    0
  }
}

#[napi]
impl StaticReceiver {
  #[napi(getter)]
  pub async unsafe fn async_getter_mut(&'static mut self) -> u32 {
    0
  }
}

#[napi]
impl StaticReceiver {
  #[napi(setter)]
  pub async fn set_async_setter_ref(&'static self, _v: u32) {}
}

#[napi]
impl StaticReceiver {
  #[napi(setter)]
  pub async unsafe fn set_async_setter_mut(&'static mut self, _v: u32) {}
}

fn main() {}
