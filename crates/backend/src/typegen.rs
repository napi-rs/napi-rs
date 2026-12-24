mod r#const;
mod r#enum;
mod r#fn;
mod js_doc;
mod known_types;
mod path_form;
pub(crate) mod r#struct;
#[cfg(test)]
mod tests;
mod ts_type;
mod r#type;
mod type_def;
mod type_refs;

pub use js_doc::JSDoc;
pub use ts_type::ty_to_ts_type;
pub use type_def::TypeDef;
pub use type_refs::TypeRefs;

pub(crate) use type_refs::collect_type_refs;

use path_form::{PathJsForm, PathJsFormGuard};
use type_refs::{
  add_alias, record_ts_override, ts_type_or_infer, with_type_params, with_type_refs,
};

pub trait ToTypeDef {
  fn to_type_def(&self) -> Option<TypeDef>;
}

/// Formats a JavaScript property name, adding quotes if it contains special characters
/// or starts with a digit that would make it an invalid identifier.
///
/// This function checks for characters that are known to be invalid in JavaScript
/// identifiers, rather than trying to enumerate all valid ones (which would need
/// complex Unicode identifier rules). This approach allows Unicode letters and
/// maintains backward compatibility.
pub fn format_js_property_name(js_name: &str) -> String {
  // Check if first character is a digit
  let starts_with_digit = js_name.chars().next().is_some_and(|c| c.is_ascii_digit());

  // Check for specific characters that are known to be invalid in JS identifiers
  // We explicitly check for invalid characters rather than trying to enumerate all
  // valid ones, which allows Unicode letters while catching common problematic chars.
  let has_invalid_chars = js_name.chars().any(|c| {
    matches!(
      c,
      '-' | ':'
        | ' '
        | '.'
        | '['
        | ']'
        | '@'
        | '#'
        | '$'  // Maintaining backward compatibility: $ was quoted in original implementation
        | '%'
        | '^'
        | '&'
        | '*'
        | '('
        | ')'
        | '+'
        | '='
        | '{'
        | '}'
        | '|'
        | '\\'
        | ';'
        | '\''
        | '"'
        | '<'
        | '>'
        | ','
        | '?'
        | '/'
        | '~'
        | '`'
        | '!'
    )
  });

  let needs_quotes = starts_with_digit || has_invalid_chars;

  if needs_quotes {
    format!("'{js_name}'")
  } else {
    js_name.to_string()
  }
}
