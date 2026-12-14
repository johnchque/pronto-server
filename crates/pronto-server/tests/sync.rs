//! M7: sync. Two devices (a laptop and a phone) edit, sometimes offline, and
//! must end up with the same merged state, without losing anyone's text.

mod common;

use sqlx::PgPool;

use std::collections::HashSet;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use pronto_server::config::SignupMode;
use serde_json::{Value, json};
use tower::ServiceExt;

use common::TestServer;

struct Setup {
    s: TestServer,
    laptop: String,
    phone: String,
}

async fn setup(pool: PgPool) -> Setup {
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
    Setup { s, laptop, phone }
}

fn now_ms() -> i64 {
    jiff::Timestamp::now().as_millisecond()
}

/// A clock value `offset_ms` from now, made on `node`. Items created in a
/// test are stamped "now", so edits meant to win use a positive offset.
fn at(offset_ms: i64, node: &str) -> String {
    format!("{:016}-0000-{node}", now_ms() + offset_ms)
}

async fn pull(s: &TestServer, token: &str, cursor: Option<&str>) -> Value {
    let url = match cursor {
        Some(c) => format!("/api/v1/sync?cursor={c}"),
        None => "/api/v1/sync".to_owned(),
    };
    let res = s.get(&url, token).await;
    assert_eq!(res.status, StatusCode::OK, "{}", res.body);
    res.body
}

async fn push(s: &TestServer, token: &str, mutations: Value) -> Value {
    let res = s.post("/api/v1/sync", Some(token), json!({ "mutations": mutations })).await;
    assert_eq!(res.status, StatusCode::OK, "{}", res.body);
    res.body
}

fn changed_titles(pull: &Value) -> Vec<&str> {
    pull["changed"].as_array().unwrap().iter().map(|i| i["title"].as_str().unwrap()).collect()
}

async fn create_task(s: &TestServer, token: &str, title: &str) -> String {
    let res = s.post("/api/v1/tasks", Some(token), json!({ "title": title })).await;
    assert_eq!(res.status, StatusCode::CREATED);
    res.body["id"].as_str().unwrap().to_owned()
}

#[sqlx::test]
async fn full_then_incremental_pulls(pool: PgPool) {
    let Setup { s, laptop, phone } = setup(pool).await;
    let task = create_task(&s, &laptop, "Buy milk").await;
    s.post("/api/v1/notes", Some(&laptop), json!({ "title": "Ideas", "body": "Lots." })).await;

    let first = pull(&s, &phone, None).await;
    assert_eq!(first["reset"], true);
    let mut titles = changed_titles(&first);
    titles.sort();
    assert_eq!(titles, ["Buy milk", "Ideas"]);
    let note = first["changed"].as_array().unwrap().iter().find(|i| i["title"] == "Ideas").unwrap();
    assert_eq!(
        (note["kind"].as_str(), note["body"].as_str()),
        (Some("note"), Some("Lots.")),
        "full items, with bodies"
    );
    assert_eq!(first["has_more"], false);
    let cursor = first["cursor"].as_str().unwrap().to_owned();

    let nothing = pull(&s, &phone, Some(&cursor)).await;
    assert_eq!(nothing["reset"], false);
    assert!(changed_titles(&nothing).is_empty());

    s.patch(&format!("/api/v1/tasks/{task}"), &laptop, json!({ "priority": "high" })).await;
    let one = pull(&s, &phone, Some(nothing["cursor"].as_str().unwrap())).await;
    assert_eq!(changed_titles(&one), ["Buy milk"]);
    assert_eq!(one["changed"][0]["priority"], "high");

    s.delete(&format!("/api/v1/tasks/{task}"), &laptop).await;
    let gone = pull(&s, &phone, Some(one["cursor"].as_str().unwrap())).await;
    assert_eq!(gone["deleted"], json!([{ "id": task, "kind": "task" }]));
}

