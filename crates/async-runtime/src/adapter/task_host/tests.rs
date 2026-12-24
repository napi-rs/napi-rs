use super::*;
#[cfg(not(target_family = "wasm"))]
use crate::test_support::run_in_subprocess;

#[cfg(feature = "napi-task-host")]
fn native_task_host_with_raw_owner(raw: usize) -> NativeCurrentThreadTaskHostInner {
  NativeCurrentThreadTaskHostInner {
    threadsafe_function: std::sync::Mutex::new(Some(raw)),
    dead: std::sync::atomic::AtomicBool::new(false),
    environment_closing: std::sync::atomic::AtomicBool::new(false),
    host_registration: u64::MAX,
    registration: std::sync::Mutex::default(),
  }
}

#[cfg(feature = "napi-task-host")]
#[test]
fn native_task_host_competing_release_paths_retire_the_raw_owner_once() {
  let inner = std::sync::Arc::new(native_task_host_with_raw_owner(1));
  let releases = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
  let barrier = std::sync::Arc::new(std::sync::Barrier::new(3));
  let mut threads = Vec::new();

  for mode in [
    napi::sys::ThreadsafeFunctionReleaseMode::release,
    napi::sys::ThreadsafeFunctionReleaseMode::abort,
  ] {
    let inner = std::sync::Arc::clone(&inner);
    let releases = std::sync::Arc::clone(&releases);
    let barrier = std::sync::Arc::clone(&barrier);
    threads.push(std::thread::spawn(move || {
      barrier.wait();
      inner.release_threadsafe_function_with(mode, |threadsafe_function, _| {
        assert_eq!(threadsafe_function as usize, 1);
        releases.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        napi::sys::Status::napi_ok
      });
    }));
  }

  barrier.wait();
  for thread in threads {
    thread.join().unwrap();
  }
  assert_eq!(releases.load(std::sync::atomic::Ordering::SeqCst), 1);
  assert!(
    inner
      .threadsafe_function
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner)
      .is_none()
  );
}

#[cfg(feature = "napi-task-host")]
#[test]
fn native_task_host_closing_call_retires_owner_without_a_second_release() {
  let inner = native_task_host_with_raw_owner(1);
  let status = inner
    .call_threadsafe_function_with(std::ptr::null_mut(), |threadsafe_function, _| {
      assert_eq!(threadsafe_function as usize, 1);
      napi::sys::Status::napi_closing
    })
    .expect("the fake TSFN owner must be callable");

  assert_eq!(status, napi::sys::Status::napi_closing);
  assert!(
    inner
      .environment_closing
      .load(std::sync::atomic::Ordering::SeqCst)
  );
  let releases = std::sync::atomic::AtomicUsize::new(0);
  inner.release_threadsafe_function_with(
    napi::sys::ThreadsafeFunctionReleaseMode::release,
    |_, _| {
      releases.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
      napi::sys::Status::napi_ok
    },
  );
  assert_eq!(
    releases.load(std::sync::atomic::Ordering::SeqCst),
    0,
    "napi_closing already retired the initial acquisition and invalidated the pointer"
  );
}

