use std::ffi::{CStr, OsStr, OsString};
use std::path::{Path, PathBuf};
use std::ptr;

use crate::{bindgen_prelude::*, check_pending_exception, sys};

impl TypeName for OsString {
  fn type_name() -> &'static str {
    "OsString"
  }

  fn value_type() -> ValueType {
    ValueType::String
  }
}

impl ValidateNapiValue for OsString {
  unsafe fn validate(env: sys::napi_env, napi_val: sys::napi_value) -> Result<sys::napi_value> {
    unsafe { validate_path_like(env, napi_val) }
  }
}

impl ToNapiValue for &OsString {
  unsafe fn to_napi_value(env: sys::napi_env, val: Self) -> Result<sys::napi_value> {
    unsafe { ToNapiValue::to_napi_value(env, val.as_os_str()) }
  }
}

impl ToNapiValue for &mut OsString {
  unsafe fn to_napi_value(env: sys::napi_env, val: Self) -> Result<sys::napi_value> {
    unsafe { ToNapiValue::to_napi_value(env, val.as_os_str()) }
  }
}

impl ToNapiValue for OsString {
  unsafe fn to_napi_value(env: sys::napi_env, val: Self) -> Result<sys::napi_value> {
    unsafe { ToNapiValue::to_napi_value(env, val.as_os_str()) }
  }
}

impl FromNapiValue for OsString {
  unsafe fn from_napi_value(env: sys::napi_env, napi_val: sys::napi_value) -> Result<Self> {
    // `string | Buffer | URL`, the same three inputs Node's `PathLike` names.
    // A WHATWG `file:` URL is handed to `node:url`'s `fileURLToPath` and then
    // follows the string branch, which is what `fs` does in `toPathIfFileURL`.
    match unsafe { value_type_of(env, napi_val)? } {
      ValueType::String => unsafe { os_string_from_js_string(env, napi_val) },
      ValueType::Object => {
        if unsafe { is_node_buffer(env, napi_val)? } {
          return unsafe { os_string_from_buffer(env, napi_val) };
        }
        if unsafe { is_whatwg_url(env, napi_val)? } {
          let path = unsafe { call_file_url_to_path(env, napi_val)? };
          return unsafe { os_string_from_js_string(env, path) };
        }
        Err(invalid_path_arg(ValueType::Object))
      }
      other => Err(invalid_path_arg(other)),
    }
  }
}

impl ToNapiValue for &OsStr {
  unsafe fn to_napi_value(env: sys::napi_env, val: Self) -> Result<sys::napi_value> {
    // On Windows encode the value as UTF-16 and reuse `Utf16String` so unpaired
    // surrogates stored in the `OsStr` survive the conversion to a JavaScript
    // string.
    #[cfg(windows)]
    {
      use std::os::windows::ffi::OsStrExt;

      let utf16 = Utf16String::from(val.encode_wide().collect::<Vec<u16>>());
      unsafe { ToNapiValue::to_napi_value(env, utf16) }
    }
    // On other platforms an `OsStr` is an arbitrary byte sequence. If it is not
    // valid UTF-8 it cannot be represented as a JavaScript string, so we fail
    // losslessly instead of silently replacing bytes.
    #[cfg(not(windows))]
    {
      match val.to_str() {
        Some(s) => unsafe { ToNapiValue::to_napi_value(env, s) },
        None => Err(Error::from_reason(
          "Non-Unicode OsStr/Path cannot be represented as JavaScript string",
        )),
      }
    }
  }
}

impl TypeName for PathBuf {
  fn type_name() -> &'static str {
    "PathBuf"
  }

  fn value_type() -> ValueType {
    ValueType::String
  }
}

impl ValidateNapiValue for PathBuf {
  unsafe fn validate(env: sys::napi_env, napi_val: sys::napi_value) -> Result<sys::napi_value> {
    unsafe { validate_path_like(env, napi_val) }
  }
}

