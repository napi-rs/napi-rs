use std::fmt::{self, Display, Formatter};

use super::{JSDoc, TypeRefs};

pub(super) const BUFFER_TYPE_IMPORT_SENTINEL: &str = "\0napi-rs-buffer-type-import\0";
pub(super) const BUFFER_TYPE_IMPORT_MARKER_BASE: &str = "__NAPI_RS_TYPE_IMPORT_BUFFER__";

#[derive(Default, Debug)]
pub struct TypeDef {
  pub kind: String,
  pub name: String,
  pub original_name: Option<String>,
  pub def: String,
  pub js_mod: Option<String>,
  pub js_doc: JSDoc,
  /// The `#[napi]` types this definition refers to, recorded while its type
  /// strings were built. See [`TypeRefs`].
  pub type_refs: TypeRefs,
}

impl Display for TypeDef {
  fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
    let uses_buffer_type = self.def.contains(BUFFER_TYPE_IMPORT_SENTINEL);
    let marker = if uses_buffer_type {
      let mut marker = BUFFER_TYPE_IMPORT_MARKER_BASE.to_owned();
      let mut suffix = 1;
      while self.def.contains(&marker) {
        marker = format!("{BUFFER_TYPE_IMPORT_MARKER_BASE}_{suffix}");
        suffix += 1;
      }
      marker
    } else {
      String::new()
    };
    let def = if uses_buffer_type {
      self.def.replace(BUFFER_TYPE_IMPORT_SENTINEL, "Buffer")
    } else {
      self.def.clone()
    };
    let js_mod = if let Some(js_mod) = &self.js_mod {
      format!(", \"js_mod\": \"{}\"", escape_json(js_mod))
    } else {
      "".to_string()
    };
    let original_name = if let Some(original_name) = &self.original_name {
      format!(", \"original_name\": \"{}\"", escape_json(original_name))
    } else {
      "".to_string()
    };
    let imported_types = if uses_buffer_type {
      format!(
        r#", "def_with_type_import_markers": "{}", "type_imports": [{{"marker": "{}", "name": "Buffer", "module": "buffer"}}]"#,
        escape_json(&self.def.replace(BUFFER_TYPE_IMPORT_SENTINEL, &marker)),
        marker,
      )
    } else {
      String::new()
    };

    let json_list = |key: &str, names: &[String]| {
      if names.is_empty() {
        return String::new();
      }
      let names = names
        .iter()
        .map(|name| format!("\"{}\"", escape_json(name)))
        .collect::<Vec<_>>()
        .join(", ");
      format!(", \"{key}\": [{names}]")
    };
    // A root-qualified reference only needs fixing up inside a namespace.
    let root_refs = if self.js_mod.is_some() {
      json_list("root_refs", &self.type_refs.root)
    } else {
      String::new()
    };
    let unresolved_refs = json_list("unresolved_refs", &self.type_refs.unresolved);
    let ts_override_names = json_list("ts_override_names", &self.type_refs.ts_override_names);

    write!(
      f,
      r#"{{"kind": "{}", "name": "{}", "js_doc": "{}", "def": "{}"{}{}{}{}{}{}}}"#,
      escape_json(&self.kind),
      escape_json(&self.name),
      escape_json(&self.js_doc.to_string()),
      escape_json(&def),
      original_name,
      js_mod,
      imported_types,
      root_refs,
      unresolved_refs,
      ts_override_names,
    )
  }
}

/// Escapes a string for safe embedding in JSON
pub(super) fn escape_json(src: &str) -> String {
  use std::fmt::Write;
  let mut escaped = String::with_capacity(src.len());
  let mut utf16_buf = [0u16; 2];

  for c in src.chars() {
    match c {
      '\x08' => escaped += "\\b",
      '\x0c' => escaped += "\\f",
      '\n' => escaped += "\\n",
      '\r' => escaped += "\\r",
      '\t' => escaped += "\\t",
      '"' => escaped += "\\\"",
      '\\' => escaped += "\\\\",
      ' ' => escaped += " ",
      c if c.is_ascii_graphic() => escaped.push(c),
      c => {
        let encoded = c.encode_utf16(&mut utf16_buf);
        for utf16 in encoded {
          write!(escaped, "\\u{utf16:04X}").unwrap();
        }
      }
    }
  }

  escaped
}
