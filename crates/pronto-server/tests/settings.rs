//! `/me/settings`: a user's settings, synced across their devices.

mod common;

use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use common::TestServer;
use http_body_util::BodyExt;
use pronto_server::config::SignupMode;
use serde_json::{Value, json};
use sqlx::PgPool;
use tower::ServiceExt;

async fn setup(pool: PgPool) -> (TestServer, String, String) {
    let s = TestServer::start(pool, SignupMode::Open).await;
    let res = s
        .post(
            "/api/v1/auth/signup",
            None,
            json!({ "username": "john", "password": "password123", "device_name": "Laptop" }),
        )
        .await;
    let laptop = res.body["token"].as_str().unwrap().to_owned();
    let phone = s.login("john", "password123", "Phone").await.body["token"].as_str().unwrap().to_owned();
    (s, laptop, phone)
}

/// A clock value `offset_ms` from now, made on `node`.
fn at(offset_ms: i64, node: &str) -> String {
    format!("{:016}-0000-{node}", jiff::Timestamp::now().as_millisecond() + offset_ms)
}

async fn pull(s: &TestServer, token: &str, cursor: Option<&str>) -> Value {
    let url = cursor.map_or_else(|| "/api/v1/sync".to_owned(), |c| format!("/api/v1/sync?cursor={c}"));
    let res = s.get(&url, token).await;
    assert_eq!(res.status, StatusCode::OK, "{}", res.body);
    res.body
}

#[sqlx::test]
async fn defaults_then_changes(pool: PgPool) {
    let (s, t, _) = setup(pool).await;
    let res = s.get("/api/v1/me/settings", &t).await;
    assert_eq!(res.status, StatusCode::OK);
    assert_eq!(res.body["theme"], "system");
    assert_eq!(res.body["time_zone"], Value::Null);
    assert_eq!(res.body["updated_at"], Value::Null);
    let etag = res.header("etag").unwrap().to_owned();

    let res = s.patch("/api/v1/me/settings", &t, json!({ "theme": "dark", "time_zone": "Europe/Berlin" })).await;
    assert_eq!(res.status, StatusCode::OK, "{}", res.body);
    assert_eq!((res.body["theme"].as_str(), res.body["time_zone"].as_str()), (Some("dark"), Some("Europe/Berlin")));
    assert!(res.body["updated_at"].is_string());

    // Absent keeps, null goes back to the default.
    let res = s.patch("/api/v1/me/settings", &t, json!({ "time_zone": null })).await;
    assert_eq!((res.body["theme"].as_str(), &res.body["time_zone"]), (Some("dark"), &Value::Null));
    let res = s.patch("/api/v1/me/settings", &t, json!({ "theme": null })).await;
    assert_eq!(res.body["theme"], "system");
    let res = s.patch("/api/v1/me/settings", &t, json!({ "theme": "dark" })).await;
    assert_eq!(res.body["theme"], "dark");

    // An old etag can't overwrite.
    let stale = s
        .send("PATCH", "/api/v1/me/settings", Some(&t), Some(json!({ "theme": "light" })), &[("if-match", &etag)])
        .await;
    assert_eq!(stale.status, StatusCode::PRECONDITION_FAILED);
    assert_eq!(s.get("/api/v1/me/settings", &t).await.body["theme"], "dark");

    // Settings are per person.
    let ana = s.signup("ana").await;
    assert_eq!(s.get("/api/v1/me/settings", &ana).await.body["theme"], "system");
}

