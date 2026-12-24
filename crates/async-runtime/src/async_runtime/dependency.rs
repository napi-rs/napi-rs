use super::*;

#[cfg(napi_runtime_os_threads)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct BlockingDependency {
  pub(super) job: BlockingJobId,
  pub(super) owner: Option<BlockingOwnerToken>,
}

#[cfg(napi_runtime_os_threads)]
#[derive(Debug)]
pub(super) struct DependencyClaim {
  claimed: AtomicBool,
  transition: Mutex<()>,
}

#[cfg(napi_runtime_os_threads)]
impl DependencyClaim {
  pub(super) fn new() -> Self {
    Self {
      claimed: AtomicBool::new(false),
      transition: Mutex::new(()),
    }
  }

  fn is_live(&self) -> bool {
    !self.claimed.load(Ordering::Acquire)
  }

  fn cancel_link(&self, link: &DependencyLink) {
    let _transition = self
      .transition
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    link.cancel();
  }

  fn try_claim(&self, link: &DependencyLink) -> bool {
    let _transition = self
      .transition
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    #[cfg(test)]
    run_dependency_claim_test_hook();
    if self.claimed.load(Ordering::Acquire) || !link.is_live() {
      return false;
    }
    self.claimed.store(true, Ordering::Release);
    true
  }
}

#[cfg(napi_runtime_os_threads)]
#[derive(Debug)]
pub(super) struct DependencyLink {
  live: AtomicBool,
  parent: Option<Weak<DependencyLink>>,
}

#[cfg(napi_runtime_os_threads)]
impl DependencyLink {
  pub(super) fn root() -> Arc<Self> {
    Arc::new(Self {
      live: AtomicBool::new(true),
      parent: None,
    })
  }

  pub(super) fn derived(parent: &Arc<Self>) -> Arc<Self> {
    Arc::new(Self {
      live: AtomicBool::new(true),
      parent: Some(Arc::downgrade(parent)),
    })
  }

  pub(super) fn is_live(&self) -> bool {
    if !self.live.load(Ordering::Acquire) {
      return false;
    }
    let Some(parent) = &self.parent else {
      return true;
    };
    let Some(mut current) = parent.upgrade() else {
      return false;
    };
    loop {
      if !current.live.load(Ordering::Acquire) {
        return false;
      }
      let Some(parent) = &current.parent else {
        return true;
      };
      let Some(next) = parent.upgrade() else {
        return false;
      };
      current = next;
    }
  }

  pub(super) fn cancel(&self) {
    self.live.store(false, Ordering::Release);
  }
}

#[cfg(napi_runtime_os_threads)]
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct DependencyPublicationIdentity {
  job: BlockingJobId,
  claim: *const DependencyClaim,
  link: *const DependencyLink,
}

#[cfg(napi_runtime_os_threads)]
#[derive(Clone, Debug)]
pub(super) struct DependencyPublication {
  pub(super) dependency: BlockingDependency,
  pub(super) claim: Arc<DependencyClaim>,
  link: Arc<DependencyLink>,
}

#[cfg(napi_runtime_os_threads)]
impl DependencyPublication {
  fn owned(dependency: BlockingDependency) -> Self {
    Self {
      dependency,
      claim: Arc::new(DependencyClaim::new()),
      link: DependencyLink::root(),
    }
  }

  pub(super) fn derived(&self, owner: Option<BlockingOwnerToken>) -> Self {
    Self {
      dependency: BlockingDependency {
        owner: self.dependency.owner.or(owner),
        ..self.dependency
      },
      claim: Arc::clone(&self.claim),
      link: DependencyLink::derived(&self.link),
    }
  }

  fn with_owner_if_none(mut self, owner: Option<BlockingOwnerToken>) -> Self {
    self.dependency.owner = self.dependency.owner.or(owner);
    self
  }

  fn same_as(&self, other: &Self) -> bool {
    self.dependency == other.dependency
      && Arc::ptr_eq(&self.claim, &other.claim)
      && Arc::ptr_eq(&self.link, &other.link)
  }

