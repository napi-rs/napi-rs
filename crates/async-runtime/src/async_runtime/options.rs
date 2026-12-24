use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuntimeFlavor {
  CurrentThread,
  MultiThread,
}

#[derive(Debug, Clone)]
pub struct RuntimeOptions {
  pub flavor: RuntimeFlavor,
  /// Physical worker count for [`RuntimeFlavor::MultiThread`]; forced to 1 on
  /// [`RuntimeFlavor::CurrentThread`]. Validation clamps it to
  /// `2..=max_async_runtime_worker_threads()`, so MultiThread always has at
  /// least two lanes.
  ///
  /// The scheduler NEVER probes the CPU count on a wasm target, because there
  /// is nothing truthful to probe: `std::thread::available_parallelism()`
  /// answers `Ok(1)` on `wasm32-wasip1-threads`, so the default lands on the
  /// clamped minimum of two. The host has the real number
  /// (`os.availableParallelism()` in Node, `navigator.hardwareConcurrency` in
  /// a browser) and must pass it through [`configure`] or
  /// [`configure_partial`] before the first async call.
  ///
  /// Peak thread count is `worker_threads + 1`: [`sleep_until`] lazily spawns
  /// one non-Rayon timekeeper thread on the first timer registration. Under
  /// `wasm32-wasip1-threads` each of those is a Node Worker, so budget for
  /// `worker_threads + 1` of them, not `worker_threads`.
  pub worker_threads: usize,
  pub max_blocking_tasks: usize,
  pub thread_name_prefix: String,
  /// Deadline-based `block_on` deadlock detection: bounds how long a
  /// runtime-owned park (the CurrentThread `block_on` parker and
  /// MultiThread COOPERATIVE driver parks -- never the foreign/napi
  /// whole-build park) may sleep with ZERO runtime progress before
  /// panicking with the typed [`BlockOnDeadlock`] diagnostic. `None` (the
  /// default) disables deadline detection: a legitimately long park (e.g.
  /// awaiting a slow JS plugin) must never panic a production build. The
  /// runtime itself never reads the environment; the embedder resolves its
  /// own configuration (conventionally a [`PARK_DEADLINE_ENV`]-style
  /// variable) into this field at addon load. The
  /// threadless-wasm CERTAIN deadlock check is independent of this knob and
  /// always on.
  pub park_deadline: Option<Duration>,
  /// MultiThread drainer idle-linger budget (see `MultiThreadExecutor::drain`):
  /// after running the runnable/blocking queues empty a drainer parks on its
  /// own parker for up to this long before returning its thread to rayon, so
  /// a wave landing within the budget resumes it with one targeted wake
  /// instead of a `spawn_fifo` respawn through rayon's idle protocol.
  /// `Duration::ZERO` disables lingering (legacy exit-and-respawn on every
  /// empty queue). Validation clamps the budget to
  /// [`MAX_DRAIN_LINGER_MICROS`]: a linger occupies a pool worker and an
  /// `active_drainers` slot while idle, so an unbounded value would pin
  /// workers indefinitely. As with `park_deadline`, the runtime itself never
  /// reads the environment; the embedder resolves its configuration
  /// (conventionally [`DRAIN_LINGER_ENV`], which the napi adapter's `install`
  /// resolves for hosts that use it) into this field at addon load. Ignored
  /// by the CurrentThread flavor, which has no pool drainers.
  pub drain_linger: Duration,
}

/// A partial update to the runtime options exposed by the binding.
///
/// [`configure_partial`] merges these fields into the latest configured
/// options, validates the merged candidate, and commits it while holding the
/// runtime controller lock. Fields that are not exposed for partial updates,
/// such as `thread_name_prefix` and `park_deadline`, remain unchanged.
#[derive(Debug, Clone, Copy, Default)]
pub struct RuntimeOptionsPatch {
  pub flavor: Option<RuntimeFlavor>,
  pub worker_threads: Option<usize>,
  pub max_blocking_tasks: Option<usize>,
  /// `Some(Duration::ZERO)` disables lingering; other values are clamped to
  /// [`MAX_DRAIN_LINGER_MICROS`] by validation.
  pub drain_linger: Option<Duration>,
}