#[sqlx::test]
async fn bad_cursors_are_rejected(pool: PgPool) {
    let Setup { s, phone, .. } = setup(pool).await;
    let res = s.get("/api/v1/sync?cursor=garbage", &phone).await;
    assert_eq!(res.body["error"]["code"], "invalid_cursor");
}

#[sqlx::test]
async fn pulls_page_through_everything(pool: PgPool) {
    let Setup { s, laptop, phone } = setup(pool).await;
    for n in 1..=5 {
        s.post("/api/v1/notes", Some(&laptop), json!({ "title": format!("Note {n}") })).await;
    }
    let mut seen = Vec::new();
    let mut cursor: Option<String> = None;
    loop {
        let url = match &cursor {
            Some(c) => format!("/api/v1/sync?limit=2&cursor={c}"),
            None => "/api/v1/sync?limit=2".to_owned(),
        };
        let page = s.get(&url, &phone).await.body;
        seen.extend(changed_titles(&page).into_iter().map(str::to_owned));
        cursor = Some(page["cursor"].as_str().unwrap().to_owned());
        if page["has_more"] == false {
            break;
        }
    }
    seen.sort();
    assert_eq!(seen, ["Note 1", "Note 2", "Note 3", "Note 4", "Note 5"]);
}

#[sqlx::test]
async fn offline_edits_to_different_fields_both_survive(pool: PgPool) {
    let Setup { s, laptop, phone } = setup(pool).await;
    let task = create_task(&s, &laptop, "Pay rent").await;

    let r1 = push(
        &s,
        &phone,
        json!([{ "id": 1, "op": "update", "kind": "task", "item_id": task,
        "at": at(2000, "phone"), "fields": { "priority": "urgent" } }]),
    )
    .await;
    let r2 = push(
        &s,
        &laptop,
        json!([{ "id": 1, "op": "update", "kind": "task", "item_id": task,
        "at": at(1000, "laptop"), "fields": { "due": "2026-12-05" } }]),
    )
    .await;
    assert_eq!(r1["results"][0]["status"], "applied");
    assert_eq!(r2["results"][0]["status"], "applied", "older, but a different field");

    let merged = s.get(&format!("/api/v1/tasks/{task}"), &laptop).await.body;
    assert_eq!((merged["priority"].as_str(), merged["due"].as_str()), (Some("urgent"), Some("2026-12-05")));
}

#[sqlx::test]
async fn same_field_latest_edit_wins_whoever_syncs_last(pool: PgPool) {
    let Setup { s, laptop, phone } = setup(pool).await;
    let task = create_task(&s, &laptop, "Draft").await;

    // The phone's title edit is the later one and syncs first; the laptop
    // edited earlier but was offline and syncs later. The later edit wins.
    push(
        &s,
        &phone,
        json!([{ "id": 1, "op": "update", "kind": "task", "item_id": task,
        "at": at(5000, "phone"), "fields": { "title": "From the phone" } }]),
    )
    .await;
    let stale = push(
        &s,
        &laptop,
        json!([{ "id": 1, "op": "update", "kind": "task", "item_id": task,
        "at": at(1000, "laptop"), "fields": { "title": "From the laptop", "priority": "low" } }]),
    )
    .await;
    assert_eq!(stale["results"][0]["status"], "partial");
    assert_eq!(stale["results"][0]["ignored"], json!(["title"]));

    let task_now = s.get(&format!("/api/v1/tasks/{task}"), &laptop).await.body;
    assert_eq!(task_now["title"], "From the phone");
    assert_eq!(task_now["priority"], "low", "the laptop's other field still applied");

    let newer = push(
        &s,
        &laptop,
        json!([{ "id": 2, "op": "update", "kind": "task", "item_id": task,
        "at": at(9000, "laptop"), "fields": { "title": "Final" } }]),
    )
    .await;
    assert_eq!(newer["results"][0]["status"], "applied");
    assert_eq!(s.get(&format!("/api/v1/tasks/{task}"), &laptop).await.body["title"], "Final");
}

