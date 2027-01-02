use napi_derive_backend::{BindgenResult, Napi};

pub fn prepare_type_def_file() -> BindgenResult<()> {
  Ok(())
}

pub fn output_type_def(_napi: &Napi, _skip_typescript: bool) -> BindgenResult<()> {
  Ok(())
}
