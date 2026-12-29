use std::collections::{HashMap, HashSet};
use std::vec::Vec;
use std::{cell::RefCell, iter};

use super::{
  add_alias, format_js_property_name, ts_type_or_infer, ty_to_ts_type, with_type_refs, ToTypeDef,
  TypeDef, TypeRefs,
};
use crate::{
  typegen::JSDoc, util::to_case, FnKind, NapiImpl, NapiStruct, NapiStructField, NapiStructKind,
};

thread_local! {
  /// A `Task`'s output type text, plus the `#[napi]` type references it holds
  /// so a function returning `AsyncTask<T>` records them too.
  pub(crate) static TASK_STRUCTS: RefCell<HashMap<String, (String, TypeRefs)>> = Default::default();
  pub(crate) static CLASS_STRUCTS: RefCell<HashMap<String, ClassStructRef>> = Default::default();
}

/// A registered `#[napi]` class's JS name plus the namespace it was declared
/// in, so lookups elsewhere (cross-references to the class from other type
/// positions) can rebuild a namespace-qualified reference instead of the
/// bare `js_name`, which would be ambiguous or dangling once two classes in
/// different namespaces share a `js_name`.
#[derive(Clone)]
pub(crate) struct ClassStructRef {
  pub(crate) js_name: String,
  pub(crate) js_mod: Option<String>,
}

impl ClassStructRef {
  /// Renders the class's JS name qualified by its namespace (`{js_mod}.{js_name}`),
  /// or the bare `js_name` when it has none.
  pub(crate) fn qualified_name(&self) -> String {
    match &self.js_mod {
      Some(js_mod) => format!("{js_mod}.{}", self.js_name),
      None => self.js_name.clone(),
    }
  }
}

impl ToTypeDef for NapiStruct {
  /// Records the struct for later references and describes its fields. A child
  /// names its parent by Rust name only, because the parent may not be known yet.
  fn to_type_def(&self) -> Option<TypeDef> {
    CLASS_STRUCTS.with(|c| {
      c.borrow_mut().insert(
        self.name.to_string(),
        ClassStructRef {
          js_name: self.js_name.clone(),
          js_mod: self.js_mod.clone(),
        },
      );
    });
    add_alias(
      self.name.to_string(),
      self.js_name.to_string(),
      self.js_mod.as_deref(),
    );

    let mut js_doc = JSDoc::new(&self.comments);
    if self.is_generator {
      let generator_doc =[
"This type implements JavaScript's iterable iterator protocol.",
"On runtimes with `Iterator` helpers, its prototype also inherits those helpers.",
"",
"@see https://developer.mozilla.org/en-US/docs/Web/JavaScript/Reference/Global_Objects/Iterator#iterator_helper_methods",
"@see https://developer.mozilla.org/en-US/docs/Web/JavaScript/Reference/Iteration_protocols#the_iterator_and_iterable_protocols", ];
      js_doc.add_block(generator_doc)
    }
    if self.is_async_generator {
      let generator_doc = [
        "This type implements JavaScript's async iterable protocol.",
        "It can be used with `for await...of` loops.",
        "",
        "@see https://developer.mozilla.org/en-US/docs/Web/JavaScript/Reference/Iteration_protocols#the_async_iterator_and_async_iterable_protocols",
      ];
      js_doc.add_block(generator_doc)
    }

    Some(TypeDef {
      instance_parent: match &self.kind {
        NapiStructKind::Class(class) => class
          .extends
          .as_ref()
          .and_then(|path| path.segments.last())
          .map(|s| s.ident.to_string()),
        _ => None,
      },
      exact_methods: Vec::new(),
      readonly_members: Vec::new(),
      kind: String::from(match self.kind {
        NapiStructKind::Transparent(_) => "type",
        NapiStructKind::Class(_) => "struct",
        NapiStructKind::Object(_) => "interface",
        NapiStructKind::StructuredEnum(_) => "type",
        NapiStructKind::Array(_) => "type",
      }),
      name: self.js_name.to_owned(),
      original_name: Some(self.name.to_string()),
      def: self.gen_ts_class(),
      js_mod: self.js_mod.to_owned(),
      js_doc,
      type_refs: Default::default(),
    })
  }
}

