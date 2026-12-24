use std::cell::RefCell;
#[cfg(not(feature = "noop"))]
use std::ffi::CStr;
#[cfg(all(not(feature = "noop"), feature = "node_version_detect"))]
use std::mem::MaybeUninit;
#[cfg(not(feature = "noop"))]
use std::ptr;
#[cfg(all(not(feature = "noop"), feature = "node_version_detect"))]
use std::sync::OnceLock;
#[cfg(not(feature = "noop"))]
use std::sync::{
  atomic::{AtomicBool, AtomicUsize, Ordering},
  LazyLock, RwLock,
};
use std::{any::TypeId, collections::HashMap};

#[cfg(not(feature = "noop"))]
use rustc_hash::FxBuildHasher;

#[cfg(all(
  not(feature = "noop"),
  any(
    feature = "node_version_detect",
    all(
      feature = "napi4",
      any(feature = "tokio_rt", feature = "async-runtime")
    )
  )
))]
use crate::check_status_or_throw;
#[cfg(all(not(feature = "noop"), feature = "node_version_detect"))]
use crate::NodeVersion;
#[cfg(not(feature = "noop"))]
use crate::{check_status, Error, JsError, Status};
use crate::{sys, Property, Result};

// `CustomGcRefCounters` exists in every build, so the rest is gated per item.
mod custom_gc;
#[cfg(not(target_family = "wasm"))]
mod module_retention;
#[cfg(not(feature = "noop"))]
mod namespaces;
#[cfg(all(target_family = "wasm", not(feature = "noop")))]
mod wasm_exports;

#[cfg(all(feature = "napi4", not(feature = "noop")))]
use custom_gc::create_custom_gc;
#[cfg(all(feature = "napi4", not(feature = "noop")))]
pub(crate) use custom_gc::{
  current_thread_owns_custom_gc, custom_gc_handle_for_env, CustomGcHandle, DeferredDisposeItem,
};
pub use custom_gc::{custom_gc_ref_counters, CustomGcRefCounters};
#[cfg(not(target_family = "wasm"))]
pub use module_retention::module_retention_requests;
#[cfg(all(not(feature = "noop"), not(target_family = "wasm")))]
pub use module_retention::retain_current_module_for_unload_safety;
#[cfg(not(feature = "noop"))]
use namespaces::Namespaces;
#[cfg(all(
  target_family = "wasm",
  not(feature = "noop"),
  any(feature = "tokio_rt", feature = "async-runtime"),
  feature = "napi4"
))]
use wasm_exports::unwind_abandoned_wasm_env_cleanup;

// #[napi] fn
pub type ExportRegisterCallback = unsafe fn(sys::napi_env) -> Result<sys::napi_value>;
// #[napi(module_exports)] fn
pub type ExportRegisterHookCallback =
  unsafe fn(sys::napi_env, sys::napi_value) -> Result<sys::napi_value>;
pub type ModuleExportsCallback =
  unsafe fn(env: sys::napi_env, exports: sys::napi_value) -> Result<()>;

#[cfg(all(not(feature = "noop"), feature = "node_version_detect"))]
pub static NODE_VERSION: OnceLock<NodeVersion> = OnceLock::new();

#[cfg(feature = "node_version_detect")]
pub static mut NODE_VERSION_MAJOR: u32 = 0;
#[cfg(feature = "node_version_detect")]
pub static mut NODE_VERSION_MINOR: u32 = 0;
#[cfg(feature = "node_version_detect")]
pub static mut NODE_VERSION_PATCH: u32 = 0;

#[repr(transparent)]
pub(crate) struct PersistedPerInstanceHashMap<K, V, S>(RefCell<HashMap<K, V, S>>);

impl<K, V, S> PersistedPerInstanceHashMap<K, V, S> {
  #[allow(clippy::mut_from_ref)]
  pub(crate) fn borrow_mut<F, R>(&self, f: F) -> R
  where
    F: FnOnce(&mut HashMap<K, V, S>) -> R,
  {
    f(&mut *self.0.borrow_mut())
  }
}