#[sqlx::test]
async fn edits_older_than_a_rest_change_lose(pool: PgPool) {
    let Setup { s, laptop, phone } = setup(pool).await;
    let task = create_task(&s, &laptop, "Old").await;
    s.patch(&format!("/api/v1/tasks/{task}"), &laptop, json!({ "title": "Edited online" })).await;
    let res = push(
        &s,
        &phone,
        json!([{ "id": 1, "op": "update", "kind": "task", "item_id": task,
        "at": at(-60_000, "phone"), "fields": { "title": "Edited offline a minute ago" } }]),
    )
    .await;
    assert_eq!(res["results"][0]["status"], "superseded");
    assert_eq!(s.get(&format!("/api/v1/tasks/{task}"), &laptop).await.body["title"], "Edited online");
}

#[sqlx::test]
async fn a_device_with_a_wrong_clock_cannot_win_forever(pool: PgPool) {
    let Setup { s, laptop, phone } = setup(pool).await;
    let task = create_task(&s, &laptop, "Clock test").await;
    let from_2099 = format!("{:016}-0000-phone", 4_070_908_800_000_i64);
    let res = push(
        &s,
        &phone,
        json!([{ "id": 1, "op": "update", "kind": "task", "item_id": task,
        "at": from_2099, "fields": { "title": "From 2099" } }]),
    )
    .await;
    assert_eq!(res["results"][0]["status"], "applied");

    // A normal edit afterwards still wins: the 2099 time was pulled back.
    s.patch(&format!("/api/v1/tasks/{task}"), &laptop, json!({ "title": "Now" })).await;
    assert_eq!(s.get(&format!("/api/v1/tasks/{task}"), &laptop).await.body["title"], "Now");
}

#[sqlx::test]
async fn retried_pushes_apply_once(pool: PgPool) {
    let Setup { s, laptop, phone } = setup(pool).await;
    let task = create_task(&s, &laptop, "Retry").await;
    let mutation = json!([{ "id": 7, "op": "update", "kind": "task", "item_id": task,
        "at": at(1000, "phone"), "fields": { "priority": "high" } }]);
    assert_eq!(push(&s, &phone, mutation.clone()).await["results"][0]["status"], "applied");
    let again = push(&s, &phone, mutation).await;
    assert_eq!(again["results"][0]["status"], "duplicate");
    assert_eq!(again["last_mutation_id"], 7);
    assert_eq!(pull(&s, &phone, None).await["last_mutation_id"], 7);
    assert_eq!(pull(&s, &laptop, None).await["last_mutation_id"], 0, "per device");
}

#[sqlx::test]
async fn offline_creates_use_the_device_id(pool: PgPool) {
    let Setup { s, laptop, phone } = setup(pool).await;
    let id = uuid::Uuid::now_v7().to_string();
    let created_at = at(-3000, "phone");
    let res = push(
        &s,
        &phone,
        json!([
            { "id": 1, "op": "create", "kind": "task", "item_id": id, "at": created_at,
              "fields": { "title": "Made on the train", "due": "2026-12-10" } },
            { "id": 2, "op": "update", "kind": "task", "item_id": id, "at": at(-2000, "phone"),
              "fields": { "priority": "high" } },
        ]),
    )
    .await;
    assert_eq!(res["results"][0]["status"], "applied");
    assert_eq!(res["results"][1]["status"], "applied");

    let task = s.get(&format!("/api/v1/tasks/{id}"), &laptop).await.body;
    assert_eq!((task["title"].as_str(), task["priority"].as_str()), (Some("Made on the train"), Some("high")));

    // The same create sent again under a new mutation id (e.g. the device
    // lost its outbox bookkeeping) doesn't make a second task.
    let again = push(
        &s,
        &phone,
        json!([{ "id": 3, "op": "create", "kind": "task", "item_id": id,
        "at": created_at, "fields": { "title": "Made on the train", "due": "2026-12-10" } }]),
    )
    .await;
    assert_eq!(again["results"][0]["status"], "superseded", "the same edit again changes nothing");
    let tasks = s.get("/api/v1/tasks", &laptop).await.body;
    assert_eq!(tasks["items"].as_array().unwrap().len(), 1);
}

