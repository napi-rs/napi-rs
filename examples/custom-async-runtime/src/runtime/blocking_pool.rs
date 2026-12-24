use std::{collections::VecDeque, sync::Arc, thread};

use napi::bindgen_prelude::{Error, Result, Status};

use super::{lock, BlockingWork, RuntimeState};

pub(super) const BLOCKING_WORKER_COUNT: usize = 2;
pub(super) const BLOCKING_QUEUE_CAPACITY: usize = 64;

#[derive(Default)]
pub(super) struct BlockingPoolState {
  queue: VecDeque<BlockingWork>,
  workers: Vec<thread::JoinHandle<()>>,
  accepting: bool,
  active: usize,
  generation: usize,
}

impl RuntimeState {
  pub(super) fn start_blocking_pool(self: &Arc<Self>) -> Result<()> {
    let mut pool = lock(&self.blocking_pool);
    if pool.accepting {
      return Ok(());
    }
    if pool.active != 0 || !pool.queue.is_empty() || !pool.workers.is_empty() {
      return Err(Error::new(
        Status::GenericFailure,
        "custom async runtime cannot restart before its previous blocking worker generation is quiescent",
      ));
    }

    pool.generation = pool.generation.wrapping_add(1);
    let generation = pool.generation;
    pool.accepting = true;
    for index in 0..BLOCKING_WORKER_COUNT {
      let state = Arc::clone(self);
      match thread::Builder::new()
        .name(format!("napi-custom-runtime-blocking-{generation}-{index}"))
        .spawn(move || state.blocking_worker_loop())
      {
        Ok(worker) => pool.workers.push(worker),
        Err(error) => {
          pool.accepting = false;
          let queued = std::mem::take(&mut pool.queue);
          let workers = std::mem::take(&mut pool.workers);
          self.blocking_ready.notify_all();
          drop(pool);
          drop(queued);
          let mut worker_panicked = false;
          for worker in workers {
            worker_panicked |= worker.join().is_err();
          }
          let suffix = if worker_panicked {
            "; a partially started blocking worker panicked during rollback"
          } else {
            ""
          };
          return Err(Error::new(
            Status::GenericFailure,
            format!("failed to start custom runtime blocking worker: {error}{suffix}"),
          ));
        }
      }
    }
    Ok(())
  }

  pub(super) fn submit_blocking_work(
    &self,
    work: BlockingWork,
  ) -> std::result::Result<(), BlockingWork> {
    let mut pool = lock(&self.blocking_pool);
    if !pool.accepting || pool.queue.len() >= BLOCKING_QUEUE_CAPACITY {
      return Err(work);
    }
    pool.queue.push_back(work);
    self.blocking_ready.notify_one();
    Ok(())
  }

  fn blocking_worker_loop(self: Arc<Self>) {
    loop {
      let work = {
        let mut pool = lock(&self.blocking_pool);
        while pool.accepting && pool.queue.is_empty() {
          pool = self
            .blocking_ready
            .wait(pool)
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
        if !pool.accepting {
          return;
        }
        let work = pool
          .queue
          .pop_front()
          .expect("an accepting blocking worker wakes only for queued work");
        pool.active += 1;
        work
      };
      let _active = BlockingWorkGuard {
        runtime: Arc::clone(&self),
      };
      work();
    }
  }

  fn finish_blocking_work(&self) {
    let mut pool = lock(&self.blocking_pool);
    pool.active -= 1;
  }

  pub(super) fn shutdown_blocking_pool(&self) -> Result<()> {
    let (queued, workers) = {
      let mut pool = lock(&self.blocking_pool);
      pool.accepting = false;
      let queued = std::mem::take(&mut pool.queue);
      let workers = std::mem::take(&mut pool.workers);
      self.blocking_ready.notify_all();
      (queued, workers)
    };

    drop(queued);
    let mut worker_panicked = false;
    for worker in workers {
      worker_panicked |= worker.join().is_err();
    }
    let pool = lock(&self.blocking_pool);
    debug_assert_eq!(pool.active, 0);
    debug_assert!(pool.queue.is_empty());
    debug_assert!(pool.workers.is_empty());
    drop(pool);

    if worker_panicked {
      Err(Error::new(
        Status::GenericFailure,
        "custom async runtime blocking worker panicked",
      ))
    } else {
      Ok(())
    }
  }
}

struct BlockingWorkGuard {
  runtime: Arc<RuntimeState>,
}

impl Drop for BlockingWorkGuard {
  fn drop(&mut self) {
    self.runtime.finish_blocking_work();
  }
}
