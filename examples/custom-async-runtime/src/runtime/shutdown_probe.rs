use std::{
  future::Future,
  path::Path,
  pin::Pin,
  sync::{atomic::Ordering, mpsc, Arc, Mutex},
  thread,
  time::Duration,
};

use napi::bindgen_prelude::{
  AsyncRuntime, AsyncRuntimeRejection, AsyncRuntimeTask, Error, Result, Status,
};

use super::{lock, RuntimeState};

pub(super) struct ShutdownProbe {
  stop: mpsc::SyncSender<()>,
  worker: thread::JoinHandle<()>,
}

impl RuntimeState {
  pub(super) fn start_shutdown_probe(
    self: &Arc<Self>,
    started_path: String,
    stopped_path: String,
  ) -> Result<()> {
    let mut probe = lock(&self.shutdown_probe);
    if probe.is_some() {
      return Err(Error::new(
        Status::GenericFailure,
        "custom runtime shutdown probe is already running",
      ));
    }

    let (stop_tx, stop_rx) = mpsc::sync_channel(0);
    let (started_tx, started_rx) = mpsc::sync_channel(1);
    let state = Arc::clone(self);
    let worker = thread::Builder::new()
      .name("napi-custom-runtime-shutdown-probe".to_owned())
      .spawn(move || {
        state.shutdown_probe_active.store(true, Ordering::Release);
        state.shutdown_probe_starts.fetch_add(1, Ordering::Relaxed);
        let start_result = write_file(Path::new(&started_path), "started")
          .map_err(|error| format!("failed to publish shutdown probe startup: {error}"));
        let started = start_result.is_ok();
        let _ = started_tx.send(start_result);
        if started {
          let _ = stop_rx.recv();
          let _ = write_file(Path::new(&stopped_path), "stopped");
        }
        state.shutdown_probe_active.store(false, Ordering::Release);
        state.shutdown_probe_stops.fetch_add(1, Ordering::Relaxed);
      })
      .map_err(|error| {
        Error::new(
          Status::GenericFailure,
          format!("failed to start custom runtime shutdown probe: {error}"),
        )
      })?;

    match started_rx.recv_timeout(Duration::from_secs(10)) {
      Ok(Ok(())) => {
        *probe = Some(ShutdownProbe {
          stop: stop_tx,
          worker,
        });
        Ok(())
      }
      Ok(Err(error)) => {
        let _ = worker.join();
        Err(Error::new(Status::GenericFailure, error))
      }
      Err(error) => {
        drop(stop_tx);
        let _ = worker.join();
        Err(Error::new(
          Status::GenericFailure,
          format!("custom runtime shutdown probe did not start: {error}"),
        ))
      }
    }
  }

  pub(super) fn stop_shutdown_probe(&self) -> Result<()> {
    let Some(probe) = lock(&self.shutdown_probe).take() else {
      return Ok(());
    };
    let _ = probe.stop.send(());
    probe.worker.join().map_err(|_| {
      Error::new(
        Status::GenericFailure,
        "custom runtime shutdown probe panicked",
      )
    })
  }
}

#[derive(Default)]
pub(crate) struct DuplicateProbeRuntime {
  stopped_path: Mutex<Option<String>>,
}

impl DuplicateProbeRuntime {
  pub(crate) fn with_probe(started_path: String, stopped_path: String) -> Result<Self> {
    // `module_init` runs while the native loader lock is held. Keep a
    // rejected duplicate dormant: a worker started here can block on lazy
    // symbol resolution while this thread waits to join it.
    write_file(Path::new(&started_path), "started").map_err(|error| {
      Error::new(
        Status::GenericFailure,
        format!("failed to publish duplicate probe startup: {error}"),
      )
    })?;
    Ok(Self {
      stopped_path: Mutex::new(Some(stopped_path)),
    })
  }
}

unsafe impl AsyncRuntime for DuplicateProbeRuntime {
  fn spawn(
    &self,
    task: AsyncRuntimeTask,
  ) -> std::result::Result<(), AsyncRuntimeRejection<AsyncRuntimeTask>> {
    Err(AsyncRuntimeRejection::new(
      task,
      Error::from_reason("duplicate probe runtime does not accept tasks"),
    ))
  }

  fn block_on(&self, _future: Pin<&mut dyn Future<Output = ()>>) -> Result<()> {
    Ok(())
  }

  fn shutdown(&self) -> Result<()> {
    let Some(stopped_path) = lock(&self.stopped_path).take() else {
      return Ok(());
    };
    write_file(Path::new(&stopped_path), "stopped").map_err(|error| {
      Error::new(
        Status::GenericFailure,
        format!("failed to publish duplicate probe shutdown: {error}"),
      )
    })
  }
}

fn write_file(path: &Path, contents: &str) -> std::io::Result<()> {
  let temporary_path = path.with_extension("tmp");
  std::fs::write(&temporary_path, contents)?;
  std::fs::rename(temporary_path, path)
}
