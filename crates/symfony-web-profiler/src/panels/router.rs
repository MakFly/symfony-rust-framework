//! `Collector/router.html.twig` and `Router/panel.html.twig`: Symfony's
//! `RouterDataCollector` panel and its matching logs.

use askama::Template;
use serde_json::Value;
use symfony_profiler::{Profile, RequestData, RouterData};

use crate::context::RouteEntry;
use crate::page::{Page, Row};

#[derive(Template)]
#[template(path = "Collector/router.html", blocks = ["menu", "toolbar"])]
pub struct RouterPanel<'a> {
    pub p: &'a Page,
    pub c: RouterView,
}

#[derive(Debug, Default)]
pub struct RouterView {
    pub route: Option<String>,
    pub params: Vec<Row>,
    pub redirect: Option<String>,
    /// The request's path, the one the routes were matched against.
    pub path: String,
    pub traces: Vec<Trace>,
}

/// One route of the matching logs: 0 no match, 1 almost, 2 matched.
#[derive(Debug)]
pub struct Trace {
    pub name: String,
    pub path: String,
    pub level: u8,
    pub log: String,
}

impl RouterView {
    pub fn new(page: &Page, profile: &Profile, routes: &[RouteEntry]) -> Self {
        let router = profile.collector::<RouterData>().ok();
        let request = profile.collector::<RequestData>().ok();
        let path = request
            .as_ref()
            .map(|request| request.path.clone())
            .unwrap_or_default();
        let method = request
            .as_ref()
            .map(|request| request.method.clone())
            .unwrap_or_default();
        let matched = router.as_ref().and_then(|router| router.route.clone());
        let params: Vec<(String, Value)> = router
            .as_ref()
            .map(|router| {
                router
                    .params
                    .iter()
                    .map(|(name, value)| (name.clone(), Value::String(value.clone())))
                    .collect()
            })
            .unwrap_or_default();
        let traces = routes
            .iter()
            .map(|route| {
                let (level, log) = if Some(&route.name) == matched.as_ref() {
                    (2, "Route matches!".to_owned())
                } else if route.path == path && !route.methods.contains(&method) {
                    (
                        1,
                        format!(
                            "Method \"{method}\" does not match any of the required methods ({})",
                            route.methods.join(", ")
                        ),
                    )
                } else {
                    (0, String::new())
                };
                Trace {
                    name: route.name.clone(),
                    path: route.path.clone(),
                    level,
                    log,
                }
            })
            .collect();
        Self {
            route: matched,
            params: page.rows(params.iter().map(|(k, v)| (k.clone(), v)), 0),
            redirect: router.and_then(|router| router.url),
            path,
            traces,
        }
    }
}
