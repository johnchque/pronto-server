//! M2 + M4.6: the resource endpoints (`/projects`, `/tasks`, `/events`,
//! `/notes`). Every change must show up as Markdown in the vault.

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
    assert_eq!(task["path"], "john/Inbox/Buy milk.md");
    assert_eq!(task["status"], "todo");
    assert_eq!(task["project_id"], Value::Null);
    assert_eq!(task["tags"], json!(["errands"]));
    assert_eq!(task["body"], "Oat milk.\n");
    assert!(task.get("kind").is_none() && task.get("start").is_none(), "typed: tasks have no event fields");

    let file = s.read("john/Inbox/Buy milk.md");
    assert!(file.starts_with(&format!("---\nid: {}\ntype: task\n", id(&task))), "{file}");
    assert!(file.contains("priority: high\ndue: 2026-12-05\n"), "{file}");
    assert!(file.contains("tags:\n- errands\n"), "{file}");
    assert!(file.ends_with("---\nOat milk.\n"), "{file}");
    assert!(!file.contains("title:"), "title lives in the file name");

    let got = s.get(&url("tasks", &task), &t).await;
    assert_eq!(got.body["title"], "Buy milk");
    assert_eq!(got.body["body"], "Oat milk.\n");
}

#[sqlx::test]
async fn projects_are_slug_folders_with_a_project_file(pool: PgPool) {
    let (s, t) = server_with_user(pool).await;
    let work = create(&s, &t, "projects", json!({ "title": "Work", "color": "#E44232", "body": "Overview." })).await;
    assert_eq!(work["path"], "john/work/_project.md");
    assert_eq!(work["title"], "Work");
    assert_eq!(work["sections"], json!([]));
    let file = s.read("john/work/_project.md");
    assert!(file.contains("type: project\ntitle: Work\n"), "{file}");
    assert!(file.ends_with("---\nOverview."), "{file}");

    let pid = id(&work);
    let task = create(&s, &t, "tasks", json!({ "title": "Fix login bug", "project_id": pid })).await;
    let event = create(
        &s,
        &t,
        "events",
        json!({ "title": "Sprint review", "project_id": pid, "start": "2026-12-10T14:00", "end": "2026-12-10T15:00", "location": "Room 2" }),
    )
    .await;
    let note = create(&s, &t, "notes", json!({ "title": "Architecture", "project_id": pid, "body": "# Arch\n" })).await;
    let site = create(&s, &t, "projects", json!({ "title": "Website", "project_id": pid })).await;

    assert_eq!(task["path"], "john/work/Fix login bug.md");
    assert_eq!(event["path"], "john/work/Sprint review.md");
    assert_eq!(event["start"], "2026-12-10T14:00");
    assert_eq!(note["path"], "john/work/Architecture.md");
    assert_eq!(site["path"], "john/work/website/_project.md");
    assert_eq!(site["project_id"], pid, "nested project's parent");
    assert!(s.read("john/work/Architecture.md").ends_with("---\n# Arch\n"));

    // A project's contents are four plain lists.
    assert_eq!(titles(&s.get(&format!("/api/v1/tasks?project_id={pid}"), &t).await.body), ["Fix login bug"]);
    assert_eq!(titles(&s.get(&format!("/api/v1/events?project_id={pid}"), &t).await.body), ["Sprint review"]);
    assert_eq!(titles(&s.get(&format!("/api/v1/notes?project_id={pid}"), &t).await.body), ["Architecture"]);
    assert_eq!(titles(&s.get(&format!("/api/v1/projects?project_id={pid}"), &t).await.body), ["Website"]);
    let notes = s.get(&format!("/api/v1/notes?project_id={pid}"), &t).await.body;
    assert!(notes["items"][0].get("body").is_none(), "lists leave bodies out");

    // Same title twice: the second folder is numbered, the title is not.
    let again = create(&s, &t, "projects", json!({ "title": "Work" })).await;
    assert_eq!((again["path"].as_str(), again["title"].as_str()), (Some("john/work-2/_project.md"), Some("Work")));
    assert_eq!(titles(&s.get("/api/v1/projects?project_id=none", &t).await.body), ["Work", "Work"]);
}

