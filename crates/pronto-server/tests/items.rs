//! M2: the content API. Every change must show up as Markdown in the vault.

mod common;

use axum::http::StatusCode;
use common::TestServer;
use pronto_server::config::SignupMode;
use serde_json::{Value, json};

async fn server_with_user() -> (TestServer, String) {
    let s = TestServer::start(SignupMode::Open).await;
    let token = s.signup("john").await;
    (s, token)
}

async fn create(s: &TestServer, token: &str, body: Value) -> Value {
    let res = s.post("/api/v1/items", Some(token), body).await;
    assert_eq!(res.status, StatusCode::CREATED, "{}", res.body);
    res.body
}

fn id(v: &Value) -> &str {
    v["id"].as_str().unwrap()
}

fn item_url(v: &Value) -> String {
    format!("/api/v1/items/{}", id(v))
}

#[tokio::test]
async fn task_without_project_goes_to_inbox() {
    let (s, t) = server_with_user().await;
    let task = create(
        &s,
        &t,
        json!({ "kind": "task", "title": "Buy milk", "due": "2026-12-05", "priority": "high", "tags": ["#errands"], "body": "Oat milk.\n" }),
    )
    .await;
    assert_eq!(task["path"], "john/Inbox/Buy milk.md");
    assert_eq!(task["status"], "todo");
    assert_eq!(task["project_id"], Value::Null);
    assert_eq!(task["tags"], json!(["errands"]));
    assert_eq!(task["body"], "Oat milk.\n");

    let file = s.read("john/Inbox/Buy milk.md");
    assert!(file.starts_with(&format!("---\nid: {}\ntype: task\n", id(&task))), "{file}");
    assert!(file.contains("priority: high\ndue: 2026-12-05\n"), "{file}");
    assert!(file.contains("tags:\n- errands\n"), "{file}");
    assert!(file.ends_with("---\nOat milk.\n"), "{file}");
    assert!(!file.contains("title:"), "title lives in the file name");

    let got = s.get(&item_url(&task), &t).await;
    assert_eq!(got.body["title"], "Buy milk");
    assert_eq!(got.body["body"], "Oat milk.\n");
}

#[tokio::test]
async fn projects_are_slug_folders_with_a_project_file() {
    let (s, t) = server_with_user().await;
    let work =
        create(&s, &t, json!({ "kind": "project", "title": "Work", "color": "#E44232", "body": "Overview." })).await;
    assert_eq!(work["path"], "john/work/_project.md");
    assert_eq!(work["title"], "Work");
    let file = s.read("john/work/_project.md");
    assert!(file.contains("type: project\ntitle: Work\n"), "{file}");
    assert!(file.ends_with("---\nOverview."), "{file}");

    let pid = id(&work);
    let task = create(&s, &t, json!({ "kind": "task", "title": "Fix login bug", "project_id": pid })).await;
    let event = create(&s, &t, json!({ "kind": "event", "title": "Sprint review", "project_id": pid, "start": "2026-12-10T14:00", "end": "2026-12-10T15:00", "location": "Room 2" })).await;
    let note =
        create(&s, &t, json!({ "kind": "note", "title": "Architecture", "project_id": pid, "body": "# Arch\n" })).await;
    let site = create(&s, &t, json!({ "kind": "project", "title": "Website", "project_id": pid })).await;

    assert_eq!(task["path"], "john/work/Fix login bug.md");
    assert_eq!(event["path"], "john/work/Sprint review.md");
    assert_eq!(note["path"], "john/work/Architecture.md");
    assert_eq!(site["path"], "john/work/website/_project.md");
    assert_eq!(site["project_id"], pid, "nested project's parent");
    assert!(s.read("john/work/Architecture.md").ends_with("---\n# Arch\n"));

    // Same title twice: the second folder is numbered, the title is not.
    let again = create(&s, &t, json!({ "kind": "project", "title": "Work" })).await;
    assert_eq!((again["path"].as_str(), again["title"].as_str()), (Some("john/work-2/_project.md"), Some("Work")));

    let in_work = s.get(&format!("/api/v1/items?project_id={pid}"), &t).await.body;
    let mut titles: Vec<_> = in_work.as_array().unwrap().iter().map(|i| i["title"].as_str().unwrap()).collect();
    titles.sort();
    assert_eq!(titles, ["Architecture", "Fix login bug", "Sprint review", "Website"]);
    assert!(in_work[0].get("body").is_none(), "lists leave bodies out");

    let projects = s.get("/api/v1/items?kind=project", &t).await.body;
    assert_eq!(projects.as_array().unwrap().len(), 3);
}

