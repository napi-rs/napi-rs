use proc_macro2::{Ident, Span, TokenStream};

use super::{
  object_fields::{
    gen_field_name_c_string, gen_named_property_descriptor, gen_optional_conditional_setter,
    gen_raw_field_getter, is_option_type,
  },
  remove_lifetime_in_type,
};
use crate::{util::to_case, NapiStruct, NapiStructuredEnum};

impl NapiStruct {
  pub(super) fn gen_to_napi_value_structured_enum_impl(
    &self,
    structured_enum: &NapiStructuredEnum,
  ) -> TokenStream {
    let name = &self.name;
    let name_str = self.name.to_string();
    let discriminant = structured_enum.discriminant.as_str();
    let discriminant_c_string = gen_field_name_c_string(discriminant);

    let mut variant_arm_setters = vec![];
    let mut variant_arm_getters = vec![];

    for variant in structured_enum.variants.iter() {
      let variant_name = &variant.name;
      let mut variant_name_str = variant_name.to_string();
      if let Some(case) = structured_enum.discriminant_case {
        variant_name_str = to_case(variant_name_str, case);
      }

      let mut obj_field_getters = vec![];
      let mut field_destructions = vec![];

      // For optimized object creation
      let mut value_conversions = vec![];
      let mut property_descriptors = vec![];
      let mut conditional_setters = vec![];

      // First property is always the discriminant
      let discriminant_value_var = Ident::new("__discriminant_value", Span::call_site());
      value_conversions.push(quote! {
        let #discriminant_value_var = napi::bindgen_prelude::ToNapiValue::to_napi_value(env, #variant_name_str)?;
      });
      property_descriptors.push(gen_named_property_descriptor(
        &discriminant_c_string,
        &discriminant_value_var,
      ));

      for (idx, field) in variant.fields.iter().enumerate() {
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
              let value_var = Ident::new(&format!("__variant_value_{}", idx), Span::call_site());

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

            let raw_ident = Ident::new(&format!("__variant_field_raw_{}", idx), Span::call_site());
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
              let value_var = Ident::new(&format!("__variant_value_{}", idx), Span::call_site());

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

            let raw_ident = Ident::new(&format!("__variant_field_raw_{}", idx), Span::call_site());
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

      let destructed_fields = if variant.is_tuple {
        quote! {
          Self::#variant_name (#(#field_destructions),*)
        }
      } else {
        quote! {
          Self::#variant_name {#(#field_destructions),*}
        }
      };

      // Generate object creation for this variant
      let variant_object_creation = if conditional_setters.is_empty() {
        // All fields are always set - use fully batched approach
        quote! {
          #(#value_conversions)*

          let properties = [
            #(#property_descriptors),*
          ];

          napi::bindgen_prelude::create_object_with_properties(env, &properties)
        }
      } else {
        // Some fields are conditionally set
        quote! {
          #(#value_conversions)*

          let properties = [
            #(#property_descriptors),*
          ];

          let obj_ptr = napi::bindgen_prelude::create_object_with_properties(env, &properties)?;

          #(#conditional_setters)*

          Ok(obj_ptr)
        }
      };

      variant_arm_setters.push(quote! {
        #destructed_fields => {
          #variant_object_creation
        },
      });

      variant_arm_getters.push(quote! {
        #variant_name_str => {
          #(#obj_field_getters)*
          #destructed_fields
        },
      })
    }

    let to_napi_value = if structured_enum.object_to_js {
      quote! {
        impl napi::bindgen_prelude::ToNapiValue for #name {
          unsafe fn to_napi_value(env: napi::bindgen_prelude::sys::napi_env, val: #name) -> napi::bindgen_prelude::Result<napi::bindgen_prelude::sys::napi_value> {
            match val {
              #(#variant_arm_setters)*
            }
          }
        }
      }
    } else {
      quote! {}
    };

    let from_napi_value = if structured_enum.object_from_js {
      quote! {
        impl napi::bindgen_prelude::FromNapiValue for #name {
          unsafe fn from_napi_value(
            env: napi::bindgen_prelude::sys::napi_env,
            napi_val: napi::bindgen_prelude::sys::napi_value
          ) -> napi::bindgen_prelude::Result<Self> {
            #[allow(unused_variables)]
            let env_wrapper = napi::bindgen_prelude::Env::from(env);
            #[allow(unused_mut)]
            let mut obj = napi::bindgen_prelude::Object::from_napi_value(env, napi_val)?;
            let __discriminant_raw = napi::bindgen_prelude::get_named_property_raw(
              env,
              napi::bindgen_prelude::JsValue::raw(&obj),
              #discriminant_c_string,
            )?;
            let type_: String = napi::bindgen_prelude::from_raw_required_field(
              env,
              __discriminant_raw,
              #name_str,
              #discriminant,
            )?;
            let val = match type_.as_str() {
              #(#variant_arm_getters)*
              _ => return Err(napi::bindgen_prelude::Error::new(
                napi::bindgen_prelude::Status::InvalidArg,
                format!("Unknown variant `{}`", type_),
              )),
            };

            Ok(val)
          }
        }

        impl napi::bindgen_prelude::ValidateNapiValue for #name {}
      }
    } else {
      quote! {}
    };

    quote! {
      impl napi::bindgen_prelude::TypeName for #name {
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
