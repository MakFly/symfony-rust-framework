//! US-1.3 (DEV-SFR-4): in `prod`, no response holds a stack trace or an SQL
//! message. The `debug` flag of the loaded environment drives the error
//! layer of `symfony-error`; `dev` shows the detail, proving the switch.

use std::collections::HashMap;
use std::fmt;
use std::fs;
use std::path::PathBuf;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use axum::routing::get;
use symfony_config::{AppEnv, Environment};
use symfony_error::{Error, ProblemLayer};
use tower::ServiceExt;

const SQL: &str = "SELECT * FROM users WHERE password = 'hunter2'";

#[derive(Debug)]
struct QueryFailed;

impl fmt::Display for QueryFailed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "SQLSTATE[42P01]: undefined table in {SQL}")
    }
}

impl std::error::Error for QueryFailed {}

async fn failing() -> Result<&'static str, Error> {
    Err(QueryFailed)?
}

/// `.env` selects `prod`; a real `APP_ENV` may override it. Each test owns
/// its directory, so parallel tests never rewrite a file another one reads.
async fn body_for(dir: &str, real: &[(&str, &str)]) -> (Environment, String) {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(dir);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join(".env"), "APP_ENV=prod\n").unwrap();
    let real: HashMap<String, String> = real
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    let env = Environment::load_from(real, &dir).unwrap();

    let router = Router::new()
        .route("/", get(failing))
        .layer(ProblemLayer::new(env.debug()));
    let response = router
        .oneshot(Request::get("/").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (env, String::from_utf8(bytes.to_vec()).unwrap())
}

#[tokio::test]
async fn prod_response_has_no_stack_trace_and_no_sql_message() {
    let (env, body) = body_for("prod_errors_prod", &[]).await;

    assert_eq!(env.app_env(), AppEnv::Prod);
    assert!(!env.debug());
    for leak in ["trace", "class", "detail", "SQLSTATE", "SELECT", "hunter2"] {
        assert!(!body.contains(leak), "prod body leaks {leak}: {body}");
    }
}

#[tokio::test]
async fn dev_response_shows_the_detail() {
    let (env, body) = body_for("prod_errors_dev", &[("APP_ENV", "dev")]).await;

    assert_eq!(env.app_env(), AppEnv::Dev);
    assert!(env.debug());
    assert!(body.contains("\"trace\""));
    assert!(body.contains(SQL));
}
