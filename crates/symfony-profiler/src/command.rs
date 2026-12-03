//! `debug:profiler`: a profile by its token, or the latest ones, as text.

use std::fmt::Write as _;
use std::sync::Arc;

use clap::{Arg, ArgMatches, value_parser};
use symfony_console::{Command, CommandFuture};
use tokio::io::{AsyncWrite, AsyncWriteExt};
use tokio::sync::Mutex;

use crate::{Profile, ProfileSummary, ProfilerStorage};

/// Profiles listed when `--limit` is not given, as the web profiler's search.
const DEFAULT_LIMIT: usize = 10;

/// `debug:profiler [<token>] [--limit=<n>]`: prints the profile of `token`,
/// or lists the latest profiles, newest first.
///
/// Symfony has no such command: its web profiler shows a profile by token
/// and lists the latest ones in HTML. The name follows `debug:router
/// [<name>]`, which lists everything or shows one entry.
pub struct DebugProfilerCommand {
    storage: Arc<dyn ProfilerStorage>,
    /// Commands are shared, so the output is behind a lock.
    output: Mutex<Box<dyn AsyncWrite + Send + Sync + Unpin>>,
}

impl DebugProfilerCommand {
    /// Prints to the standard output.
    pub fn new(storage: Arc<dyn ProfilerStorage>) -> Self {
        Self::with_output(storage, tokio::io::stdout())
    }

    /// Writes asynchronously, so a slow or full pipe does not block the executor.
    pub fn with_output(
        storage: Arc<dyn ProfilerStorage>,
        output: impl AsyncWrite + Send + Sync + Unpin + 'static,
    ) -> Self {
        Self {
            storage,
            output: Mutex::new(Box::new(output)),
        }
    }
}

impl Command for DebugProfilerCommand {
    fn definition(&self) -> clap::Command {
        clap::Command::new("debug:profiler")
            .about("Shows a profile by its token, or lists the latest profiles")
            .arg(Arg::new("token").help("The profile's token (its X-Debug-Token header)"))
            .arg(
                Arg::new("limit")
                    .long("limit")
                    .value_name("N")
                    .value_parser(value_parser!(usize))
                    .default_value("10")
                    .help("How many profiles to list, newest first"),
            )
    }

    fn run(&self, args: ArgMatches) -> CommandFuture<'_> {
        let token = args.get_one::<String>("token").cloned();
        let limit = args
            .get_one::<usize>("limit")
            .copied()
            .unwrap_or(DEFAULT_LIMIT);
        let storage = Arc::clone(&self.storage);
        Box::pin(async move {
            let (text, found) = tokio::task::spawn_blocking(move || match token {
                Some(token) => Ok::<_, std::io::Error>(match storage.read(&token)? {
                    Some(profile) => (render_profile(&profile), true),
                    None => (format!("No profile found for token \"{token}\".\n"), false),
                }),
                None => Ok((render_list(&storage.find(limit)?), true)),
            })
            .await??;
            let mut output = self.output.lock().await;
            output.write_all(text.as_bytes()).await?;
            output.flush().await?;
            if found {
                Ok(())
            } else {
                Err("no profile found".into())
            }
        })
    }
}

/// `YYYY-MM-DD HH:MM:SS UTC` for seconds since the Unix epoch.
fn format_time(seconds: u64) -> String {
    let (days, rest) = (seconds / 86_400, seconds % 86_400);
    // Howard Hinnant's civil_from_days, for days since 1970-01-01.
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}:{:02} UTC",
        rest / 3_600,
        rest % 3_600 / 60,
        rest % 60
    )
}

fn render_list(profiles: &[ProfileSummary]) -> String {
    if profiles.is_empty() {
        return "No profile found.\n".to_owned();
    }
    let header = ["Token", "Status", "IP", "Method", "URL", "Time"];
    let rows: Vec<[String; 6]> = profiles
        .iter()
        .map(|profile| {
            [
                profile.token.clone(),
                profile.status_code.to_string(),
                profile.ip.clone().unwrap_or_else(|| "unknown".to_owned()),
                profile.method.clone(),
                profile.url.clone(),
                format_time(profile.time),
            ]
        })
        .collect();
    let mut widths = header.map(str::len);
    for row in &rows {
        for (width, cell) in widths.iter_mut().zip(row) {
            *width = (*width).max(cell.chars().count());
        }
    }
    let line = |cells: [&str; 6]| {
        let padded: Vec<String> = cells
            .iter()
            .zip(widths)
            .map(|(cell, width)| format!("{cell:width$}"))
            .collect();
        padded.join("  ").trim_end().to_owned() + "\n"
    };
    let mut text = line(header);
    for row in &rows {
        text += &line(row.each_ref().map(String::as_str));
    }
    text
}

fn render_profile(profile: &Profile) -> String {
    let mut text = String::new();
    let _ = writeln!(text, "Token: {}", profile.token());
    let _ = writeln!(text, "URL: {} {}", profile.method(), profile.url());
    let _ = writeln!(text, "Status: {}", profile.status_code());
    let _ = writeln!(text, "IP: {}", profile.ip().unwrap_or("unknown"));
    let _ = writeln!(text, "Time: {}", format_time(profile.time()));
    let _ = writeln!(text, "Parent: {}", profile.parent().unwrap_or("none"));
    for (name, data) in profile.collectors() {
        let data = serde_json::to_string_pretty(data).unwrap_or_default();
        let _ = write!(text, "\n[{name}]\n{data}\n");
    }
    text
}

#[cfg(test)]
mod tests {
    use super::format_time;

    #[test]
    fn time_is_shown_in_utc() {
        assert_eq!(format_time(0), "1970-01-01 00:00:00 UTC");
        assert_eq!(format_time(1_700_000_000), "2023-11-14 22:13:20 UTC");
        assert_eq!(format_time(951_825_600), "2000-02-29 12:00:00 UTC");
    }
}