impl RuntimeOptionsPatch {
  pub(super) fn apply_to(self, options: &mut RuntimeOptions) {
    if let Some(flavor) = self.flavor {
      options.flavor = flavor;
    }
    if let Some(worker_threads) = self.worker_threads {
      options.worker_threads = worker_threads;
    }
    if let Some(max_blocking_tasks) = self.max_blocking_tasks {
      options.max_blocking_tasks = max_blocking_tasks;
    }
    if let Some(drain_linger) = self.drain_linger {
      options.drain_linger = drain_linger;
    }
  }
}

impl Default for RuntimeOptions {
  fn default() -> Self {
    let worker_threads = std::thread::available_parallelism()
      .map_or(1, usize::from)
      .min(MAX_ASYNC_RUNTIME_WORKER_THREADS);
    Self {
      flavor: if cfg!(target_family = "wasm") {
        RuntimeFlavor::CurrentThread
      } else {
        RuntimeFlavor::MultiThread
      },
      worker_threads,
      max_blocking_tasks: worker_threads,
      thread_name_prefix: "napi-async-runtime".to_string(),
      park_deadline: None,
      drain_linger: DEFAULT_DRAIN_LINGER,
    }
  }
}

impl RuntimeOptions {
  pub(super) fn validate(self) -> Result<Self, RuntimeConfigError> {
    #[cfg(not(napi_runtime_os_threads))]
    let rayon_max_threads = None;
    #[cfg(napi_runtime_os_threads)]
    let rayon_max_threads = Some(crate::max_async_runtime_worker_threads());
    self.validate_with_rayon_max_threads(rayon_max_threads)
  }

  pub(super) fn validate_with_rayon_max_threads(
    mut self,
    rayon_max_threads: Option<usize>,
  ) -> Result<Self, RuntimeConfigError> {
    if self.worker_threads == 0 {
      return Err(RuntimeConfigError(
        "worker_threads must be greater than zero".to_string(),
      ));
    }
    if self.max_blocking_tasks == 0 {
      return Err(RuntimeConfigError(
        "max_blocking_tasks must be greater than zero".to_string(),
      ));
    }
    // A lingering drainer occupies a pool worker and an `active_drainers`
    // slot while idle, so an unbounded budget (e.g. an env typo resolving to
    // u64::MAX microseconds) would pin workers indefinitely and wedge every
    // idle-wait. Clamp instead of erroring: like the thread-count clamps
    // below, an out-of-range value is a tuning excess, not a topology error.
    // ZERO passes through unchanged and means "lingering disabled".
    self.drain_linger = self.drain_linger.min(MAX_DRAIN_LINGER);
    if self.flavor == RuntimeFlavor::CurrentThread {
      self.worker_threads = 1;
      self.max_blocking_tasks = 1;
    } else {
      let Some(rayon_max_threads) = rayon_max_threads else {
        return Err(RuntimeConfigError(
          "the multi-thread runtime is unavailable in this threadless WebAssembly build \
           (wasm32-wasip1 / wasm32-unknown-unknown); build for wasm32-wasip1-threads to use it"
            .to_string(),
        ));
      };
      if rayon_max_threads < 2 {
        return Err(RuntimeConfigError(
          "Rayon must support at least two worker threads for the multi-thread runtime".to_string(),
        ));
      }
      // Blocking closures execute on the shared Rayon pool. Keep one execution
      // lane available for runnable futures and timer service even when every
      // admitted blocking job is stalled. MultiThread therefore has a truthful
      // minimum of two physical/configured workers rather than a hidden reserve.
      // Apply both this crate's production ceiling and Rayon's platform cap
      // before deriving the blocking allowance, so a silently reduced physical
      // pool cannot consume that reserved lane.
      self.worker_threads = self
        .worker_threads
        .clamp(2, MAX_ASYNC_RUNTIME_WORKER_THREADS)
        .min(rayon_max_threads);
      let blocking_capacity = self.worker_threads - 1;
      self.max_blocking_tasks = self.max_blocking_tasks.min(blocking_capacity);
    }
    Ok(self)
  }
}

/// Environment variable that arms deadline-based `block_on` deadlock
/// detection: milliseconds a runtime-owned park may sleep with zero runtime
/// progress before panicking (see [`RuntimeOptions::park_deadline`]).
/// Missing, non-numeric or `0` all mean "disabled". The runtime does NOT
/// read this variable itself: the embedding host's env-resolution parses it
/// once at addon load and hands the result to [`configure`] through
/// [`RuntimeOptions::park_deadline`]. The name is the conventional default;
/// hosts may resolve their own variable into the same field.
pub const PARK_DEADLINE_ENV: &str = "NAPI_RUNTIME_PARK_DEADLINE_MS";