impl<K, V, S: Default> Default for PersistedPerInstanceHashMap<K, V, S> {
  fn default() -> Self {
    Self(RefCell::new(HashMap::<K, V, S>::default()))
  }
}

#[cfg(not(feature = "noop"))]
type ModuleRegisterCallback =
  RwLock<Vec<(Option<&'static str>, (&'static str, ExportRegisterCallback))>>;

#[cfg(not(feature = "noop"))]
type ClassPropertyRegistry =
  HashMap<TypeId, HashMap<Option<&'static str>, ClassRegistration, FxBuildHasher>, FxBuildHasher>;

#[cfg(not(feature = "noop"))]
struct ClassRegistration {
  js_name: &'static str,
  props: Vec<Property>,
  implement_iterator: bool,
}

// Stores class metadata registered by napi macros.
// Since class properties do not contain any napi_value, ModuleClassProperty is thread-safe.
// `register_class` rejects accessor closures and JS values/names, so their non-thread-safe owners stay empty.
// This structure is shared between the main JS thread and worker threads.
#[cfg(not(feature = "noop"))]
#[derive(Default)]
struct ModuleClassProperty(RwLock<ClassPropertyRegistry>);

#[cfg(not(feature = "noop"))]
unsafe impl Send for ModuleClassProperty {}
#[cfg(not(feature = "noop"))]
unsafe impl Sync for ModuleClassProperty {}

#[cfg(not(feature = "noop"))]
impl ModuleClassProperty {
  pub(crate) fn borrow_mut<F, R>(&self, f: F) -> R
  where
    F: FnOnce(&mut ClassPropertyRegistry) -> R,
  {
    let mut write_lock = self.0.write().unwrap();
    f(&mut write_lock)
  }

  pub(crate) fn borrow<F, R>(&self, f: F) -> R
  where
    F: FnOnce(&ClassPropertyRegistry) -> R,
  {
    let write_lock = self.0.read().unwrap();
    f(&write_lock)
  }
}

#[cfg(not(feature = "noop"))]
static MODULE_REGISTER_CALLBACK: LazyLock<ModuleRegisterCallback> = LazyLock::new(Default::default);
#[cfg(not(feature = "noop"))]
static MODULE_REGISTER_HOOK_CALLBACK: LazyLock<RwLock<Option<ExportRegisterHookCallback>>> =
  LazyLock::new(Default::default);
#[cfg(not(feature = "noop"))]
static MODULE_CLASS_PROPERTIES: LazyLock<ModuleClassProperty> = LazyLock::new(Default::default);
#[cfg(not(feature = "noop"))]
static HAS_DISPOSABLE_CLASSES: AtomicBool = AtomicBool::new(false);
#[cfg(not(feature = "noop"))]
static DISPOSABLE_CLASSES: LazyLock<RwLock<HashMap<TypeId, &'static str, FxBuildHasher>>> =
  LazyLock::new(Default::default);
#[cfg(not(feature = "noop"))]
static MODULE_COUNT: AtomicUsize = AtomicUsize::new(0);
#[cfg(not(feature = "noop"))]
static FIRST_MODULE_REGISTERED: AtomicBool = AtomicBool::new(false);
/// Monotonic, never-dereferenced cookie handed to each `thread_cleanup` env-cleanup-hook
/// registration. The same addon can be (re)loaded into the *same* env (see `unload.spec.js`),
/// and Node's `napi_add_env_cleanup_hook` asserts every `(fn, arg)` pair is unique within an
/// env — so a shared `null` arg would abort on the second load. A distinct cookie per
/// registration keeps the pairs unique; `thread_cleanup` ignores the value.
#[cfg(all(
  any(feature = "tokio_rt", feature = "async-runtime"),
  not(feature = "noop")
))]
static ENV_CLEANUP_HOOK_COOKIE: AtomicUsize = AtomicUsize::new(1);