/// `ToNapiValue` output. `is_return_ty` stays false so `Option` nullability is
/// unchanged; only the path spelling becomes a string.
fn js_string_output(ty: &syn::Type) -> String {
  let _path_form = super::PathJsFormGuard::set(super::PathJsForm::JsString);
  ty_to_ts_type(ty, false, true, false).0
}

impl ToTypeDef for NapiImpl {
  /// Describes the methods of an `impl` block, or the base type of a task or
  /// iterator. Lists the methods a descendant cannot call in `exact_methods`.
  fn to_type_def(&self) -> Option<TypeDef> {
    if let Some(output_type) = &self.task_output_type {
      TASK_STRUCTS.with(|t| {
        let ((resolved_type, is_optional), type_refs) = with_type_refs(|| {
          // `Task::JsValue` is `ToNapiValue`. Keep `is_return_ty` false so an
          // `Option` stays a field optional and the `| null` below is unchanged.
          let _path_form = super::PathJsFormGuard::set(super::PathJsForm::JsString);
          ty_to_ts_type(output_type, false, true, false)
        });
        t.borrow_mut().insert(
          self.name.to_string(),
          (
            if resolved_type == "undefined" {
              "void".to_owned()
            } else if is_optional {
              format!("{resolved_type} | null")
            } else {
              resolved_type
            },
            type_refs,
          ),
        );
      });
    }

    if let Some(output_type) = &self.iterator_yield_type {
      let next_type = if let Some(ref ty) = self.iterator_next_type {
        ty_to_ts_type(ty, false, false, false).0
      } else {
        "void".to_owned()
      };
      let return_type = if let Some(ref ty) = self.iterator_return_type {
        // `next()` and `return()` results share this slot and JavaScript reads
        // them, so `PathBuf` and `OsString` stay strings.
        let _path_form = super::PathJsFormGuard::set(super::PathJsForm::JsString);
        let ty = ty_to_ts_type(ty, false, false, false).0;
        if ty == "undefined" {
          "void".to_owned()
        } else {
          ty
        }
      } else {
        "void".to_owned()
      };
      Some(TypeDef {
        instance_parent: None,
        exact_methods: Vec::new(),
        readonly_members: Vec::new(),
        kind: "extends".to_owned(),
        name: self.js_name.to_owned(),
        original_name: None,
        def: format!(
          "Iterator<{yield_type}, {return_type}, {next_type}>",
          yield_type = js_string_output(output_type),
        ),
        js_mod: self.js_mod.to_owned(),
        js_doc: JSDoc::new::<Vec<String>, String>(Vec::default()),
        type_refs: Default::default(),
      })
    } else if let Some(output_type) = &self.async_iterator_yield_type {
      let yield_type = js_string_output(output_type);
      let next_type = if let Some(ref ty) = self.async_iterator_next_type {
        let ty_str = ty_to_ts_type(ty, false, false, false).0;
        if ty_str == "void" || ty_str == "undefined" {
          "undefined".to_owned()
        } else {
          ty_str
        }
      } else {
        "undefined".to_owned()
      };
      let return_type = if let Some(ref ty) = self.async_iterator_return_type {
        // Read by JavaScript, like the sync iterator's return slot above.
        let _path_form = super::PathJsFormGuard::set(super::PathJsForm::JsString);
        let ty = ty_to_ts_type(ty, false, false, false).0;
        if ty == "undefined" {
          "void".to_owned()
        } else {
          ty
        }
      } else {
        "void".to_owned()
      };
      // Use "impl" kind to add the [Symbol.asyncIterator]() method to the class
      // instead of "extends AsyncGenerator" which is not valid TypeScript
      Some(TypeDef {
        instance_parent: None,
        exact_methods: Vec::new(),
        readonly_members: Vec::new(),
        kind: "impl".to_owned(),
        name: self.js_name.to_owned(),
        original_name: None,
        def: format!(
          "[Symbol.asyncIterator](): AsyncGenerator<{}, {}, {}>",
          yield_type, return_type, next_type,
        ),
        js_mod: self.js_mod.to_owned(),
        js_doc: JSDoc::new::<Vec<String>, String>(Vec::default()),
        type_refs: Default::default(),
      })
    } else {
      Some(TypeDef {
        instance_parent: None,
        exact_methods: self
          .items
          .iter()
          // `symbol_for` members are not declared, so there is nothing to omit.
          .filter(|f| f.is_exact_only() && f.symbol_for.is_none())
          .map(|f| f.ts_name())
          .collect(),
        readonly_members: self.readonly_members(),
        kind: "impl".to_owned(),
        name: self.js_name.to_owned(),
        original_name: None,
        def: self
          .items
          .iter()
          .filter_map(|f| {
            if f.skip_typescript {
              None
            } else {
              Some(format!(
                "{}{}",
                JSDoc::new(&f.comments),
                f.to_type_def()
                  .map_or(String::default(), |type_def| type_def.def)
              ))
            }
          })
          .collect::<Vec<_>>()
          .join("\n"),
        js_mod: self.js_mod.to_owned(),
        js_doc: JSDoc::new::<Vec<String>, String>(Vec::default()),
        type_refs: Default::default(),
      })
    }
  }
}

