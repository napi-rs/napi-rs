use quote::ToTokens;

use super::{
  add_alias, format_js_property_name,
  ts_type::handle_generic_type,
  ty_to_ts_type,
  type_def::{escape_json, BUFFER_TYPE_IMPORT_MARKER_BASE, BUFFER_TYPE_IMPORT_SENTINEL},
  type_refs::ALIAS,
  JSDoc, ToTypeDef, TypeDef, TypeRefs,
};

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
  crate::typegen::r#struct::CLASS_STRUCTS.with(|classes| {
    classes.borrow_mut().insert(
      "Buffer".to_owned(),
      crate::typegen::r#struct::ClassStructRef {
        js_name: "UserBuffer".to_owned(),
        js_mod: None,
      },
    );
  });
  let ty = syn::parse_str("Buffer").expect("Buffer must parse as a Rust type");
  assert_eq!(
    ty_to_ts_type(&ty, false, false, false),
    ("UserBuffer".to_owned(), false)
  );
  crate::typegen::r#struct::CLASS_STRUCTS.with(|classes| {
    classes.borrow_mut().clear();
  });
}

#[test]
fn class_reference_across_namespaces_keeps_namespace_qualifier() {
  // Regression test for napi-rs/napi-rs#3406 (symptom 2): a function
  // referencing a namespaced class resolved to the bare `js_name`,
  // dropping the namespace. Two classes sharing a `js_name` in different
  // namespaces ("alpha"/"beta") must each resolve to their own
  // `<namespace>.<js_name>`, not a dangling unqualified name.
  crate::typegen::r#struct::CLASS_STRUCTS.with(|classes| {
    let mut classes = classes.borrow_mut();
    classes.insert(
      "AlphaClient".to_owned(),
      crate::typegen::r#struct::ClassStructRef {
        js_name: "Client".to_owned(),
        js_mod: Some("alpha".to_owned()),
      },
    );
    classes.insert(
      "BetaClient".to_owned(),
      crate::typegen::r#struct::ClassStructRef {
        js_name: "Client".to_owned(),
        js_mod: Some("beta".to_owned()),
      },
    );
  });

  let alpha_ty: syn::Type = syn::parse_str("AlphaClient").expect("AlphaClient must parse");
  let beta_ty: syn::Type = syn::parse_str("BetaClient").expect("BetaClient must parse");

  assert_eq!(
    ty_to_ts_type(&alpha_ty, false, false, false),
    ("alpha.Client".to_owned(), false)
  );
  assert_eq!(
    ty_to_ts_type(&beta_ty, false, false, false),
    ("beta.Client".to_owned(), false)
  );

  crate::typegen::r#struct::CLASS_STRUCTS.with(|classes| classes.borrow_mut().clear());
}

#[test]
fn non_class_alias_across_namespaces_keeps_namespace_qualifier() {
  // Same underlying bug as #3406, but for the ALIAS-map path that enums,
  // consts, and type aliases resolve through (CLASS_STRUCTS only covers
  // classes/structs).
  add_alias("AlphaStatus".to_owned(), "Status".to_owned(), Some("alpha"));
  add_alias("BetaStatus".to_owned(), "Status".to_owned(), Some("beta"));

  assert_eq!(
    handle_generic_type("AlphaStatus", &[]),
    Some(("alpha.Status".to_owned(), false))
  );
  assert_eq!(
    handle_generic_type("BetaStatus", &[]),
    Some(("beta.Status".to_owned(), false))
  );
}

