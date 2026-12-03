//! Profile search: Symfony's `searchAction`, `searchResultsAction` and the
//! storage's `find()` filters.

use std::collections::HashMap;

use askama::Template;
use symfony_profiler::{ProfileSummary, UtcDateTime};

use crate::page::{Date, Page, status_class};

/// The search form's fields, as the query string carries them.
#[derive(Debug, Default)]
pub struct Search {
    pub ip: String,
    pub method: String,
    pub status_code: String,
    pub url: String,
    pub token: String,
    /// `Y-m-d`.
    pub start: String,
    pub end: String,
    pub limit: usize,
}

impl Search {
    pub fn from_query(query: &HashMap<String, String>) -> Self {
        let field = |name: &str| query.get(name).cloned().unwrap_or_default();
        Self {
            ip: field("ip"),
            method: field("method"),
            status_code: field("status_code"),
            url: field("url"),
            token: field("token"),
            start: field("start"),
            end: field("end"),
            limit: query
                .get("limit")
                .and_then(|limit| limit.parse().ok())
                .unwrap_or(10),
        }
    }

    /// Whether `profile` passes the filters, as `FileProfilerStorage::find`:
    /// IP and URL contain the text, method and status are equal, the time
    /// is within the days.
    pub fn matches(&self, profile: &ProfileSummary) -> bool {
        let date = Date(UtcDateTime::from_unix(profile.time));
        let day = date.iso8601()[..10].to_owned();
        (self.ip.is_empty() || profile.ip.as_deref().unwrap_or_default().contains(&self.ip))
            && (self.url.is_empty() || profile.url.contains(&self.url))
            && (self.method.is_empty() || profile.method.eq_ignore_ascii_case(&self.method))
            && (self.status_code.is_empty() || profile.status_code.to_string() == self.status_code)
            && (self.start.is_empty() || day >= self.start)
            && (self.end.is_empty() || day <= self.end)
    }
}

/// A row of the results table.
#[derive(Debug)]
pub struct ResultRow {
    pub token: String,
    pub ip: String,
    pub method: String,
    pub url: String,
    pub time: Date,
    pub status_code: u16,
}

impl ResultRow {
    pub fn new(profile: &ProfileSummary) -> Self {
        Self {
            token: profile.token.clone(),
            ip: profile.ip.clone().unwrap_or_default(),
            method: profile.method.clone(),
            url: profile.url.clone(),
            time: Date(UtcDateTime::from_unix(profile.time)),
            status_code: profile.status_code,
        }
    }

    pub fn css_class(&self) -> &'static str {
        status_class(self.status_code)
    }
}

#[derive(Template)]
#[template(path = "Profiler/results.html")]
pub struct Results<'a> {
    pub p: &'a Page,
    pub search: Search,
    pub results: Vec<ResultRow>,
    /// The "Console Commands" tab is the selected one.
    pub commands: bool,
}
