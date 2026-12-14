//! The resource endpoints (`/projects`, `/tasks`, `/events`, `/notes`).

mod common;

use sqlx::PgPool;

use axum::http::StatusCode;
use common::TestServer;
use pronto_server::config::SignupMode;
use serde_json::{Value, json};

async fn server_with_user(pool: PgPool) -> (TestServer, String) {
    let s = TestServer::start(pool, SignupMode::Open).await;
    let token = s.signup("john").await;
    (s, token)
}

/// `POST /api/v1/{collection}`, expecting 201.
async fn create(s: &TestServer, token: &str, collection: &str, body: Value) -> Value {
    let res = s.post(&format!("/api/v1/{collection}"), Some(token), body).await;
    assert_eq!(res.status, StatusCode::CREATED, "{collection}: {}", res.body);
    res.body
}

fn id(v: &Value) -> &str {
    v["id"].as_str().unwrap()
}

fn url(collection: &str, v: &Value) -> String {
    format!("/api/v1/{collection}/{}", id(v))
}

fn titles(page: &Value) -> Vec<&str> {
    page["items"].as_array().unwrap().iter().map(|i| i["title"].as_str().unwrap()).collect()
}

#[sqlx::test]
async fn task_without_project_goes_to_inbox(pool: PgPool) {
    let (s, t) = server_with_user(pool).await;
    let task = create(
        &s,
        &t,
        "tasks",
        json!({ "title": "Buy milk", "due": "2026-12-05", "priority": "high", "tags": ["#errands"], "body": "Oat milk.\n" }),
    )
    .await;
    assert_eq!(task["status"], "todo");
    assert_eq!(task["project_id"], Value::Null);
    assert_eq!(task["due"], "2026-12-05");
    assert_eq!(task["priority"], "high");
    assert_eq!(task["tags"], json!(["errands"]));
    assert_eq!(task["body"], "Oat milk.\n");
    assert!(task.get("kind").is_none() && task.get("location").is_none(), "typed: tasks have no event fields");
    assert_eq!(task["uid"], task["id"], "the iCalendar UID is the id");
    assert!(task["created_at"].as_str().unwrap().ends_with('Z'), "instants are UTC");
    assert!(task.get("path").is_none(), "the server has no files");
    let me = s.get("/api/v1/me", &t).await.body;
    assert_eq!(task["space_id"], me["spaces"][0]["id"], "in the personal space");

    let got = s.get(&url("tasks", &task), &t).await;
    assert_eq!(got.body["title"], "Buy milk");
    assert_eq!(got.body["body"], "Oat milk.\n");
    assert_eq!(got.body["updated_at"], task["updated_at"], "the same timestamp, written and read back");
    assert_eq!(titles(&s.get("/api/v1/tasks?project_id=none", &t).await.body), ["Buy milk"]);
}

#[sqlx::test]
async fn projects_hold_tasks_events_notes_and_projects(pool: PgPool) {
    let (s, t) = server_with_user(pool).await;
    let work = create(&s, &t, "projects", json!({ "title": "Work", "color": "#E44232", "body": "Overview." })).await;
    assert_eq!(work["title"], "Work");
    assert_eq!(work["body"], "Overview.");
    assert_eq!(work["sections"], json!([]));

    let pid = id(&work);
    create(&s, &t, "tasks", json!({ "title": "Fix login bug", "project_id": pid })).await;
    let event = create(
        &s,
        &t,
        "events",
        json!({ "title": "Sprint review", "project_id": pid, "start": "2026-12-10T14:00:00", "duration": "PT1H", "location": "Room 2" }),
    )
    .await;
    assert_eq!(event["start"], "2026-12-10T14:00:00");
    create(&s, &t, "notes", json!({ "title": "Architecture", "project_id": pid, "body": "# Arch\n" })).await;
    let site = create(&s, &t, "projects", json!({ "title": "Website", "project_id": pid })).await;
    assert_eq!(site["project_id"], pid, "nested project's parent");

    // A project's contents are four plain lists.
    assert_eq!(titles(&s.get(&format!("/api/v1/tasks?project_id={pid}"), &t).await.body), ["Fix login bug"]);
    assert_eq!(titles(&s.get(&format!("/api/v1/events?project_id={pid}"), &t).await.body), ["Sprint review"]);
    assert_eq!(titles(&s.get(&format!("/api/v1/notes?project_id={pid}"), &t).await.body), ["Architecture"]);
    assert_eq!(titles(&s.get(&format!("/api/v1/projects?project_id={pid}"), &t).await.body), ["Website"]);
    let notes = s.get(&format!("/api/v1/notes?project_id={pid}"), &t).await.body;
    assert!(notes["items"][0].get("body").is_none(), "lists leave bodies out");

    // Titles may repeat.
    create(&s, &t, "projects", json!({ "title": "Work" })).await;
    assert_eq!(titles(&s.get("/api/v1/projects?project_id=none", &t).await.body), ["Work", "Work"]);
}

