use std::cell::RefCell;
use std::ptr;
use std::sync::atomic::Ordering;

#[cfg(all(
  not(feature = "noop"),
  any(feature = "napi3", not(target_family = "wasm"))
))]
use super::counters::RESOLVERS_RELEASED;
use super::counters::STATES_FREED;
#[cfg(all(doc, feature = "napi4"))]
use super::DetachedPromise;
#[cfg(doc)]
use super::ThenableSettler;
use crate::sys;

/// Generations wrap below 2^20, so `generation << 32 | index` is exact in an `f64`.
const GENERATION_MASK: u32 = (1 << 20) - 1;

/// Names one [`Slot`]. Travels through JavaScript as a number on the thenable, so a stale or
/// forged one must be harmless: a slot is only used when its generation and env match.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Handle {
  index: u32,
  generation: u32,
}

impl Handle {
  pub(super) fn to_f64(self) -> f64 {
    (((self.generation as u64) << 32) | self.index as u64) as f64
  }

  pub(super) fn from_f64(value: f64) -> Option<Handle> {
    if !(0.0..(1u64 << 52) as f64).contains(&value) || value.trunc() != value {
      return None;
    }
    let bits = value as u64;
    Some(Handle {
      index: bits as u32,
      generation: (bits >> 32) as u32,
    })
  }
}

pub(super) enum SlotState {
  /// `then` has not been called yet.
  Waiting,
  /// `then` was called: the promise's resolving functions.
  Resolvers {
    resolve: sys::napi_ref,
    reject: sys::napi_ref,
  },
  /// The task finished before `then` was called: a holder object whose own `value` property is
  /// the outcome.
  Kept {
    fulfill: bool,
    holder: sys::napi_ref,
  },
}

/// What one task's promise needs to be settled.
pub(super) struct Slot {
  pub(super) env: sys::napi_env,
  /// Whether the task's [`ThenableSettler`] still exists. Always `false` for a
  /// [`DetachedPromise`]: nothing is sure to come back to it on the JavaScript thread, so the
  /// env-teardown sweep frees it.
  pub(super) owned: bool,
  pub(super) state: SlotState,
  /// One more reference the slot's owner keeps here, so that the env-teardown sweep deletes it
  /// if the owner never comes back (a `JsDeferred`'s trace error). Null when there is none.
  pub(super) extra: sys::napi_ref,
}

struct Entry {
  generation: u32,
  slot: Option<Slot>,
  /// Not null: the slot was freed before its `then` job ran, and this is its env. The job is
  /// still queued in JavaScript and carries this entry's handle, so the index stays reserved
  /// until the job comes ([`Slots::retire`]) or the env is torn down ([`Slots::retire_env`]).
  /// Reused at once, the index could meet that job again with the same generation after the
  /// generation counter wrapped (2^20 slots made and freed in one synchronous job), and the job
  /// would put another promise's resolving functions into the new slot.
  awaiting_then: sys::napi_env,
}

/// A table of [`Slot`]s. Generations come from one counter, not per entry, so the table can be
/// dropped whole once it is empty without a later slot reusing a stale handle's generation.
/// The generation is a second line of defense: an index is never reused while a queued `then`
/// job can still carry its handle (see [`Entry::awaiting_then`]).
#[derive(Default)]
pub(super) struct Slots {
  entries: Vec<Entry>,
  free: Vec<u32>,
  next_generation: u32,
}

/// An empty table bigger than this gives its memory back.
const RETAINED_SLOTS: usize = 1024;

impl Slots {
  pub(super) fn insert(&mut self, slot: Slot) -> Handle {
    let generation = self.next_generation;
    self.next_generation = (generation + 1) & GENERATION_MASK;
    let entry = Entry {
      generation,
      slot: Some(slot),
      awaiting_then: ptr::null_mut(),
    };
    let index = match self.free.pop() {
      Some(index) => {
        self.entries[index as usize] = entry;
        index
      }
      None => {
        self.entries.push(entry);
        (self.entries.len() - 1) as u32
      }
    };
    Handle { index, generation }
  }

  pub(super) fn get_mut(&mut self, handle: Handle, env: sys::napi_env) -> Option<&mut Slot> {
    let entry = self.entries.get_mut(handle.index as usize)?;
    if entry.generation != handle.generation {
      return None;
    }
    entry.slot.as_mut().filter(|slot| slot.env == env)
  }

