//! M4.5: edit conflicts (ETag / If-Match) and cross-cutting HTTP behaviour.

mod common;

use sqlx::PgPool;

use axum::http::StatusCode;
use common::TestServer;
use pronto_server::config::SignupMode;
use serde_json::{Value, json};

async fn setup(pool: PgPool) -> (TestServer, String) {
    let s = TestServer::start(pool, SignupMode::Closed).await;
    let token = s.signup("john").await;
    (s, token)
}

async fn create_task(s: &TestServer, token: &str, title: &str) -> Value {
    let res = s.post("/api/v1/tasks", Some(token), json!({ "title": title })).await;
    assert_eq!(res.status, StatusCode::CREATED);
    res.body
}

fn quoted(etag: &str) -> String {
    format!("\"{etag}\"")
}

#[sqlx::test]
async fn items_carry_an_etag_in_body_and_header(pool: PgPool) {
    let (s, t) = setup(pool).await;
    let task = create_task(&s, &t, "Water plants").await;
    let etag = task["etag"].as_str().unwrap();
    assert!(!etag.is_empty());

    let url = format!("/api/v1/tasks/{}", task["id"].as_str().unwrap());
    let got = s.get(&url, &t).await;
    assert_eq!(got.header("etag"), Some(quoted(etag).as_str()));
    assert_eq!(got.body["etag"], etag);

    let listed = s.get("/api/v1/tasks", &t).await.body;
    assert_eq!(listed["items"][0]["etag"], etag, "lists carry etags too");

    let changed = s.patch(&url, &t, json!({ "priority": "high" })).await;
    assert_ne!(changed.body["etag"], etag);
    assert_eq!(changed.header("etag"), Some(quoted(changed.body["etag"].as_str().unwrap()).as_str()));
}

#[sqlx::test]
async fn stale_if_match_is_rejected_instead_of_overwriting(pool: PgPool) {
    let (s, t) = setup(pool).await;
    let task = create_task(&s, &t, "Water plants").await;
    let url = format!("/api/v1/tasks/{}", task["id"].as_str().unwrap());
    let original = quoted(task["etag"].as_str().unwrap());

    // The phone edits first…
    let phone = s.send("PATCH", &url, Some(&t), Some(json!({ "priority": "high" })), &[("if-match", &original)]).await;
    assert_eq!(phone.status, StatusCode::OK);

    // …then the laptop, still holding the old etag, is refused.
    let laptop = s.send("PATCH", &url, Some(&t), Some(json!({ "priority": "low" })), &[("if-match", &original)]).await;
    assert_eq!(laptop.status, StatusCode::PRECONDITION_FAILED);
    assert_eq!(laptop.body["error"]["code"], "edit_conflict");
    assert_eq!(s.get(&url, &t).await.body["priority"], "high", "nothing was overwritten");

    // With the fresh etag it works. `*` and no header mean "no condition".
    let fresh = quoted(phone.body["etag"].as_str().unwrap());
    let retry = s.send("PATCH", &url, Some(&t), Some(json!({ "priority": "low" })), &[("if-match", &fresh)]).await;
    assert_eq!(retry.status, StatusCode::OK);
    let any = s.send("PATCH", &url, Some(&t), Some(json!({ "priority": "medium" })), &[("if-match", "*")]).await;
    assert_eq!(any.status, StatusCode::OK);
}

#[sqlx::test]
async fn edits_synced_from_other_devices_are_detected(pool: PgPool) {
    let (s, t) = setup(pool).await;
    let task = create_task(&s, &t, "Water plants").await;
    let id = task["id"].as_str().unwrap();
    let url = format!("/api/v1/tasks/{id}");
    let etag = quoted(task["etag"].as_str().unwrap());

    // Another device pushes an edit through sync.
    let at = format!("{:016}-0000-phone", jiff::Timestamp::now().as_millisecond() + 1000);
    let pushed = s
        .post(
            "/api/v1/sync",
            Some(&t),
            json!({ "mutations": [{ "id": 1, "op": "update", "kind": "task", "item_id": id, "at": at,
                    "fields": { "body": "Only the ferns.\n" } }] }),
        )
        .await;
    assert_eq!(pushed.body["results"][0]["status"], "applied", "{}", pushed.body);

    let res = s.send("PATCH", &url, Some(&t), Some(json!({ "priority": "low" })), &[("if-match", &etag)]).await;
    assert_eq!(res.status, StatusCode::PRECONDITION_FAILED);
    let del = s.send("DELETE", &url, Some(&t), None, &[("if-match", &etag)]).await;
    assert_eq!(del.status, StatusCode::PRECONDITION_FAILED);
    let now = s.get(&url, &t).await.body;
    assert_eq!(now["body"], "Only the ferns.\n", "not overwritten, not deleted");
}

