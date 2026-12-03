//! Web profiler: the debug toolbar and the `/_profiler` pages (US-11.8,
//! DEV-SFR-82).
//!
//! The Symfony equivalent is the WebProfilerBundle. Its templates, styles,
//! scripts and icons are ported from Symfony 8.1.12 (MIT, `LICENSE-symfony`;
//! icons: Tabler Icons, MIT; font: JetBrains Mono, OFL) to askama
//! templates, so the pages look the same as Symfony's.

pub mod assets;
mod context;
mod dump;
pub mod icons;
mod page;
mod panels;
pub(crate) mod routes;
mod search;

pub use context::{RouteEntry, WebProfiler};