impl ToNapiValue for &PathBuf {
  unsafe fn to_napi_value(env: sys::napi_env, val: Self) -> Result<sys::napi_value> {
    unsafe { ToNapiValue::to_napi_value(env, val.as_path()) }
  }
}

impl ToNapiValue for &mut PathBuf {
  unsafe fn to_napi_value(env: sys::napi_env, val: Self) -> Result<sys::napi_value> {
    unsafe { ToNapiValue::to_napi_value(env, val.as_path()) }
  }
}

impl ToNapiValue for PathBuf {
  unsafe fn to_napi_value(env: sys::napi_env, val: Self) -> Result<sys::napi_value> {
    unsafe { ToNapiValue::to_napi_value(env, val.as_path()) }
  }
}

impl FromNapiValue for PathBuf {
  unsafe fn from_napi_value(env: sys::napi_env, napi_val: sys::napi_value) -> Result<Self> {
    let os_string = unsafe { OsString::from_napi_value(env, napi_val)? };
    Ok(PathBuf::from(os_string))
  }
}

impl ToNapiValue for &Path {
  unsafe fn to_napi_value(env: sys::napi_env, val: Self) -> Result<sys::napi_value> {
    unsafe { ToNapiValue::to_napi_value(env, val.as_os_str()) }
  }
}

fn invalid_path_arg(received: ValueType) -> Error {
  Error::new(
    Status::InvalidArg,
    format!("Expect value to be string, Buffer, or URL, but received {received}"),
  )
}

unsafe fn validate_path_like(
  env: sys::napi_env,
  napi_val: sys::napi_value,
) -> Result<sys::napi_value> {
  match unsafe { value_type_of(env, napi_val)? } {
    ValueType::String => Ok(ptr::null_mut()),
    ValueType::Object => {
      if unsafe { is_node_buffer(env, napi_val)? } || unsafe { is_whatwg_url(env, napi_val)? } {
        Ok(ptr::null_mut())
      } else {
        Err(invalid_path_arg(ValueType::Object))
      }
    }
    other => Err(invalid_path_arg(other)),
  }
}

unsafe fn value_type_of(env: sys::napi_env, napi_val: sys::napi_value) -> Result<ValueType> {
  let mut value_type = 0;
  check_status!(
    unsafe { sys::napi_typeof(env, napi_val, &mut value_type) },
    "Failed to detect napi value type"
  )?;
  Ok(ValueType::from(value_type))
}

unsafe fn is_node_buffer(env: sys::napi_env, napi_val: sys::napi_value) -> Result<bool> {
  let mut is_buffer = false;
  check_status!(
    unsafe { sys::napi_is_buffer(env, napi_val, &mut is_buffer) },
    "Failed to validate napi buffer"
  )?;
  if !is_buffer {
    return Ok(false);
  }
  // `napi_is_buffer` is true for every `ArrayBufferView` (`Uint8Array`,
  // `DataView`, …). Node's `PathLike` is only `node::Buffer`, the same check
  // as `Buffer.isBuffer` (`instanceof Buffer`).
  let mut global = ptr::null_mut();
  check_status!(
    unsafe { sys::napi_get_global(env, &mut global) },
    "Failed to get JavaScript global"
  )?;
  let buffer_ctor = unsafe { named_property(env, global, c"Buffer")? };
  let mut is_instance = false;
  check_pending_exception!(
    env,
    unsafe { sys::napi_instanceof(env, napi_val, buffer_ctor, &mut is_instance) },
    "Failed to check Buffer instance"
  )?;
  Ok(is_instance)
}

/// Node's `isURL`: a WHATWG `URL` has `href` and `protocol`, and leaves the
/// legacy `auth` and `path` properties undefined. A legacy `url.Url` has both.
unsafe fn is_whatwg_url(env: sys::napi_env, napi_val: sys::napi_value) -> Result<bool> {
  Ok(
    unsafe { string_property_is_nonempty(env, napi_val, c"href")? }
      && unsafe { string_property_is_nonempty(env, napi_val, c"protocol")? }
      && unsafe { property_is_undefined(env, napi_val, c"auth")? }
      && unsafe { property_is_undefined(env, napi_val, c"path")? },
  )
}

