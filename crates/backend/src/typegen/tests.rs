use quote::ToTokens;

use super::{
  format_js_property_name,
  named_types::{add_type, forget_types},
  r#struct::TASK_STRUCTS,
  ty_to_ts_type,
  type_def::{escape_json, BUFFER_TYPE_IMPORT_MARKER_BASE, BUFFER_TYPE_IMPORT_SENTINEL},
  JSDoc, ToTypeDef, TypeDef, TypeRefs,
};

fn parse_ty(src: &str) -> syn::Type {
  syn::parse_str(src).unwrap_or_else(|err| panic!("{src} must parse: {err}"))
}

/// The TypeScript text of a Rust type.
fn render(src: &str, is_return_ty: bool) -> String {
  ty_to_ts_type(&parse_ty(src), is_return_ty, false, false).0
}

fn ident(name: &str) -> syn::Ident {
  syn::Ident::new(name, proc_macro2::Span::call_site())
}

fn type_def(item: crate::NapiItem) -> TypeDef {
  crate::Napi { item }.to_type_def().expect("type def")
}

/// Forgets the types a test registered: with `--test-threads=1` all tests share a thread.
struct ForgetTypes;

impl Drop for ForgetTypes {
  fn drop(&mut self) {
    forget_types();
    TASK_STRUCTS.take();
  }
}

#[test]
fn js_doc_removes_the_common_indentation() {
  assert_eq!(
    JSDoc::new([" first", "   second", "", " third"]).to_string(),
    "/**\n * first\n *   second\n * \n * third\n */\n"
  );
  // The least indented line has one byte of whitespace, the wide space has three.
  assert_eq!(
    JSDoc::new([" ascii", "\u{3000}wide"]).to_string(),
    "/**\n * ascii\n * wide\n */\n"
  );
}

#[test]
fn type_def_display_escapes_all_json_fields() {
  let type_def = TypeDef {
    kind: "impl".to_owned(),
    name: "Quoted\"Name\\Line".to_owned(),
    original_name: Some("Original\nName".to_owned()),
    def: "method(): \"value\"".to_owned(),
    js_mod: Some("namespace\\\"name".to_owned()),
    js_doc: JSDoc::new(["A \"quoted\" doc"]),
    type_refs: TypeRefs {
      root: vec!["ns.\"Root\"".to_owned()],
      unresolved: vec!["Later\\".to_owned()],
      ts_override_names: vec!["a.\"B\"".to_owned()],
    },
  };

  let parsed: serde_json::Value =
    serde_json::from_str(&type_def.to_string()).expect("type definition must be valid JSON");

  assert_eq!(parsed["kind"].as_str(), Some(type_def.kind.as_str()));
  assert_eq!(parsed["name"].as_str(), Some(type_def.name.as_str()));
  assert_eq!(
    parsed["original_name"].as_str(),
    type_def.original_name.as_deref()
  );
  assert_eq!(parsed["def"].as_str(), Some(type_def.def.as_str()));
  assert_eq!(parsed["js_mod"].as_str(), type_def.js_mod.as_deref());
  assert_eq!(
    parsed["js_doc"].as_str(),
    Some(type_def.js_doc.to_string().as_str())
  );
  assert_eq!(parsed["root_refs"][0].as_str(), Some("ns.\"Root\""));
  assert_eq!(parsed["unresolved_refs"][0].as_str(), Some("Later\\"));
  assert_eq!(parsed["ts_override_names"][0].as_str(), Some("a.\"B\""));
}

#[test]
fn type_def_display_preserves_imported_type_provenance() {
  let type_def = TypeDef {
    kind: "fn".to_owned(),
    name: "bufferPassThrough".to_owned(),
    def: format!(
      "function bufferPassThrough(value: {BUFFER_TYPE_IMPORT_SENTINEL}): {BUFFER_TYPE_IMPORT_SENTINEL}"
    ),
    ..Default::default()
  };

  let parsed: serde_json::Value =
    serde_json::from_str(&type_def.to_string()).expect("type definition must be valid JSON");

  assert_eq!(
    parsed["def"].as_str(),
    Some("function bufferPassThrough(value: Buffer): Buffer")
  );
  assert_eq!(
    parsed["def_with_type_import_markers"].as_str(),
    Some(
      "function bufferPassThrough(value: __NAPI_RS_TYPE_IMPORT_BUFFER__): __NAPI_RS_TYPE_IMPORT_BUFFER__"
    )
  );
  assert_eq!(
    parsed["type_imports"][0]["marker"].as_str(),
    Some(BUFFER_TYPE_IMPORT_MARKER_BASE)
  );
  assert_eq!(parsed["type_imports"][0]["name"].as_str(), Some("Buffer"));
  assert_eq!(parsed["type_imports"][0]["module"].as_str(), Some("buffer"));
}