#[cfg(all(feature = "compat-mode", not(feature = "noop")))]
// compatibility for #[module_exports]
static MODULE_EXPORTS: LazyLock<RwLock<Vec<ModuleExportsCallback>>> =
  LazyLock::new(Default::default);

#[cfg(not(feature = "noop"))]
#[inline]
fn wait_first_thread_registered() {
  while !FIRST_MODULE_REGISTERED.load(Ordering::SeqCst) {
    std::hint::spin_loop();
  }
}

#[doc(hidden)]
#[cfg(all(feature = "compat-mode", not(feature = "noop")))]
// compatibility for #[module_exports]
pub fn register_module_exports(callback: ModuleExportsCallback) {
  MODULE_EXPORTS
    .write()
    .expect("Register module exports failed")
    .push(callback);
}

#[cfg(feature = "noop")]
#[doc(hidden)]
pub fn register_module_exports(_: ModuleExportsCallback) {}

#[cfg(not(feature = "noop"))]
#[doc(hidden)]
pub fn register_module_export(
  js_mod: Option<&'static str>,
  name: &'static str,
  cb: ExportRegisterCallback,
) {
  MODULE_REGISTER_CALLBACK
    .write()
    .expect("Register module export failed")
    .push((js_mod, (name, cb)));
}

#[cfg(feature = "noop")]
#[doc(hidden)]
pub fn register_module_export(
  _js_mod: Option<&'static str>,
  _name: &'static str,
  _cb: ExportRegisterCallback,
) {
}

#[cfg(not(feature = "noop"))]
#[doc(hidden)]
pub fn register_module_export_hook(cb: ExportRegisterHookCallback) {
  let mut inner = MODULE_REGISTER_HOOK_CALLBACK
    .write()
    .expect("Write MODULE_REGISTER_HOOK_CALLBACK failed");
  *inner = Some(cb);
}

#[cfg(feature = "noop")]
#[doc(hidden)]
pub fn register_module_export_hook(_cb: ExportRegisterHookCallback) {}

/// The constructor reference of the `#[napi]` class `js_name` (its JS name with a trailing
/// NUL) that this addon defined in `env`.
///
/// Every load of the addon (`process.dlopen` twice, a cache-busted `require`, a hardlinked
/// `.node`, Electron frames) gets its own env and defines its own classes, so the lookup is by
/// env: a load builds, validates and checks instances of its own classes only. `None` when
/// `env` has no live registration (never registered, or already torn down) or that load
/// defined no such class.
#[doc(hidden)]
pub fn get_class_constructor_in_env(
  env: sys::napi_env,
  js_name: &'static str,
) -> Option<sys::napi_ref> {
  crate::bindgen_runtime::env_registration::class_constructor_in_env(env, js_name)
}

/// Legacy lookup, for code generated by napi-derive older than `get_class_constructor_in_env`.
///
/// Returns the constructor reference of class `js_name` from the newest live registration of
/// this addon on the current thread. When the addon is loaded into several envs on one thread,
/// that can be another env's class, so old generated code can still mix up two loads' classes.
/// It never returns a deleted reference: a registration is removed from the lookups before its
/// references are deleted at env teardown.
#[doc(hidden)]
pub fn get_class_constructor(js_name: &'static str) -> Option<sys::napi_ref> {
  crate::bindgen_runtime::env_registration::class_constructor_on_thread(js_name)
}

#[cfg(not(feature = "noop"))]
#[doc(hidden)]
pub fn register_class(
  rust_type_id: TypeId,
  js_mod: Option<&'static str>,
  js_name: &'static str,
  props: Vec<Property>,
  implement_iterator: bool,
) {
  // Worker threads read this registry, and closure owners and retained JS values
  // are not thread-safe.
  #[cfg(feature = "napi5")]
  assert!(
    !props.iter().any(|prop| prop.has_owned_closure()),
    "register_class does not accept closure-backed properties"
  );
  assert!(
    !props.iter().any(|prop| prop.has_js_value()),
    "register_class does not accept properties with JS values or names"
  );
  MODULE_CLASS_PROPERTIES.borrow_mut(|inner| {
    let val = inner.entry(rust_type_id).or_default();
    let val = val.entry(js_mod).or_insert_with(|| ClassRegistration {
      js_name,
      props: Vec::new(),
      implement_iterator,
    });
    val.js_name = js_name;
    val.implement_iterator |= implement_iterator;
    val.props.extend(props);
  });
}

