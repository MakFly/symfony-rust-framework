//! Stopwatch: named, categorized timings grouped in sections (US-11.5, DEV-SFR-79).
//!
//! The Symfony equivalent is the Stopwatch component, and the API follows it:
//!
//! - [`Stopwatch::start`], [`Stopwatch::lap`] and [`Stopwatch::stop`] drive
//!   a [`StopwatchEvent`]: each start/stop pair records a [`StopwatchPeriod`],
//!   and the event's duration is the sum of its periods (a period still
//!   running counts up to now). The category defaults to `"default"`.
//! - [`Stopwatch::open_section`] and [`Stopwatch::stop_section`] group the
//!   events started in between under an id, read back with
//!   [`Stopwatch::section_events`]. As in Symfony, a new section is opened
//!   without an id and named when stopped; `open_section(Some(id))` only
//!   reopens a section already stopped under `id` at the current level. Each
//!   section records a `__section__` event (category `"default"`) that spans
//!   it, and its parent records a `__section__.child` event (category
//!   `"section"`) for the same span.
//! - Events of a section measure time from the moment the section opened;
//!   events started outside any section measure from their first start.
//! - Misuse returns a [`StopwatchError`] where Symfony throws a
//!   `LogicException`, with the same messages.
//!
//! Time is read only through the [`Clock`] given to [`Stopwatch::new`]: with
//! `symfony_clock::MockClock`, durations are exact and tests never wait.
//! Times are [`Duration`]s at the clock's precision, so Symfony's
//! `morePrecision` flag (millisecond rounding) has no equivalent. A clock
//! moved backward gives zero, never a negative time.
//!
//! Left out: PHP's memory figures (`getMemory`, `getPeakMemory`), which have
//! no equivalent in Rust (there is no per-process allocator counter to read).
//!
//! Every method takes `&self`: a [`Stopwatch`] is `Send + Sync` and can be
//! shared behind an `Arc` by concurrent tasks. A [`StopwatchEvent`] is a
//! cheap handle to the live event, like the object Symfony returns.
//!
//! The crate exports [`Stopwatch`] to the container: a shared service built
//! from the container's `Arc<dyn Clock>`, so a test's `MockClock` override
//! reaches it. Applications get it as `Arc<Stopwatch>` through the
//! `symfony` facade (feature `stopwatch`).
//!
//! PHP serves one request per process: Symfony keeps one stack of open
//! sections, which belongs to the running request, and `kernel.reset`
//! clears the stopwatch between requests. Here one stopwatch serves
//! concurrent requests, so the open sections belong to a request scope
//! ([`Stopwatch::open_scope`]): the HTTP kernel runs each request in one,
//! so the section a request opens is never the current section of another,
//! and closes it once the request is over (after `kernel.terminate`),
//! which removes the request's sections, as `kernel.reset` does.
//! [`StopwatchScope::close`] returns them first, for a profiler. A task
//! spawned with `tokio::spawn` runs outside the scope of the request that
//! spawned it: its events go to the stopwatch's root section and stay
//! there. PHP has no such tasks, so Symfony has no equivalent.

use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime};

use symfony_clock::Clock;
use symfony_container::service;

/// Name of the event that spans a section, recorded inside it.
pub const SECTION_EVENT: &str = "__section__";

/// Name of the event that spans a child section, recorded in its parent.
pub const SECTION_CHILD_EVENT: &str = "__section__.child";

/// Category given to an event started without one.
pub const DEFAULT_CATEGORY: &str = "default";

/// Misuse of the stopwatch. Symfony throws a `LogicException` for each.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum StopwatchError {
    /// `stop` or `lap` on a name never started in the current section.
    #[error("Event \"{0}\" is not started.")]
    EventNotStarted(String),
    /// `get_event` on a name never started in the current section.
    #[error("Event \"{0}\" is not known.")]
    EventNotKnown(String),
    /// `stop` on an event that has no running period.
    #[error("stop() called but start() has not been called before.")]
    StopWithoutStart,
    /// `open_section(Some(id))` with no stopped section `id` at this level.
    #[error("The section \"{0}\" has been started at an other level and cannot be opened.")]
    SectionAtOtherLevel(String),
    /// `stop_section` with no open section.
    #[error("There is no started section to stop.")]
    NoStartedSection,
}

/// One start/stop pair of an event, as offsets from the event's origin.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StopwatchPeriod {
    start: Duration,
    end: Duration,
}

impl StopwatchPeriod {
    /// When the period started, from the event's origin.
    pub fn start_time(&self) -> Duration {
        self.start
    }

