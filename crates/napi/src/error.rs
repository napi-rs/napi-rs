use std::convert::{From, TryFrom};
use std::error;
use std::ffi::CStr;
use std::fmt;
#[cfg(feature = "serde-json")]
use std::fmt::Display;
use std::os::raw::c_void;
use std::ptr;

#[cfg(feature = "serde-json")]
use serde::{de, ser};
#[cfg(feature = "serde-json")]
use serde_json::Error as SerdeJSONError;

#[cfg(target_family = "wasm")]
use crate::bindgen_runtime::JsObjectValue;
use crate::{
  bindgen_runtime::ToNapiValue, check_pending_exception, sys, JsValue, Status, Unknown, ValueType,
};

mod capture;
mod js_error;
mod macros;
mod reference;

#[cfg(not(feature = "noop"))]
pub(crate) use capture::cache_reflect_intrinsics_for_env;
pub(crate) use capture::is_eval_error_without_get;
use capture::{error_without_coercion, MAX_CAUSE_DEPTH};
pub(crate) use js_error::is_js_error;
#[cfg(feature = "napi9")]
pub use js_error::JsSyntaxError;
pub use js_error::{JsError, JsRangeError, JsTypeError};
pub(crate) use reference::ErrorRef;

pub type Result<T, S = Status> = std::result::Result<T, Error<S>>;

/// Represent `JsError`.
/// Return this Error in `js_function`, **napi-rs** will throw it as `JsError` for you.
/// If you want throw it as `TypeError` or `RangeError`, you can use `JsTypeError/JsRangeError::from(Error).throw_into(env)`
pub struct Error<S: AsRef<str> = Status> {
  pub status: S,
  pub reason: String,
  pub cause: Option<Box<Error>>,
  // A JS-exception-derived `Error` (`From<Unknown>`, or a ThreadsafeFunction
  // JS-throw) owns a `napi_ref` to the original JS error object, kept behind a
  // shared, reference-counted [`ErrorRef`]. `try_clone` clones this `Arc` — an
  // atomic bump with no napi FFI — so siblings can be sent across threads while
  // the single underlying `napi_ref` is released exactly once, by the last
  // `Arc`, on (or routed to) the owning JS thread. `None` for errors that hold
  // no JS reference (Rust-constructed, or a WASM error built from a JS value).
  pub(crate) maybe_ref: Option<std::sync::Arc<ErrorRef>>,
}

impl<S: AsRef<str>> Error<S> {
  pub fn set_cause(&mut self, cause: Error) {
    self.cause = Some(Box::new(cause));
  }
}

impl<S: AsRef<str>> std::fmt::Debug for Error<S> {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    write!(
      f,
      "Error {{ status: {:?}, reason: {:?} }}",
      self.status.as_ref(),
      self.reason
    )
  }
}

impl<S: AsRef<str>> ToNapiValue for Error<S> {
  unsafe fn to_napi_value(env: sys::napi_env, val: Self) -> Result<sys::napi_value> {
    if let Some(value) = unsafe { val.referenced_value(env) } {
      // Reuse the original JS error object (keeps its subclass, stack, and own
      // properties). The shared `napi_ref` is released when `val`'s `Arc` drops.
      Ok(value)
    } else {
      // No JS reference, or converting off the owning thread: rebuild a fresh
      // error from `status`/`reason`/`cause`.
      Ok(unsafe { JsError::from(val).into_value(env) })
    }
  }
}

unsafe impl<S> Send for Error<S> where S: Send + AsRef<str> {}
unsafe impl<S> Sync for Error<S> where S: Sync + AsRef<str> {}

impl<S: AsRef<str> + std::fmt::Debug> error::Error for Error<S> {}

impl<S: AsRef<str>> From<std::convert::Infallible> for Error<S> {
  fn from(_: std::convert::Infallible) -> Self {
    unreachable!()
  }
}

#[cfg(feature = "serde-json")]
impl ser::Error for Error {
  fn custom<T: Display>(msg: T) -> Self {
    Error::new(Status::InvalidArg, msg.to_string())
  }
}

#[cfg(feature = "serde-json")]
impl de::Error for Error {
  fn custom<T: Display>(msg: T) -> Self {
    Error::new(Status::InvalidArg, msg.to_string())
  }
}

#[cfg(feature = "serde-json")]
impl From<SerdeJSONError> for Error {
  fn from(value: SerdeJSONError) -> Self {
    Error::new(Status::InvalidArg, format!("{value}"))
  }
}

