//! M14: one time model (local time + IANA zone, ISO 8601 durations, UTC
//! instants) and the iCalendar vocabulary.

mod common;

use axum::http::StatusCode;
use common::TestServer;
use pronto_server::config::SignupMode;
use serde_json::{Value, json};
use sqlx::PgPool;

async fn setup(pool: PgPool) -> (TestServer, String) {
    let s = TestServer::start(pool, SignupMode::Open).await;
    let t = s.signup("john").await;
    (s, t)
}

async fn create(s: &TestServer, t: &str, collection: &str, body: Value) -> Value {
    let res = s.post(&format!("/api/v1/{collection}"), Some(t), body).await;
    assert_eq!(res.status, StatusCode::CREATED, "{collection}: {}", res.body);
    res.body
}

fn starts(page: &Value) -> Vec<&str> {
    page["items"].as_array().unwrap().iter().map(|e| e["start"].as_str().unwrap()).collect()
}

#[sqlx::test]
async fn instants_in_local_time_out(pool: PgPool) {
    let (s, t) = setup(pool).await;
    // Without a zone anywhere: UTC, kept on the item.
    let e = create(&s, &t, "events", json!({ "title": "Call", "start": "2026-12-05T08:00:00Z" })).await;
    assert_eq!((e["start"].as_str(), e["time_zone"].as_str()), (Some("2026-12-05T08:00:00"), Some("UTC")));
    // With the user's zone setting.
    s.patch("/api/v1/me/settings", &t, json!({ "time_zone": "Europe/Berlin" })).await;
    let e = create(&s, &t, "events", json!({ "title": "Call", "start": "2026-12-05T08:00:00Z" })).await;
    assert_eq!((e["start"].as_str(), e["time_zone"].as_str()), (Some("2026-12-05T09:00:00"), Some("Europe/Berlin")));
    // The item's own zone wins, written canonically.
    let e = create(
        &s,
        &t,
        "events",
        json!({ "title": "Call", "start": "2026-07-05T13:00:00+00:00", "time_zone": "america/new_york" }),
    )
    .await;
    assert_eq!((e["start"].as_str(), e["time_zone"].as_str()), (Some("2026-07-05T09:00:00"), Some("America/New_York")));
    // Floating stays floating.
    let task = create(&s, &t, "tasks", json!({ "title": "Stretch", "start": "2026-12-05T07:30" })).await;
    assert_eq!((task["start"].as_str(), task["time_zone"].clone()), (Some("2026-12-05T07:30:00"), Value::Null));
    // Instants are UTC.
    let done =
        s.patch(&format!("/api/v1/tasks/{}", task["id"].as_str().unwrap()), &t, json!({ "status": "done" })).await;
    assert!(done.body["completed_at"].as_str().unwrap().ends_with('Z'));
}

#[sqlx::test]
async fn events_have_a_duration_and_a_uid(pool: PgPool) {
    let (s, t) = setup(pool).await;
    let holiday = create(&s, &t, "events", json!({ "title": "Holiday", "start": "2026-12-24" })).await;
    assert_eq!(holiday["duration"], "P1D", "all day: one day by default");
    let pinged = create(&s, &t, "events", json!({ "title": "Ping", "start": "2026-12-24T10:00" })).await;
    assert_eq!(pinged["duration"], "PT0S", "a moment by default");
    assert_eq!(pinged["uid"], pinged["id"]);
    let trip = create(&s, &t, "events", json!({ "title": "Trip", "start": "2026-12-27", "duration": "P3D" })).await;
    let days = s.get("/api/v1/events?from=2026-12-29&to=2026-12-31", &t).await.body;
    assert_eq!(days["items"][0]["id"], trip["id"], "covers its last day");
    let after = s.get("/api/v1/events?from=2026-12-30&to=2026-12-31", &t).await.body;
    assert!(after["items"].as_array().unwrap().is_empty(), "the end is exclusive");

    // An event from another calendar keeps its UID; it can't change later.
    let imported = create(
        &s,
        &t,
        "events",
        json!({ "title": "Board meeting", "start": "2027-01-10T15:00", "uid": "040000008200E00074C5B7101A82E008@example.com" }),
    )
    .await;
    assert_eq!(imported["uid"], "040000008200E00074C5B7101A82E008@example.com");
    let res =
        s.patch(&format!("/api/v1/events/{}", imported["id"].as_str().unwrap()), &t, json!({ "uid": "other" })).await;
    assert_eq!(res.body["error"]["code"], "invalid_body", "not part of an update");
}