#[sqlx::test]
async fn rename_handles_unsafe_titles_and_collisions(pool: PgPool) {
    let (s, t) = server_with_user(pool).await;
    let a = create(&s, &t, "notes", json!({ "title": "Plan" })).await;
    let b = create(&s, &t, "notes", json!({ "title": "Plan" })).await;
    assert_eq!(b["path"], "john/Inbox/Plan (2).md");
    assert_eq!(b["title"], "Plan");
    assert!(s.read("john/Inbox/Plan (2).md").contains("title: Plan\n"));

    let renamed = s.patch(&url("notes", &a), &t, json!({ "title": "Q1: goals / budget" })).await;
    assert_eq!(renamed.status, StatusCode::OK, "{}", renamed.body);
    assert_eq!(renamed.body["path"], "john/Inbox/Q1 goals budget.md");
    assert_eq!(renamed.body["title"], "Q1: goals / budget");
    assert!(!s.vault("john/Inbox/Plan.md").exists());
    assert!(s.read("john/Inbox/Q1 goals budget.md").contains("title: 'Q1: goals / budget'\n"));

    let back = s.patch(&url("notes", &a), &t, json!({ "title": "Goals" })).await;
    assert_eq!(back.body["path"], "john/Inbox/Goals.md");
    assert!(!s.read("john/Inbox/Goals.md").contains("title:"));
}

#[sqlx::test]
async fn completing_and_reopening_tasks(pool: PgPool) {
    let (s, t) = server_with_user(pool).await;
    let task = create(&s, &t, "tasks", json!({ "title": "Call dentist" })).await;

    let done = s.patch(&url("tasks", &task), &t, json!({ "status": "done" })).await.body;
    assert_eq!(done["status"], "done");
    assert!(done["completed"].as_str().unwrap().ends_with('Z'));
    assert!(s.read("john/Inbox/Call dentist.md").contains("status: done\n"));
    assert!(titles(&s.get("/api/v1/tasks?status=todo", &t).await.body).is_empty());

    let reopened = s.patch(&url("tasks", &task), &t, json!({ "status": "todo" })).await.body;
    assert_eq!(reopened["completed"], Value::Null);
}

#[sqlx::test]
async fn task_duration(pool: PgPool) {
    let (s, t) = server_with_user(pool).await;
    let task = create(
        &s,
        &t,
        "tasks",
        json!({ "title": "Write report", "scheduled": "2026-12-04T09:00", "duration_minutes": 90 }),
    )
    .await;
    assert_eq!(task["duration_minutes"], 90);
    let path = "john/Inbox/Write report.md";
    assert!(s.read(path).contains("scheduled: 2026-12-04T09:00\nduration: 1h30m\n"), "{}", s.read(path));

    let res = s.patch(&url("tasks", &task), &t, json!({ "duration_minutes": 45 })).await;
    assert_eq!(res.body["duration_minutes"], 45);
    assert!(s.read(path).contains("duration: 45m\n"));

    // Not set is not a default: nothing is written.
    let res = s.patch(&url("tasks", &task), &t, json!({ "duration_minutes": null })).await;
    assert_eq!(res.body["duration_minutes"], Value::Null);
    assert!(!s.read(path).contains("duration"));

    // Hand-written forms are understood.
    let edited = s.read(path).replacen("type: task\n", "type: task\nduration: 2h 15m\n", 1);
    std::fs::write(s.vault(path), &edited).unwrap();
    let res = s.patch(&url("tasks", &task), &t, json!({ "priority": "high" })).await;
    assert_eq!(res.body["duration_minutes"], 135);
}

