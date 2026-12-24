use super::*;

#[test]
fn native_borrows_reject_aliasing_and_release_on_drop() {
  let mut value = 1u32;
  let value_ptr = &mut value as *mut u32;
  let shared = acquire_native_borrow(value_ptr, false).unwrap();
  let second_shared = acquire_native_borrow(value_ptr, false).unwrap();
  assert!(acquire_native_borrow(value_ptr, true).is_err());
  drop(second_shared);
  drop(shared);

  let exclusive = acquire_native_borrow(value_ptr, true).unwrap();
  assert!(acquire_native_borrow(value_ptr, false).is_err());
  assert!(acquire_native_borrow(value_ptr, true).is_err());
  drop(exclusive);

  assert!(acquire_native_borrow(value_ptr, true).is_ok());
}

struct TestRecordedClassGuard {
  #[cfg(not(all(feature = "napi8", not(target_family = "wasm"))))]
  ptr: *mut c_void,
}

impl TestRecordedClassGuard {
  fn register<T: 'static>(ptr: *mut T) -> Self {
    #[cfg(not(all(feature = "napi8", not(target_family = "wasm"))))]
    {
      let raw = ptr.cast::<c_void>();
      let class_id = crate::bindgen_runtime::class_id_of::<T>().unwrap();
      crate::bindgen_runtime::REFERENCE_MAP.with(|cell| {
        cell.borrow_mut(|map| {
          map.insert(
            raw,
            crate::bindgen_runtime::RefEntry {
              info: (raw, ptr::null_mut(), ptr::null()),
              class_id,
              disposed: false,
            },
          );
        });
      });
      Self { ptr: raw }
    }
    #[cfg(all(feature = "napi8", not(target_family = "wasm")))]
    {
      let _ = ptr;
      Self {}
    }
  }
}

impl Drop for TestRecordedClassGuard {
  fn drop(&mut self) {
    #[cfg(not(all(feature = "napi8", not(target_family = "wasm"))))]
    crate::bindgen_runtime::REFERENCE_MAP.with(|cell| {
      cell.borrow_mut(|map| {
        map.remove(&self.ptr);
      });
    });
  }
}

#[test]
fn read_native_copy_works_without_scope_and_behind_barrier() {
  let mut value = 42u32;
  let value_ptr = &mut value as *mut u32;
  let _recorded = TestRecordedClassGuard::register(value_ptr);

  // Empty TLS stack (outside any callback scope).
  let copied = unsafe { read_native_copy(value_ptr, || "CopyU32") }.unwrap();
  assert_eq!(copied, 42);

  // Behind a NativeBorrowBarrier (default ctor, field setter, callback body, Promise, etc.).
  let _barrier = NativeBorrowBarrier::new();
  let copied = unsafe { read_native_copy(value_ptr, || "CopyU32") }.unwrap();
  assert_eq!(copied, 42);
  // Leaves no borrow active, so an exclusive borrow succeeds immediately.
  let exclusive = acquire_native_borrow(value_ptr, true).unwrap();
  drop(exclusive);
}

#[test]
fn read_native_copy_respects_borrows_and_does_not_mutate_scope() {
  let mut value = 17u32;
  let value_ptr = &mut value as *mut u32;
  let _recorded = TestRecordedClassGuard::register(value_ptr);

  // Sync scope: does not allocate storage or register any guard/value.
  {
    let _sync_scope = unsafe { NativeBorrowScope::new() };
    let copied = unsafe { read_native_copy(value_ptr, || "CopyU32") }.unwrap();
    assert_eq!(copied, 17);
    let storage_is_unallocated = NATIVE_BORROW_SCOPES
      .with(|scopes| matches!(scopes.borrow().last(), Some(ScopeEntry::Collecting(None))));
    assert!(storage_is_unallocated);
  }

  // Async scope: does not register a guard, root, or capture custom_gc.
  let _scope = unsafe { NativeBorrowScope::new_async() };
  let copied = unsafe { read_native_copy(value_ptr, || "CopyU32") }.unwrap();
  assert_eq!(copied, 17);
  {
    let scope = current_native_borrow_scope().unwrap();
    let storage = lock_storage(&scope);
    assert!(storage.guards.is_empty());
    assert!(storage.borrowed_values.is_empty());
    assert!(storage.roots.is_empty());
  }

  // Works alongside an existing shared borrow and leaves that shared borrow active.
  let shared = acquire_native_borrow(value_ptr, false).unwrap();
  let copied = unsafe { read_native_copy(value_ptr, || "CopyU32") }.unwrap();
  assert_eq!(copied, 17);
  assert!(acquire_native_borrow(value_ptr, true).is_err());
  drop(shared);

  // Rejects when an exclusive borrow is active, then succeeds after release.
  let exclusive = acquire_native_borrow(value_ptr, true).unwrap();
  let err = unsafe { read_native_copy(value_ptr, || "CopyU32") }.unwrap_err();
  assert_eq!(err.status, Status::InvalidArg);
  assert!(err.reason.contains("cannot be borrowed mutably"));
  drop(exclusive);

  let copied = unsafe { read_native_copy(value_ptr, || "CopyU32") }.unwrap();
  assert_eq!(copied, 17);
}

#[test]
fn read_native_copy_rejects_null_misaligned_and_disposed_sentinel() {
  #[repr(align(16))]
  #[derive(Debug, Clone, Copy, PartialEq, Eq)]
  struct AlignedZst;

  let err = unsafe { read_native_copy(ptr::null::<u32>(), || "CopyU32") }.unwrap_err();
  assert_eq!(err.status, Status::InvalidArg);

  let err = unsafe { read_native_copy(ptr::null::<AlignedZst>(), || "AlignedZst") }.unwrap_err();
  assert_eq!(err.status, Status::InvalidArg);

  let misaligned = ptr::without_provenance::<u32>(0x1002);
  let err = unsafe { read_native_copy(misaligned, || "CopyU32") }.unwrap_err();
  assert_eq!(err.status, Status::InvalidArg);

  let misaligned_zst = ptr::without_provenance::<AlignedZst>(0x1004);
  let err = unsafe { read_native_copy(misaligned_zst, || "AlignedZst") }.unwrap_err();
  assert_eq!(err.status, Status::InvalidArg);

  #[derive(Debug, Clone, Copy, PartialEq, Eq)]
  struct UnitZst;

  // Odd pointer in 3..=0xfff is a disposed sentinel; rejected by
  // `check_class_identity_strict` even for an align-1 ZST (where alignment passes).
  let sentinel = ptr::without_provenance::<UnitZst>(3);
  let err = unsafe { read_native_copy(sentinel, || "UnitZst") }.unwrap_err();
  assert_eq!(err.status, Status::InvalidArg);
  assert!(err.reason.contains("Value is not an instance of class"));

  // Valid heap placeholder from `alloc_class_value` succeeds for an over-aligned ZST.
  let placeholder = crate::bindgen_runtime::alloc_class_value(AlignedZst);
  let recorded = TestRecordedClassGuard::register(placeholder);
  let copied = unsafe { read_native_copy(placeholder, || "AlignedZst") }.unwrap();
  assert_eq!(copied, AlignedZst);
  drop(recorded);
  unsafe { crate::bindgen_runtime::drop_unadopted_class_value::<AlignedZst>(placeholder.cast()) };
}

