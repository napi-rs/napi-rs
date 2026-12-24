use super::*;

pub type TimerId = u64;

/// Seam for host-delegated timers: the CurrentThread flavor cannot park a
/// helper thread on a threadless build, so it delegates
/// `sleep_until` to the host event loop through this trait. The Node binding
/// installs a `setTimeout`-based implementation via [`register_timer_driver`]
/// at import -- one per importing napi env (main thread AND workers).
pub trait TimerDriver: Send + Sync + 'static {
  /// Arm (or re-arm on re-poll) `waker` to fire at/after `deadline`. Called
  /// once per [`Sleep`] poll: implementations must treat a repeated `id` as a
  /// waker refresh, not a second timer.
  fn register(&self, id: TimerId, deadline: Instant, waker: Waker);
  /// Best-effort cancel (Drop of the [`Sleep`] future). A fire that already
  /// raced ahead is acceptable (the woken task observes the sleep completed).
  fn cancel(&self, id: TimerId);
  /// Whether this driver can still deliver wakes. `false` once the driver's
  /// host is gone (the Node binding's driver dies with its owning napi env:
  /// worker exit aborts the weak threadsafe function). Selection skips and
  /// evicts dead drivers -- a timer armed on one would only ever busy-fail.
  fn is_live(&self) -> bool {
    true
  }
  /// Called by [`TimerDriverRegistry`] AFTER it swept this driver out of the
  /// entries (its `is_live` turned false), with NO registry lock held.
  /// Implementations with pending-waker bookkeeping must wake everything
  /// armed on them here, so those sleeps re-poll onto the next live
  /// registrant: the `is_live` probe can be the FIRST layer to notice a dying
  /// host (before its env-cleanup hook or any call failure runs), and a
  /// silent `retain` would strand sleeps whose only wake source was the swept
  /// driver. Idempotent with the owner's other eviction paths. Default no-op
  /// for drivers without waker state.
  fn on_swept(&self) {}
}

/// Handle to one registration in a [`TimerDriverRegistry`], returned by
/// [`TimerDriverRegistry::register`] and consumed by
/// [`TimerDriverRegistry::unregister`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TimerDriverId(u64);

type HostTimerDriverSnapshot = ContainedArcSnapshot<TimerDriverId, dyn TimerDriver>;

pub(in crate::async_runtime) struct TimerDriverEntry {
  driver: Arc<dyn TimerDriver>,
  previous: Option<TimerDriverId>,
  next: Option<TimerDriverId>,
}

#[derive(Default)]
pub(in crate::async_runtime) struct TimerDriverRegistryState {
  pub(in crate::async_runtime) entries: FxHashMap<TimerDriverId, TimerDriverEntry>,
  pub(in crate::async_runtime) oldest: Option<TimerDriverId>,
  pub(in crate::async_runtime) newest: Option<TimerDriverId>,
}

impl TimerDriverRegistryState {
  fn insert_driver(&mut self, id: TimerDriverId, driver: Arc<dyn TimerDriver>) {
    let previous = self.newest;
    let replaced = self.entries.insert(
      id,
      TimerDriverEntry {
        driver,
        previous,
        next: None,
      },
    );
    assert!(replaced.is_none(), "timer driver id must be unique");
    if let Some(previous) = previous {
      self
        .entries
        .get_mut(&previous)
        .expect("the newest timer driver must remain registered")
        .next = Some(id);
    } else {
      self.oldest = Some(id);
    }
    self.newest = Some(id);
  }

  fn remove_driver(&mut self, id: TimerDriverId) -> Option<TimerDriverEntry> {
    let entry = self.entries.remove(&id)?;
    if let Some(previous) = entry.previous {
      self
        .entries
        .get_mut(&previous)
        .expect("the previous timer driver must remain registered")
        .next = entry.next;
    } else {
      self.oldest = entry.next;
    }
    if let Some(next) = entry.next {
      self
        .entries
        .get_mut(&next)
        .expect("the next timer driver must remain registered")
        .previous = entry.previous;
    } else {
      self.newest = entry.previous;
    }
    Some(entry)
  }

  pub(in crate::async_runtime) fn ordered_snapshot(
    &self,
  ) -> Vec<(TimerDriverId, Arc<dyn TimerDriver>)> {
    let mut snapshot = Vec::with_capacity(self.entries.len());
    let mut current = self.oldest;
    while let Some(id) = current {
      let entry = self
        .entries
        .get(&id)
        .expect("timer driver order must reference a live entry");
      snapshot.push((id, Arc::clone(&entry.driver)));
      current = entry.next;
    }
    debug_assert_eq!(
      snapshot.len(),
      self.entries.len(),
      "timer driver order must contain every entry exactly once"
    );
    snapshot
  }