    /// When the period ended, from the event's origin.
    pub fn end_time(&self) -> Duration {
        self.end
    }

    /// How long the period lasted.
    pub fn duration(&self) -> Duration {
        self.end.saturating_sub(self.start)
    }
}

#[derive(Debug, Default)]
struct EventState {
    started: Vec<Duration>,
    periods: Vec<StopwatchPeriod>,
}

/// A named, categorized timing. Clones share the same live event.
#[derive(Clone)]
pub struct StopwatchEvent {
    name: Arc<str>,
    category: Arc<str>,
    origin: SystemTime,
    clock: Arc<dyn Clock>,
    state: Arc<Mutex<EventState>>,
}

impl StopwatchEvent {
    fn new(clock: Arc<dyn Clock>, origin: SystemTime, name: &str, category: &str) -> Self {
        Self {
            name: name.into(),
            category: category.into(),
            origin,
            clock,
            state: Arc::default(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, EventState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn now(&self) -> Duration {
        self.clock
            .now()
            .duration_since(self.origin)
            .unwrap_or_default()
    }

    /// The event's name.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The event's category, `"default"` when started without one.
    pub fn category(&self) -> &str {
        &self.category
    }

    /// The time every offset of this event is measured from.
    pub fn origin(&self) -> SystemTime {
        self.origin
    }

    /// Starts a new period. Periods nest: each `stop` ends the latest one.
    pub fn start(&self) -> &Self {
        let now = self.now();
        self.lock().started.push(now);
        self
    }

    /// Ends the latest running period.
    pub fn stop(&self) -> Result<&Self, StopwatchError> {
        let now = self.now();
        let mut state = self.lock();
        let start = state
            .started
            .pop()
            .ok_or(StopwatchError::StopWithoutStart)?;
        state.periods.push(StopwatchPeriod { start, end: now });
        Ok(self)
    }

    /// Ends the latest running period and starts a new one.
    pub fn lap(&self) -> Result<&Self, StopwatchError> {
        Ok(self.stop()?.start())
    }

    /// Whether a period is running.
    pub fn is_started(&self) -> bool {
        !self.lock().started.is_empty()
    }

    /// Ends every running period.
    pub fn ensure_stopped(&self) {
        while self.stop().is_ok() {}
    }

    /// The recorded periods, in the order they ended.
    pub fn periods(&self) -> Vec<StopwatchPeriod> {
        self.lock().periods.clone()
    }

    /// Start of the first period, else of the first running one, else zero.
    pub fn start_time(&self) -> Duration {
        let state = self.lock();
        state
            .periods
            .first()
            .map(|period| period.start)
            .or_else(|| state.started.first().copied())
            .unwrap_or_default()
    }

    /// End of the last period, zero when none ended.
    pub fn end_time(&self) -> Duration {
        self.lock()
            .periods
            .last()
            .map(|period| period.end)
            .unwrap_or_default()
    }

    /// Sum of the periods; a running period counts up to now.
    pub fn duration(&self) -> Duration {
        let now = self.now();
        let state = self.lock();
        let ended: Duration = state.periods.iter().map(StopwatchPeriod::duration).sum();
        let running: Duration = state
            .started
            .iter()
            .map(|start| now.saturating_sub(*start))
            .sum();
        ended + running
    }
}

impl fmt::Debug for StopwatchEvent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let state = self.lock();
        f.debug_struct("StopwatchEvent")
            .field("name", &self.name)
            .field("category", &self.category)
            .field("origin", &self.origin)
            .field("started", &state.started)
            .field("periods", &state.periods)
            .finish()
    }
}

/// `category/name: N ms`, Symfony's format without the memory figure.
impl fmt::Display for StopwatchEvent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let millis = self.duration().as_millis();
        write!(f, "{}/{}: {millis} ms", self.category, self.name)
    }
}

#[derive(Debug)]
struct Section {
    /// `None` for the root: its events measure from their own first start.
    origin: Option<SystemTime>,
    id: Option<String>,
    children: Vec<usize>,
    events: Vec<StopwatchEvent>,
}

impl Section {
    fn new(origin: Option<SystemTime>) -> Self {
        Self {
            origin,
            id: None,
            children: Vec::new(),
            events: Vec::new(),
        }
    }

    fn event(&self, name: &str) -> Option<&StopwatchEvent> {
        self.events.iter().find(|event| event.name() == name)
    }
}