#[cfg(not(target_family = "wasm"))]
impl From<Unknown<'_>> for Error {
  fn from(value: Unknown) -> Self {
    let mut result = std::ptr::null_mut();
    let status = unsafe { sys::napi_create_reference(value.0.env, value.0.value, 1, &mut result) };
    if status != sys::Status::napi_ok {
      return Error::new(
        Status::from(status),
        "Create Error reference failed".to_owned(),
      );
    }
    let maybe_env = value.0.env;
    let maybe_error_message = value
      .coerce_to_string()
      .and_then(|a| a.into_utf8().and_then(|a| a.into_owned()));
    let maybe_cause = extract_error_cause(value).unwrap_or(None);

    if let Ok(error_message) = maybe_error_message {
      return Self {
        status: Status::GenericFailure,
        reason: error_message,
        cause: maybe_cause,
        maybe_ref: Some(std::sync::Arc::new(ErrorRef::new(result, maybe_env))),
      };
    }

    Self {
      status: Status::GenericFailure,
      reason: "".to_string(),
      cause: maybe_cause,
      maybe_ref: Some(std::sync::Arc::new(ErrorRef::new(result, maybe_env))),
    }
  }
}

#[cfg(target_family = "wasm")]
impl From<Unknown<'_>> for Error {
  fn from(value: Unknown) -> Self {
    let value_type = value.get_type();

    let maybe_error_message;

    if let Ok(vt) = value_type {
      if vt == ValueType::Object {
        maybe_error_message = value
          .coerce_to_object()
          .and_then(|obj| obj.get_named_property::<Unknown>("message"))
          .and_then(|message| {
            message
              .coerce_to_string()
              .and_then(|message| message.into_utf8().and_then(|message| message.into_owned()))
          });
      } else {
        maybe_error_message = value
          .coerce_to_string()
          .and_then(|a| a.into_utf8().and_then(|a| a.into_owned()));
      }
    } else {
      maybe_error_message = value
        .coerce_to_string()
        .and_then(|a| a.into_utf8().and_then(|a| a.into_owned()));
    };

    let maybe_cause = extract_error_cause(value).unwrap_or(None);

    if let Ok(error_message) = maybe_error_message {
      return Self {
        status: Status::GenericFailure,
        reason: error_message,
        cause: maybe_cause,
        maybe_ref: None,
      };
    }

    Self {
      status: Status::GenericFailure,
      reason: "".to_string(),
      cause: maybe_cause,
      maybe_ref: None,
    }
  }
}