#[test]
fn type_refs_record_the_napi_types_a_definition_names() {
  // napi-rs/napi-rs#3476: the CLI needs to know which references napi-derive
  // wrote (and which it could not resolve yet) to fix them up across
  // namespaces, without touching hand-written `ts_type` text.
  crate::typegen::r#struct::CLASS_STRUCTS.with(|classes| {
    classes.borrow_mut().insert(
      "RefsClass".to_owned(),
      crate::typegen::r#struct::ClassStructRef {
        js_name: "Client".to_owned(),
        js_mod: Some("outer.inner".to_owned()),
      },
    );
  });
  add_alias("RefsStatus".to_owned(), "Status".to_owned(), None);
  let ty: syn::Type = syn::parse_str("(Option<RefsClass>, Vec<RefsStatus>, RefsLater, Self, u32)")
    .expect("tuple must parse");

  let type_def = super::collect_type_refs(|| {
    Some(TypeDef {
      def: ty_to_ts_type(&ty, false, false, false).0,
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

  crate::typegen::r#struct::CLASS_STRUCTS.with(|classes| classes.borrow_mut().remove("RefsClass"));
}

#[test]
fn async_task_outputs_record_the_task_output_type_refs() {
  // A function returning `AsyncTask<T>` writes the text stored when the
  // `Task` impl was processed, so it must record that text's references too.
  let ((output, _), task_refs) = super::with_type_refs(|| {
    crate::typegen::r#struct::CLASS_STRUCTS.with(|classes| {
      classes.borrow_mut().insert(
        "TaskRefsOutput".to_owned(),
        crate::typegen::r#struct::ClassStructRef {
          js_name: "Output".to_owned(),
          js_mod: Some("q".to_owned()),
        },
      );
    });
    let ty: syn::Type = syn::parse_str("TaskRefsOutput").expect("type must parse");
    ty_to_ts_type(&ty, false, true, false)
  });
  assert_eq!(output, "q.Output");
  crate::typegen::r#struct::TASK_STRUCTS.with(|tasks| {
    tasks
      .borrow_mut()
      .insert("TaskRefsTask".to_owned(), (output, task_refs));
  });

  let ty: syn::Type = syn::parse_str("AsyncTask<TaskRefsTask>").expect("type must parse");
  let ((def, _), type_refs) = super::with_type_refs(|| ty_to_ts_type(&ty, false, true, false));

  assert_eq!(def, "Promise<q.Output>");
  assert_eq!(type_refs.root, vec!["q.Output".to_owned()]);

  crate::typegen::r#struct::TASK_STRUCTS.with(|tasks| tasks.borrow_mut().remove("TaskRefsTask"));
  crate::typegen::r#struct::CLASS_STRUCTS
    .with(|classes| classes.borrow_mut().remove("TaskRefsOutput"));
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
    name: syn::Ident::new(name, proc_macro2::Span::call_site()),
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
    parent: Some(syn::Ident::new("OvHolder", proc_macro2::Span::call_site())),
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
    register_name: syn::Ident::new(name, proc_macro2::Span::call_site()),
    no_export: false,
  }
}