#[cfg(feature = "noop")]
#[doc(hidden)]
#[allow(unused_variables)]
pub fn register_class(
  rust_type_id: TypeId,
  js_mod: Option<&'static str>,
  js_name: &'static str,
  props: Vec<Property>,
  implement_iterator: bool,
) {
}

#[cfg(not(feature = "noop"))]
#[doc(hidden)]
pub fn register_disposable_class(rust_type_id: TypeId, js_name: &'static str) {
  DISPOSABLE_CLASSES
    .write()
    .unwrap_or_else(std::sync::PoisonError::into_inner)
    .insert(rust_type_id, js_name);
  HAS_DISPOSABLE_CLASSES.store(true, Ordering::Release);
}

#[cfg(feature = "noop")]
#[doc(hidden)]
pub fn register_disposable_class(_rust_type_id: TypeId, _js_name: &'static str) {}

#[cfg(not(feature = "noop"))]
#[inline]
pub(crate) fn disposable_class_js_name<T: ?Sized>() -> Option<&'static str> {
  if !HAS_DISPOSABLE_CLASSES.load(Ordering::Acquire) {
    return None;
  }
  let type_id = crate::bindgen_runtime::class_identity::type_id_of::<T>();
  DISPOSABLE_CLASSES
    .read()
    .unwrap_or_else(std::sync::PoisonError::into_inner)
    .get(&type_id)
    .copied()
}

#[cfg(feature = "noop")]
#[allow(clippy::extra_unused_type_parameters)]
#[inline]
pub(crate) fn disposable_class_js_name<T: ?Sized>() -> Option<&'static str> {
  None
}

#[inline]
pub(crate) fn is_disposable_class<T: ?Sized>() -> bool {
  disposable_class_js_name::<T>().is_some()
}

