use proc_macro2::{Ident, Span, TokenStream};
use quote::ToTokens;

use super::{gen_member_property, rm_raw_prefix};
use crate::{
  codegen::{
    js_mod_to_token_stream, PROPERTY_ATTRIBUTE_CONFIGURABLE, PROPERTY_ATTRIBUTE_DEFAULT,
    PROPERTY_ATTRIBUTE_ENUMERABLE, PROPERTY_ATTRIBUTE_WRITABLE,
  },
  NapiClass, NapiStruct,
};

const STRUCT_FIELD_SPECIAL_CASE: &[&str] = &["Option", "Result"];

#[cfg(feature = "tracing")]
fn gen_tracing_debug(class_name: &str, method_name: &str) -> TokenStream {
  let full_name = format!("{}::{}", class_name, method_name);
  quote! {
    napi::bindgen_prelude::trace_napi_call(#full_name);
  }
}

#[cfg(not(feature = "tracing"))]
fn gen_tracing_debug(_class_name: &str, _method_name: &str) -> TokenStream {
  quote! {}
}

impl NapiStruct {
  pub(super) fn gen_helper_mod(&self, class: &NapiClass) -> TokenStream {
    let mod_name = Ident::new(&format!("__napi_helper__{}", self.name), Span::call_site());

    let ctor = if class.ctor {
      self.gen_default_ctor(class)
    } else {
      quote! {}
    };

    let dispose_fn = if class.disposable {
      let name = &self.name;
      let struct_ty = if self.has_lifetime {
        quote! { #name<'static> }
      } else {
        quote! { #name }
      };
      let js_name_nul = format!("{}\0", self.js_name);
      let tracing_debug = gen_tracing_debug(&self.js_name, "[Symbol.dispose]");
      quote! {
        extern "C" fn __napi_dispose(
          env: napi::bindgen_prelude::sys::napi_env,
          cb: napi::bindgen_prelude::sys::napi_callback_info
        ) -> napi::bindgen_prelude::sys::napi_value {
          #tracing_debug
          unsafe {
            napi::bindgen_prelude::dispose_class_instance::<#struct_ty>(env, cb, #js_name_nul)
          }
        }
      }
    } else {
      quote! {}
    };

    let mut getters_setters = self.gen_default_getters_setters(class);
    getters_setters.sort_by(|a, b| a.0.cmp(&b.0));
    let register = self.gen_register(class);

    let getters_setters_token = getters_setters.into_iter().map(|(_, token)| token);

    quote! {
      #[allow(clippy::all)]
      #[allow(non_snake_case)]
      mod #mod_name {
        use std::ptr;
        use super::*;

        #ctor
        #dispose_fn
        #(#getters_setters_token)*
        #register
      }
    }
  }

  fn gen_default_ctor(&self, class: &NapiClass) -> TokenStream {
    let name = &self.name;
    let js_name_str = &self.js_name;
    let fields_len = class.fields.len();
    let mut fields = vec![];

    for (i, field) in class.fields.iter().enumerate() {
      let ty = &field.ty;
      match &field.name {
        syn::Member::Named(ident) => fields
          .push(quote! { #ident: <#ty as napi::bindgen_prelude::FromNapiValue>::from_napi_value(env, cb.get_arg(#i))? }),
        syn::Member::Unnamed(_) => {
          fields.push(quote! { <#ty as napi::bindgen_prelude::FromNapiValue>::from_napi_value(env, cb.get_arg(#i))? });
        }
      }
    }

    let construct = if class.is_tuple {
      quote! { #name (#(#fields),*) }
    } else {
      quote! { #name {#(#fields),*} }
    };

    let is_empty_struct_hint = fields_len == 0;

    let constructor = if class.implement_iterator {
      quote! { unsafe { cb.construct_generator::<#is_empty_struct_hint, #name>(#js_name_str, #construct) } }
    } else {
      quote! { unsafe { cb.construct::<#is_empty_struct_hint, #name>(#js_name_str, #construct) } }
    };

    let tracing_debug = gen_tracing_debug(js_name_str, "constructor");

    quote! {
      extern "C" fn constructor(
        env: napi::bindgen_prelude::sys::napi_env,
        cb: napi::bindgen_prelude::sys::napi_callback_info
      ) -> napi::bindgen_prelude::sys::napi_value {
        #tracing_debug
        let _napi_native_borrow_barrier = napi::bindgen_prelude::NativeBorrowBarrier::new();
        napi::bindgen_prelude::CallbackInfo::<#fields_len>::new(env, cb, None, false)
          .and_then(|cb| #constructor)
          .unwrap_or_else(|e| {
            unsafe { napi::bindgen_prelude::JsError::from(e).throw_into(env) };
            std::ptr::null_mut::<napi::bindgen_prelude::sys::napi_value__>()
          })
      }
    }
  }

  fn gen_default_getters_setters(&self, class: &NapiClass) -> Vec<(String, TokenStream)> {
    let mut getters_setters = vec![];
    let struct_name = &self.name;
    let js_name_str = &self.js_name;

    for field in class.fields.iter() {
      let field_ident = &field.name;
      let field_name = match &field.name {
        syn::Member::Named(ident) => ident.to_string(),
        syn::Member::Unnamed(i) => format!("field{}", i.index),
      };
      let ty = &field.ty;

      let getter_name = Ident::new(
        &format!("get_{}", rm_raw_prefix(&field_name)),
        Span::call_site(),
      );
      let setter_name = Ident::new(
        &format!("set_{}", rm_raw_prefix(&field_name)),
        Span::call_site(),
      );
      let accessor_descriptor_name = Ident::new(
        &format!(
          "__napi_field_accessor_descriptor_{}",
          rm_raw_prefix(&field_name)
        ),
        Span::call_site(),
      );

      if field.getter {
        let default_to_napi_value_convert = quote! {
          let val = &mut obj.#field_ident;
          unsafe { <&mut #ty as napi::bindgen_prelude::ToNapiValue>::to_napi_value(env, val) }
        };
        let to_napi_value_convert = if let syn::Type::Path(syn::TypePath {
          path: syn::Path { segments, .. },
          ..
        }) = ty
        {
          if let Some(syn::PathSegment { ident, .. }) = segments.last() {
            if STRUCT_FIELD_SPECIAL_CASE.iter().any(|name| ident == name) {
              quote! {
                let val = obj.#field_ident.as_mut();
                unsafe { napi::bindgen_prelude::ToNapiValue::to_napi_value(env, val) }
              }
            } else {
              default_to_napi_value_convert
            }
          } else {
            default_to_napi_value_convert
          }
        } else {
          default_to_napi_value_convert
        };
        let tracing_debug = gen_tracing_debug(js_name_str, &field.js_name);
        getters_setters.push((
          field.js_name.clone(),
          quote! {
            unsafe fn #getter_name(
              env: napi::bindgen_prelude::sys::napi_env,
              this: napi::bindgen_prelude::sys::napi_value
            ) -> napi::Result<napi::bindgen_prelude::sys::napi_value> {
              #tracing_debug
              let this_ptr = unsafe {
                napi::bindgen_prelude::class_accessor_unwrap_this::<#struct_name>(env, this)?
              };
              // Held until the end of this call, so the field borrow stays exclusive
              // across return-value conversion and any re-entrant dispose finishes on exit.
              let _napi_native_borrow =
                napi::bindgen_prelude::acquire_native_borrow_with_env(env, this_ptr, true)?;
              // Reborrow anchored to `&this_ptr` so `obj` cannot unify with `'static`.
              let obj: &mut #struct_name = {
                #[inline(always)]
                #[allow(unused_unsafe)]
                unsafe fn __napi_reborrow_mut<'__napi_this, T>(
                  ptr: &'__napi_this *mut T,
                ) -> &'__napi_this mut T {
                  unsafe { &mut **ptr }
                }
                unsafe { __napi_reborrow_mut(&this_ptr) }
              };
              #to_napi_value_convert
            }
          },
        ));
      }

      if field.setter {
        let setter_tracing_debug =
          gen_tracing_debug(js_name_str, &format!("set_{}", field.js_name));
        getters_setters.push((
          field.js_name.clone(),
          quote! {
            unsafe fn #setter_name(
              env: napi::bindgen_prelude::sys::napi_env,
              this: napi::bindgen_prelude::sys::napi_value,
              value: napi::bindgen_prelude::sys::napi_value
            ) -> napi::Result<napi::bindgen_prelude::sys::napi_value> {
              #setter_tracing_debug
              let val = unsafe {
                <#ty as napi::bindgen_prelude::FromNapiValue>::from_napi_value(env, value)?
              };
              let this_ptr = unsafe {
                napi::bindgen_prelude::class_accessor_unwrap_this::<#struct_name>(env, this)?
              };
              // Held until the end of this call, so the field assignment stays exclusive
              // and any re-entrant dispose finishes on exit.
              let _napi_native_borrow =
                napi::bindgen_prelude::acquire_native_borrow_with_env(env, this_ptr, true)?;
              // Reborrow anchored to `&this_ptr` so `obj` cannot unify with `'static`.
              let obj: &mut #struct_name = {
                #[inline(always)]
                #[allow(unused_unsafe)]
                unsafe fn __napi_reborrow_mut<'__napi_this, T>(
                  ptr: &'__napi_this *mut T,
                ) -> &'__napi_this mut T {
                  unsafe { &mut **ptr }
                }
                unsafe { __napi_reborrow_mut(&this_ptr) }
              };
              obj.#field_ident = val;
              unsafe { <() as napi::bindgen_prelude::ToNapiValue>::to_napi_value(env, ()) }
            }
          },
        ));
      }

      if field.getter {
        let getter = quote! { Some(#getter_name) };
        let setter = if field.setter {
          quote! { Some(#setter_name) }
        } else {
          quote! { None }
        };
        getters_setters.push((
          field.js_name.clone(),
          quote! {
            static #accessor_descriptor_name: napi::bindgen_prelude::ClassAccessorDescriptor = napi::bindgen_prelude::ClassAccessorDescriptor {
              getter: #getter,
              setter: #setter,
            };
          },
        ));
      }
    }

    getters_setters
  }

  fn gen_register(&self, class: &NapiClass) -> TokenStream {
    let name = &self.name;
    let struct_register_name = &self.register_name;
    let js_name = format!("{}\0", self.js_name);
    let implement_iterator = class.implement_iterator;
    let mut props = vec![];

    if class.ctor {
      props.push(quote! { napi::bindgen_prelude::Property::new().with_utf8_name("constructor").unwrap().with_ctor(constructor) });
    }

    for field in class.fields.iter() {
      let field_name = match &field.name {
        syn::Member::Named(ident) => ident.to_string(),
        syn::Member::Unnamed(i) => format!("field{}", i.index),
      };

      if !field.getter {
        continue;
      }

      let js_name = &field.js_name;
      let mut attribute = PROPERTY_ATTRIBUTE_DEFAULT;
      if field.writable {
        attribute |= PROPERTY_ATTRIBUTE_WRITABLE;
      }
      if field.enumerable {
        attribute |= PROPERTY_ATTRIBUTE_ENUMERABLE;
      }
      if field.configurable {
        attribute |= PROPERTY_ATTRIBUTE_CONFIGURABLE;
      }

      let property = gen_member_property(js_name, &field.symbol_for, &field.well_known_symbol);
      let mut prop = quote! {
        #property
          .with_property_attributes(napi::bindgen_prelude::PropertyAttributes::from_bits(#attribute).unwrap())
      };

      if field.getter {
        let accessor_descriptor_name = Ident::new(
          &format!(
            "__napi_field_accessor_descriptor_{}",
            rm_raw_prefix(&field_name)
          ),
          Span::call_site(),
        );
        (quote! {
          .with_getter(napi::bindgen_prelude::class_getter_trampoline)
          .with_data(&#accessor_descriptor_name as *const _ as *mut _)
        })
        .to_tokens(&mut prop);
      }

      if field.writable && field.setter {
        let accessor_descriptor_name = Ident::new(
          &format!(
            "__napi_field_accessor_descriptor_{}",
            rm_raw_prefix(&field_name)
          ),
          Span::call_site(),
        );
        (quote! {
          .with_setter(napi::bindgen_prelude::class_setter_trampoline)
          .with_data(&#accessor_descriptor_name as *const _ as *mut _)
        })
        .to_tokens(&mut prop);
      }

      props.push(prop);
    }
    if class.disposable {
      props.push(quote! {
        napi::bindgen_prelude::Property::new()
          .with_well_known_symbol("dispose")
          .with_property_attributes(
            napi::bindgen_prelude::PropertyAttributes::Writable
              | napi::bindgen_prelude::PropertyAttributes::Configurable
          )
          .with_method(__napi_dispose)
      });
    }
    let register_disposable = if class.disposable {
      let struct_ty = if self.has_lifetime {
        quote! { #name<'static> }
      } else {
        quote! { #name }
      };
      quote! {
        napi::__private::register_disposable_class(std::any::TypeId::of::<#struct_ty>(), #js_name);
      }
    } else {
      quote! {}
    };
    let js_mod_ident = js_mod_to_token_stream(self.js_mod.as_ref());
    quote! {
      #[cfg(all(not(test), not(target_family = "wasm")))]
      napi::ctor::declarative::ctor! {
        #[allow(non_snake_case)]
        #[allow(clippy::all)]
        #[ctor(unsafe)]
        fn #struct_register_name() {
          #register_disposable
          napi::__private::register_class(std::any::TypeId::of::<#name>(), #js_mod_ident, #js_name, vec![#(#props),*], #implement_iterator);
        }
      }

      #[allow(non_snake_case)]
      #[allow(clippy::all)]
      #[cfg(all(not(test), target_family = "wasm"))]
      #[no_mangle]
      extern "C" fn #struct_register_name() {
        #register_disposable
        napi::__private::register_class(std::any::TypeId::of::<#name>(), #js_mod_ident, #js_name, vec![#(#props),*], #implement_iterator);
      }
    }
  }
}
