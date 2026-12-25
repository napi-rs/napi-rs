use std::str::Chars;

use syn::ExprLit;

/// Extract the documentation comments from a Vec of attributes
pub(super) fn extract_doc_comments(attrs: &[syn::Attribute]) -> Vec<String> {
  attrs
    .iter()
    .filter_map(|a| {
      // if the path segments include an ident of "doc" we know this
      // this is a doc comment
      let name_value = a.meta.require_name_value();
      if let Ok(name) = name_value {
        if a.path().is_ident("doc") {
          Some(
            // We want to filter out any Puncts so just grab the Literals
            match &name.value {
              syn::Expr::Lit(ExprLit {
                lit: syn::Lit::Str(str),
                ..
              }) => {
                let quoted = str.token().to_string();
                Some(try_unescape(&quoted).unwrap_or(quoted))
              }
              _ => None,
            },
          )
        } else {
          None
        }
      } else {
        None
      }
    })
    //Fold up the [[String]] iter we created into Vec<String>
    .fold(vec![], |mut acc, a| {
      acc.extend(a);
      acc
    })
}

// Unescaped a quoted string. char::escape_debug() was used to escape the text.
fn try_unescape(s: &str) -> Option<String> {
  if s.is_empty() {
    return Some(String::new());
  }
  let mut result = String::with_capacity(s.len());
  let mut chars = s.chars();
  for i in 0.. {
    let c = match chars.next() {
      Some(c) => c,
      None => {
        if result.ends_with('"') {
          result.pop();
        }
        return Some(result);
      }
    };
    if i == 0 && c == '"' {
      // ignore it
    } else if c == '\\' {
      let c = chars.next()?;
      match c {
        't' => result.push('\t'),
        'r' => result.push('\r'),
        'n' => result.push('\n'),
        '\\' | '\'' | '"' => result.push(c),
        'u' => result.push(unescape_unicode(&mut chars)?),
        _ => return None,
      }
    } else {
      result.push(c);
    }
  }
  None
}

/// Reads the `{...}` of a `\u{...}` escape: 1 to 6 hex digits, with `_` allowed after the first.
fn unescape_unicode(chars: &mut Chars) -> Option<char> {
  if chars.next()? != '{' {
    return None;
  }
  let mut value = chars.next()?.to_digit(16)?;
  let mut digits = 1;
  loop {
    match chars.next()? {
      '}' => return char::from_u32(value),
      '_' => {}
      _ if digits == 6 => return None,
      c => {
        value = (value << 4) | c.to_digit(16)?;
        digits += 1;
      }
    }
  }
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
  fn doc_attributes_accept_every_form_of_a_unicode_escape() {
    // A literal in `#[doc = "..."]` reaches the macro as it is written.
    for (literal, text) in [
      (r#""\u{9}""#, "\t"),
      (r#""\u{200B}""#, "\u{200b}"),
      (r#""\u{200_b}""#, "\u{200b}"),
      (r#""\u{00200b}""#, "\u{200b}"),
      (r#""\u{10_ff_fd_}""#, "\u{10fffd}"),
    ] {
      let attrs = parse_attrs(&format!("#[doc = {literal}]"));
      assert_eq!(extract_doc_comments(&attrs), [text], "{literal}");
    }
  }
}
