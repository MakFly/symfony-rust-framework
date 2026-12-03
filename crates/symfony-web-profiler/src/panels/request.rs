//! `Collector/request.html.twig`: Symfony's `RequestDataCollector` panel.

use askama::Template;
use serde_json::Value;
use symfony_profiler::{Profile, RequestData, RouterData};

use crate::page::{Page, Row};

#[derive(Template)]
#[template(path = "Collector/request.html", blocks = ["menu", "toolbar"])]
pub struct RequestPanel<'a> {
    pub p: &'a Page,
    pub c: RequestView,
}

/// The request collector's data, as the panel shows it.
#[derive(Debug, Default)]
pub struct RequestView {
    pub method: String,
    pub status_code: u16,
    pub status_text: String,
    pub route: Option<String>,
    /// The matched route's handler, `app::controller::home::index`.
    pub handler: Option<String>,
    pub query: Vec<Row>,
    pub attributes: Vec<Row>,
    pub request_headers: Vec<Row>,
    pub response_headers: Vec<Row>,
    /// Not collected: the `.env` and environment tables stay empty.
    pub dotenv: Vec<Row>,
    pub server: Vec<Row>,
}

impl RequestView {
    pub fn new(page: &Page, profile: &Profile) -> Self {
        let Ok(request) = profile.collector::<RequestData>() else {
            return Self::default();
        };
        let router = profile.collector::<RouterData>().ok();
        let route = router.as_ref().and_then(|router| router.route.clone());
        let handler = router.as_ref().and_then(|router| router.handler.clone());
        let query: Vec<(String, Value)> = request
            .query
            .as_deref()
            .map(parse_query)
            .unwrap_or_default();
        let mut attributes: Vec<(String, Value)> = Vec::new();
        if let Some(router) = &router {
            if let Some(handler) = &router.handler {
                attributes.push(("_controller".to_owned(), Value::String(handler.clone())));
            }
            if let Some(route) = &router.route {
                attributes.push(("_route".to_owned(), Value::String(route.clone())));
                attributes.push((
                    "_route_params".to_owned(),
                    Value::Object(
                        router
                            .params
                            .iter()
                            .map(|(name, value)| (name.clone(), Value::String(value.clone())))
                            .collect(),
                    ),
                ));
            }
        }
        // A header bag's `get()` is the header's first value.
        let first =
            |headers: &std::collections::BTreeMap<String, Vec<String>>| -> Vec<(String, Value)> {
                headers
                    .iter()
                    .map(|(name, values)| {
                        (
                            name.clone(),
                            values.first().cloned().map_or(Value::Null, Value::String),
                        )
                    })
                    .collect()
            };
        let request_headers = first(&request.request_headers);
        let response_headers = first(&request.response_headers);
        Self {
            method: request.method.to_uppercase(),
            status_code: request.status_code,
            status_text: request.status_text.clone(),
            route,
            handler,
            query: page.rows(query.iter().map(|(k, v)| (k.clone(), v)), 1),
            attributes: page.rows(attributes.iter().map(|(k, v)| (k.clone(), v)), 0),
            request_headers: page.rows(request_headers.iter().map(|(k, v)| (k.clone(), v)), 1),
            response_headers: page.rows(response_headers.iter().map(|(k, v)| (k.clone(), v)), 1),
            dotenv: Vec::new(),
            server: Vec::new(),
        }
    }

    /// `red`, `yellow` or `green`, for the toolbar's status.
    pub fn status_color(&self) -> &'static str {
        match self.status_code {
            400.. => "red",
            300.. => "yellow",
            _ => "green",
        }
    }

    /// The `set_handler` macro: `<span title="<path>">module :: function</span>`,
    /// as Symfony prints `Class :: method` for a controller.
    pub fn handler_html(&self) -> String {
        let Some(handler) = &self.handler else {
            return "<span>n/a</span>".to_owned();
        };
        let escaped = askama::filters::escape(handler, askama::filters::Html)
            .map(|escaped| escaped.to_string())
            .unwrap_or_default();
        let mut parts = handler.rsplit("::");
        let function = parts.next().unwrap_or_default();
        match parts.next() {
            Some(module) => format!("<span title=\"{escaped}\">{module} :: {function}</span>"),
            None => format!("<span title=\"{escaped}\">{function}</span>"),
        }
    }
}

/// `a=1&b=x%20y` as PHP's `$_GET`: decoded names and values, the last
/// value of a repeated name.
fn parse_query(query: &str) -> Vec<(String, Value)> {
    let mut params: Vec<(String, Value)> = Vec::new();
    for pair in query.split('&').filter(|pair| !pair.is_empty()) {
        let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
        let (name, value) = (decode(name), decode(value));
        params.retain(|(existing, _)| *existing != name);
        params.push((name, Value::String(value)));
    }
    params
}

/// Percent-decoding with `+` as a space, as PHP's `urldecode`.
fn decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < bytes.len() => {
                let hex = |byte: u8| (byte as char).to_digit(16);
                match (hex(bytes[i + 1]), hex(bytes[i + 2])) {
                    (Some(high), Some(low)) => {
                        // Two hex digits: at most 0xFF.
                        out.push((high * 16 + low) as u8);
                        i += 2;
                    }
                    _ => out.push(b'%'),
                }
            }
            byte => out.push(byte),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}