#[sqlx::test]
async fn delete_wins_over_edits(pool: PgPool) {
    let Setup { s, laptop, phone } = setup(pool).await;
    let task = create_task(&s, &laptop, "Doomed").await;
    let res = push(
        &s,
        &phone,
        json!([{ "id": 1, "op": "delete", "kind": "task", "item_id": task, "at": at(-5000, "phone") }]),
    )
    .await;
    assert_eq!(res["results"][0]["status"], "applied");

    // The laptop edited it offline, later than the delete. Delete still wins.
    let edit = push(&s, &laptop, json!([
        { "id": 1, "op": "update", "kind": "task", "item_id": task, "at": at(0, "laptop"), "fields": { "title": "Saved?" } },
        { "id": 2, "op": "create", "kind": "task", "item_id": task, "at": at(0, "laptop"), "fields": { "title": "Back?" } },
    ]))
    .await;
    assert_eq!(edit["results"][0]["status"], "deleted");
    assert_eq!(edit["results"][1]["status"], "deleted", "deleted ids aren't recreated");
    assert_eq!(s.get(&format!("/api/v1/tasks/{task}"), &laptop).await.status, StatusCode::NOT_FOUND);
}

#[sqlx::test]
async fn concurrent_text_edits_keep_both_versions(pool: PgPool) {
    let Setup { s, laptop, phone } = setup(pool).await;
    let note = s.post("/api/v1/notes", Some(&laptop), json!({ "title": "Trip plan", "body": "Day 1: Lisbon\n" })).await;
    let id = note.body["id"].as_str().unwrap().to_owned();
    let seen = pull(&s, &phone, None).await["clock"].as_str().unwrap().to_owned();

    // Both devices edit the text while offline. The laptop's edit is later.
    push(
        &s,
        &laptop,
        json!([{ "id": 1, "op": "update", "kind": "note", "item_id": id,
        "at": at(3000, "laptop"), "seen": seen, "fields": { "body": "Day 1: Lisbon\nDay 2: Sintra\n" } }]),
    )
    .await;
    let res = push(
        &s,
        &phone,
        json!([{ "id": 1, "op": "update", "kind": "note", "item_id": id,
        "at": at(1000, "phone"), "seen": seen, "fields": { "body": "Day 1: Porto\n" } }]),
    )
    .await;
    assert_eq!(res["results"][0]["status"], "superseded");
    let copy_id = res["results"][0]["conflict_copy_id"].as_str().expect("a conflict copy").to_owned();

    let original = s.get(&format!("/api/v1/notes/{id}"), &laptop).await.body;
    assert_eq!(original["body"], "Day 1: Lisbon\nDay 2: Sintra\n", "latest edit wins…");
    let copy = s.get(&format!("/api/v1/notes/{copy_id}"), &laptop).await.body;
    assert_eq!(copy["body"], "Day 1: Porto\n", "…and the other text is kept");
    assert_eq!(copy["title"], "Trip plan (conflict from Phone)");
    assert_eq!(copy["extra"]["conflict_of"], id);
}