  /// Frees the slot `handle` names (which must exist), so the handle never matches again.
  ///
  /// `then_may_come`: a `then` job for this slot may still be queued in JavaScript. When it has
  /// not run yet (the slot is `Waiting`), the index is not reused until it does (see
  /// [`Entry::awaiting_then`]). `false` when no job was ever queued, when the caller is that job,
  /// or when the env can run no job any more.
  pub(super) fn remove(&mut self, handle: Handle, then_may_come: bool) -> Slot {
    let entry = &mut self.entries[handle.index as usize];
    let slot = entry.slot.take().expect("a slot is removed once");
    if then_may_come && matches!(slot.state, SlotState::Waiting) {
      entry.awaiting_then = slot.env;
    } else {
      self.free.push(handle.index);
    }
    STATES_FREED.fetch_add(1, Ordering::Relaxed);
    slot
  }

  /// The `then` job of a slot freed before it ran has come: nothing carries `handle` any more,
  /// so its index can be reused. `true` when `handle` named such a slot.
  pub(super) fn retire(&mut self, handle: Handle, env: sys::napi_env) -> bool {
    let Some(entry) = self.entries.get_mut(handle.index as usize) else {
      return false;
    };
    if entry.generation != handle.generation
      || entry.slot.is_some()
      || entry.awaiting_then.is_null()
      || entry.awaiting_then != env
    {
      return false;
    }
    entry.awaiting_then = ptr::null_mut();
    self.free.push(handle.index);
    true
  }

  /// `env` is torn down: its queued `then` jobs never run, so the indexes they reserved are free.
  #[cfg(all(
    not(feature = "noop"),
    any(feature = "napi3", not(target_family = "wasm"))
  ))]
  fn retire_env(&mut self, env: sys::napi_env) {
    for (index, entry) in self.entries.iter_mut().enumerate() {
      if entry.slot.is_none() && !entry.awaiting_then.is_null() && entry.awaiting_then == env {
        entry.awaiting_then = ptr::null_mut();
        self.free.push(index as u32);
      }
    }
  }

  /// Gives the memory of a large table back once no slot is in use. Kept apart from
  /// [`Self::remove`], so a sweep can remove while it walks the table.
  fn shrink_if_idle(&mut self) {
    if self.free.len() == self.entries.len() && self.entries.capacity() > RETAINED_SLOTS {
      self.entries = Vec::new();
      self.free = Vec::new();
    }
  }
}

thread_local! {
  // A slot is only touched on its env's JavaScript thread: the task is created, completed and
  // dropped there, and `then` is called there. One thread can host several envs (a reload, a
  // hardlinked copy), so every lookup also matches the env. The borrow is never held across a
  // call that can run JavaScript, which could create or settle another task.
  static SLOTS: RefCell<Slots> = RefCell::new(Slots::default());
}

pub(super) fn with_slots<R>(f: impl FnOnce(&mut Slots) -> R) -> Option<R> {
  SLOTS
    .try_with(|slots| {
      slots.try_borrow_mut().ok().map(|mut slots| {
        let result = f(&mut slots);
        slots.shrink_if_idle();
        result
      })
    })
    .ok()
    .flatten()
}

/// Env-teardown sweep, called from the env's registration cleanup: frees the kept outcomes of
/// tasks whose `then` never came, and every [`DetachedPromise`] slot of the env, settled or not.
/// Nothing can call `then` for this env any more, and a `JsDeferred` settle that still comes
/// finds no slot. Slots still owned by a task are left to it: its completion callback runs
/// before the env is freed.
#[cfg(all(
  not(feature = "noop"),
  any(feature = "napi3", not(target_family = "wasm"))
))]
pub(crate) fn release_env_promise_states(env: sys::napi_env) {
  let references = with_slots(|slots| {
    let mut references = Vec::new();
    for index in 0..slots.entries.len() {
      let entry = &slots.entries[index];
      let Some(slot) = entry.slot.as_ref() else {
        continue;
      };
      if slot.env != env || slot.owned {
        continue;
      }
      let handle = Handle {
        index: index as u32,
        generation: entry.generation,
      };
      // No `then` job of this env runs any more.
      let slot = slots.remove(handle, false);
      if !slot.extra.is_null() {
        references.push(slot.extra);
      }
      match slot.state {
        SlotState::Kept { holder, .. } => references.push(holder),
        // Only a detached promise gets here with its resolving functions: its settle never came
        // back to this env.
        SlotState::Resolvers { resolve, reject } => {
          references.push(resolve);
          references.push(reject);
          RESOLVERS_RELEASED.fetch_add(1, Ordering::Relaxed);
        }
        SlotState::Waiting => {}
      }
    }
    slots.retire_env(env);
    references
  })
  .unwrap_or_default();
  // No `NAPI_PREAMBLE`: legal while the env refuses JavaScript.
  for reference in references {
    unsafe { sys::napi_delete_reference(env, reference) };
  }
}

