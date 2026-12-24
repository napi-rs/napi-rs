use std::collections::HashMap;
use std::sync::Mutex;

use convert_case::Case;
use napi_derive_backend::{
  to_case, BindgenResult, CallbackArg, Diagnostic, FnKind, FnSelf, Napi, NapiFn, NapiFnArg,
  NapiFnArgKind, NapiItem,
};
use proc_macro2::{Ident, TokenStream};
use quote::ToTokens;
use syn::{Attribute, Signature, Visibility};

use super::{
  attrs::BindgenAttrs,
  doc_comments::extract_doc_comments,
  get_register_ident,
  item_attr::find_ts_arg_type_and_remove_attribute,
  item_struct::GENERATOR_STRUCT,
  symbol_key_attr,
  types::{
    extract_callback_trait_types, extract_fn_closure_generics, extract_result_ty, replace_self,
  },
  ConvertToAST, ParseNapi,
};

impl ParseNapi for syn::ItemFn {
  fn parse_napi(&mut self, tokens: &mut TokenStream, opts: &BindgenAttrs) -> BindgenResult<Napi> {
    if opts.ts_type().is_some()
      && (opts.ts_args_type().is_some() || opts.ts_return_type().is_some())
    {
      bail_span!(
        self,
        "#[napi] with ts_type cannot be combined with ts_args_type, ts_return_type in function"
      );
    }
    if opts.return_if_invalid().is_some() && opts.strict().is_some() {
      bail_span!(
        self,
        "#[napi(return_if_invalid)] can't be used with #[napi(strict)]"
      );
    }
    let napi = self.convert_to_ast(opts);
    self.to_tokens(tokens);

    napi
  }
}

impl ConvertToAST for syn::ItemFn {
  fn convert_to_ast(&mut self, opts: &BindgenAttrs) -> BindgenResult<Napi> {
    let func = napi_fn_from_decl(
      &mut self.sig,
      opts,
      self.attrs.clone(),
      self.vis.clone(),
      None,
      None,
    )?;

    Ok(Napi {
      item: NapiItem::Fn(func),
    })
  }
}