  fn identity(&self) -> DependencyPublicationIdentity {
    DependencyPublicationIdentity {
      job: self.dependency.job,
      claim: Arc::as_ptr(&self.claim),
      link: Arc::as_ptr(&self.link),
    }
  }

  fn immediate_source_identity(&self) -> Option<DependencyPublicationIdentity> {
    Some(DependencyPublicationIdentity {
      job: self.dependency.job,
      claim: Arc::as_ptr(&self.claim),
      link: self.link.parent.as_ref()?.as_ptr(),
    })
  }

  fn is_derived_from(&self, source: &Self) -> bool {
    self.immediate_source_identity() == Some(source.identity())
  }

  pub(super) fn is_live(&self) -> bool {
    self.claim.is_live() && self.link.is_live()
  }

  fn cancel(&self) {
    self.claim.cancel_link(&self.link);
  }

  fn try_claim(&self) -> bool {
    self.claim.try_claim(&self.link)
  }
}

#[cfg(napi_runtime_os_threads)]
pub(super) struct TaskDependencyEntry {
  sequence: u64,
  pub(super) publication: DependencyPublication,
}

#[cfg(napi_runtime_os_threads)]
pub(super) struct SelectedDependencyPublication {
  sequence: u64,
  pub(super) publication: DependencyPublication,
}

#[cfg(napi_runtime_os_threads)]
#[derive(Clone, Copy)]
pub(super) enum OwnerDependencyMode {
  Available,
  Exact,
}

#[cfg(napi_runtime_os_threads)]
#[derive(Default)]
pub(super) struct TaskDependencyState {
  pub(super) current: VecDeque<TaskDependencyEntry>,
  next_sequence: u64,
  pub(super) unowned_sequences: VecDeque<u64>,
  pub(super) owner_sequences: FxHashMap<BlockingOwnerToken, VecDeque<u64>>,
  // NOTE: there is deliberately no `job_sequences` index. It used to be a
  // `FxHashMap<BlockingJobId, FxHashSet<u64>>` costing TWO heap allocations
  // per blocking dispatch (the map's table plus an inner set that almost
  // always held exactly one sequence). Its only job was to let a dropped
  // blocking `JoinHandle` find the entry it had published, and the handle can
  // simply remember the `sequence` `append` gave it: `current` is positionally
  // indexed by sequence via `entry_in`, so the handle retires its own entry in
  // O(1) with no map, no hash, and no scan. `next_sequence` never rewinds, so
  // a remembered sequence can never alias a later entry.
  waiter: Option<Waker>,
}

#[cfg(napi_runtime_os_threads)]
impl TaskDependencyState {
  /// Publish `publication` and return the sequence it was filed under, so the
  /// publisher can retire exactly this entry later in O(1).
  fn append(&mut self, publication: DependencyPublication) -> u64 {
    let sequence = self.next_sequence;
    self.next_sequence = self
      .next_sequence
      .checked_add(1)
      .expect("task dependency sequence space exhausted");
    match publication.dependency.owner {
      Some(owner) => self
        .owner_sequences
        .entry(owner)
        .or_default()
        .push_back(sequence),
      None => self.unowned_sequences.push_back(sequence),
    }
    self.current.push_back(TaskDependencyEntry {
      sequence,
      publication,
    });
    sequence
  }

  fn entry_in(
    current: &VecDeque<TaskDependencyEntry>,
    sequence: u64,
  ) -> Option<&TaskDependencyEntry> {
    let front = current.front()?.sequence;
    let index = usize::try_from(sequence.checked_sub(front)?).ok()?;
    let entry = current.get(index)?;
    (entry.sequence == sequence).then_some(entry)
  }

  fn entry(&self, sequence: u64) -> Option<&TaskDependencyEntry> {
    Self::entry_in(&self.current, sequence)
  }

  fn entry_mut(&mut self, sequence: u64) -> Option<&mut TaskDependencyEntry> {
    let front = self.current.front()?.sequence;
    let index = usize::try_from(sequence.checked_sub(front)?).ok()?;
    let entry = self.current.get_mut(index)?;
    (entry.sequence == sequence).then_some(entry)
  }