#[sqlx::test]
async fn winning_edit_that_missed_server_text_keeps_it_too(pool: PgPool) {
    let Setup { s, laptop, phone } = setup(pool).await;
    let note = s.post("/api/v1/notes", Some(&laptop), json!({ "title": "Shopping", "body": "eggs\n" })).await;
    let id = note.body["id"].as_str().unwrap().to_owned();
    let seen = pull(&s, &phone, None).await["clock"].as_str().unwrap().to_owned();

    // After the phone's last pull, the laptop changes the text online…
    s.patch(&format!("/api/v1/notes/{id}"), &laptop, json!({ "body": "eggs\nmilk\n" })).await;
    // …and then the phone, which never saw that, saves its own text later.
    let res = push(
        &s,
        &phone,
        json!([{ "id": 1, "op": "update", "kind": "note", "item_id": id,
        "at": at(1000, "phone"), "seen": seen, "fields": { "body": "eggs\nbread\n" } }]),
    )
    .await;
    assert_eq!(res["results"][0]["status"], "applied");
    let copy_id = res["results"][0]["conflict_copy_id"].as_str().expect("a conflict copy").to_owned();
    assert_eq!(s.get(&format!("/api/v1/notes/{id}"), &laptop).await.body["body"], "eggs\nbread\n");
    assert_eq!(s.get(&format!("/api/v1/notes/{copy_id}"), &laptop).await.body["body"], "eggs\nmilk\n");
}

#[sqlx::test]
async fn invalid_mutations_are_rejected_without_blocking_the_rest(pool: PgPool) {
    let Setup { s, laptop, phone } = setup(pool).await;
    let task = create_task(&s, &laptop, "Valid").await;
    let res = push(&s, &phone, json!([
        { "id": 1, "op": "update", "kind": "task", "item_id": task, "at": at(0, "phone"), "fields": { "colour": "red" } },
        { "id": 2, "op": "update", "kind": "note", "item_id": task, "at": at(0, "phone"), "fields": { "title": "x" } },
        { "id": 3, "op": "update", "kind": "task", "item_id": task, "at": at(1000, "phone"), "fields": { "priority": "low" } },
    ]))
    .await;
    assert_eq!(res["results"][0]["status"], "rejected");
    assert_eq!(res["results"][0]["error"]["code"], "invalid_body");
    assert_eq!(res["results"][1]["status"], "rejected", "wrong kind for this id");
    assert_eq!(res["results"][1]["error"]["code"], "not_found");
    assert_eq!(res["results"][2]["status"], "applied");
    assert_eq!(res["last_mutation_id"], 3);

    let bad_clock = s
        .post(
            "/api/v1/sync",
            Some(&phone),
            json!({ "mutations": [{ "id": 4, "op": "delete", "kind": "task",
            "item_id": task, "at": "yesterday" }] }),
        )
        .await;
    assert_eq!(bad_clock.status, StatusCode::BAD_REQUEST);
}

#[sqlx::test]
async fn other_users_items_stay_private(pool: PgPool) {
    let Setup { s, laptop, .. } = setup(pool).await;
    let ana = s.signup("ana").await;
    let task = create_task(&s, &laptop, "Johns task").await;

    let res = push(
        &s,
        &ana,
        json!([{ "id": 1, "op": "update", "kind": "task", "item_id": task,
        "at": at(0, "ana"), "fields": { "title": "Hijacked" } }]),
    )
    .await;
    assert_eq!(res["results"][0]["error"]["code"], "not_found");
    assert!(changed_titles(&pull(&s, &ana, None).await).is_empty());
    assert_eq!(s.get(&format!("/api/v1/tasks/{task}"), &laptop).await.body["title"], "Johns task");
}

#[sqlx::test]
async fn cursors_survive_restarts(pool: PgPool) {
    let Setup { s, laptop, phone } = setup(pool).await;
    s.post("/api/v1/notes", Some(&laptop), json!({ "title": "Journal", "body": "Monday.\n" })).await;
    let cursor = pull(&s, &phone, None).await["cursor"].as_str().unwrap().to_owned();

    // Restart: nothing changed, so nothing to pull and no full resync.
    let s = s.restart().await;
    let after_restart = pull(&s, &phone, Some(&cursor)).await;
    assert_eq!(after_restart["reset"], false);
    assert!(changed_titles(&after_restart).is_empty());

    s.post("/api/v1/notes", Some(&laptop), json!({ "title": "Groceries" })).await;
    let changes = pull(&s, &phone, after_restart["cursor"].as_str()).await;
    assert_eq!(changes["reset"], false);
    assert_eq!(changed_titles(&changes), ["Groceries"]);
}

