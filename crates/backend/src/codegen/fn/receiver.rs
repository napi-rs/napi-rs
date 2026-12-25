use proc_macro2::{Ident, TokenStream};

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

  /// The unwrap and borrow registration of a `&self` or `&mut self` receiver, which run
  /// before the receiver-dependent conversions, and the `this` binding, which runs after them.
  pub(super) fn gen_receiver_tokens(
    &self,
    parent: &Ident,
    is_mut: bool,
    async_check_args: &[TokenStream],
  ) -> (TokenStream, TokenStream) {
    let (mutability, reborrow_helper) = receiver_mutability(is_mut);
    // `receiver_unwrap` always calls `register_native_borrow_with_value`. In a
    // `new_async` scope (root_values = true) that roots `cb.this()` or returns `Err`, so
    // `this` needs no second root.
    let receiver_unwrap = quote! {
      let this_ptr = cb.unwrap_raw::<#parent>()?;
      napi::bindgen_prelude::register_native_borrow_with_value(
        env,
        cb.this(),
        this_ptr,
        #is_mut,
      )?;
    };
    let receiver_conversion = if self.is_async {
      // `execute_tokio_future_with_finalize_callback` requires a `'static` future,
      // so `this` must outlive this stack frame (the JS object stays rooted in
      // `_napi_native_borrow_scope` until the finalize callback runs). Use a raw
      // deref instead of `Box::leak(Box::from_raw(..))` to avoid asserting unique
      // ownership on shared `&self`, and pair it with a compile-time assertion that
      // proves the method accepts an arbitrary non-`'static` receiver lifetime.
      let non_static_check =
        self.gen_async_non_static_receiver_check(parent, is_mut, async_check_args);
      quote! {
        #non_static_check
        let this: &#mutability #parent = &#mutability *this_ptr;
      }
    } else {
      // Reborrow through a helper anchored to `&__napi_receiver_anchor` (declared
      // before argument conversions) so `this` gets the callback frame's local
      // lifetime instead of an unbounded `'static`-unifiable lifetime, outlives
      // arguments with `Drop` impls tied to `&'a self` / `&'a mut self`, and stays valid
      // across return-value conversion after the borrow scope is deferred.
      quote! {
        let this: &#mutability #parent = {
          #[inline(always)]
          #[allow(unused_unsafe)]
          unsafe fn #reborrow_helper<'__napi_this, T>(
            _anchor: &'__napi_this (),
            ptr: *mut T,
          ) -> &'__napi_this #mutability T {
            unsafe { &#mutability *ptr }
          }
          #reborrow_helper(&__napi_receiver_anchor, this_ptr)
        };
      }
    };
    (receiver_unwrap, receiver_conversion)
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
    let (mutability, reborrow_helper) = receiver_mutability(is_mut);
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
      (true, kind) if *kind == FnKind::Constructor || self.returns_self_ref() => (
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
      (false, _) if self.returns_self_ref() => (quote! {}, quote! { let _ = _out; }),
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
        #[inline(always)]
        #[allow(unused_unsafe)]
        unsafe fn #reborrow_helper<'__napi_this, T>(
          ptr: &'__napi_this *mut T,
        ) -> &'__napi_this #mutability T {
          unsafe { &#mutability **ptr }
        }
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
        let __napi_check_this: &#mutability #parent = #reborrow_helper(&__napi_check_ptr);
        let _out = __napi_check_future_output(__napi_check_this.#name(#(#async_check_args),*));
        #assert_output
      }
    }
  }
}

/// The `mut` of the receiver's reference type, if any, and the name of its reborrow helper.
fn receiver_mutability(is_mut: bool) -> (TokenStream, TokenStream) {
  if is_mut {
    (quote! { mut }, quote! { __napi_reborrow_mut })
  } else {
    (quote! {}, quote! { __napi_reborrow_ref })
  }
}
