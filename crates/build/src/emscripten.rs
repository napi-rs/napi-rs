use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use crate::wasi::validate_stack_size;

/// Default Emscripten linear-memory stack size (1 MiB).
///
/// Emscripten defaults to 64 KiB (`65536`), which is too small for typical Rust
/// call stacks and `async` state machines. 1 MiB keeps stack overflows away
/// without blowing tight serverless isolate memory budgets.
pub(crate) const DEFAULT_STACK_SIZE: u32 = 1_048_576;

const DEFAULT_ENVIRONMENT: &str = "node";

/// Archive members inside `libemnapi.a` that are single-threaded stubs
/// returning `napi_generic_failure`.
///
/// On single-threaded Emscripten builds we link the JavaScript implementations
/// from `library_async_work.js` and `library_threadsafe_function.js` instead so
/// `AsyncTask` and `ThreadsafeFunction` work on the host event loop.
const SINGLE_THREAD_STUB_MEMBERS: &[&str] = &["async_work.c.o", "threadsafe_function.c.o"];

/// Optional wasm exports that `napi-rs` defines depending on enabled features.
const OPTIONAL_EXPORTS: &[&str] = &[
  "napi_prepare_wasm_env_cleanup",
  "napi_prepare_wasm_env_cleanup_begin",
  "napi_prepare_wasm_env_cleanup_finish",
  "napi_wasm_env_cleanup_pending",
  "napi_wasm_runtime_work_pending",
  "napi_wasm_async_work_pending",
  "napi_wasm_cancel_pending_async_work",
];

fn env_var_non_empty(name: &str) -> Option<String> {
  env::var(name)
    .ok()
    .map(|v| v.trim().to_string())
    .filter(|v| !v.is_empty())
}

fn env_flag_enabled(name: &str) -> bool {
  matches!(
    env_var_non_empty(name).as_deref(),
    Some("1") | Some("true") | Some("TRUE") | Some("yes") | Some("YES")
  )
}

fn env_flag_disabled(name: &str) -> bool {
  matches!(
    env_var_non_empty(name).as_deref(),
    Some("0") | Some("false") | Some("FALSE") | Some("no") | Some("NO")
  )
}

fn environment_is_node_only(environment: &str) -> bool {
  let mut entries = environment
    .split(',')
    .map(str::trim)
    .filter(|entry| !entry.is_empty());
  matches!(entries.next(), Some("node")) && entries.next().is_none()
}

fn resolve_bool_flag(name: &str, default_value: bool) -> bool {
  if env_flag_enabled(name) {
    true
  } else if env_flag_disabled(name) {
    false
  } else {
    default_value
  }
}

fn resolve_stack_size(option_bytes: Option<u32>) -> u32 {
  if let Some(raw) = env_var_non_empty("NAPI_EMSCRIPTEN_STACK_SIZE") {
    let parsed: u32 = raw.parse().unwrap_or_else(|error| {
      panic!("NAPI_EMSCRIPTEN_STACK_SIZE={raw:?} must be an integer in bytes: {error}")
    });
    validate_stack_size(parsed, "NAPI_EMSCRIPTEN_STACK_SIZE")
      .unwrap_or_else(|error| panic!("{error}"));
    return parsed;
  }
  if let Some(bytes) = option_bytes {
    validate_stack_size(bytes, "SetupOptions::emscripten_stack_size")
      .unwrap_or_else(|error| panic!("{error}"));
    return bytes;
  }
  DEFAULT_STACK_SIZE
}

/// Derive the default Emscripten `.mjs` output path in Cargo's `deps/`
/// directory from `OUT_DIR` and `CARGO_PKG_NAME` when `NAPI_EMSCRIPTEN_OUT_JS`
/// is not explicitly provided by `@napi-rs/cli`.
///
/// Cargo's `OUT_DIR` has the layout `<target>/<triple>/<profile>/build/<pkg>-<hash>/out`,
/// so three parents up is `<target>/<triple>/<profile>`. Passing `-o <profile>/deps/<stem>.mjs`
/// overrides Cargo's `-o <profile>/deps/<stem>.wasm` so `emcc` exits `STANDALONE_WASM` mode
/// and writes both `<stem>.mjs` and `<stem>.wasm` in `deps/`, which Cargo then copies to
/// `<profile>/<stem>.wasm`.
fn resolve_out_js_path(
  env_out_js: Option<&str>,
  out_dir: &Path,
  pkg_name: &str,
) -> Option<PathBuf> {
  if let Some(path) = env_out_js {
    if !path.is_empty() {
      return Some(PathBuf::from(path));
    }
  }
  let profile_dir = out_dir.parent()?.parent()?.parent()?;
  let crate_stem = pkg_name.replace('-', "_");
  Some(profile_dir.join("deps").join(format!("{crate_stem}.mjs")))
}

