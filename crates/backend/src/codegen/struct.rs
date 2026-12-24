use proc_macro2::{Ident, Span, TokenStream};
use quote::ToTokens;

use crate::{BindgenResult, NapiStruct, NapiStructKind, TryToTokens};

use self::class::gen_napi_value_map_impl;

mod array;
mod class;
mod class_helper_mod;
mod r#impl;
mod object;
mod object_fields;
mod structured_enum;
mod transparent;

impl TryToTokens for NapiStruct {
  fn try_to_tokens(&self, tokens: &mut TokenStream) -> BindgenResult<()> {
    let napi_value_map_impl = self.gen_napi_value_map_impl();

    let class_helper_mod = match &self.kind {
      NapiStructKind::Class(class) => self.gen_helper_mod(class),
      _ => quote! {},
    };

    (quote! {
      #napi_value_map_impl
      #class_helper_mod
    })
    .to_tokens(tokens);

    Ok(())
  }
}

impl NapiStruct {
  fn gen_napi_value_map_impl(&self) -> TokenStream {
    match &self.kind {
      NapiStructKind::Array(array) => self.gen_napi_value_array_impl(array),
      NapiStructKind::Transparent(transparent) => self.gen_napi_value_transparent_impl(transparent),
      NapiStructKind::Class(class) if !class.ctor => gen_napi_value_map_impl(
        &self.name,
        &self.js_name,
        self.gen_to_napi_value_ctor_impl_for_non_default_constructor_struct(class),
        self.has_lifetime,
        self.type_tag.as_deref(),
        class.copy,
      ),
      NapiStructKind::Class(class) => gen_napi_value_map_impl(
        &self.name,
        &self.js_name,
        self.gen_to_napi_value_ctor_impl(class),
        self.has_lifetime,
        self.type_tag.as_deref(),
        class.copy,
      ),
      NapiStructKind::Object(obj) => self.gen_to_napi_value_obj_impl(obj),
      NapiStructKind::StructuredEnum(structured_enum) => {
        self.gen_to_napi_value_structured_enum_impl(structured_enum)
      }
    }
  }
}

/// Builds the `Property` of a class member, keyed by its `symbol_for` key, its
/// well-known symbol or its string name.
fn gen_member_property(
  js_name: &str,
  symbol_for: &Option<(String, Span)>,
  well_known_symbol: &Option<(String, Span)>,
) -> TokenStream {
  match (symbol_for, well_known_symbol) {
    // Spanned so a missing `napi9` points at the `symbol_for` attribute.
    (Some((key, span)), _) => {
      quote_spanned! { *span=> napi::symbol_for_property!(#key) }
    }
    (None, Some((name, span))) => {
      quote_spanned! { *span=> napi::bindgen_prelude::Property::new().with_well_known_symbol(#name) }
    }
    (None, None) => {
      quote! { napi::bindgen_prelude::Property::new().with_utf8_name(#js_name).unwrap() }
    }
  }
}

pub fn rm_raw_prefix(s: &str) -> &str {
  if let Some(stripped) = s.strip_prefix("r#") {
    stripped
  } else {
    s
  }
}

fn remove_lifetime_in_type(ty: &mut syn::Type) {
  if let syn::Type::Path(syn::TypePath { path, .. }) = ty {
    path.segments.iter_mut().for_each(|segment| {
      if let syn::PathArguments::AngleBracketed(ref mut args) = segment.arguments {
        args.args.iter_mut().for_each(|arg| match arg {
          syn::GenericArgument::Type(ref mut ty) => {
            remove_lifetime_in_type(ty);
          }
          syn::GenericArgument::Lifetime(lifetime) => {
            lifetime.ident = Ident::new("_", lifetime.ident.span());
          }
          _ => {}
        });
      }
    });
  }
}