  fn remove_sequence_indexes(&mut self, sequence: u64, dependency: BlockingDependency) {
    match dependency.owner {
      Some(owner) => {
        let remove_owner = self
          .owner_sequences
          .get_mut(&owner)
          .is_some_and(|sequences| {
            if sequences.front() == Some(&sequence) {
              sequences.pop_front();
            }
            sequences.is_empty()
          });
        if remove_owner {
          self.owner_sequences.remove(&owner);
        }
      }
      None => {
        if self.unowned_sequences.front() == Some(&sequence) {
          self.unowned_sequences.pop_front();
        }
      }
    }
  }

  fn clear_indexes(&mut self) {
    self.unowned_sequences.clear();
    self.owner_sequences.clear();
  }
}

#[cfg(napi_runtime_os_threads)]
pub(super) struct TaskDependency {
  pub(super) state: Mutex<TaskDependencyState>,
  owner_hint: Option<BlockingOwnerToken>,
  has_current: AtomicBool,
  generation: u64,
  #[cfg(test)]
  entry_visits: AtomicUsize,
}

#[cfg(napi_runtime_os_threads)]
impl Default for TaskDependency {
  fn default() -> Self {
    Self::new(u64::MAX, None)
  }
}

#[cfg(napi_runtime_os_threads)]
impl TaskDependency {
  pub(super) fn new(generation: u64, owner_hint: Option<BlockingOwnerToken>) -> Self {
    Self {
      state: Mutex::new(TaskDependencyState::default()),
      owner_hint,
      has_current: AtomicBool::new(false),
      generation,
      #[cfg(test)]
      entry_visits: AtomicUsize::new(0),
    }
  }

  pub(super) fn new_task(generation: u64) -> Self {
    Self::new(generation, None)
  }

  fn notify_waiter(&self, waiter: Option<Waker>) {
    if let Some(waiter) = waiter {
      let _generation = RuntimeGenerationGuard::enter(self.generation);
      wake_waker_contained(waiter);
    }
  }

