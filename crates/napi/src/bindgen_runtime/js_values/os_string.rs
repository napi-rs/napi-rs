use std::ffi::{CStr, OsStr, OsString};
use std::path::{Path, PathBuf};
use std::ptr;

use crate::{bindgen_prelude::*, sys, well_known_symbol};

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
    // The `href` of a WHATWG URL is handed to `node:url`'s `fileURLToPath` and
    // the result follows the string branch, like `toPathIfFileURL` in `fs`. A
    // URL that is not `file:` reaches `fileURLToPath` too, so Node's own
    // `ERR_INVALID_URL_SCHEME` is the error.
    match unsafe { value_type_of(env, napi_val)? } {
      ValueType::String => unsafe { os_string_from_js_string(env, napi_val) },
      ValueType::Object => {
        if unsafe { is_node_buffer(env, napi_val)? } {
          return unsafe { os_string_from_buffer(env, napi_val) };
        }
        if let Some(url) = unsafe { whatwg_url(env, napi_val)? } {
          let path = unsafe { call_file_url_to_path(env, url.href)? };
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

/// A URL passes only when its `protocol` is `file:`, so `Either<PathBuf, T>`
/// hands an `http:` URL to `T` and `return_if_invalid` returns for it.
/// `from_napi_value` still takes any URL.
unsafe fn validate_path_like(
  env: sys::napi_env,
  napi_val: sys::napi_value,
) -> Result<sys::napi_value> {
  match unsafe { value_type_of(env, napi_val)? } {
    ValueType::String => Ok(ptr::null_mut()),
    ValueType::Object => {
      if unsafe { is_node_buffer(env, napi_val)? } || unsafe { is_file_url(env, napi_val)? } {
        Ok(ptr::null_mut())
      } else {
        Err(invalid_path_arg(ValueType::Object))
      }
    }
    other => Err(invalid_path_arg(other)),
  }
}

/// `check_pending_exception!` for the JavaScript code these helpers run
/// (getters, `instanceof`, `getBuiltinModule`, `fileURLToPath`). Node 22+
/// reports a throw there as `napi_pending_exception`, but Node 20 can report
/// `napi_generic_failure` with the exception still pending. Taking the
/// exception on any failed status gives every Node version the same `Err` and
/// leaves nothing pending, so `Either` can still try its next type. The
/// exception is captured without coercion: no user `toString` runs, and a
/// cyclic `cause` chain is cut instead of overflowing the stack.
unsafe fn check_js_status(
  env: sys::napi_env,
  status: sys::napi_status,
  message: impl FnOnce() -> String,
) -> Result<()> {
  if status == sys::Status::napi_ok {
    return Ok(());
  }
  Err(
    unsafe { take_pending_exception(env)? }
      .unwrap_or_else(|| Error::new(Status::from(status), message())),
  )
}

unsafe fn take_pending_exception(env: sys::napi_env) -> Result<Option<Error>> {
  let mut is_pending = false;
  let pending_status = unsafe { sys::napi_is_exception_pending(env, &mut is_pending) };
  if pending_status != sys::Status::napi_ok || !is_pending {
    return Ok(None);
  }
  let mut exception = ptr::null_mut();
  check_status!(
    unsafe { sys::napi_get_and_clear_last_exception(env, &mut exception) },
    "Failed to take the pending exception"
  )?;
  Ok(Some(Error::from_unknown_without_coercion(unsafe {
    Unknown::from_raw_unchecked(env, exception)
  })))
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
  // `DataView`, …); emnapi's is `ArrayBuffer.isView(v) || Buffer.isBuffer(v)`.
  // Node's `fs` accepts any `Uint8Array`, but this accepts only a Node
  // `Buffer` (what the `PathLike` type names; `instanceof Buffer`, like
  // `Buffer.isBuffer`), so a plain `Uint8Array` still goes to the `Uint8Array`
  // type of `Either<PathBuf, Uint8Array>`.
  let mut global = ptr::null_mut();
  check_status!(
    unsafe { sys::napi_get_global(env, &mut global) },
    "Failed to get JavaScript global"
  )?;
  let buffer_ctor = unsafe { named_property(env, global, c"Buffer")? };
  // Without a global `Buffer` function (a browser WASI host gives emnapi its
  // `Buffer` without a global one, or a script deleted it) no value is a Node
  // `Buffer`, and `instanceof` would throw.
  if unsafe { value_type_of(env, buffer_ctor)? } != ValueType::Function {
    return Ok(false);
  }
  let mut is_instance = false;
  unsafe {
    check_js_status(
      env,
      sys::napi_instanceof(env, napi_val, buffer_ctor, &mut is_instance),
      || "Failed to check Buffer instance".to_owned(),
    )?
  };
  Ok(is_instance)
}

/// The strings read from a WHATWG `URL` object.
struct WhatwgUrl {
  href: sys::napi_value,
  protocol: sys::napi_value,
}

/// Reads a WHATWG `URL`, and returns `None` for anything else.
///
/// The first part is Node's `isURL`: a `URL` has `href` and `protocol`, and
/// leaves the legacy `auth` and `path` properties undefined. A legacy `url.Url`
/// has both. That alone also accepts a plain object, so parsed JSON could pose
/// as a URL. The class string is what JSON cannot carry: it is stored under a
/// symbol, and Web IDL gives it to every `URL`. `instanceof URL` would reject
/// the `URL` of another realm, such as jsdom's in a Jest test.
unsafe fn whatwg_url(env: sys::napi_env, napi_val: sys::napi_value) -> Result<Option<WhatwgUrl>> {
  let href = unsafe { named_property(env, napi_val, c"href")? };
  if !unsafe { is_nonempty_string(env, href)? } {
    return Ok(None);
  }
  let protocol = unsafe { named_property(env, napi_val, c"protocol")? };
  if !unsafe { is_nonempty_string(env, protocol)? } {
    return Ok(None);
  }
  let is_url = unsafe { property_is_undefined(env, napi_val, c"auth")? }
    && unsafe { property_is_undefined(env, napi_val, c"path")? }
    && unsafe { has_url_class_string(env, napi_val)? };
  Ok(is_url.then_some(WhatwgUrl { href, protocol }))
}

/// Whether `Object.prototype.toString` gives `[object URL]` for the object.
unsafe fn has_url_class_string(env: sys::napi_env, napi_val: sys::napi_value) -> Result<bool> {
  let to_string_tag = match well_known_symbol(env, "toStringTag") {
    Ok(symbol) => symbol,
    // A getter on `globalThis.Symbol` may have thrown.
    Err(err) => return Err(unsafe { take_pending_exception(env)? }.unwrap_or(err)),
  };
  let mut tag = ptr::null_mut();
  unsafe {
    check_js_status(
      env,
      sys::napi_get_property(env, napi_val, to_string_tag, &mut tag),
      || "Failed to read property `Symbol.toStringTag`".to_owned(),
    )?
  };
  Ok(
    unsafe { value_type_of(env, tag)? } == ValueType::String
      && unsafe { String::from_napi_value(env, tag)? } == "URL",
  )
}

unsafe fn is_file_url(env: sys::napi_env, napi_val: sys::napi_value) -> Result<bool> {
  match unsafe { whatwg_url(env, napi_val)? } {
    Some(url) => Ok(unsafe { String::from_napi_value(env, url.protocol)? } == "file:"),
    None => Ok(false),
  }
}

unsafe fn named_property(
  env: sys::napi_env,
  napi_val: sys::napi_value,
  name: &CStr,
) -> Result<sys::napi_value> {
  let mut property = ptr::null_mut();
  unsafe {
    check_js_status(
      env,
      sys::napi_get_named_property(env, napi_val, name.as_ptr(), &mut property),
      || format!("Failed to read property `{}`", name.to_string_lossy()),
    )?
  };
  Ok(property)
}

unsafe fn is_nonempty_string(env: sys::napi_env, napi_val: sys::napi_value) -> Result<bool> {
  if unsafe { value_type_of(env, napi_val)? } != ValueType::String {
    return Ok(false);
  }
  let mut len = 0;
  check_status!(
    unsafe { sys::napi_get_value_string_utf8(env, napi_val, ptr::null_mut(), 0, &mut len) },
    "Failed to read string length"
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
  // Windows `OsString` is WTF-16, and libuv decodes a Buffer path as WTF-8, so
  // Node also accepts the bytes of a lone surrogate (`ED A0 80`). Valid UTF-8
  // takes the plain `String` path; only the rest is decoded as WTF-8.
  #[cfg(windows)]
  {
    use std::os::windows::ffi::OsStringExt;

    match String::from_utf8(bytes) {
      Ok(text) => Ok(OsString::from(text)),
      Err(err) => match wide_from_wtf8(err.as_bytes()) {
        Some(wide) => Ok(OsString::from_wide(&wide)),
        None => Err(Error::new(
          Status::InvalidArg,
          "A Buffer path must be valid WTF-8 on Windows".to_owned(),
        )),
      },
    }
  }
  // wasm targets whose `OsString` is UTF-8 only cannot hold a lone surrogate.
  #[cfg(not(any(unix, target_os = "wasi", windows)))]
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

/// Decodes WTF-8 (UTF-8 that may also encode U+D800..U+DFFF) to UTF-16 code
/// units. `None` for an overlong, truncated, or out-of-range sequence.
#[cfg(any(windows, test))]
fn wide_from_wtf8(bytes: &[u8]) -> Option<Vec<u16>> {
  let mut wide = Vec::with_capacity(bytes.len());
  let mut i = 0;
  while i < bytes.len() {
    let lead = bytes[i];
    // Sequence length, and the valid range of the second byte that rules out
    // overlong forms and code points above U+10FFFF.
    let (len, second) = match lead {
      0x00..=0x7F => {
        wide.push(u16::from(lead));
        i += 1;
        continue;
      }
      0xC2..=0xDF => (2, 0x80..=0xBF),
      0xE0 => (3, 0xA0..=0xBF),
      0xE1..=0xEF => (3, 0x80..=0xBF),
      0xF0 => (4, 0x90..=0xBF),
      0xF1..=0xF3 => (4, 0x80..=0xBF),
      0xF4 => (4, 0x80..=0x8F),
      _ => return None,
    };
    let sequence = bytes.get(i..i + len)?;
    if !second.contains(&sequence[1])
      || !sequence[2..]
        .iter()
        .all(|byte| (0x80..=0xBF).contains(byte))
    {
      return None;
    }
    let lead_bits = u32::from(lead) & (0x7F >> len);
    let code_point = sequence[1..]
      .iter()
      .fold(lead_bits, |acc, byte| (acc << 6) | u32::from(byte & 0x3F));
    match u16::try_from(code_point) {
      Ok(unit) => wide.push(unit),
      Err(_) => {
        let offset = code_point - 0x1_0000;
        wide.push(0xD800 | (offset >> 10) as u16);
        wide.push(0xDC00 | (offset & 0x3FF) as u16);
      }
    }
    i += len;
  }
  Some(wide)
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

/// `fs` turns a `file:` URL into a string with `fileURLToPath` before the
/// native call. Reimplementing the Windows drive, UNC, and IDN rules here
/// would drift from Node, so the builtin is called instead.
///
/// It gets the `href` string and parses that itself. Of an object it would
/// trust `hostname` and `pathname`, and a `pathname` that is not a string can
/// keep it in a loop forever.
unsafe fn call_file_url_to_path(
  env: sys::napi_env,
  href: sys::napi_value,
) -> Result<sys::napi_value> {
  let (recv, file_url_to_path) = unsafe { file_url_to_path_function(env)? };
  let mut path = ptr::null_mut();
  unsafe {
    check_js_status(
      env,
      sys::napi_call_function(env, recv, file_url_to_path, 1, &href, &mut path),
      || "Failed to call `fileURLToPath`".to_owned(),
    )?
  };
  Ok(path)
}

/// `fileURLToPath` and the `this` to call it with, from
/// `process.getBuiltinModule('node:url')` (Node.js 20.16+ / 22.3+). Without
/// it the conversion fails with an error and no pending JavaScript exception.
unsafe fn file_url_to_path_function(
  env: sys::napi_env,
) -> Result<(sys::napi_value, sys::napi_value)> {
  let mut global = ptr::null_mut();
  check_status!(
    unsafe { sys::napi_get_global(env, &mut global) },
    "Failed to get JavaScript global"
  )?;
  let process = unsafe { named_property(env, global, c"process")? };
  if unsafe { value_type_of(env, process)? } == ValueType::Object {
    let get_builtin_module = unsafe { named_property(env, process, c"getBuiltinModule")? };
    if unsafe { value_type_of(env, get_builtin_module)? } == ValueType::Function {
      let url_module = unsafe { call_builtin_loader(env, process, get_builtin_module)? };
      let file_url_to_path = unsafe { named_property(env, url_module, c"fileURLToPath")? };
      return Ok((url_module, file_url_to_path));
    }
  }

  Err(Error::new(
    Status::GenericFailure,
    "Converting a file URL to a path needs `process.getBuiltinModule` (Node.js 20.16+ or 22.3+). Pass `url.fileURLToPath(url)` instead.".to_owned(),
  ))
}

unsafe fn call_builtin_loader(
  env: sys::napi_env,
  process: sys::napi_value,
  get_builtin_module: sys::napi_value,
) -> Result<sys::napi_value> {
  let specifier = unsafe { js_string(env, c"node:url")? };
  let mut url_module = ptr::null_mut();
  unsafe {
    check_js_status(
      env,
      sys::napi_call_function(
        env,
        process,
        get_builtin_module,
        1,
        &specifier,
        &mut url_module,
      ),
      || "Failed to load `node:url`".to_owned(),
    )?
  };
  Ok(url_module)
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

#[cfg(test)]
mod tests {
  use super::wide_from_wtf8;

  #[test]
  fn wtf8_matches_utf16_for_valid_utf8() {
    for text in ["", "a/b", "é", "路径", "🦀 crab"] {
      let expected: Vec<u16> = text.encode_utf16().collect();
      assert_eq!(wide_from_wtf8(text.as_bytes()), Some(expected), "{text}");
    }
  }

  #[test]
  fn wtf8_keeps_lone_surrogates() {
    assert_eq!(wide_from_wtf8(&[0xED, 0xA0, 0x80]), Some(vec![0xD800]));
    assert_eq!(
      wide_from_wtf8(&[b'a', 0xED, 0xBF, 0xBF, b'b']),
      Some(vec![0x61, 0xDFFF, 0x62])
    );
  }

  #[test]
  fn wtf8_rejects_invalid_sequences() {
    for bytes in [
      &[0xFF][..],
      &[0x80],
      &[0xC0, 0x80],
      &[0xE0, 0x80, 0x80],
      &[0xF0, 0x80, 0x80, 0x80],
      &[0xF4, 0x90, 0x80, 0x80],
      &[0xED, 0xA0],
      &[0xE1, 0x41, 0x80],
    ] {
      assert_eq!(wide_from_wtf8(bytes), None, "{bytes:02X?}");
    }
  }
}
