use proc_macro2::{Ident, TokenStream};
use syn::{Type, TypePath, TypeReference};

use super::args::hidden_ty_lifetime;
use crate::{BindgenResult, FnKind, NapiFn};

impl NapiFn {
  /// Whether the method returns `&Self` or `&mut Self` with an elided lifetime. That is the
  /// receiver's lifetime, or that of the one argument with a reference when there is no receiver.
  pub(super) fn returns_self_ref(&self) -> bool {
    let Some(Type::Reference(TypeReference {
      lifetime: None,
      elem,
      ..
    })) = &self.ret
    else {
      return false;
    };
    // In a `macro_rules!` body, `&$t` holds the `$t:ty` fragment in a group.
    let mut elem = &**elem;
    while let Type::Group(group) = elem {
      elem = &group.elem;
    }
    matches!(elem, Type::Path(TypePath { qself: None, path, .. }) if path.is_ident("Self"))
  }

  /// Converts the `&Self` or `&mut Self` in `ret`, or a sync method's `Result` of it.
  fn gen_self_ref_return(&self, ret: &Ident) -> TokenStream {
    let parent = &self.parent;
    if self.fn_self.is_some() {
      return if self.is_async {
        // `cb.this()` is dead once the callback has returned. The borrow scope keeps the object
        // alive until the promise is settled.
        quote! {
          napi::bindgen_prelude::Reference::<#parent>::from_value_ptr(this_ptr.cast(), env)
            .and_then(|this| napi::bindgen_prelude::ToNapiValue::to_napi_value(env, this))
        }
      } else if self.is_ret_result {
        quote! { #ret.map(|_| cb.this()) }
      } else {
        quote! { Ok(cb.this()) }
      };
    }

    // The reference points to an argument or into one, so its JS object is found by address.
    // An object shares its address with its first field, hence the `instanceof`. `parent` can be
    // a type without a `#[napi]` class, so nothing here may need a trait of that class.
    let class_name = self.parent_js_name.as_deref().unwrap_or_default();
    let class_key = format!("{class_name}\0");
    let message = format!(
      "The value returned by `{class_name}.{}` does not belong to a live JavaScript object",
      self.js_name,
    );
    let value = quote! {
      napi::bindgen_prelude::Reference::<#parent>::from_value_ptr(
        #ret as *const #parent as *mut std::ffi::c_void,
        env,
      )
      .and_then(|value| napi::bindgen_prelude::ToNapiValue::to_napi_value(env, value))
      .ok()
      .filter(|value| {
        let mut is_instance = false;
        if let Some(ctor_ref) = napi::bindgen_prelude::get_class_constructor_in_env(env, #class_key) {
          let mut ctor = std::ptr::null_mut();
          napi::sys::napi_get_reference_value(env, ctor_ref, &mut ctor);
          napi::sys::napi_instanceof(env, *value, ctor, &mut is_instance);
        }
        is_instance
      })
      .ok_or_else(|| napi::Error::new(napi::Status::InvalidArg, #message))
    };
    if self.is_ret_result && !self.is_async {
      quote! { #ret.and_then(|#ret| #value) }
    } else {
      value
    }
  }

  pub(super) fn gen_fn_return(&self, ret: &Ident) -> BindgenResult<TokenStream> {
    let js_name = &self.js_name;

    if let Some(ty) = &self.ret {
      if self.kind == FnKind::Constructor {
        let parent = self
          .parent
          .as_ref()
          .expect("Parent must exist for constructor");
        if self.is_ret_result {
          if self.parent_is_generator {
            Ok(quote! { cb.construct_generator::<false, _>(#js_name, #ret?) })
          } else if self.parent_is_async_generator {
            Ok(quote! { cb.construct_async_generator::<false, _>(#js_name, #ret?) })
          } else {
            Ok(quote! {
              match #ret {
                Ok(value) => {
                  cb.construct::<false, _>(#js_name, value)
                }
                Err(err) => {
                  napi::bindgen_prelude::JsError::from(err).throw_into(env);
                  Ok(std::ptr::null_mut())
                }
              }
            })
          }
        } else if self.parent_is_generator {
          Ok(quote! { cb.construct_generator::<false, #parent>(#js_name, #ret) })
        } else if self.parent_is_async_generator {
          Ok(quote! { cb.construct_async_generator::<false, #parent>(#js_name, #ret) })
        } else {
          Ok(quote! { cb.construct::<false, #parent>(#js_name, #ret) })
        }
      } else if self.kind == FnKind::Factory {
        if self.is_ret_result {
          if self.parent_is_generator {
            Ok(quote! { cb.generator_factory(#js_name, #ret?) })
          } else if self.parent_is_async_generator {
            Ok(quote! { cb.async_generator_factory(#js_name, #ret?) })
          } else if self.is_async {
            Ok(quote! { cb.factory(#js_name, #ret) })
          } else {
            Ok(quote! {
              match #ret {
                Ok(value) => {
                  cb.factory(#js_name, value)
                }
                Err(err) => {
                  napi::bindgen_prelude::JsError::from(err).throw_into(env);
                  Ok(std::ptr::null_mut())
                }
              }
            })
          }
        } else if self.parent_is_generator {
          Ok(quote! { cb.generator_factory(#js_name, #ret) })
        } else if self.parent_is_async_generator {
          Ok(quote! { cb.async_generator_factory(#js_name, #ret) })
        } else {
          Ok(quote! { cb.factory(#js_name, #ret) })
        }
      } else if self.returns_self_ref() {
        Ok(self.gen_self_ref_return(ret))
      } else if self.is_ret_result {
        if self.is_async {
          Ok(quote! {
            <#ty as napi::bindgen_prelude::ToNapiValue>::to_napi_value(env, #ret)
          })
        } else {
          Ok(quote! {
            match #ret {
              Ok(value) => napi::bindgen_prelude::ToNapiValue::to_napi_value(env, value),
              Err(err) => {
                napi::bindgen_prelude::JsError::from(err).throw_into(env);
                Ok(std::ptr::null_mut())
              },
            }
          })
        }
      } else {
        let mut return_ty = ty.clone();
        hidden_ty_lifetime(&mut return_ty)?;
        Ok(quote! {
          <#return_ty as napi::bindgen_prelude::ToNapiValue>::to_napi_value(env, #ret)
        })
      }
    } else {
      Ok(quote! {
        <() as napi::bindgen_prelude::ToNapiValue>::to_napi_value(env, ())
      })
    }
  }
}