#[test]
fn type_def_display_chooses_a_structurally_unique_import_marker() {
  let type_def = TypeDef {
    kind: "fn".to_owned(),
    name: "bufferCollision".to_owned(),
    def: format!(
      "function bufferCollision(value: {BUFFER_TYPE_IMPORT_SENTINEL}, collision: {BUFFER_TYPE_IMPORT_MARKER_BASE}): {BUFFER_TYPE_IMPORT_SENTINEL}"
    ),
    ..Default::default()
  };

  let parsed: serde_json::Value =
    serde_json::from_str(&type_def.to_string()).expect("type definition must be valid JSON");

  assert_eq!(
    parsed["def"].as_str(),
    Some(
      "function bufferCollision(value: Buffer, collision: __NAPI_RS_TYPE_IMPORT_BUFFER__): Buffer"
    )
  );
  assert_eq!(
    parsed["type_imports"][0]["marker"].as_str(),
    Some("__NAPI_RS_TYPE_IMPORT_BUFFER___1")
  );
  assert_eq!(
    parsed["def_with_type_import_markers"].as_str(),
    Some(
      "function bufferCollision(value: __NAPI_RS_TYPE_IMPORT_BUFFER___1, collision: __NAPI_RS_TYPE_IMPORT_BUFFER__): __NAPI_RS_TYPE_IMPORT_BUFFER___1"
    )
  );
}

#[test]
fn user_class_named_buffer_precedes_the_builtin_buffer_mapping() {
  let _forget = ForgetTypes;
  add_type(&ident("Buffer"), "UserBuffer", None, true);
  assert_eq!(
    ty_to_ts_type(&parse_ty("Buffer"), false, false, false),
    ("UserBuffer".to_owned(), false)
  );
}

#[test]
fn class_reference_across_namespaces_keeps_namespace_qualifier() {
  // napi-rs/napi-rs#3406: a bare `js_name` dangles outside its namespace, and is
  // ambiguous when two namespaces share it.
  let _forget = ForgetTypes;
  add_type(&ident("AlphaClient"), "Client", Some("alpha"), true);
  add_type(&ident("BetaClient"), "Client", Some("beta"), true);

  assert_eq!(render("AlphaClient", false), "alpha.Client");
  assert_eq!(render("BetaClient", false), "beta.Client");
}

#[test]
fn non_class_alias_across_namespaces_keeps_namespace_qualifier() {
  // #3406 again, for enums, consts and type aliases.
  let _forget = ForgetTypes;
  add_type(&ident("AlphaStatus"), "Status", Some("alpha"), false);
  add_type(&ident("BetaStatus"), "Status", Some("beta"), false);

  assert_eq!(render("AlphaStatus", false), "alpha.Status");
  assert_eq!(render("BetaStatus", false), "beta.Status");
}

#[test]
fn a_type_name_means_the_last_struct_or_else_the_last_type() {
  // The modules are not known in a unit test. `examples/napi/src/js_mod.rs` has types that are.
  let _forget = ForgetTypes;
  add_type(&ident("Same"), "Status", Some("a"), false);
  assert_eq!(render("Same", false), "a.Status");
  add_type(&ident("Same"), "Same", Some("b"), true);
  add_type(&ident("Same"), "SameEnum", None, false);
  assert_eq!(render("a::Same", false), "b.Same");
  add_type(&ident("Same"), "Same", None, true);
  assert_eq!(render("b::Same", false), "Same");
}

#[test]
fn a_factory_returns_the_class_of_its_namespace() {
  // The CLI replaces `Client`, the text of the reference to the root type, everywhere in the class.
  let _forget = ForgetTypes;
  let factory = || {
    let factory = crate::NapiFn {
      kind: crate::FnKind::Factory,
      fn_self: None,
      parent: Some(ident("Holder")),
      parent_js_name: Some("Client".to_owned()),
      ..test_fn("open", "fn open() -> Self", &[])
    };
    let class = type_def(crate::NapiItem::Impl(crate::NapiImpl {
      js_name: "Client".to_owned(),
      items: vec![factory],
      js_mod: Some("api".to_owned()),
      ..test_impl("Holder")
    }));
    (class.def, class.type_refs.root)
  };
  add_type(&ident("Holder"), "Client", Some("api"), true);
  assert_eq!(factory(), ("static open(): Client".to_owned(), vec![]));
  add_type(&ident("RootClient"), "Client", None, true);
  assert_eq!(
    factory(),
    (
      "static open(): api.Client".to_owned(),
      vec!["::api.Client".to_owned()]
    )
  );
}