  pub(super) fn clear_waiter(&self) {
    let waiter = self
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner)
      .waiter
      .take();
    if let Some(waiter) = waiter {
      let _generation = RuntimeGenerationGuard::enter(self.generation);
      let _ = catch_unwind_contained(|| drop(waiter));
    }
  }

  pub(super) fn clear(&self) {
    let waiter = {
      let mut state = self
        .state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
      if state.current.is_empty() {
        None
      } else {
        for current in state.current.drain(..) {
          current.publication.cancel();
        }
        state.clear_indexes();
        self.has_current.store(false, Ordering::Release);
        state.waiter.take()
      }
    };
    self.notify_waiter(waiter);
  }

  /// Retire the single entry filed under `sequence`, in O(1).
  ///
  /// This replaces a job-id lookup through a `job_sequences` index. `current`
  /// is positionally indexed by sequence, so the publisher that remembers the
  /// sequence `append` returned can cancel exactly its own entry without a
  /// map and without a scan. `entry_in` re-checks `entry.sequence == sequence`
  /// after the positional lookup and `next_sequence` never rewinds, so a
  /// sequence whose entry has already been drained (`begin_poll`) or pruned
  /// resolves to `None` rather than aliasing a later entry.
  pub(super) fn retire(&self, sequence: u64) {
    let waiter = {
      let mut state = self
        .state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
      let cancelled = match state.entry_mut(sequence) {
        Some(current) => {
          self.note_entry_visit();
          current.publication.cancel();
          true
        }
        None => false,
      };
      if cancelled {
        self.prune_stale_prefix(&mut state);
        state.waiter.take()
      } else {
        None
      }
    };
    self.notify_waiter(waiter);
  }

  fn clear_if_publications(&self, publications: &[DependencyPublication]) {
    let Some(first_publication) = publications.first() else {
      return;
    };
    let publication_identities = (publications.len() > 1).then(|| {
      publications
        .iter()
        .map(DependencyPublication::identity)
        .collect::<FxHashSet<_>>()
    });
    let waiter = {
      let mut state = self
        .state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
      let removed = state
        .current
        .iter_mut()
        .filter_map(|current| {
          self.note_entry_visit();
          let is_derived = publication_identities.as_ref().map_or_else(
            || current.publication.is_derived_from(first_publication),
            |identities| {
              current
                .publication
                .immediate_source_identity()
                .is_some_and(|identity| identities.contains(&identity))
            },
          );
          if !is_derived {
            return None;
          }
          current.publication.cancel();
          Some(current.sequence)
        })
        .collect::<Vec<_>>();
      // No `job_sequences` index to maintain; the cancelled entries stay in
      // `current` until `prune_stale_prefix` retires them, exactly as before.
      if removed.is_empty() {
        None
      } else {
        self.prune_stale_prefix(&mut state);
        state.waiter.take()
      }
    };
    self.notify_waiter(waiter);
  }

  /// Publish an owned dependency and return the sequence it was filed under,
  /// so the caller can [`retire`](Self::retire) exactly this entry in O(1).
  pub(super) fn set_owned(&self, dependency: BlockingDependency) -> u64 {
    let publication = DependencyPublication::owned(BlockingDependency {
      owner: dependency.owner.or(self.owner_hint),
      ..dependency
    });
    self.set_entry(publication)
  }

  /// Whether `sequence` still resolves to a LIVE entry in this state.
  ///
  /// A publisher uses this to decide whether its earlier publication still
  /// stands. `false` means the entry was drained by `begin_poll`, pruned, or
  /// cancelled (by a lending claim, say), so a fresh publication is needed.
  fn holds_live(&self, sequence: u64) -> bool {
    let state = self
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    TaskDependencyState::entry_in(&state.current, sequence).is_some_and(|entry| {
      self.note_entry_visit();
      entry.publication.is_live()
    })
  }

  pub(super) fn set_borrowed(&self, publication: &DependencyPublication) {
    let _sequence = self.set_entry(publication.derived(self.owner_hint));
  }

  fn set_entry(&self, publication: DependencyPublication) -> u64 {
    let (sequence, waiter) = {
      let mut state = self
        .state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
      // Owned publications and propagated publications both create a fresh
      // local liveness link, so identity cannot already exist in this state.
      let sequence = state.append(publication);
      self.has_current.store(true, Ordering::Release);
      (sequence, state.waiter.take())
    };
    self.notify_waiter(waiter);
    sequence
  }

  fn note_entry_visit(&self) {
    #[cfg(test)]
    self.entry_visits.fetch_add(1, Ordering::Relaxed);
  }

  fn prune_stale_prefix(&self, state: &mut TaskDependencyState) {
    while state.current.front().is_some_and(|current| {
      self.note_entry_visit();
      !current.publication.is_live()
    }) {
      let current = state
        .current
        .pop_front()
        .expect("the stale prefix entry must exist");
      state.remove_sequence_indexes(current.sequence, current.publication.dependency);
    }
    self
      .has_current
      .store(!state.current.is_empty(), Ordering::Release);
  }

  fn first_live_sequence(
    &self,
    current: &VecDeque<TaskDependencyEntry>,
    sequences: &mut VecDeque<u64>,
  ) -> Option<u64> {
    loop {
      let sequence = *sequences.front()?;
      let Some(entry) = TaskDependencyState::entry_in(current, sequence) else {
        sequences.pop_front();
        continue;
      };
      self.note_entry_visit();
      if entry.publication.is_live() {
        return Some(sequence);
      }
      sequences.pop_front();
    }
  }

  fn first_live_owner_sequence(
    &self,
    state: &mut TaskDependencyState,
    owner: BlockingOwnerToken,
  ) -> Option<u64> {
    let sequence = {
      let current = &state.current;
      state
        .owner_sequences
        .get_mut(&owner)
        .and_then(|sequences| self.first_live_sequence(current, sequences))
    };
    if sequence.is_none() {
      state.owner_sequences.remove(&owner);
    }
    sequence
  }

  fn first_live_unowned_sequence(&self, state: &mut TaskDependencyState) -> Option<u64> {
    self.first_live_sequence(&state.current, &mut state.unowned_sequences)
  }

  #[cfg(test)]
  pub(super) fn get(&self) -> Option<DependencyPublication> {
    self
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner)
      .current
      .iter()
      .find(|current| current.publication.is_live())
      .map(|current| current.publication.clone())
  }

  pub(super) fn snapshot_all_live(&self) -> Vec<DependencyPublication> {
    self
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner)
      .current
      .iter()
      .filter(|current| {
        self.note_entry_visit();
        current.publication.is_live()
      })
      .map(|current| current.publication.clone())
      .collect()
  }

  pub(super) fn select_for_owner(
    &self,
    owner: BlockingOwnerToken,
  ) -> Option<SelectedDependencyPublication> {
    let mut state = self
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    self.prune_stale_prefix(&mut state);
    let exact_sequence = self.first_live_owner_sequence(&mut state, owner);
    let unowned_sequence = self.first_live_unowned_sequence(&mut state);
    let (sequence, bind_owner) = match (exact_sequence, unowned_sequence) {
      (Some(exact), Some(unowned)) if exact <= unowned => (exact, false),
      (Some(_) | None, Some(unowned)) => (unowned, true),
      (Some(exact), None) => (exact, false),
      (None, None) => return None,
    };
    if bind_owner {
      let removed = state.unowned_sequences.pop_front();
      debug_assert_eq!(removed, Some(sequence));
      let current = state
        .entry_mut(sequence)
        .expect("the selected dependency must remain indexed");
      debug_assert_eq!(current.publication.dependency.owner, None);
      current.publication.dependency.owner = Some(owner);
      // A previous exact-owner query may have observed no entry. Publishing
      // this sequence at the front makes the newly bound dependency visible
      // immediately without restarting a global scan.
      state
        .owner_sequences
        .entry(owner)
        .or_default()
        .push_front(sequence);
    }
    let publication = state
      .entry(sequence)
      .expect("the selected dependency must remain indexed")
      .publication
      .clone();
    Some(SelectedDependencyPublication {
      sequence,
      publication,
    })
  }

  pub(super) fn has_live_owner_dependency(
    &self,
    owner: BlockingOwnerToken,
    mode: OwnerDependencyMode,
  ) -> bool {
    #[cfg(all(test, napi_runtime_os_threads))]
    run_dependency_predicate_test_hook();
    let mut state = self
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    self.prune_stale_prefix(&mut state);
    if self.first_live_owner_sequence(&mut state, owner).is_some() {
      return true;
    }
    matches!(mode, OwnerDependencyMode::Available)
      && self.first_live_unowned_sequence(&mut state).is_some()
  }

  #[cfg(test)]
  pub(super) fn get_dependency(&self) -> Option<BlockingDependency> {
    self.get().map(|publication| publication.dependency)
  }

  #[cfg(test)]
  pub(super) fn get_dependencies(&self) -> Vec<BlockingDependency> {
    self
      .snapshot_all_live()
      .into_iter()
      .map(|publication| publication.dependency)
      .collect()
  }

  #[cfg(test)]
  pub(super) fn reset_entry_visits(&self) {
    self.entry_visits.store(0, Ordering::Relaxed);
  }

  #[cfg(test)]
  pub(super) fn entry_visits(&self) -> usize {
    self.entry_visits.load(Ordering::Relaxed)
  }

  /// Atomically reserve `job` for exact-dependency execution. A dependency
  /// transition that wins this race makes the claim fail, so lending can never
  /// execute a stale job copied from an earlier poll.
  pub(super) fn try_claim(&self, selected: &SelectedDependencyPublication) -> bool {
    let mut state = self
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    let Some(current) = state.entry(selected.sequence) else {
      return false;
    };
    self.note_entry_visit();
    if !current.publication.same_as(&selected.publication) || !selected.publication.try_claim() {
      return false;
    }
    let dependency = current.publication.dependency;
    state
      .entry_mut(selected.sequence)
      .expect("the claimed dependency must remain indexed")
      .publication
      .cancel();
    state.remove_sequence_indexes(selected.sequence, dependency);
    self.prune_stale_prefix(&mut state);
    true
  }

  pub(super) fn register_waiter_and_get(&self, waker: &Waker) -> Vec<DependencyPublication> {
    let _generation = RuntimeGenerationGuard::enter(self.generation);
    let Some(waker) = catch_unwind_contained(|| waker.clone()) else {
      return Vec::new();
    };
    let (previous, unused, current) = {
      let mut state = self
        .state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
      let current = state
        .current
        .iter()
        .filter(|current| current.publication.is_live())
        .map(|current| current.publication.clone())
        .collect();
      if state
        .waiter
        .as_ref()
        .is_some_and(|previous| previous.will_wake(&waker))
      {
        (None, Some(waker), current)
      } else {
        (state.waiter.replace(waker), None, current)
      }
    };
    if let Some(previous) = previous {
      let _ = catch_unwind_contained(|| drop(previous));
    }
    if let Some(unused) = unused {
      let _ = catch_unwind_contained(|| drop(unused));
    }
    current
  }

  pub(super) fn begin_poll(&self) {
    if !self.has_current.load(Ordering::Acquire) {
      return;
    }
    let waiter = {
      let mut state = self
        .state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
      if state.current.is_empty() {
        self.has_current.store(false, Ordering::Release);
        None
      } else {
        for previous in state.current.drain(..) {
          previous.publication.cancel();
        }
        state.clear_indexes();
        self.has_current.store(false, Ordering::Release);
        state.waiter.take()
      }
    };
    self.notify_waiter(waiter);
  }

  #[cfg(test)]
  pub(super) fn register_waiter(&self, waker: &Waker) {
    let _ = self.register_waiter_and_get(waker);
  }
}

