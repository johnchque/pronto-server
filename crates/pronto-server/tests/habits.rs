//! M13: habits, check-ins, due days and streaks.

mod common;

use axum::http::StatusCode;
use common::TestServer;
use jiff::ToSpan;
use jiff::civil::Date;
use pronto_server::config::SignupMode;
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

fn today() -> Date {
    jiff::tz::TimeZone::UTC.to_datetime(jiff::Timestamp::now()).date()
}

fn ago(days: i64) -> String {
    today().checked_sub(days.days()).unwrap().to_string()
}

async fn create(s: &TestServer, t: &str, body: Value) -> Value {
    let res = s.post("/api/v1/habits", Some(t), body).await;
    assert_eq!(res.status, StatusCode::CREATED, "{}", res.body);
    res.body
}

async fn check_in(s: &TestServer, t: &str, habit: &Value, day: &str, body: Value) -> common::Response {
    s.request("PUT", &format!("/api/v1/habits/{}/checkins/{day}", habit["id"].as_str().unwrap()), Some(t), Some(body))
        .await
}

fn checkin_id(habit: &str, day: &str) -> String {
    let ns: Uuid = "1c4e7b2a-9f30-4d61-8a5e-0b7c2d94e613".parse().unwrap();
    Uuid::new_v5(&ns, format!("{habit}/{day}").as_bytes()).to_string()
}

#[sqlx::test]
async fn habits_are_items_with_a_schedule(pool: PgPool) {
    let s = TestServer::start(pool, SignupMode::Open).await;
    let t = s.signup("john").await;
    let water = create(&s, &t, json!({ "title": "Drink water", "goal": 8, "unit": "glasses" })).await;
    assert_eq!(water["recurrence_rule"], "FREQ=DAILY", "daily by default");
    assert_eq!((water["times"].clone(), water["archived"].clone()), (Value::Null, json!(false)));
    assert!(water["starts_on"].is_string());
    let gym = create(&s, &t, json!({ "title": "Gym", "times": 3, "period": "week", "starts_on": "2026-11-30" })).await;
    assert_eq!((gym["recurrence_rule"].clone(), gym["times"].clone()), (Value::Null, json!(3)));

    for (body, code) in [
        (json!({ "title": "x", "times": 3 }), "invalid_habit"),
        (json!({ "title": "x", "times": 9, "period": "week" }), "invalid_habit"),
        (json!({ "title": "x", "recurrence_rule": "FREQ=DAILY", "times": 2, "period": "week" }), "invalid_habit"),
        (json!({ "title": "x", "recurrence_rule": "often" }), "invalid_recurrence_rule"),
        (json!({ "title": "x", "due": "2026-12-01" }), "invalid_body"),
    ] {
        let res = s.post("/api/v1/habits", Some(&t), body.clone()).await;
        assert_eq!(res.body["error"]["code"], code, "{body}");
    }
    // Switching schedules: clear the other one in the same change.
    let url = format!("/api/v1/habits/{}", gym["id"].as_str().unwrap());
    let res = s.patch(&url, &t, json!({ "recurrence_rule": "FREQ=WEEKLY;BYDAY=MO,WE,FR" })).await;
    assert_eq!(res.body["error"]["code"], "invalid_habit");
    let res = s
        .patch(&url, &t, json!({ "recurrence_rule": "FREQ=WEEKLY;BYDAY=MO,WE,FR", "times": null, "period": null }))
        .await;
    assert_eq!(res.status, StatusCode::OK, "{}", res.body);
    // A habit field on a task is rejected; habits show in search and lists.
    let res = s.post("/api/v1/tasks", Some(&t), json!({ "title": "x", "goal": 3 })).await;
    assert_eq!(res.body["error"]["code"], "invalid_body");
    let found = s.get("/api/v1/search?q=water", &t).await.body;
    assert_eq!(found[0]["item"]["kind"], "habit");
    s.patch(&url, &t, json!({ "archived": true })).await;
    let active = s.get("/api/v1/habits?archived=false", &t).await.body;
    assert_eq!(active["items"].as_array().unwrap().len(), 1);
}

