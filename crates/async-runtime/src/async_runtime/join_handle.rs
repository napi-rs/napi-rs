use super::*;

pub(super) enum JoinHandleInner<T> {
  Task {
    task: FallibleTask<Result<ContainedTaskOutput<T>, JoinError>>,
    awaiter: Option<PanicContainedWakerCache>,
    #[cfg(napi_runtime_os_threads)]
    dependency: Arc<TaskDependency>,
  },
  #[cfg(napi_runtime_os_threads)]
  Blocking {
    receiver: oneshot::Receiver<Result<ContainedTaskOutput<T>, JoinError>>,
    dependency: BlockingDependency,
    /// Every dependency this handle has published, so detaching retires each
    /// in O(1) instead of searching for them by job id.
    published: PublishedBlockingDependencies,
  },
  Ready(Option<Result<ContainedTaskOutput<T>, JoinError>>),
}

pub struct JoinHandle<T>(pub(super) JoinHandleInner<T>);

impl<T> Unpin for JoinHandle<T> {}

impl<T> JoinHandle<T> {
  fn detach_task(&mut self) {
    let inner = std::mem::replace(&mut self.0, JoinHandleInner::Ready(None));
    match inner {
      JoinHandleInner::Task {
        task,
        awaiter: _,
        #[cfg(napi_runtime_os_threads)]
        dependency,
      } => {
        #[cfg(napi_runtime_os_threads)]
        let current_dependencies = dependency.snapshot_all_live();
        #[cfg(napi_runtime_os_threads)]
        dependency.clear_waiter();
        task.detach();
        #[cfg(napi_runtime_os_threads)]
        // Dependency cleanup may wake an arbitrary caller-provided waker.
        // Retire the task first, then contain the notification boundary so
        // reentrant wake code cannot observe a half-detached handle.
        let _ = catch_unwind_contained(|| {
          clear_propagated_blocking_dependencies(&current_dependencies);
        });
      }
      #[cfg(napi_runtime_os_threads)]
      JoinHandleInner::Blocking {
        receiver,
        dependency: _,
        published,
      } => {
        // A completed result may already be buffered in the receiver. Its
        // destructor is user code and must receive the same containment as an
        // immediate CurrentThread result.
        let _ = catch_unwind_contained(|| drop(receiver));
        // Notify only after receiver retirement, and keep that arbitrary waker
        // behind an independent unwind boundary.
        let _ = catch_unwind_contained(|| clear_blocking_dependency(published));
      }
      JoinHandleInner::Ready(result) => {
        let _ = catch_unwind_contained(|| drop(result));
      }
    }
  }

  pub fn detach(mut self) {
    self.detach_task();
  }
}

impl<T> Drop for JoinHandle<T> {
  fn drop(&mut self) {
    // Tokio's JoinHandle detaches on drop. Preserve that compatibility:
    // fire-and-forget callers must not silently cancel work merely because
    // they ignore the returned handle.
    self.detach_task();
  }
}

impl<T> Future for JoinHandle<T> {
  type Output = Result<T, JoinError>;

  fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
    match &mut self.get_mut().0 {
      JoinHandleInner::Task {
        task,
        awaiter: awaiter_slot,
        #[cfg(napi_runtime_os_threads)]
        dependency,
      } => {
        let awaiter = match awaiter_slot {
          Some(awaiter) => {
            awaiter.update(cx.waker());
            awaiter
          }
          None => awaiter_slot.insert(PanicContainedWakerCache::new(cx.waker())),
        };
        let contained_waker = awaiter.contained();
        let mut contained_cx = Context::from_waker(contained_waker);
        let poll = Pin::new(task).poll(&mut contained_cx);
        #[cfg(napi_runtime_os_threads)]
        if poll.is_pending() {
          for current_dependency in dependency.register_waiter_and_get(contained_waker) {
            propagate_blocking_dependency(current_dependency);
          }
        } else {
          dependency.clear_waiter();
        }
        if poll.is_ready() {
          *awaiter_slot = None;
        }
        match poll {
          Poll::Ready(Some(result)) => Poll::Ready(result.map(ContainedTaskOutput::into_inner)),
          Poll::Ready(None) => Poll::Ready(Err(JoinError {
            message: "async runtime stopped before the task completed".to_string(),
          })),
          Poll::Pending => Poll::Pending,
        }
      }
      #[cfg(napi_runtime_os_threads)]
      JoinHandleInner::Blocking {
        receiver,
        dependency,
        published,
      } => {
        let poll = Pin::new(receiver).poll(cx);
        if poll.is_pending() {
          record_blocking_dependency(published, *dependency);
        }
        match poll {
          Poll::Ready(Ok(result)) => Poll::Ready(result.map(ContainedTaskOutput::into_inner)),
          Poll::Ready(Err(_)) => Poll::Ready(Err(JoinError {
            message: "async runtime stopped before the blocking task completed".to_string(),
          })),
          Poll::Pending => Poll::Pending,
        }
      }
      JoinHandleInner::Ready(result) => Poll::Ready(
        result
          .take()
          .expect("JoinHandle polled after completion")
          .map(ContainedTaskOutput::into_inner),
      ),
    }
  }
}