#[sqlx::test]
async fn titles_are_kept_as_written(pool: PgPool) {
    let (s, t) = server_with_user(pool).await;
    let a = create(&s, &t, "notes", json!({ "title": "  Plan   for\tQ1 " })).await;
    assert_eq!(a["title"], "Plan for Q1", "whitespace is tidied");
    let b = create(&s, &t, "notes", json!({ "title": "Plan for Q1" })).await;
    assert_ne!(a["id"], b["id"]);

    let renamed = s.patch(&url("notes", &a), &t, json!({ "title": "Q1: goals / budget #1" })).await;
    assert_eq!(renamed.status, StatusCode::OK, "{}", renamed.body);
    assert_eq!(renamed.body["title"], "Q1: goals / budget #1", "no file-name rules on the server");
    let long = s.patch(&url("notes", &a), &t, json!({ "title": "x".repeat(501) })).await;
    assert_eq!(long.body["error"]["code"], "title_too_long");
}

#[sqlx::test]
async fn completing_and_reopening_tasks(pool: PgPool) {
    let (s, t) = server_with_user(pool).await;
    let task = create(&s, &t, "tasks", json!({ "title": "Call dentist" })).await;

    let done = s.patch(&url("tasks", &task), &t, json!({ "status": "done" })).await.body;
    assert_eq!(done["status"], "done");
    assert!(done["completed_at"].as_str().unwrap().ends_with('Z'));
    assert!(titles(&s.get("/api/v1/tasks?status=todo", &t).await.body).is_empty());

    let reopened = s.patch(&url("tasks", &task), &t, json!({ "status": "todo" })).await.body;
    assert_eq!(reopened["completed_at"], Value::Null);
}

#[sqlx::test]
async fn task_duration(pool: PgPool) {
    let (s, t) = server_with_user(pool).await;
    let task = create(
        &s,
        &t,
        "tasks",
        json!({ "title": "Write report", "start": "2026-12-04T09:00:00", "estimated_duration": "PT90M" }),
    )
    .await;
    assert_eq!(task["estimated_duration"], "PT1H30M", "ISO 8601, shortest form");

    let res = s.patch(&url("tasks", &task), &t, json!({ "estimated_duration": "PT45M" })).await;
    assert_eq!(res.body["estimated_duration"], "PT45M");

    // Not set is not a default.
    let res = s.patch(&url("tasks", &task), &t, json!({ "estimated_duration": null })).await;
    assert_eq!(res.body["estimated_duration"], Value::Null);
    assert_eq!(s.get(&url("tasks", &task), &t).await.body["estimated_duration"], Value::Null);
}

#[sqlx::test]
async fn moving_items_between_projects(pool: PgPool) {
    let (s, t) = server_with_user(pool).await;
    let home = create(&s, &t, "projects", json!({ "title": "Home" })).await;
    let task = create(&s, &t, "tasks", json!({ "title": "Fix sink" })).await;

    let moved = s.patch(&url("tasks", &task), &t, json!({ "project_id": id(&home) })).await.body;
    assert_eq!(moved["project_id"], id(&home));
    assert!(titles(&s.get("/api/v1/tasks?project_id=none", &t).await.body).is_empty());

    let back = s.patch(&url("tasks", &task), &t, json!({ "project_id": null })).await.body;
    assert_eq!(back["project_id"], Value::Null);
    assert_eq!(titles(&s.get("/api/v1/tasks?project_id=none", &t).await.body), ["Fix sink"]);
}

