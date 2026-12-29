//! Finds the `mod name { .. }` blocks in the text of a file. The compiler gives the tokens that a
//! macro parses no positions, so this cannot be done with them.

/// The line and the column, both from 1.
pub(super) type Position = (usize, usize);

#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Scope {
  /// The names of the `mod name { .. }` blocks, from the outside to the inside.
  pub(super) module: Vec<String>,
  /// Whether nothing else is around the code, such as the body of a function.
  pub(super) is_module: bool,
}

/// What an open delimiter belongs to.
#[derive(Clone, Copy, PartialEq)]
enum Block<'a> {
  Module(&'a str),
  /// `#[..]`. The compiler says that the `napi` of `#[cfg_attr(.., napi)]` is in there, but also
  /// the code that a macro in `derive(..)` generates, which can be in a module of its own.
  Attribute,
  Other,
}

/// The scopes of a file, each with the position where it starts.
pub(super) fn scopes(source: &str) -> Vec<(Position, Scope)> {
  // The compiler does not count it either.
  let mut rest = source.strip_prefix('\u{feff}').unwrap_or(source);
  let mut position = (1, 1);
  let mut open: Vec<Block> = vec![];
  let mut scopes = vec![(position, scope(&open))];
  let mut last_words = [""; 2];
  let mut is_after_hash = false;
  while let Some(first) = rest.chars().next() {
    let token = &rest[..token_len(rest)];
    match first {
      '{' | '(' | '[' => open.push(match open.last() {
        Some(Block::Attribute) if last_words[1] != "derive" => Block::Attribute,
        _ if first == '[' && is_after_hash => Block::Attribute,
        _ if first == '{' && last_words[0] == "mod" => Block::Module(last_words[1]),
        _ => Block::Other,
      }),
      '}' | ')' | ']' => {
        open.pop();
      }
      _ => {}
    }
    if is_word(first) {
      last_words = [last_words[1], token];
      is_after_hash = false;
    } else if !first.is_whitespace() && !is_comment(token) {
      last_words = [""; 2];
      is_after_hash = first == '#';
      let scope = scope(&open);
      if scopes.last().is_some_and(|(_, last)| *last != scope) {
        scopes.push((position, scope));
      }
    }
    for char in token.chars() {
      position = match char {
        '\n' => (position.0 + 1, 1),
        _ => (position.0, position.1 + 1),
      };
    }
    rest = &rest[token.len()..];
  }
  scopes
}

pub(super) fn scope_at(scopes: &[(Position, Scope)], position: Position) -> Scope {
  let next = scopes.partition_point(|(start, _)| *start <= position);
  scopes[next - 1].1.clone()
}

fn scope(open: &[Block]) -> Scope {
  let modules = open.iter().filter_map(|block| match block {
    Block::Module(name) => Some(name.to_string()),
    _ => None,
  });
  Scope {
    module: modules.collect(),
    is_module: !open.contains(&Block::Other),
  }
}

fn is_word(char: char) -> bool {
  char.is_alphanumeric() || char == '_'
}

fn is_comment(token: &str) -> bool {
  token.starts_with("//") || token.starts_with("/*")
}

/// The length of the word, literal, comment or other character at the start of `text`.
fn token_len(text: &str) -> usize {
  let until = |end: Option<usize>| end.unwrap_or(text.len());
  let word_len = |text: &str| text.find(|char| !is_word(char)).unwrap_or(text.len());
  let word = word_len(text);
  if word > 0 {
    let after_word = &text[word..];
    let after_hashes = after_word.trim_start_matches('#');
    let hashes = &after_word[..after_word.len() - after_hashes.len()];
    return match &text[..word] {
      "r" | "br" | "cr" if after_hashes.starts_with('"') => {
        let content = word + hashes.len() + 1;
        let end = format!("\"{hashes}");
        until(
          text[content..]
            .find(&end)
            .map(|len| content + len + end.len()),
        )
      }
      // `r#name`
      "r" if hashes == "#" => word + 1 + word_len(after_hashes),
      _ => word,
    };
  }
  if text.starts_with("//") {
    return until(text.find('\n'));
  }
  if text.starts_with("/*") {
    let mut depth = 0;
    let mut len = 0;
    while len < text.len() {
      let rest = &text[len..];
      if rest.starts_with("/*") {
        depth += 1;
        len += 2;
      } else if rest.starts_with("*/") {
        depth -= 1;
        len += 2;
        if depth == 0 {
          break;
        }
      } else {
        len += first_len(rest);
      }
    }
    return len;
  }
  let first = first_len(text);
  // `'a` without a second quote is a lifetime.
  let is_char = || text.starts_with("'\\") || text.chars().nth(2) == Some('\'');
  match text.chars().next() {
    Some('"') => until(quoted_len(text, '"')),
    Some('\'') if is_char() => until(quoted_len(text, '\'')),
    _ => first,
  }
}

