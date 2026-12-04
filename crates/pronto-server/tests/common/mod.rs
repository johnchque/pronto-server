//! Test harness: a Pronto server in a temp folder, driven over HTTP.
//!
//! Tests are `#[sqlx::test]` functions: each gets a fresh database on the
//! Postgres in `DATABASE_URL` (see `compose.dev.yaml`), passed in as a pool.
#![allow(dead_code)]

use std::path::PathBuf;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use pronto_server::config::{Config, SignupMode};
use serde_json::{Value, json};
use sqlx::PgPool;
use tempfile::TempDir;
use tower::ServiceExt;

pub struct TestServer {
    pub app: Router,
    pub dir: TempDir,
    pub pool: PgPool,
    pub signup: SignupMode,
}

pub struct Response {
    pub status: StatusCode,
    pub headers: axum::http::HeaderMap,
    pub body: Value,
}

impl Response {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).and_then(|v| v.to_str().ok())
    }
}

impl TestServer {
    pub async fn start(pool: PgPool, signup: SignupMode) -> Self {
        let dir = tempfile::tempdir().unwrap();
        Self::start_in(pool, dir, signup).await
    }

    pub async fn start_in(pool: PgPool, dir: TempDir, signup: SignupMode) -> Self {
        let app = app(pool.clone(), dir.path().to_path_buf(), signup).await;
        Self { app, dir, pool, signup }
    }

    /// A second server instance on the same database and folder, as when
    /// several servers run behind a load balancer.
    pub async fn second_instance(&self) -> Router {
        app(self.pool.clone(), self.dir.path().to_path_buf(), self.signup).await
    }

    /// Start a new server on the same database and folder, as after a restart.
    pub async fn restart(self) -> Self {
        Self::start_in(self.pool, self.dir, self.signup).await
    }

    pub async fn request(&self, method: &str, path: &str, token: Option<&str>, body: Option<Value>) -> Response {
        call(&self.app, method, path, token, body, &[]).await
    }

    /// Like `request`, with extra request headers.
    pub async fn send(
        &self,
        method: &str,
        path: &str,
        token: Option<&str>,
        body: Option<Value>,
        headers: &[(&str, &str)],
    ) -> Response {
        call(&self.app, method, path, token, body, headers).await
    }

    pub async fn get(&self, path: &str, token: &str) -> Response {
        self.request("GET", path, Some(token), None).await
    }

    pub async fn patch(&self, path: &str, token: &str, body: Value) -> Response {
        self.request("PATCH", path, Some(token), Some(body)).await
    }

    pub async fn delete(&self, path: &str, token: &str) -> Response {
        self.request("DELETE", path, Some(token), None).await
    }

    /// Absolute path of a file in the vault.
    pub fn vault(&self, rel: &str) -> PathBuf {
        self.dir.path().join("vault").join(rel)
    }

    pub fn read(&self, rel: &str) -> String {
        std::fs::read_to_string(self.vault(rel)).unwrap_or_else(|e| panic!("reading {rel}: {e}"))
    }

    pub async fn post(&self, path: &str, token: Option<&str>, body: Value) -> Response {
        self.request("POST", path, token, Some(body)).await
    }

    /// Sign up and return the token.
    pub async fn signup(&self, username: &str) -> String {
        let res =
            self.post("/api/v1/auth/signup", None, json!({ "username": username, "password": "password123" })).await;
        assert_eq!(res.status, StatusCode::CREATED, "{}", res.body);
        res.body["token"].as_str().unwrap().to_owned()
    }

    pub async fn login(&self, username: &str, password: &str, device: &str) -> Response {
        self.post(
            "/api/v1/auth/login",
            None,
            json!({ "username": username, "password": password, "device_name": device }),
        )
        .await
    }
}

async fn app(pool: PgPool, data_dir: PathBuf, signup: SignupMode) -> Router {
    let config = Config {
        database_url: String::new(),
        database_max_connections: 5,
        data_dir,
        bind: "127.0.0.1:0".parse().unwrap(),
        signup,
    };
    pronto_server::build_with(config, pool).await.unwrap()
}

/// Send a request to `app`.
pub async fn call(
    app: &Router,
    method: &str,
    path: &str,
    token: Option<&str>,
    body: Option<Value>,
    headers: &[(&str, &str)],
) -> Response {
    let mut req = Request::builder().method(method).uri(path);
    for (name, value) in headers {
        req = req.header(*name, *value);
    }
    if let Some(t) = token {
        req = req.header("authorization", format!("Bearer {t}"));
    }
    let req = match body {
        Some(b) => req.header("content-type", "application/json").body(Body::from(b.to_string())),
        None => req.body(Body::empty()),
    }
    .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let headers = res.headers().clone();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    Response { status, headers, body }
}
