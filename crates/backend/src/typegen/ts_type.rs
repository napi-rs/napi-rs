use syn::{PathSegment, Type, TypePath, TypeSlice};

use super::{
  known_types::{
    fill_ty, is_generic_function_type, is_ts_function_type_notation, is_ts_union_type,
    FUNCTION_ARG_TY, KNOWN_TYPES, KNOWN_TYPES_IGNORE_ARG, TSFN_RUST_TY,
  },
  named_types::{find_type, NamedType},
  path_form::{
    is_os_string_or_path_buf, path_renders_as_js_string, PathJsForm, PathJsFormGuard, PATH_JS_FORM,
  },
  r#fn, r#struct,
  type_refs::{is_type_param, record_path_ref, record_unresolved_ref, replay_type_refs},
};

/// Handles conversion of Option<T> to TypeScript
fn handle_option_type(
  args: &[(String, bool)],
  is_struct_field: bool,
  is_return_ty: bool,
) -> Option<(String, bool)> {
  args.first().map(|(arg, _)| {
    if is_struct_field {
      return (arg.to_string(), true);
    };
    let is_arg_callback = arg.contains("=>");
    let arg = if is_arg_callback {
      format!("({arg})")
    } else {
      arg.clone()
    };
    (
      if is_return_ty {
        format!("{arg} | null")
      } else {
        format!("{arg} | undefined | null")
      },
      true,
    )
  })
}

/// Handles conversion of AsyncTask<T> to Promise<T>
fn handle_async_task_type(args: &[(String, bool)]) -> Option<(String, bool)> {
  let (task, _) = args.first()?;
  let output = task_output(task).unwrap_or_else(|| "unknown".to_owned());
  Some((format!("Promise<{output}>"), false))
}

/// The output type of `name`, if that is a `Task`.
fn task_output(name: &str) -> Option<String> {
  r#struct::TASK_STRUCTS.with_borrow(|tasks| {
    let (output, type_refs) = tasks.get(name)?;
    replay_type_refs(type_refs);
    Some(output.clone())
  })
}

/// Handles conversion of Reference<T> and WeakReference<T>
fn handle_reference_type(args: &[(String, bool)], rust_ty: String) -> Option<(String, bool)> {
  let ty = match args.first() {
    // Reference<T> => T
    Some((ty, _)) => task_output(ty).unwrap_or_else(|| ty.clone()),
    // Not NAPI-RS `Reference`
    None => rust_ty,
  };
  Some((ty, false))
}

/// Handles conversion of AsyncBlock<T> to Promise<T>
fn handle_async_block_type(args: &[(String, bool)], rust_ty: String) -> Option<(String, bool)> {
  if let Some(arg) = args.first() {
    Some((format!("Promise<{}>", arg.0), false))
  } else {
    // Not NAPI-RS `AsyncBlock`
    Some((rust_ty, false))
  }
}

/// Handles conversion of ThreadsafeFunction to TypeScript function type
fn handle_threadsafe_function_type(args: &[(String, bool)]) -> Option<(String, bool)> {
  let handled_tsfn = match args.get(4) {
    Some((arg, _)) => arg == "true",
    _ => true,
  };

  let fn_args = args
    .get(2)
    .or_else(|| args.first())
    .map(|(arg, _)| {
      // If the argument is just a type without parameter names (e.g., "string"),
      // we need to add a parameter name for function signatures
      if arg.contains(':') || arg.is_empty() {
        // Already has parameter names or is empty
        arg.clone()
      } else {
        // Single type without parameter name, add one
        format!("arg: {arg}")
      }
    })
    .unwrap();

  let return_ty = args
    .get(1)
    .map(|(ty, _)| ty.clone())
    .unwrap_or("any".to_owned());

  if handled_tsfn {
    let args = if fn_args.is_empty() {
      "(err: Error | null)".to_owned()
    } else {
      format!("(err: Error | null, {fn_args})")
    };
    Some((format!("({args} => {return_ty})"), false))
  } else if fn_args.is_empty() {
    Some((format!("(() => {return_ty})"), false))
  } else {
    Some((format!("(({fn_args}) => {return_ty})"), false))
  }
}