/// Parse a standard Unix `ar` archive (`libemnapi.a`) and return `(member_name, bytes)` pairs,
/// skipping symbol tables and the GNU long-filename table.
pub(crate) fn parse_ar_archive(data: &[u8]) -> Result<Vec<(String, Vec<u8>)>, String> {
  const MAGIC: &[u8] = b"!<arch>\n";
  if data.len() < MAGIC.len() || &data[..MAGIC.len()] != MAGIC {
    return Err("invalid ar archive header".to_string());
  }

  let mut members = Vec::new();
  let mut gnu_long_names: Option<&[u8]> = None;
  let mut offset = MAGIC.len();

  while offset + 60 <= data.len() {
    let header = &data[offset..offset + 60];
    if &header[58..60] != b"`\n" {
      return Err(format!("corrupt ar member header at byte offset {offset}"));
    }
    let raw_name = std::str::from_utf8(&header[0..16])
      .map_err(|e| format!("non-UTF-8 ar member name at {offset}: {e}"))?
      .trim_end();
    let size_str = std::str::from_utf8(&header[48..58])
      .map_err(|e| format!("non-UTF-8 ar member size at {offset}: {e}"))?
      .trim();
    let size: usize = size_str
      .parse()
      .map_err(|e| format!("invalid ar member size {size_str:?} at {offset}: {e}"))?;

    offset += 60;
    if offset + size > data.len() {
      return Err(format!("truncated ar member {raw_name:?} at {offset}"));
    }
    let mut body = &data[offset..offset + size];
    offset += size;
    if offset % 2 == 1 && offset < data.len() {
      offset += 1;
    }

    if raw_name == "//" {
      gnu_long_names = Some(body);
      continue;
    }
    if raw_name == "/" || raw_name == "/SYM64/" || raw_name.starts_with("__.SYMDEF") {
      continue;
    }

    let name = if let Some(rest) = raw_name.strip_prefix('/') {
      let name_offset: usize = rest
        .parse()
        .map_err(|e| format!("invalid GNU long name offset {raw_name:?}: {e}"))?;
      let table =
        gnu_long_names.ok_or_else(|| format!("GNU long name {raw_name:?} without // table"))?;
      let slice = table
        .get(name_offset..)
        .ok_or_else(|| format!("GNU long name offset {name_offset} out of bounds"))?;
      let end = slice
        .iter()
        .position(|&b| b == b'/' || b == b'\n' || b == 0)
        .unwrap_or(slice.len());
      std::str::from_utf8(&slice[..end])
        .map_err(|e| format!("non-UTF-8 GNU long name: {e}"))?
        .to_string()
    } else if let Some(rest) = raw_name.strip_prefix("#1/") {
      let name_len: usize = rest
        .parse()
        .map_err(|e| format!("invalid BSD long name length {raw_name:?}: {e}"))?;
      if name_len > body.len() {
        return Err(format!(
          "BSD long name length {name_len} exceeds member size"
        ));
      }
      let name_bytes = &body[..name_len];
      body = &body[name_len..];
      let end = name_bytes
        .iter()
        .position(|&b| b == 0)
        .unwrap_or(name_bytes.len());
      std::str::from_utf8(&name_bytes[..end])
        .map_err(|e| format!("non-UTF-8 BSD long name: {e}"))?
        .to_string()
    } else {
      raw_name.trim_end_matches('/').to_string()
    };

    members.push((name, body.to_vec()));
  }

  Ok(members)
}

