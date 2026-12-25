use std::fmt::{Display, Formatter};

use convert_case::Case;
use quote::ToTokens;
use syn::{Member, Pat, PathArguments, PathSegment};

use super::{
  named_types::is_root_type, record_ts_override, ts_type_or_infer, ty_to_ts_type,
  type_refs::record_path_ref, ToTypeDef, TypeDef,
};
use crate::{
  typegen::JSDoc,
  util::{is_env_type, to_case},
  CallbackArg, FnKind, NapiFn, NapiFnArgKind,
};

pub(crate) struct FnArg {
  pub(crate) arg: String,
  pub(crate) ts_type: String,
  pub(crate) is_optional: bool,
}

pub(crate) struct FnArgList {
  this: Option<FnArg>,
  args: Vec<FnArg>,
  last_required: Option<usize>,
  is_setter: bool,
}

impl FnArgList {
  fn with_setter_context(mut self, is_setter: bool) -> Self {
    self.is_setter = is_setter;
    self
  }
}

impl Display for FnArgList {
  fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
    if let Some(this) = &self.this {
      write!(f, "this: {}", this.ts_type)?;
    }
    for (i, arg) in self.args.iter().enumerate() {
      if i != 0 || self.this.is_some() {
        write!(f, ", ")?;
      }
      // For setters, never mark parameter as optional (TS1051: A 'set' accessor cannot have an optional parameter)
      let is_optional = !self.is_setter
        && arg.is_optional
        && self
          .last_required
          .is_none_or(|last_required| i > last_required);
      if is_optional {
        write!(f, "{}?: {}", arg.arg, arg.ts_type)?;
      } else {
        write!(f, "{}: {}", arg.arg, arg.ts_type)?;
      }
    }
    Ok(())
  }
}

impl FromIterator<FnArg> for FnArgList {
  fn from_iter<T: IntoIterator<Item = FnArg>>(iter: T) -> Self {
    let mut args = Vec::new();
    let mut this = None;
    for arg in iter.into_iter() {
      if arg.arg != "this" {
        args.push(arg);
      } else {
        this = Some(arg);
      }
    }
    let last_required = args
      .iter()
      .enumerate()
      .rfind(|(_, arg)| !arg.is_optional)
      .map(|(i, _)| i);
    FnArgList {
      this,
      args,
      last_required,
      is_setter: false,
    }
  }
}

impl ToTypeDef for NapiFn {
  fn to_type_def(&self) -> Option<TypeDef> {
    if self.skip_typescript || self.module_exports || self.no_export {
      return None;
    }

    let prefix = self.gen_ts_func_prefix();
    // A well-known symbol member is declared with a computed key.
    let name = match &self.well_known_symbol {
      Some((name, _)) => format!("[globalThis.Symbol.{name}]"),
      None => self.js_name.clone(),
    };
    for ts_type in [
      &self.ts_type,
      &self.ts_generic_types,
      &self.ts_args_type,
      &self.ts_return_type,
    ]
    .into_iter()
    .flatten()
    {
      record_ts_override(ts_type);
    }
    let def = match self.ts_type.as_ref() {
      Some(ts_type) => format!("{prefix} {name}{ts_type}"),
      None => format!(
        r#"{prefix} {name}{generic}({args}){ret}"#,
        generic = self
          .ts_generic_types
          .as_ref()
          .map(|g| format!("<{g}>"))
          .unwrap_or_default(),
        args = self
          .ts_args_type
          .clone()
          .unwrap_or_else(|| self.gen_ts_func_args()),
        ret = self
          .ts_return_type
          .clone()
          .map(|t| format!(": {t}"))
          .unwrap_or_else(|| self.gen_ts_func_ret()),
      ),
    };

    Some(TypeDef {
      kind: "fn".to_owned(),
      name: self.js_name.clone(),
      original_name: None,
      def,
      js_mod: self.js_mod.to_owned(),
      js_doc: JSDoc::new(&self.comments),
      type_refs: Default::default(),
    })
  }
}