#[tokio::test]
async fn rename_handles_unsafe_titles_and_collisions() {
    let (s, t) = server_with_user().await;
    let a = create(&s, &t, json!({ "kind": "note", "title": "Plan" })).await;
    let b = create(&s, &t, json!({ "kind": "note", "title": "Plan" })).await;
    assert_eq!(b["path"], "john/Inbox/Plan (2).md");
    assert_eq!(b["title"], "Plan");
    assert!(s.read("john/Inbox/Plan (2).md").contains("title: Plan\n"));

    let renamed = s.patch(&item_url(&a), &t, json!({ "title": "Q1: goals / budget" })).await;
    assert_eq!(renamed.status, StatusCode::OK, "{}", renamed.body);
    assert_eq!(renamed.body["path"], "john/Inbox/Q1 goals budget.md");
    assert_eq!(renamed.body["title"], "Q1: goals / budget");
    assert!(!s.vault("john/Inbox/Plan.md").exists());
    assert!(s.read("john/Inbox/Q1 goals budget.md").contains("title: 'Q1: goals / budget'\n"));

    // Renaming to a clean title drops the `title` property again.
    let back = s.patch(&item_url(&a), &t, json!({ "title": "Goals" })).await;
    assert_eq!(back.body["path"], "john/Inbox/Goals.md");
    assert!(!s.read("john/Inbox/Goals.md").contains("title:"));
}

#[tokio::test]
async fn completing_and_reopening_tasks() {
    let (s, t) = server_with_user().await;
    let task = create(&s, &t, json!({ "kind": "task", "title": "Call dentist" })).await;

    let done = s.patch(&item_url(&task), &t, json!({ "status": "done" })).await.body;
    assert_eq!(done["status"], "done");
    assert!(done["completed"].as_str().unwrap().ends_with('Z'));
    assert!(s.read("john/Inbox/Call dentist.md").contains("status: done\n"));

    let todo = s.get("/api/v1/items?status=todo", &t).await.body;
    assert_eq!(todo.as_array().unwrap().len(), 0);

    let reopened = s.patch(&item_url(&task), &t, json!({ "status": "todo" })).await.body;
    assert_eq!(reopened["completed"], Value::Null);
}

