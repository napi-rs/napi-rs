#![allow(deprecated)]

use std::convert::TryInto;
use std::ffi::CString;
#[cfg(all(
  any(feature = "tokio_rt", feature = "async-runtime"),
  feature = "napi4"
))]
use std::future::Future;
use std::os::raw::c_char;
#[cfg(feature = "napi8")]
use std::os::raw::c_void;
use std::ptr;

#[cfg(feature = "serde-json")]
use serde::de::DeserializeOwned;
#[cfg(feature = "serde-json")]
use serde::Serialize;

#[cfg(feature = "napi8")]
use crate::async_cleanup_hook::AsyncCleanupHook;
#[cfg(feature = "napi5")]
use crate::bindgen_runtime::FunctionCallContext;
#[cfg(all(
  any(feature = "tokio_rt", feature = "async-runtime"),
  feature = "napi4"
))]
use crate::bindgen_runtime::PromiseRaw;
use crate::bindgen_runtime::{
  FromNapiValue, Function, JsValuesTupleIntoVec, Object, ToNapiValue, Unknown,
};
#[cfg(feature = "napi3")]
use crate::cleanup_env::{CleanupEnvHook, CleanupEnvHookData};
#[cfg(feature = "serde-json")]
use crate::js_values::{De, Ser};
#[cfg(feature = "napi3")]
use crate::JsError;
use crate::{
  async_work::{self, AsyncWorkPromise},
  bindgen_runtime::JsObjectValue,
  check_status,
  js_values::*,
  sys, Error, ExtendedErrorInfo, NodeVersion, Result, ScopedTask, Status, ValueType,
};

#[cfg(feature = "compat-mode")]
mod compat;
mod finalize;
#[cfg(feature = "napi6")]
mod instance_data;
#[cfg(feature = "napi5")]
mod trampoline;

#[cfg(feature = "napi8")]
use finalize::async_finalize;
#[cfg(feature = "napi3")]
use finalize::cleanup_env;
pub use finalize::noop_finalize;
pub(crate) use finalize::{raw_finalize, raw_finalize_with_custom_callback, release_size_hint};
#[cfg(feature = "napi5")]
use trampoline::{finalize_box_trampoline, trampoline};
#[cfg(feature = "napi5")]
pub(crate) use trampoline::{trampoline_getter, trampoline_setter};

pub type Callback = unsafe extern "C" fn(sys::napi_env, sys::napi_callback_info) -> sys::napi_value;

pub(crate) static EMPTY_VEC: Vec<u8> = vec![];

#[derive(Clone, Copy)]
/// `Env` is used to represent a context that the underlying N-API implementation can use to persist VM-specific state.
///
/// Specifically, the same `Env` that was passed in when the initial native function was called must be passed to any subsequent nested N-API calls.
///
/// Caching the `Env` for the purpose of general reuse, and passing the `Env` between instances of the same addon running on different Worker threads is not allowed.
///
/// The `Env` becomes invalid when an instance of a native addon is unloaded.
///
/// Notification of this event is delivered through the callbacks given to `Env::add_env_cleanup_hook` and `Env::set_instance_data`.
pub struct Env(pub(crate) sys::napi_env);

impl From<sys::napi_env> for Env {
  fn from(env: sys::napi_env) -> Self {
    Env(env)
  }
}

impl Env {
  #[allow(clippy::missing_safety_doc)]
  pub fn from_raw(env: sys::napi_env) -> Self {
    Env(env)
  }

