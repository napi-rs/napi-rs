use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, Ordering};

use proc_macro2::{Ident, Span, TokenStream};
use quote::ToTokens;

use super::gen_member_property;
use crate::{
  codegen::{
    get_intermediate_ident, js_mod_to_token_stream, PROPERTY_ATTRIBUTE_CONFIGURABLE,
    PROPERTY_ATTRIBUTE_DEFAULT, PROPERTY_ATTRIBUTE_ENUMERABLE, PROPERTY_ATTRIBUTE_STATIC,
    PROPERTY_ATTRIBUTE_WRITABLE,
  },
  BindgenResult, FnKind, NapiImpl, TryToTokens,
};

static NAPI_IMPL_ID: AtomicU32 = AtomicU32::new(0);

impl TryToTokens for NapiImpl {
  fn try_to_tokens(&self, tokens: &mut TokenStream) -> BindgenResult<()> {
    self.gen_helper_mod()?.to_tokens(tokens);

    Ok(())
  }
}

impl NapiImpl {
  fn gen_helper_mod(&self) -> BindgenResult<TokenStream> {
    if cfg!(test) {
      return Ok(quote! {});
    }

    let name = &self.name;
    let name_str = self.name.to_string();
    let js_name = format!("{}\0", self.js_name);
    let mod_name = Ident::new(
      &format!(
        "__napi_impl_helper_{}_{}",
        name_str,
        NAPI_IMPL_ID.fetch_add(1, Ordering::SeqCst)
      ),
      Span::call_site(),
    );

    let register_name = &self.register_name;

    let mut methods = vec![];
    let mut props = HashMap::new();
    let mut accessor_descriptors = HashMap::new();
    let mut accessor_descriptor_count = 0u32;

    for item in self.items.iter() {
      let item_str = item.name.to_string();
      let intermediate_name = get_intermediate_ident(&item_str);
      methods.push(item.try_to_token_stream()?);

      let mut attribute = PROPERTY_ATTRIBUTE_DEFAULT;
      if item.writable {
        attribute |= PROPERTY_ATTRIBUTE_WRITABLE;
      }
      if item.enumerable {
        attribute |= PROPERTY_ATTRIBUTE_ENUMERABLE;
      }
      if item.configurable {
        attribute |= PROPERTY_ATTRIBUTE_CONFIGURABLE;
      }
      let is_static =
        item.fn_self.is_none() && matches!(item.kind, FnKind::Normal | FnKind::Factory);
      if is_static {
        attribute |= PROPERTY_ATTRIBUTE_STATIC;
      }

      // String, registry symbol and well-known symbol keys, and static and
      // instance members, are distinct.
      let property_key = (
        item.symbol_for.is_some(),
        item.well_known_symbol.is_some(),
        item
          .symbol_for
          .as_ref()
          .or(item.well_known_symbol.as_ref())
          .map_or(&item.js_name, |(name, _)| name),
        is_static,
      );
      let property = gen_member_property(&item.js_name, &item.symbol_for, &item.well_known_symbol);
      let prop = props.entry(property_key).or_insert_with(|| {
        quote! {
          #property.with_property_attributes(napi::bindgen_prelude::PropertyAttributes::from_bits(#attribute).unwrap())
        }
      });

      let accessor_descriptor_ident =
        if matches!(item.kind, FnKind::Getter | FnKind::Setter) && !item.is_async {
          let entry = accessor_descriptors.entry(property_key).or_insert_with(|| {
            let ident = Ident::new(
              &format!("__napi_accessor_descriptor_{accessor_descriptor_count}"),
              Span::call_site(),
            );
            accessor_descriptor_count += 1;
            (ident, None, None)
          });
          match item.kind {
            FnKind::Getter => {
              entry.1 = Some(intermediate_name.clone());
            }
            FnKind::Setter => {
              entry.2 = Some(intermediate_name.clone());
            }
            _ => {}
          }
          Some(entry.0.clone())
        } else {
          None
        };

      let appendix = match item.kind {
        FnKind::Constructor => quote! { .with_ctor(#intermediate_name) },
        FnKind::Getter if accessor_descriptor_ident.is_some() => {
          let accessor_descriptor_ident = accessor_descriptor_ident.as_ref().unwrap();
          quote! {
            .with_getter(napi::bindgen_prelude::class_getter_trampoline)
            .with_data(&#accessor_descriptor_ident as *const _ as *mut _)
          }
        }
        FnKind::Setter if accessor_descriptor_ident.is_some() => {
          let accessor_descriptor_ident = accessor_descriptor_ident.as_ref().unwrap();
          quote! {
            .with_setter(napi::bindgen_prelude::class_setter_trampoline)
            .with_data(&#accessor_descriptor_ident as *const _ as *mut _)
          }
        }
        FnKind::Getter => quote! { .with_getter(#intermediate_name) },
        FnKind::Setter => quote! { .with_setter(#intermediate_name) },
        // Static members carry `PROPERTY_ATTRIBUTE_STATIC` in `attribute`.
        _ => quote! { .with_method(#intermediate_name) },
      };

      appendix.to_tokens(prop);
    }

    let mut props: Vec<_> = props.into_iter().collect();
    props.sort_by_key(|(_, prop)| prop.to_string());
    let props = props.into_iter().map(|(_, prop)| prop);
    let props_wasm = props.clone();
    let mut accessor_descriptors: Vec<_> = accessor_descriptors.into_values().collect();
    accessor_descriptors.sort_by_key(|(ident, _, _)| ident.to_string());
    let accessor_descriptors = accessor_descriptors
      .into_iter()
      .map(|(ident, getter, setter)| {
        let getter = getter
          .map(|getter| quote! { Some(#getter) })
          .unwrap_or_else(|| quote! { None });
        let setter = setter
          .map(|setter| quote! { Some(#setter) })
          .unwrap_or_else(|| quote! { None });
        quote! {
          static #ident: napi::bindgen_prelude::ClassAccessorDescriptor = napi::bindgen_prelude::ClassAccessorDescriptor {
            getter: #getter,
            setter: #setter,
          };
        }
      });
    let js_mod_ident = js_mod_to_token_stream(self.js_mod.as_ref());
    Ok(quote! {
      #[allow(non_snake_case)]
      #[allow(clippy::all)]
      mod #mod_name {
        use super::*;
        #(#accessor_descriptors)*
        #(#methods)*

        #[cfg(all(not(test), not(target_family = "wasm")))]
        napi::ctor::declarative::ctor! {
          #[ctor(unsafe)]
          fn #register_name() {
            napi::__private::register_class(std::any::TypeId::of::<#name>(), #js_mod_ident, #js_name, vec![#(#props),*], false);
          }
        }

        #[cfg(all(not(test), target_family = "wasm"))]
        #[no_mangle]
        extern "C" fn #register_name() {
          napi::__private::register_class(std::any::TypeId::of::<#name>(), #js_mod_ident, #js_name, vec![#(#props_wasm),*], false);
        }
      }
    })
  }
}
