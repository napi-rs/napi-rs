#[macro_use]
pub mod attrs;

mod doc_comments;
mod item_attr;
mod item_const_type;
mod item_enum;
mod item_fn;
mod item_impl;
mod item_struct;
mod structs;
mod symbol_key;
mod types;

use std::sync::atomic::AtomicUsize;

use attrs::BindgenAttrs;
use napi_derive_backend::{rm_raw_prefix, BindgenResult, Diagnostic, Napi};
use proc_macro2::{Ident, Span, TokenStream};
use quote::ToTokens;
use syn::parse::{Parse, ParseStream, Result as SynResult};

pub(crate) use symbol_key::symbol_key_attr;

static REGISTER_INDEX: AtomicUsize = AtomicUsize::new(0);

fn get_register_ident(name: &str) -> Ident {
  let new_name = format!(
    "__napi_register__{}_{}",
    rm_raw_prefix(name),
    REGISTER_INDEX.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
  );
  Ident::new(&new_name, Span::call_site())
}

/// For every item but structs, which have narrower checks for both attributes.
pub(crate) fn reject_class_struct_attrs(opts: &BindgenAttrs) -> BindgenResult<()> {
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
  Ok(())
}

fn reject_fn_only_attrs(item: &dyn ToTokens, opts: &BindgenAttrs) -> BindgenResult<()> {
  if opts.return_if_invalid().is_some() {
    bail_span!(
      item,
      "#[napi(return_if_invalid)] can only be applied to a function or method."
    );
  }
  if opts.catch_unwind().is_some() {
    bail_span!(
      item,
      "#[napi(catch_unwind)] can only be applied to a function or method."
    );
  }
  if opts.no_export().is_some() {
    bail_span!(
      item,
      "#[napi(no_export)] can only be applied to a function."
    );
  }
  Ok(())
}

struct AnyIdent(Ident);

impl Parse for AnyIdent {
  fn parse(input: ParseStream) -> SynResult<Self> {
    input.step(|cursor| match cursor.ident() {
      Some((ident, remaining)) => Ok((AnyIdent(ident), remaining)),
      None => Err(cursor.error("expected an identifier")),
    })
  }
}

pub trait ConvertToAST {
  fn convert_to_ast(&mut self, opts: &BindgenAttrs) -> BindgenResult<Napi>;
}

pub trait ParseNapi {
  fn parse_napi(&mut self, tokens: &mut TokenStream, opts: &BindgenAttrs) -> BindgenResult<Napi>;
}

impl ParseNapi for syn::Item {
  fn parse_napi(&mut self, tokens: &mut TokenStream, opts: &BindgenAttrs) -> BindgenResult<Napi> {
    if !matches!(self, syn::Item::Fn(_)) {
      if let Some((attr, span)) = symbol_key_attr(opts)? {
        return Err(Diagnostic::span_error(
          span,
          format!("{attr} is only supported on class methods, accessors and fields"),
        ));
      }
    }
    match self {
      syn::Item::Fn(f) => f.parse_napi(tokens, opts),
      syn::Item::Struct(s) => s.parse_napi(tokens, opts),
      syn::Item::Impl(i) => i.parse_napi(tokens, opts),
      syn::Item::Enum(e) => e.parse_napi(tokens, opts),
      syn::Item::Const(c) => c.parse_napi(tokens, opts),
      syn::Item::Type(c) => c.parse_napi(tokens, opts),
      _ => bail_span!(
        self,
        "#[napi] can only be applied to a function, struct, enum, const, mod or impl."
      ),
    }
  }
}