#[cfg(not(all(feature = "napi8", not(target_family = "wasm"))))]
#[test]
fn read_native_copy_rejects_untracked_and_wrong_recorded_class() {
  #[derive(Debug, Clone, Copy)]
  #[allow(dead_code)]
  struct ExpectedCopy(u32);
  #[derive(Debug, Clone, Copy)]
  struct ExpectedZst;
  #[allow(dead_code)]
  struct OtherClass(u32);

  // Untracked non-ZST wrap (e.g. `Object::wrap` or foreign addon) is rejected.
  let untracked = ExpectedCopy(11);
  let err = unsafe { read_native_copy(&untracked, || "ExpectedCopy") }.unwrap_err();
  assert_eq!(err.status, Status::InvalidArg);
  assert!(err.reason.contains("ExpectedCopy"));

  // Untracked ZST wrap is also rejected.
  let untracked_zst = crate::bindgen_runtime::alloc_class_value(ExpectedZst);
  let err = unsafe { read_native_copy(untracked_zst, || "ExpectedZst") }.unwrap_err();
  unsafe {
    crate::bindgen_runtime::drop_unadopted_class_value::<ExpectedZst>(untracked_zst.cast())
  };
  assert_eq!(err.status, Status::InvalidArg);
  assert!(err.reason.contains("ExpectedZst"));

  // Pointer recorded under another class is rejected.
  let mut other = OtherClass(99);
  let other_ptr = &mut other as *mut OtherClass;
  let _recorded_other = TestRecordedClassGuard::register(other_ptr);
  let err =
    unsafe { read_native_copy(other_ptr.cast::<ExpectedCopy>(), || "ExpectedCopy") }.unwrap_err();
  assert_eq!(err.status, Status::InvalidArg);
  assert!(err.reason.contains("ExpectedCopy"));
}

#[test]
fn generated_native_borrows_require_a_scope() {
  let mut value = 1u32;
  let error = register_native_borrow(&mut value, false).unwrap_err();
  assert_eq!(error.status, Status::InvalidArg);
  assert!(error
    .reason
    .contains("generated callback argument conversion"));
}

#[test]
fn legacy_native_borrows_allow_an_absent_scope() {
  let mut value = 1u32;
  unsafe {
    register_legacy_native_borrow_with_value(ptr::null_mut(), ptr::null_mut(), &mut value, false)
  }
  .unwrap();

  assert!(acquire_native_borrow(&mut value, true).is_ok());
}

#[test]
fn legacy_native_borrows_join_an_active_scope() {
  let mut value = 1u32;
  let scope = unsafe { NativeBorrowScope::new() };
  unsafe {
    register_legacy_native_borrow_with_value(ptr::null_mut(), ptr::null_mut(), &mut value, false)
  }
  .unwrap();

  assert!(acquire_native_borrow(&mut value, true).is_err());
  drop(scope);
  assert!(acquire_native_borrow(&mut value, true).is_ok());
}

#[test]
fn legacy_native_borrows_respect_callback_barriers() {
  let mut outer_value = 1u32;
  let mut reentrant_value = 2u32;
  let outer_scope = unsafe { NativeBorrowScope::new() };
  register_native_borrow(&mut outer_value, false).unwrap();

  {
    let _barrier = NativeBorrowBarrier::new();
    let error = unsafe {
      register_legacy_native_borrow_with_value(
        ptr::null_mut(),
        ptr::null_mut(),
        &mut reentrant_value,
        false,
      )
    }
    .unwrap_err();

    assert_eq!(error.status, Status::InvalidArg);
    assert!(error
      .reason
      .contains("generated callback argument conversion"));
  }

  assert!(register_native_borrow(&mut outer_value, false).is_ok());
  drop(outer_scope);
}

#[test]
fn callback_barrier_hides_outer_conversion_scope() {
  let mut outer_value = 1u32;
  let mut inner_value = 2u32;
  let mut outer_scope = unsafe { NativeBorrowScope::new() };
  register_native_borrow(&mut outer_value, false).unwrap();

  {
    let _barrier = NativeBorrowBarrier::new();
    assert!(register_native_borrow(&mut inner_value, false).is_err());

    let mut inner_scope = unsafe { NativeBorrowScope::new() };
    register_native_borrow(&mut inner_value, false).unwrap();
    inner_scope.finish();
  }

  register_native_borrow(&mut outer_value, false).unwrap();
  outer_scope.finish();
}

#[test]
fn deferred_scope_lease_outlives_guard_reclaim() {
  let mut value = 1u32;
  let mut scope = unsafe { NativeBorrowScope::new() };
  register_native_borrow(&mut value, false).unwrap();
  scope.finish();

  let guard = defer_native_borrow_scope(scope, ptr::null_mut());
  let lease = claim_deferred_native_borrow_lease()
    .unwrap()
    .expect("deferred scope must lease");
  // Closing the scope must not release while a lease is outstanding.
  drop(guard);
  assert!(acquire_native_borrow(&mut value, true).is_err());
  drop(lease);
  assert!(acquire_native_borrow(&mut value, true).is_ok());
  assert!(claim_deferred_native_borrow_lease().unwrap().is_none());
}

