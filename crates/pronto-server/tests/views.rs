//! M3: views, search and filters, through the HTTP API.

mod common;

use axum::http::StatusCode;
use common::TestServer;
use pronto_server::config::SignupMode;
use serde_json::{Value, json};

async fn setup() -> (TestServer, String) {
    let s = TestServer::start(SignupMode::Open).await;
    let token = s.signup("john").await;
    (s, token)
}

async fn create(s: &TestServer, token: &str, body: Value) -> Value {
    let res = s.post("/api/v1/items", Some(token), body).await;
    assert_eq!(res.status, StatusCode::CREATED, "{}", res.body);
    res.body
}

fn titles(list: &Value) -> Vec<&str> {
    list.as_array().unwrap().iter().map(|i| i["title"].as_str().unwrap()).collect()
}

#[tokio::test]
async fn today_view() {
    let (s, t) = setup().await;
    create(&s, &t, json!({ "kind": "task", "title": "Pay rent", "due": "2026-12-05" })).await;
    create(&s, &t, json!({ "kind": "task", "title": "Late report", "due": "2026-12-01" })).await;
    create(&s, &t, json!({ "kind": "task", "title": "Next week", "due": "2026-12-12" })).await;
    create(&s, &t, json!({ "kind": "task", "title": "Undated" })).await;
    create(&s, &t, json!({ "kind": "event", "title": "Dentist", "start": "2026-12-05T10:00" })).await;

    let today = s.get("/api/v1/views/today?tz=Europe/Berlin&date=2026-12-05", &t).await;
    assert_eq!(today.status, StatusCode::OK, "{}", today.body);
    assert_eq!(today.body["date"], "2026-12-05");
    assert_eq!(today.body["timezone"], "Europe/Berlin");
    assert_eq!(titles(&today.body["tasks"]), ["Pay rent"]);
    assert_eq!(titles(&today.body["overdue"]), ["Late report"]);
    assert_eq!(titles(&today.body["events"]), ["Dentist"]);
    assert!(today.body["tasks"][0]["space_id"].is_string());

    let bad = s.get("/api/v1/views/today?tz=Mars/Olympus", &t).await;
    assert_eq!(bad.body["error"]["code"], "invalid_timezone");
}

