use proc_macro2::TokenStream;

use super::{object_fields::is_option_type, remove_lifetime_in_type};
use crate::{NapiArray, NapiStruct};

impl NapiStruct {
  pub(super) fn gen_napi_value_array_impl(&self, array: &NapiArray) -> TokenStream {
    let mut obj_field_setters = vec![];
    let mut obj_field_getters = vec![];
    let mut field_destructions = vec![];

    for field in array.fields.iter() {
      let mut ty = field.ty.clone();
      remove_lifetime_in_type(&mut ty);
      let is_optional_field = is_option_type(&ty);

      if let syn::Member::Unnamed(i) = &field.name {
        let arg_name = format_ident!("arg{}", i);
        let field_index = i.index;
        field_destructions.push(quote! { #arg_name });
        if is_optional_field {
          obj_field_setters.push(match self.use_nullable {
            false => quote! {
              if #arg_name.is_some() {
                array.set(#field_index, #arg_name)?;
              }
            },
            true => quote! {
              if let Some(#arg_name) = #arg_name {
                array.set(#field_index, #arg_name)?;
              } else {
                array.set(#field_index, napi::bindgen_prelude::Null)?;
              }
            },
          });
        } else {
          obj_field_setters.push(quote! { array.set(#field_index, #arg_name)?; });
        }
        if is_optional_field && !self.use_nullable {
          obj_field_getters.push(quote! { let #arg_name: #ty = array.get(#field_index)?; });
        } else {
          obj_field_getters.push(quote! {
            let #arg_name: #ty = array.get(#field_index)?.ok_or_else(|| napi::bindgen_prelude::Error::new(
              napi::bindgen_prelude::Status::InvalidArg,
              format!("Failed to get element with index `{}`", #field_index),
            ))?;
          });
        }
      }
    }

    let destructed_fields = quote! {
      Self (#(#field_destructions),*)
    };

    let array_len = array.fields.len() as u32;

    let to_napi_value_body = array.object_to_js.then(|| {
      quote! {
        #[allow(unused_variables)]
        let env_wrapper = napi::bindgen_prelude::Env::from(env);
        #[allow(unused_mut)]
        let mut array = env_wrapper.create_array(#array_len)?;

        let #destructed_fields = val;
        #(#obj_field_setters)*

        napi::bindgen_prelude::Array::to_napi_value(env, array)
      }
    });

    let from_napi_value_body = array.object_from_js.then(|| {
      quote! {
        #[allow(unused_variables)]
        let env_wrapper = napi::bindgen_prelude::Env::from(env);
        #[allow(unused_mut)]
        let mut array = napi::bindgen_prelude::Array::from_napi_value(env, napi_val)?;

        #(#obj_field_getters)*

        let val = #destructed_fields;

        Ok(val)
      }
    });

    self.gen_object_conversion_impls(to_napi_value_body, from_napi_value_body)
  }
}
