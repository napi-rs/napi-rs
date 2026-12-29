use proc_macro2::{Ident, Span, TokenStream};
use quote::ToTokens;
use syn::{spanned::Spanned, Type, TypePath, TypeReference};

use crate::{
  codegen::{get_intermediate_ident, js_mod_to_token_stream},
  BindgenResult, CallbackArg, Diagnostic, FnKind, FnSelf, NapiFn, NapiFnArgKind, TryToTokens,
  TYPEDARRAY_SLICE_TYPES,
};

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

impl NapiFn {
  /// Generates the code that turns the callback's `this` and arguments into the
  /// values the Rust function takes, including the receiver check and borrow.
  fn gen_arg_conversions(&self) -> BindgenResult<ArgConversions> {
    let mut arg_conversions = vec![];
    let mut this_conversions = vec![];
    let mut receiver_unwrap = quote! {};
    let mut receiver_dependent_conversions = vec![];
    let mut args = vec![];
    let mut async_check_args = vec![];
    let mut refs = vec![];
    let mut mut_ref_spans = vec![];
    let mut receiver_conversion = quote! {};

    let mut skipped_arg_count = 0;
    for (rust_arg_index, arg) in self.args.iter().enumerate() {
      let i = rust_arg_index - skipped_arg_count;
      let ident = Ident::new(&format!("arg{i}"), Span::call_site());
      let injected_ident = Ident::new(&format!("__napi_arg_{rust_arg_index}"), Span::call_site());

      match &arg.kind {
        NapiFnArgKind::PatType(pat_type) => {
          let is_env_type = if let syn::Type::Path(syn::TypePath {
            qself: None,
            path: syn::Path { segments, .. },
            ..
          }) = pat_type.ty.as_ref()
          {
            segments.last().is_some_and(|s| s.ident == "Env")
          } else {
            false
          };
          if is_env_type {
            args.push(quote! { __wrapped_env });
            async_check_args.push(quote! { __napi_phantom() });
            skipped_arg_count += 1;
          } else {
            let is_in_class = self.parent.is_some();
            // get `f64` in `foo: f64`
            if let syn::Type::Path(path) = pat_type.ty.as_ref() {
              // get `Reference` in `napi::bindgen_prelude::Reference`
              if let Some(p) = path.path.segments.last() {
                if p.ident == "Reference" {
                  if !is_in_class {
                    bail_span!(p, "`Reference` is only allowed in class methods");
                  }
                  // get `FooStruct` in `Reference<FooStruct>`
                  if let syn::PathArguments::AngleBracketed(syn::AngleBracketedGenericArguments {
                    args: angle_bracketed_args,
                    ..
                  }) = &p.arguments
                  {
                    if let Some(syn::GenericArgument::Type(syn::Type::Path(path))) =
                      angle_bracketed_args.first()
                    {
                      if let Some(p) = path.path.segments.first() {
                        if p.ident == *self.parent.as_ref().unwrap() {
                          receiver_dependent_conversions.push(quote! {
                            let #injected_ident =
                              napi::bindgen_prelude::Reference::<#path>::from_value_ptr(this_ptr.cast(), env)?;
                          });
                          args.push(quote! { #injected_ident });
                          async_check_args.push(quote! { __napi_phantom() });
                          skipped_arg_count += 1;
                          continue;
                        }
                      }
                    }
                  }
                } else if p.ident == "This" {
                  // get `FooStruct` in `This<FooStruct>`
                  if let syn::PathArguments::AngleBracketed(syn::AngleBracketedGenericArguments {
                    args: angle_bracketed_args,
                    ..
                  }) = &p.arguments
                  {
                    if let Some(syn::GenericArgument::Type(generic_type)) =
                      angle_bracketed_args.first()
                    {
                      if let syn::Type::Path(syn::TypePath {
                        path: syn::Path { segments, .. },
                        ..
                      }) = generic_type
                      {
                        if let Some(syn::PathSegment { ident, .. }) = segments.first() {
                          if let Some((primitive_type, _)) =
                            crate::PRIMITIVE_TYPES.iter().find(|(p, _)| ident == *p)
                          {
                            bail_span!(
                              ident,
                              "This type must not be {} \nthis in JavaScript function must be `Object` type or `undefined`",
                              primitive_type
                            );
                          }
                          this_conversions.push(quote! {
                            let #injected_ident =
                              <#ident as napi::bindgen_prelude::FromNapiValue>::from_napi_value(env, cb.this())?;
                          });
                          args.push(quote! { #injected_ident.into() });
                          async_check_args
                            .push(quote! { __napi_phantom_from_napi_value::<#ident>().into() });
                          skipped_arg_count += 1;
                          continue;
                        }
                      } else if let syn::Type::Reference(syn::TypeReference {
                        elem,
                        mutability,
                        ..
                      }) = generic_type
                      {
                        if let syn::Type::Path(syn::TypePath {
                          path: syn::Path { segments, .. },
                          ..
                        }) = elem.as_ref()
                        {
                          if let Some(syn::PathSegment { ident, .. }) = segments.first() {
                            refs.push(make_ref(quote! { cb.this() }));
                            let (token, check_arg) = if mutability.is_some() {
                              mut_ref_spans.push(generic_type.span());
                              (
                                quote! { <#ident as napi::bindgen_prelude::FromNapiMutRef>::from_napi_mut_ref(env, cb.this())? },
                                quote! { __napi_phantom_from_napi_mut_ref::<#ident>().into() },
                              )
                            } else {
                              (
                                quote! { <#ident as napi::bindgen_prelude::FromNapiRef>::from_napi_ref(env, cb.this())? },
                                quote! { __napi_phantom_from_napi_ref::<#ident>().into() },
                              )
                            };
                            this_conversions.push(quote! {
                              let #injected_ident = #token;
                            });
                            args.push(quote! { #injected_ident.into() });
                            async_check_args.push(check_arg);
                            skipped_arg_count += 1;
                            continue;
                          }
                        }
                      }
                    }
                  }
                  refs.push(make_ref(quote! { cb.this() }));
                  this_conversions.push(quote! {
                    let #injected_ident =
                      <napi::bindgen_prelude::This as napi::bindgen_prelude::FromNapiValue>::from_napi_value(env, cb.this())?;
                  });
                  args.push(quote! { #injected_ident });
                  async_check_args.push(quote! { __napi_phantom_from_napi_value() });
                  skipped_arg_count += 1;
                  continue;
                }
              }
            }
            let (arg_conversion, arg_type, async_check_arg) =
              self.gen_ty_arg_conversion(&ident, i, pat_type)?;
            // A `Reference` converted from JS (the injected one was handled above)
            // does not register a borrow, and it hands out `&mut T`. When it is
            // the receiver object itself, it would alias `&self` or `&mut self`:
            // through a descendant, the receiver is the same allocation, with the
            // parent embedded at offset zero. A method taking a `Reference` to
            // another class is inherited, so this is reachable from a child. The
            // check applies to every class. It runs after the argument and the
            // receiver are converted, so a wrong class reports its own error first.
            //
            // Matched by the last path segment, like `has_exact_arg`, so a
            // qualified spelling that the exact-only rule now lets through is
            // guarded as well.
            //
            // Not covered: `Option<Reference<T>>`, `ClassInstance<T>`, handles in
            // a container or an `Either`, ones behind a type alias, and one to an
            // object another callback up the stack borrows. None of these take
            // part in borrow tracking either.
            if matches!(self.fn_self, Some(FnSelf::Ref | FnSelf::MutRef))
              && is_reference_type(&pat_type.ty)
            {
              receiver_dependent_conversions.push(quote! {
                {
                  let mut __napi_is_receiver = false;
                  napi::bindgen_prelude::check_status!(
                    napi::bindgen_prelude::sys::napi_strict_equals(
                      env,
                      cb.this(),
                      cb.get_arg(#i),
                      &mut __napi_is_receiver,
                    ),
                    "Failed to compare an argument with the receiver"
                  )?;
                  if __napi_is_receiver {
                    Err(napi::Error::new(
                      napi::Status::InvalidArg,
                      "A `Reference` argument cannot be the receiver of the method it is passed to",
                    ))?;
                  }
                }
              });
            }
            if NapiArgType::MutRef == arg_type {
              mut_ref_spans.push(pat_type.ty.span());
            }
            if arg_type.is_ref() {
              refs.push(make_ref(quote! { cb.get_arg(#i) }));
            }
            if arg_type == NapiArgType::Env {
              args.push(quote! { &__wrapped_env });
              async_check_args.push(async_check_arg);
              skipped_arg_count += 1;
              continue;
            }
            arg_conversions.push(arg_conversion);
            args.push(quote! { #ident });
            async_check_args.push(async_check_arg);
          }
        }
        NapiFnArgKind::Callback(cb) => {
          arg_conversions.push(self.gen_cb_arg_conversion(&ident, i, cb)?);
          args.push(quote! { #ident });
          let wildcards = (0..cb.args.len()).map(|_| quote! { _ });
          async_check_args.push(quote! { |#(#wildcards),*| __napi_phantom() });
        }
      }
    }
    debug_assert_eq!(args.len(), async_check_args.len());

    // fetch this
    if let Some(parent) = &self.parent {
      // Both paths take the same scoped borrow of the same address. The inherited one
      // also accepts an instance of a `#[napi(extends)]` descendant, whose embedded
      // `#parent` is at offset zero.
      let (unwrap_receiver, borrow_receiver) = if self.has_inherited_receiver() {
        (
          quote! { napi::bindgen_prelude::unwrap_inherited_receiver::<#parent>(env, cb.this())? },
          quote! { napi::bindgen_prelude::register_inherited_borrow_with_value },
        )
      } else {
        (
          quote! { cb.unwrap_raw::<#parent>()? },
          quote! { napi::bindgen_prelude::register_native_borrow_with_value },
        )
      };
      match self.fn_self {
        // `receiver_unwrap` always registers a borrow with its JS value. In a
        // `new_async` scope (root_values = true) that roots `cb.this()` or returns `Err`, so
        // `this` needs no second root.
        Some(FnSelf::Ref) => {
          receiver_unwrap = quote! {
            let this_ptr = #unwrap_receiver;
            #borrow_receiver(
              env,
              cb.this(),
              this_ptr,
              false,
            )?;
          };
          receiver_conversion = if self.is_async {
            // `execute_tokio_future_with_finalize_callback` requires a `'static` future,
            // so `this` must outlive this stack frame (the JS object stays rooted in
            // `_napi_native_borrow_scope` until the finalize callback runs). Use a raw
            // deref instead of `Box::leak(Box::from_raw(..))` to avoid asserting unique
            // ownership on shared `&self`, and pair it with a compile-time assertion that
            // proves the method accepts an arbitrary non-`'static` receiver lifetime.
            let non_static_check =
              self.gen_async_non_static_receiver_check(parent, false, &async_check_args);
            quote! {
              #non_static_check
              let this: &#parent = &*this_ptr;
            }
          } else {
            // Reborrow through a helper anchored to `&__napi_receiver_anchor` (declared
            // before argument conversions) so `this` gets the callback frame's local
            // lifetime instead of an unbounded `'static`-unifiable lifetime, outlives
            // arguments with `Drop` impls tied to `&'a self`, and stays valid across
            // return-value conversion after the borrow scope is deferred.
            quote! {
              let this: &#parent = {
                #[inline(always)]
                #[allow(unused_unsafe)]
                unsafe fn __napi_reborrow_ref<'__napi_this, T>(
                  _anchor: &'__napi_this (),
                  ptr: *mut T,
                ) -> &'__napi_this T {
                  unsafe { &*ptr }
                }
                __napi_reborrow_ref(&__napi_receiver_anchor, this_ptr)
              };
            }
          };
        }
        Some(FnSelf::MutRef) => {
          receiver_unwrap = quote! {
            let this_ptr = #unwrap_receiver;
            #borrow_receiver(
              env,
              cb.this(),
              this_ptr,
              true,
            )?;
          };
          receiver_conversion = if self.is_async {
            // `execute_tokio_future_with_finalize_callback` requires a `'static` future,
            // so `this` must outlive this stack frame (the JS object stays rooted in
            // `_napi_native_borrow_scope` until the finalize callback runs). Use a raw
            // deref instead of `Box::leak(Box::from_raw(..))`, and pair it with a
            // compile-time assertion that proves the method accepts an arbitrary
            // non-`'static` receiver lifetime.
            let non_static_check =
              self.gen_async_non_static_receiver_check(parent, true, &async_check_args);
            quote! {
              #non_static_check
              let this: &mut #parent = &mut *this_ptr;
            }
          } else {
            // Reborrow through a helper anchored to `&__napi_receiver_anchor` (declared
            // before argument conversions) so `this` gets the callback frame's local
            // lifetime instead of an unbounded `'static`-unifiable lifetime, outlives
            // arguments with `Drop` impls tied to `&'a mut self`, and stays valid across
            // return-value conversion after the borrow scope is deferred.
            quote! {
              let this: &mut #parent = {
                #[inline(always)]
                #[allow(unused_unsafe)]
                unsafe fn __napi_reborrow_mut<'__napi_this, T>(
                  _anchor: &'__napi_this (),
                  ptr: *mut T,
                ) -> &'__napi_this mut T {
                  unsafe { &mut *ptr }
                }
                __napi_reborrow_mut(&__napi_receiver_anchor, this_ptr)
              };
            }
          };
        }
        _ => {}
      };
    }

    Ok(ArgConversions {
      arg_conversions,
      this_conversions,
      receiver_unwrap,
      receiver_dependent_conversions,
      receiver_conversion,
      args,
      refs,
      mut_ref_spans,
      unsafe_: self.unsafe_,
    })
  }

  /// Returns a type conversion, the argument kind (for async rooting / mut-ref checks),
  /// and the corresponding trait-bounded phantom expression for async receiver checks.
  fn gen_ty_arg_conversion(
    &self,
    arg_name: &Ident,
    index: usize,
    path: &syn::PatType,
  ) -> BindgenResult<(TokenStream, NapiArgType, TokenStream)> {
    let mut ty = *path.ty.clone();
    let type_check = if self.return_if_invalid {
      quote! {
        if let Ok(maybe_promise) = <#ty as napi::bindgen_prelude::ValidateNapiValue>::validate(env, cb.get_arg(#index)) {
          if !maybe_promise.is_null() {
            return Ok(maybe_promise);
          }
        } else {
          return Ok(std::ptr::null_mut());
        }
      }
    } else if self.strict {
      quote! {
        let maybe_promise = <#ty as napi::bindgen_prelude::ValidateNapiValue>::validate(env, cb.get_arg(#index))?;
        if !maybe_promise.is_null() {
          return Ok(maybe_promise);
        }
      }
    } else {
      quote! {}
    };

    let arg_conversion = if self.module_exports {
      quote! { _napi_module_exports_ }
    } else {
      quote! { cb.get_arg(#index) }
    };

    match ty {
      syn::Type::Reference(syn::TypeReference {
        mutability: Some(_),
        elem,
        ..
      }) => {
        let q = quote! {
          let #arg_name = {
            #type_check
            <#elem as napi::bindgen_prelude::FromNapiMutRef>::from_napi_mut_ref(env, cb.get_arg(#index))?
          };
        };
        Ok((
          q,
          NapiArgType::MutRef,
          quote! { __napi_phantom_from_napi_mut_ref() },
        ))
      }
      syn::Type::Reference(syn::TypeReference {
        mutability, elem, ..
      }) => {
        if let syn::Type::Slice(slice) = &*elem {
          if let syn::Type::Path(ele) = &*slice.elem {
            if let Some(syn::PathSegment { ident, .. }) = ele.path.segments.first() {
              if TYPEDARRAY_SLICE_TYPES.contains_key(&&*ident.to_string()) {
                let q = quote! {
                  let #arg_name = {
                    #type_check
                    <&mut #elem as napi::bindgen_prelude::FromNapiValue>::from_napi_value(env, cb.get_arg(#index))?
                  };
                };
                return Ok((
                  q,
                  NapiArgType::Ref,
                  quote! { __napi_phantom_from_napi_value() },
                ));
              }
            }
          }
        }
        let q = if mutability.is_some() {
          quote! {
            let #arg_name = {
              #type_check
              <#elem as napi::bindgen_prelude::FromNapiMutRef>::from_napi_mut_ref(env, cb.get_arg(#index))?
            }
          }
        } else {
          // `qself: None` keeps qualified-self paths like `&<T as Trait>::Env`
          // on the normal `FromNapiRef` extraction path, matching typegen.
          if let syn::Type::Path(syn::TypePath {
            qself: None, path, ..
          }) = &*elem
          {
            if let Some(syn::PathSegment { ident, .. }) = path.segments.last() {
              if ident == "Env" {
                return Ok((quote! {}, NapiArgType::Env, quote! { &__wrapped_env }));
              } else if ident == "str" {
                bail_span!(
                  elem,
                  "JavaScript String is primitive and cannot be passed by reference"
                );
              }
            }
          }
          quote! {
            let #arg_name = {
              #type_check
              <#elem as napi::bindgen_prelude::FromNapiRef>::from_napi_ref(env, cb.get_arg(#index))?
            };
          }
        };
        Ok((
          q,
          if mutability.is_some() {
            NapiArgType::MutRef
          } else {
            NapiArgType::Ref
          },
          if mutability.is_some() {
            quote! { __napi_phantom_from_napi_mut_ref() }
          } else {
            quote! { __napi_phantom_from_napi_ref() }
          },
        ))
      }
      _ => {
        hidden_ty_lifetime(&mut ty)?;
        let mut arg_type = NapiArgType::Value;
        let mut is_array = false;
        if let syn::Type::Path(path) = &ty {
          // Detect cases where the type is `Vec<&S>`.
          // For example, in `async fn foo(v: Vec<&S>) {}`, we need to handle `v` as a reference.
          if let Some(syn::PathSegment { ident, arguments }) = path.path.segments.first() {
            // Check if the type is a `Vec`.
            if ident == "Vec" {
              is_array = true;
              if let syn::PathArguments::AngleBracketed(syn::AngleBracketedGenericArguments {
                args: angle_bracketed_args,
                ..
              }) = &arguments
              {
                // Check if the generic argument of `Vec` is a reference type (e.g., `&S`).
                if let Some(syn::GenericArgument::Type(syn::Type::Reference(
                  syn::TypeReference { .. },
                ))) = angle_bracketed_args.first()
                {
                  // If the type is `Vec<&S>`, set the argument type to `Ref`.
                  arg_type = NapiArgType::Ref;
                }
              }
            }
          }
        }
        // Array::validate only validates by the `Array.isArray`
        // For the elements of the Array, we need to return rather than throw if they are invalid when `return_if_invalid` is true
        let from_napi_value = if is_array && self.return_if_invalid {
          quote! {
            match <#ty as napi::bindgen_prelude::FromNapiValue>::from_napi_value(env, #arg_conversion) {
              Ok(value) => value,
              Err(err) => {
                // InvalidArg, ObjectExpected, StringExpected ...
                if err.status < napi::bindgen_prelude::Status::GenericFailure {
                  return Ok(std::ptr::null_mut());
                } else {
                  return Err(err);
                }
              }
            }
          }
        } else {
          quote! {
            <#ty as napi::bindgen_prelude::FromNapiValue>::from_napi_value(env, #arg_conversion)?
          }
        };
        let q = quote! {
          let #arg_name = {
            #type_check
            #from_napi_value
          };
        };
        Ok((q, arg_type, quote! { __napi_phantom_from_napi_value() }))
      }
    }
  }

  fn gen_cb_arg_conversion(
    &self,
    arg_name: &Ident,
    index: usize,
    cb: &CallbackArg,
  ) -> BindgenResult<TokenStream> {
    let mut inputs = vec![];
    let mut arg_conversions = vec![];

    for (i, ty) in cb.args.iter().enumerate() {
      let cb_arg_ident = Ident::new(&format!("callback_arg_{i}"), Span::call_site());
      inputs.push(quote! { #cb_arg_ident: #ty });
      let mut maybe_has_lifetime_ty = ty.clone();
      hidden_ty_lifetime(&mut maybe_has_lifetime_ty)?;
      arg_conversions.push(
        quote! { <#maybe_has_lifetime_ty as napi::bindgen_prelude::ToNapiValue>::to_napi_value(env, #cb_arg_ident)? },
      );
    }

    let ret = match &cb.ret {
      Some(ty) => {
        quote! {
          let ret = <#ty as napi::bindgen_prelude::FromNapiValue>::from_napi_value(env, ret_ptr)?;

          Ok(ret)
        }
      }
      None => quote! { Ok(()) },
    };

    Ok(quote! {
      napi::bindgen_prelude::assert_type_of!(env, cb.get_arg(#index), napi::bindgen_prelude::ValueType::Function)?;
      let #arg_name = |#(#inputs),*| {
        let args = vec![
          #(#arg_conversions),*
        ];

        let mut ret_ptr = std::ptr::null_mut();

        napi::bindgen_prelude::check_pending_exception!(
          env,
          napi::bindgen_prelude::sys::napi_call_function(
            env,
            cb.this(),
            cb.get_arg(#index),
            args.len(),
            args.as_ptr(),
            &mut ret_ptr
          )
        )?;

        #ret
      };
    })
  }

  fn gen_fn_receiver(&self) -> TokenStream {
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
  fn gen_async_non_static_receiver_check(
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

  fn gen_fn_return(&self, ret: &Ident) -> BindgenResult<TokenStream> {
    let js_name = &self.js_name;

    if let Some(ty) = &self.ret {
      let ty_string = ty.into_token_stream().to_string();
      let is_return_self = ty_string == "& Self" || ty_string == "&mut Self";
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
      } else if self.is_ret_result {
        if self.is_async {
          Ok(quote! {
            <#ty as napi::bindgen_prelude::ToNapiValue>::to_napi_value(env, #ret)
          })
        } else if is_return_self {
          Ok(quote! { #ret.map(|_| cb.this()) })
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
      } else if is_return_self {
        Ok(quote! { Ok(cb.this()) })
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

  fn gen_fn_register(&self) -> TokenStream {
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

fn hidden_ty_lifetime(ty: &mut syn::Type) -> BindgenResult<()> {
  match ty {
    Type::Path(TypePath {
      path: syn::Path { segments, .. },
      ..
    }) => {
      if let Some(syn::PathSegment {
        arguments:
          syn::PathArguments::AngleBracketed(syn::AngleBracketedGenericArguments { args, .. }),
        ..
      }) = segments.last_mut()
      {
        let mut has_lifetime = false;
        if let Some(syn::GenericArgument::Lifetime(lt)) = args.first_mut() {
          *lt = syn::Lifetime::new("'_", Span::call_site());
          has_lifetime = true;
        }
        for arg in args.iter_mut().skip(if has_lifetime { 1 } else { 0 }) {
          if let syn::GenericArgument::Type(ty) = arg {
            hidden_ty_lifetime(ty)?;
          }
        }
      }
    }
    Type::Reference(TypeReference {
      lifetime: Some(lt), ..
    }) => {
      *lt = syn::Lifetime::new("'_", Span::call_site());
    }
    _ => {}
  }
  Ok(())
}

/// Whether `ty` is a `Reference<T>`.
/// A qualified path such as `<H as Handles>::Reference<T>` counts too, as
/// `has_exact_arg` reads its last segment the same way. An unqualified path
/// needs its type argument, so a user class named `Reference` does not count.
fn is_reference_type(ty: &Type) -> bool {
  let Type::Path(TypePath { qself, path, .. }) = ty else {
    return false;
  };
  path.segments.last().is_some_and(|segment| {
    segment.ident == "Reference"
      && (qself.is_some() || matches!(segment.arguments, syn::PathArguments::AngleBracketed(_)))
  })
}

fn make_ref(input: TokenStream) -> TokenStream {
  quote! {
    _napi_native_borrow_scope.root_value(env, #input)?;
  }
}

struct ArgConversions {
  pub args: Vec<TokenStream>,
  pub arg_conversions: Vec<TokenStream>,
  pub this_conversions: Vec<TokenStream>,
  pub receiver_unwrap: TokenStream,
  pub receiver_dependent_conversions: Vec<TokenStream>,
  pub receiver_conversion: TokenStream,
  pub refs: Vec<TokenStream>,
  pub mut_ref_spans: Vec<Span>,
  pub unsafe_: bool,
}

#[derive(Debug, PartialEq, Eq)]
enum NapiArgType {
  Ref,
  MutRef,
  Value,
  Env,
}

impl NapiArgType {
  fn is_ref(&self) -> bool {
    matches!(self, NapiArgType::Ref | NapiArgType::MutRef)
  }
}

#[cfg(test)]
mod tests {
  use super::is_reference_type;

  #[test]
  fn receiver_guard_matches_reference_spellings() {
    let guarded = [
      "Reference<Child>",
      "napi::bindgen_prelude::Reference<Child>",
      "<H as Handles>::Reference<Child>",
    ];
    for ty in guarded {
      let ty: syn::Type = syn::parse_str(ty).unwrap();
      assert!(is_reference_type(&ty), "{}", quote::quote!(#ty));
    }
    let ordinary = [
      "Reference",
      "Option<Reference<Child>>",
      "&Reference<Child>",
      "ClassInstance<Child>",
    ];
    for ty in ordinary {
      let ty: syn::Type = syn::parse_str(ty).unwrap();
      assert!(!is_reference_type(&ty), "{}", quote::quote!(#ty));
    }
  }
}