#[sqlx::test]
async fn moving_items_between_projects(pool: PgPool) {
    let (s, t) = server_with_user(pool).await;
    let home = create(&s, &t, "projects", json!({ "title": "Home" })).await;
    let task = create(&s, &t, "tasks", json!({ "title": "Fix sink" })).await;

    let moved = s.patch(&url("tasks", &task), &t, json!({ "project_id": id(&home) })).await.body;
    assert_eq!(moved["path"], "john/home/Fix sink.md");
    assert_eq!(moved["project_id"], id(&home));
    assert!(!s.vault("john/Inbox/Fix sink.md").exists());

    let back = s.patch(&url("tasks", &task), &t, json!({ "project_id": null })).await.body;
    assert_eq!(back["path"], "john/Inbox/Fix sink.md");
    assert_eq!(back["project_id"], Value::Null);
    assert_eq!(titles(&s.get("/api/v1/tasks?project_id=none", &t).await.body), ["Fix sink"]);
}

#[sqlx::test]
async fn renaming_a_project_keeps_its_folder(pool: PgPool) {
    let (s, t) = server_with_user(pool).await;
    let trip = create(&s, &t, "projects", json!({ "title": "Trip to Lisbon" })).await;
    let task = create(&s, &t, "tasks", json!({ "title": "Book flights", "project_id": id(&trip) })).await;

    let renamed = s.patch(&url("projects", &trip), &t, json!({ "title": "Portugal 2027" })).await.body;
    assert_eq!(renamed["title"], "Portugal 2027");
    assert_eq!(renamed["path"], "john/trip-to-lisbon/_project.md", "folder doesn't move");
    assert!(s.read("john/trip-to-lisbon/_project.md").contains("title: Portugal 2027\n"));
    assert_eq!(s.get(&url("tasks", &task), &t).await.body["path"], "john/trip-to-lisbon/Book flights.md");

    let colored = s.patch(&url("projects", &trip), &t, json!({ "color": "#1E88E5" })).await.body;
    assert_eq!(colored["title"], "Portugal 2027");
}

#[sqlx::test]
async fn nesting_projects_moves_their_folders(pool: PgPool) {
    let (s, t) = server_with_user(pool).await;
    let work = create(&s, &t, "projects", json!({ "title": "Work" })).await;
    let task = create(&s, &t, "tasks", json!({ "title": "Report", "project_id": id(&work) })).await;
    let clients = create(&s, &t, "projects", json!({ "title": "Clients" })).await;

    let nested = s.patch(&url("projects", &work), &t, json!({ "project_id": id(&clients) })).await.body;
    assert_eq!(nested["path"], "john/clients/work/_project.md");
    assert_eq!(nested["project_id"], id(&clients));
    assert_eq!(s.get(&url("tasks", &task), &t).await.body["path"], "john/clients/work/Report.md", "children follow");
    assert!(!s.vault("john/work").exists());

    let cycle = s.patch(&url("projects", &clients), &t, json!({ "project_id": id(&work) })).await;
    assert_eq!(cycle.status, StatusCode::BAD_REQUEST);
    assert_eq!(cycle.body["error"]["code"], "project_cycle");

    create(&s, &t, "projects", json!({ "title": "Work" })).await;
    let top = s.patch(&url("projects", &work), &t, json!({ "project_id": null })).await.body;
    assert_eq!(top["path"], "john/work-2/_project.md");
    assert_eq!(top["project_id"], Value::Null);

    // Everything is still consistent after a restart (index rebuilt from disk).
    let s = s.restart().await;
    let task_again = s.get(&url("tasks", &task), &t).await.body;
    assert_eq!(task_again["path"], "john/work-2/Report.md");
    assert_eq!(task_again["project_id"], id(&work));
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

    let note = create(&s, &t, "notes", json!({ "title": "Not a task" })).await;
    let res = s.post("/api/v1/tasks", Some(&t), json!({ "title": "x", "parent_id": id(&note) })).await;
    assert_eq!(res.body["error"]["code"], "invalid_parent");
}

