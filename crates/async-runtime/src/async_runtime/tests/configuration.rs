use super::*;

// ---- Runtime option validation and configuration immutability -------------
// These build `RuntimeOptions`/`RuntimeController` LOCALLY and never touch the
// global `RUNTIME` singleton, so they stay deterministic and order-independent.

#[test]
fn validate_rejects_zero_worker_threads() {
  let error = RuntimeOptions {
    flavor: RuntimeFlavor::MultiThread,
    worker_threads: 0,
    max_blocking_tasks: 1,
    thread_name_prefix: "rd8".to_string(),
    park_deadline: None,
    drain_linger: DEFAULT_DRAIN_LINGER,
  }
  .validate()
  .expect_err("worker_threads == 0 must be rejected");
  assert_eq!(
    error.to_string(),
    "worker_threads must be greater than zero"
  );
}

#[test]
fn validate_rejects_zero_max_blocking_tasks() {
  let error = RuntimeOptions {
    flavor: RuntimeFlavor::MultiThread,
    worker_threads: 2,
    max_blocking_tasks: 0,
    thread_name_prefix: "rd8".to_string(),
    park_deadline: None,
    drain_linger: DEFAULT_DRAIN_LINGER,
  }
  .validate()
  .expect_err("max_blocking_tasks == 0 must be rejected");
  assert_eq!(
    error.to_string(),
    "max_blocking_tasks must be greater than zero"
  );
}

#[test]
fn validate_current_thread_coerces_worker_threads_to_one() {
  // CurrentThread forces `worker_threads` to 1; `max_blocking_tasks` is then
  // clamped to `.min(worker_threads)` == 1.
  let validated = RuntimeOptions {
    flavor: RuntimeFlavor::CurrentThread,
    worker_threads: 8,
    max_blocking_tasks: 8,
    thread_name_prefix: "rd8".to_string(),
    park_deadline: None,
    drain_linger: DEFAULT_DRAIN_LINGER,
  }
  .validate()
  .expect("CurrentThread options must validate");
  assert_eq!(validated.flavor, RuntimeFlavor::CurrentThread);
  assert_eq!(validated.worker_threads, 1);
  assert_eq!(validated.max_blocking_tasks, 1);
}

