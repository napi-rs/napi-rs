use super::*;

#[cfg(napi_runtime_os_threads)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct BlockingJobId(pub(super) u64);

#[cfg(napi_runtime_os_threads)]
pub(super) static NEXT_BLOCKING_JOB_ID: AtomicU64 = AtomicU64::new(1);

// Identifies one specific counted-blocking owner frame on one specific executor.
//
// `executor_id` is assigned once per executor (so a stale token left on a
// thread by a shut-down executor can never authorize work on a replacement);
// `frame` is unique per blocking-lane entry. An owner frame is the eligibility
// half of dependency lending: the exact job half comes from the pending
// `JoinHandle` dependency recorded by the owning `block_on` frame. A plain
// runnable driver owns no frame, so it must respect normal blocking admission.
//
// CurrentThread uses the same identity to distinguish same-stack lane borrowing
// from cross-driver contention. MultiThread additionally reserves active owner
// frames while an otherwise-idle cooperative driver reuses their admitted lane.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub(super) struct BlockingOwnerToken {
  pub(super) executor_id: u64,
  pub(super) frame: u64,
}

// Process-global owner-frame source for per-frame dependency-lending
// isolation. Executor ids use `NEXT_RUNTIME_EXECUTOR_ID` above on every target.
pub(super) static NEXT_BLOCKING_FRAME: AtomicU64 = AtomicU64::new(1);
#[cfg(napi_runtime_os_threads)]
static NEXT_OWNER_RESERVATION: AtomicU64 = AtomicU64::new(1);

// The owner frame (if any) currently running a counted blocking closure on THIS
// thread. The exact frame identity scopes any over-cap dependency lending.
thread_local! {
  pub(super) static BLOCKING_OWNER: std::cell::Cell<Option<BlockingOwnerToken>> =
    const { std::cell::Cell::new(None) };
}

// Save/replace/restore guard for `BLOCKING_OWNER`. Enter with `Some(token)` while
// running a counted blocking closure, or with `None` while a cooperative driver
// runs a plain queued runnable (ownership is LEXICAL to the blocking closure: a
// runnable an owner happens to drive via `run_one` is a logical non-owner and
// must not inherit the owner's over-cap privilege). Restored on drop, so the
// pattern is panic-safe even though `run_runnable` already catches panics.
#[cfg(napi_runtime_os_threads)]
pub(super) struct BlockingOwnerGuard(Option<BlockingOwnerToken>);

#[cfg(napi_runtime_os_threads)]
impl BlockingOwnerGuard {
  pub(super) fn enter(token: Option<BlockingOwnerToken>) -> Self {
    Self(BLOCKING_OWNER.with(|cell| cell.replace(token)))
  }
}

#[cfg(napi_runtime_os_threads)]
impl Drop for BlockingOwnerGuard {
  fn drop(&mut self) {
    BLOCKING_OWNER.with(|cell| cell.set(self.0));
  }
}

#[cfg(napi_runtime_os_threads)]
#[derive(Default)]
pub(super) struct ActiveBlockingOwners {
  // `None` is available; `Some(id)` is reserved by exactly that lending
  // transfer. The identity prevents a delayed stale drop from releasing a
  // newer reservation of the same owner frame.
  owners: Mutex<FxHashMap<BlockingOwnerToken, Option<u64>>>,
}

#[cfg(napi_runtime_os_threads)]
impl ActiveBlockingOwners {
  pub(super) fn register(&self, owner: BlockingOwnerToken) {
    let previous = self
      .owners
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner)
      .insert(owner, None);
    debug_assert!(previous.is_none());
  }

  pub(super) fn unregister(&self, owner: BlockingOwnerToken) {
    let removed = self
      .owners
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner)
      .remove(&owner);
    debug_assert!(removed.is_some());
  }

  pub(super) fn reserve(&self, owner: BlockingOwnerToken) -> Option<u64> {
    let mut owners = self
      .owners
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    let reservation = owners.get_mut(&owner)?;
    if reservation.is_some() {
      return None;
    }
    let id = next_unique_id(
      &NEXT_OWNER_RESERVATION,
      "blocking owner reservation id space exhausted",
    );
    *reservation = Some(id);
    Some(id)
  }

  pub(super) fn release(&self, owner: BlockingOwnerToken, reservation: u64) {
    let mut owners = self
      .owners
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(current) = owners.get_mut(&owner)
      && *current == Some(reservation)
    {
      *current = None;
    }
  }

  pub(super) fn is_available(&self, owner: BlockingOwnerToken) -> bool {
    self
      .owners
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner)
      .get(&owner)
      .is_some_and(Option::is_none)
  }
}