#[tokio::test]
async fn moving_items_between_projects() {
    let (s, t) = server_with_user().await;
    let home = create(&s, &t, json!({ "kind": "project", "title": "Home" })).await;
    let task = create(&s, &t, json!({ "kind": "task", "title": "Fix sink" })).await;

    let moved = s.patch(&item_url(&task), &t, json!({ "project_id": id(&home) })).await.body;
    assert_eq!(moved["path"], "john/home/Fix sink.md");
    assert_eq!(moved["project_id"], id(&home));
    assert!(!s.vault("john/Inbox/Fix sink.md").exists());

    let back = s.patch(&item_url(&task), &t, json!({ "project_id": null })).await.body;
    assert_eq!(back["path"], "john/Inbox/Fix sink.md");
    assert_eq!(back["project_id"], Value::Null);

    let inbox = s.get("/api/v1/items?project_id=none&kind=task", &t).await.body;
    assert_eq!(inbox.as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn renaming_a_project_keeps_its_folder() {
    let (s, t) = server_with_user().await;
    let trip = create(&s, &t, json!({ "kind": "project", "title": "Trip to Lisbon" })).await;
    let task = create(&s, &t, json!({ "kind": "task", "title": "Book flights", "project_id": id(&trip) })).await;

    let renamed = s.patch(&item_url(&trip), &t, json!({ "title": "Portugal 2027" })).await.body;
    assert_eq!(renamed["title"], "Portugal 2027");
    assert_eq!(renamed["path"], "john/trip-to-lisbon/_project.md", "folder doesn't move");
    assert!(s.read("john/trip-to-lisbon/_project.md").contains("title: Portugal 2027\n"));
    assert_eq!(s.get(&item_url(&task), &t).await.body["path"], "john/trip-to-lisbon/Book flights.md");

    // Other changes keep the title.
    let colored = s.patch(&item_url(&trip), &t, json!({ "color": "#1E88E5" })).await.body;
    assert_eq!(colored["title"], "Portugal 2027");
}

#[tokio::test]
async fn nesting_projects_moves_their_folders() {
    let (s, t) = server_with_user().await;
    let work = create(&s, &t, json!({ "kind": "project", "title": "Work" })).await;
    let task = create(&s, &t, json!({ "kind": "task", "title": "Report", "project_id": id(&work) })).await;
    let clients = create(&s, &t, json!({ "kind": "project", "title": "Clients" })).await;

    let nested = s.patch(&item_url(&work), &t, json!({ "project_id": id(&clients) })).await.body;
    assert_eq!(nested["path"], "john/clients/work/_project.md");
    assert_eq!(nested["project_id"], id(&clients));
    assert_eq!(s.get(&item_url(&task), &t).await.body["path"], "john/clients/work/Report.md", "children follow");
    assert!(!s.vault("john/work").exists());

    let cycle = s.patch(&item_url(&clients), &t, json!({ "project_id": id(&work) })).await;
    assert_eq!(cycle.status, StatusCode::BAD_REQUEST);
    assert_eq!(cycle.body["error"]["code"], "project_cycle");

    // Back to the top level; a name clash there gets a numbered folder.
    create(&s, &t, json!({ "kind": "project", "title": "Work" })).await;
    let top = s.patch(&item_url(&work), &t, json!({ "project_id": null })).await.body;
    assert_eq!(top["path"], "john/work-2/_project.md");
    assert_eq!(top["project_id"], Value::Null);

    // Everything is still consistent after a restart (index rebuilt from disk).
    let s = TestServer::start_in(s.dir, SignupMode::Open).await;
    let task_again = s.get(&item_url(&task), &t).await.body;
    assert_eq!(task_again["path"], "john/work-2/Report.md");
    assert_eq!(task_again["project_id"], id(&work));
    assert_eq!(s.get(&item_url(&work), &t).await.body["title"], "Work");
}

#[tokio::test]
async fn subtasks_live_with_their_parent() {
    let (s, t) = server_with_user().await;
    let home = create(&s, &t, json!({ "kind": "project", "title": "Home" })).await;
    let parent = create(&s, &t, json!({ "kind": "task", "title": "Move flat", "project_id": id(&home) })).await;
    let child = create(&s, &t, json!({ "kind": "task", "title": "Pack books", "parent_id": id(&parent) })).await;
    assert_eq!(child["project_id"], id(&home));
    assert_eq!(child["parent_id"], id(&parent));

    let cycle = s.patch(&item_url(&parent), &t, json!({ "parent_id": id(&child) })).await;
    assert_eq!(cycle.body["error"]["code"], "parent_cycle");
}

#[tokio::test]
async fn delete_moves_to_trash() {
    let (s, t) = server_with_user().await;
    let note = create(&s, &t, json!({ "kind": "note", "title": "Old idea" })).await;
    let proj = create(&s, &t, json!({ "kind": "project", "title": "Side project" })).await;
    let inner = create(&s, &t, json!({ "kind": "task", "title": "Ship", "project_id": id(&proj) })).await;

    assert_eq!(s.delete(&item_url(&note), &t).await.status, StatusCode::NO_CONTENT);
    assert!(s.vault("john/.trash/Old idea.md").exists());
    assert_eq!(s.get(&item_url(&note), &t).await.status, StatusCode::NOT_FOUND);

    assert_eq!(s.delete(&item_url(&proj), &t).await.status, StatusCode::NO_CONTENT);
    assert!(s.vault("john/.trash/side-project/Ship.md").exists());
    assert_eq!(s.get(&item_url(&inner), &t).await.status, StatusCode::NOT_FOUND);
    assert!(s.get("/api/v1/items", &t).await.body.as_array().unwrap().is_empty());
}

#[tokio::test]
async fn other_users_items_are_invisible() {
    let (s, john) = server_with_user().await;
    let ana = s.signup("ana").await;
    let secret = create(&s, &john, json!({ "kind": "note", "title": "Surprise party" })).await;

    assert_eq!(s.get(&item_url(&secret), &ana).await.status, StatusCode::NOT_FOUND);
    assert_eq!(s.patch(&item_url(&secret), &ana, json!({ "title": "x" })).await.status, StatusCode::NOT_FOUND);
    assert_eq!(s.delete(&item_url(&secret), &ana).await.status, StatusCode::NOT_FOUND);
    assert!(s.get("/api/v1/items", &ana).await.body.as_array().unwrap().is_empty());

    let res =
        s.post("/api/v1/items", Some(&ana), json!({ "kind": "task", "title": "x", "project_id": id(&secret) })).await;
    assert_eq!(res.status, StatusCode::BAD_REQUEST);
    let me = s.get("/api/v1/me", &john).await.body;
    let john_space = me["spaces"][0]["id"].as_str().unwrap();
    let res =
        s.post("/api/v1/items", Some(&ana), json!({ "kind": "task", "title": "x", "space_id": john_space })).await;
    assert_eq!(res.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn validation() {
    let (s, t) = server_with_user().await;
    let cases = [
        (json!({ "title": "x" }), "invalid_body"),
        (json!({ "kind": "chore", "title": "x" }), "invalid_body"),
        (json!({ "kind": "task" }), "title_required"),
        (json!({ "kind": "task", "title": "   " }), "title_required"),
        (json!({ "kind": "event", "title": "Party" }), "start_required"),
        (json!({ "kind": "note", "title": "x", "due": "2026-12-05" }), "field_not_allowed"),
        (json!({ "kind": "task", "title": "x", "due": "next friday" }), "invalid_body"),
        (json!({ "kind": "task", "title": "x", "duedate": "2026-12-05" }), "invalid_body"),
        (json!({ "kind": "project", "title": "x", "color": "red" }), "invalid_color"),
        (json!({ "kind": "task", "title": "x", "repeat": "weekly" }), "invalid_repeat"),
        (json!({ "kind": "task", "title": "x", "extra": { "due": "x" } }), "reserved_property"),
    ];
    for (body, code) in cases {
        let res = s.post("/api/v1/items", Some(&t), body.clone()).await;
        assert_eq!(res.status, StatusCode::BAD_REQUEST, "{body}: {}", res.body);
        assert_eq!(res.body["error"]["code"], code, "{body}");
    }
    assert_eq!(s.get("/api/v1/items/not-a-uuid", &t).await.status, StatusCode::NOT_FOUND);
    assert_eq!(s.get("/api/v1/items?kind=chore", &t).await.body["error"]["code"], "invalid_query");
    // Nothing was written.
    assert!(!s.vault("john/Inbox").exists());
}

#[tokio::test]
async fn existing_files_are_indexed_and_given_ids() {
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

    let s = TestServer::start_in(dir, SignupMode::Open).await;
    let t = s.signup("john").await;
    let items = s.get("/api/v1/items", &t).await.body;
    let items = items.as_array().unwrap();
    assert_eq!(items.len(), 4);

    let tulips = items.iter().find(|i| i["title"] == "Plant tulips").unwrap();
    assert_eq!(tulips["kind"], "task");
    assert_eq!(tulips["extra"], json!({ "mood": "hopeful" }));
    let garden = items.iter().find(|i| i["title"] == "Garden").unwrap();
    assert_eq!(tulips["project_id"], garden["id"]);
    let loose = items.iter().find(|i| i["title"] == "Loose thought").unwrap();
    assert_eq!(loose["kind"], "note");

    // Ids were written into the files; nothing else changed.
    let text = s.read("john/Garden/Plant tulips.md");
    assert_eq!(text, format!("---\nid: {}\ntype: task\ndue: 2026-10-01\nmood: hopeful\n---\nRed ones.\n", id(tulips)));
    assert_eq!(s.read("john/Loose thought.md"), format!("---\nid: {}\n---\nJust text.\n", id(loose)));
}

#[tokio::test]
async fn copied_files_get_their_own_id() {
    let dir = tempfile::tempdir().unwrap();
    let vault = dir.path().join("vault/john");
    std::fs::create_dir_all(&vault).unwrap();
    let shared = "0193a1f2-7c4e-7b3a-9d10-5f2e8c1a4b6d";
    std::fs::write(vault.join("A.md"), format!("---\nid: {shared}\n---\n")).unwrap();
    std::fs::write(vault.join("A copy.md"), format!("---\nid: {shared}\n---\n")).unwrap();

    let s = TestServer::start_in(dir, SignupMode::Open).await;
    let t = s.signup("john").await;
    let items = s.get("/api/v1/items", &t).await.body;
    let ids: Vec<_> = items.as_array().unwrap().iter().map(|i| i["id"].as_str().unwrap().to_owned()).collect();
    assert_eq!(ids.len(), 2);
    assert_ne!(ids[0], ids[1]);
    assert!(s.read("john/A.md").contains(shared), "the first file keeps the id");
}

#[tokio::test]
async fn edits_made_outside_pronto_survive_an_update() {
    let (s, t) = server_with_user().await;
    let task = create(&s, &t, json!({ "kind": "task", "title": "Write report" })).await;

    // Someone edits the file in Obsidian: adds a property and changes the body.
    let path = "john/Inbox/Write report.md";
    let edited = s.read(path).replacen("type: task\n", "type: task\nreviewer: ana\n", 1) + "Draft in Docs.\n";
    std::fs::write(s.vault(path), &edited).unwrap();

    let updated = s.patch(&item_url(&task), &t, json!({ "priority": "urgent" })).await;
    assert_eq!(updated.status, StatusCode::OK, "{}", updated.body);
    assert_eq!(updated.body["extra"]["reviewer"], "ana");
    assert_eq!(updated.body["body"], "Draft in Docs.\n");
    let file = s.read(path);
    assert!(file.contains("priority: urgent\n") && file.contains("reviewer: ana\n"), "{file}");
}

#[tokio::test]
async fn broken_files_are_left_alone() {
    let (s, t) = server_with_user().await;
    let task = create(&s, &t, json!({ "kind": "task", "title": "Fragile" })).await;
    let path = "john/Inbox/Fragile.md";
    std::fs::write(s.vault(path), "---\ntitle: [unclosed\n---\n").unwrap();

    let res = s.patch(&item_url(&task), &t, json!({ "priority": "low" })).await;
    assert_eq!(res.status, StatusCode::CONFLICT);
    assert_eq!(res.body["error"]["code"], "file_unreadable");
    assert_eq!(s.read(path), "---\ntitle: [unclosed\n---\n");
}
