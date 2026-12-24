use std::collections::{HashMap, HashSet};
use std::sync::{LazyLock, Mutex, OnceLock};

use convert_case::Case;
use napi_derive_backend::{
  to_case, BindgenResult, Diagnostic, Napi, NapiArray, NapiClass, NapiItem, NapiObject, NapiStruct,
  NapiStructField, NapiStructKind, NapiTransparent,
};
use proc_macro2::{Ident, Span, TokenStream};
use quote::ToTokens;
use syn::ext::IdentExt;
use syn::{
  AngleBracketedGenericArguments, GenericArgument, Path, PathArguments, PathSegment, Type,
  Visibility,
};

use super::{
  attrs::{record_struct, BindgenAttrs},
  doc_comments::extract_doc_comments,
  get_register_ident, symbol_key_attr, ConvertToAST, ParseNapi,
};

/// Stores (is_sync_generator, is_async_generator) for each struct
pub(super) static GENERATOR_STRUCT: OnceLock<Mutex<HashMap<String, (bool, bool)>>> =
  OnceLock::new();

static KNOWN_JS_VALUE_TYPES_WITH_LIFETIME: LazyLock<HashSet<&str>> = LazyLock::new(|| {
  [
    "Array",
    "Function",
    "JsDate",
    "JsGlobal",
    "JsNumber",
    "JsString",
    "JsSymbol",
    "JsTimeout",
    "JSON",
    "Object",
    "PromiseRaw",
    "ReadableStream",
    "This",
    "Unknown",
    "WriteableStream",
  ]
  .into()
});