#[test]
fn type_refs_record_the_napi_types_a_definition_names() {
  // napi-rs/napi-rs#3476: the CLI fixes up the recorded references across namespaces, and
  // leaves hand-written `ts_type` text alone.
  let _forget = ForgetTypes;
  add_type(&ident("RefsClass"), "Client", Some("outer.inner"), true);
  add_type(&ident("RefsStatus"), "Status", None, false);

  let type_def = super::collect_type_refs(|| {
    Some(TypeDef {
      def: render(
        "(Option<RefsClass>, Vec<RefsStatus>, RefsLater, Self, u32)",
        false,
      ),
      js_mod: Some("outer".to_owned()),
      ..Default::default()
    })
  })
  .expect("type def");

  assert_eq!(
    type_def.def,
    "[outer.inner.Client | undefined | null, Array<Status>, RefsLater, Self, number]"
  );
  assert_eq!(
    type_def.type_refs,
    TypeRefs {
      root: vec!["outer.inner.Client".to_owned(), "Status".to_owned()],
      unresolved: vec!["RefsLater".to_owned()],
      ..Default::default()
    }
  );
  let parsed: serde_json::Value =
    serde_json::from_str(&type_def.to_string()).expect("type definition must be valid JSON");
  assert_eq!(parsed["root_refs"][1].as_str(), Some("Status"));
  assert_eq!(parsed["unresolved_refs"][0].as_str(), Some("RefsLater"));

  // A top-level definition does not need its root references.
  let top_level = TypeDef {
    js_mod: None,
    ..type_def
  };
  let parsed: serde_json::Value =
    serde_json::from_str(&top_level.to_string()).expect("type definition must be valid JSON");
  assert!(parsed.get("root_refs").is_none());
  assert_eq!(parsed["unresolved_refs"][0].as_str(), Some("RefsLater"));
}

#[test]
fn async_task_outputs_record_the_task_output_type_refs() {
  // A function returning `AsyncTask<T>` writes the text stored when the
  // `Task` impl was processed, so it must record that text's references too.
  let _forget = ForgetTypes;
  add_type(&ident("TaskRefsOutput"), "Output", Some("q"), true);
  let ((output, _), task_refs) =
    super::with_type_refs(|| ty_to_ts_type(&parse_ty("TaskRefsOutput"), false, true, false));
  assert_eq!(output, "q.Output");
  TASK_STRUCTS
    .with_borrow_mut(|tasks| tasks.insert("TaskRefsTask".to_owned(), (output, task_refs)));

  let ((def, _), type_refs) = super::with_type_refs(|| {
    ty_to_ts_type(&parse_ty("AsyncTask<TaskRefsTask>"), false, true, false)
  });

  assert_eq!(def, "Promise<q.Output>");
  assert_eq!(type_refs.root, vec!["q.Output".to_owned()]);
}

fn test_fn(name: &str, sig: &str, ts: &[(&str, &str)]) -> crate::NapiFn {
  let sig: syn::Signature = syn::parse_str(sig).expect("signature must parse");
  let ts = |key: &str| {
    ts.iter()
      .find(|(k, _)| *k == key)
      .map(|(_, v)| (*v).to_owned())
  };
  let args = sig
    .inputs
    .iter()
    .filter_map(|arg| match arg {
      syn::FnArg::Typed(p) => Some(crate::NapiFnArg {
        kind: crate::NapiFnArgKind::PatType(Box::new(p.clone())),
        ts_arg_type: ts(&p.pat.to_token_stream().to_string()),
      }),
      syn::FnArg::Receiver(_) => None,
    })
    .collect();
  let ret = match sig.output {
    syn::ReturnType::Default => None,
    syn::ReturnType::Type(_, ty) => Some(*ty),
  };
  crate::NapiFn {
    name: ident(name),
    js_name: name.to_owned(),
    symbol_for: None,
    well_known_symbol: None,
    module_exports: false,
    attrs: vec![],
    args,
    ret,
    is_ret_result: false,
    is_async: false,
    within_async_runtime: false,
    fn_self: Some(crate::FnSelf::Ref),
    kind: crate::FnKind::Normal,
    vis: syn::Visibility::Inherited,
    parent: Some(ident("OvHolder")),
    parent_js_name: Some("Holder".to_owned()),
    strict: false,
    return_if_invalid: false,
    js_mod: Some("api".to_owned()),
    ts_generic_types: ts("ts_generic_types"),
    ts_type: None,
    ts_args_type: ts("ts_args_type"),
    ts_return_type: ts("ts_return_type"),
    skip_typescript: false,
    comments: vec![],
    parent_is_generator: false,
    parent_is_async_generator: false,
    writable: true,
    enumerable: true,
    configurable: true,
    catch_unwind: false,
    unsafe_: false,
    register_name: ident(name),
    no_export: false,
  }
}

fn test_field(name: &str, ty: &str, ts_type: Option<&str>) -> crate::NapiStructField {
  crate::NapiStructField {
    name: syn::Member::Named(ident(name)),
    js_name: name.to_owned(),
    symbol_for: None,
    well_known_symbol: None,
    ty: parse_ty(ty),
    getter: true,
    setter: true,
    writable: true,
    enumerable: true,
    configurable: true,
    comments: vec![],
    skip_typescript: false,
    ts_type: ts_type.map(str::to_owned),
    has_lifetime: false,
  }
}

fn test_impl(name: &str) -> crate::NapiImpl {
  crate::NapiImpl {
    name: ident(name),
    js_name: name.to_owned(),
    has_lifetime: false,
    items: vec![],
    task_output_type: None,
    iterator_yield_type: None,
    iterator_next_type: None,
    iterator_return_type: None,
    async_iterator_yield_type: None,
    async_iterator_next_type: None,
    async_iterator_return_type: None,
    js_mod: None,
    comments: vec![],
    register_name: ident(name),
  }
}

