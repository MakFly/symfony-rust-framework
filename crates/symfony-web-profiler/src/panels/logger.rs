//! `Collector/logger.html.twig`: Symfony's `LoggerDataCollector` panel.

use std::collections::BTreeSet;
use std::time::UNIX_EPOCH;

use askama::Template;
use serde_json::Value;
use symfony_profiler::{LogsData, Profile, UtcDateTime};

use crate::page::{Date, Page};

#[derive(Template)]
#[template(path = "Collector/logger.html", blocks = ["menu", "toolbar"])]
pub struct LoggerPanel<'a> {
    pub p: &'a Page,
    pub c: LoggerView,
}

/// Monolog's levels, the panel's level filter.
pub const PRIORITIES: [(&str, u16); 8] = [
    ("Debug", 100),
    ("Info", 200),
    ("Notice", 250),
    ("Warning", 300),
    ("Error", 400),
    ("Critical", 500),
    ("Alert", 550),
    ("Emergency", 600),
];

#[derive(Debug, Default)]
pub struct LoggerView {
    pub logs: Vec<LogRow>,
    pub error_count: usize,
    pub warning_count: usize,
    /// The channels of the records, sorted.
    pub channels: Vec<String>,
}

#[derive(Debug)]
pub struct LogRow {
    pub time: Date,
    pub millis: u32,
    /// `error` for an error record, else `regular`.
    pub kind: &'static str,
    /// The Monolog level of the `tracing` level.
    pub priority: u16,
    pub priority_name: &'static str,
    pub css_class: &'static str,
    pub channel: String,
    pub message: String,
    /// The context, dumped; `None` without fields.
    pub context: Option<String>,
    /// Debug records start hidden, as in Symfony.
    pub hidden: bool,
}

impl LoggerView {
    pub fn new(page: &Page, profile: &Profile) -> Self {
        let Ok(data) = profile.collector::<LogsData>() else {
            return Self::default();
        };
        let channels: BTreeSet<String> = data.logs.iter().map(|log| log.channel.clone()).collect();
        let logs = data
            .logs
            .iter()
            .map(|log| {
                let since_epoch = log.timestamp.duration_since(UNIX_EPOCH).unwrap_or_default();
                let (priority, priority_name) = match log.level.as_str() {
                    "ERROR" => (400, "error"),
                    "WARN" => (300, "warning"),
                    "INFO" => (200, "info"),
                    _ => (100, "debug"),
                };
                let css_class = match priority {
                    400 => "error",
                    300 => "warning",
                    _ => "",
                };
                let context = (!log.context.is_empty()).then(|| {
                    let fields: serde_json::Map<String, Value> = log
                        .context
                        .iter()
                        .map(|(name, value)| (name.clone(), value.clone()))
                        .collect();
                    page.dump(&Value::Object(fields), 1)
                });
                LogRow {
                    time: Date(UtcDateTime::from_unix(since_epoch.as_secs())),
                    millis: since_epoch.subsec_millis(),
                    kind: if priority == 400 { "error" } else { "regular" },
                    priority,
                    priority_name,
                    css_class,
                    channel: log.channel.clone(),
                    message: log.message.clone(),
                    context,
                    hidden: priority == 100 || log.channel == "event",
                }
            })
            .collect();
        Self {
            logs,
            error_count: data.error_count,
            warning_count: data.warning_count,
            channels: channels.into_iter().collect(),
        }
    }

    /// The errors, or else the warnings: the toolbar's and menu's count.
    pub fn headline_count(&self) -> usize {
        if self.error_count > 0 {
            self.error_count
        } else {
            self.warning_count
        }
    }

    pub fn toolbar_color(&self) -> &'static str {
        if self.error_count > 0 {
            "red"
        } else if self.warning_count > 0 {
            "yellow"
        } else {
            "none"
        }
    }

    pub fn menu_status(&self) -> &'static str {
        if self.error_count > 0 {
            "error"
        } else if self.warning_count > 0 {
            "warning"
        } else {
            "none"
        }
    }
}

/// Twig's `title` filter: each word capitalized.
pub fn title_case(text: &str) -> String {
    text.split(' ')
        .map(|word| {
            let mut chars = word.chars();
            chars.next().map_or_else(String::new, |first| {
                first
                    .to_uppercase()
                    .chain(chars.flat_map(char::to_lowercase))
                    .collect()
            })
        })
        .collect::<Vec<_>>()
        .join(" ")
}
