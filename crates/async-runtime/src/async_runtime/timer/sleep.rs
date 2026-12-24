use super::*;

/// Process-global id source for [`Sleep`] futures (both drivers).
static NEXT_TIMER_ID: AtomicU64 = AtomicU64::new(0);

/// Timer future returned by [`sleep_until`]. Resolves at/after its deadline
/// (or early on runtime shutdown drain-fire). Dropping it cancels the
/// underlying registration -- the `tokio::select!` losing-arm semantics the
/// watch coordinator's debounce loop relies on.
pub struct Sleep {
  deadline: Instant,
  pub(in crate::async_runtime) inner: SleepInner,
}

pub(in crate::async_runtime) enum SleepInner {
  #[cfg(napi_runtime_os_threads)]
  Heap(HeapSleep),
  Host(HostSleep),
}

#[cfg(napi_runtime_os_threads)]
pub(in crate::async_runtime) struct HeapSleep {
  id: TimerId,
  executor: Weak<MultiThreadExecutor>,
  fired: Arc<AtomicBool>,
  registered: bool,
}

pub(in crate::async_runtime) struct HostSleep {
  id: TimerId,
  /// Selection source, NOT a pinned driver: each poll snapshots every LIVE
  /// registrant. Arming redundant host timers prevents a live but starved
  /// environment from owning the sleep's only wake source.
  drivers: Arc<TimerDriverRegistry>,
  /// Drivers this sleep last armed on. The first responsive fire wakes the
  /// sleep; completion cancels every losing arm, including pre-delivery arms
  /// whose binding relay retains a cancellation tombstone.
  pub(in crate::async_runtime) armed: FxHashMap<TimerDriverId, Arc<dyn TimerDriver>>,
  /// The executor's registry, held so the FIRST poll can arm the wake-token
  /// at the same moment `driver.register` arms the host timer.
  registry: Arc<HostTimerRegistry>,
  fired: Arc<AtomicBool>,
  /// Stable, coalescing signal used by [`TimerDriverRegistry::register`] to
  /// request a re-poll without retaining or invoking a task waker under the
  /// driver-registry locks.
  repoll: Arc<HostTimerRepoll>,
  /// Retires this sleep's wake-token in the executor's registry exactly once
  /// (created at first poll alongside the host registration, taken on
  /// completion, dropped with the Sleep on cancellation). `None` before the
  /// first poll: an unpolled Sleep holds no wake-token.
  pending: Option<HostTimerPendingGuard>,
}

fn cancel_host_timer_driver(id: TimerId, driver: Arc<dyn TimerDriver>) {
  let _ = catch_unwind_contained(|| driver.cancel(id));
  let _ = catch_unwind_contained(|| drop(driver));
}

fn cancel_host_timer_drivers(
  id: TimerId,
  armed: &mut FxHashMap<TimerDriverId, Arc<dyn TimerDriver>>,
) {
  for (_, driver) in armed.drain() {
    cancel_host_timer_driver(id, driver);
  }
}

impl Future for Sleep {
  type Output = ();

  fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
    let deadline = self.deadline;
    let this = self.get_mut();
    match &mut this.inner {
      #[cfg(napi_runtime_os_threads)]
      SleepInner::Heap(heap) => {
        if heap.fired.load(Ordering::SeqCst) || Instant::now() >= deadline {
          if heap.registered {
            // Wall-clock completion may beat the (busy) timekeeper's fire:
            // retire the registration so it cannot wake spuriously later.
            if let Some(executor) = heap.executor.upgrade() {
              executor.cancel_timer(heap.id);
            }
            heap.registered = false;
          }
          return Poll::Ready(());
        }
        let Some(executor) = heap.executor.upgrade() else {
          heap.fired.store(true, Ordering::SeqCst);
          heap.registered = false;
          return Poll::Ready(());
        };
        executor.register_timer(heap.id, deadline, cx.waker().clone(), &heap.fired);
        heap.registered = true;
        // Registration on a closed (shut-down) heap stores nothing and sets
        // `fired` instead: re-check so this poll resolves rather than parking
        // a closing runtime forever.
        if heap.fired.load(Ordering::SeqCst) {
          heap.registered = false;
          return Poll::Ready(());
        }
        Poll::Pending
      }
      SleepInner::Host(host) => {
        if host.fired.load(Ordering::SeqCst) || Instant::now() >= deadline {
          cancel_host_timer_drivers(host.id, &mut host.armed);
          host.pending.take();
          return Poll::Ready(());
        }
        // Clone both wakers before publishing either one. If the second clone
        // unwinds, destroy the first clone behind its own panic boundary before
        // resuming the original panic, so a hostile RawWaker destructor cannot
        // turn clone failure into a process-aborting double panic.
        let repoll_waker = cx.waker().clone();
        let registry_waker = match catch_unwind(AssertUnwindSafe(|| cx.waker().clone())) {
          Ok(waker) => waker,
          Err(payload) => {
            let _ = catch_unwind_contained(|| drop(repoll_waker));
            resume_unwind(payload);
          }
        };
        host.repoll.register(repoll_waker);
        if !host.registry.register(
          host.id,
          deadline,
          registry_waker,
          &host.fired,
          &host.drivers,
          &host.repoll,
        ) {
          cancel_host_timer_drivers(host.id, &mut host.armed);
          if host.pending.take().is_none() {
            host.repoll.close();
          }
          return Poll::Ready(());
        }
        if host.pending.is_none() {
          // FIRST poll: the registry entry appears at the same moment the
          // host timer is armed below -- and only then. An unpolled Sleep has
          // no host callback behind it, so counting it at creation would
          // wrongly veto the threaded deadline verdict (`has_live_wait`) and
          // mislabel the threadless certain diagnostic as timer-backed. The
          // certain panic itself no longer consults pending timers for its
          // verdict.
          host.drivers.register_pending(host.id, &host.repoll);
          host.pending = Some(HostTimerPendingGuard {
            registry: Arc::clone(&host.registry),
            drivers: Arc::clone(&host.drivers),
            repoll: Arc::clone(&host.repoll),
            id: host.id,
          });
        }
        // Re-select every LIVE driver on every poll. A live but starved
        // environment may accept a TSFN call and then stop servicing its
        // event loop, so no single host may own the only timer arm.
        let current = host.drivers.live();
        assert!(
          !current.as_slice().is_empty(),
          "CurrentThread runtime lost every live timer driver mid-sleep: the host contexts \
           that registered timer drivers (via \
           `napi_async_runtime::register_timer_driver`; the napi adapter registers \
           one per importing env through `registerTimerHost`) have all been torn down, so this \
           `sleep_until` can never be woken."
        );
        // Publish cancellation ownership for the complete live snapshot before
        // invoking any arbitrary callback. An earlier driver may unregister a
        // later one and then unwind; both the Sleep and the contained snapshot
        // must still own that later driver while the original panic propagates.
        // See the implementation notes in this crate's README.
        let missing = current
          .as_slice()
          .iter()
          .filter(|(current_id, _)| !host.armed.contains_key(current_id))
          .count();
        host.armed.reserve(missing);
        for (current_id, current_driver) in current.as_slice() {
          host
            .armed
            .entry(*current_id)
            .or_insert_with(|| Arc::clone(current_driver));
        }
        for (current_id, _) in current.as_slice() {
          let armed_driver = host
            .armed
            .get(current_id)
            .expect("every live timer driver must have cancellation ownership before callbacks");
          armed_driver.register(host.id, deadline, panic_contained_waker(cx.waker().clone()));
        }
        let current_ids = current
          .as_slice()
          .iter()
          .map(|(current_id, _)| *current_id)
          .collect::<FxHashSet<_>>();
        let retired = host
          .armed
          .keys()
          .filter(|armed_id| !current_ids.contains(armed_id))
          .copied()
          .collect::<Vec<_>>();
        for retired in retired {
          let old_driver = host
            .armed
            .remove(&retired)
            .expect("the retired timer driver must remain armed");
          cancel_host_timer_driver(host.id, old_driver);
        }
        Poll::Pending
      }
    }
  }
}

