//! `Collector/exception.html.twig` and the ErrorHandler's exception page it
//! embeds: Symfony's `ExceptionDataCollector` panel.

use askama::Template;
use symfony_profiler::{ExceptionData, LogsData, Profile, UtcDateTime};

use crate::page::{Date, Page};

#[derive(Template)]
#[template(path = "Collector/exception.html", blocks = ["menu", "toolbar"])]
pub struct ExceptionPanel<'a> {
    pub p: &'a Page,
    pub c: ExceptionView,
}

#[derive(Debug, Default)]
pub struct ExceptionView {
    pub exception: Option<ExceptionInfo>,
    /// The request's logs, the page's "Logs" tab.
    pub logs: Vec<ErrorLog>,
    pub log_errors: usize,
}

#[derive(Debug)]
pub struct ExceptionInfo {
    pub class: String,
    pub message: String,
    pub trace: Vec<String>,
    pub status_code: u16,
    pub status_text: String,
}

impl ExceptionInfo {
    /// The last path segment: `panic`, `Problem`.
    pub fn short_class(&self) -> &str {
        self.class.rsplit("::").next().unwrap_or(&self.class)
    }
}

#[derive(Debug)]
pub struct ErrorLog {
    /// `INFO`, `WARNING`, `ERROR`, `DEBUG`: Monolog's level names.
    pub level: &'static str,
    pub status: &'static str,
    pub channel: String,
    /// `H:i:s`.
    pub time: String,
    pub message: String,
    /// The fields as pretty JSON.
    pub context: Option<String>,
}

impl ErrorLog {
    pub fn level_lower(&self) -> String {
        self.level.to_lowercase()
    }
}

impl ExceptionView {
    pub fn new(profile: &Profile) -> Self {
        let exception = profile
            .collector::<ExceptionData>()
            .ok()
            .and_then(|data| data.exception)
            .map(|exception| ExceptionInfo {
                status_text: axum::http::StatusCode::from_u16(exception.status_code)
                    .ok()
                    .and_then(|status| status.canonical_reason())
                    .unwrap_or_default()
                    .to_owned(),
                class: exception.class,
                message: exception.message,
                trace: exception.trace,
                status_code: exception.status_code,
            });
        let logs_data = profile.collector::<LogsData>().ok();
        let logs = logs_data
            .iter()
            .flat_map(|data| data.logs.iter())
            .map(|log| {
                let (level, status) = match log.level.as_str() {
                    "ERROR" => ("ERROR", "error"),
                    "WARN" => ("WARNING", "warning"),
                    "INFO" => ("INFO", "normal"),
                    _ => ("DEBUG", "normal"),
                };
                let seconds = log
                    .timestamp
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs();
                ErrorLog {
                    level,
                    status,
                    channel: log.channel.clone(),
                    time: Date(UtcDateTime::from_unix(seconds)).time_of_day(),
                    message: log.message.clone(),
                    context: (!log.context.is_empty())
                        .then(|| serde_json::to_string_pretty(&log.context).unwrap_or_default()),
                }
            })
            .collect();
        Self {
            exception,
            logs,
            log_errors: logs_data.map_or(0, |data| data.error_count),
        }
    }
}

/// `src/controller/demo.rs:19:5` as its path and line.
pub fn location(line: &str) -> Option<(&str, &str)> {
    let mut parts = line.rsplitn(3, ':');
    let last = parts.next()?;
    let middle = parts.next()?;
    let path = parts.next()?;
    let digits = |text: &str| !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit());
    (digits(last) && digits(middle) && path.ends_with(".rs")).then_some((path, middle))
}

/// The directory part of `path`, with its trailing slash.
pub fn dir(path: &str) -> &str {
    path.rfind('/').map_or("", |slash| &path[..=slash])
}

/// The file name of `path`.
pub fn file(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}
