//! Controllable clock (US-10.3, DEV-SFR-59).
//!
//! The Symfony equivalent is the Clock component. The framework reads the
//! current time only through a [`Clock`], never through `SystemTime::now`,
//! so a test can swap the clock and control time:
//!
//! - [`NativeClock`]: the system clock. [`Clock::sleep`] is a Tokio timer:
//!   it yields the worker while it waits, and dropping it stops the wait.
//! - [`MockClock`]: a clock frozen at a given time. [`Clock::sleep`] and
//!   [`MockClock::modify`] move it forward at once, without waiting.
//!
//! Time is a `std::time::SystemTime`, in UTC; no date crate is involved.
//!
//! The crate exports its services to the container (DEV-SFR-78, US-1.0):
//! [`NativeClock`] is a service and the implementation an `Arc<dyn Clock>`
//! field receives. A test replaces it with a [`MockClock`] through the
//! container's overrides.

use std::future::Future;
use std::pin::Pin;
use std::sync::Mutex;
use std::time::{Duration, SystemTime};

use symfony_container::{as_alias, service};

/// Source of the current time.
pub trait Clock: Send + Sync {
    /// The current time.
    fn now(&self) -> SystemTime;

    /// Waits for `duration`, as seen by this clock. Needs a Tokio runtime.
    fn sleep(&self, duration: Duration) -> Pin<Box<dyn Future<Output = ()> + Send + '_>>;
}

/// The system clock.
#[service]
#[derive(Debug, Clone, Copy, Default)]
pub struct NativeClock;

#[as_alias]
impl Clock for NativeClock {
    fn now(&self) -> SystemTime {
        SystemTime::now()
    }

    fn sleep(&self, duration: Duration) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        Box::pin(tokio::time::sleep(duration))
    }
}

/// A clock that only moves when told to, for tests.
#[derive(Debug)]
pub struct MockClock {
    now: Mutex<SystemTime>,
}

/// A change applied by [`MockClock::modify`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Modify {
    /// Moves the clock forward, like Symfony's `modify('+1 day')`.
    Add(Duration),
    /// Moves the clock backward, like Symfony's `modify('-1 day')`.
    Sub(Duration),
}

impl MockClock {
    /// A clock frozen at `now`.
    pub fn new(now: SystemTime) -> Self {
        Self {
            now: Mutex::new(now),
        }
    }

    /// Moves the clock by `change`, at once.
    pub fn modify(&self, change: Modify) {
        let mut now = self.now.lock().unwrap_or_else(|e| e.into_inner());
        *now = match change {
            Modify::Add(duration) => *now + duration,
            Modify::Sub(duration) => *now - duration,
        };
    }
}

impl Clock for MockClock {
    fn now(&self) -> SystemTime {
        *self.now.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Moves the clock forward by `duration` on the first poll, and is then
    /// ready. A future dropped unpolled leaves the time unchanged.
    fn sleep(&self, duration: Duration) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        Box::pin(async move { self.modify(Modify::Add(duration)) })
    }
}
