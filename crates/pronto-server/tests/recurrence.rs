//! M12: repeating tasks and events.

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

fn id(v: &Value) -> String {
    v["id"].as_str().unwrap().to_owned()
}

async fn patch(s: &TestServer, t: &str, path: &str, body: Value) -> Value {
    let res = s.patch(path, t, body).await;
    assert_eq!(res.status, StatusCode::OK, "{path}: {}", res.body);
    res.body
}

/// `start` of each entry, in order.
fn starts(page: &Value) -> Vec<&str> {
    page["items"].as_array().unwrap().iter().map(|e| e["start"].as_str().unwrap()).collect()
}

#[sqlx::test]
async fn completing_a_weekly_task_moves_it_on(pool: PgPool) {
    let (s, t) = setup(pool).await;
    // Mondays; the deadline is the Wednesday after.
    let task = create(
        &s,
        &t,
        "tasks",
        json!({ "title": "Take out trash", "start": "2027-01-04T19:00:00", "due": "2027-01-06",
                "recurrence_rule": "freq=weekly;byday=mo" }),
    )
    .await;
    assert_eq!(task["recurrence_rule"], "FREQ=WEEKLY;BYDAY=MO", "stored in canonical form");
    assert_eq!(task["recurrence_from"], "schedule");
    assert_eq!(task["recurrence_id"], "2027-01-04T19:00:00");
    let url = format!("/api/v1/tasks/{}", id(&task));

    let done = patch(&s, &t, &url, json!({ "status": "done" })).await;
    assert_eq!(done["status"], "todo", "still open, for next week");
    assert_eq!(done["completed_at"], Value::Null);
    assert_eq!(done["start"], "2027-01-11T19:00:00");
    assert_eq!(done["due"], "2027-01-13", "the deadline keeps its distance");
    assert_eq!(done["recurrence_id"], "2027-01-11T19:00:00");

    // Skipping records a skip and moves on too.
    let skipped = patch(&s, &t, &url, json!({ "status": "cancelled" })).await;
    assert_eq!((skipped["status"].as_str(), skipped["start"].as_str()), (Some("todo"), Some("2027-01-18T19:00:00")));

    let history = s.get(&format!("{url}/checkins"), &t).await.body;
    let entries: Vec<(&str, &str)> = history
        .as_array()
        .unwrap()
        .iter()
        .map(|c| (c["day"].as_str().unwrap(), c["state"].as_str().unwrap()))
        .collect();
    assert_eq!(entries, [("2027-01-04", "done"), ("2027-01-11", "skipped")]);
    let me = s.get("/api/v1/me", &t).await.body;
    assert_eq!(history[0]["by_user"], me["user"]["id"]);

    // A preview of the next dates.
    let next = s.get(&format!("{url}/occurrences?to=2027-02-01"), &t).await.body;
    assert_eq!(next["occurrences"], json!(["2027-01-18T19:00:00", "2027-01-25T19:00:00", "2027-02-01T19:00:00"]));
}

#[sqlx::test]
async fn moving_one_occurrence_keeps_the_schedule(pool: PgPool) {
    let (s, t) = setup(pool).await;
    let task =
        create(&s, &t, "tasks", json!({ "title": "Gym", "start": "2027-01-04", "recurrence_rule": "FREQ=WEEKLY" }))
            .await;
    let url = format!("/api/v1/tasks/{}", id(&task));
    // This week, Tuesday instead.
    let moved = patch(&s, &t, &url, json!({ "start": "2027-01-05" })).await;
    assert_eq!(moved["recurrence_id"], "2027-01-04", "still this week's occurrence");
    let done = patch(&s, &t, &url, json!({ "status": "done" })).await;
    assert_eq!(done["start"], "2027-01-11", "next Monday, not next Tuesday");

    // Changing the rule re-anchors it on the current date.
    let re = patch(&s, &t, &url, json!({ "recurrence_rule": "FREQ=DAILY", "start": "2027-01-12" })).await;
    assert_eq!(re["recurrence_id"], "2027-01-12");
    // No longer repeating: completing completes it.
    let once = patch(&s, &t, &url, json!({ "recurrence_rule": null })).await;
    assert_eq!(once["recurrence_id"], Value::Null);
    let done = patch(&s, &t, &url, json!({ "status": "done" })).await;
    assert_eq!(done["status"], "done");
}