pub(super) fn napi_fn_from_decl(
  sig: &mut Signature,
  opts: &BindgenAttrs,
  attrs: Vec<Attribute>,
  vis: Visibility,
  parent: Option<&Ident>,
  parent_js_name: Option<String>,
) -> BindgenResult<NapiFn> {
  if let Some(span) = opts.disposable() {
    return Err(Diagnostic::span_error(
      *span,
      "#[napi(disposable)] can only be applied to a class struct",
    ));
  }
  if let Some(span) = opts.copy() {
    return Err(Diagnostic::span_error(
      *span,
      "#[napi(copy)] can only be applied to a class struct",
    ));
  }
  let symbol_for = opts
    .symbol_for()
    .map(|(name, span)| (name.to_owned(), span));
  let well_known_symbol = opts
    .well_known_symbol()
    .map(|(name, span)| (name.to_owned(), span));
  if let Some((attr, span)) = symbol_key_attr(opts)? {
    if opts.js_name().is_some() {
      return Err(Diagnostic::span_error(
        span,
        format!("{attr} cannot be combined with js_name"),
      ));
    }
    if matches!(opts.getter(), Some(Some(_))) || matches!(opts.setter(), Some(Some(_))) {
      return Err(Diagnostic::span_error(
        span,
        format!("{attr} cannot be combined with a getter or setter name"),
      ));
    }
    if opts.constructor().is_some() {
      return Err(Diagnostic::span_error(
        span,
        format!("{attr} is not supported on constructors"),
      ));
    }
    if parent.is_none() || opts.module_exports().is_some() {
      return Err(Diagnostic::span_error(
        span,
        format!("{attr} is only supported on class methods, accessors and fields"),
      ));
    }
  }
  let mut errors = vec![];

  let syn::Signature {
    ident,
    asyncness,
    output,
    generics,
    ..
  } = sig.clone();

  let mut fn_self = None;
  let callback_traits = extract_fn_closure_generics(&generics)?;

  let args = sig
    .inputs
    .iter_mut()
    .filter_map(|arg| match arg {
      syn::FnArg::Typed(ref mut p) => {
        let ts_arg_type = find_ts_arg_type_and_remove_attribute(p, opts.ts_args_type().as_ref())
          .unwrap_or_else(|e| {
            errors.push(e);
            None
          });

        let ty_str = p.ty.to_token_stream().to_string();
        if let Some(path_arguments) = callback_traits.get(&ty_str) {
          match extract_callback_trait_types(path_arguments) {
            Ok((fn_args, fn_ret)) => Some(NapiFnArg {
              kind: NapiFnArgKind::Callback(Box::new(CallbackArg {
                pat: p.pat.clone(),
                args: fn_args,
                ret: fn_ret,
              })),
              ts_arg_type,
            }),
            Err(e) => {
              errors.push(e);
              None
            }
          }
        } else {
          let ty = replace_self(p.ty.as_ref().clone(), parent);
          *p.ty = ty;
          Some(NapiFnArg {
            kind: NapiFnArgKind::PatType(Box::new(p.clone())),
            ts_arg_type,
          })
        }
      }
      syn::FnArg::Receiver(r) => {
        if parent.is_some() {
          assert!(fn_self.is_none());
          match &r.kind {
            syn::ReceiverKind::Reference(_, lifetime, mutability) => {
              if let Some(lifetime) = lifetime {
                if lifetime.ident == "static" {
                  if mutability.is_some() {
                    errors.push(err_span!(
                      lifetime,
                      "`&'static mut self` is not allowed in `#[napi]` methods because the JS object may be garbage-collected; use `&mut self` instead"
                    ));
                  } else {
                    errors.push(err_span!(
                      lifetime,
                      "`&'static self` is not allowed in `#[napi]` methods because the JS object may be garbage-collected; use `&self` instead"
                    ));
                  }
                }
              }
              if mutability.is_some() {
                fn_self = Some(FnSelf::MutRef);
              } else {
                fn_self = Some(FnSelf::Ref);
              }
            }
            _ => {
              errors.push(err_span!(
                r,
                "The native methods can't move values from napi. Try `&self` or `&mut self` instead."
              ));
            }
          }
        } else {
          errors.push(err_span!(r, "arguments cannot be `self`"));
        }
        None
      }
    })
    .collect::<Vec<_>>();

  let (ret, is_ret_result) = match output {
    syn::ReturnType::Default => (None, false),
    syn::ReturnType::Type(_, ty) => {
      let result_ty = extract_result_ty(&ty)?;
      if let Some(result_ty) = result_ty {
        (Some(replace_self(result_ty, parent)), true)
      } else {
        (Some(replace_self(*ty, parent)), false)
      }
    }
  };

  Diagnostic::from_vec(errors).and_then(|_| {
    let js_name = if let Some(prop_name) = opts.getter() {
      opts.js_name().map_or_else(
        || {
          if let Some(ident) = prop_name {
            ident.to_string()
          } else {
            to_case(ident.to_string().trim_start_matches("get_"), Case::Camel)
          }
        },
        |(js_name, _)| js_name.to_owned(),
      )
    } else if let Some(prop_name) = opts.setter() {
      opts.js_name().map_or_else(
        || {
          if let Some(ident) = prop_name {
            ident.to_string()
          } else {
            to_case(ident.to_string().trim_start_matches("set_"), Case::Camel)
          }
        },
        |(js_name, _)| js_name.to_owned(),
      )
    } else if opts.constructor().is_some() {
      "constructor".to_owned()
    } else if opts.module_exports().is_some() {
      if opts.js_name().is_some() {
        bail_span!(sig.ident, "module_exports fn can't have js_name");
      }
      if opts.getter().is_some() || opts.setter().is_some() {
        bail_span!(sig.ident, "module_exports fn can't have getter or setter");
      }
      if opts.factory().is_some() || opts.constructor().is_some() {
        bail_span!(
          sig.ident,
          "module_exports fn can't have factory or constructor"
        );
      }
      if opts.strict().is_some() {
        bail_span!(sig.ident, "module_exports fn can't have strict");
      }
      if opts.return_if_invalid().is_some() {
        bail_span!(sig.ident, "module_exports fn can't have return_if_invalid");
      }

      if parent.is_some() {
        bail_span!(sig.ident, "module_exports fn can't inside impl block");
      }

      if !generics.params.is_empty() {
        bail_span!(sig.ident, "module_exports fn can't have generic parameters");
      }

      if opts.no_export().is_some() {
        bail_span!(
          sig.ident,
          "#[napi(no_export)] can not be used with module_exports attribute"
        );
      }

      for arg in args.iter() {
        match &arg.kind {
          NapiFnArgKind::Callback(_) => {
            bail_span!(sig.ident, "module_exports fn can't have callback arguments");
          }
          NapiFnArgKind::PatType(pat) => {
            if arg.ts_arg_type.is_some() {
              bail_span!(sig.ident, "module_exports fn can't have ts_arg_type");
            }
            if let syn::Type::Path(syn::TypePath {
              path: syn::Path { segments, .. },
              ..
            }) = &*pat.ty
            {
              if let Some(segment) = segments.last() {
                if segment.ident != "Env" && segment.ident != "Object" {
                  bail_span!(
                    sig.ident,
                    "module_exports fn can only accept Env or Object as argument"
                  );
                }
                continue;
              }
            }
            if let syn::Type::Reference(syn::TypeReference { elem, .. }) = &*pat.ty {
              if let syn::Type::Path(syn::TypePath {
                path: syn::Path { segments, .. },
                ..
              }) = &**elem
              {
                if let Some(segment) = segments.last() {
                  if segment.ident != "Env" && segment.ident != "Object" {
                    bail_span!(
                      sig.ident,
                      "module_exports fn can only accept Env or Object as argument"
                    );
                  }
                  continue;
                }
              }
            }
          }
        }
        bail_span!(
          sig.ident,
          "module_exports fn can only accept Env or Object as argument"
        );
      }

      if let syn::ReturnType::Type(_, ty) = &sig.output {
        if let syn::Type::Path(syn::TypePath {
          path: syn::Path { segments, .. },
          ..
        }) = &**ty
        {
          if let Some(segment) = segments.last() {
            if segment.ident != "Result" && segment.ident != "()" {
              bail_span!(
                sig.ident,
                "module_exports fn can only return Result<()> or (), got {}",
                segment.ident
              );
            }
            if segment.ident == "Result" {
              if let syn::PathArguments::AngleBracketed(syn::AngleBracketedGenericArguments {
                args,
                ..
              }) = &segment.arguments
              {
                if args.len() != 1 {
                  bail_span!(
                    segment.ident,
                    "module_exports fn can only return Result<()> or ()"
                  );
                }
                if let syn::GenericArgument::Type(syn::Type::Tuple(syn::TypeTuple {
                  elems, ..
                })) = &args[0]
                {
                  if !elems.empty_or_trailing() {
                    bail_span!(
                      segment.ident,
                      "module_exports fn can only return Result<()> or ()"
                    );
                  }
                } else {
                  bail_span!(
                    segment.ident,
                    "module_exports fn can only return Result<()> or ()"
                  );
                }
              } else {
                bail_span!(
                  segment.ident,
                  "module_exports fn can only return Result<()> or ()"
                );
              }
            }
          }
        }
      }

      to_case(ident.to_string(), Case::Camel)
    } else {
      opts.js_name().map_or_else(
        || to_case(ident.to_string(), Case::Camel),
        |(js_name, _)| js_name.to_owned(),
      )
    };

    let namespace = opts.namespace().map(|(m, _)| m.to_owned());
    let (parent_is_generator, parent_is_async_generator) = if let Some(p) = parent {
      let generator_struct = GENERATOR_STRUCT.get_or_init(|| Mutex::new(HashMap::new()));
      let generator_struct = generator_struct
        .lock()
        .expect("Lock generator struct failed");

      let key = namespace
        .as_ref()
        .map(|n| format!("{n}::{p}"))
        .unwrap_or_else(|| p.to_string());
      *generator_struct.get(&key).unwrap_or(&(false, false))
    } else {
      (false, false)
    };

    let kind = fn_kind(opts);

    if !matches!(kind, FnKind::Normal) && parent.is_none() {
      bail_span!(
        sig.ident,
        "Only fn in impl block can be marked as factory, constructor, getter or setter"
      );
    }

    if matches!(kind, FnKind::Constructor) && asyncness.is_some() {
      bail_span!(sig.ident, "Constructor don't support asynchronous function");
    }

    // `writable`, `enumerable` and `configurable` default to `true`, but static
    // methods and factories have always been defined with all three off. Keep
    // that default for them and apply only the flags that are written out.
    let is_static =
      parent.is_some() && fn_self.is_none() && matches!(kind, FnKind::Normal | FnKind::Factory);
    // A static `Symbol.hasInstance` replaces `instanceof` for the class, and
    // napi-rs uses `instanceof` itself to check class arguments.
    if is_static {
      if let Some((name, span)) = &well_known_symbol {
        if name == "hasInstance" {
          return Err(Diagnostic::span_error(
            *span,
            "well_known_symbol = \"hasInstance\" is not supported on static methods and factories, \
             because it changes the instanceof checks that napi-rs runs on this class",
          ));
        }
      }
    }
    let [writable, enumerable, configurable] = if is_static {
      opts
        .given_property_flags()
        .map(|flag| flag.unwrap_or(false))
    } else {
      [opts.writable(), opts.enumerable(), opts.configurable()]
    };

    Ok(NapiFn {
      name: ident.clone(),
      js_name,
      symbol_for: symbol_for.clone(),
      well_known_symbol,
      module_exports: opts.module_exports().is_some(),
      args,
      ret,
      is_ret_result,
      is_async: asyncness.is_some(),
      within_async_runtime: opts.async_runtime().is_some(),
      vis,
      kind,
      fn_self,
      parent: parent.cloned(),
      parent_js_name,
      comments: extract_doc_comments(&attrs),
      attrs,
      strict: opts.strict().is_some(),
      return_if_invalid: opts.return_if_invalid().is_some(),
      js_mod: opts.namespace().map(|(m, _)| m.to_owned()),
      ts_type: opts.ts_type().map(|(m, _)| m.to_owned()),
      ts_generic_types: opts.ts_generic_types().map(|(m, _)| m.to_owned()),
      ts_args_type: opts.ts_args_type().map(|(m, _)| m.to_owned()),
      ts_return_type: opts.ts_return_type().map(|(m, _)| m.to_owned()),
      skip_typescript: opts.skip_typescript().is_some() || symbol_for.is_some(),
      parent_is_generator,
      parent_is_async_generator,
      writable,
      enumerable,
      configurable,
      catch_unwind: opts.catch_unwind().is_some(),
      unsafe_: matches!(sig.safety, syn::Safety::Unsafe(_)),
      register_name: get_register_ident(ident.to_string().as_str()),
      no_export: opts.no_export().is_some(),
    })
  })
}

fn fn_kind(opts: &BindgenAttrs) -> FnKind {
  let mut kind = FnKind::Normal;

  if opts.getter().is_some() {
    kind = FnKind::Getter;
  }

  if opts.setter().is_some() {
    kind = FnKind::Setter;
  }

  if opts.constructor().is_some() {
    kind = FnKind::Constructor;
  }

  if opts.factory().is_some() {
    kind = FnKind::Factory;
  }

  kind
}
