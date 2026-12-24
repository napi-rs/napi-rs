use proc_macro2::{Ident, Literal, TokenStream};

use crate::{NapiClass, NapiStruct};

// Generate trait implementations for given Struct.
//
// `js_name` is the class's registered JS name (`#[napi(js_name = "...")]`, or the
// Rust ident when not overridden). It is the key constructors are registered under,
// so it must be the `get_class_constructor_in_env` lookup key in `validate()` below. `name`
// stays the Rust ident and is used only for cosmetic identifiers (`type_name()`,
// error text, the content-derived type tag), which are not registry lookups.
pub(super) fn gen_napi_value_map_impl(
  name: &Ident,
  js_name: &str,
  to_napi_val_impl: TokenStream,
  has_lifetime: bool,
  type_tag: Option<&str>,
  copy: bool,
) -> TokenStream {
  let name_str = name.to_string();
  // The per-class type tag is content-derived from the class's identity string
  // (see the `impl TypeTag` body below). By default that string is
  // `crate@version::module_path::ClassName`. When the class opts in with
  // `#[napi(type_tag = "SALT")]`, the user's `SALT` REPLACES the
  // `crate@version` component (module_path + ClassName still apply), giving a
  // crate-unique salt so the tag cannot collide with an unrelated addon that
  // happens to share the same crate name@version + module path + class name.
  // Either way the derivation is a compile-time constant, so the tag stays
  // stable across process reload / dual-load, while staying per-class unique
  // because Rust forbids duplicate `module_path::ident` — so two *distinct*
  // Rust classes always get distinct tags even when they share
  // `js_name`/namespace/crate/version. The body does not name the class type,
  // so no `'static`/lifetime form of `#name` is needed for the tag.
  let type_tag_body = match type_tag {
    Some(salt) => {
      let salt_lit = Literal::string(salt);
      quote! {
        // Crate-unique salt override via `#[napi(type_tag = "...")]`: `SALT`
        // replaces the default `crate@version` identity component, giving
        // crate-level global uniqueness, while `module_path!()::ClassName`
        // still disambiguates classes so two distinct classes in the same
        // crate can never share a tag. Compile-time-constant, so the tag is
        // stable across reload / dual-load.
        napi::bindgen_prelude::type_tag_from_ident(concat!(
          #salt_lit, "::", module_path!(), "::", #name_str
        ))
      }
    }
    None => quote! {
      // Content-derived, per-class-unique class identity. `env!`/`module_path!`
      // expand at the CONSUMER crate/module expansion site, so the tag encodes
      // the class's real owning crate@version and module path. Stable across
      // reload / dual-load; distinct classes differ because Rust forbids
      // duplicate `module_path::ident`.
      napi::bindgen_prelude::type_tag_from_ident(concat!(
        env!("CARGO_PKG_NAME"), "@", env!("CARGO_PKG_VERSION"),
        "::", module_path!(), "::", #name_str
      ))
    },
  };
  let name = if has_lifetime {
    quote! { #name<'_> }
  } else {
    quote! { #name }
  };
  let value_type = if copy {
    quote! { napi::ValueType::Object }
  } else {
    quote! { napi::ValueType::Function }
  };
  let js_name_str = format!("{js_name}\0");
  let validate = quote! {
    unsafe fn validate(env: napi::sys::napi_env, napi_val: napi::sys::napi_value) -> napi::Result<napi::sys::napi_value> {
      if let Some(ctor_ref) = napi::bindgen_prelude::get_class_constructor_in_env(env, #js_name_str) {
        let mut ctor = std::ptr::null_mut();
        napi::check_status!(
          napi::sys::napi_get_reference_value(env, ctor_ref, &mut ctor),
          "Failed to get constructor reference of class `{}`",
          #name_str
        )?;
        let mut is_instance_of = false;
        napi::check_status!(
          napi::sys::napi_instanceof(env, napi_val, ctor, &mut is_instance_of),
          "Failed to get external value of class `{}`",
          #name_str
        )?;
        if is_instance_of {
          Ok(std::ptr::null_mut())
        } else {
          Err(napi::Error::new(
            napi::Status::InvalidArg,
            format!("Value is not instanceof class `{}`", #name_str)
          ))
        }
      } else {
        Err(napi::Error::new(
          napi::Status::InvalidArg,
          format!("Failed to get constructor of class `{}`", #name_str)
        ))
      }
    }
  };
  let copy_impls = if copy {
    quote! {
      #[automatically_derived]
      impl napi::bindgen_prelude::ToNapiValue for &#name {
        unsafe fn to_napi_value(
          env: napi::bindgen_prelude::sys::napi_env,
          val: Self,
        ) -> napi::bindgen_prelude::Result<napi::bindgen_prelude::sys::napi_value> {
          unsafe { napi::bindgen_prelude::to_napi_value_copy(env, val) }
        }
      }

      #[automatically_derived]
      impl napi::bindgen_prelude::ToNapiValue for &mut #name {
        unsafe fn to_napi_value(
          env: napi::bindgen_prelude::sys::napi_env,
          val: Self,
        ) -> napi::bindgen_prelude::Result<napi::bindgen_prelude::sys::napi_value> {
          unsafe { napi::bindgen_prelude::to_napi_value_copy(env, val) }
        }
      }

      #[automatically_derived]
      impl napi::bindgen_prelude::FromNapiValue for #name {
        unsafe fn from_napi_value(
          env: napi::bindgen_prelude::sys::napi_env,
          napi_val: napi::bindgen_prelude::sys::napi_value,
        ) -> napi::bindgen_prelude::Result<Self> {
          unsafe { napi::bindgen_prelude::unwrap_copy_class_value::<#name>(env, napi_val) }
        }
      }

      #[automatically_derived]
      impl napi::bindgen_prelude::ValidateNapiValue for #name {
        #validate
      }
    }
  } else {
    quote! {}
  };
  quote! {
    #[automatically_derived]
    impl napi::bindgen_prelude::TypeName for #name {
      fn type_name() -> &'static str {
        #name_str
      }

      fn value_type() -> napi::ValueType {
        #value_type
      }
    }

    #[automatically_derived]
    impl napi::bindgen_prelude::TypeName for &#name {
      fn type_name() -> &'static str {
        #name_str
      }

      fn value_type() -> napi::ValueType {
        napi::ValueType::Object
      }
    }

    #[automatically_derived]
    impl napi::bindgen_prelude::TypeName for &mut #name {
      fn type_name() -> &'static str {
        #name_str
      }

      fn value_type() -> napi::ValueType {
        napi::ValueType::Object
      }
    }

    #to_napi_val_impl

    #[automatically_derived]
    impl napi::bindgen_prelude::TypeTag for #name {
      fn type_tag() -> napi::bindgen_prelude::sys::napi_type_tag {
        // A const item makes the compiler evaluate the hash once, at compile time.
        const TYPE_TAG: napi::bindgen_prelude::sys::napi_type_tag = #type_tag_body;
        TYPE_TAG
      }
    }

    #[automatically_derived]
    impl napi::bindgen_prelude::FromNapiRef for #name {
      unsafe fn from_napi_ref(
        env: napi::bindgen_prelude::sys::napi_env,
        napi_val: napi::bindgen_prelude::sys::napi_value
      ) -> napi::bindgen_prelude::Result<&'static Self> {
        let mut wrapped_val: *mut std::ffi::c_void = std::ptr::null_mut();

        napi::bindgen_prelude::check_status!(
          napi::bindgen_prelude::sys::napi_unwrap(env, napi_val, &mut wrapped_val),
          "Failed to recover `{}` type from napi value",
          #name_str,
        )?;

        // Reject a wrong-class / prototype-spoofed `&T` argument before the
        // blind cast. `validate_type_tag` is a no-op on builds without the
        // `napi8` feature (the gate lives inside napi, since this code expands
        // in the consumer crate where `cfg(feature = "napi8")` would not see
        // napi's features).
        napi::bindgen_prelude::validate_type_tag(
          env,
          napi_val,
          &<#name as napi::bindgen_prelude::TypeTag>::type_tag(),
          #name_str,
        )?;

        // Register the shared alias guard in the active conversion scope so the
        // borrow stays tracked for as long as generated glue holds the `&T`.
        napi::bindgen_prelude::register_native_borrow_with_value(
          env,
          napi_val,
          wrapped_val.cast::<#name>(),
          false,
        )?;

        Ok(&*(wrapped_val as *const #name))
      }
    }

    #[automatically_derived]
    impl napi::bindgen_prelude::FromNapiMutRef for #name {
      unsafe fn from_napi_mut_ref(
        env: napi::bindgen_prelude::sys::napi_env,
        napi_val: napi::bindgen_prelude::sys::napi_value
      ) -> napi::bindgen_prelude::Result<&'static mut Self> {
        let mut wrapped_val: *mut std::ffi::c_void = std::ptr::null_mut();

        napi::bindgen_prelude::check_status!(
          napi::bindgen_prelude::sys::napi_unwrap(env, napi_val, &mut wrapped_val),
          "Failed to recover `{}` type from napi value",
          #name_str,
        )?;

        // Reject a wrong-class / prototype-spoofed `&mut T` argument before the
        // blind cast. `validate_type_tag` is a no-op on builds without the
        // `napi8` feature (the gate lives inside napi, since this code expands
        // in the consumer crate where `cfg(feature = "napi8")` would not see
        // napi's features).
        napi::bindgen_prelude::validate_type_tag(
          env,
          napi_val,
          &<#name as napi::bindgen_prelude::TypeTag>::type_tag(),
          #name_str,
        )?;

        // Register the exclusive alias guard in the active conversion scope so any
        // overlapping borrow of the same native value conflicts instead of aliasing.
        napi::bindgen_prelude::register_native_borrow_with_value(
          env,
          napi_val,
          wrapped_val.cast::<#name>(),
          true,
        )?;

        Ok(&mut *(wrapped_val as *mut #name))
      }
    }

    #[automatically_derived]
    impl napi::bindgen_prelude::ValidateNapiValue for &#name {
      #validate
    }

    #[automatically_derived]
    impl napi::bindgen_prelude::ValidateNapiValue for &mut #name {
      #validate
    }

    #copy_impls
  }
}