fn gen_callback_type(callback: &CallbackArg) -> String {
  let args = callback
    .args
    .iter()
    .enumerate()
    .map(|(i, arg)| {
      // A trait-callback parameter is sent to JavaScript (`ToNapiValue`), so a
      // `PathBuf` is a string. The guard ends with this argument; the return
      // below stays `PathLike`.
      let _path_form = super::PathJsFormGuard::set(super::PathJsForm::JsString);
      let (ts_type, is_optional) = ty_to_ts_type(arg, false, false, false);
      FnArg {
        arg: format!("arg{i}"),
        ts_type,
        is_optional,
      }
    })
    .collect::<FnArgList>();
  // A trait callback return is `FromNapiValue`. `is_return_ty` still selects
  // `void` and `| null`, but the path form must stay `PathLike` so a returned
  // tuple accepts a buffer. A native function return leaves the form as
  // `Inherit`, which the tuple branch turns into a string.
  let ret = match &callback.ret {
    Some(ty) => {
      let _path_form = super::PathJsFormGuard::set(super::PathJsForm::PathLike);
      ty_to_ts_type(ty, true, false, false).0
    }
    None => "void".to_owned(),
  };
  format!("({args}) => {ret}")
}

fn gen_ts_func_arg(pat: &Pat) -> String {
  match pat {
    Pat::Struct(s) => format!(
      "{{ {} }}",
      s.fields
        .iter()
        .map(|field| {
          let member_str = match &field.member {
            Member::Named(ident) => ident.to_string(),
            Member::Unnamed(index) => format!("field{}", index.index),
          };
          let nested_str = gen_ts_func_arg(&field.pat);
          if member_str == nested_str {
            to_case(member_str, Case::Camel)
          } else {
            format!("{}: {}", to_case(member_str, Case::Camel), nested_str)
          }
        })
        .collect::<Vec<_>>()
        .join(", ")
        .as_str()
    ),
    Pat::TupleStruct(ts) => format!(
      "{{ {} }}",
      ts.elems
        .iter()
        .enumerate()
        .map(|(index, elem)| {
          let member_str = format!("field{index}");
          let nested_str = gen_ts_func_arg(elem);
          format!("{member_str}: {nested_str}")
        })
        .collect::<Vec<_>>()
        .join(", "),
    ),
    Pat::Tuple(t) => format!(
      "[{}]",
      t.elems
        .iter()
        .map(gen_ts_func_arg)
        .collect::<Vec<_>>()
        .join(", ")
    ),
    Pat::Wild(_) => "_".to_string(),
    _ => to_case(pat.to_token_stream().to_string(), Case::Camel),
  }
}

/// `A` in `Reference<A>` or `This<A>`.
fn first_generic_type(segment: &PathSegment) -> Option<&syn::Type> {
  let PathArguments::AngleBracketed(arguments) = &segment.arguments else {
    return None;
  };
  match arguments.args.first()? {
    syn::GenericArgument::Type(ty) => Some(ty),
    _ => None,
  }
}

impl NapiFn {
  fn gen_ts_func_args(&self) -> String {
    self
      .args
      .iter()
      .filter_map(|arg| {
        let ts_arg_type = arg.ts_arg_type.as_deref();
        match &arg.kind {
          NapiFnArgKind::PatType(pat_type) => self.gen_ts_pat_arg(pat_type, ts_arg_type),
          NapiFnArgKind::Callback(cb) => {
            let (ts_type, _) = ts_type_or_infer(ts_arg_type, || (gen_callback_type(cb), false));
            Some(FnArg {
              arg: to_case(cb.pat.to_token_stream().to_string(), Case::Camel),
              ts_type,
              is_optional: false,
            })
          }
        }
      })
      .collect::<FnArgList>()
      .with_setter_context(matches!(self.kind, FnKind::Setter))
      .to_string()
  }

