//! `Collector/time.html.twig`: Symfony's `TimeDataCollector` panel.

use std::fmt::Write as _;
use std::time::UNIX_EPOCH;

use askama::Template;
use symfony_profiler::{MemoryData, Profile, TimeData};

use crate::page::Page;

#[derive(Template)]
#[template(path = "Collector/time.html", blocks = ["menu", "toolbar"])]
pub struct TimePanel<'a> {
    pub p: &'a Page,
    pub c: TimeView,
}

#[derive(Debug, Default)]
pub struct TimeView {
    pub duration_ms: f64,
    /// Nothing boots per request: the container is built once.
    pub init_ms: f64,
    /// When the request's section opened, in milliseconds since the epoch.
    pub origin_ms: f64,
    pub events: Vec<TimelineEvent>,
    /// The memory collector's peak, in MiB.
    pub memory_mib: Option<f64>,
}

#[derive(Debug)]
pub struct TimelineEvent {
    pub name: String,
    pub category: String,
    pub start: f64,
    pub end: f64,
    pub duration: f64,
    pub periods: Vec<(f64, f64)>,
}

fn ms(duration: std::time::Duration) -> f64 {
    duration.as_secs_f64() * 1000.0
}

impl TimeView {
    pub fn new(profile: &Profile) -> Self {
        let memory_mib = profile
            .collector::<MemoryData>()
            .ok()
            .and_then(|data| data.memory)
            .map(|bytes| bytes as f64 / 1024.0 / 1024.0);
        let Ok(time) = profile.collector::<TimeData>() else {
            return Self {
                memory_mib,
                ..Self::default()
            };
        };
        Self {
            memory_mib,
            duration_ms: ms(time.duration),
            init_ms: 0.0,
            origin_ms: time
                .start_time
                .duration_since(UNIX_EPOCH)
                .map(ms)
                .unwrap_or_default(),
            events: time
                .events
                .iter()
                .map(|event| TimelineEvent {
                    name: event.name.clone(),
                    category: event.category.clone(),
                    start: ms(event.start_time),
                    end: ms(event.end_time),
                    duration: ms(event.duration),
                    periods: event
                        .periods
                        .iter()
                        .map(|period| (ms(period.start), ms(period.end)))
                        .collect(),
                })
                .collect(),
        }
    }

    /// `n/a` without events, else the rounded total.
    pub fn total_time(&self) -> String {
        if self.events.is_empty() {
            "n/a".to_owned()
        } else {
            format!("{:.0}", self.duration_ms)
        }
    }

    pub fn initialization_time(&self) -> String {
        if self.events.is_empty() {
            "n/a".to_owned()
        } else {
            format!("{:.0}", self.init_ms)
        }
    }

    /// `yellow` past one second, as Symfony.
    pub fn status_color(&self) -> &'static str {
        if !self.events.is_empty() && self.duration_ms > 1000.0 {
            "yellow"
        } else {
            "normal"
        }
    }

    /// The `dump_request_data` macro: the timeline script's data.
    pub fn request_data(&self, token: &str) -> String {
        let json = |text: &str| serde_json::to_string(text).unwrap_or_default();
        let mut events = String::new();
        for event in &self.events {
            let mut periods = String::new();
            for (start, end) in &event.periods {
                let _ = write!(
                    periods,
                    "{{start: {start:.6}, end: {end:.6}, duration: {:.6}, elements: {{}}}},",
                    end - start
                );
            }
            let _ = write!(
                events,
                "{{name: {}, category: {}, origin: {:.6}, starttime: {:.6}, endtime: {:.6}, duration: {:.6}, memory: 0.0, elements: {{}}, periods: [{periods}],}},",
                json(&event.name),
                json(&event.category),
                self.origin_ms,
                event.start,
                event.end,
                event.duration,
            );
        }
        format!(
            "{{id: {}, left: {:.6}, end: \"{:.6}\", events: [ {events} ],}}",
            json(token),
            0.0,
            self.duration_ms
        )
    }
}