/// Handles known types from the KNOWN_TYPES map
fn handle_known_type(
  rust_ty: &str,
  known_ty: &str,
  args: Vec<(String, bool)>,
  is_return_ty: bool,
) -> Option<(String, bool)> {
  if rust_ty == "()" && is_return_ty {
    return Some(("void".to_owned(), false));
  }

  // `OsString` and `PathBuf` accept `string | Buffer | URL`, but
  // `ToNapiValue` still returns a JavaScript string. Nested containers keep
  // their own `is_return_ty` (so `Option` still chooses `| null` or
  // `| undefined | null`) and only this flag says the path itself is output.
  if path_renders_as_js_string(is_return_ty) && (rust_ty == "OsString" || rust_ty == "PathBuf") {
    return Some(("string".to_owned(), false));
  }

  if !known_ty.contains("{}") {
    return Some((known_ty.to_owned(), false));
  }

  let args = args.into_iter().map(|(arg, _)| arg);

  if rust_ty.starts_with("Either") {
    let union_args = args.fold(vec![], |mut acc, cur| {
      if !acc.contains(&cur) {
        acc.push(cur);
      }
      acc
    });
    // EitherN has the same ts types, like Either<f64, u32> -> number
    if union_args.len() == 1 {
      Some((union_args[0].to_owned(), false))
    } else {
      Some((fill_ty(known_ty, union_args), false))
    }
  } else {
    let mut filtered_args = if let Some(arg_indices) = KNOWN_TYPES_IGNORE_ARG.get(rust_ty) {
      args
        .enumerate()
        .filter(|(i, _)| !arg_indices.contains(i))
        .map(|(_, arg)| arg)
        .collect::<Vec<_>>()
    } else {
      args.collect::<Vec<_>>()
    };
    if rust_ty.starts_with("Function") && filtered_args.is_empty() {
      filtered_args = vec!["arg?: unknown".to_owned(), "unknown".to_owned()];
    }

    Some((fill_ty(known_ty, filtered_args), false))
  }
}

/// Handles generic type conversion and aliasing
fn handle_generic_type(
  rust_ty: &str,
  type_alias: Option<(String, bool)>,
  args: &[(String, bool)],
) -> Option<(String, bool)> {
  match &type_alias {
    // A type parameter names no `#[napi]` type, even when one shares its name.
    _ if is_type_param(rust_ty) => {}
    Some((alias, is_exact)) => {
      let path = alias.split_once('<').map_or(alias.as_str(), |(t, _)| t);
      record_path_ref(path, *is_exact);
    }
    // `Self` is rewritten by the caller; anything else is a type not seen yet.
    None if rust_ty != "Self" => record_unresolved_ref(rust_ty),
    None => {}
  }

  // Generic type handling
  if !args.is_empty() {
    let arg_str = args
      .iter()
      .map(|(arg, _)| arg.clone())
      .collect::<Vec<String>>()
      .join(", ");
    let mut ty = rust_ty;
    if let Some((alias, _)) = type_alias {
      // If alias contains '<', take the base type as &str, then convert to String for formatting
      ty = alias.split_once('<').map_or(alias.as_str(), |(t, _)| t);
      return Some((format!("{}<{}>", ty, arg_str), false));
    }
    Some((format!("{}<{}>", ty, arg_str), false))
  } else {
    let ty = type_alias.map_or_else(|| rust_ty.to_owned(), |(alias, _)| alias);
    Some((ty, false))
  }
}

