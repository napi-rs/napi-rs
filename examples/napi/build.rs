fn main() {
  println!("cargo::rustc-check-cfg=cfg(tokio_unstable)");
  println!("cargo::rustc-check-cfg=cfg(napi_unstable_emscripten_tokio)");

  use napi_build::setup;

  setup();
}