  fn ordered_ids_match(&self, expected: &[TimerDriverId]) -> bool {
    if self.entries.len() != expected.len() {
      return false;
    }
    let mut current = self.oldest;
    for expected in expected {
      if current != Some(*expected) {
        return false;
      }
      current = self
        .entries
        .get(expected)
        .expect("timer driver order must reference a live entry")
        .next;
    }
    current.is_none()
  }
}

/// Host timer drivers keyed by registration order. A driver is owned by a host
/// context that can die independently
/// of the process -- the Node binding registers one driver per importing napi
/// env, and a worker's env teardown kills its driver's threadsafe function. A
/// single first-wins slot is therefore unsound: a worker that imports the
/// binding first and then exits would permanently shadow the slot with a dead
/// driver, and every CT timer armed afterwards would busy-fail against it.
/// Selecting only the newest live driver is also
/// insufficient: a live worker can be CPU-blocked indefinitely while another
/// environment remains responsive. The registry therefore keeps all
/// registrants and returns a stable snapshot of every live driver at each
/// [`Sleep`] poll, sweeping dead entries out as it goes.
///
/// Instance-based (not a hidden global) so tests exercise
/// registration/eviction/selection against local registries; production uses
/// the process-global one behind
/// [`register_timer_driver`]/[`unregister_timer_driver`]/[`has_live_timer_driver`].
#[derive(Default)]
pub struct TimerDriverRegistry {
  /// Keyed lookup with a linked registration order. Exact unregister and a
  /// swept binding host's idempotent unregister are expected O(1), while
  /// snapshots keep deterministic oldest-to-newest fallback order.
  pub(in crate::async_runtime) state: Mutex<TimerDriverRegistryState>,
  /// Stable repoll signals for every currently polled host sleep. A newly
  /// registered driver snapshots these after publishing itself, then wakes
  /// them outside both registry locks so each sleep re-arms the same timer id
  /// on the expanded all-live driver set.
  pending: Mutex<FxHashMap<TimerId, Weak<HostTimerRepoll>>>,
  next_id: AtomicU64,
}

impl Drop for TimerDriverRegistry {
  fn drop(&mut self) {
    let state = self
      .state
      .get_mut()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    state.oldest = None;
    state.newest = None;
    let entries = std::mem::take(&mut state.entries);
    for (_, entry) in entries {
      let _ = catch_unwind_contained(|| drop(entry));
    }
  }
}