#[derive(Debug)]
struct State {
    /// The sections, by index; [`ROOT`] is the root outside any scope, and
    /// each [`StopwatchScope`] has a root of its own.
    sections: HashMap<usize, Section>,
    /// The index the next section gets.
    next: usize,
    /// Open sections outside any scope, root first.
    active: Vec<usize>,
    /// Stopped sections: the root of their scope ([`ROOT`] outside any
    /// scope), their id, unique within that scope only, and their index;
    /// in the order they were first stopped.
    stopped: Vec<(usize, String, usize)>,
}

/// Index of the root section.
const ROOT: usize = 0;

/// The open sections of one stack, root first.
type Stack = Vec<usize>;

/// The current section: the last one opened. A stack is never empty
/// (`stop_section` keeps its root); the fallback keeps that out of panics.
fn current(stack: &Stack) -> usize {
    stack.last().copied().unwrap_or(ROOT)
}

/// The root of the scope a stack belongs to.
fn scope_root(stack: &Stack) -> usize {
    stack.first().copied().unwrap_or(ROOT)
}

impl Default for State {
    fn default() -> Self {
        Self {
            sections: HashMap::from([(ROOT, Section::new(None))]),
            next: ROOT + 1,
            active: vec![ROOT],
            stopped: Vec::new(),
        }
    }
}

impl State {
    fn insert(&mut self, section: Section) -> usize {
        let index = self.next;
        self.next += 1;
        self.sections.insert(index, section);
        index
    }

    /// Removes `root` and the sections under it; returns the ones that were
    /// stopped, with their events, in the order they were first stopped.
    fn remove(&mut self, root: usize) -> Vec<(String, Vec<StopwatchEvent>)> {
        let mut removed = HashMap::new();
        let mut pending = vec![root];
        while let Some(index) = pending.pop() {
            if let Some(section) = self.sections.remove(&index) {
                pending.extend(section.children);
                removed.insert(index, section.events);
            }
        }
        let (gone, kept) = std::mem::take(&mut self.stopped)
            .into_iter()
            .partition::<Vec<_>, _>(|(_, _, index)| removed.contains_key(index));
        self.stopped = kept;
        gone.into_iter()
            .filter_map(|(_, id, index)| Some((id, removed.remove(&index)?)))
            .collect()
    }

    fn start(
        &mut self,
        stack: &Stack,
        clock: &Arc<dyn Clock>,
        name: &str,
        category: &str,
    ) -> StopwatchEvent {
        let event = match self.sections.get_mut(&current(stack)) {
            Some(section) => match section.event(name) {
                Some(event) => event.clone(),
                None => {
                    let origin = section.origin.unwrap_or_else(|| clock.now());
                    let event = StopwatchEvent::new(clock.clone(), origin, name, category);
                    section.events.push(event.clone());
                    event
                }
            },
            // Unreachable while scopes are borrowed by what runs in them;
            // the event is then timed but recorded nowhere.
            None => StopwatchEvent::new(clock.clone(), clock.now(), name, category),
        };
        event.start();
        event
    }

    /// The event `name` of the current section.
    fn event(&self, stack: &Stack, name: &str) -> Option<&StopwatchEvent> {
        self.sections.get(&current(stack))?.event(name)
    }

    fn stop(&self, stack: &Stack, name: &str) -> Result<StopwatchEvent, StopwatchError> {
        let event = self
            .event(stack, name)
            .ok_or_else(|| StopwatchError::EventNotStarted(name.to_owned()))?;
        event.stop()?;
        Ok(event.clone())
    }
}

tokio::task_local! {
    /// The section stacks of the stopwatches scoped around the running task,
    /// by stopwatch id.
    static SCOPES: Vec<(Id, Arc<Mutex<Stack>>)>;
}

/// A [`Stopwatch`]'s key in [`SCOPES`], unique in the process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Id(u64);

impl Default for Id {
    fn default() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        Self(NEXT.fetch_add(1, Ordering::Relaxed))
    }
}

/// Times named events, grouped in sections. See the crate documentation.
#[service]
pub struct Stopwatch {
    clock: Arc<dyn Clock>,
    #[autowire(default)]
    id: Id,
    #[autowire(default)]
    state: Mutex<State>,
}

