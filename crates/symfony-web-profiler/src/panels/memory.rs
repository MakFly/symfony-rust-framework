//! `Collector/memory.html.twig`: the toolbar's memory block.

use askama::Template;
use symfony_profiler::{MemoryData, Profile};

use crate::page::Page;

#[derive(Template)]
#[template(path = "Collector/memory.html", blocks = ["menu", "toolbar"])]
pub struct MemoryPanel<'a> {
    pub p: &'a Page,
    pub c: MemoryView,
}

#[derive(Debug, Default)]
pub struct MemoryView {
    /// Peak memory in bytes, when known.
    pub bytes: Option<u64>,
}

impl MemoryView {
    pub fn new(profile: &Profile) -> Self {
        Self {
            bytes: profile
                .collector::<MemoryData>()
                .ok()
                .and_then(|data| data.memory),
        }
    }

    pub fn mib(&self) -> Option<f64> {
        self.bytes.map(|bytes| bytes as f64 / 1024.0 / 1024.0)
    }

    /// Yellow past 50 MiB, as Symfony.
    pub fn status_color(&self) -> &'static str {
        if self.mib().is_some_and(|mib| mib > 50.0) {
            "yellow"
        } else {
            "normal"
        }
    }
}