  /// `None` for a parameter that napi-rs fills in itself.
  fn gen_ts_pat_arg(&self, pat_type: &syn::PatType, ts_arg_type: Option<&str>) -> Option<FnArg> {
    let referenced_type = match &*pat_type.ty {
      syn::Type::Reference(reference) => &*reference.elem,
      ty => ty,
    };
    if is_env_type(referenced_type) {
      return None;
    }
    if let syn::Type::Path(path) = &*pat_type.ty {
      if let Some(segment) = path.path.segments.last() {
        if self.is_parent_reference(segment) {
          return None;
        }
        if segment.ident == "This" || segment.ident == "this" {
          return self.gen_ts_this_arg(segment, ts_arg_type);
        }
      }
    }

    let mut pat = pat_type.pat.clone();
    // remove mutability from PatIdent
    if let Pat::Ident(i) = pat.as_mut() {
      i.mutability = None;
    }
    let (ts_type, is_optional) = ts_type_or_infer(ts_arg_type, || {
      ty_to_ts_type(&pat_type.ty, false, false, false)
    });
    Some(FnArg {
      arg: gen_ts_func_arg(&pat),
      ts_type,
      is_optional,
    })
  }

  /// Whether `segment` is `Reference<A>` or `WeakReference<A>` in an `impl A` block.
  fn is_parent_reference(&self, segment: &PathSegment) -> bool {
    if segment.ident != "Reference" && segment.ident != "WeakReference" {
      return false;
    }
    let (Some(parent), Some(syn::Type::Path(ty))) = (&self.parent, first_generic_type(segment))
    else {
      return false;
    };
    ty.path
      .segments
      .first()
      .is_some_and(|segment| *parent == segment.ident)
  }

  fn gen_ts_this_arg(&self, segment: &PathSegment, ts_arg_type: Option<&str>) -> Option<FnArg> {
    if self.kind != FnKind::Normal {
      return None;
    }
    let (ts_type, _) = if let PathArguments::AngleBracketed(_) = segment.arguments {
      let ty = first_generic_type(segment)?;
      ts_type_or_infer(ts_arg_type, || ty_to_ts_type(ty, false, false, false))
    } else {
      ts_type_or_infer(ts_arg_type, || ("this".to_owned(), false))
    };
    Some(FnArg {
      arg: "this".to_owned(),
      ts_type,
      is_optional: false,
    })
  }

  fn gen_ts_func_prefix(&self) -> &'static str {
    if self.parent.is_some() {
      match self.kind {
        crate::FnKind::Normal => match self.fn_self {
          Some(_) => "",
          None => "static",
        },
        crate::FnKind::Factory => "static",
        crate::FnKind::Constructor => "",
        crate::FnKind::Getter => "get",
        crate::FnKind::Setter => "set",
      }
    } else {
      "function"
    }
  }

  fn parent_ts_name(&self) -> Option<String> {
    let parent = self.parent.as_ref()?;
    let name = self
      .parent_js_name
      .clone()
      .unwrap_or_else(|| to_case(parent.to_string(), Case::Pascal));
    match &self.js_mod {
      // When the class refers to the root type too, the CLI replaces the name everywhere in it.
      Some(js_mod) if is_root_type(&name) => {
        let path = format!("{js_mod}.{name}");
        record_path_ref(&path, true);
        Some(path)
      }
      _ => Some(name),
    }
  }

  fn gen_ts_func_ret(&self) -> String {
    match self.kind {
      FnKind::Constructor | FnKind::Setter => "".to_owned(),
      FnKind::Factory => self
        .parent_ts_name()
        .map(|parent| {
          if self.is_async {
            format!(": Promise<{parent}>")
          } else {
            format!(": {parent}")
          }
        })
        .unwrap_or_else(|| "".to_owned()),
      _ => {
        let ret = if let Some(ret) = &self.ret {
          let (ts_type, _) = ty_to_ts_type(ret, true, false, false);
          if ts_type == "undefined" {
            "void".to_owned()
          } else if ts_type == "Self" {
            // TypeScript has no `this` type in a static method.
            self
              .parent_ts_name()
              .filter(|_| self.fn_self.is_none())
              .unwrap_or_else(|| "this".to_owned())
          } else {
            ts_type
          }
        } else {
          "void".to_owned()
        };
        if self.is_async {
          format!(": Promise<{ret}>")
        } else {
          format!(": {ret}")
        }
      }
    }
  }
}