impl Stopwatch {
    /// A stopwatch that reads the time from `clock`.
    pub fn new(clock: Arc<dyn Clock>) -> Self {
        Self {
            clock,
            id: Id::default(),
            state: Mutex::default(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Runs `f` on the state and the open sections of the running scope,
    /// else the ones outside any scope.
    fn with_stack<R>(&self, f: impl FnOnce(&mut State, &mut Stack) -> R) -> R {
        let mut state = self.lock();
        let scoped = SCOPES
            .try_with(|scopes| {
                scopes
                    .iter()
                    .find(|(id, _)| *id == self.id)
                    .map(|(_, stack)| Arc::clone(stack))
            })
            .ok()
            .flatten();
        match scoped {
            Some(stack) => f(
                &mut state,
                &mut stack.lock().unwrap_or_else(|e| e.into_inner()),
            ),
            None => {
                let mut stack = std::mem::take(&mut state.active);
                let result = f(&mut state, &mut stack);
                state.active = stack;
                result
            }
        }
    }

    /// Opens a scope: a root section and a stack of open sections of its
    /// own. Code run with [`StopwatchScope::run`] starts from that root, and
    /// the sections it opens are never the current section of code outside
    /// the scope. Closing the scope ([`StopwatchScope::close`], or dropping
    /// it) removes its sections and their events from the stopwatch.
    pub fn open_scope(self: &Arc<Self>) -> StopwatchScope {
        let root = self.lock().insert(Section::new(None));
        StopwatchScope {
            stopwatch: Arc::clone(self),
            root,
            stack: Arc::new(Mutex::new(vec![root])),
            closed: false,
        }
    }

    /// The ids of the stopped sections of the current scope (outside any
    /// scope, the ones stopped outside any scope), in the order they were
    /// first stopped (Symfony's `getSections`).
    pub fn sections(&self) -> Vec<String> {
        self.with_stack(|state, stack| {
            let root = scope_root(stack);
            state
                .stopped
                .iter()
                .filter(|(scope, _, _)| *scope == root)
                .map(|(_, id, _)| id.clone())
                .collect()
        })
    }

    /// Whether it holds no section but its own root, and no event: a
    /// stopwatch as new, or after Symfony's `reset`.
    pub fn is_empty(&self) -> bool {
        let state = self.lock();
        state.sections.len() == 1
            && state.stopped.is_empty()
            && state
                .sections
                .get(&ROOT)
                .is_some_and(|root| root.events.is_empty())
    }

    /// Starts a period of `name` in the current section, creating the event
    /// on first use. `category` is kept from the first start; `None` means
    /// `"default"`.
    pub fn start<'a>(&self, name: &str, category: impl Into<Option<&'a str>>) -> StopwatchEvent {
        let category = category.into().unwrap_or(DEFAULT_CATEGORY);
        self.with_stack(|state, stack| state.start(stack, &self.clock, name, category))
    }

    /// Whether `name` has a running period in the current section.
    pub fn is_started(&self, name: &str) -> bool {
        self.with_stack(|state, stack| {
            state
                .event(stack, name)
                .is_some_and(StopwatchEvent::is_started)
        })
    }

    /// Ends the latest running period of `name` in the current section.
    pub fn stop(&self, name: &str) -> Result<StopwatchEvent, StopwatchError> {
        self.with_stack(|state, stack| state.stop(stack, name))
    }

    /// Ends the latest running period of `name` and starts a new one.
    pub fn lap(&self, name: &str) -> Result<StopwatchEvent, StopwatchError> {
        let event = self.stop(name)?;
        event.start();
        Ok(event)
    }

    /// The event `name` of the current section.
    pub fn get_event(&self, name: &str) -> Result<StopwatchEvent, StopwatchError> {
        self.with_stack(|state, stack| {
            state
                .event(stack, name)
                .cloned()
                .ok_or_else(|| StopwatchError::EventNotKnown(name.to_owned()))
        })
    }

    /// Opens a child of the current section. `None` opens a new one, named
    /// by [`Stopwatch::stop_section`]; `Some(id)` reopens the child stopped
    /// under `id`, and its events go on where they were.
    pub fn open_section(&self, id: Option<&str>) -> Result<(), StopwatchError> {
        self.with_stack(|state, stack| {
            let parent = current(stack);
            let existing = match id {
                Some(id) => Some(
                    state
                        .sections
                        .get(&parent)
                        .into_iter()
                        .flat_map(|parent| parent.children.iter().copied())
                        .find(|child| {
                            state.sections.get(child).and_then(|c| c.id.as_deref()) == Some(id)
                        })
                        .ok_or_else(|| StopwatchError::SectionAtOtherLevel(id.to_owned()))?,
                ),
                None => None,
            };
            state.start(stack, &self.clock, SECTION_CHILD_EVENT, "section");
            let child = existing.unwrap_or_else(|| {
                let child = state.insert(Section::new(Some(self.clock.now())));
                if let Some(parent) = state.sections.get_mut(&parent) {
                    parent.children.push(child);
                }
                child
            });
            stack.push(child);
            state.start(stack, &self.clock, SECTION_EVENT, DEFAULT_CATEGORY);
            Ok(())
        })
    }

    /// Stops the current section and names it `id`.
    pub fn stop_section(&self, id: &str) -> Result<(), StopwatchError> {
        self.with_stack(|state, stack| {
            if stack.len() == 1 {
                return Err(StopwatchError::NoStartedSection);
            }
            state.stop(stack, SECTION_EVENT)?;
            let Some(section) = stack.pop() else {
                return Err(StopwatchError::NoStartedSection);
            };
            if let Some(stopped) = state.sections.get_mut(&section) {
                stopped.id = Some(id.to_owned());
            }
            let root = scope_root(stack);
            let entry = state
                .stopped
                .iter_mut()
                .find(|(scope, stopped, _)| *scope == root && stopped == id);
            match entry {
                Some(entry) => entry.2 = section,
                None => state.stopped.push((root, id.to_owned(), section)),
            }
            state.stop(stack, SECTION_CHILD_EVENT)?;
            Ok(())
        })
    }

    /// The events of the section stopped under `id` in the current scope
    /// (an id is unique within its scope only, as in Symfony, where one
    /// request owns the stopwatch), in start order; empty when there is
    /// none.
    pub fn section_events(&self, id: &str) -> Vec<StopwatchEvent> {
        self.with_stack(|state, stack| {
            let root = scope_root(stack);
            state
                .stopped
                .iter()
                .find(|(scope, stopped, _)| *scope == root && stopped == id)
                .and_then(|(_, _, section)| state.sections.get(section))
                .map(|section| section.events.clone())
                .unwrap_or_default()
        })
    }
}

/// The sections of one request, as Symfony's stopwatch between two
/// `kernel.reset`: see [`Stopwatch::open_scope`].
pub struct StopwatchScope {
    stopwatch: Arc<Stopwatch>,
    root: usize,
    stack: Arc<Mutex<Stack>>,
    closed: bool,
}

impl StopwatchScope {
    /// Runs `future` in this scope. The returned future borrows the scope,
    /// so the scope cannot be closed or dropped before it completes. Tasks
    /// it spawns (`tokio::spawn`) run outside it: their events go to the
    /// stopwatch's own root section, where nothing removes them. PHP has no
    /// such tasks, so Symfony has no equivalent.
    pub fn run<F: Future>(&self, future: F) -> impl Future<Output = F::Output> + use<'_, F> {
        let id = self.stopwatch.id;
        let mut scopes = SCOPES.try_with(Clone::clone).unwrap_or_default();
        scopes.retain(|(scoped, _)| *scoped != id);
        scopes.push((id, Arc::clone(&self.stack)));
        async move {
            // Ties the future to the scope's lifetime.
            let _scope = self;
            SCOPES.scope(scopes, future).await
        }
    }

    /// Removes the scope's sections and events from the stopwatch and
    /// returns its stopped sections, by id, with their events: what a
    /// profiler collects at the end of a request.
    pub fn close(mut self) -> Vec<(String, Vec<StopwatchEvent>)> {
        self.closed = true;
        self.stopwatch.lock().remove(self.root)
    }
}

impl Drop for StopwatchScope {
    fn drop(&mut self) {
        if !self.closed {
            self.stopwatch.lock().remove(self.root);
        }
    }
}

impl fmt::Debug for StopwatchScope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StopwatchScope")
            .field("root", &self.root)
            .finish_non_exhaustive()
    }
}

impl fmt::Debug for Stopwatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Stopwatch")
            .field("state", &*self.lock())
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn closing_a_scope_frees_every_section_it_opened() {
        let clock: Arc<dyn Clock> = Arc::new(symfony_clock::NativeClock);
        let stopwatch = Arc::new(Stopwatch::new(clock));
        for _ in 0..3 {
            let scope = stopwatch.open_scope();
            scope
                .run(async {
                    // A stopped section with a child, and one left open.
                    stopwatch.open_section(None).unwrap();
                    stopwatch.open_section(None).unwrap();
                    stopwatch.stop_section("inner").unwrap();
                    stopwatch.stop_section("outer").unwrap();
                    stopwatch.open_section(None).unwrap();
                })
                .await;
            assert_eq!(scope.close().len(), 2);
        }
        let state = stopwatch.lock();
        assert_eq!(state.sections.keys().copied().collect::<Vec<_>>(), [ROOT]);
        assert!(state.stopped.is_empty());
        assert!(state.sections[&ROOT].events.is_empty());
    }
}
