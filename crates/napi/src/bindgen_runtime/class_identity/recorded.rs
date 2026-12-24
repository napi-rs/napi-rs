use std::{
  any::TypeId,
  cell::RefCell,
  collections::HashMap,
  ffi::c_void,
  num::NonZeroU32,
  sync::{LazyLock, Mutex},
};

use rustc_hash::FxBuildHasher;

use super::{
  is_disposed_sentinel, rejected_class_error, type_id_of, wrong_class_error, DISPOSED_SENTINEL_MAX,
};
use crate::bindgen_runtime::{is_disposable_class, REFERENCE_MAP};

/// The Rust class wrapped at a `REFERENCE_MAP` key. `None` when the entry was
/// added through the public `Reference::add_ref`.
pub(crate) type ClassId = Option<NonZeroU32>;

const MAX_CLASS_IDS: usize = 65_536;

#[derive(Default)]
struct ClassRegistry {
  type_ids: Vec<TypeId>,
  indices: HashMap<TypeId, NonZeroU32, FxBuildHasher>,
}

/// Append-only so an ID remains valid for every `REFERENCE_MAP` entry that
/// recorded it, including entries retained after their wrapped value dropped.
static CLASS_REGISTRY: LazyLock<Mutex<ClassRegistry>> =
  LazyLock::new(|| Mutex::new(ClassRegistry::default()));

thread_local! {
  static CLASS_REGISTRY_CACHE: RefCell<ClassRegistry> = RefCell::new(ClassRegistry::default());
}

fn cached_class_id(type_id: TypeId) -> crate::Result<ClassId> {
  if let Some(class_id) =
    CLASS_REGISTRY_CACHE.with(|cache| cache.borrow().indices.get(&type_id).copied())
  {
    return Ok(Some(class_id));
  }
  let class_id = intern_class_id(&CLASS_REGISTRY, type_id, MAX_CLASS_IDS)?;
  if let Some(id) = class_id {
    // Best effort: the ID is already interned, so a failed reserve only skips caching.
    CLASS_REGISTRY_CACHE.with(|cache| {
      let mut cache = cache.borrow_mut();
      if cache.indices.try_reserve(1).is_ok() {
        cache.indices.insert(type_id, id);
      }
    });
  }
  Ok(class_id)
}

fn cached_class_type_id(index: usize) -> Option<TypeId> {
  CLASS_REGISTRY_CACHE.with(|cache| {
    if let Some(type_id) = cache.borrow().type_ids.get(index) {
      return Some(*type_id);
    }
    let mut cache = cache.borrow_mut();
    let registry = CLASS_REGISTRY.lock().unwrap();
    // The registry only appends, so the cache is a prefix of it: copy the new tail.
    let cached = cache.type_ids.len();
    if cache
      .type_ids
      .try_reserve(registry.type_ids.len() - cached)
      .is_err()
    {
      return registry.type_ids.get(index).copied();
    }
    cache
      .type_ids
      .extend_from_slice(&registry.type_ids[cached..]);
    cache.type_ids.get(index).copied()
  })
}

fn class_registry_full() -> crate::Error {
  crate::Error::new(
    crate::Status::GenericFailure,
    "N-API class identity registry is full",
  )
}

fn class_registry_allocation_failure() -> crate::Error {
  // The registry just failed to allocate; keep the error path allocation-free.
  crate::Error::from_status(crate::Status::GenericFailure)
}

fn intern_class_id(
  registry: &Mutex<ClassRegistry>,
  type_id: TypeId,
  capacity: usize,
) -> crate::Result<ClassId> {
  let mut registry = registry.lock().unwrap();
  if let Some(class_id) = registry.indices.get(&type_id) {
    return Ok(Some(*class_id));
  }
  if registry.type_ids.len() >= capacity {
    return Err(class_registry_full());
  }
  registry
    .type_ids
    .try_reserve(1)
    .map_err(|_| class_registry_allocation_failure())?;
  registry
    .indices
    .try_reserve(1)
    .map_err(|_| class_registry_allocation_failure())?;
  let class_id =
    NonZeroU32::new(u32::try_from(registry.type_ids.len() + 1).map_err(|_| class_registry_full())?)
      .ok_or_else(class_registry_full)?;
  registry.type_ids.push(type_id);
  registry.indices.insert(type_id, class_id);
  Ok(Some(class_id))
}