unsafe fn named_property(
  env: sys::napi_env,
  napi_val: sys::napi_value,
  name: &CStr,
) -> Result<sys::napi_value> {
  let mut property = ptr::null_mut();
  check_pending_exception!(
    env,
    unsafe { sys::napi_get_named_property(env, napi_val, name.as_ptr(), &mut property) },
    "Failed to read property `{}`",
    name.to_string_lossy()
  )?;
  Ok(property)
}

unsafe fn string_property_is_nonempty(
  env: sys::napi_env,
  napi_val: sys::napi_value,
  name: &CStr,
) -> Result<bool> {
  let property = unsafe { named_property(env, napi_val, name)? };
  if unsafe { value_type_of(env, property)? } != ValueType::String {
    return Ok(false);
  }
  let mut len = 0;
  check_status!(
    unsafe { sys::napi_get_value_string_utf8(env, property, ptr::null_mut(), 0, &mut len) },
    "Failed to read string property length"
  )?;
  Ok(len > 0)
}

unsafe fn property_is_undefined(
  env: sys::napi_env,
  napi_val: sys::napi_value,
  name: &CStr,
) -> Result<bool> {
  let property = unsafe { named_property(env, napi_val, name)? };
  Ok(unsafe { value_type_of(env, property)? } == ValueType::Undefined)
}

unsafe fn os_string_from_js_string(
  env: sys::napi_env,
  napi_val: sys::napi_value,
) -> Result<OsString> {
  // On Windows an `OsString` is WTF-8 encoded and can hold unpaired surrogates,
  // so we read the value as UTF-16 and build the `OsString` losslessly via
  // `OsStringExt::from_wide`. Routing through `String` would force N-API's
  // UTF-8 conversion and replace unpaired surrogates with U+FFFD before Rust
  // ever sees them.
  #[cfg(windows)]
  {
    use std::os::windows::ffi::OsStringExt;

    let utf16 = unsafe { Utf16String::from_napi_value(env, napi_val)? };
    Ok(OsString::from_wide(&utf16))
  }
  // On Unix an `OsString` is an arbitrary byte sequence (not required to be
  // valid UTF-8). We still read the value via the UTF-8 getter because a JS
  // string has no faithful byte representation otherwise: well-formed input is
  // converted losslessly, and the only lossy case (unpaired surrogates) has no
  // standard representation as a Unix path anyway (replaced with U+FFFD).
  #[cfg(not(windows))]
  {
    let s = unsafe { String::from_napi_value(env, napi_val)? };
    Ok(OsString::from(s))
  }
}

/// Copy the `node::Buffer` bytes. `napi_get_buffer_info` already points at the
/// start of a `subarray`, so the prefix before the view is not included.
/// `Buffer::from_napi_value` is not used: it creates a `napi_ref`.
unsafe fn os_string_from_buffer(env: sys::napi_env, napi_val: sys::napi_value) -> Result<OsString> {
  let mut buf = ptr::null_mut();
  let mut len = 0usize;
  check_status!(
    unsafe { sys::napi_get_buffer_info(env, napi_val, &mut buf, &mut len) },
    "Failed to get Buffer pointer and length"
  )?;
  let data = super::arraybuffer::view_data_ptr::<u8>(buf, len, "Buffer")?;
  let bytes = if len == 0 {
    Vec::new()
  } else {
    // SAFETY: `view_data_ptr` rejected a null pointer for a non-empty buffer,
    // and `len` is the byte length Node-API reported for this view.
    unsafe { std::slice::from_raw_parts(data.as_ptr(), len) }.to_vec()
  };
  os_string_from_path_bytes(bytes)
}

