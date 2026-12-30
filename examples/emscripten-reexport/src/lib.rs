// Ships the `#[napi]` items of `napi-shared` and calls none of them. The test
// builds it without LTO, where a linker keeps an archive member only if
// something refers to it, so it checks that the registrations survive anyway.
pub use napi_shared;