/// Strip duplicate Emscripten `init.ts` helper declarations bundled into
/// `emnapi`'s standalone `library_async_work.js` and
/// `library_threadsafe_function.js` files so they can be linked alongside
/// `library_napi.js` without duplicate-identifier errors in Emscripten's JS
/// library compiler.
pub(crate) fn sanitize_emnapi_js_library(source: &str) -> String {
  let without_init = if let (Some(start), Some(end_marker)) = (
    source.find("//#region src/emscripten/init.ts"),
    source.find("//#endregion src/emscripten/init.ts"),
  ) {
    let after_end = source[end_marker..]
      .find('\n')
      .map(|idx| end_marker + idx + 1)
      .unwrap_or(source.len());
    format!("{}{}", &source[..start], &source[after_end..])
  } else {
    source.to_string()
  };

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
  out
}

fn prepare_emnapi_single_thread_objects(
  archive_path: &Path,
  out_dir: &Path,
) -> Result<Vec<PathBuf>, String> {
  let archive_bytes = fs::read(archive_path)
    .map_err(|e| format!("failed to read {}: {e}", archive_path.display()))?;
  let members = parse_ar_archive(&archive_bytes)?;
  let objs_dir = out_dir.join("emnapi-emscripten-objs");
  fs::create_dir_all(&objs_dir)
    .map_err(|e| format!("failed to create {}: {e}", objs_dir.display()))?;

  let mut emitted = Vec::new();
  for (name, bytes) in members {
    if SINGLE_THREAD_STUB_MEMBERS.contains(&name.as_str()) {
      continue;
    }
    let obj_path = objs_dir.join(&name);
    // Avoid rewriting unchanged object files so incremental rebuilds stay cached.
    let needs_write = match fs::read(&obj_path) {
      Ok(existing) => existing != bytes,
      Err(_) => true,
    };
    if needs_write {
      fs::write(&obj_path, &bytes)
        .map_err(|e| format!("failed to write {}: {e}", obj_path.display()))?;
    }
    emitted.push(obj_path);
  }
  Ok(emitted)
}

fn prepare_sanitized_js_library(
  src_path: &Path,
  out_dir: &Path,
  file_name: &str,
) -> Result<PathBuf, String> {
  let raw = fs::read_to_string(src_path)
    .map_err(|e| format!("failed to read {}: {e}", src_path.display()))?;
  let sanitized = sanitize_emnapi_js_library(&raw);
  let js_dir = out_dir.join("emnapi-emscripten-js");
  fs::create_dir_all(&js_dir).map_err(|e| format!("failed to create {}: {e}", js_dir.display()))?;
  let dest = js_dir.join(file_name);
  let needs_write = match fs::read_to_string(&dest) {
    Ok(existing) => existing != sanitized,
    Err(_) => true,
  };
  if needs_write {
    fs::write(&dest, sanitized).map_err(|e| format!("failed to write {}: {e}", dest.display()))?;
  }
  Ok(dest)
}

fn find_emnapi_dist_dir(emnapi_link_dir: &Path) -> Option<PathBuf> {
  // Expected layout inside the `emnapi` npm package:
  //   <emnapi>/lib/wasm32-emscripten  ->  <emnapi>/dist
  let candidate = emnapi_link_dir.parent()?.parent()?.join("dist");
  if candidate.join("library_napi.js").is_file() {
    return Some(candidate);
  }
  if let Some(pkg_dir) = env_var_non_empty("EMNAPI_PACKAGE_DIR") {
    let from_pkg = PathBuf::from(pkg_dir).join("dist");
    if from_pkg.join("library_napi.js").is_file() {
      return Some(from_pkg);
    }
  }
  None
}