#[tokio::test]
async fn whats_due_this_week_is_one_request() {
    let (s, t) = setup().await;
    create(&s, &t, json!({ "kind": "task", "title": "Monday", "due": "2026-12-07" })).await;
    create(&s, &t, json!({ "kind": "task", "title": "Friday", "due": "2026-12-11T17:00" })).await;
    create(&s, &t, json!({ "kind": "task", "title": "Way later", "due": "2027-01-15" })).await;

    let week = s.get("/api/v1/views/upcoming?start=2026-12-07&days=7&tz=Europe/Berlin", &t).await.body;
    assert_eq!(week["start"], "2026-12-07");
    assert_eq!(week["end"], "2026-12-13");
    let days = week["days"].as_array().unwrap();
    assert_eq!(days.len(), 7);
    assert_eq!(titles(&days[0]["tasks"]), ["Monday"]);
    assert_eq!(titles(&days[4]["tasks"]), ["Friday"]);
    assert!(days.iter().all(|d| d["events"].as_array().unwrap().is_empty()));

    let res = s.get("/api/v1/views/upcoming?days=1000", &t).await;
    assert_eq!(res.status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn inbox_view() {
    let (s, t) = setup().await;
    let p = create(&s, &t, json!({ "kind": "project", "title": "Work" })).await;
    create(&s, &t, json!({ "kind": "task", "title": "Captured" })).await;
    create(&s, &t, json!({ "kind": "task", "title": "Filed", "project_id": p["id"] })).await;
    create(&s, &t, json!({ "kind": "note", "title": "Thought" })).await;
    let done = create(&s, &t, json!({ "kind": "task", "title": "Done" })).await;
    s.patch(&format!("/api/v1/items/{}", done["id"].as_str().unwrap()), &t, json!({ "status": "done" })).await;

    assert_eq!(titles(&s.get("/api/v1/views/inbox", &t).await.body), ["Captured"]);
}

#[tokio::test]
async fn project_view_groups_sections_and_docs() {
    let (s, t) = setup().await;
    let p = create(&s, &t, json!({ "kind": "project", "title": "Move flat", "body": "Moving on Jan 15.\n", "sections": ["Packing", "Admin"] })).await;
    let pid = p["id"].as_str().unwrap();
    assert!(s.read("john/move-flat/_project.md").contains("sections:\n- Packing\n- Admin\n"));

    create(&s, &t, json!({ "kind": "task", "title": "Buy boxes", "project_id": pid, "section": "Packing" })).await;
    create(
        &s,
        &t,
        json!({ "kind": "task", "title": "Change address", "project_id": pid, "section": "Admin", "priority": "high" }),
    )
    .await;
    create(&s, &t, json!({ "kind": "task", "title": "Loose end", "project_id": pid })).await;
    create(&s, &t, json!({ "kind": "note", "title": "Inventory", "project_id": pid })).await;
    create(&s, &t, json!({ "kind": "project", "title": "Furniture", "project_id": pid })).await;
    let old = create(&s, &t, json!({ "kind": "task", "title": "Give notice", "project_id": pid })).await;
    s.patch(&format!("/api/v1/items/{}", old["id"].as_str().unwrap()), &t, json!({ "status": "done" })).await;

    let page = s.get(&format!("/api/v1/views/projects/{pid}"), &t).await;
    assert_eq!(page.status, StatusCode::OK, "{}", page.body);
    let page = page.body;
    assert_eq!(page["project"]["title"], "Move flat");
    assert_eq!(page["project"]["body"], "Moving on Jan 15.\n");
    let sections: Vec<_> = page["sections"].as_array().unwrap().iter().map(|s| s["name"].clone()).collect();
    assert_eq!(sections, [Value::Null, json!("Packing"), json!("Admin")]);
    assert_eq!(titles(&page["sections"][0]["items"]), ["Loose end"]);
    assert_eq!(titles(&page["sections"][2]["items"]), ["Change address"]);
    assert_eq!(titles(&page["notes"]), ["Inventory"]);
    assert_eq!(titles(&page["projects"]), ["Furniture"]);
    assert!(page["completed"].as_array().unwrap().is_empty());

    let with_done = s.get(&format!("/api/v1/views/projects/{pid}?include_completed=true"), &t).await.body;
    assert_eq!(titles(&with_done["completed"]), ["Give notice"]);

    // Reorder sections: only the project file changes.
    let reordered = s.patch(&format!("/api/v1/items/{pid}"), &t, json!({ "sections": ["Admin", "Packing"] })).await;
    assert_eq!(reordered.body["sections"], json!(["Admin", "Packing"]));
    let task = create(&s, &t, json!({ "kind": "task", "title": "x" })).await;
    let res =
        s.patch(&format!("/api/v1/items/{}", task["id"].as_str().unwrap()), &t, json!({ "sections": ["a"] })).await;
    assert_eq!(res.body["error"]["code"], "field_not_allowed");

    // Only projects have a project page.
    let res = s.get(&format!("/api/v1/views/projects/{}", task["id"].as_str().unwrap()), &t).await;
    assert_eq!(res.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn search_finds_titles_bodies_and_tags() {
    let (s, t) = setup().await;
    create(
        &s,
        &t,
        json!({ "kind": "note", "title": "Café recommendations", "body": "Try the pastéis de nata near the river." }),
    )
    .await;
    create(&s, &t, json!({ "kind": "task", "title": "Book flights", "tags": ["travel"] })).await;
    create(&s, &t, json!({ "kind": "task", "title": "Renew passport", "body": "Needed before the flight." })).await;

    let hits = s.get("/api/v1/search?q=cafe", &t).await.body;
    assert_eq!(titles(&hits), ["Café recommendations"], "accents are ignored");

    let hits = s.get("/api/v1/search?q=fli", &t).await.body;
    assert_eq!(titles(&hits), ["Book flights", "Renew passport"], "prefix; title matches rank first");
    assert_eq!(hits[1]["snippet"], "Needed before the <mark>flight</mark>.");

    assert_eq!(titles(&s.get("/api/v1/search?q=travel", &t).await.body), ["Book flights"]);
    assert_eq!(titles(&s.get("/api/v1/search?q=pasteis%20river", &t).await.body), ["Café recommendations"]);
    assert_eq!(titles(&s.get("/api/v1/search?q=fli&kind=note", &t).await.body), Vec::<&str>::new());

    // FTS syntax in the input is just text, never an error.
    for q in ["%22", "NEAR(a%20b)", "title%3Ax", "*", "a%20OR"] {
        let res = s.get(&format!("/api/v1/search?q={q}"), &t).await;
        assert_eq!(res.status, StatusCode::OK, "{q}: {}", res.body);
    }
}

#[tokio::test]
async fn search_follows_changes_and_permissions() {
    let (s, john) = setup().await;
    let ana = s.signup("ana").await;
    let note = create(&s, &john, json!({ "kind": "note", "title": "Birthday gift ideas" })).await;
    let url = format!("/api/v1/items/{}", note["id"].as_str().unwrap());

    assert!(s.get("/api/v1/search?q=gift", &ana).await.body.as_array().unwrap().is_empty(), "not ana's");

    s.patch(&url, &john, json!({ "title": "Anniversary plans" })).await;
    assert!(s.get("/api/v1/search?q=gift", &john).await.body.as_array().unwrap().is_empty());
    assert_eq!(titles(&s.get("/api/v1/search?q=anniv", &john).await.body), ["Anniversary plans"]);

    s.delete(&url, &john).await;
    assert!(s.get("/api/v1/search?q=anniv", &john).await.body.as_array().unwrap().is_empty());
}

#[tokio::test]
async fn item_filters() {
    let (s, t) = setup().await;
    let parent = create(&s, &t, json!({ "kind": "task", "title": "Plan party", "tags": ["Home"] })).await;
    create(
        &s,
        &t,
        json!({ "kind": "task", "title": "Invite people", "parent_id": parent["id"], "priority": "urgent" }),
    )
    .await;
    create(&s, &t, json!({ "kind": "task", "title": "Groceries", "tags": ["home", "errands"] })).await;

    assert_eq!(
        titles(&s.get("/api/v1/items?tag=home", &t).await.body),
        ["Groceries", "Plan party"],
        "case-insensitive"
    );
    assert_eq!(titles(&s.get("/api/v1/items?tag=%23errands", &t).await.body), ["Groceries"]);
    assert_eq!(titles(&s.get("/api/v1/items?priority=urgent", &t).await.body), ["Invite people"]);
    let pid = parent["id"].as_str().unwrap();
    assert_eq!(titles(&s.get(&format!("/api/v1/items?parent_id={pid}"), &t).await.body), ["Invite people"]);
}

#[tokio::test]
async fn deleting_a_task_trashes_its_subtasks() {
    let (s, t) = setup().await;
    let parent = create(&s, &t, json!({ "kind": "task", "title": "Plan party" })).await;
    let child = create(&s, &t, json!({ "kind": "task", "title": "Invite people", "parent_id": parent["id"] })).await;
    create(&s, &t, json!({ "kind": "task", "title": "Send cards", "parent_id": child["id"] })).await;
    create(&s, &t, json!({ "kind": "task", "title": "Unrelated" })).await;

    let res = s.delete(&format!("/api/v1/items/{}", parent["id"].as_str().unwrap()), &t).await;
    assert_eq!(res.status, StatusCode::NO_CONTENT);
    assert_eq!(titles(&s.get("/api/v1/items", &t).await.body), ["Unrelated"]);
    for name in ["Plan party", "Invite people", "Send cards"] {
        assert!(s.vault(&format!("john/.trash/{name}.md")).exists(), "{name} in trash");
    }
}
