use super::*;

thread_local! {
  /// Depth of the `CurrentThreadExecutor::schedule` frames on this thread that
  /// a waker could have entered. `async-task` runs its scheduler callback for
  /// two different reasons: a wake, which any `Waker` can raise from any stack,
  /// and the very first schedule of a freshly submitted task, which `spawn`
  /// makes on its caller's own stack. Only the wake can arrive while a foreign
  /// mutex is held (`futures::Shared` wakes its awaiters under its `wakers`
  /// lock), so only `schedule` enters this scope; `schedule_submission` does
  /// not. A nonzero depth therefore marks a stack that may be a waker's, and
  /// nothing that destroys user futures inline may run on it: their destructors
  /// can re-lock that same mutex.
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
  /// Set while this thread is inside the retirement publication a waker-stack
  /// terminal failure issues for itself; see
  /// `CurrentThreadExecutor::request_rejected_work_retirement`. That
  /// publication calls the host driver again, so a runnable another thread
  /// queues meanwhile can drive a nested terminal transition on this same
  /// stack. Without this flag the nested transition would publish again, and a
  /// producer that keeps queueing work could recurse the stack without bound.
  ///
  /// It is thread-local, not per-executor: the bound it enforces is a stack
  /// bound. A terminal transition on ANOTHER thread finds this flag clear and
  /// keeps publishing its own continuation, which is what it should do -- its
  /// stack is its own.
  ///
  /// A nested transition records nothing when it returns. What it owes is
  /// executor state, not a message: it moved work into `queue.rejected` and
  /// consumed the dispatch that was outstanding, and the owning frame re-reads
  /// exactly that (`needs_rejected_work_retirement_dispatch`) before each of
  /// its turns. A separate "requested" flag used to carry it and could be
  /// discarded -- by a nested call whose request the owner never took, and
  /// then by the owner itself when the attempt budget ran out under it.
  static CURRENT_THREAD_RETIRING_REJECTED_WORK: std::cell::Cell<bool> =
    const { std::cell::Cell::new(false) };
}

/// RAII marker for the frame that owns this thread's retirement publication;
/// see `CURRENT_THREAD_RETIRING_REJECTED_WORK`.
struct CurrentThreadRejectedWorkRetirementScope;

impl CurrentThreadRejectedWorkRetirementScope {
  /// `None` when this thread is already publishing a retirement turn. The
  /// caller returns without publishing, and loses nothing by it: what it owes
  /// is the executor state the owning frame re-reads before its next turn.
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

