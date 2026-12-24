use super::*;

// --- wasm32-wasip1-threads ------------------------------------------------
//
// `rustc --print cfg` is identical for the two WASI targets, so these pin
// what the build script's cfgs are supposed to mean. They run only where
// `napi_runtime_wasi_threads` holds; the threadless complement is pinned by
// `threadless_wasm_still_rejects_multi_thread` below.

#[cfg(napi_runtime_wasi_threads)]
#[test]
fn wasi_threads_reports_a_thread_capable_worker_ceiling() {
  // Rayon's `THREADS_BITS` is 8 on 32-bit, so its ceiling is 255 and the
  // production cap of 256 never binds here. The `>= 2` half is what
  // `validate()` needs to accept MultiThread at all.
  let ceiling = crate::max_async_runtime_worker_threads();
  assert_eq!(
    ceiling, 255,
    "the threaded WASI target must report Rayon's realizable ceiling"
  );
  assert!(
    ceiling >= 2,
    "a ceiling below two would make MultiThread unconfigurable"
  );
}

#[cfg(napi_runtime_wasi_threads)]
#[test]
fn wasi_threads_default_flavor_is_still_current_thread() {
  // Availability is not a default. Selecting MultiThread on a wasm target
  // stays an explicit host act, so a host that changes nothing sees no
  // change at all.
  assert_eq!(
    RuntimeOptions::default().flavor,
    RuntimeFlavor::CurrentThread,
    "the threaded WASI target must not silently default to MultiThread"
  );
}

#[cfg(napi_runtime_wasi_threads)]
#[test]
fn wasi_threads_multi_thread_validates_to_the_two_worker_minimum() {
  // `available_parallelism()` returns Ok(1) under a WASI host, so a host
  // that flips only the flavor gets MultiThread's truthful minimum -- two
  // workers, one blocking lane -- rather than an error or a pool worth
  // having. Hosts that want parallelism must pass a worker count they got
  // from JavaScript.
  let validated = RuntimeOptions {
    flavor: RuntimeFlavor::MultiThread,
    ..RuntimeOptions::default()
  }
  .validate()
  .expect("MultiThread must validate on the threaded WASI target");
  assert_eq!(validated.worker_threads, 2);
  assert_eq!(validated.max_blocking_tasks, 1);
}

#[cfg(napi_runtime_wasi_threads)]
#[test]
fn threadless_build_is_false_on_the_threads_target() {
  // `THREADLESS_BUILD` and `napi_runtime_os_threads` are orthogonal cfgs
  // that must agree on this one target, or the CurrentThread park logic and
  // the MultiThread machinery would disagree about whether a second thread
  // can deliver a wake.
  assert!(
    !THREADLESS_BUILD,
    "the threaded WASI target has real OS threads"
  );
  assert!(
    cfg!(napi_runtime_os_threads),
    "the threaded WASI target must build the OS-thread machinery"
  );
}

// Memory-size refresh at scheduler handoffs (`on_thread_handoff`). This
// napi-free binary links no allocator wrappers, so only `grow_zero` and the
// hook ever set a thread's `local_pages`. Each test grows the memory on
// another thread and publishes the new size, as napi's allocator does after
// dlmalloc grows it, then reads `local_pages` inside the work under test.
// Every thread that has not refreshed since is below that size, so a
// reading at or above it proves the hook at that site ran; without the hook
// each test fails its assertion.

/// Grow the memory by one page on a new thread and publish the new size,
/// which this returns.
#[cfg(napi_runtime_wasi_threads)]
fn grow_one_page_elsewhere() -> usize {
  std::thread::spawn(|| {
    let old = core::arch::wasm32::memory_grow::<0>(1);
    assert_ne!(old, usize::MAX, "the WASI host must let the memory grow");
    napi_sys::wasi_heap_sync::grow_zero()
  })
  .join()
  .expect("the growing thread must finish")
}

#[cfg(napi_runtime_wasi_threads)]
#[test]
fn wasi_threads_multi_thread_task_polls_refresh_the_memory_size() {
  // `MultiThreadExecutor::run_runnable`: a pool worker polls a task spawned
  // after another thread grew the memory.
  let controller = multi_thread_controller("wasi-handoff-task", 2, 1);
  let pages = grow_one_page_elsewhere();
  let refreshes = napi_sys::wasi_heap_sync::handoff_refreshes();
  let seen = futures::executor::block_on(
    controller.spawn(async { napi_sys::wasi_heap_sync::local_pages() }),
  )
  .expect("the task must finish");
  assert!(
    seen >= pages,
    "the worker polled with a stale memory size: {seen} < {pages} pages"
  );
  assert!(
    napi_sys::wasi_heap_sync::handoff_refreshes() > refreshes,
    "the handoff refresh must be counted"
  );
  controller.shutdown().expect("runtime must stop");
}

