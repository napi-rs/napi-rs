use super::{ToTypeDef, TypeDef};

use crate::{
  ty_to_ts_type,
  typegen::{add_alias, with_type_params, JSDoc},
  NapiType,
};

impl ToTypeDef for NapiType {
  fn to_type_def(&self) -> Option<TypeDef> {
    if self.skip_typescript {
      return None;
    }

    add_alias(
      self.name.to_string(),
      self.js_name.to_string(),
      self.js_mod.as_deref(),
    );

    Some(TypeDef {
      instance_parent: None,
      exact_methods: Vec::new(),
      readonly_members: Vec::new(),
      kind: "type".to_owned(),
      name: self.js_name.to_owned(),
      original_name: Some(self.name.to_string()),
      def: with_type_params(&self.type_params, || {
        // An alias can name a return, so `PathBuf` and `OsString` stay strings.
        let _path_form = super::PathJsFormGuard::set(super::PathJsForm::JsString);
        ty_to_ts_type(&self.value, false, false, false).0
      }),
      js_mod: self.js_mod.to_owned(),
      js_doc: JSDoc::new(&self.comments),
      type_refs: Default::default(),
    })
  }
}
