use proc_macro2::{Ident, TokenStream};
use syn::{Type, TypePath, TypeReference};

use super::args::hidden_ty_lifetime;
use crate::{codegen::gen_get_class_constructor, BindgenResult, FnKind, NapiFn};

/// Throws the error of the `Result` in `ret`, which can be any that converts to a `JsError`, or
/// evaluates `convert`, a `napi::Result` that reads the value from `ret`.
fn gen_result_conversion(ret: &Ident, convert: TokenStream) -> TokenStream {
  // The module of the function can have another `Ok` or `Err`, such as `anyhow::Ok`.
  quote! {
    match #ret {
      std::result::Result::Ok(#ret) => #convert,
      std::result::Result::Err(err) => {
        napi::bindgen_prelude::JsError::from(err).throw_into(env);
        std::result::Result::Ok(std::ptr::null_mut())
      }
    }
  }
}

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
        gen_result_conversion(ret, quote! { std::result::Result::Ok(cb.this()) })
      } else {
        quote! { std::result::Result::Ok(cb.this()) }
      };
    }

    // The reference points to an argument or into one, so its JS object is found by address.
    // An object shares its address with its first field, hence the `instanceof`. `parent` can be
    // a type without a `#[napi]` class, so nothing here may need a trait of that class.
    let class_name = self.parent_js_name.as_deref().unwrap_or_default();
    let get_class_constructor =
      gen_get_class_constructor(quote! { env }, self.js_mod.as_deref(), class_name);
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
        if let Some(ctor_ref) = #get_class_constructor {
          let mut ctor = std::ptr::null_mut();
          napi::sys::napi_get_reference_value(env, ctor_ref, &mut ctor);
          napi::sys::napi_instanceof(env, *value, ctor, &mut is_instance);
        }
        is_instance
      })
      .ok_or_else(|| napi::Error::new(napi::Status::InvalidArg, #message))
    };
    if self.is_ret_result && !self.is_async {
      gen_result_conversion(ret, value)
    } else {
      value
    }
  }

  /// Creates the JS object of the instance that a constructor or a factory returns in `ret`.
  fn gen_instance(&self, ret: &Ident) -> TokenStream {
    let js_name = &self.js_name;
    let returns_parent = matches!(
      (&self.ret, &self.parent),
      (Some(Type::Path(ty)), Some(parent))
        if ty.path.segments.last().is_some_and(|segment| segment.ident == *parent)
    );
    // An iterator class in a namespace also accepts what a class without an iterator does: to
    // return another class, and an error that only converts to a `JsError`. Outside of a
    // namespace it converts its error to a `napi::Error`.
    let in_namespace = self.js_mod.is_some();
    let is_iterator = !in_namespace || returns_parent;
    let is_generator = is_iterator && self.parent_is_generator;
    let is_async_generator = is_iterator && self.parent_is_async_generator;
    let method = if self.kind == FnKind::Constructor {
      let method = if is_generator {
        quote! { construct_generator }
      } else if is_async_generator {
        quote! { construct_async_generator }
      } else {
        quote! { construct }
      };
      let class = match &self.parent {
        Some(parent) if !self.is_ret_result => quote! { #parent },
        _ => quote! { _ },
      };
      quote! { #method::<false, #class> }
    } else if is_generator {
      quote! { generator_factory }
    } else if is_async_generator {
      quote! { async_generator_factory }
    } else {
      quote! { factory }
    };

    let converts_error = !in_namespace && (is_generator || is_async_generator);
    if !self.is_ret_result || (self.is_async && (returns_parent || !converts_error)) {
      // An async function has already rejected its promise with an error, `ret` is the value.
      quote! { cb.#method(#js_name, #ret) }
    } else if converts_error {
      quote! { cb.#method(#js_name, #ret?) }
    } else {
      gen_result_conversion(ret, quote! { cb.#method(#js_name, #ret) })
    }
  }

  pub(super) fn gen_fn_return(&self, ret: &Ident) -> BindgenResult<TokenStream> {
    if let Some(ty) = &self.ret {
      if matches!(self.kind, FnKind::Constructor | FnKind::Factory) {
        Ok(self.gen_instance(ret))
      } else if self.returns_self_ref() {
        Ok(self.gen_self_ref_return(ret))
      } else if self.is_ret_result {
        if self.is_async {
          Ok(quote! {
            <#ty as napi::bindgen_prelude::ToNapiValue>::to_napi_value(env, #ret)
          })
        } else {
          Ok(gen_result_conversion(
            ret,
            quote! { napi::bindgen_prelude::ToNapiValue::to_napi_value(env, #ret) },
          ))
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