#[cfg(napi_runtime_os_threads)]
impl Drop for TaskDependency {
  fn drop(&mut self) {
    let state = self
      .state
      .get_mut()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    for current in state.current.drain(..) {
      current.publication.cancel();
    }
    if let Some(waiter) = state.waiter.take() {
      let _generation = RuntimeGenerationGuard::enter(self.generation);
      let _ = catch_unwind_contained(|| drop(waiter));
    }
  }
}

#[cfg(napi_runtime_os_threads)]
thread_local! {
  static CURRENT_DEPENDENCY_STACK: std::cell::RefCell<Vec<Arc<TaskDependency>>> =
    const { std::cell::RefCell::new(Vec::new()) };
}

#[cfg(napi_runtime_os_threads)]
pub(super) struct TaskDependencyGuard(Arc<TaskDependency>);

#[cfg(napi_runtime_os_threads)]
impl TaskDependencyGuard {
  pub(super) fn enter(dependency: &Arc<TaskDependency>) -> Self {
    let dependency = Arc::clone(dependency);
    CURRENT_DEPENDENCY_STACK.with(|stack| stack.borrow_mut().push(Arc::clone(&dependency)));
    Self(dependency)
  }
}

#[cfg(napi_runtime_os_threads)]
impl Drop for TaskDependencyGuard {
  fn drop(&mut self) {
    CURRENT_DEPENDENCY_STACK.with(|stack| {
      let current = stack
        .borrow_mut()
        .pop()
        .expect("blocking dependency context underflow");
      debug_assert!(Arc::ptr_eq(&current, &self.0));
    });
  }
}

