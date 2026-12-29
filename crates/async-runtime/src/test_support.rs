//! Re-exec harness for tests that need a process of their own, because they
//! change process-wide state or because the regression they guard against is an
//! abort or a hang.

use std::{
  any::type_name,
  io::Read,
  process::{Command, Stdio},
  thread,
  time::{Duration, Instant},
};

/// Set only in a child process; its value is the case that child must run.
const CASE_ENV: &str = "NAPI_RUNTIME_TEST_SUBPROCESS_CASE";

/// Far above any child's running time, so that a starved CI runner cannot reach
/// it and only a hang does.
const CHILD_TIMEOUT: Duration = Duration::from_secs(60);

/// Fork-style split of a `#[test]` body: `true` in the child process, which must
/// run the body, and `false` in the parent once that child has passed.
///
/// `test` is the calling test itself. The parent panics with `failure` when the
/// child fails, aborts, hangs, or ran no test at all.
#[must_use = "the test body must run only in the child process"]
pub(crate) fn run_in_subprocess(test: impl Fn(), failure: &str) -> bool {
  run_cases_in_subprocesses(test, &[("only", failure)], &[]).is_some()
}

/// [`run_in_subprocess`] with one child per `(case, failure)`, each started with
/// `env` added to its environment. Returns the case to run in a child and `None`
/// in the parent.
#[must_use = "the test body must run only in the child process"]
pub(crate) fn run_cases_in_subprocesses<T: Fn()>(
  _test: T,
  cases: &[(&str, &str)],
  env: &[(&str, &str)],
) -> Option<String> {
  if let Ok(case) = std::env::var(CASE_ENV) {
    return Some(case);
  }
  // A function's type name is its full path; libtest names tests without the crate.
  let path = type_name::<T>();
  let test_name = path.split_once("::").map_or(path, |(_, name)| name);
  for (case, failure) in cases {
    run_child(test_name, case, env, failure);
  }
  None
}

fn run_child(test_name: &str, case: &str, env: &[(&str, &str)], failure: &str) {
  let mut child = Command::new(std::env::current_exe().unwrap())
    .args(["--exact", test_name, "--nocapture"])
    .envs(env.iter().copied())
    .env(CASE_ENV, case)
    .stdin(Stdio::null())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped())
    .spawn()
    .expect("the test subprocess must start");
  // Drained while the child runs: a full pipe would block it until the timeout.
  let stdout = drain(child.stdout.take().unwrap());
  let stderr = drain(child.stderr.take().unwrap());

  let deadline = Instant::now() + CHILD_TIMEOUT;
  let status = loop {
    let status = child
      .try_wait()
      .expect("the subprocess status must be readable");
    if status.is_some() || Instant::now() >= deadline {
      break status;
    }
    thread::sleep(Duration::from_millis(10));
  };
  if status.is_none() {
    let _ = child.kill();
    child
      .wait()
      .expect("the timed-out subprocess must be reaped");
  }
  let stdout = stdout.join().unwrap();
  let stderr = stderr.join().unwrap();

  let Some(status) = status else {
    panic!("{failure}; timed out after {CHILD_TIMEOUT:?}\nstdout={stdout}\nstderr={stderr}");
  };
  assert!(
    status.success(),
    "{failure}; status={:?}\nstdout={stdout}\nstderr={stderr}",
    status.code(),
  );
  // libtest also exits successfully when `--exact` matches nothing.
  assert!(
    stdout.contains("test result: ok. 1 passed;"),
    "{failure}; the subprocess did not run `{test_name}`\nstdout={stdout}\nstderr={stderr}",
  );
}

fn drain(mut pipe: impl Read + Send + 'static) -> thread::JoinHandle<String> {
  thread::spawn(move || {
    let mut output = Vec::new();
    pipe
      .read_to_end(&mut output)
      .expect("the subprocess output must be readable");
    String::from_utf8_lossy(&output).into_owned()
  })
}

/// Starts the process-wide runtime as CurrentThread, with a host driver that only
/// passes each delivery to the returned receiver. The configuration cannot be
/// undone, so call it from a [`run_in_subprocess`] child only.
#[cfg(feature = "napi-task-host")]
pub(crate) fn start_current_thread_runtime() -> (
  crate::async_runtime::CurrentThreadTaskDriverId,
  std::sync::mpsc::Receiver<crate::async_runtime::CurrentThreadTaskDelivery>,
) {
  use std::sync::{Arc, mpsc};

  use crate::async_runtime::{
    CurrentThreadTaskDelivery, CurrentThreadTaskDriver, RuntimeFlavor, RuntimeOptions, configure,
    register_current_thread_task_driver, start,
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

  let (dispatches, deliveries) = mpsc::channel();
  let driver = register_current_thread_task_driver(Arc::new(RecordingTaskDriver { dispatches }));
  (driver, deliveries)
}
