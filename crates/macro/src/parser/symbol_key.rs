use napi_derive_backend::{BindgenResult, Diagnostic};
use proc_macro2::Span;

use super::attrs::BindgenAttrs;

/// Names accepted by `well_known_symbol`: the static members of `Symbol` that
/// hold a well-known symbol.
const WELL_KNOWN_SYMBOLS: &[&str] = &[
  "asyncDispose",
  "asyncIterator",
  "dispose",
  "hasInstance",
  "isConcatSpreadable",
  "iterator",
  "match",
  "matchAll",
  "replace",
  "search",
  "species",
  "split",
  "toPrimitive",
  "toStringTag",
  "unscopables",
];

/// Returns the symbol key attribute of an item, `symbol_for` or
/// `well_known_symbol`, with the span of its value, so both share one set of
/// placement checks.
pub(crate) fn symbol_key_attr(opts: &BindgenAttrs) -> BindgenResult<Option<(&'static str, Span)>> {
  let Some((name, span)) = opts.well_known_symbol() else {
    return Ok(opts.symbol_for().map(|(_, span)| ("symbol_for", span)));
  };
  if !WELL_KNOWN_SYMBOLS.contains(&name) {
    let problem = match name.strip_prefix("Symbol.") {
      Some(bare) if WELL_KNOWN_SYMBOLS.contains(&bare) => {
        format!("well_known_symbol takes the bare name, write \"{bare}\" instead of \"{name}\"")
      }
      _ => format!("unknown well_known_symbol \"{name}\""),
    };
    return Err(Diagnostic::span_error(
      span,
      format!(
        "{problem}; expected one of: {}",
        WELL_KNOWN_SYMBOLS.join(", ")
      ),
    ));
  }
  if opts.symbol_for().is_some() {
    return Err(Diagnostic::span_error(
      span,
      "well_known_symbol cannot be combined with symbol_for",
    ));
  }
  Ok(Some(("well_known_symbol", span)))
}