#[cfg(napi_runtime_os_threads)]
pub(super) struct BlockOnDependencyGuard {
  pub(super) dependency: Arc<TaskDependency>,
  _context: TaskDependencyGuard,
}

#[cfg(napi_runtime_os_threads)]
impl BlockOnDependencyGuard {
  pub(super) fn enter(generation: u64) -> Self {
    let owner = BLOCKING_OWNER.with(std::cell::Cell::get);
    let dependency = Arc::new(TaskDependency::new(generation, owner));
    let context = TaskDependencyGuard::enter(&dependency);
    Self {
      dependency,
      _context: context,
    }
  }

  pub(super) fn clear(&self) {
    self.dependency.clear();
  }
}

/// A dependency this handle published, remembered well enough to retire it in
/// O(1).
///
/// The sequence alone is not enough: sequences are allocated per
/// `TaskDependency`, so applying one to a different state would cancel an
/// unrelated entry. The state's identity therefore travels with it, as a
/// `Weak` rather than a raw pointer so a freed state cannot be impersonated by
/// a later allocation reusing its address -- a `Weak` keeps the allocation
/// itself reserved, so the pointer stays unique even after the state is gone.
///
/// It is deliberately NOT a strong `Arc`: a handle can be polled under many
/// frames over its life, and holding each one alive to remember it would retain
/// one dead `TaskDependency`, with its deque and index maps, per frame the
/// handle has ever seen.
#[cfg(napi_runtime_os_threads)]
pub(super) struct PublishedBlockingDependency {
  pub(super) state: Weak<TaskDependency>,
  pub(super) sequence: u64,
}