#[sqlx::test]
async fn count_ends_the_series_and_completion_counts_from_done(pool: PgPool) {
    let (s, t) = setup(pool).await;
    let twice = create(
        &s,
        &t,
        "tasks",
        json!({ "title": "Two lessons", "due": "2027-01-04", "recurrence_rule": "FREQ=WEEKLY;COUNT=2" }),
    )
    .await;
    let url = format!("/api/v1/tasks/{}", id(&twice));
    let first = patch(&s, &t, &url, json!({ "status": "done" })).await;
    assert_eq!((first["status"].as_str(), first["due"].as_str()), (Some("todo"), Some("2027-01-11")));
    assert_eq!(first["recurrence_rule"], "FREQ=WEEKLY;COUNT=1", "one left");
    let last = patch(&s, &t, &url, json!({ "status": "done" })).await;
    assert_eq!(last["status"], "done", "the series is over");
    assert!(last["completed_at"].is_string());

    // "Every 3 days after I last did it": from today, not from the due date.
    let plants = create(
        &s,
        &t,
        "tasks",
        json!({ "title": "Water plants", "due": "2026-01-01", "recurrence_rule": "FREQ=DAILY;INTERVAL=3",
                "recurrence_from": "completion" }),
    )
    .await;
    let done = patch(&s, &t, &format!("/api/v1/tasks/{}", id(&plants)), json!({ "status": "done" })).await;
    let in_three_days = jiff::tz::TimeZone::UTC
        .to_datetime(jiff::Timestamp::now())
        .date()
        .checked_add(jiff::ToSpan::days(3))
        .unwrap()
        .to_string();
    assert_eq!(done["due"], in_three_days.as_str());
}

#[sqlx::test]
async fn repeating_rules_are_checked(pool: PgPool) {
    let (s, t) = setup(pool).await;
    for (body, code) in [
        (json!({ "title": "x", "due": "2027-01-04", "recurrence_rule": "weekly" }), "invalid_recurrence_rule"),
        (json!({ "title": "x", "due": "2027-01-04", "recurrence_rule": "FREQ=HOURLY" }), "invalid_recurrence_rule"),
        (json!({ "title": "x", "recurrence_rule": "FREQ=DAILY" }), "recurrence_needs_date"),
    ] {
        let res = s.post("/api/v1/tasks", Some(&t), body.clone()).await;
        assert_eq!(res.body["error"]["code"], code, "{body}");
    }
    let task =
        create(&s, &t, "tasks", json!({ "title": "x", "due": "2027-01-04", "recurrence_rule": "FREQ=DAILY" })).await;
    let res = s.patch(&format!("/api/v1/tasks/{}", id(&task)), &t, json!({ "recurrence_id": "2027-01-04" })).await;
    assert_eq!(res.body["error"]["code"], "recurrence_id_needs_status");
    let res = s.patch(&format!("/api/v1/tasks/{}", id(&task)), &t, json!({ "recurrence_from": "never" })).await;
    assert_eq!(res.body["error"]["code"], "invalid_body");
}