fn os_string_from_path_bytes(bytes: Vec<u8>) -> Result<OsString> {
  // Unix and WASI paths are opaque bytes. A buffer is how a caller names a
  // file whose bytes are not UTF-8.
  #[cfg(any(unix, target_os = "wasi"))]
  {
    os_string_from_raw_bytes(bytes)
  }
  // Windows `OsString` is WTF-16, and Node decodes a buffer path as UTF-8
  // (`MultiByteToWideChar(CP_UTF8)`). wasm targets whose `OsString` is UTF-8
  // only follow the same rule. Invalid UTF-8 is an error on both.
  #[cfg(not(any(unix, target_os = "wasi")))]
  {
    match String::from_utf8(bytes) {
      Ok(text) => Ok(OsString::from(text)),
      Err(_) => Err(Error::new(
        Status::InvalidArg,
        "A Buffer path must be valid UTF-8 on this platform".to_owned(),
      )),
    }
  }
}

#[cfg(unix)]
fn os_string_from_raw_bytes(bytes: Vec<u8>) -> Result<OsString> {
  use std::os::unix::ffi::OsStringExt;
  Ok(OsString::from_vec(bytes))
}

#[cfg(target_os = "wasi")]
fn os_string_from_raw_bytes(bytes: Vec<u8>) -> Result<OsString> {
  use std::os::wasi::ffi::OsStringExt;
  Ok(OsString::from_vec(bytes))
}

/// Name the generated loader publishes `require('url').fileURLToPath` under
/// when `process.getBuiltinModule` is missing (Node 18 and Node 20 before
/// 20.16). The function itself stays Node's `fileURLToPath`.
const FILE_URL_TO_PATH_SYMBOL: &CStr = c"napi-rs.PathLike.fileURLToPath";

/// `fs` turns a `file:` URL into a string with `fileURLToPath` before the
/// native call. Reimplementing the Windows drive, UNC, and IDN rules here
/// would drift from Node, so the builtin is called instead.
unsafe fn call_file_url_to_path(
  env: sys::napi_env,
  napi_val: sys::napi_value,
) -> Result<sys::napi_value> {
  let (recv, file_url_to_path) = unsafe { file_url_to_path_function(env)? };
  let mut path = ptr::null_mut();
  check_pending_exception!(
    env,
    unsafe { sys::napi_call_function(env, recv, file_url_to_path, 1, &napi_val, &mut path) },
    "Failed to call `fileURLToPath`"
  )?;
  Ok(path)
}

/// `fileURLToPath` and the `this` to call it with.
///
/// `process.getBuiltinModule('node:url')` is Node 20.16+ / 22.3+. Older
/// Node still has the same function on `require('url')`: the generated
/// loader stores it on `globalThis[Symbol.for(...)]`, and a CommonJS entry
/// can reach it through `process.mainModule.require`.
unsafe fn file_url_to_path_function(
  env: sys::napi_env,
) -> Result<(sys::napi_value, sys::napi_value)> {
  let mut global = ptr::null_mut();
  check_status!(
    unsafe { sys::napi_get_global(env, &mut global) },
    "Failed to get JavaScript global"
  )?;
  let process = unsafe { named_property(env, global, c"process")? };
  let get_builtin_module = unsafe { named_property(env, process, c"getBuiltinModule")? };
  if unsafe { value_type_of(env, get_builtin_module)? } == ValueType::Function {
    let url_module = unsafe { call_builtin_loader(env, process, get_builtin_module)? };
    let file_url_to_path = unsafe { named_property(env, url_module, c"fileURLToPath")? };
    return Ok((url_module, file_url_to_path));
  }

  if let Some(file_url_to_path) = unsafe { published_file_url_to_path(env, global)? } {
    let mut undefined = ptr::null_mut();
    check_status!(
      unsafe { sys::napi_get_undefined(env, &mut undefined) },
      "Failed to get undefined"
    )?;
    return Ok((undefined, file_url_to_path));
  }

  if let Some((recv, require_fn)) = unsafe { commonjs_require(env, global, process)? } {
    let url_module = unsafe { call_with_string(env, recv, require_fn, c"node:url")? };
    let file_url_to_path = unsafe { named_property(env, url_module, c"fileURLToPath")? };
    return Ok((url_module, file_url_to_path));
  }

  Err(Error::new(
    Status::GenericFailure,
    "Failed to load `node:url` to convert a file URL path".to_owned(),
  ))
}

