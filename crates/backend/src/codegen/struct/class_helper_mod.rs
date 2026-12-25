use proc_macro2::{Ident, Span, TokenStream};
use quote::ToTokens;

use super::{gen_member_property, rm_raw_prefix};
use crate::{
  codegen::{gen_tracing_debug, js_mod_to_token_stream, property_attribute_bits},
  NapiClass, NapiStruct,
};

/// Prefix of the static that holds a field's getter and setter.
const ACCESSOR_DESCRIPTOR_PREFIX: &str = "__napi_field_accessor_descriptor";

const STRUCT_FIELD_SPECIAL_CASE: &[&str] = &["Option", "Result"];

/// `{prefix}_{field}`, with `field{i}` for the fields of a tuple struct.
fn field_accessor_ident(prefix: &str, field: &syn::Member) -> Ident {
  let field_name = match field {
    syn::Member::Named(ident) => ident.to_string(),
    syn::Member::Unnamed(i) => format!("field{}", i.index),
  };
  Ident::new(
    &format!("{prefix}_{}", rm_raw_prefix(&field_name)),
    Span::call_site(),
  )
}

impl NapiStruct {
  pub(super) fn gen_helper_mod(&self, class: &NapiClass) -> TokenStream {
    let class = &class.to_helper_mod();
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
      let tracing_debug = gen_tracing_debug(Some(&self.js_name), "[Symbol.dispose]");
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
    } else if class.implement_async_iterator {
      quote! { unsafe { cb.construct_async_generator::<#is_empty_struct_hint, #name>(#js_name_str, #construct) } }
    } else {
      quote! { unsafe { cb.construct::<#is_empty_struct_hint, #name>(#js_name_str, #construct) } }
    };

    let tracing_debug = gen_tracing_debug(Some(js_name_str), "constructor");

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
    let borrow_this = quote! {
      let this_ptr = unsafe {
        napi::bindgen_prelude::class_accessor_unwrap_this::<#struct_name>(env, this)?
      };
      // Held until the end of this call, so the field borrow or assignment stays exclusive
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
    };

    for field in class.fields.iter() {
      let field_ident = &field.name;
      let ty = &field.ty;

      let getter_name = field_accessor_ident("get", field_ident);
      let setter_name = field_accessor_ident("set", field_ident);
      let accessor_descriptor_name = field_accessor_ident(ACCESSOR_DESCRIPTOR_PREFIX, field_ident);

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
        let tracing_debug = gen_tracing_debug(Some(js_name_str), &field.js_name);
        getters_setters.push((
          field.js_name.clone(),
          quote! {
            unsafe fn #getter_name(
              env: napi::bindgen_prelude::sys::napi_env,
              this: napi::bindgen_prelude::sys::napi_value
            ) -> napi::Result<napi::bindgen_prelude::sys::napi_value> {
              #tracing_debug
              #borrow_this
              #to_napi_value_convert
            }
          },
        ));
      }

      if field.setter {
        let setter_tracing_debug =
          gen_tracing_debug(Some(js_name_str), &format!("set_{}", field.js_name));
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
              #borrow_this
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
      // The data tells `napi` that this constructor does not check `___CALL_FROM_FACTORY`, unlike
      // that of an `impl`.
      props.push(quote! {
        napi::bindgen_prelude::Property::new()
          .with_utf8_name("constructor")
          .unwrap()
          .with_ctor(constructor)
          .with_data(constructor as *mut _)
      });
    }

    for field in class.fields.iter() {
      if !field.getter {
        continue;
      }

      let js_name = &field.js_name;
      let attribute = property_attribute_bits(field.writable, field.enumerable, field.configurable);
      let property = gen_member_property(js_name, &field.symbol_for, &field.well_known_symbol);
      let accessor_descriptor_name = field_accessor_ident(ACCESSOR_DESCRIPTOR_PREFIX, &field.name);
      let mut prop = quote! {
        #property
          .with_property_attributes(napi::bindgen_prelude::PropertyAttributes::from_bits(#attribute).unwrap())
          .with_getter(napi::bindgen_prelude::class_getter_trampoline)
          .with_data(&#accessor_descriptor_name as *const _ as *mut _)
      };

      if field.writable && field.setter {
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