/// Processes generic arguments for a type path
fn process_generic_arguments(
  arguments: &syn::PathArguments,
  rust_ty: &str,
  parent_is_return: bool,
) -> Vec<(String, bool)> {
  let is_ts_union_type = is_ts_union_type(rust_ty);
  let mut is_function_with_lifetime = false;
  // Only `FnArgs<T>` unpacks an inner tuple `T` into variadic positional
  // params. `Function`, `FunctionRef`, and `ThreadsafeFunction` keep their
  // `Args` generic as a single value (which may itself be `FnArgs<...>`).
  let is_fn_args = rust_ty == FUNCTION_ARG_TY;
  let is_fn_like = is_generic_function_type(rust_ty);
  let is_map = matches!(rust_ty, "HashMap" | "BTreeMap" | "IndexMap");

  if let syn::PathArguments::AngleBracketed(arguments) = arguments {
    arguments
      .args
      .iter()
      .enumerate()
      .filter_map(|(index, arg)| match arg {
        syn::GenericArgument::Type(generic_ty) => {
          // Which slot of a callback this argument occupies. It decides
          // `()` → `void` versus an empty parameter list, and `arg: T` wrapping.
          let mut is_return_type = false;
          if index == 1 && is_fn_like {
            is_return_type = true;
          }
          // `Function<'a, Args, Return>`: the lifetime is argument 0.
          if is_function_with_lifetime {
            is_return_type = index != 1;
          }
          // Only `OsString` and `PathBuf` change shape between an argument and
          // a return. Other generics, including `Option` nested in `Promise`,
          // keep the argument form, so that existing declarations do not change.
          if !is_fn_like && parent_is_return && is_os_string_or_path_buf(generic_ty) {
            is_return_type = true;
          }
          let current_path_form = PATH_JS_FORM.with(|form_slot| form_slot.get());
          // A function JavaScript receives from Rust (a return, or inside a
          // value sent to JavaScript) keeps `string` in both slots, so that
          // code typed against it still compiles.
          let is_output_fn = is_fn_like && path_renders_as_js_string(parent_is_return);
          // A map key is a property name (`K: From<String>`), and `Record`
          // only takes `string | number | symbol` keys.
          let path_form = if (is_map && index == 0) || is_output_fn {
            PathJsForm::JsString
          } else if is_fn_like {
            // A callback parameter is sent to JavaScript (`ToNapiValue` → string).
            // A callback return is read back (`FromNapiValue` → `string | Buffer | URL`).
            // That direction is the opposite of `is_return_type`, which only names the slot.
            // The same direction applies inside `Vec`, `Result`, and other containers.
            if is_return_type {
              PathJsForm::PathLike
            } else {
              PathJsForm::JsString
            }
          } else if parent_is_return && current_path_form != PathJsForm::PathLike {
            PathJsForm::JsString
          } else {
            current_path_form
          };
          let renders_as_js_string =
            if is_fn_like && !is_output_fn && is_os_string_or_path_buf(generic_ty) {
              !is_return_type
            } else {
              is_return_type
            };
          let _path_form = PathJsFormGuard::set(path_form);
          Some(ty_to_ts_type(
            generic_ty,
            renders_as_js_string,
            false,
            is_fn_args,
          ))
          .map(|(mut ty, is_optional)| {
            if is_fn_like && !is_fn_args {
              ty = wrap_fn_like_arg(ty, generic_ty, is_return_type);
            }
            if is_ts_union_type && is_ts_function_type_notation(generic_ty) {
              ty = format!("({ty})");
            }
            (ty, is_optional)
          })
        }
        // const Generic for `ThreadsafeFunction` generic
        syn::GenericArgument::Const(syn::Expr::Lit(syn::ExprLit {
          lit: syn::Lit::Bool(bo),
          ..
        })) => Some((bo.value.to_string(), false)),
        syn::GenericArgument::Lifetime(_) => {
          if index == 0 && is_fn_like {
            is_function_with_lifetime = true;
          }
          None
        }
        _ => None,
      })
      .collect::<Vec<_>>()
  } else {
    vec![]
  }
}

/// Normalizes a generic argument of `Function`, `FunctionRef`, or
/// `ThreadsafeFunction` so it slots into a TypeScript function signature.
///
/// - empty tuple `()` → `""` for params, `"void"` for the return slot
/// - non-empty tuple → wrap as `arg: [T1, T2, ...]` (a single tuple-typed arg)
/// - `FnArgs<T>` → leave as-is (already produces `arg: T` or a variadic spread)
/// - any other type → wrap as `arg: T`
fn wrap_fn_like_arg(ty: String, generic_ty: &Type, is_return_type: bool) -> String {
  if let Type::Tuple(tuple) = generic_ty {
    if tuple.elems.is_empty() {
      return if is_return_type {
        "void".to_owned()
      } else {
        String::new()
      };
    }
    if !is_return_type {
      return format!("arg: {ty}");
    }
    return ty;
  }
  if is_return_type || ty.is_empty() || is_fn_args_path(generic_ty) {
    return ty;
  }
  format!("arg: {ty}")
}

/// True iff `ty` is a path whose final segment is `FnArgs`.
fn is_fn_args_path(ty: &Type) -> bool {
  if let Type::Path(syn::TypePath {
    qself: None, path, ..
  }) = ty
  {
    if let Some(seg) = path.segments.last() {
      return seg.ident == FUNCTION_ARG_TY;
    }
  }
  false
}

