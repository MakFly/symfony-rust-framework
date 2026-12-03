//! What the profiler's pages know about the application, besides profiles.

use std::sync::Arc;

use symfony_profiler::ProfilerStorage;

/// A route of the application, for the Routing panel's matching logs.
#[derive(Debug, Clone)]
pub struct RouteEntry {
    pub name: String,
    pub methods: Vec<String>,
    /// As declared: `/posts/{id}`.
    pub path: String,
}

/// The web profiler of an application: its profiles, its routes and its
/// configuration. [`WebProfiler::router`] serves the pages.
#[derive(Clone)]
pub struct WebProfiler {
    pub(crate) storage: Arc<dyn ProfilerStorage>,
    pub(crate) routes: Vec<RouteEntry>,
    pub(crate) env: String,
    pub(crate) debug: bool,
    /// The framework's version, `v0.0.0`.
    pub(crate) version: String,
}

impl WebProfiler {
    pub fn new(storage: Arc<dyn ProfilerStorage>) -> Self {
        Self {
            storage,
            routes: Vec::new(),
            env: "n/a".to_owned(),
            debug: true,
            version: "n/a".to_owned(),
        }
    }

    pub fn with_routes(mut self, routes: Vec<RouteEntry>) -> Self {
        self.routes = routes;
        self
    }

    /// `APP_ENV`, `APP_DEBUG` and the framework's version (`0.0.0`).
    pub fn with_app(mut self, env: &str, debug: bool, version: &str) -> Self {
        self.env = env.to_owned();
        self.debug = debug;
        self.version = format!("v{version}");
        self
    }
}