#[sqlx::test]
async fn renaming_a_project_keeps_its_contents(pool: PgPool) {
    let (s, t) = server_with_user(pool).await;
    let trip = create(&s, &t, "projects", json!({ "title": "Trip to Lisbon" })).await;
    let task = create(&s, &t, "tasks", json!({ "title": "Book flights", "project_id": id(&trip) })).await;

    let renamed = s.patch(&url("projects", &trip), &t, json!({ "title": "Portugal 2027" })).await.body;
    assert_eq!(renamed["title"], "Portugal 2027");
    assert_eq!(s.get(&url("tasks", &task), &t).await.body["project_id"], id(&trip));

    let colored = s.patch(&url("projects", &trip), &t, json!({ "color": "#1E88E5" })).await.body;
    assert_eq!(colored["title"], "Portugal 2027");
}

#[sqlx::test]
async fn nesting_projects(pool: PgPool) {
    let (s, t) = server_with_user(pool).await;
    let work = create(&s, &t, "projects", json!({ "title": "Work" })).await;
    let task = create(&s, &t, "tasks", json!({ "title": "Report", "project_id": id(&work) })).await;
    let clients = create(&s, &t, "projects", json!({ "title": "Clients" })).await;

    let nested = s.patch(&url("projects", &work), &t, json!({ "project_id": id(&clients) })).await.body;
    assert_eq!(nested["project_id"], id(&clients));
    assert_eq!(s.get(&url("tasks", &task), &t).await.body["project_id"], id(&work), "children stay");

    for target in [&clients, &work] {
        let cycle = s.patch(&url("projects", &clients), &t, json!({ "project_id": id(target) })).await;
        assert_eq!(cycle.status, StatusCode::BAD_REQUEST);
        assert_eq!(cycle.body["error"]["code"], "project_cycle");
    }

    let top = s.patch(&url("projects", &work), &t, json!({ "project_id": null })).await.body;
    assert_eq!(top["project_id"], Value::Null);

    // Everything is still there after a restart.
    let s = s.restart().await;
    assert_eq!(s.get(&url("tasks", &task), &t).await.body["project_id"], id(&work));
    assert_eq!(s.get(&url("projects", &work), &t).await.body["title"], "Work");
}

#[sqlx::test]
async fn subtasks_live_with_their_parent(pool: PgPool) {
    let (s, t) = server_with_user(pool).await;
    let home = create(&s, &t, "projects", json!({ "title": "Home" })).await;
    let parent = create(&s, &t, "tasks", json!({ "title": "Move flat", "project_id": id(&home) })).await;
    let child = create(&s, &t, "tasks", json!({ "title": "Pack books", "parent_id": id(&parent) })).await;
    assert_eq!(child["project_id"], id(&home));
    assert_eq!(child["parent_id"], id(&parent));

    let cycle = s.patch(&url("tasks", &parent), &t, json!({ "parent_id": id(&child) })).await;
    assert_eq!(cycle.body["error"]["code"], "parent_cycle");
    let own = s.patch(&url("tasks", &parent), &t, json!({ "parent_id": id(&parent) })).await;
    assert_eq!(own.body["error"]["code"], "parent_cycle");

    let note = create(&s, &t, "notes", json!({ "title": "Not a task" })).await;
    let res = s.post("/api/v1/tasks", Some(&t), json!({ "title": "x", "parent_id": id(&note) })).await;
    assert_eq!(res.body["error"]["code"], "invalid_parent");
}