impl Error {
  /// Captures an arbitrary JavaScript value as an `Error` without coercing it.
  ///
  /// JavaScript allows *any* value to be thrown or used to reject a promise, but
  /// [`From<Unknown>`] assumes an object: it calls `napi_create_reference` on the
  /// value and then `napi_coerce_to_string` on it. Both are wrong for a value
  /// that is not an object:
  ///
  /// * `napi_create_reference` rejects primitives with `napi_invalid_arg` on
  ///   Node-API < 10, so `Promise.reject('boom')` observed from Rust collapses to
  ///   `Error { InvalidArg, "Create Error reference failed" }` and the thrown
  ///   value is lost.
  /// * `napi_coerce_to_string` invokes `toString`/`Symbol.toPrimitive`, i.e.
  ///   arbitrary user code, while unwinding an error — which can throw again and
  ///   leave a second exception pending.
  ///
  /// This constructor does neither. The value is retained behind a private
  /// holder object, which `napi_create_reference` accepts for every value type,
  /// so converting the `Error` back with [`ToNapiValue`] reproduces the original
  /// value *identically* — same object identity, same primitive, no `Error`
  /// wrapper synthesized around it.
  ///
  /// [`Error::reason`] and [`Error::cause`] are filled in only from data that is
  /// readable **without running JavaScript**: a string primitive is copied
  /// verbatim, and a value `napi_is_error` accepts has its `message` and `cause`
  /// read as *data properties*. Every other value (a plain object, a number,
  /// `null`) yields an empty reason and relies on the retained value to carry the
  /// information back to JavaScript.
  ///
  /// `message` and `cause` are not read with `napi_get_named_property`, which is
  /// an ordinary `[[Get]]` and would run a `get message()` accessor. Node-API has
  /// no descriptor read — there is no `napi_get_own_property_descriptor` through
  /// Node-API 10 — so the lookup goes through `Reflect.getOwnPropertyDescriptor`,
  /// walking the prototype chain with `napi_get_prototype`. A **data** descriptor
  /// contributes its `value`; an **accessor** descriptor stops the walk and is
  /// never invoked, leaving the reason empty (or the cause absent). Reading
  /// `.value` off the returned descriptor is safe: it is a fresh ordinary object
  /// the specification just created.
  ///
  /// Two honest caveats:
  ///
  /// * A [`Proxy`] still runs its `getOwnPropertyDescriptor` and `getPrototypeOf`
  ///   traps. There is no way to interrogate a proxy without waking it up. (In
  ///   practice `napi_is_error` returns `false` for a proxy over an `Error`, so
  ///   this path is usually not even entered.)
  /// * `Reflect.getOwnPropertyDescriptor` is resolved **once per env, at module
  ///   registration**, and kept behind a `napi_ref` for that env's lifetime.
  ///   Reading `Reflect` off the global object is itself an ordinary `[[Get]]` —
  ///   `globalThis.Reflect` is configurable, so user code can redefine it as an
  ///   accessor — and a per-capture read would run that accessor *while an error
  ///   is unwinding*: arbitrary user code, possibly reentering the addon, with
  ///   side effects no cleared exception can undo. Resolving at registration
  ///   moves the one unavoidable `[[Get]]` to a defined moment (the `require()`
  ///   of the addon) and makes capture immune to later patching. The trade-off
  ///   is deliberate: a `Reflect` patched *after* load is ignored by capture
  ///   rather than observed on the next call. An env whose registration found
  ///   `Reflect` missing, not an object, or without a callable
  ///   `getOwnPropertyDescriptor` — like an env that never registered this
  ///   addon — degrades to an empty reason and absent cause; the retained value
  ///   is unaffected. Capture never falls back to a `[[Get]]`, on the global or
  ///   on `message`. The pair registration finds is trusted the way the addon's
  ///   own exports are trusted: code that ran *before* the addon loaded can have
  ///   replaced it, and Node-API offers no way to tell (no descriptor-read
  ///   primitive, no fresh realm, no pristine reference to compare against) —
  ///   nor any way to defend, since a pre-load adversary can just as well wrap
  ///   the addon's exports themselves. Registration does, however, put the
  ///   candidate through a behavioral sanity probe against an object of known,
  ///   non-interposable shape; a candidate that misreports it — a broken shim, a
  ///   crude interposer — is dropped at that defined moment and the env degrades
  ///   to an empty reason and absent cause permanently, instead of the impostor
  ///   running during every capture.
  ///
  /// Every failure along the way is swallowed with its pending exception cleared,
  /// so a hostile value cannot poison the environment or become the reported
  /// error.
  ///
  /// [`Proxy`]: https://developer.mozilla.org/en-US/docs/Web/JavaScript/Reference/Global_Objects/Proxy
  ///
  /// Identity is reproduced only when the `Error` is converted back on the env
  /// and thread that captured it, which is where JavaScript can observe it
  /// anyway. Converted anywhere else — the `Error` was moved to a worker, or the
  /// owning env is gone — a fresh error is built from [`Error::reason`] instead,
  /// because a `napi_ref` cannot be resolved outside its own env.
  ///
  /// Identity also depends on the conversion used. The [`ToNapiValue`] impls —
  /// for `Error` itself and for `JsError`/`JsTypeError`/`JsRangeError` — hand the
  /// retained value back untouched, which is what the settlement paths (promise
  /// rejection, `AsyncGenerator.throw()`, a throw out of a ThreadsafeFunction
  /// callback) rely on. Only the two APIs that *construct* an error object gate
  /// reuse on `napi_is_error` and otherwise synthesize one from
  /// [`Error::reason`]: `JsError::into_value` (the synchronous throw path) and
  /// [`Env::create_error`]. So a retained non-`Error` survives a rejection and a
  /// `JsTypeError` return value, but not a `create_error`.
  ///
  /// When there is nothing to reuse, the synthesized error keeps the constructor
  /// its wrapper names: a `JsTypeError` becomes a `TypeError`, a `JsRangeError` a
  /// `RangeError`.
  ///
  /// [`Env::create_error`]: crate::Env::create_error
  ///
  /// The `cause` chain is captured the same way, up to eight links.
  /// The retained value carries its own `cause` back to JavaScript, but the
  /// fallback path — off-thread, or a foreign env, exactly where the retained
  /// value is gone — has nothing but this chain to rebuild from, and
  /// `JsError::into_value` does set `cause` on the error it synthesizes. The
  /// depth limit is what keeps a cyclic chain (`a.cause = b; b.cause = a`) from
  /// recursing forever; [`From<Unknown>`] overflows the stack on exactly that
  /// input.
  ///
  /// Use it wherever JavaScript decides the value and its identity must survive
  /// the round trip: `Promise` rejection handlers, `AsyncGenerator.throw()` and
  /// a throw out of a ThreadsafeFunction callback all do. Prefer
  /// [`From<Unknown>`] when the value is known to be an `Error` and a
  /// human-readable rendering (including the stack trace) matters more than
  /// exact identity.
  pub fn from_unknown_without_coercion(value: Unknown<'_>) -> Self {
    error_without_coercion(value, MAX_CAUSE_DEPTH)
  }
}