#[test]
fn deferred_scope_serves_multiple_leases_until_last_release() {
  let mut value = 1u32;
  let mut scope = unsafe { NativeBorrowScope::new() };
  register_native_borrow(&mut value, false).unwrap();
  scope.finish();

  let guard = defer_native_borrow_scope(scope, ptr::null_mut());
  // A compound return (`Vec<AsyncTask>`, a tuple) claims one lease per async sink on
  // the same deferred scope.
  let first = claim_deferred_native_borrow_lease()
    .unwrap()
    .expect("first sink must lease");
  let second = claim_deferred_native_borrow_lease()
    .unwrap()
    .expect("second sink must lease the same scope");

  drop(guard);
  // The first task settling — `lease.release(env)` in `complete_impl` — must not
  // release the scope's borrows while the second task still runs.
  drop(first);
  assert!(acquire_native_borrow(&mut value, true).is_err());
  drop(second);
  assert!(acquire_native_borrow(&mut value, true).is_ok());
  assert!(claim_deferred_native_borrow_lease().unwrap().is_none());
}

#[test]
fn lease_released_with_env_still_waits_for_scope_close() {
  let mut value = 1u32;
  let mut scope = unsafe { NativeBorrowScope::new() };
  register_native_borrow(&mut value, false).unwrap();
  scope.finish();

  let guard = defer_native_borrow_scope(scope, ptr::null_mut());
  let lease = claim_deferred_native_borrow_lease()
    .unwrap()
    .expect("deferred scope must lease");
  // A settle that somehow runs before conversion ends releases its lease but cannot
  // finish the scope: the reclaim guard still has to close it.
  lease.release(ptr::null_mut());
  assert!(acquire_native_borrow(&mut value, true).is_err());
  drop(guard);
  assert!(acquire_native_borrow(&mut value, true).is_ok());
}

#[test]
fn last_lease_dropped_on_foreign_thread_releases_guards() {
  let mut value = 1u32;
  let mut scope = unsafe { NativeBorrowScope::new() };
  register_native_borrow(&mut value, false).unwrap();
  scope.finish();

  let guard = defer_native_borrow_scope(scope, ptr::null_mut());
  let lease = claim_deferred_native_borrow_lease()
    .unwrap()
    .expect("deferred scope must lease");
  drop(guard);
  // The AsyncWork box reclaimed on a foreign thread (a failed queue, a runtime
  // teardown dropping a settle payload): the last lease's `Drop` must release the
  // alias guards without napi calls.
  std::thread::spawn(move || drop(lease))
    .join()
    .expect("foreign-thread lease drop must not panic or abort");
  assert!(acquire_native_borrow(&mut value, true).is_ok());
}

#[test]
fn rooted_last_lease_dropped_on_foreign_thread_delegates_roots() {
  let mut value = 1u32;
  let mut scope = unsafe { NativeBorrowScope::new() };
  register_native_borrow(&mut value, false).unwrap();
  scope.finish();
  // Simulate a claimed+rooted scope: a JavaScript root owned by this thread. The fake
  // ref is never dereferenced — with no captured custom-GC handle the delegate can
  // only leak it, and that must make no napi calls at all.
  {
    let mut storage = lock_storage(scope.storage.as_ref().unwrap());
    storage.roots.push(NativeBorrowRoot {
      env: ptr::null_mut(),
      reference: ptr::null_mut(),
    });
    storage.owner_thread = Some(thread::current().id());
  }

  let guard = defer_native_borrow_scope(scope, ptr::null_mut());
  let lease = claim_deferred_native_borrow_lease()
    .unwrap()
    .expect("deferred scope must lease");
  drop(guard);
  std::thread::spawn(move || drop(lease))
    .join()
    .expect("foreign-thread lease drop must not panic or abort");
  assert!(acquire_native_borrow(&mut value, true).is_ok());
}

#[test]
fn unclaimed_deferred_scope_is_reclaimed_by_guard() {
  let mut value = 1u32;
  let mut scope = unsafe { NativeBorrowScope::new() };
  register_native_borrow(&mut value, false).unwrap();
  scope.finish();

  let guard = defer_native_borrow_scope(scope, ptr::null_mut());
  drop(guard);
  assert!(claim_deferred_native_borrow_lease().unwrap().is_none());
  assert!(acquire_native_borrow(&mut value, true).is_ok());
}

#[test]
fn callback_barrier_hides_outer_deferred_scope() {
  // A nested `#[napi]` callback invoked while the outer callback's return value is
  // still converting — a `Function` call inside a `ToNapiValue` — must not see the
  // outer deferred scope. The zero-argument fast path emits the barrier but no scope
  // of its own, so without the barrier its returned `AsyncTask` would claim the
  // outer scope and hold the outer callback's argument roots until it settled.
  let mut outer_value = 1u32;
  let mut outer_scope = unsafe { NativeBorrowScope::new() };
  register_native_borrow(&mut outer_value, false).unwrap();
  outer_scope.finish();
  let outer_guard = defer_native_borrow_scope(outer_scope, ptr::null_mut());

  {
    let _barrier = NativeBorrowBarrier::new();
    // The zero-arg fast path: no scope, no defer — the claim must see nothing.
    assert!(claim_deferred_native_borrow_lease().unwrap().is_none());

    // A nested callback WITH arguments still defers and claims its own scope.
    let mut inner_scope = unsafe { NativeBorrowScope::new() };
    inner_scope.finish();
    let inner_guard = defer_native_borrow_scope(inner_scope, ptr::null_mut());
    let inner_lease = claim_deferred_native_borrow_lease()
      .unwrap()
      .expect("inner scope must lease");
    drop(inner_guard);
    drop(inner_lease);
    // The inner guard already reclaimed the inner scope; the barrier restores the
    // outer stack on drop.
    assert!(claim_deferred_native_borrow_lease().unwrap().is_none());
  }

  let outer_lease = claim_deferred_native_borrow_lease()
    .unwrap()
    .expect("outer scope must lease after the barrier drops");
  drop(outer_guard);
  drop(outer_lease);
  assert!(acquire_native_borrow(&mut outer_value, true).is_ok());
  assert!(claim_deferred_native_borrow_lease().unwrap().is_none());
}

