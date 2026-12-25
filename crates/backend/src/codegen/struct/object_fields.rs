use proc_macro2::{Ident, Span, TokenStream};

use super::remove_lifetime_in_type;
use crate::{
  codegen::{gen_field_name_c_string, gen_named_property_descriptor},
  NapiStruct, NapiStructField,
};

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

/// The generated code for the fields of an object, or of one structured enum variant.
#[derive(Default)]
pub(super) struct ObjectFieldsCodegen {
  /// Binds each field to a local, both to take the Rust value apart and to build it.
  pub(super) destructions: Vec<TokenStream>,
  /// Converts the fields that are always set, for the batched `property_descriptors`.
  pub(super) value_conversions: Vec<TokenStream>,
  pub(super) property_descriptors: Vec<TokenStream>,
  /// Sets each optional field only when it is `Some`, unless `use_nullable` is on.
  pub(super) conditional_setters: Vec<TokenStream>,
  /// Reads each field from the JS object into its local.
  pub(super) getters: Vec<TokenStream>,
}

impl NapiStruct {
  /// `kind` names the generated locals: `__{kind}_value_{i}` and `__{kind}_field_raw_{i}`.
  pub(super) fn gen_object_fields(
    &self,
    fields: &[NapiStructField],
    kind: &str,
  ) -> ObjectFieldsCodegen {
    let name_str = self.name.to_string();
    let mut codegen = ObjectFieldsCodegen::default();

    for (idx, field) in fields.iter().enumerate() {
      let field_js_name = &field.js_name;
      let field_name_c_string = gen_field_name_c_string(field_js_name);
      let mut ty = field.ty.clone();
      remove_lifetime_in_type(&mut ty);
      let is_optional_field = is_option_type(&ty);

      let (binding, struct_name) = match &field.name {
        syn::Member::Named(ident) => {
          let binding = format_ident!("{}_", ident);
          codegen.destructions.push(quote! { #ident: #binding });
          (binding, name_str.as_str())
        }
        syn::Member::Unnamed(i) => {
          let binding = format_ident!("arg{}", i);
          codegen.destructions.push(quote! { #binding });
          (binding, "")
        }
      };

      let read_helper = if is_optional_field && !self.use_nullable {
        // Optional with use_nullable=false: conditionally set
        codegen.conditional_setters.push(quote! {
          if let Some(inner) = #binding {
            let value = napi::bindgen_prelude::ToNapiValue::to_napi_value(env, inner)?;
            napi::bindgen_prelude::set_named_property_raw(env, obj_ptr, #field_name_c_string, value)?;
          }
        });
        quote! { from_raw_optional_field }
      } else {
        // This field is always set - use batched approach
        let value_var = Ident::new(&format!("__{kind}_value_{idx}"), Span::call_site());
        codegen.value_conversions.push(if is_optional_field {
          // Optional with use_nullable=true: set to value or null
          quote! {
            let #value_var = if let Some(inner) = #binding {
              napi::bindgen_prelude::ToNapiValue::to_napi_value(env, inner)?
            } else {
              napi::bindgen_prelude::ToNapiValue::to_napi_value(env, napi::bindgen_prelude::Null)?
            };
          }
        } else {
          quote! {
            let #value_var = napi::bindgen_prelude::ToNapiValue::to_napi_value(env, #binding)?;
          }
        });
        codegen
          .property_descriptors
          .push(gen_named_property_descriptor(
            &field_name_c_string,
            &value_var,
          ));
        quote! { from_raw_required_field }
      };

      let raw_ident = Ident::new(&format!("__{kind}_field_raw_{idx}"), Span::call_site());
      codegen.getters.push(quote! {
        let #raw_ident = napi::bindgen_prelude::get_named_property_raw(env, napi::bindgen_prelude::JsValue::raw(&obj), #field_name_c_string)?;
        let #binding: #ty = napi::bindgen_prelude::#read_helper(env, #raw_ident, #struct_name, #field_js_name)?;
      });
    }

    codegen
  }
}