#[sqlx::test]
async fn deletes_reach_devices_and_old_markers_are_cleared(pool: PgPool) {
    let Setup { s, laptop, phone } = setup(pool).await;
    let project = s.post("/api/v1/projects", Some(&laptop), json!({ "title": "Old" })).await.body;
    let pid = project["id"].as_str().unwrap().to_owned();
    let inner = s.post("/api/v1/tasks", Some(&laptop), json!({ "title": "Inside", "project_id": pid })).await.body;
    let cursor = pull(&s, &phone, None).await["cursor"].as_str().unwrap().to_owned();

    s.delete(&format!("/api/v1/projects/{pid}"), &laptop).await;
    let after = pull(&s, &phone, Some(&cursor)).await;
    assert_eq!(after["reset"], false);
    let mut deleted: Vec<&str> =
        after["deleted"].as_array().unwrap().iter().map(|d| d["id"].as_str().unwrap()).collect();
    deleted.sort();
    let mut expected = vec![pid.as_str(), inner["id"].as_str().unwrap()];
    expected.sort();
    assert_eq!(deleted, expected, "the project and what was in it");

    // A device away longer than the marker retention may have missed the
    // delete, so it does a full sync instead.
    sqlx::query("UPDATE changes SET changed_at = now() - interval '181 days' WHERE state = 'deleted'")
        .execute(&s.pool)
        .await
        .unwrap();
    let s = s.restart().await; // clearing runs on start, then daily
    let left: i64 =
        sqlx::query_scalar("SELECT count(*) FROM changes WHERE state = 'deleted'").fetch_one(&s.pool).await.unwrap();
    assert_eq!(left, 0, "markers cleared");
    let stale = pull(&s, &phone, Some(&cursor)).await;
    assert_eq!(stale["reset"], true);
    let fresh = pull(&s, &phone, after["cursor"].as_str()).await;
    assert_eq!(fresh["reset"], false, "a cursor from after the cleared markers is fine");
}

/// Two server instances write at the same time while a device keeps pulling.
/// Change numbers must become visible in order, or a pull could move its
/// cursor past a change that commits later, and the device would never see it.
#[sqlx::test]
async fn pulls_never_skip_changes_from_concurrent_writers(pool: PgPool) {
    let Setup { s, laptop, phone } = setup(pool).await;
    let other = s.second_instance().await;
    const TASKS: usize = 60;

    let writers = futures_util::future::join_all((0..TASKS).map(|i| {
        let app = if i % 2 == 0 { s.app.clone() } else { other.clone() };
        let laptop = laptop.clone();
        async move {
            let body = json!({ "title": format!("Task {i}") });
            let res = common::call(&app, "POST", "/api/v1/tasks", Some(&laptop), Some(body), &[]).await;
            assert_eq!(res.status, StatusCode::CREATED, "{}", res.body);
            res.body["id"].as_str().unwrap().to_owned()
        }
    }));
    let reader = async {
        let (mut cursor, mut seen) = (None::<String>, HashSet::new());
        for _ in 0..TASKS * 3 {
            let page = pull(&s, &phone, cursor.as_deref()).await;
            assert_eq!(page["reset"], cursor.is_none());
            seen.extend(page["changed"].as_array().unwrap().iter().map(|i| i["id"].as_str().unwrap().to_owned()));
            cursor = Some(page["cursor"].as_str().unwrap().to_owned());
            tokio::task::yield_now().await;
        }
        (cursor, seen)
    };
    let (created, (cursor, mut seen)) = tokio::join!(writers, reader);

    // Whatever the reader hadn't seen yet comes in the next pull, never lost.
    let rest = pull(&s, &phone, cursor.as_deref()).await;
    seen.extend(rest["changed"].as_array().unwrap().iter().map(|i| i["id"].as_str().unwrap().to_owned()));
    let created: HashSet<String> = created.into_iter().collect();
    assert_eq!(created.len(), TASKS);
    assert!(created.is_subset(&seen), "missed: {:?}", created.difference(&seen).collect::<Vec<_>>());
}