#[test]
fn deferred_scopes_reclaim_in_lifo_order() {
  let mut first_value = 1u32;
  let mut second_value = 2u32;

  let mut outer_scope = unsafe { NativeBorrowScope::new() };
  register_native_borrow(&mut first_value, false).unwrap();
  outer_scope.finish();
  let outer_guard = defer_native_borrow_scope(outer_scope, ptr::null_mut());

  let mut inner_scope = unsafe { NativeBorrowScope::new() };
  register_native_borrow(&mut second_value, false).unwrap();
  inner_scope.finish();
  let inner_guard = defer_native_borrow_scope(inner_scope, ptr::null_mut());

  // Claims observe only the inner (top) scope; the outer scope stays deferred under
  // it. The inner guard then closes its scope while the lease keeps the storage
  // alive until it is released.
  let inner_lease = claim_deferred_native_borrow_lease()
    .unwrap()
    .expect("inner scope must lease");
  drop(inner_guard);
  assert!(acquire_native_borrow(&mut second_value, true).is_err());
  drop(inner_lease);
  assert!(acquire_native_borrow(&mut second_value, true).is_ok());
  assert!(acquire_native_borrow(&mut first_value, true).is_err());

  // Reclaiming the outer scope pops it off the stack.
  drop(outer_guard);
  assert!(acquire_native_borrow(&mut first_value, true).is_ok());
  assert!(claim_deferred_native_borrow_lease().unwrap().is_none());
}

#[test]
fn rooted_scope_dropped_on_foreign_thread_abandons() {
  let mut value = 1u32;
  let mut scope = unsafe { NativeBorrowScope::new() };
  register_native_borrow(&mut value, false).unwrap();
  scope.finish();
  // Simulate a claimed scope: a JavaScript root owned by this thread. The fake ref is
  // never dereferenced — abandonment must not call napi at all.
  {
    let mut storage = lock_storage(scope.storage.as_ref().unwrap());
    storage.roots.push(NativeBorrowRoot {
      env: ptr::null_mut(),
      reference: ptr::null_mut(),
    });
    storage.owner_thread = Some(thread::current().id());
  }
  // Only the finished form may cross threads: `finish_sendable` drains this thread's
  // TLS entry before the scope's storage travels.
  let scope = scope.finish_sendable();

  // The env-teardown case: the settle callback carrying the scope dies on a runtime
  // worker thread. Dropping it there must abandon — release the alias guards and
  // delegate-or-leak the roots — instead of aborting the process.
  std::thread::spawn(move || drop(scope))
    .join()
    .expect("foreign-thread drop must not panic or abort");
  assert!(acquire_native_borrow(&mut value, true).is_ok());
}

#[test]
fn only_finished_scopes_are_send() {
  // `NativeBorrowScope` stays `!Send` while collecting (its `Rc` marker); the finished
  // form and the lease are the handles that legitimately cross to worker threads.
  fn assert_send<T: Send>() {}
  assert_send::<FinishedNativeBorrowScope>();
  assert_send::<NativeBorrowLease>();
  assert_send::<NativeBorrowScopeRelease>();
}

#[test]
fn finish_sendable_drains_the_collecting_stack() {
  let mut value = 1u32;
  let scope = unsafe { NativeBorrowScope::new() };
  register_native_borrow(&mut value, false).unwrap();
  // Consume via `finish_sendable` — the way `defer_native_borrow_scope` and
  // `NativeBorrowScopeRelease::new` take the scope — and confirm the conversion
  // stack is empty afterwards.
  let finished = scope.finish_sendable();
  assert!(current_native_borrow_scope_entry().is_none());
  drop(finished);
  assert!(acquire_native_borrow(&mut value, true).is_ok());
}

#[test]
fn uninvoked_scope_release_abandons_instead_of_calling_napi() {
  let mut value = 1u32;
  let mut scope = unsafe { NativeBorrowScope::new() };
  register_native_borrow(&mut value, false).unwrap();
  scope.finish();
  {
    let mut storage = lock_storage(scope.storage.as_ref().unwrap());
    storage.roots.push(NativeBorrowRoot {
      env: ptr::null_mut(),
      reference: ptr::null_mut(),
    });
    storage.owner_thread = Some(thread::current().id());
  }

  // Dropped without `release` ever running — the null-env teardown drain case. The
  // roots go to the custom-GC delegate when the env is reachable and leak when it is
  // confirmed gone — never a direct unref through a possibly-dead env.
  drop(NativeBorrowScopeRelease::new(scope));
  assert!(acquire_native_borrow(&mut value, true).is_ok());
}

#[test]
fn deferred_scope_with_values_claim_upgrades_and_release_clears_guards() {
  // `register_native_borrow` records no JavaScript value, so claiming this scope is a
  // no-op upgrade — the napi-rooting side of `ensure_rooted` needs a live env and is
  // covered by the examples suite instead.
  let mut value = 1u32;
  let mut scope = unsafe { NativeBorrowScope::new() };
  register_native_borrow(&mut value, false).unwrap();
  scope.finish();

  let guard = defer_native_borrow_scope(scope, ptr::null_mut());
  let lease = claim_deferred_native_borrow_lease()
    .unwrap()
    .expect("deferred scope must lease");
  drop(guard);
  drop(lease);
  assert!(acquire_native_borrow(&mut value, true).is_ok());
}

/// Runs `f` on a new thread, so the thread-local storage pool starts empty.
fn on_fresh_thread(f: impl FnOnce() + Send + 'static) {
  std::thread::spawn(f).join().expect("test thread panicked");
}

fn pooled_storages() -> Vec<SharedStorage> {
  NATIVE_BORROW_STORAGE_POOL.with(|pool| pool.borrow().clone())
}

/// A recorded source value; synchronous scopes never dereference it.
const FAKE_NAPI_VALUE: sys::napi_value = 0x1000usize as sys::napi_value;

#[test]
fn sync_borrows_record_only_successful_registrations() {
  let env = 0x2000usize as sys::napi_env;
  let other = 0x3000usize as sys::napi_value;
  let mut value = 1u32;
  let scope = unsafe { NativeBorrowScope::new() };
  // No lease is claimed, so the fake handles are only recorded.
  let mut register = |source, mutable| unsafe {
    register_native_borrow_with_value_in_scope(env, source, &mut value, mutable)
  };

  register(FAKE_NAPI_VALUE, false).unwrap();
  assert!(register(other, true).is_err());

  // Holding a second Arc switches registration to the locked path.
  let shared = scope.collecting_storage();
  register(other, false).unwrap();
  assert!(register(FAKE_NAPI_VALUE, true).is_err());

  let guard = defer_native_borrow_scope(scope, env);
  {
    let storage = lock_storage(&shared);
    assert_eq!(storage.guards.len(), 2);
    assert!(storage.roots.is_empty());
    let sources = &storage.borrowed_values;
    assert_eq!(sources.len(), 2);
    assert_eq!((sources[0].env, sources[0].value), (env, FAKE_NAPI_VALUE));
    assert_eq!((sources[1].env, sources[1].value), (env, other));
  }
  assert!(acquire_native_borrow(&mut value, true).is_err());
  drop(guard);
  assert!(acquire_native_borrow(&mut value, true).is_ok());
}