#[cfg(napi_runtime_wasi_threads)]
#[test]
fn wasi_threads_current_thread_task_polls_refresh_the_memory_size() {
  // The free `run_runnable`: the thread driving a host turn polls a task
  // after another thread grew the memory.
  use std::sync::mpsc;

  let executor = Arc::new(CurrentThreadExecutor::new(Arc::new(
    RuntimeMetrics::default(),
  )));
  let (seen_tx, seen_rx) = mpsc::channel();
  let wake_executor = Arc::clone(&executor);
  let (runnable, task) = async_task::spawn(
    async move {
      let _ = seen_tx.send(napi_sys::wasi_heap_sync::local_pages());
    },
    move |runnable| wake_executor.schedule(runnable),
  );
  executor.schedule(runnable);
  let pages = grow_one_page_elsewhere();
  executor.drive_host_turn();
  let seen = seen_rx
    .try_recv()
    .expect("one host turn must poll the task");
  futures::executor::block_on(task);
  assert!(
    seen >= pages,
    "the host turn polled with a stale memory size: {seen} < {pages} pages"
  );
}

#[cfg(napi_runtime_wasi_threads)]
#[test]
fn wasi_threads_block_on_polls_refresh_the_memory_size() {
  // `CurrentThreadExecutor::block_on` and
  // `MultiThreadExecutor::parking_block_on`: the caller polls after another
  // thread grew the memory.
  for controller in [
    current_thread_controller("wasi-handoff-block-on"),
    multi_thread_controller("wasi-handoff-parking-block-on", 2, 1),
  ] {
    let pages = grow_one_page_elsewhere();
    let mut seen = 0;
    {
      let mut future = std::pin::pin!(async {
        seen = napi_sys::wasi_heap_sync::local_pages();
      });
      assert_eq!(
        controller.block_on(future.as_mut()),
        BlockOnOutcome::Completed
      );
    }
    assert!(
      seen >= pages,
      "block_on polled with a stale memory size: {seen} < {pages} pages"
    );
    controller.shutdown().expect("runtime must stop");
  }
}

#[cfg(napi_runtime_wasi_threads)]
#[test]
fn wasi_threads_blocking_closures_refresh_the_memory_size() {
  // `RegisteredBlockingFunction::run`: a pool worker starts a closure
  // submitted after another thread grew the memory. Inside it,
  // `cooperative_block_on`: the same worker polls after a second grow.
  let controller = Arc::new(multi_thread_controller("wasi-handoff-blocking", 2, 1));
  let pages = grow_one_page_elsewhere();
  let block_on_controller = Arc::clone(&controller);
  let (start_seen, block_on_pages, block_on_seen) =
    futures::executor::block_on(controller.spawn_blocking(move || {
      let start_seen = napi_sys::wasi_heap_sync::local_pages();
      let block_on_pages = grow_one_page_elsewhere();
      let mut block_on_seen = 0;
      {
        let mut future = std::pin::pin!(async {
          block_on_seen = napi_sys::wasi_heap_sync::local_pages();
        });
        assert_eq!(
          block_on_controller.block_on(future.as_mut()),
          BlockOnOutcome::Completed
        );
      }
      (start_seen, block_on_pages, block_on_seen)
    }))
    .expect("the blocking closure must finish");
  assert!(
    start_seen >= pages,
    "the blocking closure started with a stale memory size: {start_seen} < {pages} pages"
  );
  assert!(
    block_on_seen >= block_on_pages,
    "the cooperative block_on polled with a stale memory size: \
     {block_on_seen} < {block_on_pages} pages"
  );
  controller.shutdown().expect("runtime must stop");
}

#[cfg(napi_runtime_wasi_threads)]
#[test]
fn wasi_threads_inline_blocking_refreshes_the_memory_size() {
  // The CurrentThread inline blocking path: the submitting thread runs the
  // closure itself, after another thread grew the memory.
  let controller = current_thread_controller("wasi-handoff-inline-blocking");
  let pages = grow_one_page_elsewhere();
  let seen =
    futures::executor::block_on(controller.spawn_blocking(napi_sys::wasi_heap_sync::local_pages))
      .expect("the inline blocking closure must finish");
  assert!(
    seen >= pages,
    "the inline blocking closure ran with a stale memory size: {seen} < {pages} pages"
  );
  controller.shutdown().expect("runtime must stop");
}

// `not(napi_runtime_os_threads)` is exactly "wasm and not the threaded WASI
// target": the build script sets the cfg for every non-wasm target plus
// `wasm32-wasip1-threads`.
#[cfg(not(napi_runtime_os_threads))]
#[test]
fn threadless_wasm_still_rejects_multi_thread() {
  let error = RuntimeOptions {
    flavor: RuntimeFlavor::MultiThread,
    ..RuntimeOptions::default()
  }
  .validate()
  .expect_err("threadless WebAssembly cannot run the multi-thread runtime");
  let message = error.to_string();
  assert!(
    message.contains("threadless"),
    "the rejection must name the property that causes it, not the family: {message}"
  );
  assert!(
    message.contains("wasm32-wasip1-threads"),
    "the rejection must name the target that does work: {message}"
  );
}
