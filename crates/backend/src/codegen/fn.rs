use proc_macro2::{Ident, Span, TokenStream};
use quote::ToTokens;

use crate::{
  codegen::{gen_tracing_debug, get_intermediate_ident},
  BindgenResult, Diagnostic, FnKind, FnSelf, NapiFn, TryToTokens,
};

use self::args::ArgConversions;

mod args;
mod receiver;
mod register;
mod ret;

/// Returns an error from the generated closure when the Node-API `call` fails. Not `check_status!`,
/// which takes `Ok`, `Err`, `format!` and `c` from the module of the user.
fn gen_checked_call(call: TokenStream, message: &str) -> TokenStream {
  quote! {
    let _napi_status = #call;
    if _napi_status != napi::bindgen_prelude::sys::Status::napi_ok {
      return std::result::Result::Err(napi::Error::new(
        std::convert::Into::<napi::Status>::into(_napi_status),
        #message,
      ));
    }
  }
}

impl TryToTokens for NapiFn {
  fn try_to_tokens(&self, tokens: &mut TokenStream) -> BindgenResult<()> {
    let name_str = self.name.to_string();
    let intermediate_ident = get_intermediate_ident(&name_str);
    let args_len = self.args.len();

    let ArgConversions {
      arg_conversions,
      this_conversions,
      receiver_unwrap,
      receiver_dependent_conversions,
      receiver_conversion,
      args: arg_names,
      refs,
      mut_ref_spans,
      unsafe_,
    } = self.gen_arg_conversions()?;
    let attrs = &self.attrs;
    let receiver = self.gen_fn_receiver();
    let receiver_ret_name = Ident::new("_ret", Span::call_site());
    let ret = self.gen_fn_return(&receiver_ret_name)?;
    let register = self.gen_fn_register();
    // The zero-argument fast path below has no `CallbackInfo` and no borrow scope binding,
    // so the defer must not be emitted there. Such callbacks register no borrows.
    let zero_arg_shortcut = args_len == 0
      && self.fn_self.is_none()
      && self.kind != FnKind::Constructor
      && self.kind != FnKind::Factory
      && !self.is_async;
    // An async callback roots its borrowed values at once: its scope leaves this thread
    // inside the generated future's finalize closure. For a synchronous callback the macro
    // cannot tell whether the returned value carries queued async work (`Option<AsyncTask>`,
    // a type alias, a tuple member), so its scope only records the values. The defer below
    // offers the scope to the async sinks, and the one that claims it during the return
    // conversion creates the `napi_ref` roots. An unclaimed scope costs a TLS push and pop.
    let create_native_borrow_scope = if self.is_async {
      quote! {
        napi::bindgen_prelude::NativeBorrowScope::new_async()
      }
    } else {
      quote! {
        napi::bindgen_prelude::NativeBorrowScope::new()
      }
    };
    // Emitted between the call that produces `_ret` and the conversion of `_ret`. Only the
    // conversion may see the deferred scope: an async sink that runs inside the callback body
    // (`Env::spawn_future`, a nested `AsyncBlockBuilder::build`, a reentrant `#[napi]`
    // conversion) would claim a scope that is not its own. The guard releases the scope when
    // the conversion does not (an `Err` return, a throw, or a panic out of the callback).
    let defer_native_borrow_scope = if !zero_arg_shortcut {
      quote! {
        let _napi_deferred_scope_guard =
          napi::bindgen_prelude::defer_native_borrow_scope(_napi_native_borrow_scope, env);
      }
    } else {
      quote! {}
    };
    let tracing_debug = gen_tracing_debug(self.parent_js_name.as_deref(), &self.js_name);
    // Declare the sync receiver lifetime anchor BEFORE argument conversions so that
    // arguments with `Drop` impls tied to `&'a self` / `&'a mut self` are declared
    // after the anchor and therefore dropped before it on normal exit, early `?`,
    // or unwind.
    let sync_receiver_anchor = if !self.is_async
      && self.parent.is_some()
      && matches!(self.fn_self, Some(FnSelf::Ref | FnSelf::MutRef))
    {
      quote! {
        let __napi_receiver_anchor = ();
      }
    } else {
      quote! {}
    };

    let gen_sync_native_call = || {
      let native_call = quote! {
        let #receiver_ret_name = {
          #receiver(#(#arg_names),*)
        };
        #defer_native_borrow_scope
        #ret
      };
      if self.within_async_runtime {
        quote! {
          napi::bindgen_prelude::within_runtime_if_available(move || {
            #native_call
          })
        }
      } else {
        native_call
      }
    };