unsafe fn call_builtin_loader(
  env: sys::napi_env,
  process: sys::napi_value,
  get_builtin_module: sys::napi_value,
) -> Result<sys::napi_value> {
  let specifier = unsafe { js_string(env, c"node:url")? };
  let mut url_module = ptr::null_mut();
  check_pending_exception!(
    env,
    unsafe {
      sys::napi_call_function(
        env,
        process,
        get_builtin_module,
        1,
        &specifier,
        &mut url_module,
      )
    },
    "Failed to load `node:url`"
  )?;
  Ok(url_module)
}

unsafe fn published_file_url_to_path(
  env: sys::napi_env,
  global: sys::napi_value,
) -> Result<Option<sys::napi_value>> {
  let symbol_ctor = unsafe { named_property(env, global, c"Symbol")? };
  if unsafe { value_type_of(env, symbol_ctor)? } != ValueType::Function {
    return Ok(None);
  }
  let symbol_for = unsafe { named_property(env, symbol_ctor, c"for")? };
  if unsafe { value_type_of(env, symbol_for)? } != ValueType::Function {
    return Ok(None);
  }
  let key = unsafe { js_string(env, FILE_URL_TO_PATH_SYMBOL)? };
  let mut symbol = ptr::null_mut();
  check_pending_exception!(
    env,
    unsafe { sys::napi_call_function(env, symbol_ctor, symbol_for, 1, &key, &mut symbol) },
    "Failed to read fileURLToPath symbol"
  )?;
  let mut converter = ptr::null_mut();
  check_status!(
    unsafe { sys::napi_get_property(env, global, symbol, &mut converter) },
    "Failed to read published fileURLToPath"
  )?;
  if unsafe { value_type_of(env, converter)? } == ValueType::Function {
    Ok(Some(converter))
  } else {
    Ok(None)
  }
}

/// `require` from the CommonJS entry, then a global `require` a host installed.
unsafe fn commonjs_require(
  env: sys::napi_env,
  global: sys::napi_value,
  process: sys::napi_value,
) -> Result<Option<(sys::napi_value, sys::napi_value)>> {
  let main_module = unsafe { named_property(env, process, c"mainModule")? };
  if unsafe { value_type_of(env, main_module)? } == ValueType::Object {
    let require_fn = unsafe { named_property(env, main_module, c"require")? };
    if unsafe { value_type_of(env, require_fn)? } == ValueType::Function {
      return Ok(Some((main_module, require_fn)));
    }
  }
  let global_require = unsafe { named_property(env, global, c"require")? };
  if unsafe { value_type_of(env, global_require)? } == ValueType::Function {
    let mut undefined = ptr::null_mut();
    check_status!(
      unsafe { sys::napi_get_undefined(env, &mut undefined) },
      "Failed to get undefined"
    )?;
    return Ok(Some((undefined, global_require)));
  }
  Ok(None)
}

unsafe fn call_with_string(
  env: sys::napi_env,
  recv: sys::napi_value,
  func: sys::napi_value,
  text: &CStr,
) -> Result<sys::napi_value> {
  let arg = unsafe { js_string(env, text)? };
  let mut result = ptr::null_mut();
  check_pending_exception!(
    env,
    unsafe { sys::napi_call_function(env, recv, func, 1, &arg, &mut result) },
    "Failed to load `node:url`"
  )?;
  Ok(result)
}

unsafe fn js_string(env: sys::napi_env, text: &CStr) -> Result<sys::napi_value> {
  let mut value = ptr::null_mut();
  check_status!(
    unsafe {
      sys::napi_create_string_utf8(env, text.as_ptr().cast(), NAPI_AUTO_LENGTH, &mut value)
    },
    "Failed to create string"
  )?;
  Ok(value)
}