#[cfg(not(feature = "noop"))]
#[no_mangle]
/// Register the n-api module exports.
///
/// # Safety
/// This method is meant to be called by Node.js while importing the n-api module.
/// Only call this method if the current module is **not** imported by a node-like runtime.
///
/// Arguments `env` and `exports` must **not** be null.
pub unsafe extern "C" fn napi_register_module_v1(
  env: sys::napi_env,
  exports: sys::napi_value,
) -> sys::napi_value {
  #[cfg(any(
    target_env = "msvc",
    all(not(target_family = "wasm"), feature = "dyn-symbols")
  ))]
  unsafe {
    sys::setup();
  }
  // A disposal that began and was never finished (a host that walked away between the phases)
  // must not make the new environment's first `begin` a no-op, leave it dispatching into a
  // backend that already stopped, or hand it a raised barrier and a mailbox holding the previous
  // environment's cancellations. This runs before any module-init callback, so no addon code can
  // observe the half-unwound state in between — and before the latch release below, so the
  // runtime stays refused for the whole of it (see `tokio_runtime::wasm_disposal::WASM_ENV_DISPOSING`).
  //
  // Two outcomes, neither of which joins: with no backend work pending it completes the
  // abandoned phase 2 and registration continues; with work still pending it cannot complete
  // anything without blocking this thread forever, so it leaves the owed `finish` standing and
  // registration fails loudly instead. See `unwind_abandoned_wasm_env_cleanup`.
  #[cfg(all(
    target_family = "wasm",
    not(feature = "noop"),
    any(feature = "tokio_rt", feature = "async-runtime"),
    feature = "napi4"
  ))]
  if let Err(message) = unwind_abandoned_wasm_env_cleanup() {
    unsafe { sys::napi_throw_error(env, ptr::null_mut(), message.as_ptr()) };
    return ptr::null_mut();
  }
  // A new environment is registering this addon image, so whatever disposal latched the runtime
  // against restart is over. This is the only release point, and the only one that is safe:
  // emnapi runs module registration on the main thread only, so a `wasm32-wasip1-threads` worker
  // sharing this linear memory can never reach it mid-disposal. See
  // `tokio_runtime::wasm_disposal::WASM_ENV_DISPOSING`.
  #[cfg(all(
    target_family = "wasm",
    any(feature = "tokio_rt", feature = "async-runtime"),
    feature = "napi4"
  ))]
  crate::tokio_runtime::release_wasm_env_disposal_latch();
  #[cfg(feature = "node_version_detect")]
  {
    NODE_VERSION.get_or_init(|| {
      let mut node_version = MaybeUninit::uninit();
      check_status_or_throw!(
        env,
        unsafe { sys::napi_get_node_version(env, node_version.as_mut_ptr()) },
        "Failed to get node version"
      );
      let node_version = *node_version.assume_init();
      unsafe {
        NODE_VERSION_MAJOR = node_version.major;
        NODE_VERSION_MINOR = node_version.minor;
        NODE_VERSION_PATCH = node_version.patch;
      }
      NodeVersion {
        major: node_version.major,
        minor: node_version.minor,
        patch: node_version.patch,
        release: unsafe { CStr::from_ptr(node_version.release).to_str().unwrap() },
      }
    });
  }

  if MODULE_COUNT.fetch_add(1, Ordering::SeqCst) != 0 {
    wait_first_thread_registered();
  }

  // Create the per-env custom-GC handle (#3357) BEFORE running ANY module-init
  // callback below (the export-register callbacks, `module_register_hook_callback`,
  // and the compat `MODULE_EXPORTS` callbacks). Those callbacks can capture a
  // `Buffer`/`TypedArray` via `from_napi_value`, which looks up this env's handle
  // in its registration record. If the handle were stored afterwards (as it was
  // originally), such a value would record `None`; because `Buffer`/`TypedArray`
  // are `Send`, dropping it later on a non-JS thread would fall through to a direct
  // `napi_reference_unref(env, ..)` on the WRONG thread — the cross-isolate
  // use-after-free this change exists to prevent. `create_custom_gc` only needs a
  // valid `env` (it creates the per-env TSFN with no JS callback and never reads
  // `exports`), so running it this early is safe. It must also run BEFORE
  // `env_registration::begin` below, so the record's cleanup hook (added later)
  // runs before Node's own cleanup for the TSFN (added by its creation).
  #[cfg(feature = "napi4")]
  let custom_gc = create_custom_gc(env);

  // Record this load's per-env state and add the one env cleanup hook that
  // tears it down. Keep this AFTER `create_custom_gc` and BEFORE the first
  // module-init callback: hooks run newest first, so the record's hook then runs
  // after every hook the module's exports add (they can still use the record)
  // and before Node's own custom-GC TSFN cleanup. `None` means teardown cannot
  // be observed, so nothing may be cached for this env, and the load fails: the
  // export callbacks, the classes and the module-init hooks below are skipped,
  // because class lookups read the record. The async runtime and its cleanup hook
  // still run, because `MODULE_COUNT` was already bumped above and
  // `thread_cleanup` is its only decrement.
  let registration = crate::bindgen_runtime::env_registration::begin(env);
  // The record stays marked as registering until this function returns, on every path. How
  // this env's `AsyncTask` promises settle is picked at its first task after that (see
  // `crate::async_work::promise`): the check reads `process.versions`, whose getter may load
  // another addon, and Node holds its addon-loader lock, which is not re-entrant, while this
  // addon registers. Tasks that the module-init callbacks below create take the thenable path.
  let _registering =
    registration.map(crate::bindgen_runtime::env_registration::RegisteringGuard::new);
  if registration.is_none() {
    unsafe {
      sys::napi_throw_error(
        env,
        ptr::null_mut(),
        c"Failed to add env cleanup hook".as_ptr(),
      )
    };
  }

  // Hand the custom-GC handle to the record, which releases the TSFN from its
  // cleanup hook. Without a record nothing would ever release it (and on Node
  // >= 24.13.1, >= 25.4.0 and emnapi it would never be freed), so release it
  // right away instead. No value can capture it, because captures look the
  // handle up in the record: values captured in this env then record no
  // handle, as when `create_custom_gc` fails.
  #[cfg(feature = "napi4")]
  if let Some(custom_gc) = custom_gc {
    let unowned = match registration {
      Some(registration) => {
        crate::bindgen_runtime::env_registration::set_custom_gc(registration, custom_gc).err()
      }
      None => Some(custom_gc),
    };
    if let Some(custom_gc) = unowned {
      unsafe {
        custom_gc.give_up_sentinel(env);
        custom_gc.close(env, sys::ThreadsafeFunctionReleaseMode::abort);
      }
    }
  }

  // Resolve and cache this env's `Reflect.getOwnPropertyDescriptor` pair NOW,
  // at registration, so `Error::from_unknown_without_coercion` never reads
  // `Reflect` off the global object mid-capture. That read is an ordinary
  // `[[Get]]`: user code can redefine `globalThis.Reflect` as an accessor, and
  // a per-capture read would run that accessor — arbitrary user code, free to
  // reenter the addon — while an error is unwinding. Registration is the
  // defined moment where the one unavoidable `[[Get]]` may happen. Best effort:
  // a failure, or no registration record, leaves capture degrading to an empty
  // reason/cause.
  if let Some(registration) = registration {
    crate::error::cache_reflect_intrinsics_for_env(env, registration);
  }

  // Registration keys are compile-time strings. Avoid `RandomState` so WASI module
  // registration does not request randomness during workerd global initialization.
  let mut namespaces = Namespaces::default();

  if registration.is_some() {
    let mut register_callback = MODULE_REGISTER_CALLBACK
      .write()
      .expect("Write MODULE_REGISTER_CALLBACK in napi_register_module_v1 failed");
    register_callback
      .iter_mut()
      .fold(
        HashMap::<
          Option<&'static str>,
          Vec<(&'static str, ExportRegisterCallback)>,
          FxBuildHasher,
        >::with_hasher(FxBuildHasher),
        |mut acc, (js_mod, item)| {
          if let Some(k) = acc.get_mut(js_mod) {
            k.push(*item);
          } else {
            acc.insert(*js_mod, vec![*item]);
          }
          acc
        },
      )
      .iter()
      .for_each(|(js_mod, items)| {
        for (name, callback) in items {
          unsafe {
            if let Err(e) = callback(env)
              .and_then(|v| namespaces.export(env, exports, *js_mod, name, v, "export"))
            {
              JsError::from(e).throw_into(env)
            }
          }
        }
      });
  }

  // Class registration is all or nothing. Each load keeps its classes in its own
  // registration record, which is what every class lookup of that load reads
  // (class-returning exports, strict and `Either` validation, `instance_of`), so a
  // load never reads or replaces another load's classes. A load that fails part way
  // stops at the first failure, deletes the constructor references it made, and
  // leaves its record without classes, so its lookups fail with a clean "Failed to
  // get constructor". The module-init hooks below assume a complete registration
  // and are skipped too; the async runtime and its cleanup hook still run, because
  // `MODULE_COUNT` was already bumped above and `thread_cleanup` is its only
  // decrement.
  //
  // The record's cleanup hook deletes the references at env teardown, after it has
  // removed the record from the lookups.
  let classes_registered = registration.is_some_and(|registration| {
    let mut ctor_refs = Vec::new();
    if let Err(error) = unsafe { register_classes(env, exports, &mut namespaces, &mut ctor_refs) } {
      for (_, ctor_ref) in ctor_refs {
        unsafe { sys::napi_delete_reference(env, ctor_ref) };
      }
      unsafe { JsError::from(error).throw_into(env) };
      return false;
    }
    let mut classes = crate::bindgen_runtime::env_registration::ClassConstructors::default();
    for (js_name, ctor_ref) in ctor_refs {
      // Two classes under one JS name: the last one wins the lookup, as it always
      // did, and the reference nothing can find any more is deleted.
      if let Some(superseded) = classes.insert(js_name, ctor_ref) {
        unsafe { sys::napi_delete_reference(env, superseded) };
      }
    }
    match crate::bindgen_runtime::env_registration::set_classes(registration, classes) {
      Ok(()) => true,
      // Unreachable: the record was created above on this thread and only its own
      // env's teardown removes it.
      Err(classes) => {
        for ctor_ref in classes.into_values() {
          unsafe { sys::napi_delete_reference(env, ctor_ref) };
        }
        unsafe {
          sys::napi_throw_error(
            env,
            ptr::null_mut(),
            c"Failed to record the classes of this addon".as_ptr(),
          )
        };
        false
      }
    }
  });

  // Namespaces go on after every top-level export and class, so a namespace merges into the
  // value exported under its name instead of replacing it, whatever the registration order.
  // Skipped when the classes failed: that path has already thrown, and the load fails.
  let namespaces_attached = classes_registered
    && match unsafe { namespaces.attach(env, exports) } {
      Ok(()) => true,
      Err(error) => {
        unsafe { JsError::from(error).throw_into(env) };
        false
      }
    };

  if namespaces_attached {
    let module_register_hook_callback = MODULE_REGISTER_HOOK_CALLBACK
      .read()
      .expect("Read MODULE_REGISTER_HOOK_CALLBACK failed");
    if let Some(cb) = module_register_hook_callback.as_ref() {
      if let Err(e) = cb(env, exports) {
        JsError::from(e).throw_into(env);
      }
    }

    #[cfg(feature = "compat-mode")]
    {
      let module_exports = MODULE_EXPORTS.read().expect("Read MODULE_EXPORTS failed");
      module_exports.iter().for_each(|callback| unsafe {
        if let Err(e) = callback(env, exports) {
          JsError::from(e).throw_into(env);
        }
      })
    }
  }

  #[cfg(feature = "napi4")]
  {
    // NOTE: `create_custom_gc(env)` is intentionally NOT called here. It now runs
    // earlier in `register` (before any module-init callback) so a value captured
    // during a hook gets a real per-env handle instead of `None` (#3357).
    #[cfg(any(feature = "tokio_rt", feature = "async-runtime"))]
    {
      crate::tokio_runtime::start_async_runtime();
      {
        // Register a cleanup hook for EVERY registration, not just the first one.
        // `MODULE_COUNT` is incremented on every `napi_register_module_v1` call and
        // `thread_cleanup` decrements it once per env teardown, shutting the shared
        // async runtime down only when the count reaches zero (the last live env).
        // A process-wide one-shot gate used to install the hook for the first
        // registration only, so additional or recreated envs (`worker_threads`,
        // Electron renderer reload) bumped the count with no matching cleanup hook:
        // the count never returned to zero and `shutdown_async_runtime` was never
        // called, leaking backend threads/tasks that outlived the addon image.
        //
        // Each registration gets a distinct cookie so repeated loads of the same
        // addon into one env (`unload.spec.js`) don't collide on Node's unique
        // `(fn, arg)` assertion; the cookie is opaque and never dereferenced.
        //
        // wasm uses the hook too (emnapi runs it from `Context.destroy()`), never a
        // finalizer on `exports`: emnapi's finalizer registry would keep the whole
        // instance alive through such a finalizer, so a dropped instance is never
        // collected.
        let cleanup_cookie =
          ENV_CLEANUP_HOOK_COOKIE.fetch_add(1, Ordering::Relaxed) as *mut std::ffi::c_void;
        // Not `sys::`: see `crate::napi_add_env_cleanup_hook`.
        let status =
          unsafe { crate::napi_add_env_cleanup_hook(env, Some(thread_cleanup), cleanup_cookie) };
        check_status_or_throw!(env, status, "Failed to add env cleanup hook");
      }
    }
  }

  FIRST_MODULE_REGISTERED.store(true, Ordering::SeqCst);
  exports
}

