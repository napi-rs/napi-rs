use proc_macro2::{Ident, Literal, TokenStream};

pub(super) fn is_option_type(ty: &syn::Type) -> bool {
  if let syn::Type::Path(syn::TypePath {
    path: syn::Path { segments, .. },
    ..
  }) = ty
  {
    matches!(segments.last(), Some(last_path) if last_path.ident == "Option")
  } else {
    false
  }
}

pub(super) fn gen_field_name_c_string(field_js_name: &str) -> TokenStream {
  if field_js_name.contains('\0') {
    return quote! {
      compile_error!("napi object field names and structured enum discriminants cannot contain NUL bytes")
    };
  }

  let field_js_name_lit = Literal::string(&format!("{field_js_name}\0"));
  quote! {
    std::ffi::CStr::from_bytes_with_nul_unchecked(#field_js_name_lit.as_bytes()).as_ptr()
  }
}

pub(super) fn gen_named_property_descriptor(
  field_name_c_string: &TokenStream,
  value_var: &Ident,
) -> TokenStream {
  quote! {
    napi::bindgen_prelude::sys::napi_property_descriptor {
      utf8name: #field_name_c_string,
      name: std::ptr::null_mut(),
      method: None,
      getter: None,
      setter: None,
      value: #value_var,
      attributes: napi::bindgen_prelude::sys::PropertyAttributes::writable
        | napi::bindgen_prelude::sys::PropertyAttributes::enumerable
        | napi::bindgen_prelude::sys::PropertyAttributes::configurable,
      data: std::ptr::null_mut(),
    }
  }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn gen_raw_field_getter(
  value_ident: &Ident,
  raw_ident: &Ident,
  ty: &syn::Type,
  field_js_name: &str,
  field_name_c_string: &TokenStream,
  struct_name: &str,
  is_optional_field: bool,
  use_nullable: bool,
  obj_raw: TokenStream,
) -> TokenStream {
  let read_helper = if is_optional_field && !use_nullable {
    quote! { from_raw_optional_field }
  } else {
    quote! { from_raw_required_field }
  };

  quote! {
    let #raw_ident = napi::bindgen_prelude::get_named_property_raw(env, #obj_raw, #field_name_c_string)?;
    let #value_ident: #ty = napi::bindgen_prelude::#read_helper(env, #raw_ident, #struct_name, #field_js_name)?;
  }
}

pub(super) fn gen_optional_conditional_setter(
  value_ident: &Ident,
  field_name_c_string: &TokenStream,
  obj_raw: TokenStream,
) -> TokenStream {
  quote! {
    if let Some(inner) = #value_ident {
      let value = napi::bindgen_prelude::ToNapiValue::to_napi_value(env, inner)?;
      napi::bindgen_prelude::set_named_property_raw(env, #obj_raw, #field_name_c_string, value)?;
    }
  }
}
