use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use self::{
  ar::parse_ar_archive,
  js_library::{failing_js_library, sanitize_emnapi_js_library},
};
use crate::wasi::validate_stack_size;

mod ar;
mod js_library;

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

fn env_var_non_empty(name: &str) -> Option<String> {
  env::var(name)
    .ok()
    .map(|v| v.trim().to_string())
    .filter(|v| !v.is_empty())
}

/// A boolean env var: `1`, `true` or `yes` turn it on, `0`, `false` or `no`
/// turn it off (any case). Anything else leaves it unset.
fn env_flag(name: &str) -> Option<bool> {
  match env_var_non_empty(name)?.to_ascii_lowercase().as_str() {
    "1" | "true" | "yes" => Some(true),
    "0" | "false" | "no" => Some(false),
    _ => None,
  }
}

fn environment_is_node_only(environment: &str) -> bool {
  let mut entries = environment
    .split(',')
    .map(str::trim)
    .filter(|entry| !entry.is_empty());
  matches!(entries.next(), Some("node")) && entries.next().is_none()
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

/// Pick the emcc `-o <name>.mjs` path. emcc writes `<name>.wasm` next to it.
///
/// `@napi-rs/cli` sets `NAPI_EMSCRIPTEN_OUT_JS` to a dir it owns and
/// `NAPI_EMSCRIPTEN_OUT_JS_PACKAGE` to the crate it builds. Other crates that
/// call `setup()` (for example a cdylib dependency) link into their own
/// `OUT_DIR`, so they never overwrite the addon's output. Nothing is derived
/// from Cargo's internal layout, which changed in Cargo 1.100.
///
/// Returns the path and whether it is the `OUT_DIR` fallback of a plain
/// `cargo build` (no `NAPI_EMSCRIPTEN_OUT_JS` at all).
fn resolve_out_js_path(
  env_out_js: Option<&str>,
  env_out_js_package: Option<&str>,
  pkg_name: &str,
  out_dir: &Path,
) -> (PathBuf, bool) {
  if let Some(path) = env_out_js {
    if env_out_js_package.is_none_or(|pkg| pkg == pkg_name) {
      return (PathBuf::from(path), false);
    }
  }
  let stem = pkg_name.replace('-', "_");
  (out_dir.join(format!("{stem}.mjs")), env_out_js.is_none())
}

/// Write `bytes` to `path` unless it already holds them, so an unchanged input
/// does not make the next incremental build link again.
fn write_if_changed(path: &Path, bytes: &[u8]) -> Result<(), String> {
  if fs::read(path).is_ok_and(|existing| existing == bytes) {
    return Ok(());
  }
  fs::write(path, bytes).map_err(|e| format!("failed to write {}: {e}", path.display()))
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
    write_if_changed(&obj_path, &bytes)?;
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
  let sanitized = sanitize_emnapi_js_library(&raw)?;
  let js_dir = out_dir.join("emnapi-emscripten-js");
  fs::create_dir_all(&js_dir).map_err(|e| format!("failed to create {}: {e}", js_dir.display()))?;
  let dest = js_dir.join(file_name);
  write_if_changed(&dest, sanitized.as_bytes())?;
  Ok(dest)
}

const EMNAPI_REQUIREMENT: &str = "wasm32-unknown-emscripten needs emnapi >= 2.0.0-beta.2";

const EMNAPI_JS_LIBRARIES: &[&str] = &[
  "library_napi.js",
  "library_async_work.js",
  "library_threadsafe_function.js",
];

/// Read `version` from `<emnapi>/package.json`, for error messages only.
fn read_emnapi_version(dist_dir: &Path) -> String {
  let Some(package_json) = dist_dir
    .parent()
    .and_then(|dir| fs::read_to_string(dir.join("package.json")).ok())
  else {
    return "unknown version".to_string();
  };
  package_json
    .split_once("\"version\"")
    .and_then(|(_, rest)| rest.split('"').nth(1))
    .unwrap_or("unknown version")
    .to_string()
}

fn find_emnapi_dist_dir(emnapi_link_dir: &Path) -> Option<PathBuf> {
  let has_library = |dist: &PathBuf| dist.join("library_napi.js").is_file();
  // Expected layout inside the `emnapi` npm package:
  //   <emnapi>/lib/wasm32-emscripten  ->  <emnapi>/dist
  emnapi_link_dir
    .parent()
    .and_then(Path::parent)
    .map(|dir| dir.join("dist"))
    .filter(has_library)
    .or_else(|| {
      env_var_non_empty("EMNAPI_PACKAGE_DIR")
        .map(|dir| PathBuf::from(dir).join("dist"))
        .filter(has_library)
    })
}

/// The env vars `setup()` reads; `@napi-rs/cli` sets them from the NAPI-RS config.
const ENV_VARS: &[&str] = &[
  "EMNAPI_LINK_DIR",
  "EMNAPI_PACKAGE_DIR",
  "NAPI_EMSCRIPTEN_STACK_SIZE",
  "NAPI_EMSCRIPTEN_ENVIRONMENT",
  "NAPI_EMSCRIPTEN_NODERAWFS",
  "NAPI_EMSCRIPTEN_NODERAWSOCKETS",
  "NAPI_EMSCRIPTEN_NODE_HOST_ENV",
  "NAPI_EMSCRIPTEN_JSPI",
  "NAPI_EMSCRIPTEN_EXNREF",
  "NAPI_EMSCRIPTEN_INITIAL_MEMORY",
  "NAPI_EMSCRIPTEN_MAXIMUM_MEMORY",
  "NAPI_EMSCRIPTEN_OUT_JS",
  "NAPI_EMSCRIPTEN_OUT_JS_PACKAGE",
];

pub(crate) fn setup(stack_size: Option<u32>) {
  for name in ENV_VARS {
    println!("cargo::rerun-if-env-changed={name}");
  }
  let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR is not set"));
  let pkg_name = env::var("CARGO_PKG_NAME").expect("CARGO_PKG_NAME is not set");
  emit_link_args(resolve_stack_size(stack_size), &out_dir, &pkg_name);
  link_emnapi(&out_dir);
}

/// The emcc flags of the addon: output, environment, memory and exports.
fn emit_link_args(stack_size: u32, out_dir: &Path, pkg_name: &str) {
  // Use `rustc-link-arg`, not `rustc-cdylib-link-arg`: Cargo passes the cdylib
  // forms on to dependent crates, so a dependency that also calls `setup()`
  // would add a second copy of every flag, object and `--js-library`.
  //
  // Override rustc's default `-sSIDE_MODULE=2` for cdylib and Cargo's
  // `-o <crate>.wasm` (which would otherwise put emcc in STANDALONE_WASM mode
  // and omit the JS glue).
  println!("cargo:rustc-link-arg=-sSIDE_MODULE=0");
  println!("cargo:rustc-link-arg=-sSTANDALONE_WASM=0");
  let (out_js, is_fallback) = resolve_out_js_path(
    env_var_non_empty("NAPI_EMSCRIPTEN_OUT_JS").as_deref(),
    env_var_non_empty("NAPI_EMSCRIPTEN_OUT_JS_PACKAGE").as_deref(),
    pkg_name,
    out_dir,
  );
  if is_fallback {
    println!(
      "cargo::warning=wasm32-unknown-emscripten output is written to {} (and the .wasm next to it); use `napi build` to get the packaged addon",
      out_js.display()
    );
  }
  println!("cargo:rustc-link-arg=-o");
  println!("cargo:rustc-link-arg={}", out_js.display());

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
  let node_raw_fs = env_flag("NAPI_EMSCRIPTEN_NODERAWFS").unwrap_or(node_only);
  let node_raw_sockets = env_flag("NAPI_EMSCRIPTEN_NODERAWSOCKETS").unwrap_or(node_only);
  let node_host_env = env_flag("NAPI_EMSCRIPTEN_NODE_HOST_ENV").unwrap_or(node_only);

  println!("cargo:rustc-link-arg=-sMODULARIZE=1");
  println!("cargo:rustc-link-arg=-sEXPORT_ES6=1");
  println!("cargo:rustc-link-arg=-sENVIRONMENT={environment}");
  // Disable Emscripten runtime assertions: besides shrinking output, assertions
  // cause Emscripten's shell checks to misdetect runtimes that expose
  // `WorkerGlobalScope` (such as Cloudflare Workers / workerd).
  println!("cargo:rustc-link-arg=-sASSERTIONS=0");
  println!("cargo:rustc-link-arg=-sALLOW_MEMORY_GROWTH=1");
  println!("cargo:rustc-link-arg=-sALLOW_TABLE_GROWTH=1");
  println!("cargo:rustc-link-arg=-sSTACK_SIZE={stack_size}");
  println!("cargo:rustc-link-arg=-sEMIT_PRODUCERS_SECTION=1");

  if let Some(initial_memory) = env_var_non_empty("NAPI_EMSCRIPTEN_INITIAL_MEMORY") {
    println!("cargo:rustc-link-arg=-sINITIAL_MEMORY={initial_memory}");
  }
  if let Some(maximum_memory) = env_var_non_empty("NAPI_EMSCRIPTEN_MAXIMUM_MEMORY") {
    println!("cargo:rustc-link-arg=-sMAXIMUM_MEMORY={maximum_memory}");
  }
  if node_raw_fs {
    println!("cargo:rustc-link-arg=-sNODERAWFS=1");
  }
  if node_raw_sockets {
    println!("cargo:rustc-link-arg=-sNODERAWSOCKETS=1");
  }
  if node_host_env {
    println!("cargo:rustc-link-arg=-sNODE_HOST_ENV=1");
  } else if node_raw_fs {
    // Emscripten implicitly turns on `NODE_HOST_ENV` when `NODERAWFS=1`, so
    // pass `-sNODE_HOST_ENV=0` when the caller explicitly disabled it.
    println!("cargo:rustc-link-arg=-sNODE_HOST_ENV=0");
  }
  if env_flag("NAPI_EMSCRIPTEN_JSPI") == Some(true) {
    println!("cargo:rustc-link-arg=-sJSPI=1");
  }
  // Opt-in translation of legacy EH instructions (including Rust's prebuilt
  // stdlib) to standard `exnref` Wasm exception handling. Off by default to
  // match rustc's prebuilt stdlib and Emscripten's default without forcing a
  // Binaryen pass on debug builds.
  if env_flag("NAPI_EMSCRIPTEN_EXNREF") == Some(true) {
    println!("cargo:rustc-link-arg=-sBINARYEN_EXTRA_PASSES=--translate-to-exnref");
  }

  println!(
    "cargo:rustc-link-arg=-sEXPORTED_RUNTIME_METHODS=[\"emnapiInit\",\"wasmExports\",\"wasmMemory\"]"
  );
  // Keep rustc's own `-sEXPORTED_FUNCTIONS` list (it holds the addon's
  // `#[no_mangle]` exports, the loader's hooks included) and only add what
  // emnapi needs on top.
  for symbol in ["malloc", "free"] {
    println!("cargo:rustc-link-arg=-Wl,--export-if-defined={symbol}");
  }
}

/// Link emnapi: its C archive and its Emscripten JS libraries. Single-threaded
/// builds swap the archive's stub async work and threadsafe functions for the
/// JS implementations.
fn link_emnapi(out_dir: &Path) {
  let Some(emnapi_link_dir) = env_var_non_empty("EMNAPI_LINK_DIR").map(PathBuf::from) else {
    // `cargo check`, clippy and rust-analyzer never link, so they work without emnapi. A link
    // fails in emcc with this message instead.
    let library = out_dir.join("emnapi-link-dir-missing.js");
    fs::write(
      &library,
      failing_js_library(&format!(
        "EMNAPI_LINK_DIR must be set for wasm32-unknown-emscripten. `napi build` sets it; for a plain cargo build, set it to <emnapi>/lib/wasm32-emscripten ({EMNAPI_REQUIREMENT})"
      )),
    )
    .unwrap_or_else(|e| panic!("failed to write {}: {e}", library.display()));
    println!("cargo:rustc-link-arg=--js-library={}", library.display());
    return;
  };
  let dist_dir = find_emnapi_dist_dir(&emnapi_link_dir).unwrap_or_else(|| {
    panic!(
      "library_napi.js not found in {}/../../dist or $EMNAPI_PACKAGE_DIR/dist ({EMNAPI_REQUIREMENT})",
      emnapi_link_dir.display()
    )
  });
  let emnapi_version = read_emnapi_version(&dist_dir);
  for lib_name in EMNAPI_JS_LIBRARIES {
    if !dist_dir.join(lib_name).is_file() {
      panic!(
        "{lib_name} not found in {} (emnapi {emnapi_version}). This looks like emnapi 1.x; {EMNAPI_REQUIREMENT}",
        dist_dir.display()
      );
    }
  }

  // The loaders and the event loop integration are single-threaded.
  let target_features = env::var("CARGO_CFG_TARGET_FEATURE").unwrap_or_default();
  if target_features
    .split(',')
    .any(|feature| feature.trim() == "atomics")
  {
    panic!(
      "wasm32-unknown-emscripten with `target_feature = \"atomics\"` (pthreads) is not supported"
    );
  }

  let st_archive = emnapi_link_dir.join("libemnapi.a");
  let napi_js = dist_dir.join("library_napi.js");
  println!("cargo::rerun-if-changed={}", napi_js.display());

  if !st_archive.is_file() {
    panic!(
      "libemnapi.a not found in EMNAPI_LINK_DIR={} ({EMNAPI_REQUIREMENT})",
      emnapi_link_dir.display()
    );
  }
  println!("cargo::rerun-if-changed={}", st_archive.display());
  let objs = prepare_emnapi_single_thread_objects(&st_archive, out_dir)
    .unwrap_or_else(|e| panic!("Failed to unpack {}: {e}", st_archive.display()));
  for obj in objs {
    println!("cargo:rustc-link-arg={}", obj.display());
  }
  println!("cargo:rustc-link-arg=--js-library={}", napi_js.display());
  for lib_name in ["library_async_work.js", "library_threadsafe_function.js"] {
    let src = dist_dir.join(lib_name);
    println!("cargo::rerun-if-changed={}", src.display());
    let sanitized = prepare_sanitized_js_library(&src, out_dir, lib_name).unwrap_or_else(|e| {
      panic!(
        "Failed to prepare {} from emnapi {emnapi_version}: {e}. napi-build was tested with emnapi 2.0.0-beta.2 to rc.1",
        src.display()
      )
    });
    println!("cargo:rustc-link-arg=--js-library={}", sanitized.display());
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn resolves_out_js_path() {
    let out_dir = Path::new("/t/wasm32-unknown-emscripten/release/build/my-addon/abc/out");
    let cli_out = "/t/wasm32-unknown-emscripten/release/napi-emscripten/my_addon.mjs";
    // Plain cargo build: OUT_DIR, with a warning.
    assert_eq!(
      resolve_out_js_path(None, None, "my-addon", out_dir),
      (out_dir.join("my_addon.mjs"), true)
    );
    // CLI build of this package.
    assert_eq!(
      resolve_out_js_path(Some(cli_out), Some("my-addon"), "my-addon", out_dir),
      (PathBuf::from(cli_out), false)
    );
    assert_eq!(
      resolve_out_js_path(Some(cli_out), None, "my-addon", out_dir),
      (PathBuf::from(cli_out), false)
    );
    // CLI build of another package: a dependency links into its own OUT_DIR.
    assert_eq!(
      resolve_out_js_path(Some(cli_out), Some("my-addon"), "shared-dep", out_dir),
      (out_dir.join("shared_dep.mjs"), false)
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