#[test]
fn storage_grown_by_a_large_batch_is_not_pooled() {
  on_fresh_thread(|| {
    let mut values = vec![0u32; NATIVE_BORROW_STORAGE_POOL_MAX_CAPACITY * 16];
    let mut scope = unsafe { NativeBorrowScope::new() };
    for value in &mut values {
      unsafe {
        register_legacy_native_borrow_with_value(ptr::null_mut(), FAKE_NAPI_VALUE, value, false)
      }
      .unwrap();
    }
    scope.finish();
    drop(defer_native_borrow_scope(scope, ptr::null_mut()));
    for value in &mut values {
      assert!(acquire_native_borrow(value, true).is_ok());
    }
    for storage in pooled_storages() {
      let storage = lock_storage(&storage);
      assert!(storage.guards.capacity() <= NATIVE_BORROW_STORAGE_POOL_MAX_CAPACITY);
      assert!(storage.borrowed_values.capacity() <= NATIVE_BORROW_STORAGE_POOL_MAX_CAPACITY);
      assert!(storage.roots.capacity() <= NATIVE_BORROW_STORAGE_POOL_MAX_CAPACITY);
    }

    // A small scope is still pooled.
    let mut value = 1u32;
    let mut scope = unsafe { NativeBorrowScope::new() };
    register_native_borrow(&mut value, false).unwrap();
    scope.finish();
    drop(defer_native_borrow_scope(scope, ptr::null_mut()));
    assert_eq!(pooled_storages().len(), 1);
  });
}

#[test]
fn explicit_release_recycles_finished_storage_once() {
  on_fresh_thread(|| {
    let mut value = 1u32;
    let scope = unsafe { NativeBorrowScope::new() };
    register_native_borrow(&mut value, false).unwrap();
    let finished = scope.finish_sendable();
    let storage = Arc::as_ptr(finished.storage.as_ref().unwrap());

    finished.release(ptr::null_mut());

    assert!(acquire_native_borrow(&mut value, true).is_ok());
    assert_eq!(pooled_storages().len(), 1);
    assert_eq!(Arc::as_ptr(&new_storage()), storage);
  });
}

#[test]
fn pooled_storage_is_fully_reset() {
  on_fresh_thread(|| {
    let mut value = 1u32;
    let mut scope = unsafe { NativeBorrowScope::new() };
    unsafe {
      register_legacy_native_borrow_with_value(ptr::null_mut(), FAKE_NAPI_VALUE, &mut value, false)
    }
    .unwrap();
    scope.finish();
    #[cfg(all(feature = "napi4", not(feature = "noop")))]
    let handle = Arc::new(CustomGcHandle::new());
    let storage_ptr = {
      let shared = scope.storage.as_ref().unwrap();
      let mut storage = lock_storage(shared);
      assert_eq!(storage.guards.len(), 1);
      assert_eq!(storage.borrowed_values.len(), 1);
      // A fake root: the drop below hands it to `handle`, which has no tsfn and only
      // queues it, or leaks it without a handle. It is never dereferenced.
      storage.roots.push(NativeBorrowRoot {
        env: ptr::null_mut(),
        reference: ptr::null_mut(),
      });
      storage.root_values = true;
      storage.owner_thread = Some(thread::current().id());
      #[cfg(all(feature = "napi4", not(feature = "noop")))]
      {
        storage.custom_gc = Some(handle.clone());
      }
      Arc::as_ptr(shared)
    };
    drop(scope.finish_sendable());
    assert!(acquire_native_borrow(&mut value, true).is_ok());

    let pool = pooled_storages();
    assert_eq!(pool.len(), 1);
    assert!(ptr::eq(Arc::as_ptr(&pool[0]), storage_ptr));
    {
      let storage = lock_storage(&pool[0]);
      assert!(storage.guards.is_empty());
      assert!(storage.borrowed_values.is_empty());
      assert!(storage.roots.is_empty());
      assert!(!storage.root_values);
      assert!(storage.owner_thread.is_none());
      assert!(!storage.closed);
      assert_eq!(storage.open_leases, 0);
      #[cfg(all(feature = "napi4", not(feature = "noop")))]
      assert!(storage.custom_gc.is_none());
    }
    drop(pool);
    #[cfg(all(feature = "napi4", not(feature = "noop")))]
    assert_eq!(Arc::strong_count(&handle), 1);
    // The next scope reuses it.
    assert!(ptr::eq(Arc::as_ptr(&new_storage()), storage_ptr));
  });
}

#[test]
fn barrier_restores_the_floor_and_releases_a_forgotten_inner_scope() {
  on_fresh_thread(|| {
    let mut outer_value = 1u32;
    let mut inner_value = 2u32;
    let mut outer_scope = unsafe { NativeBorrowScope::new() };
    register_native_borrow(&mut outer_value, false).unwrap();
    outer_scope.finish();
    let outer_guard = defer_native_borrow_scope(outer_scope, ptr::null_mut());

    {
      let _barrier = NativeBorrowBarrier::new();
      let mut inner_scope = unsafe { NativeBorrowScope::new() };
      register_native_borrow(&mut inner_value, false).unwrap();
      inner_scope.finish();
      // The reentrant frame unwinds past its reclaim guard.
      std::mem::forget(defer_native_borrow_scope(inner_scope, ptr::null_mut()));
      assert!(acquire_native_borrow(&mut inner_value, true).is_err());
    }

    assert_eq!(DEFERRED_NATIVE_BORROW_FLOOR.with(Cell::get), 0);
    assert!(acquire_native_borrow(&mut inner_value, true).is_ok());
    let outer_lease = claim_deferred_native_borrow_lease()
      .unwrap()
      .expect("outer scope must lease after the barrier drops");
    drop(outer_guard);
    drop(outer_lease);
    assert!(acquire_native_borrow(&mut outer_value, true).is_ok());
    assert!(claim_deferred_native_borrow_lease().unwrap().is_none());
  });
}

