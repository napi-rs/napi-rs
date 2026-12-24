use proc_macro2::{Ident, Span, TokenStream};

use super::{
  object_fields::{
    gen_field_name_c_string, gen_named_property_descriptor, gen_optional_conditional_setter,
    gen_raw_field_getter, is_option_type,
  },
  remove_lifetime_in_type,
};
use crate::{NapiObject, NapiStruct};

impl NapiStruct {
  pub(super) fn gen_to_napi_value_obj_impl(&self, obj: &NapiObject) -> TokenStream {
    let name = &self.name;
    let name_str = self.name.to_string();

    let mut obj_field_getters = vec![];
    let mut field_destructions = vec![];

    // For optimized object creation: separate always-set fields from conditionally-set fields
    let mut value_conversions = vec![];
    let mut property_descriptors = vec![];
    let mut conditional_setters = vec![];
    let mut value_names = vec![];

    for (idx, field) in obj.fields.iter().enumerate() {
      let field_js_name = &field.js_name;
      let field_name_c_string = gen_field_name_c_string(field_js_name);
      let mut ty = field.ty.clone();
      remove_lifetime_in_type(&mut ty);
      let is_optional_field = is_option_type(&ty);

      // Determine if this field is always set or conditionally set
      let is_always_set = !is_optional_field || self.use_nullable;

      match &field.name {
        syn::Member::Named(ident) => {
          let alias_ident = format_ident!("{}_", ident);
          field_destructions.push(quote! { #ident: #alias_ident });

          if is_always_set {
            // This field is always set - use batched approach
            let value_var = Ident::new(&format!("__obj_value_{}", idx), Span::call_site());
            value_names.push(value_var.clone());

            if is_optional_field {
              // Optional with use_nullable=true: set to value or null
              value_conversions.push(quote! {
                let #value_var = if let Some(inner) = #alias_ident {
                  napi::bindgen_prelude::ToNapiValue::to_napi_value(env, inner)?
                } else {
                  napi::bindgen_prelude::ToNapiValue::to_napi_value(env, napi::bindgen_prelude::Null)?
                };
              });
            } else {
              // Non-optional: always set
              value_conversions.push(quote! {
                let #value_var = napi::bindgen_prelude::ToNapiValue::to_napi_value(env, #alias_ident)?;
              });
            }

            property_descriptors.push(gen_named_property_descriptor(
              &field_name_c_string,
              &value_var,
            ));
          } else {
            // Optional with use_nullable=false: conditionally set
            conditional_setters.push(gen_optional_conditional_setter(
              &alias_ident,
              &field_name_c_string,
              quote! { obj_ptr },
            ));
          }

          let raw_ident = Ident::new(&format!("__obj_field_raw_{}", idx), Span::call_site());
          obj_field_getters.push(gen_raw_field_getter(
            &alias_ident,
            &raw_ident,
            &ty,
            field_js_name,
            &field_name_c_string,
            &name_str,
            is_optional_field,
            self.use_nullable,
            quote! { napi::bindgen_prelude::JsValue::raw(&obj) },
          ));
        }
        syn::Member::Unnamed(i) => {
          let arg_name = format_ident!("arg{}", i);
          field_destructions.push(quote! { #arg_name });

          if is_always_set {
            // This field is always set - use batched approach
            let value_var = Ident::new(&format!("__obj_value_{}", idx), Span::call_site());
            value_names.push(value_var.clone());

            if is_optional_field {
              // Optional with use_nullable=true: set to value or null
              value_conversions.push(quote! {
                let #value_var = if let Some(inner) = #arg_name {
                  napi::bindgen_prelude::ToNapiValue::to_napi_value(env, inner)?
                } else {
                  napi::bindgen_prelude::ToNapiValue::to_napi_value(env, napi::bindgen_prelude::Null)?
                };
              });
            } else {
              // Non-optional: always set
              value_conversions.push(quote! {
                let #value_var = napi::bindgen_prelude::ToNapiValue::to_napi_value(env, #arg_name)?;
              });
            }

            property_descriptors.push(gen_named_property_descriptor(
              &field_name_c_string,
              &value_var,
            ));
          } else {
            // Optional with use_nullable=false: conditionally set
            conditional_setters.push(gen_optional_conditional_setter(
              &arg_name,
              &field_name_c_string,
              quote! { obj_ptr },
            ));
          }

          let raw_ident = Ident::new(&format!("__obj_field_raw_{}", idx), Span::call_site());
          obj_field_getters.push(gen_raw_field_getter(
            &arg_name,
            &raw_ident,
            &ty,
            field_js_name,
            &field_name_c_string,
            "",
            is_optional_field,
            self.use_nullable,
            quote! { napi::bindgen_prelude::JsValue::raw(&obj) },
          ));
        }
      }
    }

    let destructed_fields = if obj.is_tuple {
      quote! {
        Self (#(#field_destructions),*)
      }
    } else {
      quote! {
        Self {#(#field_destructions),*}
      }
    };

    let name_with_lifetime = if self.has_lifetime {
      quote! { #name<'_javascript_function_scope> }
    } else {
      quote! { #name }
    };
    let (from_napi_value_impl, to_napi_value_impl, validate_napi_value_impl, type_name_impl) =
      if self.has_lifetime {
        (
          quote! { impl <'_javascript_function_scope> napi::bindgen_prelude::FromNapiValue for #name<'_javascript_function_scope> },
          quote! { impl <'_javascript_function_scope> napi::bindgen_prelude::ToNapiValue for #name<'_javascript_function_scope> },
          quote! { impl <'_javascript_function_scope> napi::bindgen_prelude::ValidateNapiValue for #name<'_javascript_function_scope> },
          quote! { impl <'_javascript_function_scope> napi::bindgen_prelude::TypeName for #name<'_javascript_function_scope> },
        )
      } else {
        (
          quote! { impl napi::bindgen_prelude::FromNapiValue for #name },
          quote! { impl napi::bindgen_prelude::ToNapiValue for #name },
          quote! { impl napi::bindgen_prelude::ValidateNapiValue for #name },
          quote! { impl napi::bindgen_prelude::TypeName for #name },
        )
      };

    // Generate object creation code
    let object_creation = if conditional_setters.is_empty() {
      // All fields are always set - use fully batched approach
      quote! {
        // Convert all values first, so error handling works correctly
        #(#value_conversions)*

        let properties = [
          #(#property_descriptors),*
        ];

        let obj_ptr = napi::bindgen_prelude::create_object_with_properties(env, &properties)?;
        Ok(obj_ptr)
      }
    } else {
      // Some fields are conditionally set - use batched for always-set, then add conditionals
      quote! {
        // Convert all always-set values first
        #(#value_conversions)*

        let properties = [
          #(#property_descriptors),*
        ];

        let obj_ptr = napi::bindgen_prelude::create_object_with_properties(env, &properties)?;

        #(#conditional_setters)*

        Ok(obj_ptr)
      }
    };

    let to_napi_value = if obj.object_to_js {
      quote! {
        #[automatically_derived]
        #to_napi_value_impl {
          unsafe fn to_napi_value(env: napi::bindgen_prelude::sys::napi_env, val: #name_with_lifetime) -> napi::bindgen_prelude::Result<napi::bindgen_prelude::sys::napi_value> {
            let #destructed_fields = val;
            #object_creation
          }
        }
      }
    } else {
      quote! {}
    };

    let from_napi_value = if obj.object_from_js {
      let return_type = if self.has_lifetime {
        quote! { #name<'_javascript_function_scope> }
      } else {
        quote! { #name }
      };
      quote! {
        #[automatically_derived]
        #from_napi_value_impl {
          unsafe fn from_napi_value(
            env: napi::bindgen_prelude::sys::napi_env,
            napi_val: napi::bindgen_prelude::sys::napi_value
          ) -> napi::bindgen_prelude::Result<#return_type> {
            #[allow(unused_variables)]
            let env_wrapper = napi::bindgen_prelude::Env::from(env);
            #[allow(unused_mut)]
            let mut obj = napi::bindgen_prelude::Object::from_napi_value(env, napi_val)?;

            #(#obj_field_getters)*

            let val = #destructed_fields;

            Ok(val)
          }
        }

        #[automatically_derived]
        #validate_napi_value_impl {}
      }
    } else {
      quote! {}
    };

    quote! {
      #[automatically_derived]
      #type_name_impl {
        fn type_name() -> &'static str {
          #name_str
        }

        fn value_type() -> napi::ValueType {
          napi::ValueType::Object
        }
      }

      #to_napi_value

      #from_napi_value
    }
  }
}
