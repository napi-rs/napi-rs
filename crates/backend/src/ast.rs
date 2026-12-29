use convert_case::Case;
use proc_macro2::{Ident, Literal, Span};
use syn::{Attribute, Expr, Type};

#[derive(Debug, Clone)]
pub struct NapiFn {
  pub name: Ident,
  pub js_name: String,
  pub symbol_for: Option<(String, Span)>,
  /// The `Symbol` member name, e.g. `iterator` for `Symbol.iterator`.
  pub well_known_symbol: Option<(String, Span)>,
  pub module_exports: bool,
  pub attrs: Vec<Attribute>,
  pub args: Vec<NapiFnArg>,
  pub ret: Option<syn::Type>,
  pub is_ret_result: bool,
  pub is_async: bool,
  pub within_async_runtime: bool,
  pub fn_self: Option<FnSelf>,
  pub kind: FnKind,
  pub vis: syn::Visibility,
  pub parent: Option<Ident>,
  pub parent_js_name: Option<String>,
  pub strict: bool,
  pub return_if_invalid: bool,
  pub js_mod: Option<String>,
  pub ts_generic_types: Option<String>,
  pub ts_type: Option<String>,
  pub ts_args_type: Option<String>,
  pub ts_return_type: Option<String>,
  pub skip_typescript: bool,
  pub comments: Vec<String>,
  pub parent_is_generator: bool,
  pub parent_is_async_generator: bool,
  pub writable: bool,
  pub enumerable: bool,
  pub configurable: bool,
  pub catch_unwind: bool,
  pub unsafe_: bool,
  pub register_name: Ident,
  pub no_export: bool,
}

#[derive(Debug, Clone)]
pub struct CallbackArg {
  pub pat: Box<syn::Pat>,
  pub args: Vec<syn::Type>,
  pub ret: Option<syn::Type>,
}

impl NapiFn {
  /// Whether a descendant may be this method's receiver.
  ///
  /// The class's own `Reference` owns bookkeeping for the concrete allocation and cannot
  /// be reconstructed for an embedded parent, and a typed `This<T>` converts
  /// `this` with the exact-class `FromNapiValue`/`FromNapiRef` check. Methods
  /// taking either remain exact-only. An untyped `This` is a plain object.
  ///
  /// The macro cannot tell whether `T` is a class, so this is conservative:
  /// `This<Object>` or `This<JsObject>` would accept a descendant but are
  /// also kept exact-only. Narrowing it is a possible later refinement.
  pub fn has_inherited_receiver(&self) -> bool {
    matches!(self.fn_self, Some(FnSelf::Ref | FnSelf::MutRef)) && !self.has_exact_arg()
  }

  /// Whether this instance member rejects a descendant as `this`. A getter or
  /// setter is an instance member even without a Rust receiver.
  pub fn is_exact_only(&self) -> bool {
    match self.fn_self {
      Some(_) => !self.has_inherited_receiver(),
      None => matches!(self.kind, FnKind::Getter | FnKind::Setter) && self.has_exact_arg(),
    }
  }

  /// Whether an argument is the receiver's own `Reference` or a typed `This<T>`.
  ///
  /// A `Reference<T>` to any other class is an ordinary argument converted
  /// from JavaScript, so it says nothing about the receiver.
  fn has_exact_arg(&self) -> bool {
    self.args.iter().any(|arg| match &arg.kind {
      NapiFnArgKind::PatType(arg) => match arg.ty.as_ref() {
        syn::Type::Path(ty) => ty.path.segments.last().is_some_and(|s| {
          (s.ident == "Reference" && self.is_self_reference(&s.arguments))
            || (s.ident == "This"
              && matches!(&s.arguments, syn::PathArguments::AngleBracketed(args)
                if args.args.iter().any(|a| matches!(a, syn::GenericArgument::Type(_)))))
        }),
        _ => false,
      },
      _ => false,
    })
  }