pub(crate) fn setup(stack_size: Option<u32>) {
  println!("cargo::rerun-if-env-changed=EMNAPI_LINK_DIR");
  println!("cargo::rerun-if-env-changed=EMNAPI_PACKAGE_DIR");
  println!("cargo::rerun-if-env-changed=NAPI_EMSCRIPTEN_STACK_SIZE");
  println!("cargo::rerun-if-env-changed=NAPI_EMSCRIPTEN_ENVIRONMENT");
  println!("cargo::rerun-if-env-changed=NAPI_EMSCRIPTEN_NODERAWFS");
  println!("cargo::rerun-if-env-changed=NAPI_EMSCRIPTEN_NODERAWSOCKETS");
  println!("cargo::rerun-if-env-changed=NAPI_EMSCRIPTEN_NODE_HOST_ENV");
  println!("cargo::rerun-if-env-changed=NAPI_EMSCRIPTEN_JSPI");
  println!("cargo::rerun-if-env-changed=NAPI_EMSCRIPTEN_EXNREF");
  println!("cargo::rerun-if-env-changed=NAPI_EMSCRIPTEN_INITIAL_MEMORY");
  println!("cargo::rerun-if-env-changed=NAPI_EMSCRIPTEN_MAXIMUM_MEMORY");
  println!("cargo::rerun-if-env-changed=NAPI_EMSCRIPTEN_OUT_JS");

  let resolved_stack_size = resolve_stack_size(stack_size);
  let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR is not set"));
  let pkg_name = env::var("CARGO_PKG_NAME").expect("CARGO_PKG_NAME is not set");

  // Override rustc's default `-sSIDE_MODULE=2` for cdylib and Cargo's
  // `-o <crate>.wasm` (which would otherwise put emcc in STANDALONE_WASM mode
  // and omit the JS glue).
  println!("cargo:rustc-cdylib-link-arg=-sSIDE_MODULE=0");
  println!("cargo:rustc-cdylib-link-arg=-sSTANDALONE_WASM=0");
  if let Some(out_js) = resolve_out_js_path(
    env_var_non_empty("NAPI_EMSCRIPTEN_OUT_JS").as_deref(),
    &out_dir,
    &pkg_name,
  ) {
    println!("cargo:rustc-cdylib-link-arg=-o");
    println!("cargo:rustc-cdylib-link-arg={}", out_js.display());
  }

  let environment = env_var_non_empty("NAPI_EMSCRIPTEN_ENVIRONMENT")
    .unwrap_or_else(|| DEFAULT_ENVIRONMENT.to_string());
  let node_only = environment_is_node_only(&environment);
  // Enable Emscripten's Node host integration flags (`NODERAWFS`,
  // `NODERAWSOCKETS`, `NODE_HOST_ENV`) by default for Node-only builds
  // (the default `node` environment, covering both Node.js and runtimes with
  // Node.js compatibility layers such as Cloudflare Workers with
  // `nodejs_compat`). Mixed environments such as `web,worker,node` keep them
  // off by default because `NODERAWFS` asserts `ENVIRONMENT_IS_NODE` at init.
  // Each flag can still be set explicitly via `NAPI_EMSCRIPTEN_*=1|0` or
  // `napi.wasm.emscripten.*`.
  let node_raw_fs = resolve_bool_flag("NAPI_EMSCRIPTEN_NODERAWFS", node_only);
  let node_raw_sockets = resolve_bool_flag("NAPI_EMSCRIPTEN_NODERAWSOCKETS", node_only);
  let node_host_env = resolve_bool_flag("NAPI_EMSCRIPTEN_NODE_HOST_ENV", node_only);

  println!("cargo:rustc-cdylib-link-arg=-sMODULARIZE=1");
  println!("cargo:rustc-cdylib-link-arg=-sEXPORT_ES6=1");
  println!("cargo:rustc-cdylib-link-arg=-sENVIRONMENT={environment}");
  // Disable Emscripten runtime assertions: besides shrinking output, assertions
  // cause Emscripten's shell checks to misdetect runtimes that expose
  // `WorkerGlobalScope` (such as Cloudflare Workers / workerd).
  println!("cargo:rustc-cdylib-link-arg=-sASSERTIONS=0");
  println!("cargo:rustc-cdylib-link-arg=-sALLOW_MEMORY_GROWTH=1");
  println!("cargo:rustc-cdylib-link-arg=-sALLOW_TABLE_GROWTH=1");
  println!("cargo:rustc-cdylib-link-arg=-sSTACK_SIZE={resolved_stack_size}");
  println!("cargo:rustc-cdylib-link-arg=-sEMIT_PRODUCERS_SECTION=1");

  if let Some(initial_memory) = env_var_non_empty("NAPI_EMSCRIPTEN_INITIAL_MEMORY") {
    println!("cargo:rustc-cdylib-link-arg=-sINITIAL_MEMORY={initial_memory}");
  }
  if let Some(maximum_memory) = env_var_non_empty("NAPI_EMSCRIPTEN_MAXIMUM_MEMORY") {
    println!("cargo:rustc-cdylib-link-arg=-sMAXIMUM_MEMORY={maximum_memory}");
  }
  if node_raw_fs {
    println!("cargo:rustc-cdylib-link-arg=-sNODERAWFS=1");
  }
  if node_raw_sockets {
    println!("cargo:rustc-cdylib-link-arg=-sNODERAWSOCKETS=1");
  }
  if node_host_env {
    println!("cargo:rustc-cdylib-link-arg=-sNODE_HOST_ENV=1");
  } else if node_raw_fs {
    // Emscripten implicitly turns on `NODE_HOST_ENV` when `NODERAWFS=1`, so
    // pass `-sNODE_HOST_ENV=0` when the caller explicitly disabled it.
    println!("cargo:rustc-cdylib-link-arg=-sNODE_HOST_ENV=0");
  }
  if env_flag_enabled("NAPI_EMSCRIPTEN_JSPI") {
    println!("cargo:rustc-cdylib-link-arg=-sJSPI=1");
  }
  // Opt-in translation of legacy EH instructions (including Rust's prebuilt
  // stdlib) to standard `exnref` Wasm exception handling. Off by default to
  // match rustc's prebuilt stdlib and Emscripten's default without forcing a
  // Binaryen pass on debug builds.
  if env_flag_enabled("NAPI_EMSCRIPTEN_EXNREF") {
    println!("cargo:rustc-cdylib-link-arg=-sBINARYEN_EXTRA_PASSES=--translate-to-exnref");
  }

  println!(
    "cargo:rustc-cdylib-link-arg=-sEXPORTED_FUNCTIONS=[\"_napi_register_wasm_v1\",\"_node_api_module_get_api_version_v1\",\"_malloc\",\"_free\"]"
  );
  println!(
    "cargo:rustc-cdylib-link-arg=-sEXPORTED_RUNTIME_METHODS=[\"emnapiInit\",\"wasmExports\",\"wasmMemory\"]"
  );
  for symbol in OPTIONAL_EXPORTS {
    println!("cargo:rustc-cdylib-link-arg=-Wl,--export-if-defined={symbol}");
  }

  if let Some(emnapi_link_dir_raw) = env_var_non_empty("EMNAPI_LINK_DIR") {
    let emnapi_link_dir = PathBuf::from(&emnapi_link_dir_raw);
    let target_features = env::var("CARGO_CFG_TARGET_FEATURE").unwrap_or_default();
    let has_atomics = target_features
      .split(',')
      .any(|feature| feature.trim() == "atomics");

    let mt_archive = emnapi_link_dir.join("libemnapi-mt.a");
    let st_archive = emnapi_link_dir.join("libemnapi.a");

    if has_atomics && mt_archive.is_file() {
      println!("cargo::rerun-if-changed={}", mt_archive.display());
      println!(
        "cargo:rustc-link-search=native={}",
        emnapi_link_dir.display()
      );
      println!("cargo:rustc-link-lib=static=emnapi-mt");
      if let Some(dist_dir) = find_emnapi_dist_dir(&emnapi_link_dir) {
        let napi_js = dist_dir.join("library_napi.js");
        println!("cargo::rerun-if-changed={}", napi_js.display());
        println!(
          "cargo:rustc-cdylib-link-arg=--js-library={}",
          napi_js.display()
        );
      }
    } else if st_archive.is_file() {
      println!("cargo::rerun-if-changed={}", st_archive.display());
      let objs = prepare_emnapi_single_thread_objects(&st_archive, &out_dir)
        .unwrap_or_else(|e| panic!("Failed to unpack {}: {e}", st_archive.display()));
      for obj in objs {
        println!("cargo:rustc-cdylib-link-arg={}", obj.display());
      }
      if let Some(dist_dir) = find_emnapi_dist_dir(&emnapi_link_dir) {
        let napi_js = dist_dir.join("library_napi.js");
        println!("cargo::rerun-if-changed={}", napi_js.display());
        println!(
          "cargo:rustc-cdylib-link-arg=--js-library={}",
          napi_js.display()
        );
        for lib_name in ["library_async_work.js", "library_threadsafe_function.js"] {
          let src = dist_dir.join(lib_name);
          if src.is_file() {
            println!("cargo::rerun-if-changed={}", src.display());
            let sanitized = prepare_sanitized_js_library(&src, &out_dir, lib_name)
              .unwrap_or_else(|e| panic!("Failed to prepare {lib_name}: {e}"));
            println!(
              "cargo:rustc-cdylib-link-arg=--js-library={}",
              sanitized.display()
            );
          }
        }
      }
    } else {
      println!(
        "cargo:rustc-link-search=native={}",
        emnapi_link_dir.display()
      );
      println!("cargo:rustc-link-lib=static=emnapi");
    }
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  fn build_ar(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut out = b"!<arch>\n".to_vec();
    for (name, body) in entries {
      let mut header = [b' '; 60];
      let name_bytes = name.as_bytes();
      header[..name_bytes.len()].copy_from_slice(name_bytes);
      let size_str = body.len().to_string();
      header[48..48 + size_str.len()].copy_from_slice(size_str.as_bytes());
      header[58..60].copy_from_slice(b"`\n");
      out.extend_from_slice(&header);
      out.extend_from_slice(body);
      if body.len() % 2 == 1 {
        out.push(b'\n');
      }
    }
    out
  }

  #[test]
  fn parses_ar_with_gnu_long_names_and_skips_stubs() {
    let long_table = b"async_cleanup_hook.c.o/\nthreadsafe_function.c.o/\n";
    let archive = build_ar(&[
      ("/", b"\x00\x00\x00\x00"),
      ("//", long_table),
      ("node_api.c.o/", b"OBJ1"),
      ("async_work.c.o/", b"STUB1"),
      ("/0", b"OBJ2!"),
      ("/24", b"STUB2"),
    ]);

    let members = parse_ar_archive(&archive).unwrap();
    let names: Vec<&str> = members.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(
      names,
      vec![
        "node_api.c.o",
        "async_work.c.o",
        "async_cleanup_hook.c.o",
        "threadsafe_function.c.o",
      ]
    );
    assert_eq!(members[2].1, b"OBJ2!");

    let filtered: Vec<&str> = names
      .into_iter()
      .filter(|name| !SINGLE_THREAD_STUB_MEMBERS.contains(name))
      .collect();
    assert_eq!(filtered, vec!["node_api.c.o", "async_cleanup_hook.c.o"]);
  }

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
    let cleaned = sanitize_emnapi_js_library(input);
    assert!(!cleaned.contains("emnapiModule"));
    assert!(!cleaned.contains("emnapiTSFN.init();"));
    assert!(!cleaned.contains("emnapiPluginCtx.emnapiTSFN"));
    assert!(!cleaned.contains("$emnapiEnv: \"undefined\""));
    assert!(!cleaned.contains("$emnapiEnv$1"));
    assert!(cleaned.contains("const envObject = emnapiEnv;"));
    assert!(cleaned.contains("$emnapiAWST__deps: [\"$emnapiCtx\"],"));
    // Idempotent when already clean (e.g. future emnapi releases).
    assert_eq!(sanitize_emnapi_js_library(&cleaned), cleaned);
  }

  #[test]
  fn resolves_default_out_js_from_out_dir() {
    let out_dir =
      Path::new("/repo/target/wasm32-unknown-emscripten/release/build/my-addon-abc/out");
    assert_eq!(
      resolve_out_js_path(None, out_dir, "my-addon"),
      Some(PathBuf::from(
        "/repo/target/wasm32-unknown-emscripten/release/deps/my_addon.mjs"
      ))
    );
    assert_eq!(
      resolve_out_js_path(Some("/custom/out.mjs"), out_dir, "my-addon"),
      Some(PathBuf::from("/custom/out.mjs"))
    );
  }

  #[test]
  fn detects_node_only_environment() {
    assert!(environment_is_node_only("node"));
    assert!(environment_is_node_only(" node "));
    assert!(!environment_is_node_only("web,worker,node"));
    assert!(!environment_is_node_only("web, node"));
    assert!(!environment_is_node_only("web,worker"));
    assert!(!environment_is_node_only("web"));
  }
}