fn first_len(text: &str) -> usize {
  text.chars().next().map_or(0, char::len_utf8)
}

/// The length of the literal that starts and ends with `quote`.
fn quoted_len(text: &str, quote: char) -> Option<usize> {
  let mut chars = text.char_indices().skip(1);
  while let Some((index, char)) = chars.next() {
    if char == '\\' {
      chars.next();
    } else if char == quote {
      return Some(index + 1);
    }
  }
  None
}

#[cfg(test)]
mod tests {
  use super::{scope_at, scopes};

  /// Checks the scope of every `$module` or `$module!` in `source`, where `!` means that something
  /// else is around it too.
  fn check(source: &str) {
    let scopes = scopes(source);
    let mut count = 0;
    for (line, text) in source.lines().enumerate() {
      for (index, _) in text.match_indices('$') {
        let expected = text[index + 1..].split(' ').next().unwrap();
        let column = text[..index].chars().count() + 1;
        let scope = scope_at(&scopes, (line + 1, column));
        let mark = if scope.is_module { "" } else { "!" };
        assert_eq!(scope.module.join("::") + mark, expected, "{text}");
        count += 1;
      }
    }
    assert!(count > 0);
  }

  #[test]
  fn the_scope_has_the_names_of_the_modules_around_the_code() {
    check(
      "$ use a;
mod file;
$ pub mod a { $a
  pub(crate) mod r#type /* { */ // {
  { $a::r#type  fn f($a::r#type! ) { $a::r#type! } $a::r#type }
  $a struct S { field: $a! } }
$ mod b {} $ fn f() { mod c { $c! } } $
macro! { mod d { $d! } } modulo! { $! } impl mod_x { $! } mod @name { $! } $ ",
    );
  }

  #[test]
  fn an_attribute_is_in_the_scope_of_its_item() {
    check(
      "#[cfg_attr(all(), $ napi)] $ struct S;
mod a {
  # /* */ [cfg_attr(all(not(test)), $a napi(js_name = \"[\", $a constructor))] $a
  fn f() { #[cfg_attr(all(), $a! napi)] $a! impl S { $a! } } $a
  macro! { #[cfg_attr(all(), $a! napi)] $a! } $a
  const A: [$a! u8; 1] = [$a! 1]; #[macro! { mod b { $a } }] $a
  #[derive($a! Debug)] #[cfg_attr(all(), derive($a! Clone, $a! Copy), $a napi)] $a struct S;
}
$ ",
    );
  }

  #[test]
  fn delimiters_in_literals_and_comments_do_not_count() {
    check(
      r###"mod a { /* { /* { */ { */ $a
  // {
  const A: &str = "{ \" { \\"; $a
  const B: &str = r"{\"; const C: &[u8] = br##"{ "# { "##; $a
  const D: &CStr = c"{"; const E: char = '{'; const F: u8 = b'\''; const G: char = '"'; $a
  const H: char = '\u{7b}'; const I: char = 'é'; const J: &str = "é{
    {"; $a
  fn f<'a, 'b>(x: &'a str) -> &'b str { 'l: { $a! } } $a
  const K: &str = "é"; $a
} $ "###,
    );
  }

  #[test]
  fn an_incomplete_file_does_not_panic() {
    for source in [
      "",
      "}",
      "\"",
      "r#\"a\"",
      "/* /* */",
      "'",
      "'\\",
      "r#",
      "mod a {",
      "\u{feff}{",
    ] {
      scope_at(&scopes(source), (1, 1));
    }
  }
}