#[cfg(all(feature = "napi-task-host", not(target_family = "wasm")))]
#[test]
fn native_task_host_null_env_retires_payload_and_recovers_exact_delivery() {
  if run_in_subprocess(
    native_task_host_null_env_retires_payload_and_recovers_exact_delivery,
    "the null-env task-host regression failed",
  ) {
    use std::sync::{Arc, mpsc};
    use std::time::Duration;

    use crate::async_runtime::{
      CurrentThreadTaskDelivery, CurrentThreadTaskDriver, RuntimeFlavor, RuntimeOptions, configure,
      register_current_thread_task_driver, shutdown, spawn_detached, start,
      unregister_current_thread_task_driver,
    };

    struct RecordingTaskDriver {
      dispatches: mpsc::Sender<CurrentThreadTaskDelivery>,
    }

    impl CurrentThreadTaskDriver for RecordingTaskDriver {
      fn dispatch(&self, delivery: CurrentThreadTaskDelivery) -> bool {
        self.dispatches.send(delivery).is_ok()
      }
    }

    configure(RuntimeOptions {
      flavor: RuntimeFlavor::CurrentThread,
      worker_threads: 1,
      max_blocking_tasks: 1,
      ..RuntimeOptions::default()
    })
    .expect("the isolated runtime must accept CurrentThread configuration");
    start().expect("the isolated CurrentThread runtime must start");

    let (dispatch_tx, dispatch_rx) = mpsc::channel();
    let driver_id = register_current_thread_task_driver(Arc::new(RecordingTaskDriver {
      dispatches: dispatch_tx,
    }));
    let (completed_tx, completed_rx) = mpsc::channel();
    spawn_detached(async move {
      completed_tx
        .send(())
        .expect("the completion observer must remain live");
    });

    let payload_drops = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let first_delivery = dispatch_rx
      .recv_timeout(Duration::from_secs(2))
      .expect("the queued task must publish its first host delivery");
    let first_payload = Box::into_raw(Box::new(
      NativeCurrentThreadTaskHostPayload::with_drop_observer(
        first_delivery,
        Arc::clone(&payload_drops),
      ),
    ))
    .cast();
    unsafe {
      call_native_current_thread_task_host(
        std::ptr::null_mut(),
        std::ptr::null_mut(),
        std::ptr::null_mut(),
        first_payload,
      );
    }
    assert_eq!(
      payload_drops.load(std::sync::atomic::Ordering::SeqCst),
      1,
      "the null-env callback must destroy its queued payload exactly once"
    );

    let replacement_delivery = dispatch_rx
      .recv_timeout(Duration::from_secs(2))
      .expect("the exact failed delivery must publish one replacement");
    assert_ne!(
      replacement_delivery, first_delivery,
      "recovery must use a fresh registration-scoped delivery capability"
    );
    let replacement_payload = Box::into_raw(Box::new(
      NativeCurrentThreadTaskHostPayload::with_drop_observer(
        replacement_delivery,
        Arc::clone(&payload_drops),
      ),
    ))
    .cast();
    let fake_env = std::ptr::NonNull::<std::ffi::c_void>::dangling()
      .as_ptr()
      .cast();
    unsafe {
      call_native_current_thread_task_host(
        fake_env,
        std::ptr::null_mut(),
        std::ptr::null_mut(),
        replacement_payload,
      );
    }

    completed_rx
      .recv_timeout(Duration::from_secs(2))
      .expect("the replacement host delivery must run the queued task");
    assert_eq!(
      payload_drops.load(std::sync::atomic::Ordering::SeqCst),
      2,
      "successful recovery must also destroy its queued payload exactly once"
    );
    assert!(
      matches!(dispatch_rx.try_recv(), Err(mpsc::TryRecvError::Empty)),
      "successful replacement acknowledgement must not publish another delivery"
    );

    unregister_current_thread_task_driver(driver_id);
    shutdown().expect("the isolated CurrentThread runtime must shut down cleanly");
  }
}

