//! Formatters (Monolog's `JsonFormatter` and `LineFormatter`) and the
//! reading of an event's fields.

use std::fmt::Write as _;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Map, Value};
use tracing::Level;
use tracing::field::{Field, Visit};

use crate::Record;

/// How a handler writes a record.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Formatter {
    /// One human-readable line per record (dev):
    /// `<timestamp> <channel>.<LEVEL> <target>: <message> <field>=<value> extra.<key>=<value>`.
    #[default]
    Line,
    /// One JSON object per line, for a log collector (prod): `timestamp`,
    /// `level`, `channel`, `target`, the event's fields, and `extra` when a
    /// processor added something.
    Json,
    /// Symfony's `ConsoleFormatter`, in ANSI colors for a terminal:
    /// `<H:i:s> <LEVEL> [<channel>] <message> [<field> => <value>]`, the
    /// level colored as Symfony colors it.
    Console,
}

/// Keys the formatters write themselves; an event field with one of these
/// names, or one starting with `field.` or `extra.`, is written as
/// `field.<name>`.
const RESERVED: [&str; 5] = ["timestamp", "level", "channel", "target", "extra"];

impl Formatter {
    /// `record` as one line, without its line break.
    pub(crate) fn format(self, record: &Record) -> String {
        let timestamp = rfc3339(record.timestamp);
        match self {
            Self::Json => {
                let mut object = Map::new();
                object.insert("timestamp".into(), timestamp.into());
                object.insert("level".into(), record.level.as_str().into());
                object.insert("channel".into(), record.channel.clone().into());
                object.insert("target".into(), record.target.into());
                for (name, value) in &record.fields {
                    object.insert(field_key(name), value.clone());
                }
                if !record.extra.is_empty() {
                    object.insert("extra".into(), Value::Object(record.extra.clone()));
                }
                Value::Object(object).to_string()
            }
            Self::Console => {
                // Monolog's level names and Symfony's console colors.
                let (name, color) = match record.level {
                    Level::ERROR => ("ERROR", "33"),
                    Level::WARN => ("WARNING", "36"),
                    Level::INFO => ("INFO", "32"),
                    _ => ("DEBUG", "37"),
                };
                let mut message = String::new();
                let mut context = Vec::new();
                for (name, value) in &record.fields {
                    match (*name, value) {
                        ("message", Value::String(text)) => message.push_str(text),
                        (name, value) => {
                            context.push(format!("\"{}\" => {value}", field_key(name)))
                        }
                    }
                }
                for (key, value) in &record.extra {
                    context.push(format!("\"extra.{key}\" => {value}"));
                }
                let mut tail = message;
                if !context.is_empty() {
                    let _ = write!(tail, " [{}]", context.join(", "));
                }
                format!(
                    "{} \x1b[{color}m{name:<9}\x1b[0m \x1b[33m[{}]\x1b[0m {}",
                    &timestamp[11..19],
                    escape_controls(&record.channel),
                    escape_controls(&tail)
                )
            }
            Self::Line => {
                let mut line = format!(
                    "{timestamp} {}.{} {}:",
                    record.channel, record.level, record.target
                );
                for (name, value) in &record.fields {
                    match (*name, value) {
                        ("message", Value::String(message)) => {
                            let _ = write!(line, " {message}");
                        }
                        (name, value) => {
                            let _ = write!(line, " {}={value}", field_key(name));
                        }
                    }
                }
                for (key, value) in &record.extra {
                    let _ = write!(line, " extra.{key}={value}");
                }
                escape_controls(&line)
            }
        }
    }
}

/// Control characters escaped (`\n`, `\u{1b}`, ...): a record never spans
/// two lines and cannot drive the terminal.
fn escape_controls(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for c in text.chars() {
        if c.is_control() {
            escaped.extend(c.escape_default());
        } else {
            escaped.push(c);
        }
    }
    escaped
}

/// `time` as RFC 3339 in UTC with microseconds: `2023-11-14T22:13:20.000000Z`.
pub(crate) fn rfc3339(time: SystemTime) -> String {
    let micros = match time.duration_since(UNIX_EPOCH) {
        Ok(after) => after.as_micros() as i128,
        Err(before) => -(before.duration().as_micros() as i128),
    };
    let seconds = micros.div_euclid(1_000_000);
    let days = seconds.div_euclid(86_400);
    let second_of_day = seconds.rem_euclid(86_400);
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let shifted = days + 719_468;
    let era = shifted.div_euclid(146_097);
    let day_of_era = shifted.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_index + 2) / 5 + 1;
    let month = if month_index < 10 {
        month_index + 3
    } else {
        month_index - 9
    };
    let year = year_of_era + era * 400 + i128::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:06}Z",
        second_of_day / 3_600,
        second_of_day / 60 % 60,
        second_of_day % 60,
        micros.rem_euclid(1_000_000),
    )
}

/// Output key of the event field `name`.
fn field_key(name: &str) -> String {
    if RESERVED.contains(&name) || name.starts_with("field.") || name.starts_with("extra.") {
        format!("field.{name}")
    } else {
        name.to_owned()
    }
}

/// The event's own fields, in declaration order.
#[derive(Default)]
pub(crate) struct Fields(pub(crate) Vec<(&'static str, Value)>);

impl Visit for Fields {
    fn record_f64(&mut self, field: &Field, value: f64) {
        self.0.push((field.name(), value.into()));
    }

    fn record_i64(&mut self, field: &Field, value: i64) {
        self.0.push((field.name(), value.into()));
    }

    fn record_u64(&mut self, field: &Field, value: u64) {
        self.0.push((field.name(), value.into()));
    }

    fn record_error(&mut self, field: &Field, value: &(dyn std::error::Error + 'static)) {
        let mut text = value.to_string();
        let mut source = value.source();
        while let Some(cause) = source {
            let _ = write!(text, ": {cause}");
            source = cause.source();
        }
        self.0.push((field.name(), text.into()));
    }

    fn record_bool(&mut self, field: &Field, value: bool) {
        self.0.push((field.name(), value.into()));
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        self.0.push((field.name(), value.into()));
    }

    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        self.0.push((field.name(), format!("{value:?}").into()));
    }
}

#[cfg(test)]
mod console_tests {
    use std::time::{Duration, UNIX_EPOCH};

    use serde_json::{Map, Value};
    use tracing::Level;

    use super::Formatter;
    use crate::Record;

    /// Symfony's `ConsoleFormatter`: time, colored padded level, yellow
    /// channel, message, context; a control character cannot reach the
    /// terminal.
    #[test]
    fn console_lines_are_symfony_console_lines_in_color() {
        let record = Record {
            timestamp: UNIX_EPOCH + Duration::from_secs(1_700_000_000),
            level: Level::WARN,
            channel: "billing".to_owned(),
            target: "app",
            fields: vec![
                (
                    "message",
                    Value::String("card about\u{1b}[2J to expire".to_owned()),
                ),
                ("order", Value::from(7)),
            ],
            extra: Map::new(),
        };
        assert_eq!(
            Formatter::Console.format(&record),
            "22:13:20 \u{1b}[36mWARNING  \u{1b}[0m \u{1b}[33m[billing]\u{1b}[0m card about\\u{1b}[2J to expire [\"order\" => 7]"
        );
    }
}