  /// Cancel every rejected runnable and blocking job. Runs on the caller's
  /// stack with no executor lock held; the caller must not be inside a waker
  /// invocation (see `CurrentThreadQueue::rejected`). Dropping a runnable can
  /// wake a parked task whose schedule is rejected again (the queue closed,
  /// or a nested terminal transition moved it here), so drain until nothing
  /// remains. This terminates: every drop closes one task for good, so the
  /// closed-queue rejections are bounded by the live tasks, and a nested
  /// transition needs two more host-failed deliveries of its own.
  pub(in crate::async_runtime) fn retire_rejected_work(&self) {
    if !self.has_rejected_work() {
      return;
    }
    let _generation = RuntimeGenerationGuard::enter(self.generation);
    loop {
      #[cfg(napi_runtime_os_threads)]
      let (rejected, rejected_blocking) = {
        let mut queue = self
          .queue
          .lock()
          .unwrap_or_else(std::sync::PoisonError::into_inner);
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
        let mut queue = self
          .queue
          .lock()
          .unwrap_or_else(std::sync::PoisonError::into_inner);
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

  /// Whether the executor still owes its rejected work a continuation: work is
  /// parked in `queue.rejected` (or `queue.rejected_blocking`) and no host
  /// dispatch is outstanding to bring the clean stack that retires it.
  ///
  /// This is the whole state a retirement turn acts on. Nothing else needs to
  /// be remembered across a turn, on this thread or on the executor: a nested
  /// terminal transition that ran inside a turn's publication changed exactly
  /// these two things (it moved more work aside and consumed the dispatch),
  /// so re-reading them is the same as being told.
  fn needs_rejected_work_retirement_dispatch(&self) -> bool {
    self.dispatch_pending.load(Ordering::Acquire) == 0 && self.has_rejected_work()
  }

  /// The continuation a terminal failure reached on a waker's stack owes
  /// itself.
  ///
  /// That branch of `cancel_work_after_host_dispatch_failure` may not destroy
  /// anything where it stands, so it parks the work in `queue.rejected` and
  /// reopens. Reopening alone is not a continuation: the transition consumed
  /// the executor's one outstanding host request (`dispatch_pending` is 0) and
  /// left the queue empty, so `has_serviceable_work` is false and nothing --
  /// not `request_drain_if_work_remains`, not a wake of an already-parked task
  /// -- publishes again. A wake that loses both of its publications therefore
  /// produced no host turn at all, and the parked runnables kept their
  /// `GenerationWorkGuard`s and their `JoinHandle`s forever.
  ///
  /// A host turn is the clean stack that retires them: `drive_admitted_host_turn`
  /// calls `retire_rejected_work_off_waker_stack` before it polls anything. So
  /// ask for one, and keep asking while the host refuses and the work is still
  /// owed a stack -- the host is racing its own teardown, not necessarily dead,
  /// and a refusal says nothing about the driver that answers next (a second
  /// registered host, or the same one once its delivery backlog clears).
  ///
  /// What may be published on this stack is bounded, in two different ways,
  /// because there are two different things to bound.
  ///
  /// * `REJECTED_WORK_RETIREMENT_ATTEMPTS` bounds the turns a PRODUCER can
  ///   inflate. Each turn calls the driver again, so another thread can queue
  ///   a runnable while the publication is in flight; the host can then fail
  ///   that delivery and the replacement it reserves for the new work, and a
  ///   second terminal transition runs nested on this stack. It may not
  ///   publish where it stands -- that is what would recurse without bound --
  ///   so `CURRENT_THREAD_RETIRING_REJECTED_WORK` sends it back, and this
  ///   frame takes its next turn instead. Every such turn is two more host
  ///   callbacks and two more producer submissions, and the producer's own
  ///   drain request coalesces behind the publication already in flight, so it
  ///   never runs dry: measured without a budget, 32768 submissions produced
  ///   32769 deliveries inside one wake, and a producer left running for 400ms
  ///   held this single `schedule` callback -- and the `futures::Shared`
  ///   `wakers` mutex under it -- for 432ms. Eight turns cap that at 16 host
  ///   callbacks, a small constant to run under a foreign lock; two turns are
  ///   all the known interleaving needs.
  /// * `publish_final_rejected_work_retirement` bounds nothing, because
  ///   nothing can inflate it. It is the one delivery this stack offers with
  ///   the terminal-cancellation claim held, so no producer can interleave
  ///   with it and no nested transition can consume it. It is what the budget
  ///   may not be allowed to swallow: a producer that queues its last runnable
  ///   inside the eighth turn spends the budget and then goes quiescent, and
  ///   without this offer a host that would have accepted the very next
  ///   delivery is never asked, leaving the `JoinHandle`s pending and their
  ///   `GenerationWorkGuard`s held until unrelated work or shutdown arrives.
  ///
  /// * One ordinary publication follows an ACCEPTED final offer whose dispatch
  ///   the host consumed on this stack. A driver may claim, drive and
  ///   acknowledge the delivery inside `dispatch`, and that turn can do
  ///   nothing: it is on this waker's stack, so
  ///   `retire_rejected_work_off_waker_stack` returns at nonzero depth, and the
  ///   claim is still held, so `take_runnable` returns `None`. All it did was
  ///   take the continuation. The state it leaves -- work parked, no dispatch
  ///   outstanding -- is the state a REFUSED offer leaves, so it is owed the
  ///   same thing, and the same condition
  ///   (`needs_rejected_work_retirement_dispatch`) says so. The executor is
  ///   open again by then, which is what `5857092f` reopened it for, so this
  ///   takes the ordinary path. It is one publication and not a loop: a
  ///   terminal transition nested inside it finds
  ///   `CURRENT_THREAD_RETIRING_REJECTED_WORK` held by this frame and publishes
  ///   nothing, and this frame is returning.
  ///
  /// So the turns stop at the first of: a dispatch outstanding (a delivery the
  /// host accepted, or one it failed and replaced, is the continuation --
  /// `drive_admitted_host_turn` retires on it), nothing left owed, no live
  /// host, and the budget -- and the budget is followed by the final offer,
  /// which is followed by one ordinary publication if the host took it without
  /// leaving the work a stack.
  ///
  /// Nothing is destroyed here: this adds no `retire_rejected_work` call. A
  /// nested transition inside any of these publications still sees the outer
  /// `CurrentThreadScheduleScope` and takes the waker branch, and the
  /// `complete_current_thread_task_delivery` the driver runs there reaches only
  /// `retire_rejected_work_off_waker_stack`, which returns at nonzero depth.
  ///
  /// When the host refuses the final offer too -- or consumes it and then the
  /// publication that follows it, never leaving this waker's stack -- that is
  /// terminal by construction and honest: the work waits for the next host that
  /// registers
  /// (`request_drain_if_queued` retires before it publishes) or for shutdown
  /// (`begin_shutdown`, `wait_until_idle_retiring`, `wait_until_scheduler_idle`,
  /// `Drop`). With no host that accepts there is no stack on which user futures
  /// may be destroyed. Handing them to a helper thread was rejected --
  /// threadless wasm has none, and host-affine futures must be destroyed on a
  /// host or shutdown thread.
  ///
  /// Rejected alternatives: a time budget -- it leaves the number of host
  /// callbacks open, pins nothing an assertion can check, and reads a clock on
  /// a stack meant to do as little as possible; yielding the thread -- it does
  /// not release the producer's mutex, which is the thing being held; parking
  /// the leftover need on the executor for the next depth-0 entry -- those
  /// entries already retire `queue.rejected` unconditionally, and in the
  /// interleaving that needs it there is no next entry at all, which is why
  /// the continuation has to be a delivery; and making EVERY turn a claimed
  /// one like the final offer -- it is uninflatable for the same reason it
  /// cancels a runnable that races it, and paying that for the ordinary turns
  /// would undo what `5857092f` reopened the executor for.
  fn request_rejected_work_retirement(self: &Arc<Self>) {
    if !self.has_rejected_work() {
      return;
    }
    let Some(_retirement) = CurrentThreadRejectedWorkRetirementScope::enter() else {
      // Nested inside this thread's own retirement publication. Publishing
      // here is what would recurse the stack; the frame that owns the
      // publication takes the next turn, and reads what this one moved aside
      // off the executor rather than off a flag.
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
      // The host ACCEPTED the offer and consumed its dispatch without leaving
      // the work a stack: a turn it claims and drives inside `dispatch` runs
      // on this same waker's stack, where `retire_rejected_work_off_waker_stack`
      // returns at nonzero depth, and it runs with the claim held, where
      // `take_runnable` returns `None`. Such a turn can do nothing at all; all
      // it did was take the continuation. The state it left is the state a
      // refused offer leaves, and the invariant is the same, so it is owed the
      // same thing: work is parked and no dispatch is outstanding, so publish
      // one.
      //
      // This is the ordinary publication path -- the executor is open again,
      // which is what `5857092f` reopened it for -- and it is made once, not
      // looped. It cannot recurse: a terminal transition nested inside it
      // finds `CURRENT_THREAD_RETIRING_REJECTED_WORK` held by this frame and
      // publishes nothing, and this frame has already returned its budget. A
      // host that consumes this one on the waker's stack too has never left
      // that stack, which is the limit already documented above: with no host
      // turn on a clean stack there is nowhere to destroy a user future.
      let _ = self.request_drain_with(next_current_thread_dispatch_id);
    }
  }

  /// The one delivery this stack offers that a producer cannot inflate, made
  /// after `REJECTED_WORK_RETIREMENT_ATTEMPTS` turns were spent without
  /// leaving a dispatch outstanding.
  ///
  /// It holds the terminal-cancellation claim across the host callback. That
  /// claim is what makes it terminal rather than the ninth of an unbounded
  /// series: `schedule` consults it under the queue lock and parks a racing
  /// runnable in `queue.rejected` instead of queueing it, so no serviceable
  /// work can appear during the publication, and
  /// `begin_host_dispatch_failure_transition_locked` returns `None` while it is
  /// held, so a failure of this delivery reserves no replacement and reaches no
  /// terminal transition. One host callback, no recursion, no budget needed.
  ///
  /// A runnable that does race it is cancelled with the work already parked
  /// rather than queued. That is the same outcome the nested terminal
  /// transitions in the turns above give it, and this is reached only after
  /// the host has refused every one of them.
  ///
  /// Returns whether the host ACCEPTED the offer. An accepted offer is not by
  /// itself a continuation: a driver may claim, drive and acknowledge the
  /// delivery inside `dispatch`, and that turn runs on this waker's stack with
  /// the claim held, so it can neither retire (`retire_rejected_work_off_waker_stack`
  /// returns at nonzero depth) nor drain (`take_runnable` returns `None` while
  /// the claim is held) -- it only consumes `dispatch_pending`. The caller
  /// re-reads `needs_rejected_work_retirement_dispatch` and publishes once more
  /// when that happened.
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
      let _queue = self
        .queue
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
      drop(cancelling);
    }
    // Those parked runnables carry their `GenerationWorkGuard`s and were
    // pushed without notifying; a waiting shutdown retires them on its stack.
    if let Some(work) = self.generation_work.load_full() {
      work.notify_idle_waiters();
    }
    result == CurrentThreadHostDispatchResult::Accepted
  }

  /// Terminal failure transition. The work queued at this point (runnables
  /// and blocking jobs) is what the failure cancels. It is MOVED into the
  /// rejected lists under the queue lock, with its `queued_runnables` debit,
  /// and what happens next depends on the stack:
  ///
  /// * On a clean stack -- a host entry point, or the submission `spawn` made
  ///   on its caller's own stack -- the rejected work is dropped right here,
  ///   with the executor still closed so that the tasks those drops wake are
  ///   rejected and cancelled with it, and the executor reopens under the
  ///   queue lock once nothing remains. This is the observable behaviour
  ///   terminal cancellation always had: queued work and everything it wakes
  ///   settle at once, and no later host work is published. A submission whose
  ///   two publications both failed has no other continuation -- it produced no
  ///   host turn -- so cancelling here is what keeps its `JoinHandle` from
  ///   staying pending forever with its generation guard held.
  /// * On a waker's stack (reached through `schedule`, whose publication the
  ///   host failed synchronously) nothing may be dropped: the waker's
  ///   producer may hold a lock the destructors re-lock. The executor reopens
  ///   at once instead -- staying closed would leave it without a continuation
  ///   while the driver stays registered -- and then publishes one fresh host
  ///   dispatch of its own (`request_rejected_work_retirement`). That turn is
  ///   the clean stack on which `retire_rejected_work` cancels the moved work;
  ///   without it a wake that lost both of its publications left no request
  ///   behind at all, and the moved runnables kept their `JoinHandle`s and
  ///   `GenerationWorkGuard`s until an unrelated entry happened to arrive.
  ///
  /// This cannot repeat unboundedly inside one `schedule`. Reaching here
  /// again needs a fresh publication and two more host-failed deliveries, and
  /// the queue is already empty once the move is done; the publications
  /// `request_rejected_work_retirement` makes are the only way such a fresh
  /// publication can start on this stack, and
  /// `CURRENT_THREAD_RETIRING_REJECTED_WORK` keeps a nested transition from
  /// publishing there -- it returns, and the frame that owns the publication
  /// reads what it moved aside off the executor and takes the next turn. Those
  /// turns stop at `REJECTED_WORK_RETIREMENT_ATTEMPTS`, so a sustained
  /// producer cannot turn this stack into a service loop, and are followed by
  /// the one offer a producer cannot inflate; see
  /// `request_rejected_work_retirement`.
  pub(in crate::async_runtime) fn cancel_work_after_host_dispatch_failure(
    self: &Arc<Self>,
    cancelling: CurrentThreadDispatchCancellationGuard<'_>,
  ) {
    let mut cancelling = Some(cancelling);
    // Blocking work first: the claimed flag blocks admission and claims, so
    // nothing can join or leave the FIFO between this take and the reopen.
    #[cfg(napi_runtime_os_threads)]
    let queued_blocking = {
      let mut state = self
        .blocking_admission
        .state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
      state.queue.take_all()
    };
    {
      let mut queue = self
        .queue
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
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
        // During normal operation there is no such waiter, and this branch
        // published no host delivery. Ask for the host turn that retires the
        // moved work: it is the only continuation this stack may leave behind.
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
        let mut queue = self
          .queue
          .lock()
          .unwrap_or_else(std::sync::PoisonError::into_inner);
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
        let mut queue = self
          .queue
          .lock()
          .unwrap_or_else(std::sync::PoisonError::into_inner);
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