/// Every publication a blocking handle has made, one per dependency frame it
/// has been polled under.
///
/// A handle publishes once per Pending poll into whichever frame is on top of
/// `CURRENT_DEPENDENCY_STACK`. Re-polling under a frame it has already
/// published into supersedes that frame's entry, so the common case is exactly
/// one publication and `rest` never allocates.
///
/// Retiring EVERY publication is load-bearing. Dropping a blocking handle
/// detaches rather than dequeues, so any entry left live keeps a job that
/// nobody awaits selectable for owner-lane lending -- and `select_for_owner`
/// picks the LOWEST live sequence, so a forgotten entry outranks dependencies
/// published after it. Lending then runs the detached job inline in the owner's
/// single lane, which deadlocks if that job waits on the dependency it
/// displaced. The job-id index this replaces cancelled every entry for the job
/// in the frame it was called on, so nothing was forgotten; a handle that
/// remembered only its newest publication would forget both a repeat poll in
/// one frame and a poll under a nested frame.
#[cfg(napi_runtime_os_threads)]
#[derive(Default)]
pub(super) struct PublishedBlockingDependencies {
  pub(super) first: Option<PublishedBlockingDependency>,
  pub(super) rest: Vec<PublishedBlockingDependency>,
}

#[cfg(napi_runtime_os_threads)]
impl PublishedBlockingDependency {
  /// Whether this publication is still worth remembering.
  ///
  /// A token stops standing when its frame is gone -- a dropped
  /// `TaskDependency` already cancelled every entry it held -- or when the
  /// frame no longer holds the entry as live, because its `begin_poll` drained
  /// `current`, `prune_stale_prefix` retired it, or a lending claim took it.
  ///
  /// Absence from this thread's dependency stack deliberately does NOT count.
  /// It would bound this list more tightly, but it is not sound: a `JoinHandle`
  /// is `Send + Unpin`, so a safe adapter can serialise one behind a mutex and
  /// poll it from several tasks, and then a frame parked on another thread can
  /// still be awaiting a handle that is being polled here. Retiring on local
  /// absence would take that frame's publication away while it still needs it
  /// for owner-lane lending.
  fn still_stands(&self) -> bool {
    self
      .state
      .upgrade()
      .is_some_and(|state| state.holds_live(self.sequence))
  }
}

#[cfg(napi_runtime_os_threads)]
impl PublishedBlockingDependencies {
  /// Forget publications whose frame is gone.
  ///
  /// A dropped `TaskDependency` cancels every entry it holds, so an expired
  /// token has nothing left to retire. Discarding it here is what keeps this
  /// list at the handle's currently-live frame count rather than the total
  /// number of frames it has ever been polled under: without it, a pending
  /// handle carried through a sequence of completed tasks would accumulate one
  /// token per task and the lookup below would grow with it.
  /// Forget publications that no longer stand.
  ///
  /// A token is obsolete once its frame is gone -- a dropped `TaskDependency`
  /// cancels every entry it holds, so there is nothing left to retire -- or
  /// once that frame no longer holds the entry, because its `begin_poll`
  /// drained `current`. Dropping both kinds keeps this list at the handle's
  /// currently-live frame count rather than the number of frames it has ever
  /// been polled under.
  ///
  /// Testing the second condition costs a lock, so it is confined to the
  /// multi-frame path: a handle polled under a single frame -- the
  /// overwhelmingly common case -- reuses its one token and never reaches it.
  /// Without that condition a handle carried through many tasks whose
  /// `JoinHandle`s are still held would keep one token per task, since those
  /// handles keep the states alive, and both this walk and detach would grow
  /// with that count.
  fn prune(&mut self) {
    if self.rest.is_empty() {
      if self
        .first
        .as_ref()
        .is_some_and(|first| first.state.strong_count() == 0)
      {
        self.first = None;
      }
      return;
    }
    self.rest.retain(PublishedBlockingDependency::still_stands);
    if self
      .first
      .as_ref()
      .is_some_and(|first| !first.still_stands())
    {
      self.first = self.rest.pop();
    }
  }

