use napi_derive_backend::BindgenResult;
use proc_macro2::Span;
use syn::punctuated::Punctuated;
use syn::spanned::Spanned;
use syn::{Attribute, Meta, PatType, Token};

/// This function does a few things:
/// - parses the tokens for the given argument `p` to find the `#[napi(ts_arg_type = "MyType")]`
///   attribute and return the manually overridden type.
/// - If both the `ts_args_type` override and the `ts_arg_type` override are present, bail
///   since it should only allow one at a time.
/// - Bails if it finds the `#[napi...]` attribute but it has the wrong data.
/// - Removes the attribute from the output token stream so this
///   `pub fn add(u: u32, #[napi(ts_arg_type = "MyType")] f: String)`
///   `  `turns into
///   `pub fn add(u: u32, f: String)`
///   `  `otherwise it won't compile
pub(super) fn find_ts_arg_type_and_remove_attribute(
  p: &mut PatType,
  ts_args_type: Option<&(&str, Span)>,
) -> BindgenResult<Option<String>> {
  if let Some((ts_args_type, _)) = ts_args_type {
    if let Some(attr) = p.attrs.iter().find(|attr| attr.path().is_ident("napi")) {
      bail_span!(
        attr,
        "Found a 'ts_args_type'=\"{}\" override. Cannot use 'ts_arg_type' at the same time since they are mutually exclusive.",
        ts_args_type
      );
    }
  }
  take_napi_str_attr(&mut p.attrs, "ts_arg_type", "MyType")
}

pub(super) fn find_enum_value_and_remove_attribute(
  v: &mut syn::Variant,
) -> BindgenResult<Option<String>> {
  take_napi_str_attr(&mut v.attrs, "value", "enum-variant-value")
}

/// Removes `#[napi(key = "...")]` from `attrs` and returns its string. `example` is the
/// string shown in the error messages. Every `#[napi]` attribute must set `key`; the last one
/// wins, and the others stay in `attrs`.
fn take_napi_str_attr(
  attrs: &mut Vec<Attribute>,
  key: &str,
  example: &str,
) -> BindgenResult<Option<String>> {
  let mut found_attr: Option<(usize, String)> = None;
  for (idx, attr) in attrs.iter().enumerate() {
    if !attr.path().is_ident("napi") {
      continue;
    }
    let Meta::List(list) = &attr.meta else {
      bail_span!(
        attr,
        "Expects an assignment #[napi({} = \"{}\")]",
        key,
        example
      )
    };
    let mut value = None;
    // tokens:
    // #[napi(xxx, xxx=xxx)]
    //        ^^^^^^^^^^^^
    for meta in list.parse_args_with(Punctuated::<Meta, Token![,]>::parse_terminated)? {
      if !meta.path().is_ident(key) {
        continue;
      }
      let Meta::NameValue(name_value) = meta else {
        return Err(
          syn::Error::new(
            meta.path().span(),
            format!("Expects an assignment ({key} = \"{example}\")"),
          )
          .into(),
        );
      };
      let syn::Expr::Lit(syn::ExprLit {
        lit: syn::Lit::Str(str),
        ..
      }) = name_value.value
      else {
        return Err(syn::Error::new(name_value.value.span(), "Expects a string literal").into());
      };
      value = Some(str.value());
    }
    match value {
      Some(value) => found_attr = Some((idx, value)),
      None => bail_span!(attr, "Expects a '{}'", key),
    }
  }

  Ok(found_attr.map(|(idx, value)| {
    attrs.remove(idx);
    value
  }))
}