#[test]
fn reclaim_guard_does_not_pop_a_later_scope_at_the_same_depth() {
  on_fresh_thread(|| {
    let mut first_value = 1u32;
    let mut second_value = 2u32;
    let first_guard = {
      let _barrier = NativeBorrowBarrier::new();
      let mut scope = unsafe { NativeBorrowScope::new() };
      register_native_borrow(&mut first_value, false).unwrap();
      scope.finish();
      // The barrier drops before this guard and takes its scope with it.
      defer_native_borrow_scope(scope, ptr::null_mut())
    };
    let mut scope = unsafe { NativeBorrowScope::new() };
    register_native_borrow(&mut second_value, false).unwrap();
    scope.finish();
    let second_guard = defer_native_borrow_scope(scope, ptr::null_mut());

    drop(first_guard);
    // The second scope, now at the first one's depth, still holds its borrow.
    assert!(acquire_native_borrow(&mut second_value, true).is_err());
    assert_eq!(
      DEFERRED_NATIVE_BORROW_SCOPES.with(|scopes| scopes.borrow().len()),
      1
    );
    drop(second_guard);
    assert!(acquire_native_borrow(&mut second_value, true).is_ok());
    assert_eq!(
      DEFERRED_NATIVE_BORROW_SCOPES.with(|scopes| scopes.borrow().len()),
      0
    );
  });
}

#[test]
fn failed_ensure_rooted_rolls_back_and_retries_on_later_claim() {
  let mut storage = NativeBorrowStorage::default();
  let val1 = 0x1000usize as sys::napi_value;
  let val2 = 0x2000usize as sys::napi_value;
  storage.borrowed_values.push(NativeBorrowedValue {
    env: ptr::null_mut(),
    value: val1,
  });
  storage.borrowed_values.push(NativeBorrowedValue {
    env: ptr::null_mut(),
    value: val2,
  });

  let mut rolled_back = Vec::new();
  let mut attempts = 0usize;
  let err = storage
    .ensure_rooted_with(
      |_, value| {
        attempts += 1;
        if attempts == 1 {
          Ok(value as sys::napi_ref)
        } else {
          Err(Error::new(
            Status::GenericFailure,
            "simulated root failure".to_owned(),
          ))
        }
      },
      |root| rolled_back.push(root.reference as usize),
    )
    .unwrap_err();
  assert_eq!(err.status, Status::GenericFailure);
  assert_eq!(rolled_back, vec![val1 as usize]);
  assert!(!storage.root_values);
  assert!(storage.roots.is_empty());
  assert_eq!(storage.borrowed_values.len(), 2);

  // A later claim retries rooting all pending values instead of succeeding with missing roots.
  storage
    .ensure_rooted_with(|_, value| Ok(value as sys::napi_ref), |_| {})
    .unwrap();
  assert!(storage.root_values);
  assert!(storage.borrowed_values.is_empty());
  assert_eq!(storage.roots.len(), 2);
  assert_eq!(storage.roots[0].reference as usize, val1 as usize);
  assert_eq!(storage.roots[1].reference as usize, val2 as usize);
  // Clear synthetic pointers so Drop does not invoke Node-API.
  storage.roots.clear();
}

#[test]
fn dispose_is_immediate_without_holds_and_deferred_under_shared_or_exclusive_borrows() {
  use std::sync::atomic::{AtomicUsize, Ordering};

  unsafe fn count_finalize(_env: sys::napi_env, ptr: *mut c_void) -> Result<()> {
    let counter = unsafe { &*(ptr as *const AtomicUsize) };
    counter.fetch_add(1, Ordering::SeqCst);
    Ok(())
  }

  let env = 0x2000usize as sys::napi_env;
  let counter = AtomicUsize::new(0);
  let ptr = (&counter as *const AtomicUsize).cast_mut().cast::<c_void>();

  // No active holds -> immediate dispose (returns false).
  assert!(!schedule_or_defer_dispose(env, ptr, false, count_finalize));
  assert_eq!(counter.load(Ordering::SeqCst), 0);

  // Overlapping shared borrows: dispose waits until the LAST shared borrow drops.
  let g1 = acquire_native_borrow_with_env(env, ptr, false).unwrap();
  let g2 = acquire_native_borrow_with_env(env, ptr, false).unwrap();
  assert!(schedule_or_defer_dispose(env, ptr, false, count_finalize));
  assert_eq!(counter.load(Ordering::SeqCst), 0);
  drop(g1);
  assert_eq!(counter.load(Ordering::SeqCst), 0);
  drop(g2);
  assert_eq!(counter.load(Ordering::SeqCst), 1);

  // Exclusive borrow (field getter/setter path): completes synchronously on guard drop.
  let ex = acquire_native_borrow_with_env(env, ptr, true).unwrap();
  assert!(schedule_or_defer_dispose(env, ptr, false, count_finalize));
  assert_eq!(counter.load(Ordering::SeqCst), 1);
  drop(ex);
  assert_eq!(counter.load(Ordering::SeqCst), 2);
}

#[test]
fn release_work_is_skipped_only_when_nothing_is_pending() {
  use std::sync::atomic::{AtomicUsize, Ordering};

  unsafe fn count_finalize(_env: sys::napi_env, ptr: *mut c_void) -> Result<()> {
    let counter = unsafe { &*(ptr as *const AtomicUsize) };
    counter.fetch_add(1, Ordering::SeqCst);
    Ok(())
  }

  let env = 0x2000usize as sys::napi_env;
  let mut plain = 1u32;
  let plain_ptr = &mut plain as *mut u32;
  let counter = AtomicUsize::new(0);
  let disposable_ptr = (&counter as *const AtomicUsize).cast_mut().cast::<c_void>();
  let mut storage = NativeBorrowStorage::default();

  assert!(storage.take_release_work().is_none());

  // Plain borrows only, as in every call on a class that is not disposable:
  // the guards are released and no release work is built.
  storage.guards.push(
    NativeBorrowGuard::acquire_with_env(env, plain_ptr, NativeBorrowKind::Exclusive).unwrap(),
  );
  storage.borrowed_values.push(NativeBorrowedValue {
    env,
    value: ptr::null_mut(),
  });
  assert!(storage.take_release_work().is_none());
  assert!(storage.guards.is_empty());
  assert!(storage.borrowed_values.is_empty());
  let key = plain_ptr as usize;
  assert!(!native_borrows(key).contains_key(&key));

  // Releasing a borrow that makes a deferred disposal ready is still release work.
  storage.guards.push(
    NativeBorrowGuard::acquire_with_env(env, disposable_ptr, NativeBorrowKind::Shared).unwrap(),
  );
  assert!(schedule_or_defer_dispose(
    env,
    disposable_ptr,
    false,
    count_finalize
  ));
  let work = storage
    .take_release_work()
    .expect("a ready disposal is release work");
  assert_eq!(work.pending_disposals.len(), 1);
  assert_eq!(counter.load(Ordering::SeqCst), 0);
  finish_release_work(work, ReleaseMode::LiveEnv(env));
  assert_eq!(counter.load(Ordering::SeqCst), 1);
  let key = disposable_ptr as usize;
  assert!(!native_borrows(key).contains_key(&key));
}