fn test_struct(name: &str, kind: crate::NapiStructKind) -> crate::NapiStruct {
  crate::NapiStruct {
    name: ident(name),
    js_name: name.to_owned(),
    comments: vec![],
    js_mod: None,
    use_nullable: false,
    register_name: ident(name),
    kind,
    has_lifetime: false,
    is_generator: false,
    is_async_generator: false,
    type_tag: None,
  }
}

fn test_alias(name: &str, type_params: &[&str], value: &str) -> crate::NapiType {
  crate::NapiType {
    name: ident(name),
    js_name: name.to_owned(),
    type_params: type_params.iter().map(|p| (*p).to_owned()).collect(),
    value: parse_ty(value),
    register_name: ident(name),
    skip_typescript: false,
    js_mod: None,
    comments: vec![],
  }
}

#[test]
fn ts_overrides_do_not_record_the_inferred_type_refs() {
  // napi-rs/napi-rs#3476: `#[napi(ts_arg_type = "Input")] x: Input` inside
  // `namespace api` means `api.Input`. If the Rust type's reference were recorded,
  // the CLI would rewrite it to the top-level `Input`.
  let _forget = ForgetTypes;
  add_type(&ident("OvInput"), "Input", None, false);
  add_type(&ident("OvOther"), "Other", None, false);
  let methods = type_def(crate::NapiItem::Impl(crate::NapiImpl {
    js_name: "Holder".to_owned(),
    items: vec![
      test_fn("hand", "fn hand(x: OvInput)", &[("x", "Input")]),
      test_fn(
        "handRet",
        "fn hand_ret() -> OvInput",
        &[("ts_return_type", "Input")],
      ),
      test_fn(
        "handArgs",
        "fn hand_args(x: OvInput)",
        &[("ts_args_type", "x: Input")],
      ),
      test_fn(
        "handGeneric",
        "fn hand_generic(x: u32)",
        &[("ts_generic_types", "T extends Generic")],
      ),
      // The neighbouring method's own reference is still recorded.
      test_fn("generated", "fn generated(y: OvOther)", &[]),
    ],
    js_mod: Some("api".to_owned()),
    ..test_impl("OvHolder")
  }));
  assert_eq!(
    methods.def,
    " hand(x: Input): void\n handRet(): Input\n handArgs(x: Input): void\n handGeneric<T extends Generic>(x: number): void\n generated(y: Other): void"
  );
  assert_eq!(
    methods.type_refs,
    TypeRefs {
      root: vec!["Other".to_owned()],
      ts_override_names: ["Input", "x", "T", "extends", "Generic"]
        .map(str::to_owned)
        .to_vec(),
      ..Default::default()
    }
  );
  let parsed: serde_json::Value =
    serde_json::from_str(&methods.to_string()).expect("type definition must be valid JSON");
  assert_eq!(parsed["root_refs"][0].as_str(), Some("Other"));
  assert_eq!(parsed["ts_override_names"][0].as_str(), Some("Input"));

  // A field's `ts_type` too, while the field keeps its optional flag.
  let object = crate::NapiStructKind::Object(crate::NapiObject {
    fields: vec![
      test_field("hand", "Option<OvInput>", Some("Input")),
      test_field("generated", "OvOther", None),
    ],
    object_from_js: true,
    object_to_js: true,
    is_tuple: false,
  });
  let fields = type_def(crate::NapiItem::Struct(crate::NapiStruct {
    js_name: "HoldsInput".to_owned(),
    js_mod: Some("api".to_owned()),
    ..test_struct("OvHoldsInput", object)
  }));
  assert_eq!(fields.def, "hand?: Input\ngenerated: Other");
  assert_eq!(fields.type_refs.root, vec!["Other".to_owned()]);
  assert_eq!(fields.type_refs.ts_override_names, vec!["Input".to_owned()]);
}

#[test]
fn type_params_are_not_recorded_as_type_refs() {
  // napi-rs/napi-rs#3476: `type ItemList<Item> = Vec<Item>` names its own
  // parameter, not a `#[napi]` type `Item` declared before or after it.
  let _forget = ForgetTypes;
  add_type(&ident("TpSeen"), "TpSeen", None, false);
  add_type(&ident("TpOther"), "Other", None, false);
  // Registered under other JS names, so a substitution would show.
  add_type(&ident("TpRenamed"), "JsRenamed", Some("models"), false);
  add_type(&ident("TpClass"), "TpClass", None, true);
  add_type(&ident("TpMoved"), "Moved", Some("models"), true);
  let alias_def = |name: &str, type_params: &[&str], value: &str| {
    type_def(crate::NapiItem::Type(crate::NapiType {
      js_mod: Some("ns".to_owned()),
      ..test_alias(name, type_params, value)
    }))
  };

  let value = "(Vec<TpSeen>, TpClass, TpLater, TpOther)";
  let list = alias_def("TpList", &["TpSeen", "TpClass", "TpLater"], value);
  assert_eq!(list.def, "[Array<TpSeen>, TpClass, TpLater, Other]");
  assert_eq!(
    list.type_refs,
    TypeRefs {
      root: vec!["Other".to_owned()],
      ..Default::default()
    }
  );

  // A parameter named like a `#[napi]` type with another JS name or
  // namespace stays bare, not `models.JsRenamed` / `models.Moved`.
  let shadowing = alias_def(
    "TpShadow",
    &["TpRenamed", "TpMoved"],
    "(Vec<TpRenamed>, Option<TpMoved>)",
  );
  assert_eq!(
    shadowing.def,
    "[Array<TpRenamed>, TpMoved | undefined | null]"
  );
  assert_eq!(shadowing.type_refs, TypeRefs::default());

  // Without the parameters in scope, the same names are references.
  assert_eq!(
    alias_def("TpList", &[], value).type_refs,
    TypeRefs {
      root: ["TpSeen", "TpClass", "Other"].map(str::to_owned).to_vec(),
      unresolved: vec!["TpLater".to_owned()],
      ..Default::default()
    }
  );
}

