//! The routes of the WebProfilerBundle: `/_profiler/...` and `/_wdt/...`.

use std::collections::HashMap;
use std::sync::Arc;

use askama::Template;
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::get;
use symfony_profiler::{Profile, ProfileSummary, ProfilerStorage, RequestData};

use crate::context::WebProfiler;
use crate::page::{MenuEntry, Page, Summary};
use crate::panels;
use crate::search::{ResultRow, Results, Search};

type Storage = Arc<dyn ProfilerStorage>;
type Profiler = Arc<WebProfiler>;

impl WebProfiler {
    /// The profiler's routes: `/_profiler/...` and `/_wdt/...`.
    pub fn router(self) -> Router {
        routes(Arc::new(self))
    }
}

fn routes(profiler: Profiler) -> Router {
    Router::new()
        .route("/_profiler/", get(search_results))
        // Symfony's router redirects to the route's trailing slash.
        .route(
            "/_profiler",
            get(|| async { Redirect::permanent("/_profiler/") }),
        )
        .route("/_profiler/font/JetBrainsMono.woff2", get(font))
        .route("/_profiler/{token}", get(panel))
        .route("/_wdt/styles", get(toolbar_styles))
        .route("/_wdt/{token}", get(toolbar))
        .with_state(profiler)
}

async fn font() -> Response {
    (
        [(header::CONTENT_TYPE, "font/woff2")],
        crate::assets::JETBRAINS_MONO,
    )
        .into_response()
}

/// Reads profile `token` on the blocking pool; `latest` is the newest.
async fn read(storage: Storage, token: String) -> Option<Profile> {
    tokio_blocking(move || {
        let token = if token == "latest" {
            storage.find(1).ok()?.into_iter().next()?.token
        } else {
            token
        };
        storage.read(&token).ok().flatten()
    })
    .await
}

async fn tokio_blocking<T: Send + 'static>(
    work: impl FnOnce() -> Option<T> + Send + 'static,
) -> Option<T> {
    tokio::task::spawn_blocking(work).await.ok().flatten()
}

/// `/_profiler/{token}?panel=<name>`: Symfony's `ProfilerController::panelAction`.
async fn panel(
    State(profiler): State<Profiler>,
    Path(token): Path<String>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let panel = query
        .get("panel")
        .map_or("request", String::as_str)
        .to_owned();
    let Some(profile) = read(profiler.storage.clone(), token.clone()).await else {
        return render_info(&token);
    };
    match render_panel(&profiler, &profile, &panel) {
        Ok(Some(html)) => Html(html).into_response(),
        Ok(None) => (
            StatusCode::NOT_FOUND,
            format!(
                "Panel \"{panel}\" is not available for token \"{}\".",
                profile.token()
            ),
        )
            .into_response(),
        Err(error) => (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()).into_response(),
    }
}

fn summary(profile: &Profile) -> Summary {
    let request = profile.collector::<RequestData>().ok();
    let status_text = request
        .as_ref()
        .map(|request| request.status_text.clone())
        .unwrap_or_default();
    let referer = request
        .as_ref()
        .and_then(|request| request.request_headers.get("referer"))
        .and_then(|values| values.first().cloned());
    Summary::new(profile, status_text, referer)
}

/// The page of `panel`, `None` when there is no such panel.
fn render_panel(
    profiler: &WebProfiler,
    profile: &Profile,
    panel: &str,
) -> askama::Result<Option<String>> {
    let token = profile.token();
    // The menu: every panel's `menu` block.
    let menu_page = Page::fragments(token);
    let mut menu = Vec::new();
    for name in panels::NAMES {
        if let Some(entry) = panels::build(name, &menu_page, profile, profiler) {
            let html = entry.menu()?;
            if !html.trim().is_empty() {
                menu.push(MenuEntry { name, html });
            }
        }
    }
    let mut page = Page::new(token, panel);
    page.menu = menu;
    page.summary = Some(summary(profile));
    panels::build(panel, &page, profile, profiler)
        .map(|selected| selected.page())
        .transpose()
}

#[derive(Template)]
#[template(path = "Profiler/info.html")]
struct Info<'a> {
    p: &'a Page,
    title: String,
    message: String,
}

/// `info.html.twig` for an unknown token.
fn render_info(token: &str) -> Response {
    let page = Page::new(token, "request");
    let (title, message) = if token == "latest" {
        (
            "There are no profiles".to_owned(),
            "No profiles found.".to_owned(),
        )
    } else {
        (
            "Token not found".to_owned(),
            format!("Token \"{token}\" not found."),
        )
    };
    match (Info {
        p: &page,
        title,
        message,
    })
    .render()
    {
        Ok(html) => (StatusCode::NOT_FOUND, Html(html)).into_response(),
        Err(error) => (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()).into_response(),
    }
}

/// Symfony's `excluded_ajax_paths`, as `json_encode` writes it.
pub const EXCLUDED_AJAX_PATHS: &str = r#""^\/((index|app(_[\\w]+)?)\\.php\/)?_wdt""#;

#[derive(Template)]
#[template(path = "Profiler/toolbar.html")]
struct Toolbar<'a> {
    p: &'a Page,
    items: Vec<String>,
}