#[sqlx::test]
async fn validation(pool: PgPool) {
    let (s, t, _) = setup(pool).await;
    for (body, code) in [
        (json!({ "time_zone": "Mars/Olympus" }), "invalid_time_zone"),
        (json!({ "theme": "purple" }), "invalid_body"),
        (json!({ "language": "de" }), "invalid_body"),
    ] {
        let res = s.patch("/api/v1/me/settings", &t, body.clone()).await;
        assert_eq!(res.status, StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(res.body["error"]["code"], code, "{body}");
    }
    assert_eq!(s.get("/api/v1/me/settings", &t).await.body["etag"], "0", "nothing was written");

    // Zone names are matched case-insensitively and stored as written.
    let res = s.patch("/api/v1/me/settings", &t, json!({ "time_zone": "europe/berlin" })).await;
    assert_eq!(res.status, StatusCode::OK, "{}", res.body);
}

#[sqlx::test]
async fn lists_use_the_timezone_setting(pool: PgPool) {
    let (s, t, _) = setup(pool).await;
    // 23:30 UTC on the 5th is already the 6th in Berlin.
    s.post("/api/v1/tasks", Some(&t), json!({ "title": "Late call", "start": "2026-12-05T23:30:00Z" })).await;
    let on_the_6th = "/api/v1/tasks?from=2026-12-06&to=2026-12-06";
    let titles = |v: &Value| v["items"].as_array().unwrap().len();

    assert_eq!(titles(&s.get(on_the_6th, &t).await.body), 0, "UTC without a setting");
    s.patch("/api/v1/me/settings", &t, json!({ "time_zone": "Europe/Berlin" })).await;
    assert_eq!(titles(&s.get(on_the_6th, &t).await.body), 1, "the setting applies");
    assert_eq!(titles(&s.get(&format!("{on_the_6th}&time_zone=UTC"), &t).await.body), 0, "an explicit tz wins");
}

#[sqlx::test]
async fn settings_sync_between_devices(pool: PgPool) {
    let (s, laptop, phone) = setup(pool).await;
    let full = pull(&s, &phone, None).await;
    assert_eq!(full["settings"]["theme"], "system", "a full sync always has them");
    let cursor = full["cursor"].as_str().unwrap().to_owned();
    assert_eq!(pull(&s, &phone, Some(&cursor)).await["settings"], Value::Null, "unchanged: not sent");

    s.patch("/api/v1/me/settings", &laptop, json!({ "theme": "dark" })).await;
    let changed = pull(&s, &phone, Some(&cursor)).await;
    assert_eq!(changed["reset"], false);
    assert_eq!(changed["settings"]["theme"], "dark");
    let cursor = changed["cursor"].as_str().unwrap().to_owned();
    assert_eq!(pull(&s, &phone, Some(&cursor)).await["settings"], Value::Null, "sent once");

    // The phone changed the theme offline before the laptop did: older loses.
    let res = s
        .post(
            "/api/v1/sync",
            Some(&phone),
            json!({ "mutations": [], "settings": { "at": at(-60_000, "phone"), "fields": { "theme": "light" } } }),
        )
        .await;
    assert_eq!(res.status, StatusCode::OK, "{}", res.body);
    assert_eq!(res.body["settings"]["status"], "superseded");
    assert_eq!(res.body["settings"]["ignored"], json!(["theme"]));

    // A newer edit wins, per setting.
    let res = s
        .post(
            "/api/v1/sync",
            Some(&phone),
            json!({ "mutations": [], "settings": { "at": at(1000, "phone"),
                    "fields": { "theme": "light", "time_zone": "Europe/Lisbon" } } }),
        )
        .await;
    assert_eq!(res.body["settings"]["status"], "applied");
    let now = s.get("/api/v1/me/settings", &laptop).await.body;
    assert_eq!((now["theme"].as_str(), now["time_zone"].as_str()), (Some("light"), Some("Europe/Lisbon")));

    let bad = s
        .post(
            "/api/v1/sync",
            Some(&phone),
            json!({ "mutations": [], "settings": { "at": at(2000, "phone"), "fields": { "time_zone": "Nowhere" } } }),
        )
        .await;
    assert_eq!(bad.body["settings"]["status"], "rejected");
    assert_eq!(bad.body["settings"]["error"]["code"], "invalid_time_zone");
}

#[sqlx::test]
async fn devices_hear_about_settings_changes(pool: PgPool) {
    let (s, laptop, phone) = setup(pool).await;
    let req = Request::builder()
        .uri("/api/v1/sync/events")
        .header("authorization", format!("Bearer {phone}"))
        .body(Body::empty())
        .unwrap();
    let mut body = s.app.clone().oneshot(req).await.unwrap().into_body();

    s.patch("/api/v1/me/settings", &laptop, json!({ "theme": "dark" })).await;
    let frame =
        tokio::time::timeout(Duration::from_secs(5), body.frame()).await.expect("an event within 5s").unwrap().unwrap();
    let text = String::from_utf8(frame.into_data().unwrap().to_vec()).unwrap();
    assert_eq!(text, "event: changes\ndata: {\"settings\":true}\n\n");
}