impl NapiImpl {
  /// The exact-only members a descendant can still read: an exact-only setter
  /// whose getter, declared in the same `impl`, is inherited. Each one is also
  /// in `exact_methods`, and the CLI keeps it on a descendant as `readonly`.
  ///
  /// TypeScript has no write-only property, so the opposite case, an exact-only
  /// getter with an inherited setter, stays omitted altogether.
  fn readonly_members(&self) -> Vec<String> {
    let inherited_getters: HashSet<String> = self
      .items
      .iter()
      .filter(|getter| {
        getter.kind == FnKind::Getter
          && !getter.is_exact_only()
          && !getter.skip_typescript
          && getter.symbol_for.is_none()
      })
      .map(|getter| getter.ts_name())
      .collect();
    if inherited_getters.is_empty() {
      return Vec::new();
    }
    self
      .items
      .iter()
      .filter(|setter| {
        setter.kind == FnKind::Setter && setter.is_exact_only() && setter.symbol_for.is_none()
      })
      .map(|setter| setter.ts_name())
      .filter(|name| inherited_getters.contains(name))
      .collect()
  }
}

impl NapiStruct {
  /// `PathBuf` and `OsString` fields are strings whenever JavaScript can read
  /// a value Rust produced: class fields, and objects, enums, and transparent
  /// types that convert to JavaScript. Only a type that is never sent to
  /// JavaScript (`object_to_js = false`) declares `string | Buffer | URL`.
  fn path_fields_are_js_strings(&self) -> bool {
    match &self.kind {
      NapiStructKind::Object(object) => object.object_to_js,
      NapiStructKind::Array(array) => array.object_to_js,
      NapiStructKind::StructuredEnum(structured_enum) => structured_enum.object_to_js,
      NapiStructKind::Transparent(transparent) => transparent.object_to_js,
      NapiStructKind::Class(_) => true,
    }
  }

  fn path_js_form(&self) -> super::PathJsForm {
    if self.path_fields_are_js_strings() {
      super::PathJsForm::JsString
    } else {
      super::PathJsForm::PathLike
    }
  }