/// The [`ClassId`] recorded when the runtime wraps a `T`.
#[inline(always)]
pub(crate) fn class_id_of<T: 'static>() -> crate::Result<ClassId> {
  cached_class_id(TypeId::of::<T>())
}

/// The sentinel `[Symbol.dispose]()` wraps onto a disposed instance of the class
/// with `class_id`: `3, 5, ..., 0xffd` for IDs `1..=2046`. Larger IDs share
/// `0xfff`, so for those classes a disposed instance of another such class is
/// reported as disposed instead of as the wrong class. Methods and accessors
/// throw either way, but `[Symbol.dispose]()` returns `undefined` for a disposed
/// receiver, so on these builds `A.prototype[Symbol.dispose].call(disposedB)`
/// returns `undefined` instead of throwing when both IDs are 2047 or larger.
/// Nothing is read or freed in that case.
pub(crate) fn disposed_sentinel(class_id: NonZeroU32) -> *mut c_void {
  let index = class_id.get() as usize;
  let addr = if index < DISPOSED_SENTINEL_MAX / 2 {
    2 * index + 1
  } else {
    DISPOSED_SENTINEL_MAX
  };
  addr as *mut c_void
}

pub(crate) fn is_disposed_sentinel_of<T: ?Sized>(wrapped: *mut c_void) -> bool {
  is_disposed_sentinel(wrapped)
    && existing_class_id_of::<T>().is_some_and(|class_id| wrapped == disposed_sentinel(class_id))
}

/// Check that `wrapped`, a `napi_unwrap` result, may be cast to `*mut T`.
/// `wrapped` is only used as a map key and for address checks; it is never read.
#[cfg(test)]
fn check_class_identity_with_registry<T>(
  registry: &Mutex<ClassRegistry>,
  wrapped: *mut c_void,
  class_name: fn() -> &'static str,
) -> crate::Result<()> {
  check_class_identity_with::<T>(wrapped, class_name, |index| {
    registry.lock().unwrap().type_ids.get(index).copied()
  })
}

#[inline]
fn check_class_identity_with<T>(
  wrapped: *mut c_void,
  class_name: fn() -> &'static str,
  registered_type_id: impl FnOnce(usize) -> Option<TypeId>,
) -> crate::Result<()> {
  // No byte is read through a zero-sized non-disposable `T`. Zero-sized
  // instances can also share one dangling key (older `napi-derive` output, or a
  // zero-sized class aligned above 1), so the recorded class may belong to
  // another instance. Disposable ZSTs always get unique `alloc_class_value`
  // keys and recorded class IDs, so check them strictly too.
  if std::mem::size_of::<T>() == 0 && !is_disposable_class::<T>() {
    // A disposed sentinel is odd, so it is misaligned for a ZST aligned above 1.
    if is_disposed_sentinel(wrapped) {
      return Err(rejected_class_error::<T>(wrapped, class_name));
    }
    return Ok(());
  }
  let recorded =
    REFERENCE_MAP.with(|cell| cell.borrow_mut(|map| map.get(&wrapped).map(|entry| entry.class_id)));
  let is_t = match recorded {
    Some(Some(class_id)) => registered_type_id(class_id.get() as usize - 1)
      .is_some_and(|registered| registered == type_id_of::<T>()),
    // `#[napi(disposable)]` classes can only be wrapped by this addon's class
    // glue and always record `Some(class_id)` in `REFERENCE_MAP`. Reject
    // untracked / foreign `napi_wrap` pointers so prototype spoofing cannot
    // cause type confusion on wasm or pre-`napi8` builds. Looked up only here,
    // off the path of a recorded instance.
    _ if is_disposable_class::<T>() => false,
    // Not wrapped by this copy's class glue (a second loaded copy of the addon,
    // `wrap_and_tag`, hand-written `napi_wrap`): accepted as before. A live `T`
    // is never in the null page or misaligned; such a pointer is the dangling
    // pointer of a zero-sized class whose shared entry is gone, or the sentinel
    // of a disposed instance.
    _ => {
      let addr = wrapped as usize;
      addr >= 4096 && addr.is_multiple_of(std::mem::align_of::<T>())
    }
  };
  if is_t {
    Ok(())
  } else {
    Err(rejected_class_error::<T>(wrapped, class_name))
  }
}

