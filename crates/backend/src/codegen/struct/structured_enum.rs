use proc_macro2::{Ident, Span, TokenStream};

use super::object_fields::ObjectFieldsCodegen;
use crate::{
  codegen::{gen_field_name_c_string, gen_named_property_descriptor},
  util::to_case,
  NapiStruct, NapiStructuredEnum,
};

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

      let ObjectFieldsCodegen {
        destructions,
        mut value_conversions,
        mut property_descriptors,
        conditional_setters,
        getters,
      } = self.gen_object_fields(&variant.fields, "variant");

      // First property is always the discriminant
      let discriminant_value_var = Ident::new("__discriminant_value", Span::call_site());
      value_conversions.insert(0, quote! {
        let #discriminant_value_var = napi::bindgen_prelude::ToNapiValue::to_napi_value(env, #variant_name_str)?;
      });
      property_descriptors.insert(
        0,
        gen_named_property_descriptor(&discriminant_c_string, &discriminant_value_var),
      );

      let destructed_fields = if variant.is_tuple {
        quote! {
          Self::#variant_name (#(#destructions),*)
        }
      } else {
        quote! {
          Self::#variant_name {#(#destructions),*}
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
          #(#getters)*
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
