//! M3 + M4.6: list filters, sorting, pagination and search. Screens like
//! Today or a project page are built from these by the clients; the tests
//! below show the queries they use.

mod common;

use sqlx::PgPool;

use axum::http::StatusCode;
use common::TestServer;
use pronto_server::config::SignupMode;
use serde_json::{Value, json};

async fn setup(pool: PgPool) -> (TestServer, String) {
    let s = TestServer::start(pool, SignupMode::Open).await;
    let token = s.signup("john").await;
    (s, token)
}

async fn create(s: &TestServer, token: &str, collection: &str, body: Value) -> Value {
    let res = s.post(&format!("/api/v1/{collection}"), Some(token), body).await;
    assert_eq!(res.status, StatusCode::CREATED, "{}", res.body);
    res.body
}

fn titles(page: &Value) -> Vec<&str> {
    page["items"].as_array().unwrap().iter().map(|i| i["title"].as_str().unwrap()).collect()
}

#[sqlx::test]
async fn today_is_a_date_bound(pool: PgPool) {
    let (s, t) = setup(pool).await;
    create(&s, &t, "tasks", json!({ "title": "Pay rent", "due": "2026-12-05" })).await;
    create(&s, &t, "tasks", json!({ "title": "Late report", "due": "2026-12-01" })).await;
    create(&s, &t, "tasks", json!({ "title": "Next week", "due": "2026-12-12" })).await;
    create(&s, &t, "tasks", json!({ "title": "Undated" })).await;
    create(&s, &t, "tasks", json!({ "title": "Start report", "scheduled": "2026-12-05", "due": "2026-12-20" })).await;
    create(&s, &t, "events", json!({ "title": "Dentist", "start": "2026-12-05T10:00" })).await;
    create(&s, &t, "events", json!({ "title": "Conference", "start": "2026-12-04", "end": "2026-12-06" })).await;
    create(&s, &t, "events", json!({ "title": "Yesterday", "start": "2026-12-04T10:00" })).await;

    // Today + overdue in one request; the client splits them by date.
    let tasks = s.get("/api/v1/tasks?status=todo&date_to=2026-12-05&tz=Europe/Berlin", &t).await.body;
    assert_eq!(titles(&tasks), ["Late report", "Pay rent", "Start report"]);

    let events = s.get("/api/v1/events?from=2026-12-05&to=2026-12-05&tz=Europe/Berlin", &t).await.body;
    assert_eq!(titles(&events), ["Conference", "Dentist"], "all-day first, multi-day included");

    let bad = s.get("/api/v1/tasks?date_to=2026-12-05&tz=Mars/Olympus", &t).await;
    assert_eq!(bad.body["error"]["code"], "invalid_timezone");
}

#[sqlx::test]
async fn absolute_times_use_the_viewers_zone(pool: PgPool) {
    let (s, t) = setup(pool).await;
    create(&s, &t, "tasks", json!({ "title": "Late night", "due": "2026-12-04T23:30:00Z" })).await;
    let berlin = s.get("/api/v1/tasks?date_from=2026-12-05&date_to=2026-12-05&tz=Europe/Berlin", &t).await.body;
    assert_eq!(titles(&berlin), ["Late night"]);
    let utc = s.get("/api/v1/tasks?date_from=2026-12-05&date_to=2026-12-05", &t).await.body;
    assert!(titles(&utc).is_empty());
}

#[sqlx::test]
async fn whats_due_this_week_is_one_request(pool: PgPool) {
    let (s, t) = setup(pool).await;
    create(&s, &t, "tasks", json!({ "title": "Monday", "due": "2026-12-07" })).await;
    create(&s, &t, "tasks", json!({ "title": "Friday", "due": "2026-12-11T17:00" })).await;
    create(&s, &t, "tasks", json!({ "title": "Way later", "due": "2027-01-15" })).await;
    let week = s.get("/api/v1/tasks?status=todo&date_from=2026-12-07&date_to=2026-12-13", &t).await.body;
    assert_eq!(titles(&week), ["Monday", "Friday"]);
}

