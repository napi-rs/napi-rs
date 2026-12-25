use proc_macro2::{Ident, Literal, Span, TokenStream};

use crate::BindgenResult;

mod r#const;
mod r#enum;
mod r#fn;
mod helper_mod;
mod r#struct;
mod r#type;

pub use r#struct::rm_raw_prefix;

pub const PROPERTY_ATTRIBUTE_DEFAULT: i32 = 0;
pub const PROPERTY_ATTRIBUTE_WRITABLE: i32 = 1 << 0;
pub const PROPERTY_ATTRIBUTE_ENUMERABLE: i32 = 1 << 1;
pub const PROPERTY_ATTRIBUTE_CONFIGURABLE: i32 = 1 << 2;
pub const PROPERTY_ATTRIBUTE_STATIC: i32 = 1 << 10;

pub trait TryToTokens {
  fn try_to_tokens(&self, tokens: &mut TokenStream) -> BindgenResult<()>;

  fn try_to_token_stream(&self) -> BindgenResult<TokenStream> {
    let mut tokens = TokenStream::default();
    self.try_to_tokens(&mut tokens)?;

    Ok(tokens)
  }
}

fn get_intermediate_ident(name: &str) -> Ident {
  let new_name = format!("{name}_c_callback");
  Ident::new(&new_name, Span::call_site())
}

/// The `napi_property_attributes` bits of a class member.
fn property_attribute_bits(writable: bool, enumerable: bool, configurable: bool) -> i32 {
  let mut attribute = PROPERTY_ATTRIBUTE_DEFAULT;
  if writable {
    attribute |= PROPERTY_ATTRIBUTE_WRITABLE;
  }
  if enumerable {
    attribute |= PROPERTY_ATTRIBUTE_ENUMERABLE;
  }
  if configurable {
    attribute |= PROPERTY_ATTRIBUTE_CONFIGURABLE;
  }
  attribute
}

/// Looks up the constructor reference of the class `js_name` in namespace `js_mod`.
fn gen_get_class_constructor(env: TokenStream, js_mod: Option<&str>, js_name: &str) -> TokenStream {
  let key = format!("{}\0{js_name}\0", js_mod.unwrap_or_default());
  let js_name = format!("{js_name}\0");
  // `napi` 3.18 and older only know the JS name, which another namespace can use too.
  quote! {
    napi::bindgen_prelude::get_class_constructor_in_env(#env, #key)
      .or_else(|| napi::bindgen_prelude::get_class_constructor_in_env(#env, #js_name))
  }
}

/// Logs a call from JavaScript. Emits nothing without the `tracing` feature.
fn gen_tracing_debug(class_js_name: Option<&str>, js_name: &str) -> TokenStream {
  if !cfg!(feature = "tracing") {
    return quote! {};
  }
  let full_name = match class_js_name {
    Some(class_js_name) => format!("{class_js_name}::{js_name}"),
    None => js_name.to_string(),
  };
  quote! {
    napi::bindgen_prelude::trace_napi_call(#full_name);
  }
}

fn js_mod_to_token_stream(js_mod: Option<&String>) -> TokenStream {
  js_mod
    .map(|i| {
      let i = format!("{i}\0");
      quote! { Some(#i) }
    })
    .unwrap_or_else(|| quote! { None })
}

fn gen_field_name_c_string(field_js_name: &str) -> TokenStream {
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

fn gen_named_property_descriptor(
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