/// Environment variable overriding the MultiThread drainer idle-linger budget
/// in MICROSECONDS ([`RuntimeOptions::drain_linger`], consumed by
/// `MultiThreadExecutor::drain`). After a drainer runs the runnable/blocking
/// queues empty it parks on its own [`DriverParker`] (registered with
/// `parked_drivers`) for up to this long before returning its thread to
/// rayon. A wave of work arriving within the budget is resumed by ONE
/// targeted condvar wake instead of a `spawn_fifo` respawn through rayon's
/// idle protocol -- whose per-transition cost (a wake cascade plus 33
/// `sched_yield` rounds and a full steal sweep on EVERY worker that was
/// woken) is what makes system CPU scale with the worker count under
/// wave-shaped loads. `0` disables lingering (legacy exit-and-respawn on
/// every empty queue); values above [`MAX_DRAIN_LINGER_MICROS`] are clamped.
/// A frame's TOTAL lingering residence is additionally capped at
/// [`DRAIN_LINGER_FRAME_FACTOR`] times this budget so periodic sub-budget
/// work cannot pin a rayon worker inside one drain frame forever.
///
/// Like [`PARK_DEADLINE_ENV`], the runtime does NOT read this variable
/// itself: it is resolved once at addon load into
/// [`RuntimeOptions::drain_linger`] -- by the napi adapter's `install` (via
/// `resolve_drain_linger`) for hosts that use it, while hosts owning their
/// own env resolution may resolve their own variable into the same field. A
/// present-but-non-numeric value keeps the host-provided field (which
/// defaults to [`DEFAULT_DRAIN_LINGER_MICROS`]).
pub const DRAIN_LINGER_ENV: &str = "NAPI_RUNTIME_DRAIN_LINGER_US";

/// Default drainer idle-linger budget (µs): [`RuntimeOptions::drain_linger`]'s
/// default, applied when no host configuration or [`DRAIN_LINGER_ENV`]
/// override resolves a different value.
pub const DEFAULT_DRAIN_LINGER_MICROS: u64 = 500;

/// Ceiling on [`RuntimeOptions::drain_linger`] in MICROSECONDS (100ms).
/// Validation (and, defensively, executor construction) clamps the budget
/// here: lingering exists to bridge micro-scale gaps between scheduling
/// waves, and a lingering drainer holds a pool worker plus an
/// `active_drainers` slot while idle, so budgets beyond this bound stop
/// tuning the wave optimization and start pinning workers.
pub const MAX_DRAIN_LINGER_MICROS: u64 = 100_000;

/// [`DEFAULT_DRAIN_LINGER_MICROS`] as a `Duration`.
pub(super) const DEFAULT_DRAIN_LINGER: Duration =
  Duration::from_micros(DEFAULT_DRAIN_LINGER_MICROS);

/// [`MAX_DRAIN_LINGER_MICROS`] as a `Duration`.
pub(super) const MAX_DRAIN_LINGER: Duration = Duration::from_micros(MAX_DRAIN_LINGER_MICROS);

/// Bound on a single drain frame's TOTAL lingering residence, as a multiple
/// of the per-episode idle budget (default 16 x 500us = 8ms). The per-episode
/// deadline alone does NOT bound how long a drain frame occupies its rayon
/// worker: every executed work unit re-arms it, so periodic sub-budget work
/// (e.g. a timer publishing one short task every <500us) would keep the frame
/// resident FOREVER -- and a raw rayon job spawned onto the pool (which only
/// a worker that returned to rayon's scheduler can run) would starve behind
/// it indefinitely. Once cumulative residence past the frame's FIRST idle
/// observation reaches this bound, the drainer exits through the unchanged
/// `finish_draining` path even though more sub-budget work may be arriving;
/// the exit-and-respawn through rayon's queue is exactly the interleaving
/// point that lets pending raw rayon work (par_iter splits, `pool.spawn`
/// jobs) take the worker before the re-armed FIFO drain.
#[cfg(napi_runtime_os_threads)]
pub(super) const DRAIN_LINGER_FRAME_FACTOR: u32 = 16;

/// Ceiling on the frame residence bound so an absurd [`DRAIN_LINGER_ENV`]
/// value cannot arm a deadline beyond the platform's representable range.
#[cfg(napi_runtime_os_threads)]
pub(super) const MAX_DRAIN_LINGER_FRAME_RESIDENCE: Duration = Duration::from_secs(60);
