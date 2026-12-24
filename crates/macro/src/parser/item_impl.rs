use convert_case::Case;
use napi_derive_backend::{to_case, BindgenResult, Diagnostic, FnKind, Napi, NapiImpl, NapiItem};
use proc_macro2::TokenStream;
use quote::ToTokens;
use syn::{PathSegment, Type, Visibility};

use super::{
  attrs::{check_recorded_struct_for_impl, is_recorded_struct_disposable, BindgenAttrs},
  doc_comments::extract_doc_comments,
  get_register_ident,
  item_fn::napi_fn_from_decl,
  types::{extract_path_ident, get_ty},
  ConvertToAST, ParseNapi,
};

impl ParseNapi for syn::ItemImpl {
  fn parse_napi(&mut self, tokens: &mut TokenStream, opts: &BindgenAttrs) -> BindgenResult<Napi> {
    if opts.ts_args_type().is_some()
      || opts.ts_return_type().is_some()
      || opts.skip_typescript().is_some()
      || opts.ts_type().is_some()
      || opts.custom_finalize().is_some()
    {
      bail_span!(
        self,
        "#[napi] can't be applied to impl with #[napi(ts_args_type)], #[napi(ts_return_type)], #[napi(skip_typescript)] or #[napi(ts_type)] or #[napi(custom_finalize)]"
      );
    }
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
    if opts.return_if_invalid().is_some() {
      bail_span!(
        self,
        "#[napi(return_if_invalid)] can only be applied to a function or method."
      );
    }
    if opts.catch_unwind().is_some() {
      bail_span!(
        self,
        "#[napi(catch_unwind)] can only be applied to a function or method."
      );
    }
    if opts.no_export().is_some() {
      bail_span!(
        self,
        "#[napi(no_export)] can only be applied to a function."
      );
    }
    // #[napi] macro will be remove from impl items after converted to ast
    let napi = self.convert_to_ast(opts);
    self.to_tokens(tokens);

    napi
  }
}

impl ConvertToAST for syn::ItemImpl {
  fn convert_to_ast(&mut self, impl_opts: &BindgenAttrs) -> BindgenResult<Napi> {
    let struct_name = match get_ty(&mut self.self_ty) {
      syn::Type::Path(syn::TypePath {
        ref mut path,
        qself: None,
        ..
      }) => path,
      _ => {
        bail_span!(self.self_ty, "unsupported self type in #[napi] impl")
      }
    };

    let (struct_name, has_lifetime) = extract_path_ident(struct_name)?;

    // Check if this struct was recorded with a custom js_name, fallback to default if not found
    let mut struct_js_name =
      match check_recorded_struct_for_impl(&struct_name, &BindgenAttrs::default()) {
        Ok(recorded_js_name) => recorded_js_name,
        Err(_) => to_case(struct_name.to_string(), Case::UpperCamel),
      };
    let parent_is_disposable = is_recorded_struct_disposable(&struct_name);
    let mut items = vec![];
    let mut task_output_type = None;
    let mut iterator_yield_type = None;
    let mut iterator_next_type = None;
    let mut iterator_return_type = None;
    let mut async_iterator_yield_type = None;
    let mut async_iterator_next_type = None;
    let mut async_iterator_return_type = None;
    for item in self.items.iter_mut() {
      if let Some(method) = match item {
        syn::ImplItem::Fn(m) => Some(m),
        syn::ImplItem::Type(m) => {
          if let Some((t, _)) = &self.trait_ {
            if let Some(PathSegment { ident, .. }) = t.segments.last() {
              if (ident == "Task" || ident == "ScopedTask") && m.ident == "JsValue" {
                task_output_type = Some(m.ty.clone());
              } else if ident == "Generator" || ident == "ScopedGenerator" {
                if let Type::Path(_) = &m.ty {
                  if m.ident == "Yield" {
                    iterator_yield_type = Some(m.ty.clone());
                  } else if m.ident == "Next" {
                    iterator_next_type = Some(m.ty.clone());
                  } else if m.ident == "Return" {
                    iterator_return_type = Some(m.ty.clone());
                  }
                }
              } else if ident == "AsyncGenerator" {
                if let Type::Path(_) = &m.ty {
                  if m.ident == "Yield" {
                    async_iterator_yield_type = Some(m.ty.clone());
                  } else if m.ident == "Next" {
                    async_iterator_next_type = Some(m.ty.clone());
                  } else if m.ident == "Return" {
                    async_iterator_return_type = Some(m.ty.clone());
                  }
                }
              }
            }
          }
          None
        }
        _ => {
          bail_span!(item, "unsupported impl item in #[napi]")
        }
      } {
        let opts = BindgenAttrs::find(&mut method.attrs)?;

        // it'd better only care methods decorated with `#[napi]` attribute
        if !opts.exists {
          continue;
        }

        if opts.constructor().is_some() || opts.factory().is_some() {
          struct_js_name = check_recorded_struct_for_impl(&struct_name, &opts)?;
        }

        let vis = method.vis.clone();

        match &vis {
          Visibility::Public(_) => {}
          _ => {
            bail_span!(method.sig.ident, "only pub method supported by #[napi].",);
          }
        }

        let func = napi_fn_from_decl(
          &mut method.sig,
          &opts,
          method.attrs.clone(),
          vis,
          Some(&struct_name),
          Some(struct_js_name.clone()),
        )?;

        if parent_is_disposable
          && (func.fn_self.is_some() || matches!(func.kind, FnKind::Getter | FnKind::Setter))
        {
          if let Some((name, span)) = &func.well_known_symbol {
            if name == "dispose" {
              return Err(Diagnostic::span_error(
                *span,
                "#[napi(disposable)] already defines [Symbol.dispose] on this class; remove well_known_symbol = \"dispose\" on this member",
              ));
            }
          }
        }

        items.push(func);
      }
    }

    let namespace = impl_opts.namespace().map(|(m, _)| m.to_owned());

    Ok(Napi {
      item: NapiItem::Impl(NapiImpl {
        name: struct_name.clone(),
        js_name: struct_js_name,
        items,
        task_output_type,
        iterator_yield_type,
        iterator_next_type,
        iterator_return_type,
        async_iterator_yield_type,
        async_iterator_next_type,
        async_iterator_return_type,
        has_lifetime,
        js_mod: namespace,
        comments: extract_doc_comments(&self.attrs),
        register_name: get_register_ident(format!("{struct_name}_impl").as_str()),
      }),
    })
  }
}
