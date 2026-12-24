use convert_case::{Case, Casing};

pub fn to_case<T: AsRef<str>>(input: T, case: Case<'static>) -> String {
  if input.as_ref().starts_with('_') {
    let trimmed = input.as_ref().trim_start_matches('_');
    trimmed.to_case(case)
  } else {
    input.as_ref().to_case(case)
  }
}

/// Whether `ty` is a path to `Env`. A qualified-self path such as `<T as Trait>::Env` is not:
/// it stays an ordinary argument.
pub(crate) fn is_env_type(ty: &syn::Type) -> bool {
  matches!(
    ty,
    syn::Type::Path(syn::TypePath { qself: None, path, .. })
      if path.segments.last().is_some_and(|segment| segment.ident == "Env")
  )
}