fn test_field(name: &str, ty: &str, ts_type: Option<&str>) -> crate::NapiStructField {
  crate::NapiStructField {
    name: syn::Member::Named(syn::Ident::new(name, proc_macro2::Span::call_site())),
    js_name: name.to_owned(),
    symbol_for: None,
    well_known_symbol: None,
    ty: syn::parse_str(ty).expect("type must parse"),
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

#[test]
fn ts_overrides_do_not_record_the_inferred_type_refs() {
  // napi-rs/napi-rs#3476 review: `#[napi(ts_arg_type = "Input")] x: Input`
  // inside `namespace api` means `api.Input`; recording the Rust type's
  // reference made the CLI rewrite it to the top-level `Input`.
  add_alias("OvInput".to_owned(), "Input".to_owned(), None);
  add_alias("OvOther".to_owned(), "Other".to_owned(), None);
  let napi = crate::Napi {
    item: crate::NapiItem::Impl(crate::NapiImpl {
      name: syn::Ident::new("OvHolder", proc_macro2::Span::call_site()),
      js_name: "Holder".to_owned(),
      has_lifetime: false,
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
      task_output_type: None,
      iterator_yield_type: None,
      iterator_next_type: None,
      iterator_return_type: None,
      async_iterator_yield_type: None,
      async_iterator_next_type: None,
      async_iterator_return_type: None,
      js_mod: Some("api".to_owned()),
      comments: vec![],
      register_name: syn::Ident::new("OvHolder", proc_macro2::Span::call_site()),
    }),
  };

  let type_def = napi.to_type_def().expect("type def");
  assert_eq!(
    type_def.def,
    " hand(x: Input): void\n handRet(): Input\n handArgs(x: Input): void\n handGeneric<T extends Generic>(x: number): void\n generated(y: Other): void"
  );
  assert_eq!(
    type_def.type_refs,
    TypeRefs {
      root: vec!["Other".to_owned()],
      ts_override_names: ["Input", "x", "T", "extends", "Generic"]
        .map(str::to_owned)
        .to_vec(),
      ..Default::default()
    }
  );
  let parsed: serde_json::Value =
    serde_json::from_str(&type_def.to_string()).expect("type definition must be valid JSON");
  assert_eq!(parsed["root_refs"][0].as_str(), Some("Other"));
  assert_eq!(parsed["ts_override_names"][0].as_str(), Some("Input"));

  // A field's `ts_type` too, while the field keeps its optional flag.
  let napi = crate::Napi {
    item: crate::NapiItem::Struct(crate::NapiStruct {
      name: syn::Ident::new("OvHoldsInput", proc_macro2::Span::call_site()),
      js_name: "HoldsInput".to_owned(),
      comments: vec![],
      js_mod: Some("api".to_owned()),
      use_nullable: false,
      register_name: syn::Ident::new("OvHoldsInput", proc_macro2::Span::call_site()),
      kind: crate::NapiStructKind::Object(crate::NapiObject {
        fields: vec![
          test_field("hand", "Option<OvInput>", Some("Input")),
          test_field("generated", "OvOther", None),
        ],
        object_from_js: true,
        object_to_js: true,
        is_tuple: false,
      }),
      has_lifetime: false,
      is_generator: false,
      is_async_generator: false,
      type_tag: None,
    }),
  };
  let type_def = napi.to_type_def().expect("type def");
  assert_eq!(type_def.def, "hand?: Input\ngenerated: Other");
  assert_eq!(type_def.type_refs.root, vec!["Other".to_owned()]);
  assert_eq!(
    type_def.type_refs.ts_override_names,
    vec!["Input".to_owned()]
  );

  ALIAS.with(|aliases| {
    let mut aliases = aliases.borrow_mut();
    aliases.remove("OvInput");
    aliases.remove("OvOther");
    aliases.remove("OvHoldsInput");
  });
  crate::typegen::r#struct::CLASS_STRUCTS
    .with(|classes| classes.borrow_mut().remove("OvHoldsInput"));
}

#[test]
fn type_params_are_not_recorded_as_type_refs() {
  // napi-rs/napi-rs#3476 review: `type ItemList<Item> = Vec<Item>` names its
  // own parameter, not a `#[napi]` type `Item` declared before or after it.
  add_alias("TpSeen".to_owned(), "TpSeen".to_owned(), None);
  add_alias("TpOther".to_owned(), "Other".to_owned(), None);
  // Registered under other JS names, so a substitution would show.
  add_alias(
    "TpRenamed".to_owned(),
    "JsRenamed".to_owned(),
    Some("models"),
  );
  crate::typegen::r#struct::CLASS_STRUCTS.with(|classes| {
    classes.borrow_mut().insert(
      "TpClass".to_owned(),
      crate::typegen::r#struct::ClassStructRef {
        js_name: "TpClass".to_owned(),
        js_mod: None,
      },
    );
    classes.borrow_mut().insert(
      "TpMoved".to_owned(),
      crate::typegen::r#struct::ClassStructRef {
        js_name: "Moved".to_owned(),
        js_mod: Some("models".to_owned()),
      },
    );
  });
  let napi_type = |type_params: &[&str]| crate::Napi {
    item: crate::NapiItem::Type(crate::NapiType {
      name: syn::Ident::new("TpList", proc_macro2::Span::call_site()),
      js_name: "TpList".to_owned(),
      type_params: type_params.iter().map(|p| (*p).to_owned()).collect(),
      value: syn::parse_str("(Vec<TpSeen>, TpClass, TpLater, TpOther)").expect("type must parse"),
      register_name: syn::Ident::new("TpList", proc_macro2::Span::call_site()),
      skip_typescript: false,
      js_mod: Some("ns".to_owned()),
      comments: vec![],
    }),
  };

  let type_def = napi_type(&["TpSeen", "TpClass", "TpLater"])
    .to_type_def()
    .expect("type def");
  assert_eq!(type_def.def, "[Array<TpSeen>, TpClass, TpLater, Other]");
  assert_eq!(
    type_def.type_refs,
    TypeRefs {
      root: vec!["Other".to_owned()],
      ..Default::default()
    }
  );

  // A parameter named like a `#[napi]` type with another JS name or
  // namespace stays bare, not `models.JsRenamed` / `models.Moved`.
  let shadowing = crate::Napi {
    item: crate::NapiItem::Type(crate::NapiType {
      name: syn::Ident::new("TpShadow", proc_macro2::Span::call_site()),
      js_name: "TpShadow".to_owned(),
      type_params: vec!["TpRenamed".to_owned(), "TpMoved".to_owned()],
      value: syn::parse_str("(Vec<TpRenamed>, Option<TpMoved>)").expect("type must parse"),
      register_name: syn::Ident::new("TpShadow", proc_macro2::Span::call_site()),
      skip_typescript: false,
      js_mod: Some("ns".to_owned()),
      comments: vec![],
    }),
  }
  .to_type_def()
  .expect("type def");
  assert_eq!(
    shadowing.def,
    "[Array<TpRenamed>, TpMoved | undefined | null]"
  );
  assert_eq!(shadowing.type_refs, TypeRefs::default());

  // Without the parameters in scope, the same names are references.
  let type_def = napi_type(&[]).to_type_def().expect("type def");
  assert_eq!(
    type_def.type_refs,
    TypeRefs {
      root: ["TpSeen", "TpClass", "Other"].map(str::to_owned).to_vec(),
      unresolved: vec!["TpLater".to_owned()],
      ..Default::default()
    }
  );

  ALIAS.with(|aliases| {
    let mut aliases = aliases.borrow_mut();
    aliases.remove("TpSeen");
    aliases.remove("TpOther");
    aliases.remove("TpList");
    aliases.remove("TpRenamed");
    aliases.remove("TpShadow");
  });
  crate::typegen::r#struct::CLASS_STRUCTS.with(|classes| {
    let mut classes = classes.borrow_mut();
    classes.remove("TpClass");
    classes.remove("TpMoved");
  });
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
  // Test the specific case reported in issue #2502
  let input = r#"\\"g+sx\\""#;
  let result = escape_json(input);

  // Verify the result can be parsed as JSON
  let json_string = format!(r#"{{"comment": "{result}"}}"#);
  let parsed: serde_json::Value =
    serde_json::from_str(&json_string).expect("Should parse as valid JSON");

  if let Some(comment) = parsed.get("comment").and_then(|v| v.as_str()) {
    assert_eq!(comment, r#"\\"g+sx\\""#);
  } else {
    panic!("Failed to extract comment from parsed JSON");
  }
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

// Tests for format_js_property_name
#[test]
fn threadsafe_function_empty_args_omits_dangling_comma() {
  let ty: syn::Type =
    syn::parse_str("ThreadsafeFunction<(), ()>").expect("ThreadsafeFunction<(), ()> must parse");
  let (ts, _) = ty_to_ts_type(&ty, false, false, false);
  assert_eq!(ts, "((err: Error | null) => void)");
  assert!(!ts.contains(", )"));
  assert!(!ts.contains(",)"));
}

#[test]
fn path_like_input_is_union_and_return_stays_string() {
  for rust_ty in ["PathBuf", "OsString"] {
    let ty: syn::Type = syn::parse_str(rust_ty).expect("path type must parse");
    let (arg, _) = ty_to_ts_type(&ty, false, false, false);
    assert_eq!(arg, format!("string | {BUFFER_TYPE_IMPORT_SENTINEL} | URL"));
    let (ret, _) = ty_to_ts_type(&ty, true, false, false);
    assert_eq!(ret, "string");
  }

  let optional: syn::Type = syn::parse_str("Option<PathBuf>").expect("Option<PathBuf> must parse");
  let (ret, _) = ty_to_ts_type(&optional, true, false, false);
  assert_eq!(ret, "string | null");
  let (arg, _) = ty_to_ts_type(&optional, false, false, false);
  assert_eq!(
    arg,
    format!("string | {BUFFER_TYPE_IMPORT_SENTINEL} | URL | undefined | null")
  );

  let nested: syn::Type =
    syn::parse_str("Promise<Option<String>>").expect("Promise<Option<String>> must parse");
  let (ret, _) = ty_to_ts_type(&nested, true, false, false);
  assert_eq!(ret, "Promise<string | undefined | null>");

  let nested_paths: syn::Type =
    syn::parse_str("Result<Vec<PathBuf>, ()>").expect("Result<Vec<PathBuf>, ()> must parse");
  let (ret, _) = ty_to_ts_type(&nested_paths, true, false, false);
  assert_eq!(ret, "Array<string>");

  let vec_of_paths: syn::Type = syn::parse_str("Vec<PathBuf>").expect("Vec<PathBuf> must parse");
  let (arg, _) = ty_to_ts_type(&vec_of_paths, false, false, false);
  assert_eq!(
    arg,
    format!("Array<string | {BUFFER_TYPE_IMPORT_SENTINEL} | URL>")
  );

  let nested_option: syn::Type =
    syn::parse_str("Promise<Option<PathBuf>>").expect("Promise<Option<PathBuf>> must parse");
  let (ret, _) = ty_to_ts_type(&nested_option, true, false, false);
  assert_eq!(ret, "Promise<string | undefined | null>");
}

#[test]
fn map_path_keys_are_strings() {
  let path_like = format!("string | {BUFFER_TYPE_IMPORT_SENTINEL} | URL");
  let render = |ty: &str, is_return_ty: bool| {
    let ty: syn::Type = syn::parse_str(ty).expect("map type must parse");
    ty_to_ts_type(&ty, is_return_ty, false, false).0
  };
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
  let parameter: syn::Type =
    syn::parse_str("Function<'_, PathBuf, ()>").expect("Function<'_, PathBuf, ()> must parse");
  let (ts, _) = ty_to_ts_type(&parameter, false, false, false);
  assert_eq!(ts, "(arg: string) => void");

  let result: syn::Type =
    syn::parse_str("Function<'_, (), PathBuf>").expect("Function<'_, (), PathBuf> must parse");
  let (ts, _) = ty_to_ts_type(&result, false, false, false);
  assert_eq!(ts, format!("() => {path_like}"));

  let number: syn::Type =
    syn::parse_str("Function<'_, i32, i32>").expect("Function<'_, i32, i32> must parse");
  let (ts, _) = ty_to_ts_type(&number, false, false, false);
  assert_eq!(ts, "(arg: number) => number");

  let nested_parameter: syn::Type = syn::parse_str("Function<'_, Vec<PathBuf>, ()>")
    .expect("Function<'_, Vec<PathBuf>, ()> must parse");
  let (ts, _) = ty_to_ts_type(&nested_parameter, false, false, false);
  assert_eq!(ts, "(arg: Array<string>) => void");

  let nested_result: syn::Type = syn::parse_str("Function<'_, (), Vec<PathBuf>>")
    .expect("Function<'_, (), Vec<PathBuf>> must parse");
  let (ts, _) = ty_to_ts_type(&nested_result, false, false, false);
  assert_eq!(ts, format!("() => Array<{path_like}>"));
}

#[test]
fn output_function_path_buf_stays_string() {
  let path_like = format!("string | {BUFFER_TYPE_IMPORT_SENTINEL} | URL");
  let render = |ty: &str, is_return_ty: bool| {
    let ty: syn::Type = syn::parse_str(ty).expect("function type must parse");
    ty_to_ts_type(&ty, is_return_ty, false, false).0
  };
  // Returned to JavaScript: both slots stay `string`, as before path inputs.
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
  let returned: syn::Type = syn::parse_str("(PathBuf, u32)").expect("(PathBuf, u32) must parse");
  let (ret, _) = ty_to_ts_type(&returned, true, false, false);
  assert_eq!(ret, "[string, number]");

  let vec_of_paths: syn::Type = syn::parse_str("Vec<PathBuf>").expect("Vec<PathBuf> must parse");
  let (ret, _) = ty_to_ts_type(&vec_of_paths, true, false, false);
  assert_eq!(ret, "Array<string>");

  // A generic wrapper already selects the path form. The tuple must not
  // replace it, and a callback return stays `PathLike`.
  let wrapped: syn::Type =
    syn::parse_str("Result<(PathBuf, u32), ()>").expect("Result<(PathBuf, u32), ()> must parse");
  let (ret, _) = ty_to_ts_type(&wrapped, true, false, false);
  assert_eq!(ret, "[string, number]");

  let path_like = format!("string | {BUFFER_TYPE_IMPORT_SENTINEL} | URL");
  let callback: syn::Type = syn::parse_str("Function<'_, (), (PathBuf, u32)>")
    .expect("Function<'_, (), (PathBuf, u32)> must parse");
  let (ts, _) = ty_to_ts_type(&callback, false, false, false);
  assert_eq!(ts, format!("() => [{path_like}, number]"));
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
      args: vec![syn::parse_str("PathBuf").expect("PathBuf must parse")],
      ret: Some(syn::parse_str("(PathBuf, u32)").expect("(PathBuf, u32) must parse")),
    })),
    ts_arg_type: None,
  }];
  let def = callback.to_type_def().expect("type def").def;
  assert_eq!(
    def,
    format!("function take(callback: (arg0: string) => [{path_like}, number]): void")
  );

  let mut native = test_fn("give", "fn give() -> (PathBuf, u32)", &[]);
  native.parent = None;
  native.fn_self = None;
  native.parent_js_name = None;
  native.js_mod = None;
  let def = native.to_type_def().expect("type def").def;
  assert_eq!(def, "function give(): [string, number]");
}

