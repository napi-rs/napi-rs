use convert_case::Case;
use napi_derive_backend::{to_case, BindgenResult, Diagnostic, FnKind, Napi, NapiImpl, NapiItem};
use proc_macro2::TokenStream;
use quote::ToTokens;
use syn::{PathSegment, Type, Visibility};

use super::{
  attrs::BindgenAttrs,
  doc_comments::extract_doc_comments,
  get_register_ident,
  item_fn::{napi_fn_from_decl, ParentImpl},
  reject_class_struct_attrs, reject_fn_only_attrs,
  structs::{check_struct_of_impl, iterator_struct_of_impl, struct_of_impl},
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
    reject_class_struct_attrs(opts)?;
    reject_fn_only_attrs(self, opts)?;
    // #[napi] macro will be remove from impl items after converted to ast
    let napi = self.convert_to_ast(opts);
    self.to_tokens(tokens);

    napi
  }
}

impl ConvertToAST for syn::ItemImpl {
  fn convert_to_ast(&mut self, impl_opts: &BindgenAttrs) -> BindgenResult<Napi> {
    let struct_path = match get_ty(&mut self.self_ty) {
      syn::Type::Path(syn::TypePath {
        ref mut path,
        qself: None,
        ..
      }) => path,
      _ => {
        bail_span!(self.self_ty, "unsupported self type in #[napi] impl")
      }
    };

    let (struct_name, has_lifetime) = extract_path_ident(struct_path)?;

    let namespace = impl_opts.namespace().map(|(m, _)| m.to_owned());
    // Not found for a `Task`, whose struct needs no `#[napi]`.
    let expanded_struct = struct_of_impl(struct_path, namespace.as_deref());
    let iterator_struct = iterator_struct_of_impl(struct_path, namespace.as_deref());
    let struct_has_namespace = expanded_struct
      .as_ref()
      .is_some_and(|expanded| expanded.namespace.is_some());
    let parent_is_disposable = expanded_struct
      .as_ref()
      .is_some_and(|expanded| expanded.disposable);
    let struct_js_name = expanded_struct.map_or_else(
      || to_case(struct_name.to_string(), Case::UpperCamel),
      |expanded| expanded.js_name,
    );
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
          check_struct_of_impl(
            struct_path,
            namespace.as_deref(),
            opts.constructor().is_some(),
          )?;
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
          Some(ParentImpl {
            struct_name: &struct_name,
            struct_js_name: &struct_js_name,
            namespace: namespace.as_deref(),
            struct_has_namespace,
            iterator_struct: iterator_struct.as_ref(),
          }),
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
