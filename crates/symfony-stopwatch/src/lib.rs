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

use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime};

use symfony_clock::Clock;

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
    /// Every section ever opened; index 0 is the root.
    sections: Vec<Section>,
    /// Open sections, root first.
    active: Vec<usize>,
    /// Stopped sections by id, in the order they were first stopped.
    stopped: Vec<(String, usize)>,
}

impl State {
    fn new() -> Self {
        Self {
            sections: vec![Section::new(None)],
            active: vec![0],
            stopped: Vec::new(),
        }
    }

    fn current(&self) -> usize {
        *self
            .active
            .last()
            .expect("the root section is always active")
    }

    fn start(&mut self, clock: &Arc<dyn Clock>, name: &str, category: &str) -> StopwatchEvent {
        let current = self.current();
        let section = &mut self.sections[current];
        if section.event(name).is_none() {
            let origin = section.origin.unwrap_or_else(|| clock.now());
            let event = StopwatchEvent::new(clock.clone(), origin, name, category);
            section.events.push(event);
        }
        let event = section.event(name).expect("inserted above").clone();
        event.start();
        event
    }

    fn stop(&self, name: &str) -> Result<StopwatchEvent, StopwatchError> {
        let event = self.sections[self.current()]
            .event(name)
            .ok_or_else(|| StopwatchError::EventNotStarted(name.to_owned()))?;
        event.stop()?;
        Ok(event.clone())
    }
}

/// Times named events, grouped in sections. See the crate documentation.
pub struct Stopwatch {
    clock: Arc<dyn Clock>,
    state: Mutex<State>,
}

impl Stopwatch {
    /// A stopwatch that reads the time from `clock`.
    pub fn new(clock: Arc<dyn Clock>) -> Self {
        Self {
            clock,
            state: Mutex::new(State::new()),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Starts a period of `name` in the current section, creating the event
    /// on first use. `category` is kept from the first start; `None` means
    /// `"default"`.
    pub fn start<'a>(&self, name: &str, category: impl Into<Option<&'a str>>) -> StopwatchEvent {
        let category = category.into().unwrap_or(DEFAULT_CATEGORY);
        self.lock().start(&self.clock, name, category)
    }

    /// Whether `name` has a running period in the current section.
    pub fn is_started(&self, name: &str) -> bool {
        let state = self.lock();
        state.sections[state.current()]
            .event(name)
            .is_some_and(StopwatchEvent::is_started)
    }

    /// Ends the latest running period of `name` in the current section.
    pub fn stop(&self, name: &str) -> Result<StopwatchEvent, StopwatchError> {
        self.lock().stop(name)
    }

    /// Ends the latest running period of `name` and starts a new one.
    pub fn lap(&self, name: &str) -> Result<StopwatchEvent, StopwatchError> {
        let event = self.lock().stop(name)?;
        event.start();
        Ok(event)
    }

    /// The event `name` of the current section.
    pub fn get_event(&self, name: &str) -> Result<StopwatchEvent, StopwatchError> {
        let state = self.lock();
        state.sections[state.current()]
            .event(name)
            .cloned()
            .ok_or_else(|| StopwatchError::EventNotKnown(name.to_owned()))
    }

    /// Opens a child of the current section. `None` opens a new one, named
    /// by [`Stopwatch::stop_section`]; `Some(id)` reopens the child stopped
    /// under `id`, and its events go on where they were.
    pub fn open_section(&self, id: Option<&str>) -> Result<(), StopwatchError> {
        let mut state = self.lock();
        let current = state.current();
        let existing = match id {
            Some(id) => Some(
                state.sections[current]
                    .children
                    .iter()
                    .copied()
                    .find(|&child| state.sections[child].id.as_deref() == Some(id))
                    .ok_or_else(|| StopwatchError::SectionAtOtherLevel(id.to_owned()))?,
            ),
            None => None,
        };
        state.start(&self.clock, SECTION_CHILD_EVENT, "section");
        let child = existing.unwrap_or_else(|| {
            state.sections.push(Section::new(Some(self.clock.now())));
            let child = state.sections.len() - 1;
            state.sections[current].children.push(child);
            child
        });
        state.active.push(child);
        state.start(&self.clock, SECTION_EVENT, DEFAULT_CATEGORY);
        Ok(())
    }

    /// Stops the current section and names it `id`.
    pub fn stop_section(&self, id: &str) -> Result<(), StopwatchError> {
        let mut state = self.lock();
        if state.active.len() == 1 {
            return Err(StopwatchError::NoStartedSection);
        }
        state.stop(SECTION_EVENT)?;
        let section = state.active.pop().expect("checked above");
        state.sections[section].id = Some(id.to_owned());
        match state.stopped.iter_mut().find(|(stopped, _)| stopped == id) {
            Some(entry) => entry.1 = section,
            None => state.stopped.push((id.to_owned(), section)),
        }
        state.stop(SECTION_CHILD_EVENT)?;
        Ok(())
    }

    /// The events of the section stopped under `id`, in start order; empty
    /// when there is none.
    pub fn section_events(&self, id: &str) -> Vec<StopwatchEvent> {
        let state = self.lock();
        state
            .stopped
            .iter()
            .find(|(stopped, _)| stopped == id)
            .map(|&(_, section)| state.sections[section].events.clone())
            .unwrap_or_default()
    }

    /// Forgets every event and section, as at construction.
    pub fn reset(&self) {
        *self.lock() = State::new();
    }
}

impl fmt::Debug for Stopwatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Stopwatch")
            .field("state", &*self.lock())
            .finish_non_exhaustive()
    }
}