#[sqlx::test]
async fn inbox_is_a_filter(pool: PgPool) {
    let (s, t) = setup(pool).await;
    let p = create(&s, &t, "projects", json!({ "title": "Work" })).await;
    create(&s, &t, "tasks", json!({ "title": "Captured" })).await;
    create(&s, &t, "tasks", json!({ "title": "Filed", "project_id": p["id"] })).await;
    let done = create(&s, &t, "tasks", json!({ "title": "Done" })).await;
    s.patch(&format!("/api/v1/tasks/{}", done["id"].as_str().unwrap()), &t, json!({ "status": "done" })).await;

    assert_eq!(titles(&s.get("/api/v1/tasks?status=todo&project_id=none", &t).await.body), ["Captured"]);
}

#[sqlx::test]
async fn project_sections(pool: PgPool) {
    let (s, t) = setup(pool).await;
    let p = create(&s, &t, "projects", json!({ "title": "Move flat", "sections": ["Packing", "Admin"] })).await;
    let pid = p["id"].as_str().unwrap();
    assert!(s.read("john/move-flat/_project.md").contains("sections:\n- Packing\n- Admin\n"));
    create(&s, &t, "tasks", json!({ "title": "Buy boxes", "project_id": pid, "section": "Packing" })).await;
    create(&s, &t, "tasks", json!({ "title": "Change address", "project_id": pid, "section": "Admin" })).await;
    create(&s, &t, "tasks", json!({ "title": "Loose end", "project_id": pid })).await;

    let packing = s.get(&format!("/api/v1/tasks?project_id={pid}&section=Packing"), &t).await.body;
    assert_eq!(titles(&packing), ["Buy boxes"]);
    let unsectioned = s.get(&format!("/api/v1/tasks?project_id={pid}&section=none"), &t).await.body;
    assert_eq!(titles(&unsectioned), ["Loose end"]);

    let reordered = s.patch(&format!("/api/v1/projects/{pid}"), &t, json!({ "sections": ["Admin", "Packing"] })).await;
    assert_eq!(reordered.body["sections"], json!(["Admin", "Packing"]));
}

#[sqlx::test]
async fn task_filters_and_sorting(pool: PgPool) {
    let (s, t) = setup(pool).await;
    let parent = create(&s, &t, "tasks", json!({ "title": "Plan party", "tags": ["Home"] })).await;
    create(&s, &t, "tasks", json!({ "title": "Invite people", "parent_id": parent["id"], "priority": "urgent" })).await;
    create(&s, &t, "tasks", json!({ "title": "Groceries", "tags": ["home", "errands"], "priority": "low" })).await;

    assert_eq!(titles(&s.get("/api/v1/tasks?tag=home&sort=title", &t).await.body), ["Groceries", "Plan party"]);
    assert_eq!(titles(&s.get("/api/v1/tasks?tag=%23errands", &t).await.body), ["Groceries"]);
    assert_eq!(titles(&s.get("/api/v1/tasks?priority=urgent", &t).await.body), ["Invite people"]);
    let pid = parent["id"].as_str().unwrap();
    assert_eq!(titles(&s.get(&format!("/api/v1/tasks?parent_id={pid}"), &t).await.body), ["Invite people"]);
    assert_eq!(titles(&s.get("/api/v1/tasks?parent_id=none&sort=title", &t).await.body), ["Groceries", "Plan party"]);
    assert_eq!(
        titles(&s.get("/api/v1/tasks?sort=priority", &t).await.body),
        ["Invite people", "Groceries", "Plan party"]
    );
    assert_eq!(
        titles(&s.get("/api/v1/tasks?sort=created", &t).await.body),
        ["Plan party", "Invite people", "Groceries"]
    );
}

#[sqlx::test]
async fn pagination(pool: PgPool) {
    let (s, t) = setup(pool).await;
    for n in 1..=5 {
        create(&s, &t, "notes", json!({ "title": format!("Note {n}") })).await;
    }
    let mut seen = Vec::new();
    let mut cursor: Option<String> = None;
    loop {
        let url = match &cursor {
            Some(c) => format!("/api/v1/notes?limit=2&cursor={c}"),
            None => "/api/v1/notes?limit=2".to_owned(),
        };
        let page = s.get(&url, &t).await.body;
        seen.extend(titles(&page).into_iter().map(str::to_owned));
        match page["next_cursor"].as_str() {
            Some(next) => cursor = Some(next.to_owned()),
            None => break,
        }
    }
    assert_eq!(seen, ["Note 1", "Note 2", "Note 3", "Note 4", "Note 5"]);

    assert_eq!(s.get("/api/v1/notes?cursor=garbage", &t).await.body["error"]["code"], "invalid_cursor");
    assert_eq!(s.get("/api/v1/notes?limit=0", &t).await.status, StatusCode::BAD_REQUEST);
}

