//! The web profiler (US-11.8, DEV-SFR-82): the `/_profiler` pages and the
//! debug toolbar, served by the debug kernel.

use std::collections::HashMap;
use std::path::Path;

use profiler_app::routes;
use symfony::Kernel;
use symfony::axum::Router;
use symfony::axum::http::{Method, header};
use symfony::config::Environment;
use symfony::container::Overrides;
use symfony::test::Client;

/// The panels of Symfony's WebProfilerBundle with the webapp pack.
const PANELS: [&str; 20] = [
    "request",
    "time",
    "validator",
    "form",
    "exception",
    "logger",
    "events",
    "router",
    "cache",
    "translation",
    "security",
    "twig",
    "http_client",
    "db",
    "dump",
    "messenger",
    "mailer",
    "notifier",
    "serializer",
    "config",
];

fn kernel_with(test: &str, debug: &str) -> Kernel<profiler_app::Container> {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join("web-profiler")
        .join(test);
    let _ = std::fs::remove_dir_all(&dir);
    let vars: HashMap<String, String> = [
        ("APP_DEBUG".to_owned(), debug.to_owned()),
        ("APP_CACHE_DIR".to_owned(), dir.display().to_string()),
    ]
    .into();
    let env =
        Environment::load_from(vars, env!("CARGO_MANIFEST_DIR")).expect("the environment loads");
    Kernel::boot_with(env, routes(), &Overrides::new()).expect("the kernel boots")
}

fn app_with(test: &str, debug: &str) -> Router {
    kernel_with(test, debug).router()
}

fn pages_app() -> Router {
    app_with("pages", "1")
}

fn panels_app() -> Router {
    app_with("panels", "1")
}

fn toolbar_app() -> Router {
    app_with("toolbar", "1")
}

fn assets_app() -> Router {
    app_with("assets", "1")
}

fn no_debug_app() -> Router {
    app_with("no-debug", "0")
}

/// Requests `uri` and returns the token of its stored profile.
async fn profiled(client: &Client, uri: &str) -> String {
    let response = client.request(Method::GET, uri).await;
    let token = response.headers()["x-debug-token"]
        .to_str()
        .unwrap()
        .to_owned();
    client
        .get_profile()
        .await
        .expect("the request was profiled");
    token
}

/// Criterion 1: the routes of the WebProfilerBundle answer in debug mode.
#[symfony::test(app = pages_app)]
async fn profiler_routes_answer_in_debug_mode(client: Client) {
    let token = profiled(&client, "/timed/42").await;

    // The list of profiles is at `/_profiler/`, the filters in the query.
    client
        .request(Method::GET, "/_profiler")
        .await
        .assert_response_redirects(Some("/_profiler/"), Some(308));
    let results = client.request(Method::GET, "/_profiler/").await;
    results.assert_response_is_successful();
    assert!(
        results.text().contains("1 results found"),
        "{}",
        results.text()
    );
    assert!(
        results
            .text()
            .contains(&format!("<a href=\"/_profiler/{token}\">{token}</a>"))
    );
    let filtered = client.request(Method::GET, "/_profiler/?method=POST").await;
    assert!(filtered.text().contains("No results found"));
    client
        .request(Method::GET, &format!("/_profiler/?token={token}"))
        .await
        .assert_response_redirects(Some(&format!("/_profiler/{token}")), None);

    for uri in [
        format!("/_profiler/{token}?panel=request"),
        "/_profiler/latest".to_owned(),
    ] {
        let page = client.request(Method::GET, &uri).await;
        page.assert_response_is_successful();
        assert!(page.text().contains(&format!("<dd>{token}</dd>")), "{uri}");
    }

    let toolbar = client.request(Method::GET, &format!("/_wdt/{token}")).await;
    toolbar.assert_response_is_successful();
    assert!(
        toolbar
            .text()
            .contains(&format!("id=\"sfToolbarMainContent-{token}\""))
    );
    let styles = client.request(Method::GET, "/_wdt/styles").await;
    assert_eq!(
        styles.headers()[header::CONTENT_TYPE],
        "text/css; charset=UTF-8"
    );
    assert!(styles.text().contains(".sf-toolbar"));

    client
        .request(Method::GET, "/_profiler/abcdef")
        .await
        .assert_response_status_code_same(404);
}

/// Criterion 1: outside debug mode, nothing is served.
#[symfony::test(app = no_debug_app)]
async fn profiler_routes_are_absent_outside_debug_mode(client: Client) {
    for uri in ["/_profiler/", "/_profiler/latest", "/_wdt/styles"] {
        client
            .request(Method::GET, uri)
            .await
            .assert_response_status_code_same(404);
    }
}

/// Criterion 2: the pages are the WebProfilerBundle's: its layout, header,
/// summary, settings and stylesheet, with its font.
#[symfony::test(app = assets_app)]
async fn pages_are_the_web_profiler_bundle_markup(client: Client) {
    let token = profiled(&client, "/timed/42").await;
    let html = client
        .request(Method::GET, &format!("/_profiler/{token}"))
        .await
        .text();
    for expected in [
        "<title>Symfony Rust Profiler</title>",
        "</span> Symfony Rust Profiler</a></h1>",
        "<h1><a href=\"/_profiler/\">",
        "<div id=\"summary\">",
        "<span class=\"status-response-status-code\">200</span>",
        "id=\"profiler-settings\"",
        "url('/_profiler/font/JetBrainsMono.woff2') format('woff2')",
        "class SymfonyProfiler",
    ] {
        assert!(html.contains(expected), "no {expected}");
    }
    let font = client
        .request(Method::GET, "/_profiler/font/JetBrainsMono.woff2")
        .await;
    assert_eq!(font.headers()[header::CONTENT_TYPE], "font/woff2");
    assert_eq!(&font.body()[..4], b"wOF2");
}

/// Criterion 3: every panel of the bundle is in the menu and renders.
#[symfony::test(app = panels_app)]
async fn every_panel_of_the_bundle_is_present(client: Client) {
    let token = profiled(&client, "/timed/42").await;
    for panel in PANELS {
        let page = client
            .request(Method::GET, &format!("/_profiler/{token}?panel={panel}"))
            .await;
        page.assert_response_is_successful();
        let html = page.text();
        assert!(
            html.contains(&format!("<li class=\"{panel} selected\">")),
            "{panel} is not the selected menu entry"
        );
        for other in PANELS {
            assert!(
                html.contains(&format!("<li class=\"{other} ")),
                "{other} is not in the menu of {panel}"
            );
        }
    }
}

/// Criterion 4: the toolbar goes into HTML pages, before `</body>`, and
/// nowhere else.
#[symfony::test(app = toolbar_app)]
async fn toolbar_is_injected_in_html_pages_only(client: Client) {
    let page = client.request(Method::GET, "/page").await;
    let token = page.headers()["x-debug-token"].to_str().unwrap().to_owned();
    let html = page.text();
    let toolbar = html
        .find("<!-- START of Symfony Web Debug Toolbar -->")
        .expect("injected");
    assert!(toolbar < html.rfind("</body>").unwrap());
    assert!(html.contains(&format!("Sfjs.loadToolbar('{token}');")));
    assert!(page.headers().contains_key("x-debug-token-link"));

    let text = client.request(Method::GET, "/timed/42").await;
    assert!(text.headers().contains_key("x-debug-token"));
    assert!(!text.text().contains("Symfony Web Debug Toolbar"));
}