#[sqlx::test]
async fn large_pushes_fit_but_have_a_limit(pool: PgPool) {
    let Setup { s, laptop, .. } = setup(pool).await;
    // A long note written offline: more than axum's default 2 MB body limit.
    let long = "word ".repeat(700_000);
    let id = uuid::Uuid::now_v7();
    let res = push(
        &s,
        &laptop,
        json!([{ "id": 1, "op": "create", "kind": "note", "item_id": id, "at": at(0, "laptop"),
                 "fields": { "title": "Novel", "body": long } }]),
    )
    .await;
    assert_eq!(res["results"][0]["status"], "applied");

    // Other endpoints keep the default limit.
    let res = s.post("/api/v1/notes", Some(&laptop), json!({ "title": "Too long", "body": long })).await;
    assert_eq!(res.status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(res.body["error"]["code"], "payload_too_large");

    // Pushes over 16 MB get the same answer, so apps can split the batch.
    let huge = "word ".repeat(3_500_000);
    let res = s
        .post(
            "/api/v1/sync",
            Some(&laptop),
            json!({ "mutations": [{ "id": 2, "op": "create", "kind": "note", "item_id": uuid::Uuid::now_v7(),
                    "at": at(0, "laptop"), "fields": { "title": "Huge", "body": huge } }] }),
        )
        .await;
    assert_eq!(res.status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(res.body["error"]["code"], "payload_too_large");
}

#[sqlx::test]
async fn a_new_epoch_means_a_full_resync(pool: PgPool) {
    let Setup { s, laptop, phone } = setup(pool).await;
    create_task(&s, &laptop, "Survivor").await;
    let cursor = pull(&s, &phone, None).await["cursor"].as_str().unwrap().to_owned();
    // E.g. the database was restored from a backup: its history is different.
    sqlx::query("UPDATE meta SET value = 'restored' WHERE key = 'epoch'").execute(&s.pool).await.unwrap();
    let s = s.restart().await;
    let again = pull(&s, &phone, Some(&cursor)).await;
    assert_eq!(again["reset"], true);
    assert_eq!(changed_titles(&again), ["Survivor"]);
}

#[sqlx::test]
async fn event_streams_end_when_the_server_stops(pool: PgPool) {
    let Setup { s, phone, .. } = setup(pool).await;
    let req = Request::builder()
        .uri("/api/v1/sync/events")
        .header("authorization", format!("Bearer {phone}"))
        .body(Body::empty())
        .unwrap();
    let mut body = s.app.clone().oneshot(req).await.unwrap().into_body();

    s.shutdown.trigger();
    // The stream ends (no more frames) instead of staying open forever.
    let end = tokio::time::timeout(Duration::from_secs(5), async {
        while let Some(frame) = body.frame().await {
            frame.unwrap();
        }
    })
    .await;
    assert!(end.is_ok(), "the stream should end promptly on shutdown");
}

#[sqlx::test]
async fn events_tell_devices_when_to_pull(pool: PgPool) {
    let Setup { s, laptop, phone } = setup(pool).await;
    let req = Request::builder()
        .uri("/api/v1/sync/events")
        .header("authorization", format!("Bearer {phone}"))
        .body(Body::empty())
        .unwrap();
    let res = s.app.clone().oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(res.headers()["content-type"], "text/event-stream");
    let mut body = res.into_body();

    create_task(&s, &laptop, "Ping").await;
    let frame =
        tokio::time::timeout(Duration::from_secs(5), body.frame()).await.expect("an event within 5s").unwrap().unwrap();
    let text = String::from_utf8(frame.into_data().unwrap().to_vec()).unwrap();
    assert!(text.starts_with("event: changes\ndata: {\"space_id\":\""), "{text:?}");
}
