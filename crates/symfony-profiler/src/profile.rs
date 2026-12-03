//! A request's profile and its index entry.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::CollectorData;

/// The profile of one request: Symfony's `Profile`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Profile {
    pub(crate) token: String,
    pub(crate) parent: Option<String>,
    pub(crate) ip: Option<String>,
    pub(crate) method: String,
    pub(crate) url: String,
    /// Seconds since the Unix epoch, when the profile was collected.
    pub(crate) time: u64,
    pub(crate) status_code: u16,
    /// Each collector's data, by its name.
    pub(crate) collectors: BTreeMap<String, Value>,
}

/// Why [`Profile::collector`] has no data to return.
#[derive(Debug, thiserror::Error)]
pub enum ProfileError {
    /// No collector of that name ran for this profile (Symfony's message).
    #[error("Collector \"{0}\" does not exist.")]
    MissingCollector(&'static str),
    /// The stored data does not deserialize as the requested type.
    #[error("the data of collector \"{name}\" does not match its type: {source}")]
    InvalidData {
        name: &'static str,
        source: serde_json::Error,
    },
}

impl Profile {
    /// The token, also sent as the response's `X-Debug-Token` header.
    pub fn token(&self) -> &str {
        &self.token
    }

    /// The parent profile's token: always `None`, there are no sub-requests.
    pub fn parent(&self) -> Option<&str> {
        self.parent.as_deref()
    }

    /// The client's IP address, when the server recorded the connection.
    pub fn ip(&self) -> Option<&str> {
        self.ip.as_deref()
    }

    pub fn method(&self) -> &str {
        &self.method
    }

    /// The request target as received (`/path?query`, or an absolute URL).
    pub fn url(&self) -> &str {
        &self.url
    }

    /// Seconds since the Unix epoch, when the profile was collected.
    pub fn time(&self) -> u64 {
        self.time
    }

    pub fn status_code(&self) -> u16 {
        self.status_code
    }

    /// The data a collector stored, typed: `profile.collector::<TimeData>()`.
    pub fn collector<D: CollectorData>(&self) -> Result<D, ProfileError> {
        let value = self
            .collectors
            .get(D::NAME)
            .ok_or(ProfileError::MissingCollector(D::NAME))?;
        D::deserialize(value).map_err(|source| ProfileError::InvalidData {
            name: D::NAME,
            source,
        })
    }

    /// Whether a collector stored data under `name`.
    pub fn has_collector(&self, name: &str) -> bool {
        self.collectors.contains_key(name)
    }

    /// Each collector's name and data, sorted by name.
    pub fn collectors(&self) -> impl Iterator<Item = (&str, &Value)> {
        self.collectors
            .iter()
            .map(|(name, value)| (name.as_str(), value))
    }

    /// Its line in the storage's index.
    pub fn summary(&self) -> ProfileSummary {
        ProfileSummary {
            token: self.token.clone(),
            ip: self.ip.clone(),
            method: self.method.clone(),
            url: self.url.clone(),
            time: self.time,
            parent: self.parent.clone(),
            status_code: self.status_code,
        }
    }
}

/// A profile as the index lists it, without its collectors.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileSummary {
    pub token: String,
    pub ip: Option<String>,
    pub method: String,
    pub url: String,
    /// Seconds since the Unix epoch.
    pub time: u64,
    pub parent: Option<String>,
    pub status_code: u16,
}