impl TimerDriverRegistry {
  /// Add `driver` as the newest registrant and return its handle.
  pub fn register(&self, driver: Arc<dyn TimerDriver>) -> TimerDriverId {
    let id = next_unique_id(&self.next_id, "timer driver id space exhausted");
    let id = TimerDriverId(id);
    self
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner)
      .insert_driver(id, driver);
    // Publish the driver before snapshotting pending sleeps. A sleep publishes
    // its repoll signal before selecting live drivers. Therefore either this
    // snapshot sees the sleep, or that sleep's subsequent selection sees this
    // driver; no registration/insertion interleaving can miss both sides.
    let pending = {
      let mut entries = self
        .pending
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
      let mut pending = Vec::with_capacity(entries.len());
      entries.retain(|_, repoll| {
        if let Some(repoll) = repoll.upgrade() {
          pending.push(repoll);
          true
        } else {
          false
        }
      });
      pending
    };
    for repoll in pending {
      repoll.wake();
    }
    id
  }

  /// Drop the registration behind `id` (no-op when already swept/removed).
  pub fn unregister(&self, id: TimerDriverId) {
    let removed = self
      .state
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner)
      .remove_driver(id);
    // A driver's destructor may re-enter this registry. Keep it outside the
    // entries lock just like is_live/on_swept callbacks.
    let _ = catch_unwind_contained(|| drop(removed));
  }

  /// Every LIVE driver in registration order, sweeping dead entries out as a
  /// side effect.
  ///
  /// LOCK DISCIPLINE: no driver callback or destructor runs with the entries
  /// lock held. `is_live` is externally implemented and may re-enter this
  /// registry; `on_swept` does so in the binding by calling `unregister` and
  /// waking pending sleeps whose re-polls call `current()` again. Selection
  /// therefore probes a snapshot, removes dead entries under the lock, then
  /// runs hooks after release. A concurrent registration/unregistration can
  /// stale the snapshot, in which case selection retries.
  pub(in crate::async_runtime) fn live(&self) -> HostTimerDriverSnapshot {
    loop {
      let snapshot = HostTimerDriverSnapshot::new({
        let state = self
          .state
          .lock()
          .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.ordered_snapshot()
      });
      let mut dead_ids = FxHashSet::default();
      let mut live_ids = Vec::new();
      for (id, driver) in snapshot.as_slice() {
        if catch_unwind_contained(|| driver.is_live()).unwrap_or(false) {
          live_ids.push(*id);
        } else {
          dead_ids.insert(*id);
        }
      }

      let (live, swept, retry) = {
        let mut state = self
          .state
          .lock()
          .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut swept = Vec::new();
        let mut current = state.oldest;
        while let Some(id) = current {
          let next = state
            .entries
            .get(&id)
            .expect("timer driver order must reference a live entry")
            .next;
          if dead_ids.contains(&id)
            && let Some(entry) = state.remove_driver(id)
          {
            swept.push(entry);
          }
          current = next;
        }
        let retry = !state.ordered_ids_match(&live_ids);
        let live = if retry {
          Vec::new()
        } else {
          state.ordered_snapshot()
        };
        (HostTimerDriverSnapshot::new(live), swept, retry)
      };

      // A reentrant probe can unregister multiple snapshot-only drivers.
      // See the implementation notes in this crate's README.
      drop(snapshot);
      for entry in swept {
        let _ = catch_unwind_contained(|| entry.driver.on_swept());
        let _ = catch_unwind_contained(|| drop(entry));
      }
      if !retry {
        return live;
      }
    }
  }

  #[cfg(test)]
  pub(in crate::async_runtime) fn current(&self) -> Option<(TimerDriverId, Arc<dyn TimerDriver>)> {
    let mut live = self.live();
    live.pop().map(|(id, driver)| (id, driver.into_inner()))
  }

  /// Whether a LIVE driver is currently registered (dead-only counts as no).
  pub fn has_live_driver(&self) -> bool {
    !self.live().is_empty()
  }

  pub(super) fn register_pending(&self, id: TimerId, repoll: &Arc<HostTimerRepoll>) {
    let replaced = self
      .pending
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner)
      .insert(id, Arc::downgrade(repoll));
    assert!(
      replaced.is_none(),
      "host timer {id} registered its repoll signal twice"
    );
    // Shutdown can close and try to remove the signal immediately before this
    // insertion. The post-insert check is the other side of that race.
    if repoll.is_closed() {
      self.remove_pending(id);
    }
  }

  pub(super) fn remove_pending(&self, id: TimerId) {
    let removed = self
      .pending
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner)
      .remove(&id);
    let _ = catch_unwind_contained(|| drop(removed));
  }

  #[cfg(test)]
  pub(in crate::async_runtime) fn pending_len(&self) -> usize {
    self
      .pending
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner)
      .len()
  }
}

/// The process-global registry behind [`sleep_until`] (see
/// [`TimerDriverRegistry`] for the lifetime story).
pub(super) static TIMER_DRIVERS: LazyLock<Arc<TimerDriverRegistry>> =
  LazyLock::new(|| Arc::new(TimerDriverRegistry::default()));

/// Register a host timer driver for the CurrentThread flavor's `sleep_until`.
/// Every host context that can serve timers registers its own driver (the
/// Node binding: one per importing napi env); every LIVE registrant receives
/// each timer so a starved environment cannot own its only wake source.
/// Returns the handle for [`unregister_timer_driver`].
pub fn register_timer_driver(driver: Arc<dyn TimerDriver>) -> TimerDriverId {
  TIMER_DRIVERS.register(driver)
}

/// Remove a driver registered via [`register_timer_driver`] -- called when
/// its host context dies (the Node binding evicts on env teardown and on
/// callback failure). Idempotent.
pub fn unregister_timer_driver(id: TimerDriverId) {
  TIMER_DRIVERS.unregister(id);
}

/// Whether a LIVE host timer driver is currently registered. Lets the
/// embedder report CurrentThread timer availability honestly (e.g. through a
/// capabilities export) instead of guessing: with no
/// live driver a CurrentThread `sleep_until` would panic, so the capability
/// must read `false` -- including when the only registrants are DEAD (their
/// owning envs torn down), not merely when none ever registered.
pub fn has_live_timer_driver() -> bool {
  TIMER_DRIVERS.has_live_driver()
}