#[sqlx::test]
async fn delete_moves_to_trash(pool: PgPool) {
    let (s, t) = server_with_user(pool).await;
    let note = create(&s, &t, "notes", json!({ "title": "Old idea" })).await;
    let proj = create(&s, &t, "projects", json!({ "title": "Side project" })).await;
    let inner = create(&s, &t, "tasks", json!({ "title": "Ship", "project_id": id(&proj) })).await;

    assert_eq!(s.delete(&url("notes", &note), &t).await.status, StatusCode::NO_CONTENT);
    assert!(s.vault("john/.trash/Old idea.md").exists());
    assert_eq!(s.get(&url("notes", &note), &t).await.status, StatusCode::NOT_FOUND);

    assert_eq!(s.delete(&url("projects", &proj), &t).await.status, StatusCode::NO_CONTENT);
    assert!(s.vault("john/.trash/side-project/Ship.md").exists());
    assert_eq!(s.get(&url("tasks", &inner), &t).await.status, StatusCode::NOT_FOUND);
    assert!(titles(&s.get("/api/v1/tasks", &t).await.body).is_empty());
}

#[sqlx::test]
async fn deleting_a_task_trashes_its_subtasks(pool: PgPool) {
    let (s, t) = server_with_user(pool).await;
    let parent = create(&s, &t, "tasks", json!({ "title": "Plan party" })).await;
    let child = create(&s, &t, "tasks", json!({ "title": "Invite people", "parent_id": id(&parent) })).await;
    create(&s, &t, "tasks", json!({ "title": "Send cards", "parent_id": id(&child) })).await;
    create(&s, &t, "tasks", json!({ "title": "Unrelated" })).await;

    assert_eq!(s.delete(&url("tasks", &parent), &t).await.status, StatusCode::NO_CONTENT);
    assert_eq!(titles(&s.get("/api/v1/tasks", &t).await.body), ["Unrelated"]);
    for name in ["Plan party", "Invite people", "Send cards"] {
        assert!(s.vault(&format!("john/.trash/{name}.md")).exists(), "{name} in trash");
    }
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
        ("tasks", json!({ "title": "x", "repeat": "weekly" }), "invalid_repeat"),
        ("tasks", json!({ "title": "x", "duration_minutes": 0 }), "invalid_duration"),
        ("tasks", json!({ "title": "x", "duration_minutes": 10081 }), "invalid_duration"),
        ("tasks", json!({ "title": "x", "duration_minutes": -5 }), "invalid_body"),
        ("tasks", json!({ "title": "x", "duration_minutes": "45m" }), "invalid_body"),
        ("events", json!({ "title": "x", "start": "2026-12-05", "duration_minutes": 30 }), "invalid_body"),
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

#[sqlx::test]
async fn existing_files_are_indexed_and_given_ids(pool: PgPool) {
    let dir = tempfile::tempdir().unwrap();
    let vault = dir.path().join("vault/john");
    std::fs::create_dir_all(vault.join("Garden")).unwrap();
    std::fs::write(vault.join("Garden/Garden.md"), "---\ntype: project\n---\n").unwrap();
    std::fs::write(
        vault.join("Garden/Plant tulips.md"),
        "---\ntype: task\ndue: 2026-10-01\nmood: hopeful\n---\nRed ones.\n",
    )
    .unwrap();
    std::fs::write(vault.join("Garden/Plant tulips copy.md"), "---\ntype: task\n---\n").unwrap();
    std::fs::write(vault.join("Loose thought.md"), "Just text.\n").unwrap();
    // Hand-written oddities: a note with a task property, an event with no start.
    std::fs::write(vault.join("Odd note.md"), "---\ndue: 2026-10-01\n---\n").unwrap();
    std::fs::write(vault.join("Broken event.md"), "---\ntype: event\n---\n").unwrap();

    let s = TestServer::start_in(pool, dir, SignupMode::Open).await;
    let t = s.signup("john").await;

    let tasks = s.get("/api/v1/tasks?sort=title", &t).await.body;
    assert_eq!(titles(&tasks), ["Plant tulips", "Plant tulips copy"]);
    let tulips = &tasks["items"][0];
    assert_eq!(tulips["extra"], json!({ "mood": "hopeful" }));
    let garden = &s.get("/api/v1/projects", &t).await.body["items"][0];
    assert_eq!(garden["title"], "Garden");
    assert_eq!(tulips["project_id"], garden["id"]);

    let notes = s.get("/api/v1/notes", &t).await.body;
    assert_eq!(titles(&notes), ["Loose thought", "Odd note"]);
    assert!(notes["items"][1].get("due").is_none(), "properties of other kinds aren't exposed…");
    assert!(s.read("john/Odd note.md").contains("due: 2026-10-01"), "…but stay in the file");
    assert!(titles(&s.get("/api/v1/events", &t).await.body).is_empty(), "an event without start is left out");
    assert!(s.read("john/Broken event.md").ends_with("type: event\n---\n"), "and its file is kept");

    let text = s.read("john/Garden/Plant tulips.md");
    assert_eq!(text, format!("---\nid: {}\ntype: task\ndue: 2026-10-01\nmood: hopeful\n---\nRed ones.\n", id(tulips)));
    let loose = &notes["items"][0];
    assert_eq!(s.read("john/Loose thought.md"), format!("---\nid: {}\n---\nJust text.\n", id(loose)));
}

#[sqlx::test]
async fn copied_files_get_their_own_id(pool: PgPool) {
    let dir = tempfile::tempdir().unwrap();
    let vault = dir.path().join("vault/john");
    std::fs::create_dir_all(&vault).unwrap();
    let shared = "0193a1f2-7c4e-7b3a-9d10-5f2e8c1a4b6d";
    std::fs::write(vault.join("A.md"), format!("---\nid: {shared}\n---\n")).unwrap();
    std::fs::write(vault.join("A copy.md"), format!("---\nid: {shared}\n---\n")).unwrap();

    let s = TestServer::start_in(pool, dir, SignupMode::Open).await;
    let t = s.signup("john").await;
    let notes = s.get("/api/v1/notes", &t).await.body;
    let ids: Vec<_> = notes["items"].as_array().unwrap().iter().map(|i| i["id"].as_str().unwrap().to_owned()).collect();
    assert_eq!(ids.len(), 2);
    assert_ne!(ids[0], ids[1]);
    assert!(s.read("john/A.md").contains(shared), "the first file keeps the id");
}

#[sqlx::test]
async fn edits_made_outside_pronto_survive_an_update(pool: PgPool) {
    let (s, t) = server_with_user(pool).await;
    let task = create(&s, &t, "tasks", json!({ "title": "Write report" })).await;

    let path = "john/Inbox/Write report.md";
    let edited = s.read(path).replacen("type: task\n", "type: task\nreviewer: ana\n", 1) + "Draft in Docs.\n";
    std::fs::write(s.vault(path), &edited).unwrap();

    let updated = s.patch(&url("tasks", &task), &t, json!({ "priority": "urgent" })).await;
    assert_eq!(updated.status, StatusCode::OK, "{}", updated.body);
    assert_eq!(updated.body["extra"]["reviewer"], "ana");
    assert_eq!(updated.body["body"], "Draft in Docs.\n");
    let file = s.read(path);
    assert!(file.contains("priority: urgent\n") && file.contains("reviewer: ana\n"), "{file}");
}

#[sqlx::test]
async fn broken_files_are_left_alone(pool: PgPool) {
    let (s, t) = server_with_user(pool).await;
    let task = create(&s, &t, "tasks", json!({ "title": "Fragile" })).await;
    let path = "john/Inbox/Fragile.md";
    std::fs::write(s.vault(path), "---\ntitle: [unclosed\n---\n").unwrap();

    let res = s.patch(&url("tasks", &task), &t, json!({ "priority": "low" })).await;
    assert_eq!(res.status, StatusCode::CONFLICT);
    assert_eq!(res.body["error"]["code"], "file_unreadable");
    assert_eq!(s.read(path), "---\ntitle: [unclosed\n---\n");
}