#[test]
fn dispose_respects_class_instance_pins_and_barriers() {
  use std::sync::atomic::{AtomicUsize, Ordering};

  unsafe fn count_finalize(_env: sys::napi_env, ptr: *mut c_void) -> Result<()> {
    let counter = unsafe { &*(ptr as *const AtomicUsize) };
    counter.fetch_add(1, Ordering::SeqCst);
    Ok(())
  }

  let env = 0x2000usize as sys::napi_env;
  let counter = AtomicUsize::new(0);
  let ptr = (&counter as *const AtomicUsize).cast_mut().cast::<c_void>();

  // Outside a collecting scope or behind a barrier: extraction is rejected.
  let err = unsafe { pin_disposable_in_scope(env, ptr::null_mut(), ptr) }.unwrap_err();
  assert_eq!(err.status, Status::InvalidArg);
  assert!(!schedule_or_defer_dispose(env, ptr, false, count_finalize));

  {
    let mut scope = unsafe { NativeBorrowScope::new() };
    unsafe { pin_disposable_in_scope(env, ptr::null_mut(), ptr) }.unwrap();
    scope.finish();

    {
      let _barrier = NativeBorrowBarrier::new();
      // Inside a barrier, `ClassInstance::from_napi_value` rejects extraction instead of
      // silently leaving an unpinned handle or pinning into the outer scope.
      let other = AtomicUsize::new(0);
      let other_ptr = (&other as *const AtomicUsize).cast_mut().cast::<c_void>();
      let err = unsafe { pin_disposable_in_scope(env, ptr::null_mut(), other_ptr) }.unwrap_err();
      assert_eq!(err.status, Status::InvalidArg);
      assert!(!schedule_or_defer_dispose(
        env,
        other_ptr,
        false,
        count_finalize
      ));
    }

    // Deferred while the pinned scope is alive.
    assert!(schedule_or_defer_dispose(env, ptr, false, count_finalize));
    assert_eq!(counter.load(Ordering::SeqCst), 0);

    let guard = defer_native_borrow_scope(scope, env);
    assert_eq!(counter.load(Ordering::SeqCst), 0);
    drop(guard);
    assert_eq!(counter.load(Ordering::SeqCst), 1);
  }

  // Collecting scope dropped in-frame (e.g. arg conversion `?` early return) completes synchronously.
  {
    let scope = unsafe { NativeBorrowScope::new() };
    unsafe { pin_disposable_in_scope(env, ptr::null_mut(), ptr) }.unwrap();
    assert!(schedule_or_defer_dispose(env, ptr, false, count_finalize));
    assert_eq!(counter.load(Ordering::SeqCst), 1);
    drop(scope);
    assert_eq!(counter.load(Ordering::SeqCst), 2);
  }
}

#[test]
fn pin_disposable_in_active_frame_pins_barrier_and_collecting_scope() {
  use std::sync::atomic::{AtomicUsize, Ordering};

  unsafe fn reentrant_finalize(_env: sys::napi_env, ptr: *mut c_void) -> Result<()> {
    // Finalizer runs after barrier is popped from TLS and locks are released.
    let _inner = NativeBorrowBarrier::new();
    let reentrant = acquire_native_borrow(ptr, true).unwrap();
    let counter = unsafe { &*(ptr as *const AtomicUsize) };
    counter.fetch_add(1, Ordering::SeqCst);
    drop(reentrant);
    Ok(())
  }

  let env = 0x2000usize as sys::napi_env;
  let counter = AtomicUsize::new(0);
  let ptr = (&counter as *const AtomicUsize).cast_mut().cast::<c_void>();

  // Empty stack is rejected.
  let err = unsafe { pin_disposable_in_active_frame(env, ptr::null_mut(), ptr) }.unwrap_err();
  assert_eq!(err.status, Status::InvalidArg);

  // Active barrier pins the instance and runs deferred finalize synchronously on barrier drop.
  {
    let barrier = NativeBorrowBarrier::new();
    unsafe { pin_disposable_in_active_frame(env, ptr::null_mut(), ptr) }.unwrap();
    assert!(schedule_or_defer_dispose(
      env,
      ptr,
      false,
      reentrant_finalize
    ));
    assert_eq!(counter.load(Ordering::SeqCst), 0);
    drop(barrier);
    assert_eq!(counter.load(Ordering::SeqCst), 1);
  }

  // Active collecting scope pins into the collecting scope.
  {
    let mut scope = unsafe { NativeBorrowScope::new() };
    unsafe { pin_disposable_in_active_frame(env, ptr::null_mut(), ptr) }.unwrap();
    scope.finish();
    assert!(schedule_or_defer_dispose(
      env,
      ptr,
      false,
      reentrant_finalize
    ));
    assert_eq!(counter.load(Ordering::SeqCst), 1);
    let guard = defer_native_borrow_scope(scope, env);
    drop(guard);
    assert_eq!(counter.load(Ordering::SeqCst), 2);
  }
}

#[test]
fn dispose_coordinates_live_refs_and_borrows_in_both_completion_orders() {
  use std::sync::atomic::{AtomicUsize, Ordering};

  unsafe fn count_finalize(_env: sys::napi_env, ptr: *mut c_void) -> Result<()> {
    let counter = unsafe { &*(ptr as *const AtomicUsize) };
    counter.fetch_add(1, Ordering::SeqCst);
    Ok(())
  }

  let env = 0x2000usize as sys::napi_env;
  let counter = AtomicUsize::new(0);
  let ptr = (&counter as *const AtomicUsize).cast_mut().cast::<c_void>();

  // Order 1: borrow drops first, then last Reference<T> drops.
  let borrow = acquire_native_borrow_with_env(env, ptr, false).unwrap();
  assert!(schedule_or_defer_dispose(env, ptr, true, count_finalize));
  drop(borrow);
  assert_eq!(counter.load(Ordering::SeqCst), 0);
  release_disposable_ref_count(env, ptr);
  assert_eq!(counter.load(Ordering::SeqCst), 1);

  // Order 2: last Reference<T> drops first, then borrow drops.
  let borrow = acquire_native_borrow_with_env(env, ptr, false).unwrap();
  assert!(schedule_or_defer_dispose(env, ptr, true, count_finalize));
  release_disposable_ref_count(env, ptr);
  assert_eq!(counter.load(Ordering::SeqCst), 1);
  drop(borrow);
  assert_eq!(counter.load(Ordering::SeqCst), 2);

  // Reference-only hold (no active borrows): completes on last Reference<T> drop.
  assert!(schedule_or_defer_dispose(env, ptr, true, count_finalize));
  assert_eq!(counter.load(Ordering::SeqCst), 2);
  release_disposable_ref_count(env, ptr);
  assert_eq!(counter.load(Ordering::SeqCst), 3);
}