  /// Create a new JavaScript number from a Rust `i32`
  pub fn create_int32(&self, int: i32) -> Result<JsNumber<'_>> {
    let mut raw_value = ptr::null_mut();
    check_status!(unsafe {
      sys::napi_create_int32(self.0, int, (&mut raw_value) as *mut sys::napi_value)
    })?;
    unsafe { JsNumber::from_napi_value(self.0, raw_value) }
  }

  /// Create a new JavaScript number from a Rust `i64`
  pub fn create_int64(&self, int: i64) -> Result<JsNumber<'_>> {
    let mut raw_value = ptr::null_mut();
    check_status!(unsafe {
      sys::napi_create_int64(self.0, int, (&mut raw_value) as *mut sys::napi_value)
    })?;
    unsafe { JsNumber::from_napi_value(self.0, raw_value) }
  }

  /// Create a new JavaScript number from a Rust `u32`
  pub fn create_uint32(&self, number: u32) -> Result<JsNumber<'_>> {
    let mut raw_value = ptr::null_mut();
    check_status!(unsafe { sys::napi_create_uint32(self.0, number, &mut raw_value) })?;
    unsafe { JsNumber::from_napi_value(self.0, raw_value) }
  }

  /// Create a new JavaScript number from a Rust `f64`
  pub fn create_double(&self, double: f64) -> Result<JsNumber<'_>> {
    let mut raw_value = ptr::null_mut();
    check_status!(unsafe {
      sys::napi_create_double(self.0, double, (&mut raw_value) as *mut sys::napi_value)
    })?;
    unsafe { JsNumber::from_napi_value(self.0, raw_value) }
  }

  /// This API creates a new JavaScript string from a Rust type that can be converted to a `&str`
  pub fn create_string<S: AsRef<str>>(&self, s: S) -> Result<JsString<'_>> {
    let mut raw_value = ptr::null_mut();
    check_status!(unsafe {
      crate::bindgen_runtime::create_js_string(self.0, s.as_ref(), &mut raw_value)
    })?;
    unsafe { JsString::from_napi_value(self.0, raw_value) }
  }

  /// This API creates a new JavaScript string from a Rust `String`
  pub fn create_string_from_std<'env>(&self, s: String) -> Result<JsString<'env>> {
    let mut raw_value = ptr::null_mut();
    check_status!(unsafe { crate::bindgen_runtime::create_js_string(self.0, &s, &mut raw_value) })?;
    unsafe { JsString::from_napi_value(self.0, raw_value) }
  }

  /// This API is used for C ffi scenario.
  /// Convert raw *const c_char into JsString
  ///
  /// # Safety
  ///
  /// The caller must guarantee that the `data_ptr` is a valid pointer to either:
  /// - a valid utf-8 string with length of `len`
  /// - a valid utf-8 string terminated by a null character when [crate::bindgen_runtime::NAPI_AUTO_LENGTH] is passed to `len`
  pub unsafe fn create_string_from_c_char<'env>(
    &self,
    data_ptr: *const c_char,
    len: isize,
  ) -> Result<JsString<'env>> {
    let mut raw_value = ptr::null_mut();
    check_status!(unsafe { sys::napi_create_string_utf8(self.0, data_ptr, len, &mut raw_value) })?;
    unsafe { JsString::from_napi_value(self.0, raw_value) }
  }

  /// This API creates a new JavaScript string from a Rust type that can be converted to a `&[u16]`
  pub fn create_string_utf16<C: AsRef<[u16]>>(&self, chars: C) -> Result<JsString<'_>> {
    let mut raw_value = ptr::null_mut();
    let chars = chars.as_ref();
    check_status!(unsafe {
      sys::napi_create_string_utf16(self.0, chars.as_ptr(), chars.len() as isize, &mut raw_value)
    })?;
    unsafe { JsString::from_napi_value(self.0, raw_value) }
  }

  /// This API creates a new JavaScript string from a Rust type that can be converted to a `&[u8]`
  pub fn create_string_latin1<C: AsRef<[u8]>>(&self, chars: C) -> Result<JsString<'_>> {
    let mut raw_value = ptr::null_mut();
    let chars = chars.as_ref();
    check_status!(unsafe {
      sys::napi_create_string_latin1(
        self.0,
        chars.as_ptr().cast(),
        chars.len() as isize,
        &mut raw_value,
      )
    })?;
    unsafe { JsString::from_napi_value(self.0, raw_value) }
  }

  /// This API creates a new JavaScript symbol from a optional description
  pub fn create_symbol(&self, description: Option<&str>) -> Result<JsSymbol<'_>> {
    let mut result = ptr::null_mut();
    check_status!(unsafe {
      sys::napi_create_symbol(
        self.0,
        description
          .and_then(|desc| self.create_string(desc).ok())
          .map(|string| string.0.value)
          .unwrap_or(ptr::null_mut()),
        &mut result,
      )
    })?;
    Ok(JsSymbol(
      Value {
        env: self.0,
        value: result,
        value_type: ValueType::Symbol,
      },
      std::marker::PhantomData,
    ))
  }

  #[cfg(not(target_family = "wasm"))]
  /// This function gives V8 an indication of the amount of externally allocated memory that is kept alive by JavaScript objects (i.e. a JavaScript object that points to its own memory allocated by a native module).
  ///
  /// Registering externally allocated memory will trigger global garbage collections more often than it would otherwise.
  ///
  /// ***ATTENTION ⚠️***, do not use this with `create_buffer_with_data/create_arraybuffer_with_data`, since these two functions already called the `adjust_external_memory` internal.
  pub fn adjust_external_memory(&self, size: i64) -> Result<i64> {
    let mut changed = 0i64;
    check_status!(unsafe { sys::napi_adjust_external_memory(self.0, size, &mut changed) })?;
    Ok(changed)
  }

  #[cfg(target_family = "wasm")]
  #[allow(unused_variables)]
  pub fn adjust_external_memory(&self, size: i64) -> Result<i64> {
    Ok(0)
  }

  /// This API allows an add-on author to create a function object in native code.
  ///
  /// This is the primary mechanism to allow calling into the add-on's native code from JavaScript.
  ///
  /// The newly created function is not automatically visible from script after this call.
  ///
  /// Instead, a property must be explicitly set on any object that is visible to JavaScript, in order for the function to be accessible from script.
  pub fn create_function<Args: JsValuesTupleIntoVec, Return>(
    &self,
    name: &str,
    callback: Callback,
  ) -> Result<Function<'_, Args, Return>> {
    let mut raw_result = ptr::null_mut();
    let len = name.len();
    check_status!(unsafe {
      sys::napi_create_function(
        self.0,
        name.as_ptr().cast(),
        len as isize,
        Some(callback),
        ptr::null_mut(),
        &mut raw_result,
      )
    })?;

    unsafe { Function::<Args, Return>::from_napi_value(self.0, raw_result) }
  }

  #[cfg(feature = "napi5")]
  pub fn create_function_from_closure<Args: JsValuesTupleIntoVec, Return, F>(
    &self,
    name: &str,
    callback: F,
  ) -> Result<Function<'_, Args, Return>>
  where
    Return: ToNapiValue,
    F: 'static + Fn(FunctionCallContext) -> Result<Return>,
  {
    let closure_data_ptr = Box::into_raw(Box::new(callback));

    let mut raw_result = ptr::null_mut();
    let len = name.len();
    check_status!(unsafe {
      sys::napi_create_function(
        self.0,
        name.as_ptr().cast(),
        len as isize,
        Some(trampoline::<Return, F>),
        closure_data_ptr.cast(), // We let it borrow the data here
        &mut raw_result,
      )
    })?;

    // Note: based on N-API docs, at this point, we have created an effective
    // `&'static dyn Fn…` in Rust parlance, in that thanks to `Box::into_raw()`
    // we are sure the context won't be freed, and thus the callback may use
    // it to call the actual method thanks to the trampoline…
    // But we thus have a data leak: there is nothing yet responsible for
    // running the `drop(Box::from_raw(…))` cleanup code.
    //
    // To solve that, according to the docs, we need to attach a finalizer:
    check_status!(unsafe {
      sys::napi_add_finalizer(
        self.0,
        raw_result,
        closure_data_ptr.cast(),
        Some(finalize_box_trampoline::<F>),
        ptr::null_mut(),
        ptr::null_mut(),
      )
    })?;

    unsafe { Function::from_napi_value(self.0, raw_result) }
  }

  /// This API retrieves a napi_extended_error_info structure with information about the last error that occurred.
  ///
  /// The content of the napi_extended_error_info returned is only valid up until an n-api function is called on the same env.
  ///
  /// Do not rely on the content or format of any of the extended information as it is not subject to SemVer and may change at any time. It is intended only for logging purposes.
  ///
  /// This API can be called even if there is a pending JavaScript exception.
  pub fn get_last_error_info(&self) -> Result<ExtendedErrorInfo> {
    let mut raw_extended_error = ptr::null();
    check_status!(unsafe { sys::napi_get_last_error_info(self.0, &mut raw_extended_error) })?;
    unsafe { ptr::read(raw_extended_error) }.try_into()
  }

  /// Throw any JavaScript value
  pub fn throw<T: ToNapiValue>(&self, value: T) -> Result<()> {
    check_status!(unsafe { sys::napi_throw(self.0, ToNapiValue::to_napi_value(self.0, value)?,) })
  }

  /// This API throws a JavaScript Error with the text provided.
  pub fn throw_error(&self, msg: &str, code: Option<&str>) -> Result<()> {
    let code = code.and_then(|s| CString::new(s).ok());
    let msg = CString::new(msg)?;
    check_status!(unsafe {
      sys::napi_throw_error(
        self.0,
        code.as_ref().map(|s| s.as_ptr()).unwrap_or(ptr::null_mut()),
        msg.as_ptr(),
      )
    })
  }

  /// This API throws a JavaScript RangeError with the text provided.
  pub fn throw_range_error(&self, msg: &str, code: Option<&str>) -> Result<()> {
    let code = code.and_then(|s| CString::new(s).ok());
    let msg = CString::new(msg)?;
    check_status!(unsafe {
      sys::napi_throw_range_error(
        self.0,
        code.as_ref().map(|s| s.as_ptr()).unwrap_or(ptr::null_mut()),
        msg.as_ptr(),
      )
    })
  }

  /// This API throws a JavaScript TypeError with the text provided.
  pub fn throw_type_error(&self, msg: &str, code: Option<&str>) -> Result<()> {
    let code = code.and_then(|s| CString::new(s).ok());
    let msg = CString::new(msg)?;
    check_status!(unsafe {
      sys::napi_throw_type_error(
        self.0,
        code.as_ref().map(|s| s.as_ptr()).unwrap_or(ptr::null_mut()),
        msg.as_ptr(),
      )
    })
  }

  /// This API throws a JavaScript SyntaxError with the text provided.
  #[cfg(feature = "napi9")]
  pub fn throw_syntax_error<S: AsRef<str>, C: AsRef<str>>(&self, msg: S, code: Option<C>) {
    use crate::check_status_or_throw;

    let code = code.as_ref().map(|c| c.as_ref()).unwrap_or("");
    let c_code = CString::new(code).expect("code must be a valid utf-8 string");
    let code_ptr = c_code.as_ptr();
    let msg: CString = CString::new(msg.as_ref()).expect("msg must be a valid utf-8 string");
    let msg_ptr = msg.as_ptr();
    check_status_or_throw!(
      self.0,
      unsafe { sys::node_api_throw_syntax_error(self.0, code_ptr, msg_ptr,) },
      "Throw syntax error failed"
    );
  }

  #[allow(clippy::expect_fun_call)]
  /// In the event of an unrecoverable error in a native module
  ///
  /// A fatal error can be thrown to immediately terminate the process.
  pub fn fatal_error(self, location: &str, message: &str) {
    let location_len = location.len();
    let message_len = message.len();

    unsafe {
      sys::napi_fatal_error(
        location.as_ptr().cast(),
        location_len as isize,
        message.as_ptr().cast(),
        message_len as isize,
      )
    }
  }

  #[cfg(feature = "napi3")]
  /// Trigger an 'uncaughtException' in JavaScript.
  ///
  /// Useful if an async callback throws an exception with no way to recover.
  pub fn fatal_exception(&self, err: Error) {
    unsafe {
      let js_error = JsError::from(err).into_value(self.0);
      let status = sys::napi_fatal_exception(self.0, js_error);
      debug_assert!(
        status == sys::Status::napi_ok,
        "napi_fatal_exception failed"
      );
    };
  }

  /// Create JavaScript class
  ///
  /// Closures passed through `with_getter_closure` or `with_setter_closure`
  /// live as long as the environment, not the class. On native runtimes they
  /// are dropped when the environment is torn down, after the last JavaScript
  /// has run. On WebAssembly (emnapi) they are never dropped: emnapi runs env
  /// cleanup hooks while JavaScript can still call the accessors.
  pub fn define_class<Args: JsValuesTupleIntoVec>(
    &self,
    name: &str,
    constructor_cb: Callback,
    properties: &[Property],
  ) -> Result<Function<'_, Args, Unknown<'_>>> {
    let mut raw_result = ptr::null_mut();
    let mut raw_properties = Vec::with_capacity(properties.len());
    // `raw()` boxes the data of closure-backed accessors. Node-API leaves that
    // data to us. Freeing it when the constructor is collected is not safe: an
    // accessor taken off the prototype can outlive the constructor. Free it
    // when the environment is torn down instead. See below for WebAssembly.
    #[cfg(feature = "napi5")]
    let mut closures = Vec::new();
    for property in properties {
      let descriptor = match property.raw(self.0) {
        Ok(descriptor) => descriptor,
        Err(err) => {
          // Free the data boxed for the properties before this one.
          #[cfg(feature = "napi5")]
          unsafe {
            crate::bindgen_runtime::drop_property_closures(closures)
          }
          return Err(err);
        }
      };
      #[cfg(feature = "napi5")]
      if property.has_closure_data() && !descriptor.data.is_null() {
        closures.push(descriptor.data.cast::<crate::PropertyClosuresData>());
      }
      raw_properties.push(descriptor);
    }
    let status = unsafe {
      sys::napi_define_class(
        self.0,
        name.as_ptr().cast(),
        name.len() as isize,
        Some(constructor_cb),
        ptr::null_mut(),
        raw_properties.len(),
        raw_properties.as_ptr(),
        &mut raw_result,
      )
    };
    #[cfg(feature = "napi5")]
    if !closures.is_empty() {
      if status != sys::Status::napi_ok {
        // No class holds the data, free it now.
        unsafe { crate::bindgen_runtime::drop_property_closures(closures) };
      } else if cfg!(not(target_family = "wasm")) {
        // Native runtimes run env cleanup hooks only after the last
        // JavaScript: Node disallows JavaScript before `RunCleanup`.
        self.add_env_cleanup_hook(closures, |closures| unsafe {
          crate::bindgen_runtime::drop_property_closures(closures)
        })?;
      }
      // On WebAssembly the data is leaked. emnapi runs env cleanup hooks from
      // `Context.destroy()`, at `beforeExit`, at the loader's `exit` listener
      // or on an explicit dispose, and JavaScript can still call the accessors
      // after that, for example from a later `exit` listener.
    }
    check_status!(status)?;

    unsafe { Function::from_napi_value(self.0, raw_result) }
  }

  /// Create a JavaScript error object from `Error`
  ///
  /// The result is always an `Error`. An [`Error`] can retain an arbitrary
  /// JavaScript value (see [`Error::from_unknown_without_coercion`]) — a number,
  /// `null`, a string — and handing that back would break this function's own
  /// contract and silently no-op every object operation the caller then performs
  /// on the result. Reuse is therefore gated on `napi_is_error`, exactly like
  /// `JsError::into_value`.
  ///
  /// This gate is specific to the two APIs that *construct* an error object. The
  /// [`ToNapiValue`](crate::bindgen_prelude::ToNapiValue) impls — for `Error` and
  /// for `JsError`/`JsTypeError`/`JsRangeError` — are conversions and hand the
  /// retained value back verbatim, which is what the rejection and throw
  /// settlement paths need.
  pub fn create_error(&self, e: Error) -> Result<Object<'_>> {
    // Reuse the original JS error object when it is safe to read on this thread
    // *and* it really is an error; the shared `napi_ref` is released when `e`
    // drops at the end of this call.
    if let Some(result) = unsafe { e.referenced_value(self.0) } {
      if unsafe { crate::error::is_js_error(self.0, result) } {
        return Ok(Object::from_raw(self.0, result));
      }
    }
    let reason = &e.reason;
    let reason_string = self.create_string(reason.as_str())?;
    let status = self.create_string(e.status.as_ref())?;
    let mut result = ptr::null_mut();
    check_status!(unsafe {
      sys::napi_create_error(self.0, status.0.value, reason_string.0.value, &mut result)
    })?;
    Ok(Object::from_raw(self.0, result))
  }

  /// Run [Task](./trait.Task.html) in libuv thread pool, return [AsyncWorkPromise](./struct.AsyncWorkPromise.html)
  ///
  /// A task spawned mid-callback does not inherit the borrow-scope rooting generated glue
  /// defers for `&T`/`&self` arguments — that scope is claimed by the callback's own returned
  /// `AsyncTask`/`AsyncBlock`. Tasks spawned here that capture borrowed `#[napi]` class
  /// references must keep the JavaScript wrappers alive by other means.
  pub fn spawn<'env, T: 'env + ScopedTask<'env>>(
    &self,
    task: T,
  ) -> Result<AsyncWorkPromise<T::JsValue>> {
    async_work::run(self.0, task, None, None)
  }

  pub fn run_in_scope<T, F>(&self, executor: F) -> Result<T>
  where
    F: FnOnce() -> Result<T>,
  {
    let mut handle_scope = ptr::null_mut();
    check_status!(unsafe { sys::napi_open_handle_scope(self.0, &mut handle_scope) })?;

    let result = executor();

    check_status!(unsafe { sys::napi_close_handle_scope(self.0, handle_scope) })?;
    result
  }

  /// Node-API provides an API for executing a string containing JavaScript using the underlying JavaScript engine.
  /// This function executes a string of JavaScript code and returns its result with the following caveats:
  /// - Unlike `eval`, this function does not allow the script to access the current lexical scope, and therefore also does not allow to access the [module scope](https://nodejs.org/api/modules.html#the-module-scope), meaning that pseudo-globals such as require will not be available.
  /// - The script can access the [global scope](https://nodejs.org/api/globals.html). Function and `var` declarations in the script will be added to the [global](https://nodejs.org/api/globals.html#global) object. Variable declarations made using `let` and `const` will be visible globally, but will not be added to the global object.
  /// - The value of this is [global](https://nodejs.org/api/globals.html) within the script.
  pub fn run_script<S: AsRef<str>, V: FromNapiValue>(&self, script: S) -> Result<V> {
    let s = self.create_string(script.as_ref())?;
    let mut raw_value = ptr::null_mut();
    check_status!(unsafe { sys::napi_run_script(self.0, s.raw(), &mut raw_value) })?;
    unsafe { V::from_napi_value(self.0, raw_value) }
  }

  /// `process.versions.napi`
  pub fn get_napi_version(&self) -> Result<u32> {
    let global = self.get_global()?;
    let process: Object = global.get_named_property("process")?;
    let versions: Object = process.get_named_property("versions")?;
    let napi_version: String = versions.get_named_property("napi")?;
    napi_version
      .parse()
      .map_err(|e| Error::new(Status::InvalidArg, format!("{e}")))
  }

  #[cfg(all(feature = "napi2", not(target_family = "wasm")))]
  pub fn get_uv_event_loop(&self) -> Result<*mut sys::uv_loop_s> {
    let mut uv_loop: *mut sys::uv_loop_s = ptr::null_mut();
    check_status!(unsafe { sys::napi_get_uv_event_loop(self.0, &mut uv_loop) })?;
    Ok(uv_loop)
  }

  #[cfg(feature = "napi3")]
  pub fn add_env_cleanup_hook<T, F>(
    &self,
    cleanup_data: T,
    cleanup_fn: F,
  ) -> Result<CleanupEnvHook<T>>
  where
    T: 'static,
    F: 'static + FnOnce(T),
  {
    let hook = CleanupEnvHookData {
      data: cleanup_data,
      hook: Box::new(cleanup_fn),
    };
    let hook_ref = Box::leak(Box::new(hook));
    // See `crate::napi_add_env_cleanup_hook` for why this does not call `sys::`.
    #[cfg(not(all(target_family = "wasm", feature = "noop")))]
    {
      check_status!(unsafe {
        crate::napi_add_env_cleanup_hook(
          self.0,
          Some(cleanup_env::<T>),
          (hook_ref as *mut CleanupEnvHookData<T>).cast(),
        )
      })?;
    }
    Ok(CleanupEnvHook(hook_ref))
  }

  #[cfg(feature = "napi3")]
  pub fn remove_env_cleanup_hook<T>(&self, hook: CleanupEnvHook<T>) -> Result<()>
  where
    T: 'static,
  {
    // Mirror `add_env_cleanup_hook`: removal must reach the implementation that
    // registration went through, or the hook still fires at env teardown.
    #[cfg(not(all(target_family = "wasm", feature = "noop")))]
    {
      check_status!(unsafe {
        crate::napi_remove_env_cleanup_hook(self.0, Some(cleanup_env::<T>), hook.0 as *mut _)
      })
    }

    #[cfg(all(target_family = "wasm", feature = "noop"))]
    {
      // `noop` builds register nothing (`add_env_cleanup_hook` skips the call
      // too), so just drop the hook.
      let _ = (hook.0, cleanup_env::<T>);
      Ok(())
    }
  }

  #[cfg(all(
    any(feature = "tokio_rt", feature = "async-runtime"),
    feature = "napi4"
  ))]
  /// Spawn a future, return a JavaScript Promise which takes the result of the future
  ///
  /// On native targets the promise is rejected with `Error("task was cancelled before
  /// completion")` (`code` `GenericFailure`) when the task is dropped before it completed, for
  /// example by a runtime shutdown. Return the promise to JavaScript: a promise dropped in Rust
  /// has no handler, so that rejection (like an `Err` of the future) is an unhandled rejection.
  ///
  /// A future spawned mid-callback does not inherit the borrow-scope rooting generated glue
  /// defers for `&T`/`&self` arguments — that scope is claimable only by the callback's own
  /// returned `AsyncTask`/`AsyncBlock` while its return value is converted. A spawned future
  /// that captures such references must keep the JavaScript wrappers alive by other means.
  pub fn spawn_future<
    T: 'static + Send + ToNapiValue,
    F: 'static + Send + Future<Output = Result<T>>,
  >(
    &self,
    fut: F,
  ) -> Result<PromiseRaw<'_, T>> {
    use crate::tokio_runtime;

    let promise = tokio_runtime::execute_tokio_future(self.0, fut, |env, val| unsafe {
      ToNapiValue::to_napi_value(env, val)
    })?;

    Ok(PromiseRaw::new(self.0, promise))
  }

  #[cfg(all(
    any(feature = "tokio_rt", feature = "async-runtime"),
    feature = "napi4"
  ))]
  /// Spawn a future with a callback
  /// So you can access the `Env` and resolved value after the future completed
  ///
  /// A task dropped before it completed rejects the promise, as in [`Env::spawn_future`].
  pub fn spawn_future_with_callback<
    'env,
    T: 'static + Send,
    V: ToNapiValue,
    F: 'static + Send + Future<Output = Result<T>>,
    R: 'static + FnOnce(&'env Env, T) -> Result<V>,
  >(
    &'env self,
    fut: F,
    callback: R,
  ) -> Result<PromiseRaw<'env, V>> {
    use crate::tokio_runtime;

    let promise = tokio_runtime::execute_tokio_future(self.0, fut, move |env, val| unsafe {
      let env = Env::from_raw(env);
      let static_env = core::mem::transmute::<&Env, &'env Env>(&env);
      let val = callback(static_env, val)?;
      ToNapiValue::to_napi_value(env.0, val)
    })?;

    Ok(PromiseRaw::new(self.0, promise))
  }

  /// Creates a deferred promise, which can be resolved or rejected from a background thread.
  ///
  /// # Warning
  ///
  /// This is a low-level API. Always settle the deferred: call [`JsDeferred::resolve`] or
  /// [`JsDeferred::reject`] on every path, also on the error paths. Do not drop it without
  /// settling it:
  ///
  /// * dropped on its own JavaScript thread, its promise stays pending for ever, so JavaScript
  ///   that awaits it never continues;
  /// * dropped on another thread, its promise is rejected. If nothing handles that rejection
  ///   (for example the promise was never returned to JavaScript), it is an unhandled rejection:
  ///   Node ends the process with exit code 1 on the main thread, and a worker emits `'error'`.
  ///
  /// The details are below. A `#[napi] async fn` or [`Env::spawn_future`] settles its promise
  /// for you; prefer them when they fit.
  ///
  /// # Details
  ///
  /// In a worker, an Electron renderer and the other envs that can be torn down before the
  /// process ends, the promise is made without a `napi_deferred`, so a promise that never
  /// settles before its env is torn down leaks nothing. See [`JsDeferred`] for what is
  /// observable there. `#[napi] async fn` and `Env::spawn_future` promises are made the same
  /// way.
  ///
  /// Dropping the deferred (and every clone) without settling it, on native targets:
  ///
  /// * on its own JavaScript thread (for example an early `?` before the promise is returned),
  ///   cleans up at once, before control returns to JavaScript. The promise is not rejected: it
  ///   stays pending for ever, held by nothing, so it and its awaiters can be collected. This
  ///   holds even when JavaScript already has the promise (dropped in a later call, or after the
  ///   promise went to a JavaScript callback): settle it explicitly then.
  /// * on another thread, rejects the promise with
  ///   `Error("JsDeferred was dropped without being settled")` (`code` `GenericFailure`), even
  ///   when the promise never reached JavaScript: that is an unhandled rejection (Node exits with
  ///   code 1 on the main thread; a worker emits `'error'`). Settle it explicitly instead.
  ///
  /// In deferred mode (the main thread of Node and Bun) the cleanup resolves the promise's
  /// `napi_deferred` with an inert thenable inside the `Drop`, so a promise hook can run
  /// JavaScript there. On wasm, dropping still does nothing, as before. The settle-time callback
  /// is dropped without running, as before. See [`JsDeferred`].
  #[cfg(feature = "napi4")]
  pub fn create_deferred<Data: ToNapiValue, Resolver: FnOnce(Env) -> Result<Data>>(
    &self,
  ) -> Result<(JsDeferred<Data, Resolver>, Object<'_>)> {
    JsDeferred::new(self)
  }

  /// This API does not observe leap seconds; they are ignored, as ECMAScript aligns with POSIX time specification.
  ///
  /// This API allocates a JavaScript Date object.
  ///
  /// JavaScript Date objects are described in [Section 20.3](https://tc39.github.io/ecma262/#sec-date-objects) of the ECMAScript Language Specification.
  #[cfg(feature = "napi5")]
  pub fn create_date(&self, time: f64) -> Result<JsDate<'_>> {
    let mut js_value = ptr::null_mut();
    check_status!(unsafe { sys::napi_create_date(self.0, time, &mut js_value) })?;
    Ok(JsDate::from_raw(self.0, js_value))
  }

  /// Registers hook, which is a function of type `FnOnce(Arg)`, as a function to be run with the `arg` parameter once the current Node.js environment exits.
  ///
  /// Unlike [`add_env_cleanup_hook`](https://docs.rs/napi/latest/napi/struct.Env.html#method.add_env_cleanup_hook), the hook is allowed to be asynchronous.
  ///
  /// Otherwise, behavior generally matches that of [`add_env_cleanup_hook`](https://docs.rs/napi/latest/napi/struct.Env.html#method.add_env_cleanup_hook).
  #[cfg(feature = "napi8")]
  pub fn add_removable_async_cleanup_hook<Arg, F>(
    &self,
    arg: Arg,
    cleanup_fn: F,
  ) -> Result<AsyncCleanupHook>
  where
    F: FnOnce(Arg),
    Arg: 'static,
  {
    let mut handle = ptr::null_mut();
    check_status!(unsafe {
      sys::napi_add_async_cleanup_hook(
        self.0,
        Some(
          async_finalize::<Arg, F>
            as unsafe extern "C" fn(handle: sys::napi_async_cleanup_hook_handle, data: *mut c_void),
        ),
        Box::leak(Box::new((arg, cleanup_fn))) as *mut (Arg, F) as *mut c_void,
        &mut handle,
      )
    })?;
    Ok(AsyncCleanupHook(handle))
  }

  /// This API is very similar to [`add_removable_async_cleanup_hook`](https://docs.rs/napi/latest/napi/struct.Env.html#method.add_removable_async_cleanup_hook)
  ///
  /// Use this one if you don't want remove the cleanup hook anymore.
  #[cfg(feature = "napi8")]
  pub fn add_async_cleanup_hook<Arg, F>(&self, arg: Arg, cleanup_fn: F) -> Result<()>
  where
    F: FnOnce(Arg),
    Arg: 'static,
  {
    check_status!(unsafe {
      sys::napi_add_async_cleanup_hook(
        self.0,
        Some(
          async_finalize::<Arg, F>
            as unsafe extern "C" fn(handle: sys::napi_async_cleanup_hook_handle, data: *mut c_void),
        ),
        Box::leak(Box::new((arg, cleanup_fn))) as *mut (Arg, F) as *mut c_void,
        ptr::null_mut(),
      )
    })
  }

  #[cfg(feature = "napi9")]
  pub fn symbol_for(&self, description: &str) -> Result<JsSymbol<'_>> {
    let mut result = ptr::null_mut();
    check_status!(unsafe {
      sys::node_api_symbol_for(
        self.0,
        description.as_ptr().cast(),
        description.len() as isize,
        &mut result,
      )
    })?;

    Ok(JsSymbol(
      Value {
        env: self.0,
        value: result,
        value_type: ValueType::Symbol,
      },
      std::marker::PhantomData,
    ))
  }

  #[cfg(feature = "napi9")]
  /// This API retrieves the file path of the currently running JS module as a URL. For a file on
  /// the local file system it will start with `file://`.
  ///
  /// # Errors
  ///
  /// The retrieved string may be empty if the add-on loading process fails to establish the
  /// add-on's file name.
  pub fn get_module_file_name(&self) -> Result<String> {
    let mut char_ptr = ptr::null();
    check_status!(
      unsafe { sys::node_api_get_module_file_name(self.0, &mut char_ptr) },
      "call node_api_get_module_file_name failed"
    )?;
    // SAFETY: This is safe because `char_ptr` is guaranteed to not be `null`, and point to
    // null-terminated string data.
    let module_filename = unsafe { std::ffi::CStr::from_ptr(char_ptr) };

    Ok(module_filename.to_string_lossy().into_owned())
  }

  /// ### Serialize `Rust Struct` into `JavaScript Value`
  ///
  /// ```
  /// #[derive(Serialize, Debug, Deserialize)]
  /// struct AnObject {
  ///     a: u32,
  ///     b: Vec<f64>,
  ///     c: String,
  /// }
  ///
  /// #[js_function]
  /// fn serialize(ctx: CallContext) -> Result<JsUnknown> {
  ///     let value = AnyObject { a: 1, b: vec![0.1, 2.22], c: "hello" };
  ///     ctx.env.to_js_value(&value)
  /// }
  /// ```
  #[cfg(feature = "serde-json")]
  #[allow(clippy::wrong_self_convention)]
  pub fn to_js_value<'env, T>(&self, node: &T) -> Result<Unknown<'env>>
  where
    T: Serialize,
  {
    let s = Ser(self);
    node
      .serialize(s)
      .map(|v| Unknown(v, std::marker::PhantomData))
  }

  /// ### Deserialize data from `JsValue`
  /// ```
  /// #[derive(Serialize, Debug, Deserialize)]
  /// struct AnObject {
  ///     a: u32,
  ///     b: Vec<f64>,
  ///     c: String,
  /// }
  ///
  /// #[js_function(1)]
  /// fn deserialize_from_js(ctx: CallContext) -> Result<JsUndefined> {
  ///     let arg0 = ctx.get::<JsUnknown>(0)?;
  ///     let de_serialized: AnObject = ctx.env.from_js_value(arg0)?;
  ///     ...
  /// }
  ///
  #[cfg(feature = "serde-json")]
  pub fn from_js_value<'v, T, V>(&self, value: V) -> Result<T>
  where
    T: DeserializeOwned,
    V: JsValue<'v>,
  {
    let value = Value {
      env: self.0,
      value: value.raw(),
      value_type: ValueType::Unknown,
    };
    let mut de = De(&value);
    T::deserialize(&mut de)
  }

  /// This API represents the invocation of the Strict Equality algorithm as defined in [Section 7.2.14](https://tc39.es/ecma262/#sec-strict-equality-comparison) of the ECMAScript Language Specification.
  pub fn strict_equals<'env, A: JsValue<'env>, B: JsValue<'env>>(
    &self,
    a: A,
    b: B,
  ) -> Result<bool> {
    let mut result = false;
    check_status!(unsafe { sys::napi_strict_equals(self.0, a.raw(), b.raw(), &mut result) })?;
    Ok(result)
  }

  pub fn get_node_version(&self) -> Result<NodeVersion> {
    let mut result = ptr::null();
    check_status!(unsafe { sys::napi_get_node_version(self.0, &mut result) })?;
    let version = unsafe { *result };
    version.try_into()
  }

  /// get raw env ptr
  pub fn raw(&self) -> sys::napi_env {
    self.0
  }
}