#[sqlx::test]
async fn delete_with_current_etag(pool: PgPool) {
    let (s, t) = setup(pool).await;
    let task = create_task(&s, &t, "Water plants").await;
    let url = format!("/api/v1/tasks/{}", task["id"].as_str().unwrap());
    let etag = quoted(task["etag"].as_str().unwrap());
    let res = s.send("DELETE", &url, Some(&t), None, &[("if-match", &etag)]).await;
    assert_eq!(res.status, StatusCode::NO_CONTENT);
}

#[sqlx::test]
async fn if_none_match_answers_304(pool: PgPool) {
    let (s, t) = setup(pool).await;
    let task = create_task(&s, &t, "Water plants").await;
    let url = format!("/api/v1/tasks/{}", task["id"].as_str().unwrap());
    let etag = quoted(task["etag"].as_str().unwrap());

    let same = s.send("GET", &url, Some(&t), None, &[("if-none-match", &etag)]).await;
    assert_eq!(same.status, StatusCode::NOT_MODIFIED);
    assert_eq!(same.header("etag"), Some(etag.as_str()));

    s.patch(&url, &t, json!({ "priority": "high" })).await;
    let changed = s.send("GET", &url, Some(&t), None, &[("if-none-match", &etag)]).await;
    assert_eq!(changed.status, StatusCode::OK);
}

#[sqlx::test]
async fn every_response_has_a_request_id(pool: PgPool) {
    let s = TestServer::start(pool, SignupMode::Closed).await;
    let res = s.request("GET", "/api/v1/server", None, None).await;
    let id = res.header("x-request-id").expect("request id");
    assert_eq!(id.len(), 36, "a UUID: {id}");

    // A client-supplied id is kept, so logs can be correlated across systems.
    let res = s.send("GET", "/api/v1/server", None, None, &[("x-request-id", "phone-42")]).await;
    assert_eq!(res.header("x-request-id"), Some("phone-42"));

    // Errors get one too.
    let res = s.request("GET", "/api/v1/nope", None, None).await;
    assert!(res.header("x-request-id").is_some());
}

#[sqlx::test]
async fn security_headers(pool: PgPool) {
    let s = TestServer::start(pool, SignupMode::Closed).await;
    let res = s.request("GET", "/api/v1/server", None, None).await;
    assert_eq!(res.header("x-content-type-options"), Some("nosniff"));
    assert_eq!(res.header("x-frame-options"), Some("DENY"));
    assert_eq!(res.header("referrer-policy"), Some("no-referrer"));
    assert_eq!(res.header("cache-control"), Some("no-store"));
}

#[sqlx::test]
async fn responses_are_compressed_when_asked(pool: PgPool) {
    let s = TestServer::start(pool, SignupMode::Closed).await;
    let res = s.send("GET", "/api/v1/openapi.json", None, None, &[("accept-encoding", "gzip")]).await;
    assert_eq!(res.status, StatusCode::OK);
    assert_eq!(res.header("content-encoding"), Some("gzip"));
    let plain = s.request("GET", "/api/v1/openapi.json", None, None).await;
    assert_eq!(plain.header("content-encoding"), None);
}

#[sqlx::test]
async fn health_and_readiness(pool: PgPool) {
    let s = TestServer::start(pool, SignupMode::Closed).await;
    for path in ["/healthz", "/readyz"] {
        let res = s.request("GET", path, None, None).await;
        assert_eq!(res.status, StatusCode::OK, "{path}");
    }

    // The database goes away: still alive, no longer ready.
    s.pool.close().await;
    assert_eq!(s.request("GET", "/healthz", None, None).await.status, StatusCode::OK);
    assert_eq!(s.request("GET", "/readyz", None, None).await.status, StatusCode::SERVICE_UNAVAILABLE);
}