#[test]
fn deferred_finalize_can_reenter_same_borrow_shard_without_deadlocking() {
  use std::sync::atomic::{AtomicUsize, Ordering};

  unsafe fn reentrant_finalize(_env: sys::napi_env, ptr: *mut c_void) -> Result<()> {
    // Touch the exact same key (and thus exact same shard) while finalizing.
    let reentrant = acquire_native_borrow(ptr, true).unwrap();
    let counter = unsafe { &*(ptr as *const AtomicUsize) };
    counter.fetch_add(1, Ordering::SeqCst);
    drop(reentrant);
    Ok(())
  }

  let env = 0x2000usize as sys::napi_env;
  let counter = AtomicUsize::new(0);
  let ptr = (&counter as *const AtomicUsize).cast_mut().cast::<c_void>();

  // Via standalone NativeBorrowGuard drop:
  let guard = acquire_native_borrow_with_env(env, ptr, true).unwrap();
  assert!(schedule_or_defer_dispose(
    env,
    ptr,
    false,
    reentrant_finalize
  ));
  drop(guard);
  assert_eq!(counter.load(Ordering::SeqCst), 1);

  // Via NativeBorrowScope deferred release:
  let mut scope = unsafe { NativeBorrowScope::new() };
  register_native_borrow(ptr, false).unwrap();
  scope.finish();
  assert!(schedule_or_defer_dispose(
    env,
    ptr,
    false,
    reentrant_finalize
  ));
  let defer_guard = defer_native_borrow_scope(scope, env);
  drop(defer_guard);
  assert_eq!(counter.load(Ordering::SeqCst), 2);

  // Via Reference<T> release:
  assert!(schedule_or_defer_dispose(
    env,
    ptr,
    true,
    reentrant_finalize
  ));
  release_disposable_ref_count(env, ptr);
  assert_eq!(counter.load(Ordering::SeqCst), 3);
}

unsafe fn count_finalize_3748(_env: sys::napi_env, ptr: *mut c_void) -> Result<()> {
  let counter = unsafe { &*(ptr as *const std::sync::atomic::AtomicUsize) };
  counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
  Ok(())
}

#[test]
fn wrap_finalizer_waits_for_the_last_borrow_or_pin() {
  use std::sync::atomic::{AtomicUsize, Ordering};

  let env = 0x2000usize as sys::napi_env;
  let counter = AtomicUsize::new(0);
  let ptr = (&counter as *const AtomicUsize).cast_mut().cast::<c_void>();
  let key = ptr as usize;

  // Nothing holds the instance: the finalizer frees it now.
  assert!(!defer_finalize_while_held(env, ptr, count_finalize_3748));
  assert!(!native_borrows(key).contains_key(&key));

  // Shared borrows: the last release on the owner thread, with the env, finalizes.
  let g1 = acquire_native_borrow_with_env(env, ptr, false).unwrap();
  let g2 = acquire_native_borrow_with_env(env, ptr, false).unwrap();
  assert!(defer_finalize_while_held(env, ptr, count_finalize_3748));
  // A second call finds the stored finalize and does not replace it.
  assert!(defer_finalize_while_held(env, ptr, count_finalize_3748));
  drop(g1);
  assert_eq!(counter.load(Ordering::SeqCst), 0);
  drop(g2);
  assert_eq!(counter.load(Ordering::SeqCst), 1);
  assert!(!native_borrows(key).contains_key(&key));

  // An exclusive borrow.
  let ex = acquire_native_borrow_with_env(env, ptr, true).unwrap();
  assert!(defer_finalize_while_held(env, ptr, count_finalize_3748));
  drop(ex);
  assert_eq!(counter.load(Ordering::SeqCst), 2);
  assert!(!native_borrows(key).contains_key(&key));

  // A disposable `ClassInstance` pin.
  let pin = DisposePinGuard::acquire(ptr).unwrap();
  assert!(defer_finalize_while_held(env, ptr, count_finalize_3748));
  let pending = pin
    .release_inner()
    .expect("the pin release runs the finalize");
  let mut batch = crate::bindgen_runtime::DeferredDisposeBatch::new(true);
  complete_pending_dispose(pending, ReleaseMode::LiveEnv(env), &mut batch, false);
  batch.finish();
  assert_eq!(counter.load(Ordering::SeqCst), 3);
  assert!(!native_borrows(key).contains_key(&key));
}

/// Env teardown with an `async fn` still pending: the finalizer defers, and the
/// future's scope is abandoned later on a runtime thread. The env is gone then (no
/// custom-GC handle), so the instance is leaked, never finalized off its thread, and
/// the borrow state is removed with the last release.
#[test]
fn wrap_finalizer_deferred_at_teardown_leaks_on_a_foreign_release() {
  use std::sync::atomic::{AtomicUsize, Ordering};

  let env = 0x2000usize as sys::napi_env;
  let counter: &'static AtomicUsize = Box::leak(Box::new(AtomicUsize::new(0)));
  let ptr = (counter as *const AtomicUsize).cast_mut().cast::<c_void>();
  let key = ptr as usize;

  let mut scope = unsafe { NativeBorrowScope::new() };
  register_native_borrow(ptr, false).unwrap();
  scope.finish();
  let release = NativeBorrowScopeRelease::new(scope);

  assert!(defer_finalize_while_held(env, ptr, count_finalize_3748));
  // The borrow is still active: an exclusive borrow of the kept instance conflicts.
  assert!(acquire_native_borrow(ptr, true).is_err());

  std::thread::spawn(move || drop(release)).join().unwrap();
  assert_eq!(counter.load(Ordering::SeqCst), 0);
  assert!(!native_borrows(key).contains_key(&key));
  assert!(acquire_native_borrow(ptr, true).is_ok());
}