#[inline]
pub(crate) fn check_class_identity<T>(
  wrapped: *mut c_void,
  class_name: fn() -> &'static str,
) -> crate::Result<()> {
  check_class_identity_with::<T>(wrapped, class_name, cached_class_type_id)
}

/// Strict class identity check for opt-in `#[napi(copy)]` classes on builds
/// without object type tags: accepts ONLY a live recorded `Some(class_id)` in
/// `REFERENCE_MAP` matching `T` (including for ZSTs). Untracked/foreign wraps
/// (`Object::wrap`, hand-written `napi_wrap`) and mismatched classes are
/// rejected before reading `*value`.
#[inline]
pub(crate) fn check_class_identity_strict<T>(
  wrapped: *mut c_void,
  class_name: fn() -> &'static str,
) -> crate::Result<()> {
  let recorded =
    REFERENCE_MAP.with(|cell| cell.borrow_mut(|map| map.get(&wrapped).map(|entry| entry.class_id)));
  let is_t = matches!(
    recorded,
    Some(Some(class_id))
      if cached_class_type_id(class_id.get() as usize - 1)
        .is_some_and(|registered| registered == type_id_of::<T>())
  );
  if is_t {
    Ok(())
  } else {
    Err(rejected_class_error::<T>(wrapped, class_name))
  }
}

/// Look up the already-interned `NonZeroU32` class ID of `T`, if any.
/// Does not intern a new ID: if `T` has never been wrapped, no instance of `T`
/// can have been disposed.
pub(crate) fn existing_class_id_of<T: ?Sized>() -> Option<NonZeroU32> {
  let type_id = type_id_of::<T>();
  if let Some(id) = CLASS_REGISTRY_CACHE.with(|cache| cache.borrow().indices.get(&type_id).copied())
  {
    return Some(id);
  }
  let id = CLASS_REGISTRY
    .lock()
    .unwrap_or_else(std::sync::PoisonError::into_inner)
    .indices
    .get(&type_id)
    .copied()?;
  CLASS_REGISTRY_CACHE.with(|cache| {
    let mut cache = cache.borrow_mut();
    if cache.indices.try_reserve(1).is_ok() {
      cache.indices.insert(type_id, id);
    }
  });
  Some(id)
}

/// Strict class identity check for `[Symbol.dispose]()` on builds without
/// object type tags: accepts ONLY a recorded `Some(class_id)` in `REFERENCE_MAP`
/// matching `T` (including for ZSTs). Missing/untracked entries (such as
/// `JsObjectValue::wrap`, `PromiseRaw`, or foreign addons) and mismatched
/// classes are rejected so prototype spoofing can never call
/// `finalize_class_instance::<T>` on a foreign wrapped pointer.
pub(crate) fn check_class_identity_for_dispose<T>(
  wrapped: *mut c_void,
  class_name: &str,
) -> crate::Result<NonZeroU32> {
  let recorded =
    REFERENCE_MAP.with(|cell| cell.borrow_mut(|map| map.get(&wrapped).map(|entry| entry.class_id)));
  match recorded {
    Some(Some(class_id))
      if cached_class_type_id(class_id.get() as usize - 1)
        .is_some_and(|registered| registered == type_id_of::<T>()) =>
    {
      Ok(class_id)
    }
    _ => Err(wrong_class_error(class_name)),
  }
}

#[cfg(test)]
mod tests {
  use std::{any::TypeId, ffi::c_void, sync::Mutex};

  use super::{
    cached_class_type_id, check_class_identity, check_class_identity_with_registry, class_id_of,
    intern_class_id, ClassId, ClassRegistry, CLASS_REGISTRY, CLASS_REGISTRY_CACHE,
  };
  use crate::bindgen_runtime::{class_identity::short_type_name, RefEntry, REFERENCE_MAP};
  use crate::Status;

