use napi_derive_backend::{BindgenResult, Diagnostic, Napi, NapiConst, NapiItem, NapiType};
use proc_macro2::TokenStream;
use quote::ToTokens;
use syn::Visibility;

use super::{
  attrs::BindgenAttrs, doc_comments::extract_doc_comments, get_register_ident, ConvertToAST,
  ParseNapi,
};

impl ParseNapi for syn::ItemConst {
  fn parse_napi(&mut self, tokens: &mut TokenStream, opts: &BindgenAttrs) -> BindgenResult<Napi> {
    if opts.ts_args_type().is_some()
      || opts.ts_return_type().is_some()
      || opts.ts_type().is_some()
      || opts.custom_finalize().is_some()
    {
      bail_span!(
        self,
        "#[napi] can't be applied to a const with #[napi(ts_args_type)], #[napi(ts_return_type)] or #[napi(ts_type)] or #[napi(custom_finalize)]"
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
    let napi = self.convert_to_ast(opts);
    self.to_tokens(tokens);
    napi
  }
}

impl ConvertToAST for syn::ItemConst {
  fn convert_to_ast(&mut self, opts: &BindgenAttrs) -> BindgenResult<Napi> {
    match self.vis {
      Visibility::Public(_) => Ok(Napi {
        item: NapiItem::Const(NapiConst {
          name: self.ident.clone(),
          js_name: opts
            .js_name()
            .map_or_else(|| self.ident.to_string(), |(s, _)| s.to_string()),
          type_name: *self.ty.clone(),
          value: *self.expr.clone(),
          js_mod: opts.namespace().map(|(m, _)| m.to_owned()),
          comments: extract_doc_comments(&self.attrs),
          skip_typescript: opts.skip_typescript().is_some(),
          register_name: get_register_ident(self.ident.to_string().as_str()),
        }),
      }),
      _ => bail_span!(self, "only public const allowed"),
    }
  }
}

impl ParseNapi for syn::ItemType {
  fn parse_napi(&mut self, tokens: &mut TokenStream, opts: &BindgenAttrs) -> BindgenResult<Napi> {
    if opts.ts_args_type().is_some()
      || opts.ts_return_type().is_some()
      || opts.custom_finalize().is_some()
    {
      bail_span!(
        self,
        "#[napi] can't be applied to a type with #[napi(ts_args_type)], #[napi(ts_return_type)] or #[napi(custom_finalize)]"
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
    let napi = self.convert_to_ast(opts);
    self.to_tokens(tokens);
    napi
  }
}

impl ConvertToAST for syn::ItemType {
  fn convert_to_ast(&mut self, opts: &BindgenAttrs) -> BindgenResult<Napi> {
    let type_params = self
      .generics
      .type_params()
      .map(|param| param.ident.to_string())
      .collect::<Vec<String>>();
    let js_name = match opts.js_name() {
      Some((name, _)) => name.to_string(),
      _ => {
        let types = type_params.join(", ");

        if !types.is_empty() {
          format!("{}<{}>", self.ident, types)
        } else {
          self.ident.to_string()
        }
      }
    };

    match self.vis {
      Visibility::Public(_) => Ok(Napi {
        item: NapiItem::Type(NapiType {
          name: self.ident.clone(),
          js_name,
          type_params,
          value: *self.ty.clone(),
          js_mod: opts.namespace().map(|(m, _)| m.to_owned()),
          comments: extract_doc_comments(&self.attrs),
          skip_typescript: opts.skip_typescript().is_some(),
          register_name: get_register_ident(self.ident.to_string().as_str()),
        }),
      }),
      _ => bail_span!(self, "only public type allowed"),
    }
  }
}