#[sqlx::test]
async fn two_devices_completing_the_same_occurrence_move_it_once(pool: PgPool) {
    let s = TestServer::start(pool, SignupMode::Open).await;
    let laptop = s.signup("john").await;
    let phone = s.login("john", "password123", "Phone").await.body["token"].as_str().unwrap().to_owned();
    let task = create(
        &s,
        &laptop,
        "tasks",
        json!({ "title": "Vitamins", "due": "2027-01-04", "recurrence_rule": "FREQ=DAILY" }),
    )
    .await;
    let cursor = s.get("/api/v1/sync", &phone).await.body["cursor"].as_str().unwrap().to_owned();

    // Both devices tick off the 4th while offline, then sync.
    let at = |offset: i64, node: &str| format!("{:016}-0000-{node}", jiff::Timestamp::now().as_millisecond() + offset);
    for (token, node, offset) in [(&laptop, "laptop", 1000), (&phone, "phone", 2000)] {
        let res = s
            .post(
                "/api/v1/sync",
                Some(token),
                json!({ "mutations": [{ "id": 1, "op": "update", "kind": "task", "item_id": id(&task),
                        "at": at(offset, node), "fields": { "status": "done", "recurrence_id": "2027-01-04" } }] }),
            )
            .await;
        assert_eq!(res.status, StatusCode::OK, "{}", res.body);
    }
    let now = s.get(&format!("/api/v1/tasks/{}", id(&task)), &laptop).await.body;
    assert_eq!(now["due"], "2027-01-05", "moved on once, not twice");

    // The phone's pull brings the task and its check-in.
    let pull = s.get(&format!("/api/v1/sync?cursor={cursor}"), &phone).await.body;
    let checkins = pull["checkins"].as_array().unwrap();
    assert_eq!(checkins.len(), 1);
    assert_eq!((checkins[0]["day"].as_str(), checkins[0]["state"].as_str()), (Some("2027-01-04"), Some("done")));

    // A late tick for an earlier day is remembered without moving the task.
    let late = patch(
        &s,
        &laptop,
        &format!("/api/v1/tasks/{}", id(&task)),
        json!({ "status": "done", "recurrence_id": "2027-01-02" }),
    )
    .await;
    assert_eq!(late["due"], "2027-01-05");
    let days = s.get(&format!("/api/v1/tasks/{}/checkins", id(&task)), &laptop).await.body;
    assert_eq!(days.as_array().unwrap().len(), 2);

    // Deleting the task removes its check-ins, on devices too.
    let cursor =
        s.get(&format!("/api/v1/sync?cursor={cursor}"), &phone).await.body["cursor"].as_str().unwrap().to_owned();
    s.delete(&format!("/api/v1/tasks/{}", id(&task)), &laptop).await;
    let pull = s.get(&format!("/api/v1/sync?cursor={cursor}"), &phone).await.body;
    let kinds: Vec<&str> = pull["deleted"].as_array().unwrap().iter().map(|d| d["kind"].as_str().unwrap()).collect();
    assert!(kinds.contains(&"task") && kinds.iter().filter(|k| **k == "checkin").count() == 2, "{pull}");
}