#[cfg(feature = "anyhow")]
impl From<anyhow::Error> for Error {
  fn from(value: anyhow::Error) -> Self {
    let mut chain = value.chain();

    let mut error = Error::new(Status::GenericFailure, chain.next().unwrap().to_string());

    let mut current = &mut error;

    for cause in chain {
      current.cause = Some(Box::new(Error::new(
        Status::GenericFailure,
        cause.to_string(),
      )));
      current = current.cause.as_deref_mut().unwrap();
    }

    error
  }
}

impl<S: AsRef<str> + std::fmt::Debug> fmt::Display for Error<S> {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    if !self.reason.is_empty() {
      write!(f, "{:?}, {}", self.status, self.reason)
    } else {
      write!(f, "{:?}", self.status)
    }
  }
}

impl<S: AsRef<str>> Error<S> {
  pub fn new<R: ToString>(status: S, reason: R) -> Self {
    Error {
      status,
      reason: reason.to_string(),
      cause: None,
      maybe_ref: None,
    }
  }

  pub fn from_status(status: S) -> Self {
    Error {
      status,
      reason: "".to_owned(),
      cause: None,
      maybe_ref: None,
    }
  }
}

impl<S: AsRef<str> + Clone> Error<S> {
  /// Builds a copy carrying only the thread-safe data: `status`, `reason`, and a
  /// recursively reference-less `cause` chain. It owns no [`ErrorRef`] (`maybe_ref`
  /// is `None`), so it is safe to create and drop on any thread because it reads
  /// only owned Rust data and never touches a thread-affine reference.
  /// `try_clone` uses it whenever it cannot share the original's `napi_ref`: with
  /// no custom-GC handle to route an off-thread release, or when the error holds
  /// no reference at all (a Rust-constructed error, or a WASM error built from a
  /// JS value). Cloning it preserves the cause chain so a later reference-less
  /// conversion (`into_value` with `maybe_ref == None`) can re-attach `.cause`.
  fn reference_less_clone(&self) -> Self {
    Self {
      status: self.status.clone(),
      reason: self.reason.clone(),
      cause: self
        .cause
        .as_ref()
        .map(|cause| Box::new(cause.reference_less_clone())),
      maybe_ref: None,
    }
  }

  /// Clones this `Error`.
  ///
  /// An `Error` derived from a JS exception (e.g. a `Promise` rejection) owns a
  /// `napi_ref` to the original JS value, kept behind a shared [`ErrorRef`]. The
  /// clone shares that reference by cloning the `Arc` — a thread-safe atomic
  /// bump with no napi FFI — so both map back to the same JS object and the
  /// clone can be sent to another thread; the single `napi_ref` is released
  /// exactly once, when the last clone drops. When the clone is later converted
  /// back to a JS value *on the owning JS thread*, it reuses the original object
  /// (preserving its subclass, stack, and own properties); converted on any
  /// other thread it degrades to a fresh `Error` rebuilt from `status`/`reason`/
  /// `cause`. Sharing needs the owning env's custom-GC handle (the only safe
  /// off-thread release path); without one — a pre-`napi4` build, or a reference
  /// created before module registration — and for errors that hold no reference,
  /// `try_clone` returns a reference-less copy that still carries the `status`,
  /// `reason`, and `cause` chain.
  pub fn try_clone(&self) -> Result<Self> {
    match &self.maybe_ref {
      // Share the JS reference with the clone. Cloning the `Arc` is an atomic
      // refcount bump with no napi FFI, so it is safe from any thread; the
      // single `napi_ref` stays at count 1 and is released once, by the last
      // `Arc`. The shared object carries its own `.cause`, so `into_value`
      // ignores the Rust `cause` field when it reuses the object on the owning
      // thread — but we still keep a reference-less cause backup so a clone
      // converted off the owning thread (rebuilt from `reason`) keeps the chain.
      #[cfg(all(feature = "napi4", not(feature = "noop")))]
      Some(error_ref) if error_ref.custom_gc.is_some() => Ok(Self {
        status: self.status.clone(),
        reason: self.reason.clone(),
        cause: self
          .cause
          .as_ref()
          .map(|cause| Box::new(cause.reference_less_clone())),
        maybe_ref: Some(error_ref.clone()),
      }),
      // No custom-GC handle (pre-`napi4` build, or a reference created before
      // module registration, which has no safe off-thread release path), or no
      // JS reference at all (a Rust-constructed error, or a WASM error built
      // from a JS value): rebuild from the owned fields, preserving the cause
      // chain instead of dropping it.
      _ => Ok(self.reference_less_clone()),
    }
  }
}

