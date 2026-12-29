use std::{
  future::Future,
  pin::Pin,
  sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex, Weak,
  },
  task::{Context, Poll},
};

use futures::task::{waker_ref, ArcWake};

use super::{lock, RuntimeState};

pub(super) struct Task {
  pub(super) id: usize,
  pub(super) generation: usize,
  pub(super) future: Mutex<Option<Pin<Box<dyn Future<Output = ()> + Send + 'static>>>>,
  pub(super) runtime: Weak<RuntimeState>,
  pub(super) queued: AtomicBool,
  pub(super) cancelled: AtomicBool,
}

impl Task {
  pub(super) fn cancel(self: &Arc<Self>) {
    self.cancelled.store(true, Ordering::Release);
    self.queued.store(false, Ordering::Release);
    let future = lock(&self.future).take();
    drop(future);
    if let Some(runtime) = self.runtime.upgrade() {
      runtime.finish_task(self);
    }
  }

  pub(super) fn poll(self: Arc<Self>) {
    let Some(runtime) = self.runtime.upgrade() else {
      self.cancel();
      return;
    };
    let Some(_poll) = runtime.begin_poll(&self) else {
      self.cancel();
      return;
    };
    let Some(mut future) = lock(&self.future).take() else {
      return;
    };

    runtime.task_polls.fetch_add(1, Ordering::Relaxed);
    let waker = waker_ref(&self);
    let mut context = Context::from_waker(&waker);
    match future.as_mut().poll(&mut context) {
      Poll::Ready(()) => {
        self.cancelled.store(true, Ordering::Release);
        runtime.finish_task(&self);
        runtime.completed_tasks.fetch_add(1, Ordering::Relaxed);
      }
      Poll::Pending => {
        let mut pending = Some(future);
        {
          let mut slot = lock(&self.future);
          if !self.cancelled.load(Ordering::Acquire) {
            *slot = pending.take();
          }
        }
        drop(pending);
        if self.cancelled.load(Ordering::Acquire) {
          runtime.finish_task(&self);
        }
      }
    }
  }
}

impl ArcWake for Task {
  fn wake_by_ref(task: &Arc<Self>) {
    let Some(runtime) = task.runtime.upgrade() else {
      return;
    };
    runtime.wake_calls.fetch_add(1, Ordering::Relaxed);
    if runtime.enqueue(task.clone()) && !runtime.defer_next_task_wake.swap(false, Ordering::AcqRel)
    {
      runtime.drain();
    }
  }
}