/// Defines every registered class and sets it on `exports`, or adds it to the members of
/// its `js_mod` namespace for `Namespaces::attach`.
///
/// Stops at the first failure and returns it without throwing. Every constructor
/// reference made before that point is in `ctor_refs`, so the caller can delete them.
#[cfg(not(feature = "noop"))]
unsafe fn register_classes(
  env: sys::napi_env,
  exports: sys::napi_value,
  namespaces: &mut Namespaces,
  ctor_refs: &mut Vec<(&'static str, sys::napi_ref)>,
) -> Result<()> {
  MODULE_CLASS_PROPERTIES.borrow(|inner| {
    for js_mods in inner.values() {
      for (js_mod, class_registration) in js_mods {
        unsafe {
          let js_name = class_registration.js_name;
          let props = &class_registration.props;
          let (ctor, props): (Vec<_>, Vec<_>) = props.iter().partition(|prop| prop.is_ctor);

          let ctor = ctor
            .first()
            .map(|c| c.raw(env))
            .transpose()?
            .and_then(|c| c.method)
            .unwrap_or(noop);
          let raw_props = props
            .iter()
            .map(|prop| prop.raw(env))
            .collect::<Result<Vec<_>>>()?;

          let js_class_name = CStr::from_bytes_with_nul_unchecked(js_name.as_bytes());
          let mut class_ptr = ptr::null_mut();

          check_status!(
            sys::napi_define_class(
              env,
              js_class_name.as_ptr(),
              js_name.len() as isize - 1,
              Some(ctor),
              ptr::null_mut(),
              raw_props.len(),
              raw_props.as_ptr(),
              &mut class_ptr,
            ),
            "Failed to register class `{}`",
            &js_name,
          )?;

          if class_registration.implement_iterator {
            crate::bindgen_runtime::iterator::setup_iterator_class(env, class_ptr);
            // `setup_iterator_class` throws instead of returning its error.
            let mut is_pending = false;
            check_status!(
              sys::napi_is_exception_pending(env, &mut is_pending),
              "Failed to register class `{}`",
              &js_name,
            )?;
            if is_pending {
              return Err(Error::new(
                Status::PendingException,
                format!("Failed to set up the iterator of class `{}`", js_name),
              ));
            }
          }

          let mut ctor_ref = ptr::null_mut();
          check_status!(
            sys::napi_create_reference(env, class_ptr, 1, &mut ctor_ref),
            "Failed to register class `{}`",
            &js_name,
          )?;

          ctor_refs.push((js_name, ctor_ref));

          // A namespaced class reaches `exports` only in `Namespaces::attach`, so it is
          // never left on `exports` when a later class fails.
          namespaces.export(env, exports, *js_mod, js_name, class_ptr, "class")?;
        }
      }
    }
    Ok(())
  })
}

#[cfg(not(feature = "noop"))]
pub(crate) unsafe extern "C" fn noop(
  env: sys::napi_env,
  _info: sys::napi_callback_info,
) -> sys::napi_value {
  if !crate::bindgen_runtime::___CALL_FROM_FACTORY.with(|s| s.get()) {
    unsafe {
      sys::napi_throw_error(
        env,
        ptr::null_mut(),
        c"Class contains no `constructor`, can not new it!".as_ptr(),
      );
    }
  }
  ptr::null_mut()
}

#[cfg(all(
  not(feature = "noop"),
  any(feature = "tokio_rt", feature = "async-runtime"),
  feature = "napi4"
))]
unsafe extern "C" fn thread_cleanup(_data: *mut std::ffi::c_void) {
  if MODULE_COUNT.fetch_sub(1, Ordering::Relaxed) == 1 {
    crate::tokio_runtime::shutdown_async_runtime();
  }
}
