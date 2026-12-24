//! Runtime timer facility: `sleep_until` without a tokio reactor. The runtime
//! flavor selects the driver:
//!
//! * MultiThread: a runtime-owned heap plus one dedicated non-Rayon timekeeper
//!   thread, so timer waits never consume a configured CPU worker. Cooperative
//!   re-entrant `block_on` parks are ALSO bounded by the earliest deadline, so
//!   a parked driver can fire due timers without depending on any particular
//!   inter-thread wake ordering.
//! * CurrentThread: timers are DELEGATED TO THE HOST event loop through an
//!   injected [`TimerDriver`] (the Node binding registers a setTimeout-based
//!   driver at import; wasi-single uses the same path). Without a registered
//!   driver `sleep_until` fails LOUD, never as a silent hang.
//!
//! Interactions with the deadlock detection:
//!
//! * MultiThread: the wall clock is a guaranteed wake source, so a wait on a
//!   pending timer is never a deadlock candidate. It uses a plain
//!   `park_timeout`, NEVER `park_with_deadline`, so a park deadline shorter
//!   than the next timer cannot fire on it. The fire schedules the woken task,
//!   which IS fingerprint progress for every other parked driver. Arming a
//!   timer bumps no counter, so the expiry verdict also re-checks the heap (see
//!   `cooperative_block_on`): a registration that races an already committed
//!   deadline park must veto the panic.
//! * CurrentThread, threadless: a pending HOST timer is NOT a wake token. Its
//!   JS setTimeout relay can only run on the very thread that is parking, so it
//!   can never fire while `block_on` holds that thread. The check panics
//!   regardless; a pending timer merely selects the timer-backed variant of the
//!   diagnostic.
//! * CurrentThread, threaded: the host loop runs concurrently, so a LIVE wait
//!   (deadline still in the future, plus a grace for firing lag) vetoes the
//!   deadline verdict. A timer past that without firing is the
//!   frozen-JS-event-loop signature the detection exists to catch, so it must
//!   NOT suppress the panic.

use super::*;

mod driver;
#[cfg(napi_runtime_os_threads)]
mod heap;
mod host;
mod sleep;

pub use driver::*;
#[cfg(napi_runtime_os_threads)]
pub(super) use heap::*;
pub(super) use host::*;
pub use sleep::*;