  fn publish(&mut self, state: Arc<TaskDependency>, dependency: BlockingDependency) {
    self.prune();
    let target = Arc::as_ptr(&state);
    if let Some(existing) = self
      .first
      .iter_mut()
      .chain(self.rest.iter_mut())
      .find(|published| std::ptr::eq(published.state.as_ptr(), target))
    {
      // The entry this handle already published into this frame still says the
      // frame depends on this job, so a repeat Pending poll must LEAVE IT
      // ALONE. Publishing again would append at the tail, and
      // `select_for_owner` picks the LOWEST live sequence, so re-polling a
      // handle would push its own dependency behind ones published after it.
      // In an H1 -> H2 -> H1 poll pass that reorders H1 behind H2, and if H2
      // waits on H1 the owner lane lends H2 inline while H1 stays queued
      // forever. Keeping the original sequence preserves the publication order
      // the job index produced, and skips a `DependencyClaim`/`DependencyLink`
      // pair per repeat poll.
      if state.holds_live(existing.sequence) {
        return;
      }
      // The entry was drained, pruned or claimed, so it no longer stands and
      // this frame needs a fresh one. Reusing the token keeps the list at one
      // entry per frame.
      existing.sequence = state.set_owned(dependency);
      return;
    }
    let sequence = state.set_owned(dependency);
    let published = PublishedBlockingDependency {
      state: Arc::downgrade(&state),
      sequence,
    };
    match &mut self.first {
      slot @ None => *slot = Some(published),
      Some(_) => self.rest.push(published),
    }
  }

  /// Retire every publication, each against the state it was filed in.
  ///
  /// This is exactly inverse to publication, so it can never cancel an entry
  /// this handle did not create. It cannot strand a frame either: a frame is
  /// only stranded if it is parked awaiting something, and it cannot be parked
  /// awaiting a handle that is concurrently being dropped, because the handle
  /// is owned by the future that frame is driving. A frame that has already
  /// gone cancelled its entries in its own `Drop`, so an expired token is
  /// simply skipped.
  fn retire_all(self) {
    for published in self.first.into_iter().chain(self.rest) {
      if let Some(state) = published.state.upgrade() {
        state.retire(published.sequence);
      }
    }
  }
}

#[cfg(napi_runtime_os_threads)]
pub(super) fn record_blocking_dependency(
  published: &mut PublishedBlockingDependencies,
  dependency: BlockingDependency,
) {
  let current = CURRENT_DEPENDENCY_STACK.with(|stack| stack.borrow().last().cloned());
  if let Some(current) = current {
    let dependency = BlockingDependency {
      owner: dependency
        .owner
        .or_else(|| BLOCKING_OWNER.with(std::cell::Cell::get)),
      ..dependency
    };
    published.publish(current, dependency);
  }
}

#[cfg(napi_runtime_os_threads)]
pub(super) fn propagate_blocking_dependency(publication: DependencyPublication) {
  let current = CURRENT_DEPENDENCY_STACK.with(|stack| stack.borrow().last().cloned());
  if let Some(current) = current {
    let owner = BLOCKING_OWNER.with(std::cell::Cell::get);
    let publication = publication.with_owner_if_none(owner);
    current.set_borrowed(&publication);
  }
}

#[cfg(napi_runtime_os_threads)]
pub(super) fn clear_blocking_dependency(published: PublishedBlockingDependencies) {
  // Retire against the states that were published to, NOT against whatever
  // frame happens to be on top of the stack at drop time. The frame that
  // published is the frame whose dependency graph is now wrong.
  published.retire_all();
}

#[cfg(napi_runtime_os_threads)]
pub(super) fn clear_propagated_blocking_dependencies(publications: &[DependencyPublication]) {
  let current = CURRENT_DEPENDENCY_STACK.with(|stack| stack.borrow().last().cloned());
  if let Some(current) = current {
    current.clear_if_publications(publications);
  }
}