impl NapiStruct {
  pub(super) fn gen_to_napi_value_ctor_impl_for_non_default_constructor_struct(
    &self,
    class: &NapiClass,
  ) -> TokenStream {
    let name = &self.name;
    let js_name_raw = &self.js_name;
    let js_name_str = format!("{js_name_raw}\0");
    let iterator_implementation = self.gen_iterator_property(class, name);
    let async_iterator_implementation = self.gen_async_iterator_property(class, name);
    let (object_finalize_impl, to_napi_value_impl, javascript_class_ext_impl) = if self.has_lifetime
    {
      let name = quote! { #name<'_javascript_function_scope> };
      (
        quote! { impl <'_javascript_function_scope> napi::bindgen_prelude::ObjectFinalize for #name {} },
        quote! { impl <'_javascript_function_scope> napi::bindgen_prelude::ToNapiValue for #name },
        quote! { impl <'_javascript_function_scope> napi::bindgen_prelude::JavaScriptClassExt for #name },
      )
    } else {
      (
        quote! { impl napi::bindgen_prelude::ObjectFinalize for #name {} },
        quote! { impl napi::bindgen_prelude::ToNapiValue for #name },
        quote! { impl napi::bindgen_prelude::JavaScriptClassExt for #name },
      )
    };
    let finalize_trait = if class.use_custom_finalize {
      quote! {}
    } else {
      quote! {
        #[automatically_derived]
        #object_finalize_impl
      }
    };
    let pin_disposable_instance = if class.disposable {
      quote! {
        napi::bindgen_prelude::pin_disposable_in_active_frame(
          env.raw(),
          instance_value,
          wrapped_value.cast(),
        )?;
      }
    } else {
      quote! {}
    };
    quote! {
      #[automatically_derived]
      #to_napi_value_impl {
        unsafe fn to_napi_value(
          env: napi::sys::napi_env,
          val: #name
        ) -> napi::Result<napi::bindgen_prelude::sys::napi_value> {
          if let Some(ctor_ref) = napi::__private::get_class_constructor_in_env(env, #js_name_str) {
            let wrapped_value = napi::bindgen_prelude::alloc_class_value(val);
            let instance_value = napi::bindgen_prelude::new_instance::<#name>(env, wrapped_value.cast(), ctor_ref)?;
            #iterator_implementation
            #async_iterator_implementation
            Ok(instance_value)
          } else {
            Err(napi::bindgen_prelude::Error::new(
              napi::bindgen_prelude::Status::InvalidArg, format!("Failed to get constructor of class `{}` in `ToNapiValue`", #js_name_raw))
            )
          }
        }
      }

      #finalize_trait

      #[automatically_derived]
      #javascript_class_ext_impl {
        fn into_instance<'scope>(self, env: &'scope napi::Env) -> napi::Result<napi::bindgen_prelude::ClassInstance<'scope, Self>>
         {
          if let Some(ctor_ref) = napi::bindgen_prelude::get_class_constructor_in_env(env.raw(), #js_name_str) {
            unsafe {
              let wrapped_value = napi::bindgen_prelude::alloc_class_value(self);
              let instance_value = napi::bindgen_prelude::new_instance::<#name>(env.raw(), wrapped_value.cast(), ctor_ref)?;
              #pin_disposable_instance
              Ok(napi::bindgen_prelude::ClassInstance::new(instance_value, env.raw(), wrapped_value))
            }
          } else {
            Err(napi::bindgen_prelude::Error::new(
              napi::bindgen_prelude::Status::InvalidArg, format!("Failed to get constructor of class `{}`", #js_name_raw))
            )
          }
        }

        fn into_reference(self, env: napi::Env) -> napi::Result<napi::bindgen_prelude::Reference<Self>> {
          if let Some(ctor_ref) = napi::bindgen_prelude::get_class_constructor_in_env(env.raw(), #js_name_str) {
            unsafe {
              let wrapped_value = napi::bindgen_prelude::alloc_class_value(self);
              let instance_value = napi::bindgen_prelude::new_instance::<#name>(env.raw(), wrapped_value.cast(), ctor_ref)?;
              {
                let env = env.raw();
                #iterator_implementation
                #async_iterator_implementation
              }
              napi::bindgen_prelude::Reference::<#name>::from_value_ptr(wrapped_value.cast(), env.raw())
            }
          } else {
            Err(napi::bindgen_prelude::Error::new(
              napi::bindgen_prelude::Status::InvalidArg, format!("Failed to get constructor of class `{}`", #js_name_raw))
            )
          }
        }

        fn instance_of<'env, V: napi::JsValue<'env>>(env: &napi::bindgen_prelude::Env, value: &V) -> napi::bindgen_prelude::Result<bool> {
          if let Some(ctor_ref) = napi::bindgen_prelude::get_class_constructor_in_env(env.raw(), #js_name_str) {
            let mut ctor = std::ptr::null_mut();
            napi::check_status!(
              unsafe { napi::sys::napi_get_reference_value(env.raw(), ctor_ref, &mut ctor) },
              "Failed to get constructor reference of class `{}`",
              #js_name_str
            )?;
            let mut is_instance_of = false;
            napi::check_status!(
              unsafe { napi::sys::napi_instanceof(env.raw(), value.value().value, ctor, &mut is_instance_of) },
              "Failed to run instanceof for class `{}`",
              #js_name_str
            )?;
            Ok(is_instance_of)
          } else {
            Err(napi::Error::new(napi::Status::GenericFailure, format!("Failed to get constructor of class `{}`", #js_name_str)))
          }
        }
      }
    }
  }

  fn gen_iterator_property(&self, class: &NapiClass, name: &Ident) -> TokenStream {
    if !class.implement_iterator {
      return quote! {};
    }
    quote! {
      unsafe { napi::__private::create_iterator::<#name>(env, instance_value, wrapped_value); }
    }
  }

  fn gen_async_iterator_property(&self, class: &NapiClass, name: &Ident) -> TokenStream {
    if !class.implement_async_iterator {
      return quote! {};
    }
    // Note: `create_async_iterator` is NOT unsafe, unlike `create_iterator`.
    // `create_iterator` is unsafe because `ScopedGenerator<'a>` has a lifetime parameter,
    // requiring the caller to uphold lifetime invariants. `create_async_iterator` uses
    // `AsyncGenerator` whose Future must be `Send + 'static`, so all data is owned and
    // no lifetime invariants need to be upheld by the caller.
    quote! {
      napi::__private::create_async_iterator::<#name>(env, instance_value, wrapped_value);
    }
  }

  pub(super) fn gen_to_napi_value_ctor_impl(&self, class: &NapiClass) -> TokenStream {
    let name = &self.name;
    let js_name_without_null = &self.js_name;
    let js_name_str = format!("{}\0", self.js_name);

    let mut field_conversions = vec![];
    let mut field_destructions = vec![];

    for field in class.fields.iter() {
      let ty = &field.ty;

      match &field.name {
        syn::Member::Named(ident) => {
          // alias here prevents field name shadowing
          let alias_ident = format_ident!("{}_", ident);
          field_destructions.push(quote! { #ident: #alias_ident });
          field_conversions.push(
            quote! { <#ty as napi::bindgen_prelude::ToNapiValue>::to_napi_value(env, #alias_ident)? },
          );
        }
        syn::Member::Unnamed(i) => {
          let arg_name = format_ident!("arg{}", i);
          field_destructions.push(quote! { #arg_name });
          field_conversions.push(
            quote! { <#ty as napi::bindgen_prelude::ToNapiValue>::to_napi_value(env, #arg_name)? },
          );
        }
      }
    }

    let destructed_fields = if class.is_tuple {
      quote! {
        Self (#(#field_destructions),*)
      }
    } else {
      quote! {
        Self {#(#field_destructions),*}
      }
    };

    let finalize_trait = if class.use_custom_finalize {
      quote! {}
    } else if self.has_lifetime {
      quote! { impl <'_javascript_function_scope> napi::bindgen_prelude::ObjectFinalize for #name<'_javascript_function_scope> {} }
    } else {
      quote! { impl napi::bindgen_prelude::ObjectFinalize for #name {} }
    };

    let to_napi_value_impl = if self.has_lifetime {
      quote! { impl <'_javascript_function_scope> napi::bindgen_prelude::ToNapiValue for #name<'_javascript_function_scope> }
    } else {
      quote! { impl napi::bindgen_prelude::ToNapiValue for #name }
    };

    quote! {
      #[automatically_derived]
      #to_napi_value_impl {
        unsafe fn to_napi_value(
          env: napi::bindgen_prelude::sys::napi_env,
          val: #name,
        ) -> napi::bindgen_prelude::Result<napi::bindgen_prelude::sys::napi_value> {
          if let Some(ctor_ref) = napi::bindgen_prelude::get_class_constructor_in_env(env, #js_name_str) {
            let mut ctor = std::ptr::null_mut();

            napi::bindgen_prelude::check_status!(
              napi::bindgen_prelude::sys::napi_get_reference_value(env, ctor_ref, &mut ctor),
              "Failed to get constructor reference of class `{}`",
              #js_name_without_null
            )?;

            let mut instance_value = std::ptr::null_mut();
            let #destructed_fields = val;
            let args = vec![#(#field_conversions),*];

            napi::bindgen_prelude::check_status!(
              napi::bindgen_prelude::sys::napi_new_instance(env, ctor, args.len(), args.as_ptr(), &mut instance_value),
              "Failed to construct class `{}`",
              #js_name_without_null
            )?;

            Ok(instance_value)
          } else {
            Err(napi::bindgen_prelude::Error::new(
              napi::bindgen_prelude::Status::InvalidArg, format!("Failed to get constructor of class `{}`", #js_name_str))
            )
          }
        }
      }
      #finalize_trait
    }
  }
}
