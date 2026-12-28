// `error_try_builds` is not really a feature.
// This is used just to make the test files part of the crate so that they can get included by things
// like `cargo fmt` for example, BUT not be part of compilation when running `cargo test`.
#[cfg(feature = "error_try_builds")]
mod build_error_tests;

#[test]
fn run_build_error_tests() {
  let t = trybuild::TestCases::new();
  t.compile_fail("tests/build_error_tests/symbol_for_invalid.rs");
  t.compile_fail("tests/build_error_tests/well_known_symbol_invalid.rs");
  t.compile_fail("tests/build_error_tests/disposable_invalid.rs");
  t.compile_fail("tests/build_error_tests/copy_invalid.rs");
  t.pass("tests/build_error_tests/copy_pass.rs");
  t.compile_fail("tests/build_error_tests/ts_arg_type_*.rs");
  t.compile_fail("tests/build_error_tests/fn_outside_impl_factory.rs");
  t.compile_fail("tests/build_error_tests/assign_js_value_to_class.rs");
  t.compile_fail("tests/build_error_tests/nested_mod.rs");
  t.compile_fail("tests/build_error_tests/mod_invalid_attr.rs");
  t.compile_fail("tests/build_error_tests/namespace_invalid.rs");
  t.pass("tests/build_error_tests/mod_qualified_attrs_pass.rs");
  t.compile_fail("tests/build_error_tests/static_receiver_invalid.rs");
  t.pass("tests/build_error_tests/receiver_lifetime_pass.rs");
}

/// Every `extends_*.rs` fixture is a `#[napi(extends)]` misuse that must not compile.
#[test]
fn inheritance_layout_errors() {
  let t = trybuild::TestCases::new();
  t.compile_fail("tests/build_error_tests/extends_*.rs");
}