#[sqlx::test]
async fn check_ins_streaks_and_the_due_list(pool: PgPool) {
    let s = TestServer::start(pool, SignupMode::Open).await;
    let t = s.signup("john").await;
    let water = create(&s, &t, json!({ "title": "Drink water", "goal": 8, "starts_on": ago(5) })).await;
    let id = water["id"].as_str().unwrap();
    // 5 days ago … yesterday: done, done, skipped (sick), 6 of 8, done.
    for (days, body) in [
        (5, json!({ "state": "done", "amount": 8 })),
        (4, json!({ "state": "done" })),
        (3, json!({ "state": "skipped", "note": "sick" })),
        (2, json!({ "state": "done", "amount": 6 })),
        (1, json!({ "state": "done", "amount": 9 })),
    ] {
        let res = check_in(&s, &t, &water, &ago(days), body).await;
        assert_eq!(res.status, StatusCode::OK, "{}", res.body);
    }
    // Setting a day again replaces it.
    let res = check_in(&s, &t, &water, &ago(2), json!({ "state": "done", "amount": 8 })).await;
    assert_eq!(
        (res.body["amount"].clone(), res.body["id"].as_str()),
        (json!(8), Some(checkin_id(id, &ago(2)).as_str()))
    );

    let stats = s.get(&format!("/api/v1/habits/{id}/stats?time_zone=UTC"), &t).await.body;
    assert_eq!(stats["current_streak"], 4, "skipped days don't break it, today waits: {stats}");
    assert_eq!(
        (stats["done"].clone(), stats["skipped"].clone(), stats["missed"].clone()),
        (json!(4), json!(1), json!(0))
    );
    assert_eq!(stats["streak_unit"], "day");

    // Today's list shows it, without a check-in yet; then with one.
    let due = s.get("/api/v1/habits/due?time_zone=UTC", &t).await.body;
    assert_eq!(due["day"], today().to_string());
    assert_eq!((due["items"][0]["habit"]["id"].as_str(), due["items"][0]["checkin"].clone()), (Some(id), Value::Null));
    check_in(&s, &t, &water, &today().to_string(), json!({ "state": "done", "amount": 8 })).await;
    let due = s.get("/api/v1/habits/due?time_zone=UTC", &t).await.body;
    assert_eq!(due["items"][0]["checkin"]["state"], "done");

    let history = s.get(&format!("/api/v1/habits/{id}/checkins?from={}", ago(3)), &t).await.body;
    assert_eq!(history.as_array().unwrap().len(), 4);
    let res = s.delete(&format!("/api/v1/habits/{id}/checkins/{}", ago(3)), &t).await;
    assert_eq!(res.status, StatusCode::NO_CONTENT);
    let res = s.delete(&format!("/api/v1/habits/{id}/checkins/{}", ago(3)), &t).await;
    assert_eq!(res.status, StatusCode::NOT_FOUND);
    let res =
        check_in(&s, &t, &water, &today().checked_add(5.days()).unwrap().to_string(), json!({ "state": "done" })).await;
    assert_eq!(res.body["error"]["code"], "checkin_in_future");
}

#[sqlx::test]
async fn times_a_week_follows_the_week_start_setting(pool: PgPool) {
    let s = TestServer::start(pool, SignupMode::Open).await;
    let t = s.signup("john").await;
    // 2026-12-13 is a Sunday.
    let run = create(&s, &t, json!({ "title": "Run", "times": 2, "period": "week", "starts_on": "2026-11-30" })).await;
    check_in(&s, &t, &run, "2026-12-13", json!({ "state": "done" })).await;
    check_in(&s, &t, &run, "2026-12-14", json!({ "state": "done" })).await;
    // Monday weeks: Sunday the 13th belongs to the week before.
    let due = s.get("/api/v1/habits/due?day=2026-12-15", &t).await.body;
    assert_eq!(due["items"][0]["progress"], json!({ "done": 1, "target": 2 }));
    let res = s.patch("/api/v1/me/settings", &t, json!({ "week_start": "sunday" })).await;
    assert_eq!(res.body["week_start"], "sunday");
    // Sunday weeks: both count, the target is reached, nothing due on the 15th.
    let due = s.get("/api/v1/habits/due?day=2026-12-15", &t).await.body;
    assert_eq!(due["items"].as_array().unwrap().len(), 0, "{due}");
}

