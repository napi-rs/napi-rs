use proc_macro2::{Ident, TokenStream};
use quote::ToTokens;

use crate::{FnKind, FnSelf, NapiFn};

impl NapiFn {
  pub(super) fn gen_fn_receiver(&self) -> TokenStream {
    let name = &self.name;

    match self.fn_self {
      Some(FnSelf::Value) => {
        // impossible, panic! in parser
        unreachable!();
      }
      Some(FnSelf::Ref) | Some(FnSelf::MutRef) => quote! { this.#name },
      None => match &self.parent {
        Some(class) => quote! { #class::#name },
        None => quote! { #name },
      },
    }
  }

  /// Emits a dead zero-cost compile-time assertion proving that an `async` method
  /// accepts an arbitrary non-`'static` receiver lifetime (catching indirect `'static`
  /// bounds like `<'a: 'static>(&'a self)`, `where &'a Self: 'static`, implied bounds,
  /// argument types whose `FromNapiValue`/`FromNapiRef`/`FromNapiMutRef` impl only
  /// exists for `'static`, return types whose `ToNapiValue` impl only exists for
  /// `'static`, and `Result` error types whose `Into<napi::Error>` impl only exists
  /// for `'static`).
  ///
  /// Uses a dead `if false` block inside the callback body (rather than a standalone
  /// `fn` item) so `#parent`'s own lifetime parameter — if any, e.g. `impl Label<'static>`
  /// or `impl<'a> Label<'a>` — is inferred instead of elided into a universally
  /// quantified lifetime, while the receiver borrow itself stays anchored to a local
  /// stack pointer `__napi_check_ptr` that can never unify with `'static`.
  pub(super) fn gen_async_non_static_receiver_check(
    &self,
    parent: &Ident,
    is_mut: bool,
    async_check_args: &[TokenStream],
  ) -> TokenStream {
    let name = &self.name;
    let (reborrow_helper, reborrow_bind) = if is_mut {
      (
        quote! {
          #[inline(always)]
          #[allow(unused_unsafe)]
          unsafe fn __napi_reborrow_mut<'__napi_this, T>(
            ptr: &'__napi_this *mut T,
          ) -> &'__napi_this mut T {
            unsafe { &mut **ptr }
          }
        },
        quote! {
          let __napi_check_this: &mut #parent = __napi_reborrow_mut(&__napi_check_ptr);
        },
      )
    } else {
      (
        quote! {
          #[inline(always)]
          #[allow(unused_unsafe)]
          unsafe fn __napi_reborrow_ref<'__napi_this, T>(
            ptr: &'__napi_this *mut T,
          ) -> &'__napi_this T {
            unsafe { &**ptr }
          }
        },
        quote! {
          let __napi_check_this: &#parent = __napi_reborrow_ref(&__napi_check_ptr);
        },
      )
    };
    let is_return_self = self.ret.as_ref().is_some_and(|ty| {
      let ty_string = ty.into_token_stream().to_string();
      ty_string == "& Self" || ty_string == "&mut Self"
    });
    let (extra_helpers, assert_output) = match (self.is_ret_result, &self.kind) {
      (true, FnKind::Factory) => (
        quote! {
          fn __napi_unwrap_result<T, E: std::convert::Into<napi::Error>>(
            _: std::result::Result<T, E>,
          ) -> T {
            std::unreachable!()
          }
          fn __napi_assert_factory<T: 'static>(_: T) {}
        },
        quote! {
          __napi_assert_factory(__napi_unwrap_result(_out));
        },
      ),
      (false, FnKind::Factory) => (
        quote! {
          fn __napi_assert_factory<T: 'static>(_: T) {}
        },
        quote! {
          __napi_assert_factory(_out);
        },
      ),
      (true, FnKind::Constructor) => (
        quote! {
          fn __napi_unwrap_result<T, E: std::convert::Into<napi::Error>>(
            _: std::result::Result<T, E>,
          ) -> T {
            std::unreachable!()
          }
        },
        quote! {
          let _ = __napi_unwrap_result(_out);
        },
      ),
      (true, _) => (
        quote! {
          fn __napi_unwrap_result<T, E: std::convert::Into<napi::Error>>(
            _: std::result::Result<T, E>,
          ) -> T {
            std::unreachable!()
          }
          fn __napi_assert_to_napi_value<T: napi::bindgen_prelude::ToNapiValue>(_: T) {}
        },
        quote! {
          __napi_assert_to_napi_value(__napi_unwrap_result(_out));
        },
      ),
      (false, FnKind::Constructor) => (quote! {}, quote! { let _ = _out; }),
      (false, _) if is_return_self => (quote! {}, quote! { let _ = _out; }),
      (false, _) => (
        quote! {
          fn __napi_assert_to_napi_value<T: napi::bindgen_prelude::ToNapiValue>(_: T) {}
        },
        quote! {
          __napi_assert_to_napi_value(_out);
        },
      ),
    };

    quote! {
      #[allow(dead_code, unused_unsafe, unreachable_code, clippy::all)]
      if false {
        #reborrow_helper
        fn __napi_phantom<T>() -> T {
          std::unreachable!()
        }
        fn __napi_phantom_from_napi_value<T: napi::bindgen_prelude::FromNapiValue>() -> T {
          std::unreachable!()
        }
        fn __napi_phantom_from_napi_ref<
          '__napi_arg,
          T: napi::bindgen_prelude::FromNapiRef + ?Sized,
        >() -> &'__napi_arg T {
          std::unreachable!()
        }
        fn __napi_phantom_from_napi_mut_ref<
          '__napi_arg,
          T: napi::bindgen_prelude::FromNapiMutRef + ?Sized,
        >() -> &'__napi_arg mut T {
          std::unreachable!()
        }
        fn __napi_check_future_output<F: std::future::Future>(_: F) -> F::Output {
          std::unreachable!()
        }
        #extra_helpers
        let __napi_check_ptr: *mut #parent = __napi_phantom();
        #reborrow_bind
        let _out = __napi_check_future_output(__napi_check_this.#name(#(#async_check_args),*));
        #assert_output
      }
    }
  }
}