  /// Returns the property line, the constructor argument, and for an argument
  /// spelled `name?: T` the same argument spelled `name: T | undefined`.
  fn gen_field(&self, f: &NapiStructField) -> Option<(String, String, Option<String>)> {
    if f.skip_typescript {
      return None;
    }

    let mut field_str = String::from("");

    if !f.comments.is_empty() {
      field_str.push_str(&format!("{}", JSDoc::new(&f.comments)))
    }

    if !f.setter {
      field_str.push_str("readonly ")
    }

    let (ty, is_optional) = ts_type_or_infer(f.ts_type.as_deref(), || {
      // One declaration covers both directions of a field, so a path field
      // that JavaScript can read stays `string` (`Array<string>` for
      // `Vec<PathBuf>`). A class constructor argument shares it.
      let _path_form = super::PathJsFormGuard::set(self.path_js_form());
      ty_to_ts_type(&f.ty, false, true, false)
    });
    let js_name = format_js_property_name(&f.js_name);

    let gen_arg = |name: &str| match is_optional {
      false => (format!("{}: {}", name, ty), None),
      true => match self.use_nullable {
        false => {
          // `| undefined` would bind to the return type of a function type
          // or to the false branch of a conditional type.
          let union_ty = if ty.contains("=>") || ty.contains("extends") {
            format!("({ty})")
          } else {
            ty.clone()
          };
          (
            format!("{}?: {}", name, ty),
            Some(format!("{}: {} | undefined", name, union_ty)),
          )
        }
        true => (format!("{}: {} | null", name, ty), None),
      },
    };
    let (arg, required_arg) = gen_arg(&js_name);
    // A well-known symbol field is declared with a computed key, while its
    // constructor argument keeps the Rust-derived name.
    match &f.well_known_symbol {
      Some((name, _)) => field_str.push_str(&gen_arg(&format!("[globalThis.Symbol.{name}]")).0),
      None => field_str.push_str(&arg),
    }
    Some((field_str, arg, required_arg))
  }

  /// The declaration body: a type, a tuple, or the members of a class or object.
  fn gen_ts_class(&self) -> String {
    match &self.kind {
      NapiStructKind::Transparent(transparent) => {
        let _path_form = super::PathJsFormGuard::set(self.path_js_form());
        ty_to_ts_type(&transparent.ty, false, false, false).0
      }
      NapiStructKind::Array(array) => {
        let def = array
          .fields
          .iter()
          .filter_map(|f| self.gen_field(f).map(|(field, _, _)| field))
          .collect::<Vec<_>>()
          .join(", ");
        format!("[{def}]")
      }
      NapiStructKind::Class(class) => {
        let mut ctor_args = vec![];
        let mut lines = class
          .fields
          .iter()
          .filter(|f| !class.is_parent_field(&f.name))
          .filter(|f| f.getter)
          .filter_map(|f| {
            self.gen_field(f).and_then(|(field, arg, required_arg)| {
              ctor_args.push((arg, required_arg));
              // Keep positional constructor arguments, but do not advertise a
              // symbol-keyed field as a string-keyed property.
              f.symbol_for.is_none().then_some(field)
            })
          })
          .collect::<Vec<_>>();
        if class.ctor {
          // TS1016: a required parameter cannot follow an optional one, so an
          // optional field before the last required field drops its `?`.
          let last_required = ctor_args
            .iter()
            .rposition(|(_, required_arg)| required_arg.is_none());
          let ctor_args = ctor_args
            .into_iter()
            .enumerate()
            .map(|(i, (arg, required_arg))| match required_arg {
              Some(required_arg) if last_required.is_some_and(|last| i < last) => required_arg,
              _ => arg,
            })
            .collect::<Vec<_>>();
          lines.push(format!("constructor({})", ctor_args.join(", ")));
        }
        if class.disposable {
          lines.push("[globalThis.Symbol.dispose](): void".to_owned());
        }
        lines.join("\n")
      }
      NapiStructKind::Object(object) => object
        .fields
        .iter()
        .filter(|f| f.getter)
        .filter_map(|f| self.gen_field(f).map(|(field, _, _)| field))
        .collect::<Vec<_>>()
        .join("\n"),
      NapiStructKind::StructuredEnum(structured_enum) => structured_enum
        .variants
        .iter()
        .map(|variant| {
          let def = iter::once(format!(
            "{}: '{}'",
            structured_enum.discriminant,
            if let Some(case) = structured_enum.discriminant_case {
              to_case(variant.name.to_string(), case)
            } else {
              variant.name.to_string()
            }
          ))
          .chain(
            variant
              .fields
              .iter()
              .filter(|f| f.getter)
              .filter_map(|f| self.gen_field(f).map(|(field, _, _)| field)),
          )
          .collect::<Vec<_>>()
          .join("; ");
          format!("  | {{ {def} }}")
        })
        .collect::<Vec<_>>()
        .join("\n"),
    }
  }
}
