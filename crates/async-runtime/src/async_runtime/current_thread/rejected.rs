use super::*;

thread_local! {
  /// Depth of the `CurrentThreadExecutor::schedule` frames on this thread.
  /// `async-task` runs its scheduler callback for a wake, which any `Waker` can
  /// raise from any stack, and for the first schedule of a submitted task,
  /// which `spawn` makes on its caller's own stack. Only a wake can arrive
  /// while a foreign mutex is held (`futures::Shared` wakes its awaiters under
  /// its `wakers` lock), so `schedule` enters this scope and
  /// `schedule_submission` does not. A nonzero depth therefore marks a stack
  /// that may be a waker's. Nothing that destroys user futures inline may run
  /// on it: their destructors can re-lock that same mutex.
  static CURRENT_THREAD_SCHEDULE_DEPTH: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// RAII marker for one waker-reachable `CurrentThreadExecutor::schedule` frame;
/// see `CURRENT_THREAD_SCHEDULE_DEPTH`.
pub(super) struct CurrentThreadScheduleScope;

impl CurrentThreadScheduleScope {
  pub(super) fn enter() -> Self {
    CURRENT_THREAD_SCHEDULE_DEPTH.with(|depth| {
      depth.set(
        depth
          .get()
          .checked_add(1)
          .expect("CurrentThread schedule depth exhausted"),
      );
    });
    Self
  }

  /// True while this thread is inside `schedule`: the stack may be a waker's.
  fn is_active() -> bool {
    CURRENT_THREAD_SCHEDULE_DEPTH.with(|depth| depth.get() != 0)
  }
}

impl Drop for CurrentThreadScheduleScope {
  fn drop(&mut self) {
    CURRENT_THREAD_SCHEDULE_DEPTH.with(|depth| {
      depth.set(
        depth
          .get()
          .checked_sub(1)
          .expect("CurrentThread schedule depth underflow"),
      );
    });
  }
}

thread_local! {
  /// Set while this thread is inside the publications of
  /// `CurrentThreadExecutor::request_rejected_work_retirement`. Each of them
  /// calls the host driver again, so a runnable another thread queues meanwhile
  /// can drive a nested terminal transition on this same stack. The flag keeps
  /// the nested one from publishing as well; without it a producer that keeps
  /// queueing work could recurse the stack without bound.
  ///
  /// It is thread-local, not per-executor, because the bound is a STACK bound:
  /// a terminal transition on ANOTHER thread has a stack of its own and must
  /// publish its own continuation.
  ///
  /// A nested transition records nothing when it returns. What it owes is
  /// executor state (work in `queue.rejected`, no dispatch outstanding), and
  /// the owning frame re-reads exactly that
  /// (`needs_rejected_work_retirement_dispatch`) before each of its turns. A
  /// separate flag for it could be discarded unseen.
  static CURRENT_THREAD_RETIRING_REJECTED_WORK: std::cell::Cell<bool> =
    const { std::cell::Cell::new(false) };
}

/// RAII marker for the frame that owns this thread's retirement publication;
/// see `CURRENT_THREAD_RETIRING_REJECTED_WORK`.
struct CurrentThreadRejectedWorkRetirementScope;

impl CurrentThreadRejectedWorkRetirementScope {
  /// `None` when this thread is already publishing a retirement turn. The
  /// caller then returns without publishing and loses nothing: the owning frame
  /// re-reads what is owed before its next turn.
  fn enter() -> Option<Self> {
    CURRENT_THREAD_RETIRING_REJECTED_WORK.with(|active| {
      if active.replace(true) {
        // The owning frame keeps the flag. Do not write this as `then_some`:
        // its argument is eager, so the guard would be constructed here and
        // its destructor would clear the owner's flag on the way out.
        return None;
      }
      Some(Self)
    })
  }
}

impl Drop for CurrentThreadRejectedWorkRetirementScope {
  fn drop(&mut self) {
    CURRENT_THREAD_RETIRING_REJECTED_WORK.with(|active| active.set(false));
  }
}

impl CurrentThreadExecutor {
  /// Whether `queue.rejected` (or `queue.rejected_blocking`) holds work the
  /// executor still owes a cancellation.
  pub(in crate::async_runtime) fn has_rejected_work(&self) -> bool {
    self.rejected_work_pending(PendingRead::Locked)
  }

  /// [`Self::has_rejected_work`]; `read` decides whether it may wait for the
  /// queue lock.
  pub(in crate::async_runtime) fn rejected_work_pending(&self, read: PendingRead) -> bool {
    read.read(&self.queue, |queue| {
      #[cfg(napi_runtime_os_threads)]
      let has_rejected_blocking = !queue.rejected_blocking.is_empty();
      #[cfg(not(napi_runtime_os_threads))]
      let has_rejected_blocking = false;
      !queue.rejected.is_empty() || has_rejected_blocking
    })
  }

  /// Cancel every rejected runnable and blocking job, on the caller's stack and
  /// with no executor lock held. The caller must not be inside a waker
  /// invocation (see `CurrentThreadQueue::rejected`). Dropping a runnable can
  /// wake a parked task whose schedule is rejected again, so drain until
  /// nothing remains. This terminates: every drop closes one task for good, so
  /// the closed-queue rejections are bounded by the live tasks, and a nested
  /// terminal transition needs two more host-failed deliveries of its own.
  pub(in crate::async_runtime) fn retire_rejected_work(&self) {
    if !self.has_rejected_work() {
      return;
    }
    let _generation = RuntimeGenerationGuard::enter(self.generation);
    loop {
      #[cfg(napi_runtime_os_threads)]
      let (rejected, rejected_blocking) = {
        let mut queue = self.queue.lock_unpoisoned();
        if queue.rejected.is_empty() && queue.rejected_blocking.is_empty() {
          return;
        }
        (
          std::mem::take(&mut queue.rejected),
          std::mem::take(&mut queue.rejected_blocking),
        )
      };
      #[cfg(not(napi_runtime_os_threads))]
      let rejected = {
        let mut queue = self.queue.lock_unpoisoned();
        if queue.rejected.is_empty() {
          return;
        }
        std::mem::take(&mut queue.rejected)
      };
      for runnable in rejected {
        let _ = catch_unwind_contained(|| drop(runnable));
      }
      #[cfg(napi_runtime_os_threads)]
      for job in rejected_blocking {
        let _ = catch_unwind_contained(|| drop(job));
      }
    }
  }

  /// Host-side entry points (a host turn, delivery completion, driver
  /// registration or unregistration, drain requests) retire rejected work
  /// here. They are clean stacks unless the host called back synchronously
  /// from inside a publication that a waker's `schedule` started; that case
  /// leaves the work for the next entry.
  pub(in crate::async_runtime) fn retire_rejected_work_off_waker_stack(&self) {
    if CurrentThreadScheduleScope::is_active() {
      return;
    }
    self.retire_rejected_work();
  }

  /// Whether rejected work still lacks a continuation: some is parked in
  /// `queue.rejected` (or `queue.rejected_blocking`) and no host dispatch is
  /// outstanding to bring the clean stack that retires it. This is the whole
  /// state a retirement turn acts on. A nested terminal transition changes
  /// exactly these two things, so re-reading them is the same as being told.
  fn needs_rejected_work_retirement_dispatch(&self) -> bool {
    self.dispatch_pending.load(Ordering::Acquire) == 0 && self.has_rejected_work()
  }

  /// Ask the host for the turn that retires work a terminal failure parked on a
  /// waker's stack.
  ///
  /// `cancel_work_after_host_dispatch_failure` may destroy nothing on that
  /// stack, so it moves the work to `queue.rejected` and reopens. Reopening is
  /// not a continuation: the failure consumed the one outstanding host request
  /// and left the queue empty, so nothing publishes again, and the parked
  /// runnables would hold their `GenerationWorkGuard`s, and leave their
  /// `JoinHandle`s pending, forever. A host turn is the clean stack that
  /// retires them, before it polls anything (`drive_admitted_host_turn`). This
  /// stack asks for one in up to three steps:
  ///
  /// 1. Ordinary publications, at most `REJECTED_WORK_RETIREMENT_ATTEMPTS`. A
  ///    refusal says nothing about the driver that answers next (a second host,
  ///    or the same one once its backlog clears), so keep asking. The budget
  ///    bounds what a PRODUCER on another thread can inflate: it queues a
  ///    runnable during the publication, the host fails that delivery and its
  ///    replacement, and a second terminal transition runs nested on this
  ///    stack. That one may not publish, or the stack would recurse without
  ///    bound, so `CURRENT_THREAD_RETIRING_REJECTED_WORK` sends it back and
  ///    this frame takes another turn. The producer's own drain requests
  ///    coalesce behind the publication in flight, so without a budget this one
  ///    `schedule` callback could run as long as the producer does, possibly
  ///    under the `futures::Shared` `wakers` lock. Two turns are all the known
  ///    interleaving needs; eight cap it at 16 host callbacks.
  /// 2. One final offer that nothing can inflate, because it holds the
  ///    terminal-cancellation claim: `publish_final_rejected_work_retirement`.
  ///    A producer can spend the budget with its last runnable and then go
  ///    quiet; without this offer, a host that would accept the very next
  ///    delivery is never asked. The ordinary publications do not hold the
  ///    claim, because it cancels a runnable that races it.
  /// 3. One more ordinary publication, if the host accepted the final offer but
  ///    consumed it on this stack.
  ///
  /// It stops as soon as a dispatch is outstanding (that delivery is the
  /// continuation), nothing is owed, or no host is live. Nothing is destroyed
  /// here: whatever a driver calls back into from these publications still sees
  /// the outer `CurrentThreadScheduleScope` and leaves the parked work alone.
  ///
  /// If the host takes none of them to a clean stack, the work waits for the
  /// next host that registers (`request_drain_if_queued` retires before it
  /// publishes) or for shutdown (`begin_shutdown`, `wait_until_idle_retiring`,
  /// `wait_until_scheduler_idle`, `Drop`). No other stack may destroy it:
  /// threadless wasm has no helper thread, and host-affine futures must be
  /// destroyed on a host or shutdown thread.
  fn request_rejected_work_retirement(self: &Arc<Self>) {
    if !self.has_rejected_work() {
      return;
    }
    let Some(_retirement) = CurrentThreadRejectedWorkRetirementScope::enter() else {
      // Nested inside this thread's own retirement publication: the frame that
      // owns it takes the next turn.
      return;
    };
    for _ in 0..Self::REJECTED_WORK_RETIREMENT_ATTEMPTS {
      if !self.needs_rejected_work_retirement_dispatch() {
        return;
      }
      if matches!(
        self.request_drain_with(next_current_thread_dispatch_id),
        CurrentThreadDispatchRequest::Unavailable
      ) {
        // Stopping, or no live driver: there is no host to offer anything to.
        return;
      }
    }
    if self.publish_final_rejected_work_retirement()
      && self.needs_rejected_work_retirement_dispatch()
    {
      // The host ACCEPTED the offer, but claimed and drove it inside
      // `dispatch`. That turn can do nothing: it runs on this waker's stack,
      // where `retire_rejected_work_off_waker_stack` returns at nonzero depth,
      // and with the claim held, where `take_runnable` returns `None`. It only
      // took the continuation, so the state is the one a refused offer leaves.
      //
      // The executor is open again, so publish the ordinary way. Once, not in a
      // loop: a terminal transition nested inside finds
      // `CURRENT_THREAD_RETIRING_REJECTED_WORK` held and publishes nothing.
      let _ = self.request_drain_with(next_current_thread_dispatch_id);
    }
  }

  /// The one delivery this stack offers that a producer cannot inflate, made
  /// after `REJECTED_WORK_RETIREMENT_ATTEMPTS` turns left no dispatch
  /// outstanding.
  ///
  /// It holds the terminal-cancellation claim across the host callback.
  /// `schedule` consults the claim under the queue lock and parks a racing
  /// runnable in `queue.rejected` instead of queueing it, so no serviceable
  /// work can appear during the publication. While it is held, a failure of
  /// this delivery reserves no replacement and reaches no terminal transition
  /// (`begin_host_dispatch_failure_transition_locked`). So: one host callback,
  /// no recursion, no budget needed. The racing runnable is cancelled with the
  /// work already parked, the same outcome the nested terminal transitions
  /// before it give.
  ///
  /// Returns whether the host ACCEPTED the offer. That alone is not a
  /// continuation, because the host may have consumed it on this stack: the
  /// caller re-reads `needs_rejected_work_retirement_dispatch`.
  fn publish_final_rejected_work_retirement(self: &Arc<Self>) -> bool {
    if !self.needs_rejected_work_retirement_dispatch() {
      return false;
    }
    let Some(cancelling) = self.begin_failed_dispatch_cancellation() else {
      // Another terminal transition owns the executor; it carries its own
      // continuation.
      return false;
    };
    let dispatch = next_current_thread_dispatch_id();
    let dispatch_call = {
      let mut scheduler = self.lock_scheduler_for_publication();
      self.dispatch_pending.store(dispatch, Ordering::Release);
      self
        .begin_host_dispatch_publication(&mut scheduler, dispatch)
        .expect("a fresh CurrentThread retirement dispatch must own its publication")
    };
    let result = self.publish_host_dispatch(dispatch, dispatch_call);
    {
      // Reopen while holding the queue lock, the way the transition does:
      // `schedule` consults the flag under it, so every runnable parked during
      // the publication is already in `queue.rejected` when the executor opens.
      let _queue = self.queue.lock_unpoisoned();
      drop(cancelling);
    }
    // Those parked runnables carry their `GenerationWorkGuard`s and were
    // pushed without notifying; a waiting shutdown retires them on its stack.
    if let Some(work) = self.generation_work.load_full() {
      work.notify_idle_waiters();
    }
    result == CurrentThreadHostDispatchResult::Accepted
  }

  /// Terminal failure transition: cancel the runnables and blocking jobs queued
  /// at this point. They are MOVED into the rejected lists under the queue
  /// lock, with their `queued_runnables` debit, and what happens next depends
  /// on the stack:
  ///
  /// * A clean stack (a host entry point, or the submission `spawn` made on its
  ///   caller's own stack): drop the work right here with the executor still
  ///   closed, so that the tasks those drops wake are rejected and cancelled
  ///   with it. Reopen under the queue lock once nothing remains. Queued work
  ///   and everything it wakes settle at once, and no later host work is
  ///   published. A submission whose two publications both failed produced no
  ///   host turn, so cancelling here is what keeps its `JoinHandle` from
  ///   staying pending forever with its generation guard held.
  /// * A waker's stack (reached through `schedule`, whose publication the host
  ///   failed synchronously): drop nothing, because the waker's producer may
  ///   hold a lock the destructors re-lock. Reopen at once, since staying
  ///   closed would leave the executor without a continuation while the driver
  ///   stays registered, and ask the host for the turn that retires the moved
  ///   work (`request_rejected_work_retirement`).
  ///
  /// This cannot repeat unboundedly inside one `schedule`. Reaching here again
  /// needs a fresh publication and two more host-failed deliveries, the queue
  /// is already empty once the move is done, and the only fresh publications on
  /// this stack are the bounded ones of `request_rejected_work_retirement`.
  pub(in crate::async_runtime) fn cancel_work_after_host_dispatch_failure(
    self: &Arc<Self>,
    cancelling: CurrentThreadDispatchCancellationGuard<'_>,
  ) {
    let mut cancelling = Some(cancelling);
    // Blocking work first: the claimed flag blocks admission and claims, so
    // nothing can join or leave the FIFO between this take and the reopen.
    #[cfg(napi_runtime_os_threads)]
    let queued_blocking = {
      let mut state = self.blocking_admission.state.lock_unpoisoned();
      state.queue.take_all()
    };
    {
      let mut queue = self.queue.lock_unpoisoned();
      let moved = u64::try_from(queue.runnables.len()).expect("queued runnable count overflow");
      // Rejected runnables carry their `queued_runnables` debit already.
      self
        .metrics
        .queued_runnables
        .fetch_sub(moved, Ordering::Relaxed);
      let runnables = std::mem::take(&mut queue.runnables);
      queue.rejected.extend(runnables);
      #[cfg(napi_runtime_os_threads)]
      queue.rejected_blocking.extend(queued_blocking);
      if CurrentThreadScheduleScope::is_active() {
        // Reopen while holding the queue lock: `schedule` consults the flag
        // under this same lock, so every runnable this transition rejects is
        // already in the list, and every later schedule is queued and
        // published.
        drop(cancelling.take());
        drop(queue);
        // The moved runnables still own their `GenerationWorkGuard`s; a
        // waiting shutdown retires them on its own stack.
        if let Some(work) = self.generation_work.load_full() {
          work.notify_idle_waiters();
        }
        // In normal operation there is no such waiter. Ask for the host turn
        // that retires the moved work: it is the only continuation this stack
        // may leave behind.
        self.request_rejected_work_retirement();
        return;
      }
    }

    // Clean stack: cancel now. Dropping a runnable can wake a parked task
    // whose schedule `schedule` then rejects into `queue.rejected` (the flag
    // is still set); drop those too, outside any lock, until none remain.
    // Reopen while holding the queue lock, so no runnable can be rejected
    // after the final pass.
    let _generation = RuntimeGenerationGuard::enter(self.generation);
    loop {
      #[cfg(napi_runtime_os_threads)]
      let (rejected, rejected_blocking) = {
        let mut queue = self.queue.lock_unpoisoned();
        if queue.rejected.is_empty() && queue.rejected_blocking.is_empty() {
          drop(cancelling.take());
          break;
        }
        (
          std::mem::take(&mut queue.rejected),
          std::mem::take(&mut queue.rejected_blocking),
        )
      };
      #[cfg(not(napi_runtime_os_threads))]
      let rejected = {
        let mut queue = self.queue.lock_unpoisoned();
        if queue.rejected.is_empty() {
          drop(cancelling.take());
          break;
        }
        std::mem::take(&mut queue.rejected)
      };
      for runnable in rejected {
        let _ = catch_unwind_contained(|| drop(runnable));
      }
      #[cfg(napi_runtime_os_threads)]
      for job in rejected_blocking {
        let _ = catch_unwind_contained(|| drop(job));
      }
    }
  }
}