impl ParseNapi for syn::ItemStruct {
  fn parse_napi(&mut self, tokens: &mut TokenStream, opts: &BindgenAttrs) -> BindgenResult<Napi> {
    if opts.ts_args_type().is_some()
      || opts.ts_return_type().is_some()
      || opts.skip_typescript().is_some()
      || opts.ts_type().is_some()
    {
      bail_span!(
        self,
        "#[napi] can't be applied to a struct with #[napi(ts_args_type)], #[napi(ts_return_type)], #[napi(skip_typescript)] or #[napi(ts_type)]"
      );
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
    if opts.object().is_some() && opts.custom_finalize().is_some() {
      bail_span!(self, "Custom finalize is not supported for #[napi(object)]");
    }
    if let Some(span) = opts.disposable() {
      if opts.object().is_some()
        || opts.array().is_some()
        || opts.transparent().is_some()
        || opts.iterator().is_some()
        || opts.async_iterator().is_some()
      {
        return Err(Diagnostic::span_error(
          *span,
          "#[napi(disposable)] can only be applied to a class struct without object, array, transparent, iterator, or async_iterator",
        ));
      }
    }
    if let Some(span) = opts.copy() {
      if opts.object().is_some()
        || opts.array().is_some()
        || opts.transparent().is_some()
        || opts.iterator().is_some()
        || opts.async_iterator().is_some()
        || opts.custom_finalize().is_some()
        || opts.disposable().is_some()
      {
        return Err(Diagnostic::span_error(
          *span,
          "#[napi(copy)] can only be applied to a class struct without object, array, transparent, iterator, async_iterator, custom_finalize, or disposable",
        ));
      }
      if !self.generics.params.is_empty() {
        return Err(Diagnostic::span_error(
          *span,
          "#[napi(copy)] cannot be applied to a struct with lifetime or generic parameters",
        ));
      }
    }
    let napi = self.convert_to_ast(opts);
    self.to_tokens(tokens);

    napi
  }
}

impl ConvertToAST for syn::ItemStruct {
  fn convert_to_ast(&mut self, opts: &BindgenAttrs) -> BindgenResult<Napi> {
    let mut errors = vec![];

    let rust_struct_ident: Ident = self.ident.clone();
    let final_js_name_for_struct = opts.js_name().map_or_else(
      || to_case(self.ident.to_string(), Case::Pascal),
      |(attr_js_name, _span)| attr_js_name.to_owned(),
    );

    let use_nullable = opts.use_nullable();
    let disposable = opts.disposable().is_some();
    let (fields, is_tuple) = convert_fields(
      &mut self.fields,
      true,
      opts.object().is_none() && opts.array().is_none() && opts.transparent().is_none(),
    )?;

    if disposable {
      if let Some(span) = fields.iter().find_map(|f| match &f.well_known_symbol {
        Some((name, span)) if name == "dispose" => Some(*span),
        _ => None,
      }) {
        return Err(Diagnostic::span_error(
          span,
          "#[napi(disposable)] already defines [Symbol.dispose] on this class; remove well_known_symbol = \"dispose\" on this field",
        ));
      }
    }

    record_struct(&rust_struct_ident, final_js_name_for_struct.clone(), opts);
    let namespace = opts.namespace().map(|(m, _)| m.to_owned());
    let type_tag = opts.type_tag().map(|(s, _)| s.to_owned());
    let implement_iterator = opts.iterator().is_some();
    let implement_async_iterator = opts.async_iterator().is_some();

    if implement_iterator && implement_async_iterator {
      bail_span!(
        self,
        "Cannot use both #[napi(iterator)] and #[napi(async_iterator)] on the same struct. \
         Use #[napi(iterator)] for synchronous iteration (impl Generator) or \
         #[napi(async_iterator)] for async iteration (impl AsyncGenerator)"
      );
    }

    if (implement_iterator || implement_async_iterator)
      && self
        .fields
        .iter()
        .filter(|f| matches!(f.vis, Visibility::Public(_)))
        .filter_map(|f| f.ident.clone())
        .map(|ident| ident.to_string())
        .any(|field_name| field_name == "next" || field_name == "throw" || field_name == "return")
    {
      bail_span!(
        self,
        "Generator structs cannot have public fields named `next`, `throw`, or `return`."
      );
    }

    let generator_struct = GENERATOR_STRUCT.get_or_init(|| Mutex::new(HashMap::new()));
    let mut generator_struct = generator_struct
      .lock()
      .expect("Lock generator struct failed");
    let key = namespace
      .as_ref()
      .map(|n| format!("{n}::{rust_struct_ident}"))
      .unwrap_or_else(|| rust_struct_ident.to_string());
    generator_struct.insert(key, (implement_iterator, implement_async_iterator));
    drop(generator_struct);

    let transparent = opts
      .transparent()
      .is_some()
      .then(|| -> Result<_, Diagnostic> {
        if !is_tuple || self.fields.len() != 1 {
          bail_span!(
            self,
            "#[napi(transparent)] can only be applied to a struct with a single field tuple",
          )
        }
        let first_field = self.fields.iter().next().unwrap();
        Ok(first_field.ty.clone())
      })
      .transpose()?;

    let struct_kind = if let Some(transparent) = transparent {
      NapiStructKind::Transparent(NapiTransparent {
        ty: transparent,
        object_from_js: opts.object_from_js(),
        object_to_js: opts.object_to_js(),
      })
    } else if opts.array().is_some() {
      if !is_tuple {
        bail_span!(self, "#[napi(array)] can only be applied to a tuple struct",)
      }
      NapiStructKind::Array(NapiArray {
        fields,
        object_from_js: opts.object_from_js(),
        object_to_js: opts.object_to_js(),
      })
    } else if opts.object().is_some() {
      NapiStructKind::Object(NapiObject {
        fields,
        object_from_js: opts.object_from_js(),
        object_to_js: opts.object_to_js(),
        is_tuple,
      })
    } else {
      // field lifetime check, JsValue types with lifetime can't be assigned to a field of napi class struct
      for syn::Field { ty, .. } in self.fields.iter() {
        if let syn::Type::Path(syn::TypePath { path, .. }) = ty {
          if let Some(PathSegment {
            ident,
            arguments:
              syn::PathArguments::AngleBracketed(syn::AngleBracketedGenericArguments { args, .. }),
            ..
          }) = path.segments.last()
          {
            if let Some(GenericArgument::Lifetime(syn::Lifetime { .. })) = args.first() {
              // has lifetime and type name matched with known js value types
              if KNOWN_JS_VALUE_TYPES_WITH_LIFETIME.contains(ident.to_string().as_str()) {
                // TODO: add link for more information
                errors.push(err_span!(
                  ty,
                  "Can't assign {} to a field of napi class struct",
                  ident
                ));
              }
            }
          }
        }
      }
      NapiStructKind::Class(NapiClass {
        fields,
        ctor: opts.constructor().is_some(),
        implement_iterator,
        implement_async_iterator,
        is_tuple,
        use_custom_finalize: opts.custom_finalize().is_some(),
        disposable,
        copy: opts.copy().is_some(),
      })
    };

    match &struct_kind {
      NapiStructKind::Transparent(_) => {}
      NapiStructKind::Class(class) if !class.ctor => {}
      _ => {
        for field in self.fields.iter() {
          if !matches!(field.vis, syn::Visibility::Public(_)) {
            errors.push(err_span!(
              field,
              "#[napi] requires all struct fields to be public to mark struct as constructor or object shape\nthis field is not public."
            ));
          }
        }
      }
    };

    if self.generics.lifetimes().size_hint().0 > 1 {
      errors.push(err_span!(
        self,
        "struct with multiple generic parameters is not supported"
      ));
    }

    let lifetime = if let Some(lifetime) = self.generics.lifetimes().next() {
      if !lifetime.bounds.is_empty() {
        bail_span!(lifetime.bounds, "unsupported self type in #[napi] impl")
      }
      Some(lifetime.lifetime.to_string())
    } else {
      None
    };

    Diagnostic::from_vec(errors).map(|()| Napi {
      item: NapiItem::Struct(NapiStruct {
        js_name: final_js_name_for_struct,
        name: rust_struct_ident.clone(),
        kind: struct_kind,
        js_mod: namespace,
        use_nullable,
        register_name: get_register_ident(format!("{rust_struct_ident}_struct").as_str()),
        comments: extract_doc_comments(&self.attrs),
        has_lifetime: lifetime.is_some(),
        is_generator: implement_iterator,
        is_async_generator: implement_async_iterator,
        type_tag,
      }),
    })
  }
}

pub(super) fn convert_fields(
  fields: &mut syn::Fields,
  check_vis: bool,
  allow_symbol: bool,
) -> BindgenResult<(Vec<NapiStructField>, bool)> {
  let mut napi_fields = vec![];
  let is_tuple = matches!(fields, syn::Fields::Unnamed(_));
  for (i, field) in fields.iter_mut().enumerate() {
    if check_vis && !matches!(field.vis, syn::Visibility::Public(_)) {
      continue;
    }

    let field_opts = BindgenAttrs::find(&mut field.attrs)?;

    if let Some(span) = field_opts.disposable() {
      return Err(Diagnostic::span_error(
        *span,
        "#[napi(disposable)] can only be applied to a class struct",
      ));
    }
    if let Some(span) = field_opts.copy() {
      return Err(Diagnostic::span_error(
        *span,
        "#[napi(copy)] can only be applied to a class struct",
      ));
    }

    let symbol_for = field_opts
      .symbol_for()
      .map(|(name, span)| (name.to_owned(), span));
    let well_known_symbol = field_opts
      .well_known_symbol()
      .map(|(name, span)| (name.to_owned(), span));
    if let Some((attr, span)) = symbol_key_attr(&field_opts)? {
      if field_opts.js_name().is_some() {
        return Err(Diagnostic::span_error(
          span,
          format!("{attr} cannot be combined with js_name"),
        ));
      }
      if !allow_symbol {
        return Err(Diagnostic::span_error(
          span,
          format!("{attr} is only supported on class fields"),
        ));
      }
      if field_opts.skip().is_some() {
        return Err(Diagnostic::span_error(
          span,
          format!("{attr} has no effect on a skipped field"),
        ));
      }
    }

    let (js_name, name) = match &field.ident {
      Some(ident) => (
        field_opts.js_name().map_or_else(
          || to_case(ident.unraw().to_string(), Case::Camel),
          |(js_name, _)| js_name.to_owned(),
        ),
        syn::Member::Named(ident.clone()),
      ),
      None => (
        field_opts
          .js_name()
          .map_or_else(|| format!("field{i}"), |(js_name, _)| js_name.to_owned()),
        syn::Member::Unnamed(i.into()),
      ),
    };

    let ignored = field_opts.skip().is_some();
    let readonly = field_opts.readonly().is_some();
    let writable = field_opts.writable();
    let enumerable = field_opts.enumerable();
    let configurable = field_opts.configurable();
    let skip_typescript = field_opts.skip_typescript().is_some();
    let ts_type = field_opts.ts_type().map(|e| e.0.to_string());

    let mut ty = field.ty.clone();

    let has_lifetime = if let Type::Path(syn::TypePath {
      path: Path { segments, .. },
      ..
    }) = &mut ty
    {
      if let Some(PathSegment {
        arguments: PathArguments::AngleBracketed(AngleBracketedGenericArguments { args, .. }),
        ..
      }) = segments.last_mut()
      {
        args.iter_mut().any(|arg| {
          if let GenericArgument::Lifetime(lifetime) = arg {
            *lifetime = syn::Lifetime::new("'static", Span::call_site());
            true
          } else {
            false
          }
        })
      } else {
        false
      }
    } else {
      false
    };

    napi_fields.push(NapiStructField {
      name,
      js_name,
      symbol_for,
      well_known_symbol,
      ty,
      getter: !ignored,
      setter: !(ignored || readonly),
      writable,
      enumerable,
      configurable,
      comments: extract_doc_comments(&field.attrs),
      skip_typescript,
      ts_type,
      has_lifetime,
    })
  }
  Ok((napi_fields, is_tuple))
}