/// Handles Type::Path conversion to TypeScript
fn handle_type_path(
  path: &syn::Path,
  is_return_ty: bool,
  is_struct_field: bool,
  convert_tuple_to_variadic: bool,
) -> (String, bool) {
  let mut is_passthrough_type = false;

  let ts_ty = if let Some(syn::PathSegment { ident, arguments }) = path.segments.last() {
    let rust_ty = ident.to_string();
    let args = process_generic_arguments(arguments, &rust_ty, is_return_ty);
    let named_type = find_type(path);

    // A type parameter in scope (`type List<Item> = Vec<Item>`) is written as
    // itself, never as a `#[napi]` type of the same Rust name.
    if path.segments.len() == 1 && arguments.is_none() && is_type_param(&rust_ty) {
      Some((rust_ty.clone(), false))
    } else if rust_ty == "Result" && is_return_ty {
      Some(args.first().unwrap().to_owned())
    } else if rust_ty == "Option" {
      handle_option_type(&args, is_struct_field, is_return_ty)
    } else if rust_ty == "AsyncTask" {
      handle_async_task_type(&args)
    } else if rust_ty == "Reference" || rust_ty == "WeakReference" {
      handle_reference_type(&args, rust_ty)
    } else if rust_ty == "AsyncBlock" {
      handle_async_block_type(&args, rust_ty)
    } else if rust_ty == "FnArgs" {
      is_passthrough_type = true;
      Some(args.first().unwrap().to_owned())
    } else if let Some((
      NamedType {
        path,
        is_struct: true,
      },
      is_exact,
    )) = named_type
    {
      if !is_type_param(&rust_ty) {
        record_path_ref(&path, is_exact);
      }
      Some((path, false))
    } else if let Some(&(known_ty, _, _)) = KNOWN_TYPES.get(rust_ty.as_str()) {
      handle_known_type(&rust_ty, known_ty, args, is_return_ty)
    } else if rust_ty == TSFN_RUST_TY {
      handle_threadsafe_function_type(&args)
    } else {
      let type_alias = named_type.map(|(named_type, is_exact)| (named_type.path, is_exact));
      handle_generic_type(&rust_ty, type_alias, &args)
    }
  } else {
    None
  };

  let (ty, is_optional) = ts_ty.unwrap_or_else(|| ("any".to_owned(), false));
  (
    if convert_tuple_to_variadic && !is_return_ty && !is_passthrough_type {
      format!("arg: {ty}")
    } else {
      ty
    },
    is_optional,
  )
}

// return (type, is_optional)
pub fn ty_to_ts_type(
  ty: &Type,
  is_return_ty: bool,
  is_struct_field: bool,
  convert_tuple_to_variadic: bool,
) -> (String, bool) {
  match ty {
    Type::Reference(r) => ty_to_ts_type(&r.elem, is_return_ty, is_struct_field, false),
    Type::Tuple(tuple) => {
      if tuple.elems.is_empty() {
        if convert_tuple_to_variadic {
          if is_return_ty {
            ("void".to_owned(), false)
          } else {
            ("".to_owned(), false)
          }
        } else {
          ("undefined".to_owned(), false)
        }
      } else if convert_tuple_to_variadic {
        let variadic = &tuple
          .elems
          .iter()
          .enumerate()
          .map(|(i, arg)| {
            let (ts_type, is_optional) = ty_to_ts_type(arg, false, false, false);
            r#fn::FnArg {
              arg: format!("arg{i}"),
              ts_type,
              is_optional,
            }
          })
          .collect::<r#fn::FnArgList>();
        (format!("{variadic}"), false)
      } else {
        // A top-level return is `ToNapiValue`, so its elements are strings when
        // nothing has chosen a path form yet. `JsString` (a generic-wrapped
        // return) and `PathLike` (a callback return) stay as they are. Elements
        // keep `is_return_ty: false`, so `Option` nullability is unchanged.
        let _path_form = (is_return_ty
          && PATH_JS_FORM.with(|form_slot| form_slot.get()) == PathJsForm::Inherit)
          .then(|| PathJsFormGuard::set(PathJsForm::JsString));
        (
          format!(
            "[{}]",
            tuple
              .elems
              .iter()
              .map(|elem| ty_to_ts_type(elem, false, false, false).0)
              .collect::<Vec<_>>()
              .join(", ")
          ),
          false,
        )
      }
    }
    Type::Path(syn::TypePath {
      qself: None, path, ..
    }) => handle_type_path(
      path,
      is_return_ty,
      is_struct_field,
      convert_tuple_to_variadic,
    ),
    Type::Group(g) => ty_to_ts_type(&g.elem, is_return_ty, is_struct_field, false),
    Type::Array(a) => {
      let (element_type, is_optional) =
        ty_to_ts_type(&a.elem, is_return_ty, is_struct_field, false);
      (format!("{element_type}[]"), is_optional)
    }
    Type::Paren(p) => {
      let (element_type, is_optional) =
        ty_to_ts_type(&p.elem, is_return_ty, is_struct_field, false);
      (element_type, is_optional)
    }
    Type::Slice(TypeSlice { elem, .. }) => {
      if let Type::Path(TypePath { path, .. }) = &**elem {
        if let Some(PathSegment { ident, .. }) = path.segments.last() {
          if let Some(js_type) = crate::TYPEDARRAY_SLICE_TYPES.get(&ident.to_string().as_str()) {
            return (js_type.to_string(), false);
          }
        }
      }
      ("any[]".to_owned(), false)
    }
    _ => ("any".to_owned(), false),
  }
}