#[sqlx::test]
async fn deleting_a_project_deletes_everything_in_it(pool: PgPool) {
    let (s, t) = server_with_user(pool).await;
    let note = create(&s, &t, "notes", json!({ "title": "Old idea" })).await;
    let proj = create(&s, &t, "projects", json!({ "title": "Side project" })).await;
    let inner = create(&s, &t, "tasks", json!({ "title": "Ship", "project_id": id(&proj) })).await;
    let nested = create(&s, &t, "projects", json!({ "title": "Launch", "project_id": id(&proj) })).await;
    let deep = create(&s, &t, "notes", json!({ "title": "Press kit", "project_id": id(&nested) })).await;
    let keep = create(&s, &t, "tasks", json!({ "title": "Unrelated" })).await;

    assert_eq!(s.delete(&url("notes", &note), &t).await.status, StatusCode::NO_CONTENT);
    assert_eq!(s.get(&url("notes", &note), &t).await.status, StatusCode::NOT_FOUND);

    assert_eq!(s.delete(&url("projects", &proj), &t).await.status, StatusCode::NO_CONTENT);
    for (collection, item) in [("tasks", &inner), ("projects", &nested), ("notes", &deep)] {
        assert_eq!(s.get(&url(collection, item), &t).await.status, StatusCode::NOT_FOUND, "{collection}");
    }
    assert_eq!(s.get(&url("tasks", &keep), &t).await.status, StatusCode::OK);
    assert_eq!(s.delete(&url("projects", &proj), &t).await.status, StatusCode::NOT_FOUND, "already gone");
}

#[sqlx::test]
async fn deleting_a_task_deletes_its_subtasks(pool: PgPool) {
    let (s, t) = server_with_user(pool).await;
    let parent = create(&s, &t, "tasks", json!({ "title": "Plan party" })).await;
    let child = create(&s, &t, "tasks", json!({ "title": "Invite people", "parent_id": id(&parent) })).await;
    create(&s, &t, "tasks", json!({ "title": "Send cards", "parent_id": id(&child) })).await;
    create(&s, &t, "tasks", json!({ "title": "Unrelated" })).await;

    assert_eq!(s.delete(&url("tasks", &parent), &t).await.status, StatusCode::NO_CONTENT);
    assert_eq!(titles(&s.get("/api/v1/tasks", &t).await.body), ["Unrelated"]);
}

#[sqlx::test]
async fn extra_properties_are_kept_and_merged(pool: PgPool) {
    let (s, t) = server_with_user(pool).await;
    let task =
        create(&s, &t, "tasks", json!({ "title": "Write report", "extra": { "reviewer": "ana", "pages": 3 } })).await;
    assert_eq!(task["extra"], json!({ "reviewer": "ana", "pages": 3 }));

    let updated = s.patch(&url("tasks", &task), &t, json!({ "extra": { "pages": null, "draft": true } })).await;
    assert_eq!(updated.body["extra"], json!({ "reviewer": "ana", "draft": true }), "merged key by key");
    let other = s.patch(&url("tasks", &task), &t, json!({ "priority": "urgent" })).await;
    assert_eq!(other.body["extra"], json!({ "reviewer": "ana", "draft": true }), "kept by other edits");
}

#[sqlx::test]
async fn kinds_have_their_own_urls(pool: PgPool) {
    let (s, t) = server_with_user(pool).await;
    let task = create(&s, &t, "tasks", json!({ "title": "A task" })).await;
    for collection in ["notes", "events", "projects"] {
        let wrong = format!("/api/v1/{collection}/{}", id(&task));
        assert_eq!(s.get(&wrong, &t).await.status, StatusCode::NOT_FOUND, "{collection}");
        assert_eq!(s.patch(&wrong, &t, json!({ "title": "x" })).await.status, StatusCode::NOT_FOUND);
        assert_eq!(s.delete(&wrong, &t).await.status, StatusCode::NOT_FOUND);
    }
    assert!(titles(&s.get("/api/v1/notes", &t).await.body).is_empty());
}

#[sqlx::test]
async fn other_users_items_are_invisible(pool: PgPool) {
    let (s, john) = server_with_user(pool).await;
    let ana = s.signup("ana").await;
    let secret = create(&s, &john, "notes", json!({ "title": "Surprise party" })).await;

    assert_eq!(s.get(&url("notes", &secret), &ana).await.status, StatusCode::NOT_FOUND);
    assert_eq!(s.patch(&url("notes", &secret), &ana, json!({ "title": "x" })).await.status, StatusCode::NOT_FOUND);
    assert_eq!(s.delete(&url("notes", &secret), &ana).await.status, StatusCode::NOT_FOUND);
    assert!(titles(&s.get("/api/v1/notes", &ana).await.body).is_empty());

    let project = create(&s, &john, "projects", json!({ "title": "Private" })).await;
    let res = s.post("/api/v1/tasks", Some(&ana), json!({ "title": "x", "project_id": id(&project) })).await;
    assert_eq!(res.status, StatusCode::BAD_REQUEST);
    let me = s.get("/api/v1/me", &john).await.body;
    let john_space = me["spaces"][0]["id"].as_str().unwrap();
    let res = s.post("/api/v1/tasks", Some(&ana), json!({ "title": "x", "space_id": john_space })).await;
    assert_eq!(res.status, StatusCode::NOT_FOUND);
    let res = s.post("/api/v1/tasks", Some(&ana), json!({ "title": "x", "space_id": "not-an-id" })).await;
    assert_eq!(res.body["error"]["code"], "invalid_body");
}