#[test]
fn task_and_iterator_outputs_are_js_strings() {
  let path_like = format!("string | {BUFFER_TYPE_IMPORT_SENTINEL} | URL");

  fn impl_item(name: &str) -> crate::NapiImpl {
    crate::NapiImpl {
      name: syn::Ident::new(name, proc_macro2::Span::call_site()),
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
      register_name: syn::Ident::new(name, proc_macro2::Span::call_site()),
    }
  }

  let mut task = impl_item("PathTask");
  task.task_output_type = Some(syn::parse_str("Option<PathBuf>").expect("Option must parse"));
  let napi = crate::Napi {
    item: crate::NapiItem::Impl(task),
  };
  napi.to_type_def().expect("type def");
  let stored = crate::typegen::r#struct::TASK_STRUCTS.with(|tasks| {
    tasks
      .borrow()
      .get("PathTask")
      .map(|(ty, _)| ty.clone())
      .expect("task output")
  });
  assert_eq!(stored, "string | null");
  crate::typegen::r#struct::TASK_STRUCTS.with(|tasks| tasks.borrow_mut().remove("PathTask"));

  let mut task = impl_item("PathTupleTask");
  task.task_output_type = Some(syn::parse_str("(PathBuf, u32)").expect("tuple must parse"));
  let napi = crate::Napi {
    item: crate::NapiItem::Impl(task),
  };
  napi.to_type_def().expect("type def");
  let stored = crate::typegen::r#struct::TASK_STRUCTS.with(|tasks| {
    tasks
      .borrow()
      .get("PathTupleTask")
      .map(|(ty, _)| ty.clone())
      .expect("task output")
  });
  assert_eq!(stored, "[string, number]");
  crate::typegen::r#struct::TASK_STRUCTS.with(|tasks| tasks.borrow_mut().remove("PathTupleTask"));

  let mut generator = impl_item("PathGenerator");
  generator.iterator_yield_type =
    Some(syn::parse_str("Option<Vec<PathBuf>>").expect("Option<Vec<PathBuf>> must parse"));
  generator.iterator_next_type = Some(syn::parse_str("PathBuf").expect("PathBuf must parse"));
  generator.iterator_return_type =
    Some(syn::parse_str("Vec<PathBuf>").expect("Vec<PathBuf> must parse"));
  let napi = crate::Napi {
    item: crate::NapiItem::Impl(generator),
  };
  let def = napi.to_type_def().expect("type def").def;
  assert_eq!(
    def,
    format!("Iterator<Array<string>, Array<string>, {path_like}>")
  );

  let mut async_generator = impl_item("PathAsyncGenerator");
  async_generator.async_iterator_yield_type =
    Some(syn::parse_str("(PathBuf, u32)").expect("tuple must parse"));
  async_generator.async_iterator_next_type =
    Some(syn::parse_str("Vec<PathBuf>").expect("Vec<PathBuf> must parse"));
  // The return slot is also what `next()` and `return()` resolve to.
  async_generator.async_iterator_return_type =
    Some(syn::parse_str("PathBuf").expect("PathBuf must parse"));
  let napi = crate::Napi {
    item: crate::NapiItem::Impl(async_generator),
  };
  let def = napi.to_type_def().expect("type def").def;
  assert_eq!(
    def,
    format!(
      "[Symbol.asyncIterator](): AsyncGenerator<[string, number], string, Array<{path_like}>>"
    )
  );
}

