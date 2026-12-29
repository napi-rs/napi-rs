use proc_macro2::{Ident, Span, TokenStream};

use crate::{
  codegen::{get_intermediate_ident, js_mod_to_token_stream},
  NapiFn,
};

impl NapiFn {
  pub(super) fn gen_fn_register(&self) -> TokenStream {
    if self.parent.is_some() || cfg!(test) {
      quote! {}
    } else {
      let name_str = self.name.to_string();
      let js_name = format!("{}\0", self.js_name);
      let name_len = self.js_name.len();
      let module_register_name = &self.register_name;
      let intermediate_ident = get_intermediate_ident(&name_str);
      let js_mod_ident = js_mod_to_token_stream(self.js_mod.as_ref());
      let cb_name = Ident::new(
        &format!("_napi_rs_internal_register_{name_str}"),
        Span::call_site(),
      );

      if self.module_exports {
        return quote! {
          #[doc(hidden)]
          #[allow(non_snake_case)]
          #[allow(clippy::all)]
          unsafe fn #cb_name(env: napi::bindgen_prelude::sys::napi_env, exports: napi::bindgen_prelude::sys::napi_value) -> napi::bindgen_prelude::Result<napi::bindgen_prelude::sys::napi_value> {
            #intermediate_ident(env, exports)?;
            Ok(exports)
          }

          #[cfg(all(not(test), not(target_family = "wasm")))]
          napi::ctor::declarative::ctor! {
            #[doc(hidden)]
            #[allow(clippy::all)]
            #[allow(non_snake_case)]
            #[ctor(unsafe)]
            fn #module_register_name() {
              napi::bindgen_prelude::register_module_export_hook(#cb_name);
            }
          }

          #[allow(clippy::all)]
          #[allow(non_snake_case)]
          #[cfg(all(not(test), target_family = "wasm"))]
          #[no_mangle]
          extern "C" fn #module_register_name() {
            napi::bindgen_prelude::register_module_export_hook(#cb_name);
          }
        };
      }

      let register_module_export_tokens = if self.no_export {
        quote! {}
      } else {
        quote! {
          #[cfg(all(not(test), not(target_family = "wasm")))]
          napi::ctor::declarative::ctor! {
            #[doc(hidden)]
            #[allow(clippy::all)]
            #[allow(non_snake_case)]
            #[ctor(unsafe)]
            fn #module_register_name() {
              napi::bindgen_prelude::register_module_export(#js_mod_ident, #js_name, #cb_name);
            }
          }

          #[doc(hidden)]
          #[allow(clippy::all)]
          #[allow(non_snake_case)]
          #[cfg(all(not(test), target_family = "wasm"))]
          #[no_mangle]
          extern "C" fn #module_register_name() {
            napi::bindgen_prelude::register_module_export(#js_mod_ident, #js_name, #cb_name);
          }
        }
      };

      quote! {
        #[doc(hidden)]
        #[allow(non_snake_case)]
        #[allow(clippy::all)]
        unsafe fn #cb_name(env: napi::bindgen_prelude::sys::napi_env) -> napi::bindgen_prelude::Result<napi::bindgen_prelude::sys::napi_value> {
          let mut fn_ptr = std::ptr::null_mut();

          napi::bindgen_prelude::check_status!(
            napi::bindgen_prelude::sys::napi_create_function(
              env,
              #js_name.as_ptr().cast(),
              #name_len as isize,
              Some(#intermediate_ident),
              std::ptr::null_mut(),
              &mut fn_ptr,
            ),
            "Failed to register function `{}`",
            #name_str,
          )?;
          Ok(fn_ptr)
        }

        #register_module_export_tokens
      }
    }
  }
}
