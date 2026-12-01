use napi_derive::napi;

#[napi(copy)]
pub fn free_fn() {}

#[napi(copy)]
pub enum BadEnum {
  A,
}

#[napi(copy)]
pub const BAD_CONST: u32 = 1;

#[napi(copy)]
pub type BadType = u32;

#[napi(copy)]
mod bad_mod {
  #[napi]
  pub fn inner() {}
}

#[napi]
pub struct PlainClass {
  #[napi(copy)]
  pub bad_field: u32,
}

#[napi(copy)]
impl PlainClass {}

#[napi]
impl PlainClass {
  #[napi(copy)]
  pub fn bad_method(&self) {}
}

#[napi(copy, object)]
#[derive(Clone, Copy)]
pub struct CopyObject {
  pub a: u32,
}

#[napi(copy, array)]
#[derive(Clone, Copy)]
pub struct CopyArray(pub u32);

#[napi(copy, transparent)]
#[derive(Clone, Copy)]
pub struct CopyTransparent(pub u32);

#[napi(copy, iterator)]
#[derive(Clone, Copy)]
pub struct CopyIterator {}

#[napi(copy, async_iterator)]
#[derive(Clone, Copy)]
pub struct CopyAsyncIterator {}

#[napi(copy, custom_finalize)]
#[derive(Clone, Copy)]
pub struct CopyCustomFinalize {}

#[napi(copy, disposable)]
#[derive(Clone, Copy)]
pub struct CopyDisposable {}

#[napi(copy)]
#[derive(Clone, Copy)]
pub struct CopyWithLifetime<'a> {
  marker: std::marker::PhantomData<&'a ()>,
}

fn main() {}