#[derive(Template)]
#[template(path = "Profiler/toolbar_js.html")]
struct ToolbarJs<'a> {
    p: &'a Page,
}

async fn toolbar_styles() -> Response {
    (
        [(header::CONTENT_TYPE, "text/css; charset=UTF-8")],
        crate::assets::TOOLBAR_CSS,
    )
        .into_response()
}

/// `http://<Host>`: the toolbar's links are absolute, as Twig's `url()`.
fn base_url(headers: &HeaderMap) -> String {
    headers
        .get(header::HOST)
        .and_then(|host| host.to_str().ok())
        .map(|host| format!("http://{host}"))
        .unwrap_or_default()
}

/// `/_wdt/{token}`: Symfony's `ProfilerController::toolbarAction`.
async fn toolbar(
    State(profiler): State<Profiler>,
    Path(token): Path<String>,
    headers: HeaderMap,
) -> Response {
    let Some(profile) = read(profiler.storage.clone(), token).await else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let mut page = Page::fragments(profile.token());
    page.base_url = base_url(&headers);
    let mut items = Vec::new();
    for name in panels::TOOLBAR {
        let Some(panel) = panels::build(name, &page, &profile, &profiler) else {
            continue;
        };
        match panel.toolbar() {
            Ok(html) if !html.trim().is_empty() => items.push(html),
            Ok(_) => {}
            Err(error) => {
                return (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()).into_response();
            }
        }
    }
    match (Toolbar { p: &page, items }).render() {
        Ok(html) => Html(html).into_response(),
        Err(error) => (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()).into_response(),
    }
}

impl WebProfiler {
    /// Symfony's `WebDebugToolbarListener`: inserts the toolbar's loader
    /// before the last `</body>` of a profiled HTML page, and links the
    /// profile in `X-Debug-Token-Link`. Other responses pass unchanged.
    pub async fn inject_toolbar(request: &HeaderMap, response: Response) -> Response {
        let Some(token) = response
            .headers()
            .get("x-debug-token")
            .and_then(|token| token.to_str().ok())
            .map(str::to_owned)
        else {
            return response;
        };
        let base = base_url(request);
        let mut response = response;
        if let Ok(link) = HeaderValue::from_str(&format!("{base}/_profiler/{token}")) {
            response.headers_mut().insert("x-debug-token-link", link);
        }
        let is_html = response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.starts_with("text/html"));
        let is_xhr = request
            .get("x-requested-with")
            .is_some_and(|value| value == "XMLHttpRequest");
        let is_attachment = response
            .headers()
            .get(header::CONTENT_DISPOSITION)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.starts_with("attachment"));
        if !is_html || is_xhr || is_attachment || response.status().is_redirection() {
            return response;
        }
        let (mut parts, body) = response.into_parts();
        let bytes = match to_bytes(body, usize::MAX).await {
            Ok(bytes) => bytes,
            Err(error) => {
                return (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()).into_response();
            }
        };
        let Some(at) = rfind(&bytes, b"</body>") else {
            return Response::from_parts(parts, Body::from(bytes));
        };
        let mut page = Page::fragments(&token);
        page.base_url = base;
        let Ok(loader) = (ToolbarJs { p: &page }).render() else {
            return Response::from_parts(parts, Body::from(bytes));
        };
        let mut html = Vec::with_capacity(bytes.len() + loader.len() + 1);
        html.extend_from_slice(&bytes[..at]);
        html.extend_from_slice(loader.as_bytes());
        html.push(b'\n');
        html.extend_from_slice(&bytes[at..]);
        parts.headers.remove(header::CONTENT_LENGTH);
        Response::from_parts(parts, Body::from(html))
    }
}

fn rfind(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .rposition(|window| window == needle)
}

/// The filtered profiles, newest first, at most `search.limit`.
async fn find(storage: Storage, search: &Search) -> Vec<ProfileSummary> {
    let limit = search.limit;
    let all = tokio_blocking(move || storage.find(usize::MAX).ok())
        .await
        .unwrap_or_default();
    all.into_iter()
        .filter(|profile| search.matches(profile))
        .take(limit)
        .collect()
}

/// `/_profiler/`: the latest profiles, filtered by the query (Symfony's
/// `searchAction` and `searchResultsAction` in one page); a `token` goes
/// to its profile.
async fn search_results(
    State(profiler): State<Profiler>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let search = Search::from_query(&query);
    if !search.token.is_empty() {
        return Redirect::to(&format!("/_profiler/{}", search.token)).into_response();
    }
    // Console commands are not profiled: their tab lists nothing.
    let commands = query.get("type").is_some_and(|kind| kind == "command");
    let results = if commands {
        Vec::new()
    } else {
        find(profiler.storage.clone(), &search)
            .await
            .iter()
            .map(ResultRow::new)
            .collect()
    };
    let page = Page::new("latest", "");
    match (Results {
        p: &page,
        search,
        results,
        commands,
    })
    .render()
    {
        Ok(html) => Html(html).into_response(),
        Err(error) => (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()).into_response(),
    }
}
