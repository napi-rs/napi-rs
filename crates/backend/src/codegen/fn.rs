use proc_macro2::{Ident, Span, TokenStream};
use quote::ToTokens;

use crate::{
  codegen::get_intermediate_ident, BindgenResult, Diagnostic, FnKind, FnSelf, NapiFn, TryToTokens,
};

use self::args::ArgConversions;

mod args;
mod receiver;
mod register;
mod ret;

#[cfg(feature = "tracing")]
fn gen_tracing_debug(js_name: &str, parent_js_name: Option<&String>) -> TokenStream {
  let full_name = if let Some(parent) = parent_js_name {
    format!("{}::{}", parent, js_name)
  } else {
    js_name.to_string()
  };
  quote! {
    napi::bindgen_prelude::trace_napi_call(#full_name);
  }
}

#[cfg(not(feature = "tracing"))]
fn gen_tracing_debug(_js_name: &str, _parent_js_name: Option<&String>) -> TokenStream {
  quote! {}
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
    // The zero-argument fast path below skips `CallbackInfo` — and the borrow scope
    // binding — entirely. Such callbacks register no borrows, so there is nothing to
    // defer; emitting the defer there would reference a binding that does not exist.
    let zero_arg_shortcut = args_len == 0
      && self.fn_self.is_none()
      && self.kind != FnKind::Constructor
      && self.kind != FnKind::Factory
      && !self.is_async;
    // The scope kind every borrow-collecting path (function call and class accessor) uses.
    // Async callbacks root eagerly: their scope leaves this thread inside the generated
    // future's finalize closure. Synchronous callbacks never know whether the value they
    // return carries queued async work — `Option<AsyncTask>`, a type alias, a tuple member
    // — so their scope only records the borrowed values and the defer below hands it to
    // whichever async sink claims it during return conversion; that claim is what creates
    // the `napi_ref` roots, and a scope nobody claims costs nothing but a TLS push/pop.
    let create_native_borrow_scope = if self.is_async {
      quote! {
        napi::bindgen_prelude::NativeBorrowScope::new_async()
      }
    } else {
      quote! {
        napi::bindgen_prelude::NativeBorrowScope::new()
      }
    };
    // Deferred handoff emitted inside the native-call block, between the call producing
    // `_ret` and the return value's `ToNapiValue` conversion: only the conversion may see
    // a deferred scope on this thread, so an async sink (`Env::spawn_future`, a nested
    // `AsyncBlockBuilder::build`, a reentrant `#[napi]` conversion) invoked inside the
    // callback body can never claim a scope that is not theirs. The guard releases the
    // scope if the conversion doesn't (an `Err` return, a throw, or a panic unwinding
    // out of the callback).
    let defer_native_borrow_scope = if !zero_arg_shortcut {
      quote! {
        let _napi_deferred_scope_guard =
          napi::bindgen_prelude::defer_native_borrow_scope(_napi_native_borrow_scope, env);
      }
    } else {
      quote! {}
    };
    let tracing_debug = gen_tracing_debug(&self.js_name, self.parent_js_name.as_ref());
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

      let native_call = if self.within_async_runtime {
        quote! {
          napi::bindgen_prelude::within_runtime_if_available(move || {
            let #receiver_ret_name = {
              #receiver(#(#arg_names),*)
            };
            #defer_native_borrow_scope
            #ret
          })
        }
      } else {
        quote! {
          let #receiver_ret_name = {
            #receiver(#(#arg_names),*)
          };
          #defer_native_borrow_scope
          #ret
        }
      };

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

      let function_call = if self.catch_unwind {
        quote! {
          {
            std::panic::catch_unwind(|| { #function_call_inner })
              .map_err(napi::bindgen_prelude::panic_to_error)
              .and_then(|r| r)
          }
        }
      } else {
        quote! {
          #function_call_inner
        }
      };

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
      if self.within_async_runtime {
        quote! {
          napi::bindgen_prelude::within_runtime_if_available(move || {
            let #receiver_ret_name = {
              #receiver(#(#arg_names),*)
            };
            #defer_native_borrow_scope
            #ret
          })
        }
      } else {
        quote! {
          let #receiver_ret_name = {
            #receiver(#(#arg_names),*)
          };
          #defer_native_borrow_scope
          #ret
        }
      }
    } else {
      let call = if self.is_ret_result {
        quote! { #receiver(#(#arg_names),*).await }
      } else {
        let ret_type = if let Some(t) = &self.ret {
          quote! { #t }
        } else {
          quote! { () }
        };
        quote! { Ok::<#ret_type, napi::Error>(#receiver(#(#arg_names),*).await) }
      };
      quote! {
        {
          // `NativeBorrowScopeRelease` — not the bare scope — travels in the settle slot so
          // that a closure dropped uninvoked (env teardown aborts the threadsafe function,
          // or a queued settle drains with a null env on a dead env) abandons the scope:
          // alias guards released, roots leaked, no napi calls off the owner thread.
          let _napi_borrow_scope_release =
            napi::bindgen_prelude::NativeBorrowScopeRelease::new(_napi_native_borrow_scope);
          napi::bindgen_prelude::execute_tokio_future_with_finalize_callback(env, async move { #call }, move |env, #receiver_ret_name| {
            #ret
          }, Some(Box::new(move |env| {
            _napi_borrow_scope_release.release(env);
          })))
        }
      }
    };

    // async factory only
    let use_after_async = if self.is_async && self.parent.is_some() && self.fn_self.is_none() {
      quote! { true }
    } else {
      quote! { false }
    };

    let function_call_inner = quote! {
      napi::bindgen_prelude::CallbackInfo::<#args_len>::new(env, cb, None, #use_after_async).and_then(|#[allow(unused_mut)] mut cb| {
          let __wrapped_env = napi::bindgen_prelude::Env::from(env);
          // The scope collects the receiver/argument borrow guards; it is declared before the
          // native call and, for synchronous callbacks, dropped at the end of this block, so the
          // guards stay held across the native call INCLUDING return-value conversion. That
          // property is the memory-safety invariant: a reentrant `&mut self` call during
          // return-value conversion must conflict instead of freeing memory the conversion still
          // reads. Async callbacks move the scope into their terminal finalize callback instead.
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

    let function_call = if self.catch_unwind {
      quote! {
        {
          std::panic::catch_unwind(|| { #function_call })
            .map_err(napi::bindgen_prelude::panic_to_error)
            .and_then(|r| r)
        }
      }
    } else {
      quote! {
        #function_call
      }
    };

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
