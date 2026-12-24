use proc_macro2::{Ident, Span, TokenStream};
use syn::{spanned::Spanned, Type, TypePath, TypeReference};

use crate::{BindgenResult, CallbackArg, FnSelf, NapiFn, NapiFnArgKind, TYPEDARRAY_SLICE_TYPES};

impl NapiFn {
  pub(super) fn gen_arg_conversions(&self) -> BindgenResult<ArgConversions> {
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
      match self.fn_self {
        // `receiver_unwrap` always calls `register_native_borrow_with_value`. In a
        // `new_async` scope (root_values = true) that roots `cb.this()` or returns `Err`, so
        // `this` needs no second root.
        Some(FnSelf::Ref) => {
          receiver_unwrap = quote! {
            let this_ptr = cb.unwrap_raw::<#parent>()?;
            napi::bindgen_prelude::register_native_borrow_with_value(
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
            let this_ptr = cb.unwrap_raw::<#parent>()?;
            napi::bindgen_prelude::register_native_borrow_with_value(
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
}

pub(super) fn hidden_ty_lifetime(ty: &mut syn::Type) -> BindgenResult<()> {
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

fn make_ref(input: TokenStream) -> TokenStream {
  quote! {
    _napi_native_borrow_scope.root_value(env, #input)?;
  }
}

pub(super) struct ArgConversions {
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