/// The index rule of the slot table: an index is not reused while a queued `then` job can still
/// carry its handle.
#[cfg(test)]
mod tests {
  use super::*;

  const ENV: usize = 0x1000;
  const OTHER_ENV: usize = 0x2000;

  fn waiting(env: usize) -> Slot {
    Slot {
      env: env as sys::napi_env,
      owned: false,
      state: SlotState::Waiting,
      extra: ptr::null_mut(),
    }
  }

  /// 2^20 slots made and freed before any `then` job ran wrap the generation counter. The job of
  /// the first one must not find the slot made after the wrap, which has its generation.
  #[test]
  fn a_stale_then_job_never_names_a_slot_made_after_the_generation_wrap() {
    let env = ENV as sys::napi_env;
    let mut slots = Slots::default();
    let first = slots.insert(waiting(ENV));
    slots.remove(first, true);
    for _ in 0..GENERATION_MASK {
      let handle = slots.insert(waiting(ENV));
      slots.remove(handle, true);
    }
    let after_wrap = slots.insert(waiting(ENV));
    assert_eq!(after_wrap.generation, first.generation);
    assert_ne!(after_wrap.index, first.index);
    assert!(slots.get_mut(first, env).is_none());
    assert!(slots.get_mut(after_wrap, env).is_some());

    // The job of `first` comes: it finds no slot, and only now is its index free.
    assert!(slots.retire(first, env));
    assert!(!slots.retire(first, env));
    let reuse = slots.insert(waiting(ENV));
    assert_eq!(reuse.index, first.index);
    assert_ne!(reuse.generation, first.generation);
  }

  /// No job was queued (the promise was never made), or the job already ran: the index is free at
  /// once.
  #[test]
  fn a_slot_no_then_job_can_name_frees_its_index_at_once() {
    let env = ENV as sys::napi_env;
    let mut slots = Slots::default();
    let never_queued = slots.insert(waiting(ENV));
    slots.remove(never_queued, false);
    let second = slots.insert(waiting(ENV));
    assert_eq!(second.index, never_queued.index);

    // `then` ran: the slot has the resolving functions.
    slots.get_mut(second, env).unwrap().state = SlotState::Resolvers {
      resolve: ptr::null_mut(),
      reject: ptr::null_mut(),
    };
    slots.remove(second, true);
    assert!(!slots.retire(second, env));
    let third = slots.insert(waiting(ENV));
    assert_eq!(third.index, second.index);
  }

  /// A job of another env, or with another generation, does not free a reserved index.
  #[test]
  fn only_the_job_of_the_freed_slot_frees_its_index() {
    let mut slots = Slots::default();
    let handle = slots.insert(waiting(ENV));
    slots.remove(handle, true);
    assert!(!slots.retire(handle, OTHER_ENV as sys::napi_env));
    let forged = Handle {
      index: handle.index,
      generation: handle.generation + 1,
    };
    assert!(!slots.retire(forged, ENV as sys::napi_env));
    let other = slots.insert(waiting(ENV));
    assert_ne!(other.index, handle.index);
    assert!(slots.retire(handle, ENV as sys::napi_env));
  }

  /// Env teardown frees the indexes its queued jobs reserved, and no other env's.
  #[cfg(all(
    not(feature = "noop"),
    any(feature = "napi3", not(target_family = "wasm"))
  ))]
  #[test]
  fn env_teardown_frees_the_indexes_its_jobs_reserved() {
    let mut slots = Slots::default();
    let mine = slots.insert(waiting(ENV));
    let theirs = slots.insert(waiting(OTHER_ENV));
    slots.remove(mine, true);
    slots.remove(theirs, true);
    slots.retire_env(ENV as sys::napi_env);
    assert_eq!(slots.free, vec![mine.index]);
    assert!(slots.retire(theirs, OTHER_ENV as sys::napi_env));
    assert_eq!(slots.free.len(), slots.entries.len());
  }
}