#[cfg(napi_runtime_os_threads)]
pub(super) struct ActiveBlockingOwnerGuard<'a> {
  owners: &'a ActiveBlockingOwners,
  owner: BlockingOwnerToken,
}

#[cfg(napi_runtime_os_threads)]
impl<'a> ActiveBlockingOwnerGuard<'a> {
  pub(super) fn enter(owners: &'a ActiveBlockingOwners, owner: BlockingOwnerToken) -> Self {
    owners.register(owner);
    Self { owners, owner }
  }
}

#[cfg(napi_runtime_os_threads)]
impl Drop for ActiveBlockingOwnerGuard<'_> {
  fn drop(&mut self) {
    self.owners.unregister(self.owner);
  }
}

#[cfg(napi_runtime_os_threads)]
pub(super) struct OwnerLaneReservation<'a> {
  owners: &'a ActiveBlockingOwners,
  pub(super) owner: BlockingOwnerToken,
  reservation: u64,
}

#[cfg(napi_runtime_os_threads)]
impl<'a> OwnerLaneReservation<'a> {
  pub(super) fn try_acquire(
    owners: &'a ActiveBlockingOwners,
    owner: BlockingOwnerToken,
  ) -> Option<Self> {
    let reservation = owners.reserve(owner)?;
    Some(Self {
      owners,
      owner,
      reservation,
    })
  }
}

#[cfg(napi_runtime_os_threads)]
impl Drop for OwnerLaneReservation<'_> {
  fn drop(&mut self) {
    self.owners.release(self.owner, self.reservation);
  }
}

// A blocking job queued for the pool. Its stable id is copied into the returned
// JoinHandle and propagated through async JoinHandle dependencies, allowing a
// saturated owner to run exactly the job its nested block_on awaits.
#[cfg(napi_runtime_os_threads)]
pub(super) type BlockingClosure = Box<dyn FnOnce() + Send + 'static>;

#[cfg(napi_runtime_os_threads)]
pub(super) struct QueuedBlocking {
  pub(super) id: BlockingJobId,
  pub(super) run: BlockingClosure,
}

#[cfg(napi_runtime_os_threads)]
pub(super) struct BlockingQueueNode {
  previous: Option<BlockingJobId>,
  next: Option<BlockingJobId>,
  run: Box<dyn FnOnce() + Send + 'static>,
}

#[cfg(napi_runtime_os_threads)]
pub(super) struct BlockingQueue {
  pub(super) closed: bool,
  pub(super) head: Option<BlockingJobId>,
  pub(super) tail: Option<BlockingJobId>,
  pub(super) jobs: FxHashMap<BlockingJobId, BlockingQueueNode>,
}

#[cfg(napi_runtime_os_threads)]
impl BlockingQueue {
  pub(super) fn push(&mut self, job: QueuedBlocking) {
    let previous = self.tail;
    let replaced = self.jobs.insert(
      job.id,
      BlockingQueueNode {
        previous,
        next: None,
        run: job.run,
      },
    );
    debug_assert!(replaced.is_none());
    if let Some(previous) = previous {
      self
        .jobs
        .get_mut(&previous)
        .expect("blocking queue tail must be indexed")
        .next = Some(job.id);
    } else {
      self.head = Some(job.id);
    }
    self.tail = Some(job.id);
  }

  pub(super) fn pop_front(&mut self) -> Option<Box<dyn FnOnce() + Send + 'static>> {
    self.head.and_then(|id| self.remove(id))
  }

  pub(super) fn remove(&mut self, id: BlockingJobId) -> Option<Box<dyn FnOnce() + Send + 'static>> {
    let node = self.jobs.remove(&id)?;
    if let Some(previous) = node.previous {
      self
        .jobs
        .get_mut(&previous)
        .expect("blocking queue predecessor must be indexed")
        .next = node.next;
    } else {
      self.head = node.next;
    }
    if let Some(next) = node.next {
      self
        .jobs
        .get_mut(&next)
        .expect("blocking queue successor must be indexed")
        .previous = node.previous;
    } else {
      self.tail = node.previous;
    }
    Some(node.run)
  }

  pub(super) fn is_empty(&self) -> bool {
    debug_assert_eq!(self.head.is_none(), self.jobs.is_empty());
    debug_assert_eq!(self.tail.is_none(), self.jobs.is_empty());
    self.jobs.is_empty()
  }

  pub(super) fn take_all(&mut self) -> Vec<Box<dyn FnOnce() + Send + 'static>> {
    self.head = None;
    self.tail = None;
    std::mem::take(&mut self.jobs)
      .into_values()
      .map(|node| node.run)
      .collect()
  }
}
