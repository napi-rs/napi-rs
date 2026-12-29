use syn::{Expr, ExprLit, Lit, Meta, MetaNameValue};

/// The text of each `///` or `/** */` comment and each `#[doc = "..."]` attribute.
///
/// Skips a value that is not a literal, such as `include_str!`, whose text a macro cannot read.
pub(super) fn extract_doc_comments(attrs: &[syn::Attribute]) -> Vec<String> {
  attrs
    .iter()
    .filter_map(|attr| match &attr.meta {
      Meta::NameValue(MetaNameValue {
        path,
        value: Expr::Lit(ExprLit {
          lit: Lit::Str(text),
          ..
        }),
        ..
      }) if path.is_ident("doc") => Some(text.value()),
      _ => None,
    })
    .collect()
}

#[cfg(test)]
mod tests {
  use quote::ToTokens;
  use syn::parse::Parser;

  use super::extract_doc_comments;

  fn parse_attrs(src: &str) -> Vec<syn::Attribute> {
    syn::Attribute::parse_outer.parse_str(src).unwrap()
  }

  #[test]
  fn doc_comments_keep_the_characters_that_are_printed_as_escapes() {
    for text in [
      " \u{26a0}\u{fe0f} an emoji with a variation selector",
      " \u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467} an emoji with zero-width joiners",
      " a zero-width\u{200b}space",
      " a no-break\u{a0}space",
      " an escape\u{1b}character",
      " a private use character \u{10fffd}",
    ] {
      let attrs = parse_attrs(&format!("///{text}"));
      assert!(attrs[0].to_token_stream().to_string().contains("\\u{"));
      assert_eq!(extract_doc_comments(&attrs), [text]);
    }
  }

  #[test]
  fn doc_attributes_accept_every_form_of_a_string_literal() {
    // A literal in `#[doc = "..."]` reaches the macro as it is written. `macro_rules!` passes a
    // `///` comment that it matched as `$(#[$attr:meta])*` on as a raw string literal.
    for (literal, text) in [
      (r#""\t\r\n\\ \' \"""#, "\t\r\n\\ ' \""),
      (r#""\x41\0""#, "A\0"),
      (r#""\u{200_b}""#, "\u{200b}"),
      ("\"one \\\n   line\"", "one line"),
      (r#"r"raw \d""#, r"raw \d"),
      (r##"r#"raw "\d""#"##, r#"raw "\d""#),
    ] {
      let attrs = parse_attrs(&format!("#[doc = {literal}]"));
      assert_eq!(extract_doc_comments(&attrs), [text], "{literal}");
    }
  }

  #[test]
  fn attributes_without_a_string_literal_are_not_doc_comments() {
    let attrs = parse_attrs(
      r#"
        #[doc = include_str!("README.md")]
        #[doc(hidden)]
        #[doc(alias = "other")]
        #[deprecated = "old"]
        /// text
      "#,
    );
    assert_eq!(extract_doc_comments(&attrs), [" text"]);
  }
}