#[test]
fn const_and_type_alias_paths_are_strings() {
  // JavaScript reads an exported constant, and an alias can name a return.
  let constant = crate::Napi {
    item: crate::NapiItem::Const(crate::NapiConst {
      name: syn::Ident::new("PATH_CONST", proc_macro2::Span::call_site()),
      js_name: "PATH_CONST".to_owned(),
      type_name: syn::parse_str("PathBuf").expect("PathBuf must parse"),
      value: syn::parse_str("PathBuf::new()").expect("value must parse"),
      js_mod: None,
      comments: vec![],
      skip_typescript: false,
      register_name: syn::Ident::new("PATH_CONST", proc_macro2::Span::call_site()),
    }),
  };
  assert_eq!(
    constant.to_type_def().expect("type def").def,
    "export const PATH_CONST: string"
  );

  let alias = crate::Napi {
    item: crate::NapiItem::Type(crate::NapiType {
      name: syn::Ident::new("PathAlias", proc_macro2::Span::call_site()),
      js_name: "PathAlias".to_owned(),
      type_params: vec![],
      value: syn::parse_str("Vec<OsString>").expect("Vec<OsString> must parse"),
      register_name: syn::Ident::new("PathAlias", proc_macro2::Span::call_site()),
      skip_typescript: false,
      js_mod: None,
      comments: vec![],
    }),
  };
  assert_eq!(alias.to_type_def().expect("type def").def, "Array<string>");
}