    if self.module_exports {
      (quote! {
        #(#attrs)*
        #[doc(hidden)]
        #[allow(non_snake_case)]
        #[allow(clippy::all)]
        unsafe extern "C" fn #intermediate_ident(
          env: napi::bindgen_prelude::sys::napi_env,
          _napi_module_exports_: napi::bindgen_prelude::sys::napi_value,
        ) -> napi::Result<napi::bindgen_prelude::sys::napi_value> {
          #tracing_debug
          let __wrapped_env = napi::bindgen_prelude::Env::from(env);
          #(#arg_conversions)*
          #(#this_conversions)*
          #receiver_unwrap
          #(#receiver_dependent_conversions)*
          #receiver_conversion
          let #receiver_ret_name = {
            #receiver(#(#arg_names),*)
          };
          #ret
        }

        #register
      })
      .to_tokens(tokens);

      return Ok(());
    }

    // The JS engine can't properly track mutability in an async context, so refuse to compile
    // code that tries to use async and mutability together without `unsafe` mark.
    if self.is_async && !mut_ref_spans.is_empty() && !unsafe_ {
      return Diagnostic::from_vec(
        mut_ref_spans
          .into_iter()
          .map(|s| Diagnostic::span_error(s, "mutable reference is unsafe with async"))
          .collect(),
      );
    }
    if Some(FnSelf::MutRef) == self.fn_self && self.is_async && !self.unsafe_ {
      return Err(Diagnostic::span_error(
        self.name.span(),
        "&mut self in async napi methods should be marked as unsafe",
      ));
    }

    if self.parent.is_some()
      && matches!(self.kind, FnKind::Getter | FnKind::Setter)
      && !self.is_async
    {
      let accessor_value_param = if self.kind == FnKind::Setter {
        quote! { , value: napi::bindgen_prelude::sys::napi_value }
      } else {
        quote! {}
      };
      let accessor_args = if self.kind == FnKind::Setter && args_len > 0 {
        quote! {
          let mut __napi_accessor_args = [std::ptr::null_mut::<napi::bindgen_prelude::sys::napi_value__>(); #args_len];
          __napi_accessor_args[0] = value;
        }
      } else {
        quote! {
          let __napi_accessor_args = [std::ptr::null_mut::<napi::bindgen_prelude::sys::napi_value__>(); #args_len];
        }
      };

      let native_call = gen_sync_native_call();

      let function_call_inner = quote! {
        #accessor_args
        let mut cb = napi::bindgen_prelude::ClassAccessorCallbackInfo::<#args_len>::new(
          env,
          this,
          __napi_accessor_args,
        );
        // The scope collects the receiver/argument borrow guards; it is declared before the
        // native call and dropped at the end of this block, so the guards stay held across
        // the native call INCLUDING return-value conversion. That property is the
        // memory-safety invariant: a reentrant `&mut self` call during return-value
        // conversion must conflict instead of freeing memory the conversion still reads.
        let mut _napi_native_borrow_scope = #create_native_borrow_scope;
        let __wrapped_env = napi::bindgen_prelude::Env::from(env);
        #sync_receiver_anchor
        #(#arg_conversions)*
        #(#this_conversions)*
        #receiver_unwrap
        #(#receiver_dependent_conversions)*
        #receiver_conversion
        _napi_native_borrow_scope.finish();
        let _napi_native_borrow_barrier =
          napi::bindgen_prelude::NativeBorrowBarrier::new();
        #native_call
      };

      let function_call = self.wrap_catch_unwind(function_call_inner);

      (quote! {
        #(#attrs)*
        #[doc(hidden)]
        #[allow(non_snake_case)]
        #[allow(clippy::all)]
        unsafe fn #intermediate_ident(
          env: napi::bindgen_prelude::sys::napi_env,
          this: napi::bindgen_prelude::sys::napi_value
          #accessor_value_param
        ) -> napi::Result<napi::bindgen_prelude::sys::napi_value> {
          #tracing_debug
          unsafe {
            #function_call
          }
        }

        #register
      })
      .to_tokens(tokens);

      return Ok(());
    }

    // An async callback roots each referenced argument in its borrow scope. The scope
    // deletes the roots when the promise settles, and hands them to the custom-GC handle
    // when the settle callback is dropped unrun (the deferred was dropped unsettled).
    let build_ref_container = if self.is_async {
      quote! { #(#refs)* }
    } else {
      quote! {}
    };
    let native_call = if !self.is_async {
      gen_sync_native_call()
    } else {
      let call = if self.is_ret_result {
        quote! { #receiver(#(#arg_names),*).await }
      } else {
        let ret_type = match &self.ret {
          // `Self` has no meaning outside of the `impl` block.
          Some(_) if self.returns_self_ref() => quote! { _ },
          Some(t) => quote! { #t },
          None => quote! { () },
        };
        quote! { Ok::<#ret_type, napi::Error>(#receiver(#(#arg_names),*).await) }
      };
      // A factory creates its instance when the future has resolved, and needs the class then.
      let (keep_class, get_class, release_class) = if self.kind == FnKind::Factory {
        (
          {
            let create_reference = gen_checked_call(
              quote! { napi::bindgen_prelude::sys::napi_create_reference(env, cb.this, 1, &mut _napi_class_ref) },
              "Failed to create reference for `this` in async class factory",
            );
            quote! {
              let mut _napi_class_ref = std::ptr::null_mut();
              #create_reference
            }
          },
          gen_checked_call(
            quote! { napi::bindgen_prelude::sys::napi_get_reference_value(env, _napi_class_ref, &mut cb.this) },
            "Failed to get reference value for `this` in async class factory",
          ),
          quote! { napi::bindgen_prelude::sys::napi_delete_reference(env, _napi_class_ref); },
        )
      } else {
        Default::default()
      };
      quote! {
        {
          // `NativeBorrowScopeRelease` — not the bare scope — travels in the settle slot so
          // that a closure dropped uninvoked (env teardown aborts the threadsafe function,
          // or a queued settle drains with a null env on a dead env) abandons the scope:
          // alias guards released, roots leaked, no napi calls off the owner thread.
          let _napi_borrow_scope_release =
            napi::bindgen_prelude::NativeBorrowScopeRelease::new(_napi_native_borrow_scope);
          #keep_class
          napi::bindgen_prelude::execute_tokio_future_with_finalize_callback(env, async move { #call }, move |env, #receiver_ret_name| {
            #get_class
            #ret
          }, Some(Box::new(move |env| {
            _napi_borrow_scope_release.release(env);
            #release_class
          })))
        }
      }
    };

    let function_call_inner = quote! {
      napi::bindgen_prelude::CallbackInfo::<#args_len>::new(env, cb, None, false).and_then(|#[allow(unused_mut)] mut cb| {
          let __wrapped_env = napi::bindgen_prelude::Env::from(env);
          // Dropped at the end of this block, after the return-value conversion, for memory
          // safety: see the accessor path above. An async callback moves the scope into its
          // terminal finalize callback instead.
          let mut _napi_native_borrow_scope = #create_native_borrow_scope;
          #sync_receiver_anchor
          #(#arg_conversions)*
          #(#this_conversions)*
          #receiver_unwrap
          #(#receiver_dependent_conversions)*
          #build_ref_container
          #receiver_conversion
          _napi_native_borrow_scope.finish();
          let _napi_native_borrow_barrier =
            napi::bindgen_prelude::NativeBorrowBarrier::new();
          #native_call
        })
    };

    let function_call = if zero_arg_shortcut {
      quote! {
        let _napi_native_borrow_barrier =
          napi::bindgen_prelude::NativeBorrowBarrier::new();
        #native_call
      }
    } else if self.kind == FnKind::Constructor {
      let return_from_factory = if self.catch_unwind {
        quote! { return Ok(std::ptr::null_mut()); }
      } else {
        quote! { return std::ptr::null_mut(); }
      };
      quote! {
        // constructor function is called from class `factory`
        // so we should skip the original `constructor` logic
        if napi::__private::___CALL_FROM_FACTORY.with(|inner| inner.get()) {
            #return_from_factory
        }
        #function_call_inner
      }
    } else {
      function_call_inner
    };

    let function_call = self.wrap_catch_unwind(function_call);

    (quote! {
      #(#attrs)*
      #[doc(hidden)]
      #[allow(non_snake_case)]
      #[allow(clippy::all)]
      extern "C" fn #intermediate_ident(
        env: napi::bindgen_prelude::sys::napi_env,
        cb: napi::bindgen_prelude::sys::napi_callback_info
      ) -> napi::bindgen_prelude::sys::napi_value {
        #tracing_debug
        unsafe {
          #function_call.unwrap_or_else(|e| {
            napi::bindgen_prelude::JsError::from(e).throw_into(env);
            std::ptr::null_mut::<napi::bindgen_prelude::sys::napi_value__>()
          })
        }
      }

      #register
    })
    .to_tokens(tokens);

    Ok(())
  }
}

impl NapiFn {
  /// Turns a panic of `body`, which evaluates to a `napi::Result`, into an error when
  /// `catch_unwind` is set.
  fn wrap_catch_unwind(&self, body: TokenStream) -> TokenStream {
    if !self.catch_unwind {
      return body;
    }
    quote! {
      {
        std::panic::catch_unwind(|| { #body })
          .map_err(napi::bindgen_prelude::panic_to_error)
          .and_then(|r| r)
      }
    }
  }
}