impl Drop for Sleep {
  fn drop(&mut self) {
    match &mut self.inner {
      #[cfg(napi_runtime_os_threads)]
      SleepInner::Heap(heap) => {
        if heap.registered
          && let Some(executor) = heap.executor.upgrade()
        {
          executor.cancel_timer(heap.id);
        }
      }
      SleepInner::Host(host) => {
        // Close directly as an unwind backstop even when first-poll setup
        // failed before `pending` could install its normal cleanup guard.
        host.repoll.close();
        cancel_host_timer_drivers(host.id, &mut host.armed);
        // `pending` (if still held) drops here and retires the wake-token.
      }
    }
  }
}

/// Sleep until `deadline` on the runtime's timer facility. MultiThread uses
/// the executor-owned heap; CurrentThread requires a LIVE host driver
/// registered via [`register_timer_driver`] and otherwise fails LOUD (a
/// missing driver must never become a silent never-firing debounce).
pub fn sleep_until(deadline: Instant) -> Sleep {
  make_sleep(&RUNTIME.backend(), &TIMER_DRIVERS, deadline)
}

/// Flavor dispatch behind [`sleep_until`], parameterized for tests (which
/// build executors and driver registries locally and must not touch the
/// process-global ones).
pub(in crate::async_runtime) fn make_sleep(
  backend: &RuntimeBackend,
  host_drivers: &Arc<TimerDriverRegistry>,
  deadline: Instant,
) -> Sleep {
  let id = next_unique_id(&NEXT_TIMER_ID, "timer id space exhausted");
  match &backend.executor {
    #[cfg(napi_runtime_os_threads)]
    RuntimeExecutor::MultiThread(executor) => Sleep {
      deadline,
      inner: SleepInner::Heap(HeapSleep {
        id,
        executor: Arc::downgrade(executor),
        fired: Arc::new(AtomicBool::new(false)),
        registered: false,
      }),
    },
    RuntimeExecutor::CurrentThread(executor) => {
      // Fail loud at CREATION when no live driver exists (the
      // never-registered case gets its diagnostic at the sleep_until call
      // site, not on some later poll). The driver is NOT pinned here: each
      // poll re-selects every live registrant, so a driver dying while this
      // sleep is in flight is cancelled while the remaining hosts stay armed
      // -- and if every driver dies mid-flight, the poll path has its own loud
      // panic.
      assert!(
        host_drivers.has_live_driver(),
        "CurrentThread runtime has no live timer driver registered: `sleep_until` on the \
         single-thread flavor delegates timers to the host event loop. Install one via \
         `napi_async_runtime::register_timer_driver` (the napi adapter registers \
         a setTimeout-based driver per importing env through `registerTimerHost` at import)."
      );
      // The registry entry is created at FIRST POLL (when `driver.register`
      // arms the host timer), not here: an unpolled Sleep cannot wake anyone
      // -- nothing was handed to the host loop -- so counting it at creation
      // would wrongly veto the threaded deadline verdict and mislabel the
      // threadless certain diagnostic as timer-backed. First-poll accounting
      // has no false-panic side.
      Sleep {
        deadline,
        inner: SleepInner::Host(HostSleep {
          id,
          drivers: Arc::clone(host_drivers),
          armed: FxHashMap::default(),
          registry: Arc::clone(&executor.host_timers),
          fired: Arc::new(AtomicBool::new(false)),
          repoll: Arc::new(HostTimerRepoll::default()),
          pending: None,
        }),
      }
    }
  }
}