#[sqlx::test]
async fn extra_dates_join_the_rule(pool: PgPool) {
    let (s, t) = setup(pool).await;
    // Mondays, plus one Thursday (iCal RDATE).
    create(
        &s,
        &t,
        "events",
        json!({ "title": "Class", "start": "2027-01-04T18:00", "duration": "PT1H",
                "recurrence_rule": "FREQ=WEEKLY;COUNT=2", "recurrence_dates": ["2027-01-07T18:00"] }),
    )
    .await;
    let page = s.get("/api/v1/events?from=2027-01-01&to=2027-01-31", &t).await.body;
    assert_eq!(starts(&page), ["2027-01-04T18:00:00", "2027-01-07T18:00:00", "2027-01-11T18:00:00"]);

    // Tasks move on along their rule only.
    let res = s
        .post(
            "/api/v1/tasks",
            Some(&t),
            json!({ "title": "Backup", "start": "2027-01-04", "recurrence_rule": "FREQ=MONTHLY",
                    "recurrence_dates": ["2027-01-20"] }),
        )
        .await;
    assert_eq!(res.body["error"]["code"], "invalid_body");
}

#[sqlx::test]
async fn a_tasks_history_can_be_corrected(pool: PgPool) {
    let (s, t) = setup(pool).await;
    let task =
        create(&s, &t, "tasks", json!({ "title": "Vitamins", "due": "2026-12-01", "recurrence_rule": "FREQ=DAILY" }))
            .await;
    let id = task["id"].as_str().unwrap();
    s.patch(&format!("/api/v1/tasks/{id}"), &t, json!({ "status": "done" })).await;
    // "Done" by mistake: remove it. Forgot to tick a day: add it.
    let res = s.delete(&format!("/api/v1/tasks/{id}/checkins/2026-12-01"), &t).await;
    assert_eq!(res.status, StatusCode::NO_CONTENT);
    let res = s
        .request("PUT", &format!("/api/v1/tasks/{id}/checkins/2026-11-30"), Some(&t), Some(json!({ "state": "done" })))
        .await;
    assert_eq!(res.status, StatusCode::OK, "{}", res.body);
    assert!(res.body["recorded_at"].as_str().unwrap().ends_with('Z'));
    let history = s.get(&format!("/api/v1/tasks/{id}/checkins"), &t).await.body;
    let days: Vec<&str> = history.as_array().unwrap().iter().map(|c| c["day"].as_str().unwrap()).collect();
    assert_eq!(days, ["2026-11-30"]);
    let now = s.get(&format!("/api/v1/tasks/{id}"), &t).await.body;
    assert_eq!(now["due"], "2026-12-02", "corrections don't move the task");
    // Notes have no check-ins.
    let note = create(&s, &t, "notes", json!({ "title": "x" })).await;
    let res = s
        .request(
            "PUT",
            &format!("/api/v1/tasks/{}/checkins/2026-11-30", note["id"].as_str().unwrap()),
            Some(&t),
            Some(json!({ "state": "done" })),
        )
        .await;
    assert_eq!(res.status, StatusCode::NOT_FOUND);
}

#[sqlx::test]
async fn settings_use_time_zone(pool: PgPool) {
    let (s, t) = setup(pool).await;
    let res = s.patch("/api/v1/me/settings", &t, json!({ "time_zone": "europe/berlin" })).await;
    assert_eq!(res.status, StatusCode::OK, "{}", res.body);
    assert_eq!(res.body["time_zone"], "europe/berlin");
    let res = s.patch("/api/v1/me/settings", &t, json!({ "timezone": "Europe/Berlin" })).await;
    assert_eq!(res.body["error"]["code"], "invalid_body", "the old name is gone");
    let res = s.patch("/api/v1/me/settings", &t, json!({ "time_zone": "Mars/Olympus" })).await;
    assert_eq!(res.body["error"]["code"], "invalid_time_zone");
}