fn path_struct_def(kind: crate::NapiStructKind) -> String {
  let napi = crate::Napi {
    item: crate::NapiItem::Struct(crate::NapiStruct {
      name: syn::Ident::new("PathFields", proc_macro2::Span::call_site()),
      js_name: "PathFields".to_owned(),
      comments: vec![],
      js_mod: None,
      use_nullable: false,
      register_name: syn::Ident::new("PathFields", proc_macro2::Span::call_site()),
      kind,
      has_lifetime: false,
      is_generator: false,
      is_async_generator: false,
      type_tag: None,
    }),
  };
  let def = napi.to_type_def().expect("type def").def;
  ALIAS.with(|aliases| {
    aliases.borrow_mut().remove("PathFields");
  });
  crate::typegen::r#struct::CLASS_STRUCTS.with(|classes| classes.borrow_mut().remove("PathFields"));
  def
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
          name: syn::Ident::new("File", proc_macro2::Span::call_site()),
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
      ty: syn::parse_str("PathBuf").expect("PathBuf must parse"),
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
  let ty: syn::Type = syn::parse_str("Either<String, ThreadsafeFunction<i32, i32>>")
    .expect("Either<String, ThreadsafeFunction<i32, i32>> must parse");
  let (ts, _) = ty_to_ts_type(&ty, false, false, false);
  assert_eq!(ts, "string | ((err: Error | null, arg: number) => number)");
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

#[test]
fn test_format_js_property_name_mixed() {
  // Mixed cases
  assert_eq!(format_js_property_name("valid_name_123"), "valid_name_123");
  assert_eq!(
    format_js_property_name("invalid-name-123"),
    "'invalid-name-123'"
  );
  assert_eq!(format_js_property_name("café_bar"), "café_bar");
  assert_eq!(format_js_property_name("café-bar"), "'café-bar'");
}
