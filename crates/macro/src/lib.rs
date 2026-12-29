#[cfg(feature = "compat-mode")]
mod compat_macro;
mod expand;
#[cfg(not(feature = "noop"))]
mod parser;

#[cfg(not(feature = "noop"))]
#[macro_use]
extern crate napi_derive_backend;
#[macro_use]
extern crate quote;

use std::env;

use proc_macro::TokenStream;
#[cfg(feature = "compat-mode")]
use syn::fold::Fold;
use syn::{parse_macro_input, ItemFn};

/// ```ignore
/// #[napi]
/// fn test(name: String) {
///   "hello" + name
/// }
/// ```
///
/// # Class inheritance: `#[napi(extends = Parent)]`
///
/// A class can extend one other `#[napi]` class by embedding it, by value, as
/// its first field of a `#[repr(C)]` struct:
///
/// ```ignore
/// #[napi]
/// pub struct Animal { pub name: String }
///
/// #[napi(extends = Animal)]
/// #[repr(C)]
/// pub struct Dog { parent: Animal, pub breed: String }
///
/// #[napi]
/// impl Dog {
///   #[napi(factory)]
///   pub fn create(name: String, breed: String) -> Self {
///     Self { parent: Animal { name }, breed }
///   }
/// }
/// ```
///
/// `Dog.prototype` inherits from `Animal.prototype`, so `dog instanceof Animal`
/// holds and a `Dog` gets `Animal`'s fields, getters/setters and `&self` /
/// `&mut self` methods. Only instances inherit:
///
/// - The child cannot have a constructor; create it with a `factory`.
/// - Statics and factories are not inherited, and `Dog` does not extend
///   `Animal` as a class. TypeScript declarations emit
///   `interface Dog extends Animal {}`, not `class Dog extends Animal`.
/// - Methods taking a `Reference<Animal>` or a typed `This<T>`, and functions
///   taking `&Animal` (or a `#[napi(copy)]` `Animal` by value), still require an
///   exact `Animal`. When `Animal` has such methods, the declaration is
///   `interface Dog extends globalThis.Omit<Animal, ...> {}`
///   so they are left out of `Dog`'s type. A property whose setter is
///   exact-only but whose getter is not stays on `Dog` as `readonly`. A
///   `Reference` to another class is an ordinary argument and does not make a
///   method exact-only. In every class, a method with a receiver rejects a
///   `Reference` argument that is the receiver itself. This covers an argument
///   whose type is a `Reference` directly, not one inside an `Option`, a
///   container or a type alias.
///   Note that `x instanceof Animal` narrows a `Dog` to `Animal` in
///   TypeScript, including those exact-only members.
/// - Known limitation: TypeScript does not always see that rule. Unless a member
///   is missing from `Dog`'s type or redeclared with an incompatible one, a `Dog`
///   is assignable to `Animal`, so passing it where a function takes `&Animal` or
///   a `copy` `Animal` by value type-checks but throws at runtime.
/// - A `Dog` member replaces the inherited one of the same name, whatever its
///   type; it is added to the `Omit` list too.
/// - The parent cannot use `custom_finalize`, and the child cannot be generic,
///   packed, an iterator, or an `object`. Neither can be `disposable` or have a
///   lifetime.
/// - The parent cannot be an iterator either, but that is only detected when the
///   addon is loaded, which then throws.
/// - Either can be `copy`, on its own terms: a `copy` child needs a `Copy` parent.
/// - Requires the `napi8` feature on native targets.
#[proc_macro_attribute]
pub fn napi(attr: TokenStream, input: TokenStream) -> TokenStream {
  match expand::expand(attr.into(), input.into()) {
    Ok(tokens) => {
      if env::var("NAPI_DEBUG_GENERATED_CODE").is_ok() {
        println!("{tokens}");
      }
      tokens.into()
    }
    Err(diagnostic) => {
      println!("`napi` macro expand failed.");

      (quote! { #diagnostic }).into()
    }
  }
}

#[cfg(feature = "compat-mode")]
#[proc_macro_attribute]
pub fn contextless_function(_attr: TokenStream, input: TokenStream) -> TokenStream {
  let input = parse_macro_input!(input as ItemFn);
  let mut js_fn = compat_macro::JsFunction::new();
  js_fn.fold_item_fn(input);
  let fn_name = js_fn.name.unwrap();
  let fn_block = js_fn.block;
  let signature = js_fn.signature.unwrap();
  let visibility = js_fn.visibility;
  let new_fn_name = signature.ident.clone();
  let execute_js_function =
    compat_macro::get_execute_js_code(new_fn_name, compat_macro::FunctionKind::Contextless);

  let expanded = quote! {
    #[inline(always)]
    #signature #(#fn_block)*

    #visibility extern "C" fn #fn_name(
      raw_env: napi::sys::napi_env,
      cb_info: napi::sys::napi_callback_info,
    ) -> napi::sys::napi_value {
      use std::ptr;
      use std::panic::{self, AssertUnwindSafe};
      use std::ffi::CString;
      use napi::{Env, NapiValue, NapiRaw, Error, Status};

      let ctx = unsafe { Env::from_raw(raw_env) };
      #execute_js_function
    }
  };
  // Hand the output tokens back to the compiler
  TokenStream::from(expanded)
}

#[cfg(feature = "compat-mode")]
#[proc_macro_attribute]
pub fn js_function(attr: TokenStream, input: TokenStream) -> TokenStream {
  let arg_len = parse_macro_input!(attr as compat_macro::ArgLength);
  let arg_len_span = arg_len.length;
  let input = parse_macro_input!(input as ItemFn);
  let mut js_fn = compat_macro::JsFunction::new();
  js_fn.fold_item_fn(input);
  let fn_name = js_fn.name.unwrap();
  let fn_block = js_fn.block;
  let signature = js_fn.signature.unwrap();
  let visibility = js_fn.visibility;
  let new_fn_name = signature.ident.clone();
  let execute_js_function =
    compat_macro::get_execute_js_code(new_fn_name, compat_macro::FunctionKind::JsFunction);
  let expanded = quote! {
    #[inline(always)]
    #signature #(#fn_block)*

    #visibility extern "C" fn #fn_name(
      raw_env: napi::sys::napi_env,
      cb_info: napi::sys::napi_callback_info,
    ) -> napi::sys::napi_value {
      use std::ptr;
      use std::panic::{self, AssertUnwindSafe};
      use std::ffi::CString;
      use napi::{Env, Error, Status, NapiValue, NapiRaw, CallContext};
      let mut argc = #arg_len_span as usize;
      #[cfg(all(target_os = "windows", target_arch = "x86"))]
      let mut raw_args = vec![ptr::null_mut(); #arg_len_span];
      #[cfg(not(all(target_os = "windows", target_arch = "x86")))]
      let mut raw_args = [ptr::null_mut(); #arg_len_span];
      let mut raw_this = ptr::null_mut();

      unsafe {
        let status = napi::sys::napi_get_cb_info(
          raw_env,
          cb_info,
          &mut argc,
          raw_args.as_mut_ptr(),
          &mut raw_this,
          ptr::null_mut(),
        );
        debug_assert!(Status::from(status) == Status::Ok, "napi_get_cb_info failed");
      }

      let mut env = unsafe { Env::from_raw(raw_env) };
      #[cfg(all(target_os = "windows", target_arch = "x86"))]
      let ctx = CallContext::new(&mut env, cb_info, raw_this, raw_args.as_slice(), argc);
      #[cfg(not(all(target_os = "windows", target_arch = "x86")))]
      let ctx = CallContext::new(&mut env, cb_info, raw_this, &raw_args, argc);
      #execute_js_function
    }
  };
  // Hand the output tokens back to the compiler
  TokenStream::from(expanded)
}

#[cfg(feature = "compat-mode")]
#[proc_macro_attribute]
pub fn module_exports(_attr: TokenStream, input: TokenStream) -> TokenStream {
  let input = parse_macro_input!(input as ItemFn);
  let mut js_fn = compat_macro::JsFunction::new();
  js_fn.fold_item_fn(input);
  let fn_block = js_fn.block;
  let fn_name = js_fn.name.unwrap();
  let signature = js_fn.signature_raw.unwrap();
  let args_len = js_fn.args.len();
  let call_expr = if args_len == 1 {
    quote! { #fn_name(exports) }
  } else if args_len == 2 {
    quote! { #fn_name(exports, env) }
  } else {
    panic!("Arguments length of #[module_exports] function must be 1 or 2");
  };

  let register_fn = quote! {
    unsafe fn register(raw_env: napi::sys::napi_env, raw_exports: napi::sys::napi_value) -> napi::Result<()> {
      use napi::{Env, JsObject, NapiValue};

      let env = Env::from_raw(raw_env);
      let exports = JsObject::from_raw_unchecked(raw_env, raw_exports);

      #call_expr
    }
  };
  let emscripten_register_name = emscripten_module_exports_register_ident(&fn_name);
  let register = quote! {
    #[cfg(not(target_family = "wasm"))]
    napi::ctor::declarative::ctor! {
      #[ctor(unsafe)]
      fn __napi_explicit_module_register() {
        #register_fn

        napi::bindgen_prelude::register_module_exports(register)
      }
    }

    // Exported and called by the loader, like the register functions of `#[napi]` items.
    #[cfg(target_os = "emscripten")]
    #[no_mangle]
    extern "C" fn #emscripten_register_name() {
      #register_fn

      napi::bindgen_prelude::register_module_exports(register)
    }
  };

  (quote! {
    #[inline]
    #signature #(#fn_block)*

    #register
  })
  .into()
}

#[cfg(feature = "compat-mode")]
static MODULE_EXPORTS_INDEX: std::sync::atomic::AtomicUsize =
  std::sync::atomic::AtomicUsize::new(0);

/// `#[no_mangle]` names are global, so two `#[module_exports]` functions with the same name in
/// different modules need different symbols.
#[cfg(feature = "compat-mode")]
fn emscripten_module_exports_register_ident(fn_name: &syn::Ident) -> syn::Ident {
  format_ident!(
    "__napi_register__module_exports_{}_{}_{}",
    env::var("CARGO_CRATE_NAME").unwrap_or_default(),
    fn_name,
    MODULE_EXPORTS_INDEX.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
  )
}

#[proc_macro_attribute]
pub fn module_init(_: TokenStream, input: TokenStream) -> TokenStream {
  let input = parse_macro_input!(input as ItemFn);
  quote! {
    napi::ctor::declarative::ctor! {
      #[ctor(unsafe)]
      #input
    }
  }
  .into()
}

#[cfg(all(test, feature = "compat-mode"))]
mod tests {
  #[test]
  fn module_exports_register_idents_are_unique() {
    let fn_name = format_ident!("init");
    assert_ne!(
      super::emscripten_module_exports_register_ident(&fn_name),
      super::emscripten_module_exports_register_ident(&fn_name),
    );
  }
}
