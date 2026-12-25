use proc_macro2::TokenStream;

use super::object_fields::ObjectFieldsCodegen;
use crate::{NapiObject, NapiStruct};

impl NapiStruct {
  pub(super) fn gen_to_napi_value_obj_impl(&self, obj: &NapiObject) -> TokenStream {
    let ObjectFieldsCodegen {
      destructions,
      value_conversions,
      property_descriptors,
      conditional_setters,
      getters,
    } = self.gen_object_fields(&obj.fields, "obj");

    let destructed_fields = if obj.is_tuple {
      quote! {
        Self (#(#destructions),*)
      }
    } else {
      quote! {
        Self {#(#destructions),*}
      }
    };

    let to_napi_value_body = obj.object_to_js.then(|| {
      quote! {
        let #destructed_fields = val;

        // Convert all values first, so error handling works correctly
        #(#value_conversions)*

        let properties = [
          #(#property_descriptors),*
        ];

        let obj_ptr = napi::bindgen_prelude::create_object_with_properties(env, &properties)?;

        #(#conditional_setters)*

        Ok(obj_ptr)
      }
    });

    let from_napi_value_body = obj.object_from_js.then(|| {
      quote! {
        #[allow(unused_variables)]
        let env_wrapper = napi::bindgen_prelude::Env::from(env);
        #[allow(unused_mut)]
        let mut obj = napi::bindgen_prelude::Object::from_napi_value(env, napi_val)?;

        #(#getters)*

        let val = #destructed_fields;

        Ok(val)
      }
    });

    self.gen_object_conversion_impls(to_napi_value_body, from_napi_value_body)
  }
}
