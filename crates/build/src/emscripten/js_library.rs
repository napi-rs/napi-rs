const INIT_REGION_START: &str = "//#region src/emscripten/init.ts";
const INIT_REGION_END: &str = "//#endregion src/emscripten/init.ts";

/// Strip duplicate Emscripten `init.ts` helper declarations bundled into
/// `emnapi`'s standalone `library_async_work.js` and
/// `library_threadsafe_function.js` files so they can be linked alongside
/// `library_napi.js` without duplicate-identifier errors in Emscripten's JS
/// library compiler.
///
/// This matches the exact bundler output of emnapi 2.0.0-beta.2 .. rc.1.
/// It returns an error when that output changes, so the build fails here
/// instead of with a confusing emcc error.
pub(super) fn sanitize_emnapi_js_library(source: &str) -> Result<String, String> {
  let (Some(start), Some(end_marker)) =
    (source.find(INIT_REGION_START), source.find(INIT_REGION_END))
  else {
    return Err(format!("missing `{INIT_REGION_START}` region"));
  };
  let after_end = source[end_marker..]
    .find('\n')
    .map(|idx| end_marker + idx + 1)
    .unwrap_or(source.len());
  let without_init = format!("{}{}", &source[..start], &source[after_end..]);

  let mut out = String::with_capacity(without_init.len());
  for line in without_init.split_inclusive('\n') {
    let trimmed = line.trim();
    if trimmed == "$emnapiEnv: \"undefined\","
      || trimmed == "$emnapiEnv$1: \"undefined\","
      || trimmed == "emnapiTSFN.init();"
      || trimmed == "emnapiPluginCtx.emnapiTSFN = emnapiTSFN;"
    {
      continue;
    }
    if line.contains("\"$emnapiEnv$1\", ") {
      out.push_str(&line.replace("\"$emnapiEnv$1\", ", ""));
    } else if line.contains(", \"$emnapiEnv$1\"") {
      out.push_str(&line.replace(", \"$emnapiEnv$1\"", ""));
    } else if line.contains("emnapiEnv$1") {
      out.push_str(&line.replace("emnapiEnv$1", "emnapiEnv"));
    } else {
      out.push_str(line);
    }
  }

  // Anything left from the bundler's renaming would clash with `library_napi.js`.
  if out.contains("emnapiPluginCtx") {
    return Err("unexpected `emnapiPluginCtx` reference".to_string());
  }
  if let Some(name) = find_renamed_identifier(&out) {
    return Err(format!("unexpected bundler-renamed identifier `{name}`"));
  }
  Ok(out)
}

/// Find an identifier with a bundler rename suffix such as `foo$1`.
fn find_renamed_identifier(source: &str) -> Option<&str> {
  source
    .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '$'))
    .find(|word| {
      word
        .match_indices('$')
        .any(|(i, _)| i > 0 && word[i + 1..].starts_with(|c: char| c.is_ascii_digit()))
    })
}

/// An emcc `--js-library` that fails the link with `message`.
pub(super) fn failing_js_library(message: &str) -> String {
  format!("throw new Error({message:?});\n")
}

#[cfg(test)]
mod tests {
  use std::{fs, path::Path};

  use super::*;

  #[test]
  fn sanitizes_emnapi_js_library_duplicates() {
    let input = concat!(
      "//#region src/emscripten/init.ts\n",
      "const emnapiModule = {};\n",
      "//#endregion src/emscripten/init.ts\n",
      "var emnapiTSFN = {};\n",
      "const envObject = emnapiEnv$1;\n",
      "emnapiTSFN.init();\n",
      "emnapiPluginCtx.emnapiTSFN = emnapiTSFN;\n",
      "addToLibrary({\n",
      "    $emnapiEnv: \"undefined\",\n",
      "    $emnapiEnv$1: \"undefined\",\n",
      "    $emnapiAWST__deps: [\"$emnapiEnv$1\", \"$emnapiCtx\"],\n",
      "});\n",
    );
    let cleaned = sanitize_emnapi_js_library(input).unwrap();
    assert!(!cleaned.contains("emnapiModule"));
    assert!(!cleaned.contains("emnapiTSFN.init();"));
    assert!(!cleaned.contains("emnapiPluginCtx.emnapiTSFN"));
    assert!(!cleaned.contains("$emnapiEnv: \"undefined\""));
    assert!(!cleaned.contains("$emnapiEnv$1"));
    assert!(cleaned.contains("const envObject = emnapiEnv;"));
    assert!(cleaned.contains("$emnapiAWST__deps: [\"$emnapiCtx\"],"));
  }

  #[test]
  fn sanitizer_fails_on_unknown_emnapi_output() {
    let err = sanitize_emnapi_js_library("var emnapiTSFN = {};\n").unwrap_err();
    assert!(err.contains("src/emscripten/init.ts"), "{err}");

    let renamed = concat!(
      "//#region src/emscripten/init.ts\n",
      "//#endregion src/emscripten/init.ts\n",
      "const envObject = emnapiEnv$2;\n",
    );
    let err = sanitize_emnapi_js_library(renamed).unwrap_err();
    assert!(err.contains("emnapiEnv$2"), "{err}");

    let plugin = concat!(
      "//#region src/emscripten/init.ts\n",
      "//#endregion src/emscripten/init.ts\n",
      "emnapiPluginCtx.other = 1;\n",
    );
    assert!(sanitize_emnapi_js_library(plugin).is_err());

    // Template literals and `$` deps are not renames.
    assert_eq!(find_renamed_identifier("`${a}` \"$emnapiCtx\" $1"), None);
  }

  #[test]
  fn sanitizes_real_emnapi_dist_when_present() {
    // Runs against the repo's installed emnapi, if any.
    let dist = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../node_modules/emnapi/dist");
    for lib_name in ["library_async_work.js", "library_threadsafe_function.js"] {
      let Ok(source) = fs::read_to_string(dist.join(lib_name)) else {
        return;
      };
      sanitize_emnapi_js_library(&source).unwrap_or_else(|e| panic!("{lib_name}: {e}"));
    }
  }
}
