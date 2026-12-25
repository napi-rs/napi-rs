use std::env;

fn main() {
  println!("cargo:rustc-check-cfg=cfg(custom_runtime_wasi_threads)");
  if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("wasi") {
    let target = env::var("TARGET").expect("TARGET must be set by Cargo");
    if target == "wasm32-wasi" || target.ends_with("-threads") {
      println!("cargo:rustc-cfg=custom_runtime_wasi_threads");
    }
  }
  // `napi_build::setup()` owns the whole WASI link configuration (emnapi
  // archive selection, exports, reactor crt). Do not repeat any of it here: a
  // copy drifts from `crates/build/src/wasi.rs`.
  napi_build::setup();
}
