//! `Collector/config.html.twig`: Symfony's `ConfigDataCollector` panel,
//! with Rust's facts where Symfony shows PHP's.

use askama::Template;

use crate::context::WebProfiler;
use crate::page::Page;

#[derive(Template)]
#[template(path = "Collector/config.html", blocks = ["menu", "toolbar"])]
pub struct ConfigPanel<'a> {
    pub p: &'a Page,
    pub c: ConfigView,
}

#[derive(Debug, Default)]
pub struct ConfigView {
    pub version: String,
    pub env: String,
    pub debug: bool,
    pub rust_version: &'static str,
    pub bits: u32,
    pub os: &'static str,
}

impl ConfigView {
    pub fn new(profiler: &WebProfiler) -> Self {
        Self {
            version: profiler.version.clone(),
            env: profiler.env.clone(),
            debug: profiler.debug,
            rust_version: env!("SYMFONY_RUSTC_VERSION"),
            bits: usize::BITS,
            os: std::env::consts::OS,
        }
    }

    /// `x86_64-linux`.
    pub fn target(&self) -> String {
        format!("{}-{}", std::env::consts::ARCH, self.os)
    }
}