#[sqlx::test]
async fn bodies_on_request(pool: PgPool) {
    let (s, t) = setup(pool).await;
    create(&s, &t, "notes", json!({ "title": "Recipe", "body": "Flour, water.\n" })).await;
    assert!(s.get("/api/v1/notes", &t).await.body["items"][0].get("body").is_none());
    let with = s.get("/api/v1/notes?include=body", &t).await.body;
    assert_eq!(with["items"][0]["body"], "Flour, water.\n");
}

#[sqlx::test]
async fn search_finds_titles_bodies_and_tags(pool: PgPool) {
    let (s, t) = setup(pool).await;
    create(
        &s,
        &t,
        "notes",
        json!({ "title": "Café recommendations", "body": "Try the pastéis de nata near the river." }),
    )
    .await;
    create(&s, &t, "tasks", json!({ "title": "Book flights", "tags": ["travel"] })).await;
    create(&s, &t, "tasks", json!({ "title": "Renew passport", "body": "Needed before the flight." })).await;

    let search = |q: &'static str| {
        let s = &s;
        let t = &t;
        async move { s.get(&format!("/api/v1/search?q={q}"), t).await.body }
    };
    let hit_titles = |hits: &Value| -> Vec<String> {
        hits.as_array().unwrap().iter().map(|h| h["item"]["title"].as_str().unwrap().to_owned()).collect()
    };

    let hits = search("cafe").await;
    assert_eq!(hit_titles(&hits), ["Café recommendations"], "accents are ignored");
    assert_eq!(hits[0]["item"]["kind"], "note", "results are tagged with their kind");

    let hits = search("fli").await;
    assert_eq!(hit_titles(&hits), ["Book flights", "Renew passport"], "prefix; title matches rank first");
    assert_eq!(hits[0]["item"]["kind"], "task");
    assert_eq!(hits[0]["item"]["status"], "todo", "typed: task fields are there");
    // An excerpt of the body with the match marked (punctuation at the edges
    // may be left out).
    assert!(hits[1]["snippet"].as_str().unwrap().starts_with("Needed before the <mark>flight</mark>"), "{hits}");

    assert_eq!(hit_titles(&search("travel").await), ["Book flights"]);
    assert_eq!(hit_titles(&search("pasteis%20river").await), ["Café recommendations"]);
    assert!(hit_titles(&search("fli&kind=note").await).is_empty());

    for q in ["%22", "NEAR(a%20b)", "title%3Ax", "*", "a%20OR"] {
        let res = s.get(&format!("/api/v1/search?q={q}"), &t).await;
        assert_eq!(res.status, StatusCode::OK, "{q}: {}", res.body);
    }
}

#[sqlx::test]
async fn search_follows_changes_and_permissions(pool: PgPool) {
    let (s, john) = setup(pool).await;
    let ana = s.signup("ana").await;
    let note = create(&s, &john, "notes", json!({ "title": "Birthday gift ideas" })).await;
    let url = format!("/api/v1/notes/{}", note["id"].as_str().unwrap());

    assert!(s.get("/api/v1/search?q=gift", &ana).await.body.as_array().unwrap().is_empty(), "not ana's");

    s.patch(&url, &john, json!({ "title": "Anniversary plans" })).await;
    assert!(s.get("/api/v1/search?q=gift", &john).await.body.as_array().unwrap().is_empty());
    assert_eq!(s.get("/api/v1/search?q=anniv", &john).await.body[0]["item"]["title"], "Anniversary plans");

    s.delete(&url, &john).await;
    assert!(s.get("/api/v1/search?q=anniv", &john).await.body.as_array().unwrap().is_empty());
}