/// Outlined helper for `#[napi(object)]` deserialization: decorate a field-getter
/// error with its `Struct.field` location.
///
/// The `#[napi]` derive used to inline this `format!` into every generated
/// `FromNapiValue` impl, once per field — hundreds of identical copies in a large
/// addon. Keeping it non-generic and out-of-line collapses all of them to a single
/// shared function on the (cold) error path. The produced message is byte-for-byte
/// identical to the previous inline version.
#[cold]
#[inline(never)]
#[doc(hidden)]
pub fn decorate_field_error(mut err: Error, struct_name: &str, field: &str) -> Error {
  err.reason = format!("{} on {}.{}", err.reason, struct_name, field);
  err
}

/// Outlined helper for `#[napi(object)]` deserialization: build the error returned
/// when a required field is missing. Non-generic and out-of-line for the same
/// code-size reason as [`decorate_field_error`]; the message is unchanged.
#[cold]
#[inline(never)]
#[doc(hidden)]
pub fn missing_field_error(field: &str) -> Error {
  Error::new(Status::InvalidArg, format!("Missing field `{}`", field))
}

impl Error {
  pub fn from_reason<T: Into<String>>(reason: T) -> Self {
    Error {
      status: Status::GenericFailure,
      reason: reason.into(),
      cause: None,
      maybe_ref: None,
    }
  }
}

impl From<std::ffi::NulError> for Error {
  fn from(error: std::ffi::NulError) -> Self {
    Error {
      status: Status::GenericFailure,
      reason: format!("{error}"),
      cause: None,
      maybe_ref: None,
    }
  }
}

impl From<std::io::Error> for Error {
  fn from(error: std::io::Error) -> Self {
    Error {
      status: Status::GenericFailure,
      reason: format!("{error}"),
      cause: None,
      maybe_ref: None,
    }
  }
}

#[derive(Clone, Debug)]
pub struct ExtendedErrorInfo {
  pub message: String,
  pub engine_reserved: *mut c_void,
  pub engine_error_code: u32,
  pub error_code: Status,
}

impl TryFrom<sys::napi_extended_error_info> for ExtendedErrorInfo {
  type Error = Error;

  fn try_from(value: sys::napi_extended_error_info) -> Result<Self> {
    Ok(Self {
      message: if value.error_message.is_null() {
        String::new()
      } else {
        unsafe {
          CStr::from_ptr(value.error_message.cast())
            .to_str()
            .map_err(|e| Error::new(Status::GenericFailure, format!("{e}")))?
            .to_owned()
        }
      },
      engine_error_code: value.engine_error_code,
      engine_reserved: value.engine_reserved,
      error_code: Status::from(value.error_code),
    })
  }
}

pub(crate) fn extract_error_cause(value: Unknown<'_>) -> Result<Option<Box<Error>>> {
  if value.get_type()? != ValueType::Object {
    return Ok(None);
  }

  let env = value.0.env;
  let key = c"cause";
  let mut raw_cause = ptr::null_mut();
  check_pending_exception!(
    env,
    unsafe { sys::napi_get_named_property(env, value.0.value, key.as_ptr(), &mut raw_cause) },
    "get_named_property error"
  )?;

  let cause = unsafe { Unknown::from_raw_unchecked(env, raw_cause) };
  match cause.get_type()? {
    ValueType::Undefined | ValueType::Null => Ok(None),
    _ => Ok(Some(Box::new(cause.into()))),
  }
}