#[cfg(all(feature = "napi-task-host", not(target_family = "wasm")))]
#[test]
fn native_task_host_callback_lease_covers_ack_payload_and_restart() {
  if run_in_subprocess(
    native_task_host_callback_lease_covers_ack_payload_and_restart,
    "the native task-host callback lease regression failed",
  ) {
    use std::sync::{Arc, mpsc};
    use std::time::{Duration, Instant};

    use crate::async_runtime::{
      CurrentThreadTaskDelivery, CurrentThreadTaskDriver, RuntimeFlavor, RuntimeOptions, configure,
      register_current_thread_task_driver, shutdown, spawn_detached, start, try_spawn_detached,
      unregister_current_thread_task_driver,
    };

    struct RecordingTaskDriver {
      dispatches: mpsc::Sender<CurrentThreadTaskDelivery>,
    }

    impl CurrentThreadTaskDriver for RecordingTaskDriver {
      fn dispatch(&self, delivery: CurrentThreadTaskDelivery) -> bool {
        self.dispatches.send(delivery).is_ok()
      }
    }

    configure(RuntimeOptions {
      flavor: RuntimeFlavor::CurrentThread,
      worker_threads: 1,
      max_blocking_tasks: 1,
      ..RuntimeOptions::default()
    })
    .expect("the isolated runtime must accept CurrentThread configuration");
    start().expect("the isolated CurrentThread runtime must start");

    let (dispatch_tx, dispatch_rx) = mpsc::channel();
    let driver_id = register_current_thread_task_driver(Arc::new(RecordingTaskDriver {
      dispatches: dispatch_tx,
    }));
    let (task_completed_tx, task_completed_rx) = mpsc::channel();
    spawn_detached(async move {
      task_completed_tx
        .send(())
        .expect("the task completion observer must remain live");
    });
    let delivery = dispatch_rx
      .recv_timeout(Duration::from_secs(2))
      .expect("the queued task must publish one native host delivery");

    let payload_drops = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let payload = Box::into_raw(Box::new(
      NativeCurrentThreadTaskHostPayload::with_drop_observer(delivery, Arc::clone(&payload_drops)),
    ))
    .cast::<std::ffi::c_void>() as usize;
    let (after_drive_tx, after_drive_rx) = mpsc::channel();
    let (release_after_drive_tx, release_after_drive_rx) = mpsc::channel();
    let (after_payload_tx, after_payload_rx) = mpsc::channel();
    let (release_after_payload_tx, release_after_payload_rx) = mpsc::channel();
    let callback = std::thread::spawn(move || {
      NATIVE_TASK_HOST_AFTER_DRIVE_TEST_HOOK.with(|slot| {
        *slot.borrow_mut() = Some(Box::new(move || {
          after_drive_tx.send(()).unwrap();
          release_after_drive_rx.recv().unwrap();
        }));
      });
      NATIVE_TASK_HOST_AFTER_PAYLOAD_DROP_TEST_HOOK.with(|slot| {
        *slot.borrow_mut() = Some(Box::new(move || {
          after_payload_tx.send(()).unwrap();
          release_after_payload_rx.recv().unwrap();
        }));
      });
      let fake_env = std::ptr::NonNull::<std::ffi::c_void>::dangling()
        .as_ptr()
        .cast();
      unsafe {
        call_native_current_thread_task_host(
          fake_env,
          std::ptr::null_mut(),
          std::ptr::null_mut(),
          payload as *mut std::ffi::c_void,
        );
      }
    });

    after_drive_rx
      .recv_timeout(Duration::from_secs(2))
      .expect("the native callback must pause after driving the host turn");
    task_completed_rx
      .recv_timeout(Duration::from_secs(2))
      .expect("the host turn must run the queued task before acknowledgement");

    let (shutdown_tx, shutdown_rx) = mpsc::channel();
    let shutdown_thread = std::thread::spawn(move || {
      shutdown_tx.send(shutdown()).unwrap();
    });
    // Hang detector: the freshly spawned shutdown thread must get CPU and
    // publish the stopping lifecycle -- generous for starved CI runners.
    let stopping_deadline = Instant::now() + Duration::from_secs(10);
    loop {
      match try_spawn_detached(async {}) {
        Ok(()) => {
          assert!(
            Instant::now() < stopping_deadline,
            "shutdown did not publish the stopping lifecycle"
          );
          std::thread::yield_now();
        }
        Err(future) => {
          drop(future);
          break;
        }
      }
    }
    assert!(
      shutdown_rx
        .recv_timeout(Duration::from_millis(200))
        .is_err(),
      "shutdown must wait after drive until delivery acknowledgement and payload destruction"
    );

    let (restart_tx, restart_rx) = mpsc::channel();
    let restart_thread = std::thread::spawn(move || {
      start().expect("the runtime must restart after the old callback retires");
      restart_tx.send(()).unwrap();
    });
    assert!(
      restart_rx.recv_timeout(Duration::from_millis(200)).is_err(),
      "restart must not overlap the old callback before acknowledgement"
    );

    release_after_drive_tx.send(()).unwrap();
    after_payload_rx
      .recv_timeout(Duration::from_secs(2))
      .expect("the callback must pause after acknowledging and destroying its payload");
    assert_eq!(
      payload_drops.load(std::sync::atomic::Ordering::SeqCst),
      1,
      "the acknowledged callback must destroy its payload before releasing the lease"
    );
    assert!(
      shutdown_rx
        .recv_timeout(Duration::from_millis(200))
        .is_err(),
      "shutdown must remain blocked after acknowledgement and payload destruction"
    );
    assert!(
      restart_rx.recv_timeout(Duration::from_millis(200)).is_err(),
      "restart must remain blocked until the callback lease retires"
    );

    release_after_payload_tx.send(()).unwrap();
    callback.join().unwrap();
    shutdown_rx
      .recv_timeout(Duration::from_secs(2))
      .expect("shutdown must finish after the callback lease retires")
      .unwrap();
    restart_rx
      .recv_timeout(Duration::from_secs(2))
      .expect("restart must finish after old-generation shutdown");
    shutdown_thread.join().unwrap();
    restart_thread.join().unwrap();

    unregister_current_thread_task_driver(driver_id);
    shutdown().expect("the replacement CurrentThread runtime must shut down cleanly");
  }
}