// `validate()` rejects `MultiThread` on builds that cannot create OS threads
// (after applying the clamp), so this success assertion is valid only where
// `napi_runtime_os_threads` holds: native and `wasm32-wasip1-threads`.
#[cfg(napi_runtime_os_threads)]
#[test]
fn validate_reserves_one_worker_from_blocking_admission() {
  let validated = RuntimeOptions {
    flavor: RuntimeFlavor::MultiThread,
    worker_threads: 2,
    max_blocking_tasks: 8,
    thread_name_prefix: "rd8".to_string(),
    park_deadline: None,
    drain_linger: DEFAULT_DRAIN_LINGER,
  }
  .validate()
  .expect("MultiThread options must validate");
  assert_eq!(validated.worker_threads, 2);
  assert_eq!(validated.max_blocking_tasks, 1);
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn validate_promotes_multi_thread_one_to_truthful_two_worker_minimum() {
  let validated = RuntimeOptions {
    flavor: RuntimeFlavor::MultiThread,
    worker_threads: 1,
    max_blocking_tasks: 8,
    thread_name_prefix: "rd8-minimum".to_string(),
    park_deadline: None,
    drain_linger: DEFAULT_DRAIN_LINGER,
  }
  .validate()
  .expect("MultiThread options must validate");
  assert_eq!(validated.worker_threads, 2);
  assert_eq!(validated.max_blocking_tasks, 1);
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn validate_applies_worker_caps_before_blocking_reserve_and_reporting() {
  let simulated_32_bit = RuntimeOptions {
    flavor: RuntimeFlavor::MultiThread,
    worker_threads: 256,
    max_blocking_tasks: 256,
    thread_name_prefix: "rd8-rayon-cap-32".to_string(),
    park_deadline: None,
    drain_linger: DEFAULT_DRAIN_LINGER,
  }
  .validate_with_rayon_max_threads(Some(255))
  .expect("a 32-bit-sized request must clamp to Rayon's 255-thread cap");
  assert_eq!(simulated_32_bit.worker_threads, 255);
  assert_eq!(simulated_32_bit.max_blocking_tasks, 254);

  let rayon_max_threads = max_num_threads();
  let requested_threads = rayon_max_threads
    .max(MAX_ASYNC_RUNTIME_WORKER_THREADS)
    .checked_add(1)
    .expect("supported worker counts must leave room for an oversized request");
  let controller = RuntimeController::new();
  controller
    .configure(RuntimeOptions {
      flavor: RuntimeFlavor::MultiThread,
      worker_threads: requested_threads,
      max_blocking_tasks: requested_threads,
      thread_name_prefix: "rd8-rayon-cap".to_string(),
      park_deadline: None,
      drain_linger: DEFAULT_DRAIN_LINGER,
    })
    .expect("an oversized request must clamp to the production worker ceiling");

  let reported = controller.options();
  let expected_workers = rayon_max_threads.min(MAX_ASYNC_RUNTIME_WORKER_THREADS);
  assert_eq!(reported.worker_threads, expected_workers);
  assert_eq!(
    reported.max_blocking_tasks,
    expected_workers - 1,
    "the blocking cap must reserve a lane from the physically realizable worker count"
  );
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn drain_linger_extreme_values_are_clamped_and_zero_disables() {
  // u64::MAX microseconds (the exact value an unvalidated
  // `NAPI_RUNTIME_DRAIN_LINGER_US` typo used to freeze into the process
  // via the removed OnceLock) must clamp to the ceiling everywhere a
  // budget enters the system: full options validation, a partial patch
  // through the controller, and the executor's defensive constructor
  // clamp for direct unvalidated test construction.
  let extreme = Duration::from_micros(u64::MAX);
  let validated = RuntimeOptions {
    flavor: RuntimeFlavor::MultiThread,
    worker_threads: 2,
    max_blocking_tasks: 1,
    thread_name_prefix: "linger-clamp".to_string(),
    park_deadline: None,
    drain_linger: extreme,
  }
  .validate_with_rayon_max_threads(Some(2))
  .expect("an extreme linger budget must clamp, not fail validation");
  assert_eq!(validated.drain_linger, MAX_DRAIN_LINGER);

  let controller = RuntimeController::new();
  controller
    .configure_partial(RuntimeOptionsPatch {
      drain_linger: Some(extreme),
      ..RuntimeOptionsPatch::default()
    })
    .expect("an extreme linger patch must clamp, not fail validation");
  assert_eq!(
    controller.options().drain_linger,
    MAX_DRAIN_LINGER,
    "introspection must report the clamped budget, not the requested one"
  );
  controller
    .configure_partial(RuntimeOptionsPatch {
      drain_linger: Some(Duration::ZERO),
      ..RuntimeOptionsPatch::default()
    })
    .expect("ZERO (lingering disabled) must remain a valid budget");
  assert_eq!(controller.options().drain_linger, Duration::ZERO);

  let metrics = Arc::new(RuntimeMetrics::default());
  let unvalidated = RuntimeOptions {
    flavor: RuntimeFlavor::MultiThread,
    worker_threads: 2,
    max_blocking_tasks: 2,
    thread_name_prefix: "linger-clamp-exec".to_string(),
    park_deadline: None,
    drain_linger: extreme,
  };
  let executor = MultiThreadExecutor::new(&unvalidated, metrics)
    .expect("the executor must construct with an extreme unvalidated budget");
  assert_eq!(
    executor.drain_linger,
    Some(MAX_DRAIN_LINGER),
    "the constructor's defensive clamp must bound unvalidated budgets"
  );

  let metrics = Arc::new(RuntimeMetrics::default());
  let disabled = RuntimeOptions {
    flavor: RuntimeFlavor::MultiThread,
    worker_threads: 2,
    max_blocking_tasks: 2,
    thread_name_prefix: "linger-clamp-off".to_string(),
    park_deadline: None,
    drain_linger: Duration::ZERO,
  };
  let executor = MultiThreadExecutor::new(&disabled, metrics)
    .expect("the executor must construct with lingering disabled");
  assert_eq!(executor.drain_linger, None, "ZERO must disable lingering");
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn runtime_controller_default_reserves_one_worker_from_blocking_admission() {
  let controller = RuntimeController::new();
  let options = controller.options();
  assert_eq!(options.flavor, RuntimeFlavor::MultiThread);
  assert_eq!(
    options.max_blocking_tasks,
    options.worker_threads.saturating_sub(1).max(1),
    "the unconfigured Rust API must use the same validated reserve as the binding"
  );
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn concurrent_partial_configuration_merges_from_latest_committed_options() {
  use std::{sync::mpsc, time::Duration};

  let controller = Arc::new(multi_thread_controller("partial-config-race", 8, 1));
  let (first_merged_tx, first_merged_rx) = mpsc::sync_channel(1);
  let (release_first_tx, release_first_rx) = mpsc::sync_channel(1);
  let first_controller = Arc::clone(&controller);
  let first = std::thread::spawn(move || {
    first_controller
      .configure_partial_inner(
        RuntimeOptionsPatch {
          max_blocking_tasks: Some(3),
          ..RuntimeOptionsPatch::default()
        },
        |candidate| {
          assert_eq!(
            (candidate.worker_threads, candidate.max_blocking_tasks),
            (8, 3)
          );
          first_merged_tx
            .send(())
            .expect("the race coordinator must still be listening");
          release_first_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("the first partial configuration must be released");
        },
      )
      .expect("the first partial configuration must commit");
  });
  first_merged_rx
    .recv_timeout(Duration::from_secs(5))
    .expect("the first partial configuration must hold the controller lock after merging");

  let (second_started_tx, second_started_rx) = mpsc::sync_channel(1);
  let (second_candidate_tx, second_candidate_rx) = mpsc::sync_channel(1);
  let second_controller = Arc::clone(&controller);
  let second = std::thread::spawn(move || {
    second_started_tx
      .send(())
      .expect("the race coordinator must still be listening");
    second_controller
      .configure_partial_inner(
        RuntimeOptionsPatch {
          worker_threads: Some(6),
          ..RuntimeOptionsPatch::default()
        },
        |candidate| {
          second_candidate_tx
            .send((candidate.worker_threads, candidate.max_blocking_tasks))
            .expect("the race coordinator must still be listening");
        },
      )
      .expect("the second partial configuration must commit");
  });
  second_started_rx
    .recv_timeout(Duration::from_secs(5))
    .expect("the second partial configuration thread must start");
  release_first_tx
    .send(())
    .expect("the first partial configuration must still be waiting");

  first
    .join()
    .expect("the first configuration thread must not panic");
  second
    .join()
    .expect("the second configuration thread must not panic");
  assert_eq!(
    second_candidate_rx
      .recv_timeout(Duration::from_secs(5))
      .expect("the second partial configuration must expose its merged candidate"),
    (6, 3),
    "the second caller must merge against the first caller's committed options"
  );

  let options = controller.options();
  assert_eq!((options.worker_threads, options.max_blocking_tasks), (6, 3));
  assert_eq!(options.thread_name_prefix, "partial-config-race");
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn invalid_concurrent_partial_configuration_cannot_overwrite_a_valid_peer() {
  use std::{sync::mpsc, time::Duration};

  let controller = Arc::new(multi_thread_controller("partial-config-rollback", 6, 2));
  let (invalid_merged_tx, invalid_merged_rx) = mpsc::sync_channel(1);
  let (release_invalid_tx, release_invalid_rx) = mpsc::sync_channel(1);
  let invalid_controller = Arc::clone(&controller);
  let invalid = std::thread::spawn(move || {
    invalid_controller
      .configure_partial_inner(
        RuntimeOptionsPatch {
          worker_threads: Some(0),
          ..RuntimeOptionsPatch::default()
        },
        |candidate| {
          assert_eq!(
            (candidate.worker_threads, candidate.max_blocking_tasks),
            (0, 2)
          );
          invalid_merged_tx
            .send(())
            .expect("the race coordinator must still be listening");
          release_invalid_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("the invalid partial configuration must be released");
        },
      )
      .expect_err("the invalid partial configuration must be rejected")
      .to_string()
  });
  invalid_merged_rx
    .recv_timeout(Duration::from_secs(5))
    .expect("the invalid partial configuration must hold the lock after merging");

  let (valid_started_tx, valid_started_rx) = mpsc::sync_channel(1);
  let (valid_candidate_tx, valid_candidate_rx) = mpsc::sync_channel(1);
  let valid_controller = Arc::clone(&controller);
  let valid = std::thread::spawn(move || {
    valid_started_tx
      .send(())
      .expect("the race coordinator must still be listening");
    valid_controller
      .configure_partial_inner(
        RuntimeOptionsPatch {
          max_blocking_tasks: Some(4),
          ..RuntimeOptionsPatch::default()
        },
        |candidate| {
          valid_candidate_tx
            .send((candidate.worker_threads, candidate.max_blocking_tasks))
            .expect("the race coordinator must still be listening");
        },
      )
      .expect("the valid partial configuration must commit");
  });
  valid_started_rx
    .recv_timeout(Duration::from_secs(5))
    .expect("the valid partial configuration thread must start");
  release_invalid_tx
    .send(())
    .expect("the invalid partial configuration must still be waiting");

  assert_eq!(
    invalid
      .join()
      .expect("the invalid configuration thread must not panic"),
    "worker_threads must be greater than zero"
  );
  valid
    .join()
    .expect("the valid configuration thread must not panic");
  assert_eq!(
    valid_candidate_rx
      .recv_timeout(Duration::from_secs(5))
      .expect("the valid partial configuration must expose its merged candidate"),
    (6, 4),
    "the valid caller must merge against the last committed options, not the rejected candidate"
  );

  let options = controller.options();
  assert_eq!((options.worker_threads, options.max_blocking_tasks), (6, 4));
  assert_eq!(options.thread_name_prefix, "partial-config-rollback");
}

#[test]
fn configure_after_backend_started_is_rejected() {
  // A local controller, not the global `RUNTIME`. Use a CurrentThread backend
  // so starting it is cheap and spawns no OS threads.
  let controller = RuntimeController::new();
  controller
    .configure(RuntimeOptions {
      flavor: RuntimeFlavor::CurrentThread,
      worker_threads: 1,
      max_blocking_tasks: 1,
      thread_name_prefix: "rd8".to_string(),
      park_deadline: None,
      drain_linger: DEFAULT_DRAIN_LINGER,
    })
    .expect("first configure before the backend exists must succeed");

  // Materialize the backend; further configuration must now be refused.
  let _backend = controller.backend();

  let error = controller
    .configure(RuntimeOptions::default())
    .expect_err("configure after the backend started must be rejected");
  assert_eq!(
    error.to_string(),
    "the async runtime configuration is frozen; configure it before the first async call"
  );
}

#[test]
fn partial_configuration_after_backend_started_is_rejected() {
  let controller = current_thread_controller("partial-config-frozen");
  let _backend = controller.backend();

  let error = controller
    .configure_partial(RuntimeOptionsPatch {
      worker_threads: Some(2),
      ..RuntimeOptionsPatch::default()
    })
    .expect_err("partial configuration after the backend started must be rejected");
  assert_eq!(
    error.to_string(),
    "the async runtime configuration is frozen; configure it before the first async call"
  );
}

fn multi_thread_options(worker_threads: usize) -> RuntimeOptions {
  RuntimeOptions {
    flavor: RuntimeFlavor::MultiThread,
    worker_threads,
    max_blocking_tasks: worker_threads,
    thread_name_prefix: "pool-workers".to_string(),
    park_deadline: None,
    drain_linger: DEFAULT_DRAIN_LINGER,
  }
}

#[test]
fn pool_workers_follow_the_validated_flavor_and_worker_count() {
  let validate = |options: RuntimeOptions| {
    options
      .validate_with_rayon_max_threads(Some(MAX_ASYNC_RUNTIME_WORKER_THREADS))
      .expect("options must validate")
  };
  assert_eq!(pool_workers_for(&validate(multi_thread_options(3))), 3);
  // MultiThread is clamped to at least two lanes.
  assert_eq!(pool_workers_for(&validate(multi_thread_options(1))), 2);
  // CurrentThread runs on the host's thread: no pool Worker.
  assert_eq!(
    pool_workers_for(&validate(RuntimeOptions {
      flavor: RuntimeFlavor::CurrentThread,
      ..multi_thread_options(8)
    })),
    0
  );
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn pool_workers_mirror_every_successful_configure() {
  let controller = RuntimeController::new();
  assert_eq!(
    controller.pool_workers(),
    pool_workers_for(&controller.options()),
    "the initial value mirrors the default options"
  );

  controller
    .configure(multi_thread_options(3))
    .expect("configure before the backend exists must succeed");
  assert_eq!(controller.pool_workers(), 3);

  controller
    .configure_partial(RuntimeOptionsPatch {
      worker_threads: Some(5),
      ..RuntimeOptionsPatch::default()
    })
    .expect("partial configure before the backend exists must succeed");
  assert_eq!(controller.pool_workers(), 5);

  controller
    .configure_partial(RuntimeOptionsPatch {
      worker_threads: Some(1),
      ..RuntimeOptionsPatch::default()
    })
    .expect("a MultiThread count below two is clamped, not rejected");
  assert_eq!(controller.pool_workers(), 2);

  controller
    .configure_partial(RuntimeOptionsPatch {
      flavor: Some(RuntimeFlavor::CurrentThread),
      ..RuntimeOptionsPatch::default()
    })
    .expect("switching to CurrentThread must succeed");
  assert_eq!(controller.pool_workers(), 0);

  controller
    .configure(multi_thread_options(4))
    .expect("configure before the backend exists must succeed");
  assert_eq!(controller.pool_workers(), 4);

  // A configure that fails validation changes nothing.
  controller
    .configure(multi_thread_options(0))
    .expect_err("zero workers must be rejected");
  controller
    .configure_partial(RuntimeOptionsPatch {
      worker_threads: Some(0),
      ..RuntimeOptionsPatch::default()
    })
    .expect_err("zero workers must be rejected");
  assert_eq!(controller.pool_workers(), 4);
}

#[test]
fn pool_workers_survive_a_frozen_configure() {
  let controller = current_thread_controller("pool-workers-frozen");
  assert_eq!(controller.pool_workers(), 0);
  let _backend = controller.backend();

  controller
    .configure(multi_thread_options(3))
    .expect_err("configure after the backend started must be rejected");
  controller
    .configure_partial(RuntimeOptionsPatch {
      flavor: Some(RuntimeFlavor::MultiThread),
      worker_threads: Some(3),
      ..RuntimeOptionsPatch::default()
    })
    .expect_err("partial configuration after the backend started must be rejected");
  assert_eq!(controller.pool_workers(), 0);
  assert_eq!(controller.options().flavor, RuntimeFlavor::CurrentThread);
}

#[cfg(napi_runtime_os_threads)]
#[test]
fn pool_workers_drop_to_zero_once_the_backend_started() {
  let controller = RuntimeController::new();
  controller
    .configure(multi_thread_options(3))
    .expect("configure before the backend exists must succeed");
  assert_eq!(controller.pool_workers(), 3);

  // Building the backend spawns all three pool threads.
  drop(controller.backend());
  assert_eq!(controller.pool_workers(), 0);

  // A restart from `Stopped` builds a new backend and spawns its threads.
  controller
    .shutdown()
    .expect("the first generation must stop");
  assert_eq!(controller.pool_workers(), 0);
  controller.start().expect("the runtime must restart");
  assert_eq!(controller.pool_workers(), 0);
  controller
    .shutdown()
    .expect("the restarted runtime must stop");
}