  struct ClassA(#[allow(dead_code)] u64);
  struct ClassB(#[allow(dead_code)] u64);
  struct WithLifetime<'a>(#[allow(dead_code)] &'a u64);
  struct Empty;

  fn record(wrapped: *mut c_void, class_id: ClassId) {
    let info = (wrapped, std::ptr::null_mut(), std::ptr::null());
    REFERENCE_MAP.with(|cell| {
      cell.borrow_mut(|map| {
        map.insert(
          wrapped,
          RefEntry {
            info,
            class_id,
            disposed: false,
          },
        )
      })
    });
  }

  fn forget(wrapped: *mut c_void) {
    REFERENCE_MAP.with(|cell| cell.borrow_mut(|map| map.remove(&wrapped)));
  }

  fn name() -> &'static str {
    "ClassB"
  }

  #[test]
  fn recorded_class_must_match() {
    let mut value = ClassA(1);
    let wrapped: *mut c_void = (&mut value as *mut ClassA).cast();
    record(wrapped, class_id_of::<ClassA>().unwrap());
    assert!(check_class_identity::<ClassA>(wrapped, name).is_ok());
    let err = check_class_identity::<ClassB>(wrapped, name).unwrap_err();
    assert_eq!(err.status, Status::InvalidArg);
    assert_eq!(err.reason, "Value is not an instance of class `ClassB`");
    // No byte is read through a zero-sized class.
    assert!(check_class_identity::<Empty>(wrapped, name).is_ok());

    // Lifetimes do not change the class.
    record(wrapped, class_id_of::<WithLifetime<'static>>().unwrap());
    assert!(check_class_identity::<WithLifetime<'_>>(wrapped, name).is_ok());
    assert!(check_class_identity::<ClassA>(wrapped, name).is_err());
    forget(wrapped);
  }

  #[test]
  fn unrecorded_class_is_accepted_unless_it_cannot_be_a_value() {
    let mut value = ClassB(1);
    let wrapped: *mut c_void = (&mut value as *mut ClassB).cast();
    assert!(check_class_identity::<ClassB>(wrapped, name).is_ok());
    // Entry added through the public `Reference::add_ref`.
    record(wrapped, None);
    assert!(check_class_identity::<ClassB>(wrapped, name).is_ok());
    forget(wrapped);

    let dangling = std::ptr::NonNull::<Empty>::dangling().as_ptr().cast();
    assert!(check_class_identity::<ClassB>(dangling, name).is_err());
    assert!(check_class_identity::<ClassB>(wrapped.wrapping_byte_add(1), name).is_err());
  }

  #[test]
  fn class_ids_are_compact_and_stable() {
    assert_eq!(std::mem::size_of::<ClassId>(), 4);
    assert_eq!(
      class_id_of::<ClassA>().unwrap(),
      class_id_of::<ClassA>().unwrap()
    );
    assert_ne!(
      class_id_of::<ClassA>().unwrap(),
      class_id_of::<ClassB>().unwrap()
    );
  }

  #[test]
  fn capacity_failure_leaves_registry_usable() {
    let registry = Mutex::new(ClassRegistry::default());
    let mut value = ClassA(1);
    let wrapped: *mut c_void = (&mut value as *mut ClassA).cast();
    let class_a = intern_class_id(&registry, TypeId::of::<ClassA>(), 1).unwrap();
    record(wrapped, class_a);

    let err = intern_class_id(&registry, TypeId::of::<ClassB>(), 1).unwrap_err();
    assert_eq!(err.status, Status::GenericFailure);
    assert_eq!(err.reason, "N-API class identity registry is full");
    assert!(registry.lock().is_ok());

    assert_eq!(
      intern_class_id(&registry, TypeId::of::<ClassA>(), 1).unwrap(),
      class_a
    );
    assert!(check_class_identity_with_registry::<ClassA>(&registry, wrapped, name).is_ok());
    assert!(check_class_identity_with_registry::<ClassB>(&registry, wrapped, name).is_err());
    forget(wrapped);
  }

  #[test]
  fn thread_cache_resolves_classes_registered_after_it_was_filled() {
    struct Early(#[allow(dead_code)] u64);
    struct Late(#[allow(dead_code)] u64);
    std::thread::spawn(|| {
      let early = class_id_of::<Early>().unwrap().unwrap();
      // Fills this thread's cache with the registry as it is now.
      assert_eq!(
        cached_class_type_id(early.get() as usize - 1),
        Some(TypeId::of::<Early>())
      );
      // Registered by another thread, so this thread's cache misses it.
      let late = std::thread::spawn(|| class_id_of::<Late>().unwrap().unwrap())
        .join()
        .unwrap();
      assert_eq!(
        cached_class_type_id(late.get() as usize - 1),
        Some(TypeId::of::<Late>())
      );
      assert_eq!(
        cached_class_type_id(early.get() as usize - 1),
        Some(TypeId::of::<Early>())
      );
      let registry = CLASS_REGISTRY.lock().unwrap().type_ids.clone();
      CLASS_REGISTRY_CACHE.with(|cache| {
        let cache = cache.borrow();
        assert_eq!(cache.type_ids[..], registry[..cache.type_ids.len()]);
      });
      assert_eq!(class_id_of::<Late>().unwrap(), Some(late));

      let mut value = Late(1);
      let wrapped: *mut c_void = (&mut value as *mut Late).cast();
      record(wrapped, Some(late));
      assert!(check_class_identity::<Late>(wrapped, name).is_ok());
      assert!(check_class_identity::<Early>(wrapped, name).is_err());
      forget(wrapped);
    })
    .join()
    .unwrap();
  }

  #[test]
  fn short_type_name_drops_the_module_path() {
    assert_eq!(short_type_name::<ClassA>(), "ClassA");
    assert_eq!(short_type_name::<WithLifetime<'static>>(), "WithLifetime");
  }

  #[test]
  fn dispose_identity_requires_matching_recorded_class() {
    use super::{check_class_identity_for_dispose, existing_class_id_of};

    struct UnwrappedNeverUsed;
    assert!(existing_class_id_of::<UnwrappedNeverUsed>().is_none());

    let mut value = ClassA(1);
    let wrapped: *mut c_void = (&mut value as *mut ClassA).cast();

    // Untracked pointer (e.g. `env.wrap` / foreign addon) is rejected.
    assert!(check_class_identity_for_dispose::<ClassA>(wrapped, "ClassA").is_err());

    // Entry with `class_id: None` (`Reference::add_ref`) is rejected.
    record(wrapped, None);
    assert!(check_class_identity_for_dispose::<ClassA>(wrapped, "ClassA").is_err());

    // Recorded `ClassA` matches `ClassA`, rejects `ClassB` and ZST `Empty`.
    let class_a_id = class_id_of::<ClassA>().unwrap();
    record(wrapped, class_a_id);
    assert_eq!(
      check_class_identity_for_dispose::<ClassA>(wrapped, "ClassA").unwrap(),
      class_a_id.unwrap()
    );
    assert_eq!(existing_class_id_of::<ClassA>(), class_a_id);
    assert!(check_class_identity_for_dispose::<ClassB>(wrapped, "ClassB").is_err());
    assert!(check_class_identity_for_dispose::<Empty>(wrapped, "Empty").is_err());

    // Recorded ZST `Empty` matches `Empty` and rejects `ClassA`.
    let empty_id = class_id_of::<Empty>().unwrap();
    record(wrapped, empty_id);
    assert_eq!(
      check_class_identity_for_dispose::<Empty>(wrapped, "Empty").unwrap(),
      empty_id.unwrap()
    );
    assert!(check_class_identity_for_dispose::<ClassA>(wrapped, "ClassA").is_err());

    forget(wrapped);

    // `check_class_identity` also rejects untracked / foreign pointers for
    // `#[napi(disposable)]` classes (including disposable ZSTs). Under `noop`,
    // `register_disposable_class` does nothing, so no class is disposable.
    #[cfg(not(feature = "noop"))]
    {
      struct DisposableA(#[allow(dead_code)] u64);
      struct DisposableEmpty;
      crate::bindgen_runtime::register_disposable_class(TypeId::of::<DisposableA>(), "DisposableA");
      crate::bindgen_runtime::register_disposable_class(
        TypeId::of::<DisposableEmpty>(),
        "DisposableEmpty",
      );

      let mut disp_val = DisposableA(1);
      let disp_ptr: *mut c_void = (&mut disp_val as *mut DisposableA).cast();
      assert!(check_class_identity::<DisposableA>(disp_ptr, || "DisposableA").is_err());
      assert!(check_class_identity::<DisposableEmpty>(disp_ptr, || "DisposableEmpty").is_err());

      record(disp_ptr, None);
      assert!(check_class_identity::<DisposableA>(disp_ptr, || "DisposableA").is_err());
      assert!(check_class_identity::<DisposableEmpty>(disp_ptr, || "DisposableEmpty").is_err());

      let disp_a_id = class_id_of::<DisposableA>().unwrap();
      record(disp_ptr, disp_a_id);
      assert!(check_class_identity::<DisposableA>(disp_ptr, || "DisposableA").is_ok());
      assert!(check_class_identity::<DisposableEmpty>(disp_ptr, || "DisposableEmpty").is_err());

      let disp_empty_id = class_id_of::<DisposableEmpty>().unwrap();
      record(disp_ptr, disp_empty_id);
      assert!(check_class_identity::<DisposableEmpty>(disp_ptr, || "DisposableEmpty").is_ok());
      assert!(check_class_identity::<DisposableA>(disp_ptr, || "DisposableA").is_err());

      forget(disp_ptr);
    }
  }

  #[test]
  fn disposed_sentinels_are_never_class_values_and_name_their_class() {
    use std::num::NonZeroU32;

    use super::{disposed_sentinel, is_disposed_sentinel, is_disposed_sentinel_of};

    let sentinel_of = |id: u32| disposed_sentinel(NonZeroU32::new(id).unwrap());
    // Odd values in the null page: never an allocation, never the dangling
    // pointer of a zero-sized class (a power of two).
    for id in [1, 2, 2046, 2047, 65_536] {
      let sentinel = sentinel_of(id);
      assert!(is_disposed_sentinel(sentinel));
      assert_eq!(sentinel as usize & 1, 1);
      assert!((3..4096).contains(&(sentinel as usize)));
    }
    assert_eq!(sentinel_of(1) as usize, 3);
    assert_eq!(sentinel_of(2046) as usize, 0xffd);
    assert_eq!(sentinel_of(2047) as usize, 0xfff);
    assert_eq!(sentinel_of(65_536) as usize, 0xfff);
    for addr in [0usize, 1, 2, 8, 16, 4096, 0x1001] {
      assert!(!is_disposed_sentinel(addr as *mut c_void));
    }

    struct SentinelA(#[allow(dead_code)] u64);
    struct SentinelB(#[allow(dead_code)] u64);
    crate::bindgen_runtime::register_disposable_class(TypeId::of::<SentinelA>(), "SentinelA");
    crate::bindgen_runtime::register_disposable_class(TypeId::of::<SentinelB>(), "SentinelB");
    let a = disposed_sentinel(class_id_of::<SentinelA>().unwrap().unwrap());
    let b = disposed_sentinel(class_id_of::<SentinelB>().unwrap().unwrap());
    assert_ne!(a, b);
    assert!(is_disposed_sentinel_of::<SentinelA>(a));
    assert!(!is_disposed_sentinel_of::<SentinelA>(b));

    // A disposed `SentinelA` is reported as disposed to `SentinelA` and as the
    // wrong class to every other class, including zero-sized ones. Under
    // `noop`, `register_disposable_class` does nothing, so the class has no
    // disposable name and `SentinelA` gets the wrong-class message too.
    let err = check_class_identity::<SentinelA>(a, || "SentinelA").unwrap_err();
    assert_eq!(err.status, Status::InvalidArg);
    #[cfg(not(feature = "noop"))]
    assert_eq!(
      err.reason,
      "Instance of `SentinelA` has already been disposed"
    );
    #[cfg(feature = "noop")]
    assert_eq!(err.reason, "Value is not an instance of class `SentinelA`");
    let err = check_class_identity::<SentinelB>(a, || "SentinelB").unwrap_err();
    assert_eq!(err.reason, "Value is not an instance of class `SentinelB`");
    let err = check_class_identity::<ClassA>(a, || "ClassA").unwrap_err();
    assert_eq!(err.reason, "Value is not an instance of class `ClassA`");
    let err = check_class_identity::<Empty>(a, || "Empty").unwrap_err();
    assert_eq!(err.reason, "Value is not an instance of class `Empty`");
  }
}