#[sqlx::test]
async fn repeating_events_show_once_per_occurrence(pool: PgPool) {
    let (s, t) = setup(pool).await;
    let standup = create(
        &s,
        &t,
        "events",
        json!({ "title": "Standup", "start": "2027-01-04T09:00:00", "duration": "PT15M",
                "recurrence_rule": "FREQ=WEEKLY;BYDAY=MO,WE" }),
    )
    .await;
    let week = "/api/v1/events?from=2027-01-04&to=2027-01-10";
    let page = s.get(week, &t).await.body;
    assert_eq!(starts(&page), ["2027-01-04T09:00:00", "2027-01-06T09:00:00"]);
    assert_eq!(page["items"][1]["duration"], "PT15M", "each occurrence keeps its length");
    assert_eq!(page["items"][1]["recurrence_id"], "2027-01-06T09:00:00");
    assert_eq!(page["items"][1]["id"], id(&standup).as_str(), "entries share the series id");

    // Skip Wednesday; move next Monday's to 10:00 with an override.
    let url = format!("/api/v1/events/{}", id(&standup));
    patch(&s, &t, &url, json!({ "excluded_recurrence_ids": ["2027-01-06T09:00:00"] })).await;
    let moved = create(
        &s,
        &t,
        "events",
        json!({ "title": "Standup (late)", "start": "2027-01-11T10:00:00", "series_id": id(&standup),
                "recurrence_id": "2027-01-11T09:00:00" }),
    )
    .await;
    assert_eq!(moved["series_id"], id(&standup).as_str());
    let two_weeks = s.get("/api/v1/events?from=2027-01-04&to=2027-01-17", &t).await.body;
    assert_eq!(starts(&two_weeks), ["2027-01-04T09:00:00", "2027-01-11T10:00:00", "2027-01-13T09:00:00"]);

    // Overrides must be real occurrences, and stay tied to theirs.
    let res = s
        .post(
            "/api/v1/events",
            Some(&t),
            json!({ "title": "x", "start": "2027-01-12T09:00:00", "series_id": id(&standup), "recurrence_id": "2027-01-12T09:00:00" }),
        )
        .await;
    assert_eq!(res.body["error"]["code"], "invalid_override");
    let res =
        s.patch(&format!("/api/v1/events/{}", id(&moved)), &t, json!({ "recurrence_id": "2027-01-13T09:00:00" })).await;
    assert_eq!(res.body["error"]["code"], "invalid_body", "not part of an update");

    // Without a date range, the series is listed as stored.
    assert_eq!(s.get("/api/v1/events", &t).await.body["items"].as_array().unwrap().len(), 2);
    // Deleting the series deletes its override.
    s.delete(&url, &t).await;
    assert_eq!(s.get(&format!("/api/v1/events/{}", id(&moved)), &t).await.status, StatusCode::NOT_FOUND);
}

#[sqlx::test]
async fn events_in_a_time_zone_keep_their_local_time(pool: PgPool) {
    let (s, t) = setup(pool).await;
    // 09:00 in Berlin, daily, across the switch to summer time (28 March 2027).
    create(
        &s,
        &t,
        "events",
        json!({ "title": "Call", "start": "2027-03-27T09:00:00+01:00", "time_zone": "Europe/Berlin",
                "recurrence_rule": "FREQ=DAILY;COUNT=3" }),
    )
    .await;
    let page = s.get("/api/v1/events?from=2027-03-27&to=2027-03-31&time_zone=Europe/Berlin", &t).await.body;
    assert_eq!(starts(&page), ["2027-03-27T09:00:00", "2027-03-28T09:00:00", "2027-03-29T09:00:00"]);
}

#[sqlx::test]
async fn until_follows_the_start(pool: PgPool) {
    let (s, t) = setup(pool).await;
    // An all-day series ending at a time: stored as a date, as RFC 5545 asks.
    let e = create(
        &s,
        &t,
        "events",
        json!({ "title": "Course", "start": "2027-01-04", "recurrence_rule": "FREQ=WEEKLY;UNTIL=20270201T120000Z" }),
    )
    .await;
    assert_eq!(e["recurrence_rule"], "FREQ=WEEKLY;UNTIL=20270201");
    // A series in Berlin ending on a day: through that day, in UTC.
    let e = create(
        &s,
        &t,
        "events",
        json!({ "title": "Call", "start": "2027-01-04T09:00:00+01:00", "time_zone": "Europe/Berlin",
                "recurrence_rule": "FREQ=DAILY;UNTIL=20270110" }),
    )
    .await;
    assert_eq!(e["recurrence_rule"], "FREQ=DAILY;UNTIL=20270110T225959Z");
    // Moving it to an all-day start rewrites the end too.
    let url = format!("/api/v1/events/{}", id(&e));
    let moved = patch(&s, &t, &url, json!({ "start": "2027-01-04", "time_zone": null })).await;
    assert_eq!(moved["recurrence_rule"], "FREQ=DAILY;UNTIL=20270110");
}