  /// Whether the `<T>` of a `Reference<T>` argument is this class, so codegen
  /// injects `this` for it instead of converting a JS argument.
  ///
  /// This is the check `codegen/fn.rs` makes: the first path segment of `T`
  /// is the class's Rust name. A literal `Reference<Self>` is not covered,
  /// because it does not compile as a `#[napi]` argument (E0411).
  fn is_self_reference(&self, arguments: &syn::PathArguments) -> bool {
    let syn::PathArguments::AngleBracketed(arguments) = arguments else {
      return false;
    };
    let Some(syn::GenericArgument::Type(syn::Type::Path(ty))) = arguments.args.first() else {
      return false;
    };
    ty.path
      .segments
      .first()
      .is_some_and(|s| self.parent.as_ref() == Some(&s.ident))
  }
}

#[derive(Debug, Clone)]
pub struct NapiFnArg {
  pub kind: NapiFnArgKind,
  pub ts_arg_type: Option<String>,
}

impl NapiFnArg {
  /// if type was overridden with `#[napi(ts_arg_type = "...")]` use that instead
  pub fn use_overridden_type_or(&self, default: impl FnOnce() -> String) -> String {
    self.ts_arg_type.as_ref().cloned().unwrap_or_else(default)
  }
}

#[derive(Debug, Clone)]
pub enum NapiFnArgKind {
  PatType(Box<syn::PatType>),
  Callback(Box<CallbackArg>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FnKind {
  Normal,
  Constructor,
  Factory,
  Getter,
  Setter,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FnSelf {
  Value,
  Ref,
  MutRef,
}

#[derive(Debug, Clone)]
pub struct NapiStruct {
  pub name: Ident,
  pub js_name: String,
  pub comments: Vec<String>,
  pub js_mod: Option<String>,
  pub use_nullable: bool,
  pub register_name: Ident,
  pub kind: NapiStructKind,
  pub has_lifetime: bool,
  pub is_generator: bool,
  pub is_async_generator: bool,
  /// Optional crate-unique salt from `#[napi(type_tag = "...")]`. When set on a
  /// class it REPLACES the default `crate@version` identity component of the
  /// content-derived class type tag (module_path + ClassName still apply), so a
  /// class's tag cannot collide with an unrelated addon that happens to share
  /// the same crate name@version + module path + class name. `None` keeps the
  /// default `crate@version::module_path::ClassName` derivation. Runtime-only;
  /// never emitted into TypeScript.
  pub type_tag: Option<String>,
}

#[derive(Debug, Clone)]
pub enum NapiStructKind {
  Transparent(NapiTransparent),
  Class(NapiClass),
  Object(NapiObject),
  StructuredEnum(NapiStructuredEnum),
  Array(NapiArray),
}

#[derive(Debug, Clone)]
pub struct NapiTransparent {
  pub ty: Type,
  pub object_from_js: bool,
  pub object_to_js: bool,
}

/// A `#[napi]` struct exposed as a JavaScript class.
#[derive(Debug, Clone)]
pub struct NapiClass {
  pub fields: Vec<NapiStructField>,
  pub ctor: bool,
  pub implement_iterator: bool,
  pub implement_async_iterator: bool,
  pub is_tuple: bool,
  pub use_custom_finalize: bool,
  pub disposable: bool,
  pub copy: bool,
  /// Path of the parent class given by `#[napi(extends = Parent)]`.
  pub extends: Option<syn::Path>,
  /// The first field and its type, set only with `extends`. Codegen asserts
  /// that it is exactly the parent, at offset zero.
  pub parent_field: Option<(syn::Member, syn::Type)>,
}

impl NapiClass {
  /// Whether `member` is the embedded `#[napi(extends)]` parent field, which
  /// never gets a JavaScript accessor.
  pub fn is_parent_field(&self, member: &syn::Member) -> bool {
    self
      .parent_field
      .as_ref()
      .is_some_and(|(field, _)| field == member)
  }
}

#[derive(Debug, Clone)]
pub struct NapiObject {
  pub fields: Vec<NapiStructField>,
  pub object_from_js: bool,
  pub object_to_js: bool,
  pub is_tuple: bool,
}

#[derive(Debug, Clone)]
pub struct NapiArray {
  pub fields: Vec<NapiStructField>,
  pub object_from_js: bool,
  pub object_to_js: bool,
}

#[derive(Debug, Clone)]
pub struct NapiStructuredEnum {
  pub variants: Vec<NapiStructuredEnumVariant>,
  pub object_from_js: bool,
  pub object_to_js: bool,
  pub discriminant: String,
  pub discriminant_case: Option<Case<'static>>,
}

#[derive(Debug, Clone)]
pub struct NapiStructuredEnumVariant {
  pub name: Ident,
  pub fields: Vec<NapiStructField>,
  pub is_tuple: bool,
}

#[derive(Debug, Clone)]
pub struct NapiStructField {
  pub name: syn::Member,
  pub js_name: String,
  pub symbol_for: Option<(String, Span)>,
  /// The `Symbol` member name, e.g. `iterator` for `Symbol.iterator`.
  pub well_known_symbol: Option<(String, Span)>,
  pub ty: syn::Type,
  pub getter: bool,
  pub setter: bool,
  pub writable: bool,
  pub enumerable: bool,
  pub configurable: bool,
  pub comments: Vec<String>,
  pub skip_typescript: bool,
  pub ts_type: Option<String>,
  pub has_lifetime: bool,
}

#[derive(Debug, Clone)]
pub struct NapiImpl {
  pub name: Ident,
  pub js_name: String,
  pub has_lifetime: bool,
  pub items: Vec<NapiFn>,
  pub task_output_type: Option<Type>,
  pub iterator_yield_type: Option<Type>,
  pub iterator_next_type: Option<Type>,
  pub iterator_return_type: Option<Type>,
  pub async_iterator_yield_type: Option<Type>,
  pub async_iterator_next_type: Option<Type>,
  pub async_iterator_return_type: Option<Type>,
  pub js_mod: Option<String>,
  pub comments: Vec<String>,
  pub register_name: Ident,
}

#[derive(Debug, Clone)]
pub struct NapiEnum {
  pub name: Ident,
  pub js_name: String,
  pub variants: Vec<NapiEnumVariant>,
  pub js_mod: Option<String>,
  pub comments: Vec<String>,
  pub skip_typescript: bool,
  pub register_name: Ident,
  pub is_string_enum: bool,
  pub object_from_js: bool,
  pub object_to_js: bool,
}

#[derive(Debug, Clone)]
pub enum NapiEnumValue {
  String(String),
  Number(i32),
}

impl From<&NapiEnumValue> for Literal {
  fn from(val: &NapiEnumValue) -> Self {
    match val {
      NapiEnumValue::String(string) => Literal::string(string),
      NapiEnumValue::Number(number) => Literal::i32_unsuffixed(number.to_owned()),
    }
  }
}

#[derive(Debug, Clone)]
pub struct NapiEnumVariant {
  pub name: Ident,
  pub val: NapiEnumValue,
  pub comments: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct NapiConst {
  pub name: Ident,
  pub js_name: String,
  pub type_name: Type,
  pub value: Expr,
  pub js_mod: Option<String>,
  pub comments: Vec<String>,
  pub skip_typescript: bool,
  pub register_name: Ident,
}

#[derive(Debug, Clone)]
pub struct NapiMod {
  pub name: Ident,
  pub js_name: String,
}

#[derive(Debug, Clone)]
pub struct NapiType {
  pub name: Ident,
  pub js_name: String,
  /// The alias's type parameter names (`T` of `type List<T> = Vec<T>`).
  pub type_params: Vec<String>,
  pub value: Type,
  pub register_name: Ident,
  pub skip_typescript: bool,
  pub js_mod: Option<String>,
  pub comments: Vec<String>,
}
