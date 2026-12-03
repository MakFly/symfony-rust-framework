//! What every profiler page shares: Symfony's `layout.html.twig` context.

use serde_json::Value;
use symfony_profiler::{Profile, UtcDateTime};

use crate::dump::Dumper;

/// One entry of the profiler menu: the panel's `menu` block, rendered.
#[derive(Debug)]
pub struct MenuEntry {
    pub name: &'static str,
    pub html: String,
}

/// A key and its dumped value: a row of `bag.html.twig` or `table.html.twig`.
#[derive(Debug)]
pub struct Row {
    pub key: String,
    pub html: String,
}

/// The context of `layout.html.twig`.
#[derive(Debug, Default)]
pub struct Page {
    /// The profile's token, or the token of the search (`empty`, `latest`).
    pub token: String,
    /// The selected panel.
    pub panel: String,
    /// The scheme and authority links of the toolbar start with, empty on
    /// the profiler's own pages.
    pub base_url: String,
    pub latest_href: String,
    pub menu: Vec<MenuEntry>,
    pub summary: Option<Summary>,
    pub dumper: Dumper,
    /// Whether the page renders the `menu` and `toolbar` blocks alone:
    /// `base.html` declares them under this flag, so a full page never
    /// prints them.
    pub fragments: bool,
}

impl Page {
    /// The page that renders panels' `menu` and `toolbar` blocks.
    pub fn fragments(token: &str) -> Self {
        Self {
            fragments: true,
            ..Self::new(token, "")
        }
    }

    pub fn new(token: &str, panel: &str) -> Self {
        Self {
            token: token.to_owned(),
            panel: panel.to_owned(),
            latest_href: format!("/_profiler/latest?type=request&panel={panel}"),
            ..Self::default()
        }
    }

    /// The favicon's circle: red for an error response, yellow for a
    /// redirect, black otherwise.
    pub fn favicon_color(&self) -> &'static str {
        match self
            .summary
            .as_ref()
            .map_or(0, |summary| summary.status_code)
        {
            400.. => "b41939",
            300.. => "af8503",
            _ => "000000",
        }
    }

    /// The base URL inside a JavaScript string, as Twig's `js` escaper:
    /// every character but ASCII letters, digits, `,._` as `\uXXXX`. The
    /// host comes from the request's `Host` header.
    pub fn base_url_js(&self) -> String {
        let mut out = String::with_capacity(self.base_url.len());
        for c in self.base_url.chars() {
            if c.is_ascii_alphanumeric() || matches!(c, ',' | '.' | '_') {
                out.push(c);
            } else {
                let mut units = [0u16; 2];
                for unit in c.encode_utf16(&mut units) {
                    out.push_str(&format!("\\u{unit:04X}"));
                }
            }
        }
        out
    }

    /// `profiler_dump(value, maxDepth: max_depth)`.
    pub fn dump(&self, value: &Value, max_depth: u32) -> String {
        self.dumper.dump(value, max_depth)
    }

    /// Rows of `values`, sorted by key as `bag.html.twig` sorts them.
    pub fn rows<'a>(
        &self,
        values: impl IntoIterator<Item = (String, &'a Value)>,
        max_depth: u32,
    ) -> Vec<Row> {
        let mut values: Vec<_> = values.into_iter().collect();
        values.sort_by(|a, b| a.0.cmp(&b.0));
        values
            .into_iter()
            .map(|(key, value)| Row {
                html: self.dump(value, max_depth),
                key,
            })
            .collect()
    }
}

/// `_request_summary.html.twig`'s data.
#[derive(Debug)]
pub struct Summary {
    pub token: String,
    pub method: String,
    pub url: String,
    pub ip: String,
    pub time: Date,
    pub status_code: u16,
    pub status_text: String,
    /// The `Referer` header, when it is an http(s) URL.
    pub referer: Option<String>,
}

impl Summary {
    pub fn new(profile: &Profile, status_text: String, referer: Option<String>) -> Self {
        Self {
            token: profile.token().to_owned(),
            method: profile.method().to_uppercase(),
            url: profile.url().to_owned(),
            ip: profile.ip().unwrap_or_default().to_owned(),
            time: Date(UtcDateTime::from_unix(profile.time())),
            status_code: profile.status_code(),
            status_text,
            referer: referer.filter(|referer| {
                let lower = referer.to_ascii_lowercase();
                lower.starts_with("http://") || lower.starts_with("https://")
            }),
        }
    }

    pub fn css_class(&self) -> &'static str {
        status_class(self.status_code)
    }

    /// The URL, cut at 160 characters.
    pub fn title(&self) -> String {
        if self.url.chars().count() < 160 {
            self.url.clone()
        } else {
            let cut: String = self.url.chars().take(160).collect();
            format!("{cut}…")
        }
    }
}

/// `status-error`, `status-warning` or `status-success`.
pub fn status_class(status_code: u16) -> &'static str {
    match status_code {
        400.. => "status-error",
        300.. => "status-warning",
        _ => "status-success",
    }
}

/// A UTC time, with the formats the templates use.
#[derive(Debug, Clone, Copy)]
pub struct Date(pub UtcDateTime);

const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];
const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];

impl Date {
    /// PHP's `date('c')`.
    pub fn iso8601(&self) -> String {
        let d = self.0;
        format!(
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}+00:00",
            d.year, d.month, d.day, d.hour, d.minute, d.second
        )
    }

    /// PHP's `date('r')`.
    pub fn rfc2822(&self) -> String {
        let d = self.0;
        format!(
            "{}, {:02} {} {:04} {:02}:{:02}:{:02} +0000",
            DAYS[usize::from(d.weekday)],
            d.day,
            MONTHS[usize::from(d.month - 1)],
            d.year,
            d.hour,
            d.minute,
            d.second
        )
    }

    /// PHP's `DateTimeInterface::RFC3339_EXTENDED`, with `millis`.
    pub fn rfc3339_millis(&self, millis: &u32) -> String {
        let d = self.0;
        format!(
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{millis:03}+00:00",
            d.year, d.month, d.day, d.hour, d.minute, d.second
        )
    }

    /// PHP's `date('d-M-Y')`.
    pub fn day_month_year(&self) -> String {
        let d = self.0;
        format!(
            "{:02}-{}-{:04}",
            d.day,
            MONTHS[usize::from(d.month - 1)],
            d.year
        )
    }

    /// PHP's `date('H:i:s')`.
    pub fn time_of_day(&self) -> String {
        let d = self.0;
        format!("{:02}:{:02}:{:02}", d.hour, d.minute, d.second)
    }
}