#[sqlx::test]
async fn validation(pool: PgPool) {
    let (s, t) = server_with_user(pool).await;
    let cases = [
        ("tasks", json!({}), "invalid_body"),
        ("tasks", json!({ "title": "   " }), "title_required"),
        ("tasks", json!({ "title": "x", "kind": "note" }), "invalid_body"),
        ("tasks", json!({ "title": "x", "due": "next friday" }), "invalid_body"),
        ("tasks", json!({ "title": "x", "duedate": "2026-12-05" }), "invalid_body"),
        ("tasks", json!({ "title": "x", "priority": "p1" }), "invalid_body"),
        ("tasks", json!({ "title": "x", "recurrence_rule": "weekly" }), "invalid_recurrence_rule"),
        ("tasks", json!({ "title": "x", "estimated_duration": "PT0S" }), "invalid_duration"),
        ("tasks", json!({ "title": "x", "estimated_duration": "P7DT1M" }), "invalid_duration"),
        ("tasks", json!({ "title": "x", "estimated_duration": 45 }), "invalid_body"),
        ("tasks", json!({ "title": "x", "estimated_duration": "45m" }), "invalid_body"),
        ("tasks", json!({ "title": "x", "start": "2026-12-05", "time_zone": "Mars/Olympus" }), "invalid_time_zone"),
        ("events", json!({ "title": "x", "start": "2026-12-05", "estimated_duration": "PT30M" }), "invalid_body"),
        ("events", json!({ "title": "x", "start": "2026-12-05", "duration": "P1M" }), "invalid_body"),
        ("events", json!({ "title": "x", "start": "2026-12-05", "end": "2026-12-06" }), "invalid_body"),
        ("tasks", json!({ "title": "x", "extra": { "due": "x" } }), "reserved_property"),
        ("events", json!({ "title": "Party" }), "start_required"),
        ("notes", json!({ "title": "x", "due": "2026-12-05" }), "invalid_body"),
        ("notes", json!({ "title": "x", "start": "2026-12-05" }), "invalid_body"),
        ("projects", json!({ "title": "x", "color": "red" }), "invalid_color"),
        ("projects", json!({ "title": "x", "section": "a" }), "invalid_body"),
    ];
    for (collection, body, code) in cases {
        let res = s.post(&format!("/api/v1/{collection}"), Some(&t), body.clone()).await;
        assert_eq!(res.status, StatusCode::BAD_REQUEST, "{collection} {body}: {}", res.body);
        assert_eq!(res.body["error"]["code"], code, "{collection} {body}");
    }
    let event = create(&s, &t, "events", json!({ "title": "Party", "start": "2026-12-24" })).await;
    let res = s.patch(&url("events", &event), &t, json!({ "start": null })).await;
    assert_eq!(res.body["error"]["code"], "start_required");

    assert_eq!(s.get("/api/v1/tasks/not-a-uuid", &t).await.status, StatusCode::NOT_FOUND);
    assert_eq!(s.get("/api/v1/tasks?status=chore", &t).await.body["error"]["code"], "invalid_query");
    assert_eq!(s.get("/api/v1/tasks?project_id=xyz", &t).await.body["error"]["code"], "invalid_query");
    // None of the rejected requests wrote anything.
    for collection in ["tasks", "notes", "projects"] {
        assert!(titles(&s.get(&format!("/api/v1/{collection}"), &t).await.body).is_empty(), "{collection}");
    }
    assert_eq!(titles(&s.get("/api/v1/events", &t).await.body), ["Party"]);
}