#[sqlx::test]
async fn check_ins_sync_and_respect_roles(pool: PgPool) {
    let s = TestServer::start(pool, SignupMode::Open).await;
    let john = s.signup("john").await;
    let ana = s.signup("ana").await;
    let home = s.post("/api/v1/spaces", Some(&john), json!({ "name": "Home" })).await.body;
    let space = home["id"].as_str().unwrap();
    s.post(
        &format!("/api/v1/spaces/{space}/members"),
        Some(&john),
        json!({ "username": "ana", "role": "contributor" }),
    )
    .await;
    let dog = create(&s, &john, json!({ "title": "Walk the dog", "space_id": space, "starts_on": ago(3) })).await;
    let habit = dog["id"].as_str().unwrap();
    let cursor = s.get("/api/v1/sync", &ana).await.body["cursor"].as_str().unwrap().to_owned();

    // Ana checks in from her phone, offline, then syncs.
    let day = ago(1);
    let at = format!("{:016}-0000-phone", jiff::Timestamp::now().as_millisecond());
    let push = |op: &str, at: &str, fields: Option<Value>| {
        json!({ "mutations": [{ "id": if op == "delete" { 2 } else { 1 }, "op": op, "kind": "checkin",
                "item_id": checkin_id(habit, &day), "at": at, "fields": fields }] })
    };
    let res = s
        .post(
            "/api/v1/sync",
            Some(&ana),
            push("update", &at, Some(json!({ "item_id": habit, "day": day, "state": "done" }))),
        )
        .await;
    assert_eq!(res.body["results"][0]["status"], "applied", "{}", res.body);
    let me = s.get("/api/v1/me", &ana).await.body;
    let history = s.get(&format!("/api/v1/habits/{habit}/checkins"), &john).await.body;
    assert_eq!(history[0]["by_user"], me["user"]["id"]);

    // The same day from John, with an older clock, loses.
    let old = format!("{:016}-0000-laptop", jiff::Timestamp::now().as_millisecond() - 60_000);
    let res = s
        .post(
            "/api/v1/sync",
            Some(&john),
            push("update", &old, Some(json!({ "item_id": habit, "day": day, "state": "skipped" }))),
        )
        .await;
    assert_eq!(res.body["results"][0]["status"], "superseded");
    // A wrong id is rejected.
    let res = s
        .post(
            "/api/v1/sync",
            Some(&ana),
            json!({ "mutations": [{ "id": 5, "op": "update", "kind": "checkin", "item_id": Uuid::now_v7(), "at": at,
                    "fields": { "item_id": habit, "day": day, "state": "done" } }] }),
        )
        .await;
    assert_eq!(res.body["results"][0]["error"]["code"], "invalid_mutation");

    // Ana's pull brings the check-in.
    let pull = s.get(&format!("/api/v1/sync?cursor={cursor}"), &ana).await.body;
    assert_eq!(pull["checkins"][0]["day"], day.as_str(), "{pull}");
    assert_eq!(pull["changed"], json!([]), "the habit itself didn't change");

    // John's own check-in: Ana (a contributor) can't remove it, but can
    // remove hers.
    let johns_day = ago(2);
    check_in(&s, &john, &dog, &johns_day, json!({ "state": "done" })).await;
    let res = s.delete(&format!("/api/v1/habits/{habit}/checkins/{johns_day}"), &ana).await;
    assert_eq!(res.status, StatusCode::FORBIDDEN);
    let now = format!("{:016}-0000-phone", jiff::Timestamp::now().as_millisecond() + 1000);
    let res = s.post("/api/v1/sync", Some(&ana), push("delete", &now, None)).await;
    assert_eq!(res.body["results"][0]["status"], "applied", "{}", res.body);
    let pull = s.get(&format!("/api/v1/sync?cursor={cursor}"), &ana).await.body;
    let deleted: Vec<&str> = pull["deleted"].as_array().unwrap().iter().map(|d| d["kind"].as_str().unwrap()).collect();
    assert_eq!(deleted, ["checkin"]);
}
