use super::{ToTypeDef, TypeDef};

use crate::{
  ty_to_ts_type,
  typegen::{add_alias, JSDoc},
  NapiConst,
};

impl ToTypeDef for NapiConst {
  fn to_type_def(&self) -> Option<TypeDef> {
    if self.skip_typescript {
      return None;
    }

    add_alias(
      self.name.to_string(),
      self.js_name.to_string(),
      self.js_mod.as_deref(),
    );

    // JavaScript reads a constant, so `PathBuf` and `OsString` are strings.
    let ts_type = {
      let _path_form = super::PathJsFormGuard::set(super::PathJsForm::JsString);
      ty_to_ts_type(&self.type_name, false, false, false).0
    };

    Some(TypeDef {
      kind: "const".to_owned(),
      name: self.js_name.to_owned(),
      original_name: Some(self.name.to_string()),
      def: format!("export const {}: {}", self.js_name, ts_type),
      js_mod: self.js_mod.to_owned(),
      js_doc: JSDoc::new(&self.comments),
      has_hidden_constructor: false,
      type_refs: Default::default(),
    })
  }
}