#[test]
fn ts_override_names_are_the_dotted_names_of_the_text() {
  let ((), type_refs) = super::with_type_refs(|| {
    super::record_ts_override("x: a.b.Input<T> | 'lit-1' | Map<string, $Y_2>, ...rest: 9e3[]");
    super::record_ts_override("y: models . Config, z: [A, ...B]");
  });
  assert_eq!(
    type_refs.ts_override_names,
    [
      "x",
      "a.b.Input",
      "T",
      "lit",
      "Map",
      "string",
      "$Y_2",
      "rest",
      "y",
      "models.Config",
      "z",
      "A",
      "B"
    ]
    .map(str::to_owned)
    .to_vec()
  );
}

#[test]
fn test_escape_json_escaped_quotes() {
  // The case reported in issue #2502.
  let input = r#"\\"g+sx\\""#;
  let json_string = format!(r#"{{"comment": "{}"}}"#, escape_json(input));
  let parsed: serde_json::Value =
    serde_json::from_str(&json_string).expect("Should parse as valid JSON");
  assert_eq!(parsed["comment"].as_str(), Some(input));
}

#[test]
fn test_escape_json_basic_escapes() {
  assert_eq!(escape_json(r#"test"quote"#), r#"test\"quote"#);
  assert_eq!(escape_json("test\nline"), r#"test\nline"#);
  assert_eq!(escape_json("test\tTab"), r#"test\tTab"#);
  assert_eq!(escape_json("test\\backslash"), "test\\\\backslash");
}

#[test]
fn test_escape_json_multiple_escapes() {
  assert_eq!(
    escape_json(r#"test\\"multiple\\""#),
    r#"test\\\\\"multiple\\\\\""#
  );
  assert_eq!(escape_json(r#"\\\\"#), r#"\\\\\\\\"#);
}

#[test]
fn test_escape_json_trailing_backslash() {
  assert_eq!(escape_json(r#"test\"#), r#"test\\"#);
}

#[test]
fn threadsafe_function_empty_args_omits_dangling_comma() {
  assert_eq!(
    render("ThreadsafeFunction<(), ()>", false),
    "((err: Error | null) => void)"
  );
}

#[test]
fn path_like_input_is_union_and_return_stays_string() {
  for rust_ty in ["PathBuf", "OsString"] {
    assert_eq!(
      render(rust_ty, false),
      format!("string | {BUFFER_TYPE_IMPORT_SENTINEL} | URL")
    );
    assert_eq!(render(rust_ty, true), "string");
  }

  assert_eq!(render("Option<PathBuf>", true), "string | null");
  assert_eq!(
    render("Option<PathBuf>", false),
    format!("string | {BUFFER_TYPE_IMPORT_SENTINEL} | URL | undefined | null")
  );

  assert_eq!(
    render("Promise<Option<String>>", true),
    "Promise<string | undefined | null>"
  );

  assert_eq!(render("Result<Vec<PathBuf>, ()>", true), "Array<string>");

  assert_eq!(
    render("Vec<PathBuf>", false),
    format!("Array<string | {BUFFER_TYPE_IMPORT_SENTINEL} | URL>")
  );

  assert_eq!(
    render("Promise<Option<PathBuf>>", true),
    "Promise<string | undefined | null>"
  );
}

#[test]
fn map_path_keys_are_strings() {
  let path_like = format!("string | {BUFFER_TYPE_IMPORT_SENTINEL} | URL");
  assert_eq!(
    render("HashMap<PathBuf, u32>", false),
    "Record<string, number>"
  );
  assert_eq!(
    render("BTreeMap<OsString, u32>", false),
    "Record<string, number>"
  );
  assert_eq!(
    render("IndexMap<PathBuf, PathBuf>", false),
    format!("Record<string, {path_like}>")
  );
  assert_eq!(
    render("HashMap<PathBuf, PathBuf>", true),
    "Record<string, string>"
  );

  // An input-only object field is `PathLike`; its map key stays a string.
  let _path_form = super::PathJsFormGuard::set(super::PathJsForm::PathLike);
  assert_eq!(
    render("HashMap<PathBuf, PathBuf>", false),
    format!("Record<string, {path_like}>")
  );
}

#[test]
fn function_path_buf_follows_callback_conversion_direction() {
  let path_like = format!("string | {BUFFER_TYPE_IMPORT_SENTINEL} | URL");
  assert_eq!(
    render("Function<'_, PathBuf, ()>", false),
    "(arg: string) => void"
  );

  assert_eq!(
    render("Function<'_, (), PathBuf>", false),
    format!("() => {path_like}")
  );

  assert_eq!(
    render("Function<'_, i32, i32>", false),
    "(arg: number) => number"
  );

  assert_eq!(
    render("Function<'_, Vec<PathBuf>, ()>", false),
    "(arg: Array<string>) => void"
  );

  assert_eq!(
    render("Function<'_, (), Vec<PathBuf>>", false),
    format!("() => Array<{path_like}>")
  );
}

#[test]
fn output_function_path_buf_stays_string() {
  let path_like = format!("string | {BUFFER_TYPE_IMPORT_SENTINEL} | URL");
  // Returned to JavaScript: both slots stay `string`.
  for ty in [
    "Function<'_, PathBuf, PathBuf>",
    "FunctionRef<PathBuf, PathBuf>",
  ] {
    assert_eq!(render(ty, true), "(arg: string) => string", "{ty}");
  }
  assert_eq!(
    render("Result<Function<'_, PathBuf, PathBuf>>", true),
    "((arg: string) => string)"
  );
  assert_eq!(
    render("Either<u32, Function<'_, PathBuf, PathBuf>>", true),
    "number | ((arg: string) => string)"
  );

  // Inside a value sent to JavaScript (a class field, a callback argument).
  {
    let _path_form = super::PathJsFormGuard::set(super::PathJsForm::JsString);
    assert_eq!(
      render("FunctionRef<PathBuf, PathBuf>", false),
      "(arg: string) => string"
    );
  }
  assert_eq!(
    render("Function<'_, Function<'_, PathBuf, PathBuf>, ()>", false),
    "(arg: (arg: string) => string) => void"
  );

  // An input keeps the conversion direction of each slot.
  assert_eq!(
    render("Function<'_, PathBuf, PathBuf>", false),
    format!("(arg: string) => {path_like}")
  );
  assert_eq!(
    render("Function<'_, (), Function<'_, PathBuf, PathBuf>>", false),
    format!("() => (arg: string) => {path_like}")
  );
}

#[test]
fn return_tuple_path_buf_is_string() {
  assert_eq!(render("(PathBuf, u32)", true), "[string, number]");

  assert_eq!(render("Vec<PathBuf>", true), "Array<string>");

  // A generic wrapper already selects the path form. The tuple must not
  // replace it, and a callback return stays `PathLike`.
  assert_eq!(
    render("Result<(PathBuf, u32), ()>", true),
    "[string, number]"
  );

  let path_like = format!("string | {BUFFER_TYPE_IMPORT_SENTINEL} | URL");
  assert_eq!(
    render("Function<'_, (), (PathBuf, u32)>", false),
    format!("() => [{path_like}, number]")
  );
}

#[test]
fn trait_callback_return_tuple_is_path_like() {
  let path_like = format!("string | {BUFFER_TYPE_IMPORT_SENTINEL} | URL");
  let arg: syn::FnArg = syn::parse_str("callback: u32").expect("argument must parse");
  let syn::FnArg::Typed(pat_type) = arg else {
    panic!("callback argument must be typed");
  };
  let pat = pat_type.pat;
  let mut callback = test_fn("take", "fn take()", &[]);
  callback.parent = None;
  callback.fn_self = None;
  callback.parent_js_name = None;
  callback.js_mod = None;
  callback.args = vec![crate::NapiFnArg {
    kind: crate::NapiFnArgKind::Callback(Box::new(crate::CallbackArg {
      pat,
      args: vec![parse_ty("PathBuf")],
      ret: Some(parse_ty("(PathBuf, u32)")),
    })),
    ts_arg_type: None,
  }];
  assert_eq!(
    type_def(crate::NapiItem::Fn(callback)).def,
    format!("function take(callback: (arg0: string) => [{path_like}, number]): void")
  );

  let mut native = test_fn("give", "fn give() -> (PathBuf, u32)", &[]);
  native.parent = None;
  native.fn_self = None;
  native.parent_js_name = None;
  native.js_mod = None;
  assert_eq!(
    type_def(crate::NapiItem::Fn(native)).def,
    "function give(): [string, number]"
  );
}

#[test]
fn task_and_iterator_outputs_are_js_strings() {
  let _forget = ForgetTypes;
  let path_like = format!("string | {BUFFER_TYPE_IMPORT_SENTINEL} | URL");

  let task_output = |task: &str, output: &str| {
    type_def(crate::NapiItem::Impl(crate::NapiImpl {
      task_output_type: Some(parse_ty(output)),
      ..test_impl(task)
    }));
    let promise = render(&format!("AsyncTask<{task}>"), true);
    promise["Promise<".len()..promise.len() - 1].to_owned()
  };
  assert_eq!(task_output("PathTask", "Option<PathBuf>"), "string | null");
  assert_eq!(
    task_output("PathTupleTask", "(PathBuf, u32)"),
    "[string, number]"
  );

  let generator = type_def(crate::NapiItem::Impl(crate::NapiImpl {
    iterator_yield_type: Some(parse_ty("Option<Vec<PathBuf>>")),
    iterator_next_type: Some(parse_ty("PathBuf")),
    iterator_return_type: Some(parse_ty("Vec<PathBuf>")),
    ..test_impl("PathGenerator")
  }));
  assert_eq!(
    generator.def,
    format!("Iterator<Array<string>, Array<string>, {path_like}>")
  );

  let async_generator = type_def(crate::NapiItem::Impl(crate::NapiImpl {
    async_iterator_yield_type: Some(parse_ty("(PathBuf, u32)")),
    async_iterator_next_type: Some(parse_ty("Vec<PathBuf>")),
    // The return slot is also what `next()` and `return()` resolve to.
    async_iterator_return_type: Some(parse_ty("PathBuf")),
    ..test_impl("PathAsyncGenerator")
  }));
  assert_eq!(
    async_generator.def,
    format!(
      "[Symbol.asyncIterator](): AsyncGenerator<[string, number], string, Array<{path_like}>>"
    )
  );
}

#[test]
fn const_and_type_alias_paths_are_strings() {
  // JavaScript reads an exported constant, and an alias can name a return.
  let constant = type_def(crate::NapiItem::Const(crate::NapiConst {
    name: ident("PATH_CONST"),
    js_name: "PATH_CONST".to_owned(),
    type_name: parse_ty("PathBuf"),
    value: syn::parse_str("PathBuf::new()").expect("value must parse"),
    js_mod: None,
    comments: vec![],
    skip_typescript: false,
    register_name: ident("PATH_CONST"),
  }));
  assert_eq!(constant.def, "export const PATH_CONST: string");

  let alias = type_def(crate::NapiItem::Type(test_alias(
    "PathAlias",
    &[],
    "Vec<OsString>",
  )));
  assert_eq!(alias.def, "Array<string>");
}

fn path_struct_def(kind: crate::NapiStructKind) -> String {
  let _forget = ForgetTypes;
  type_def(crate::NapiItem::Struct(test_struct("PathFields", kind))).def
}

fn path_fields() -> Vec<crate::NapiStructField> {
  let mut maybe = test_field("maybe", "Option<PathBuf>", None);
  maybe.setter = false;
  vec![
    test_field("path", "PathBuf", None),
    test_field("os", "OsString", None),
    test_field("paths", "Vec<PathBuf>", None),
    maybe,
  ]
}

#[test]
fn object_path_fields_follow_conversion_direction() {
  let path_like = format!("string | {BUFFER_TYPE_IMPORT_SENTINEL} | URL");
  let object = |from_js: bool, to_js: bool| {
    path_struct_def(crate::NapiStructKind::Object(crate::NapiObject {
      fields: path_fields(),
      object_from_js: from_js,
      object_to_js: to_js,
      is_tuple: false,
    }))
  };

  // JavaScript reads the fields whenever the object is sent to it, so a
  // two-way object declares `string` like an output-only one.
  let strings = "path: string\nos: string\npaths: Array<string>\nreadonly maybe?: string";
  assert_eq!(object(false, true), strings);
  assert_eq!(object(true, true), strings);
  assert_eq!(
    object(true, false),
    format!(
      "path: {path_like}\nos: {path_like}\npaths: Array<{path_like}>\nreadonly maybe?: {path_like}"
    )
  );
}

#[test]
fn class_enum_and_transparent_path_fields_are_strings() {
  let path_like = format!("string | {BUFFER_TYPE_IMPORT_SENTINEL} | URL");
  let class = |ctor: bool| {
    path_struct_def(crate::NapiStructKind::Class(crate::NapiClass {
      fields: path_fields(),
      ctor,
      implement_iterator: false,
      implement_async_iterator: false,
      is_tuple: false,
      use_custom_finalize: false,
      disposable: false,
      copy: false,
    }))
  };
  let fields = "path: string\nos: string\npaths: Array<string>\nreadonly maybe?: string";
  assert_eq!(class(false), fields);
  assert_eq!(
    class(true),
    format!(
      "{fields}\nconstructor(path: string, os: string, paths: Array<string>, maybe?: string)"
    )
  );

  let structured_enum = |from_js: bool, to_js: bool| {
    path_struct_def(crate::NapiStructKind::StructuredEnum(
      crate::NapiStructuredEnum {
        variants: vec![crate::NapiStructuredEnumVariant {
          name: ident("File"),
          fields: vec![test_field("path", "PathBuf", None)],
          is_tuple: false,
        }],
        object_from_js: from_js,
        object_to_js: to_js,
        discriminant: "kind".to_owned(),
        discriminant_case: None,
      },
    ))
  };
  assert_eq!(
    structured_enum(true, true),
    "  | { kind: 'File'; path: string }"
  );
  assert_eq!(
    structured_enum(true, false),
    format!("  | {{ kind: 'File'; path: {path_like} }}")
  );

  let transparent = |from_js: bool, to_js: bool| {
    path_struct_def(crate::NapiStructKind::Transparent(crate::NapiTransparent {
      ty: parse_ty("PathBuf"),
      object_from_js: from_js,
      object_to_js: to_js,
    }))
  };
  assert_eq!(transparent(true, true), "string");
  assert_eq!(transparent(false, true), "string");
  assert_eq!(transparent(true, false), path_like);
}

#[test]
fn threadsafe_function_in_either_is_parenthesized() {
  assert_eq!(
    render("Either<String, ThreadsafeFunction<i32, i32>>", false),
    "string | ((err: Error | null, arg: number) => number)"
  );
}

#[test]
fn test_format_js_property_name_valid_identifiers() {
  // Simple ASCII identifiers should not be quoted
  assert_eq!(format_js_property_name("foo"), "foo");
  assert_eq!(format_js_property_name("myProperty"), "myProperty");
  assert_eq!(format_js_property_name("_private"), "_private");
  assert_eq!(format_js_property_name("__proto__"), "__proto__");
  assert_eq!(format_js_property_name("camelCase"), "camelCase");
  assert_eq!(format_js_property_name("PascalCase"), "PascalCase");
  assert_eq!(format_js_property_name("with123numbers"), "with123numbers");
}

#[test]
fn test_format_js_property_name_unicode_identifiers() {
  // Unicode letters should be allowed (not quoted)
  assert_eq!(format_js_property_name("café"), "café");
  assert_eq!(format_js_property_name("日本語"), "日本語");
  assert_eq!(format_js_property_name("Ελληνικά"), "Ελληνικά");
  assert_eq!(format_js_property_name("мир"), "мир");
  assert_eq!(format_js_property_name("世界"), "世界");
}

#[test]
fn test_format_js_property_name_starts_with_digit() {
  // Identifiers starting with digits should be quoted
  assert_eq!(format_js_property_name("0invalid"), "'0invalid'");
  assert_eq!(format_js_property_name("123"), "'123'");
  assert_eq!(format_js_property_name("9Lives"), "'9Lives'");
}

#[test]
fn test_format_js_property_name_special_chars() {
  // Properties with special characters should be quoted
  assert_eq!(format_js_property_name("kebab-case"), "'kebab-case'");
  assert_eq!(format_js_property_name("with space"), "'with space'");
  assert_eq!(format_js_property_name("dot.notation"), "'dot.notation'");
  assert_eq!(format_js_property_name("array[0]"), "'array[0]'");
  assert_eq!(format_js_property_name("@decorator"), "'@decorator'");
  assert_eq!(format_js_property_name("#private"), "'#private'");
  assert_eq!(format_js_property_name("percent%"), "'percent%'");
  assert_eq!(format_js_property_name("caret^"), "'caret^'");
  assert_eq!(format_js_property_name("ampersand&"), "'ampersand&'");
  assert_eq!(format_js_property_name("star*"), "'star*'");
  assert_eq!(format_js_property_name("paren("), "'paren('");
  assert_eq!(format_js_property_name("paren)"), "'paren)'");
  assert_eq!(format_js_property_name("plus+"), "'plus+'");
  assert_eq!(format_js_property_name("equals="), "'equals='");
  assert_eq!(format_js_property_name("brace{"), "'brace{'");
  assert_eq!(format_js_property_name("brace}"), "'brace}'");
  assert_eq!(format_js_property_name("pipe|"), "'pipe|'");
  assert_eq!(format_js_property_name("backslash\\"), "'backslash\\'");
  assert_eq!(format_js_property_name("semicolon;"), "'semicolon;'");
  assert_eq!(format_js_property_name("quote'"), "'quote''");
  assert_eq!(format_js_property_name("doublequote\""), "'doublequote\"'");
  assert_eq!(format_js_property_name("less<"), "'less<'");
  assert_eq!(format_js_property_name("greater>"), "'greater>'");
  assert_eq!(format_js_property_name("comma,"), "'comma,'");
  assert_eq!(format_js_property_name("question?"), "'question?'");
  assert_eq!(format_js_property_name("slash/"), "'slash/'");
  assert_eq!(format_js_property_name("tilde~"), "'tilde~'");
  assert_eq!(format_js_property_name("backtick`"), "'backtick`'");
  assert_eq!(format_js_property_name("exclamation!"), "'exclamation!'");
  assert_eq!(format_js_property_name("café-bar"), "'café-bar'");
}

#[test]
fn test_format_js_property_name_dollar_sign() {
  // Dollar sign should be quoted for backward compatibility
  assert_eq!(format_js_property_name("$var"), "'$var'");
  assert_eq!(format_js_property_name("jQuery$"), "'jQuery$'");
  assert_eq!(format_js_property_name("$"), "'$'");
}

#[test]
fn test_format_js_property_name_colon_namespace() {
  // Colons (common in XML/namespaced properties) should be quoted
  assert_eq!(format_js_property_name("xml:lang"), "'xml:lang'");
  assert_eq!(format_js_property_name("xlink:href"), "'xlink:href'");
}
