//! M11: shared spaces, members and roles, and moving projects between spaces.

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

struct People {
    s: TestServer,
    john: String,
    ana: String,
    bob: String,
}

async fn people(pool: PgPool) -> People {
    let s = TestServer::start(pool, SignupMode::Open).await;
    let john = s.signup("john").await;
    let ana = s.signup("ana").await;
    let bob = s.signup("bob").await;
    People { s, john, ana, bob }
}

async fn create(s: &TestServer, token: &str, collection: &str, body: Value) -> Value {
    let res = s.post(&format!("/api/v1/{collection}"), Some(token), body).await;
    assert_eq!(res.status, StatusCode::CREATED, "{collection}: {}", res.body);
    res.body
}

fn id(v: &Value) -> String {
    v["id"].as_str().unwrap().to_owned()
}

fn titles(page: &Value) -> Vec<&str> {
    let mut t: Vec<&str> = page["items"].as_array().unwrap().iter().map(|i| i["title"].as_str().unwrap()).collect();
    t.sort();
    t
}

/// John's shared space "Home", with Ana in it as `role`.
async fn home_with_ana(p: &People, role: &str) -> String {
    let home = create(&p.s, &p.john, "spaces", json!({ "name": "Home" })).await;
    let res =
        p.s.post(
            &format!("/api/v1/spaces/{}/members", id(&home)),
            Some(&p.john),
            json!({ "username": "ana", "role": role }),
        )
        .await;
    assert_eq!(res.status, StatusCode::CREATED, "{}", res.body);
    id(&home)
}

async fn user_id(s: &TestServer, token: &str) -> String {
    s.get("/api/v1/me", token).await.body["user"]["id"].as_str().unwrap().to_owned()
}

async fn pull(s: &TestServer, token: &str, cursor: Option<&str>) -> Value {
    let url = cursor.map_or_else(|| "/api/v1/sync".to_owned(), |c| format!("/api/v1/sync?cursor={c}"));
    let res = s.get(&url, token).await;
    assert_eq!(res.status, StatusCode::OK, "{}", res.body);
    res.body
}

fn ids(list: &Value) -> Vec<String> {
    let mut v: Vec<String> = list.as_array().unwrap().iter().map(|i| i["id"].as_str().unwrap().to_owned()).collect();
    v.sort();
    v
}

#[sqlx::test]
async fn sharing_a_project_with_a_partner(pool: PgPool) {
    let p = people(pool).await;
    let home = home_with_ana(&p, "editor").await;

    // John's project, still in his personal space: private.
    let groceries = create(&p.s, &p.john, "projects", json!({ "title": "Groceries" })).await;
    let milk = create(&p.s, &p.john, "tasks", json!({ "title": "Milk", "project_id": id(&groceries) })).await;
    let oats = create(&p.s, &p.john, "tasks", json!({ "title": "Oats", "parent_id": id(&milk) })).await;
    assert_eq!(p.s.get(&format!("/api/v1/tasks/{}", id(&milk)), &p.ana).await.status, StatusCode::NOT_FOUND);

    // Moving the project into Home shares it, with everything in it.
    let moved = p.s.patch(&format!("/api/v1/projects/{}", id(&groceries)), &p.john, json!({ "space_id": home })).await;
    assert_eq!(moved.status, StatusCode::OK, "{}", moved.body);
    assert_eq!(moved.body["space_id"], home.as_str());
    assert_eq!(titles(&p.s.get("/api/v1/tasks", &p.ana).await.body), ["Milk", "Oats"]);
    let task = p.s.get(&format!("/api/v1/tasks/{}", id(&oats)), &p.ana).await.body;
    assert_eq!(task["space_id"], home.as_str());

    // Ana edits; John sees it. Bob, not in Home, sees nothing.
    let res = p.s.patch(&format!("/api/v1/tasks/{}", id(&milk)), &p.ana, json!({ "title": "Oat milk" })).await;
    assert_eq!(res.status, StatusCode::OK);
    assert_eq!(p.s.get(&format!("/api/v1/tasks/{}", id(&milk)), &p.john).await.body["title"], "Oat milk");
    assert_eq!(p.s.get(&format!("/api/v1/tasks/{}", id(&milk)), &p.bob).await.status, StatusCode::NOT_FOUND);
    assert!(titles(&p.s.get("/api/v1/tasks", &p.bob).await.body).is_empty());

    // The space and its members.
    let space = p.s.get(&format!("/api/v1/spaces/{home}"), &p.ana).await.body;
    assert_eq!((space["name"].as_str(), space["role"].as_str()), (Some("Home"), Some("editor")));
    let members: Vec<(&str, &str)> = space["members"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| (m["username"].as_str().unwrap(), m["role"].as_str().unwrap()))
        .collect();
    assert_eq!(members, [("john", "owner"), ("ana", "editor")]);
    let me = p.s.get("/api/v1/me", &p.ana).await.body;
    assert_eq!(me["spaces"].as_array().unwrap().len(), 2, "personal + Home");
    assert_eq!(p.s.get(&format!("/api/v1/spaces/{home}"), &p.bob).await.status, StatusCode::NOT_FOUND);
}

#[sqlx::test]
async fn contributors_create_and_edit_but_dont_delete(pool: PgPool) {
    let p = people(pool).await;
    let home = home_with_ana(&p, "contributor").await;
    let project = create(&p.s, &p.john, "projects", json!({ "title": "Garden", "space_id": home })).await;

    let task = create(&p.s, &p.ana, "tasks", json!({ "title": "Water", "project_id": id(&project) })).await;
    assert_eq!(task["space_id"], home.as_str(), "created in the project's space");
    let res = p.s.patch(&format!("/api/v1/tasks/{}", id(&task)), &p.ana, json!({ "priority": "high" })).await;
    assert_eq!(res.status, StatusCode::OK);

    let res = p.s.delete(&format!("/api/v1/tasks/{}", id(&task)), &p.ana).await;
    assert_eq!(res.status, StatusCode::FORBIDDEN);
    assert_eq!(res.body["error"]["code"], "delete_not_allowed");
    // Moving something out of the space removes it for everyone: same rule.
    let ana_personal = p.s.get("/api/v1/me", &p.ana).await.body["spaces"][0]["id"].as_str().unwrap().to_owned();
    let res =
        p.s.patch(&format!("/api/v1/projects/{}", id(&project)), &p.ana, json!({ "space_id": ana_personal })).await;
    assert_eq!(res.status, StatusCode::FORBIDDEN);
    assert_eq!(res.body["error"]["code"], "delete_not_allowed");

    // Through sync too.
    let at = format!("{:016}-0000-phone", jiff::Timestamp::now().as_millisecond() + 1000);
    let res =
        p.s.post(
            "/api/v1/sync",
            Some(&p.ana),
            json!({ "mutations": [{ "id": 1, "op": "delete", "kind": "task", "item_id": id(&task), "at": at }] }),
        )
        .await;
    assert_eq!(res.body["results"][0]["status"], "rejected");
    assert_eq!(res.body["results"][0]["error"]["code"], "delete_not_allowed");
    assert_eq!(p.s.get(&format!("/api/v1/tasks/{}", id(&task)), &p.john).await.status, StatusCode::OK);

    // As an editor, she can.
    let ana_id = user_id(&p.s, &p.ana).await;
    let res = p.s.patch(&format!("/api/v1/spaces/{home}/members/{ana_id}"), &p.john, json!({ "role": "editor" })).await;
    assert_eq!(res.status, StatusCode::NO_CONTENT);
    assert_eq!(p.s.delete(&format!("/api/v1/tasks/{}", id(&task)), &p.ana).await.status, StatusCode::NO_CONTENT);
}

#[sqlx::test]
async fn only_owners_manage_the_space(pool: PgPool) {
    let p = people(pool).await;
    let home = home_with_ana(&p, "editor").await;
    let john_id = user_id(&p.s, &p.john).await;
    let ana_id = user_id(&p.s, &p.ana).await;

    let add = |token: &str, username: &str, role: &str| {
        let (s, url, token) = (&p.s, format!("/api/v1/spaces/{home}/members"), token.to_owned());
        let body = json!({ "username": username, "role": role });
        async move { s.post(&url, Some(&token), body).await }
    };
    let res = add(&p.ana, "bob", "editor").await;
    assert_eq!((res.status, res.body["error"]["code"].as_str()), (StatusCode::FORBIDDEN, Some("owner_only")));
    let res = p.s.patch(&format!("/api/v1/spaces/{home}"), &p.ana, json!({ "name": "Mine" })).await;
    assert_eq!(res.body["error"]["code"], "owner_only");

    let res = add(&p.john, "nobody", "editor").await;
    assert_eq!(res.body["error"]["code"], "unknown_user");
    let res = add(&p.john, "ana", "editor").await;
    assert_eq!((res.status, res.body["error"]["code"].as_str()), (StatusCode::CONFLICT, Some("already_member")));

    // Personal spaces stay private.
    let personal = p.s.get("/api/v1/me", &p.john).await.body["spaces"][0]["id"].as_str().unwrap().to_owned();
    let res =
        p.s.post(
            &format!("/api/v1/spaces/{personal}/members"),
            Some(&p.john),
            json!({ "username": "ana", "role": "editor" }),
        )
        .await;
    assert_eq!(res.body["error"]["code"], "personal_space");

    // A space always keeps an owner.
    let res = p.s.delete(&format!("/api/v1/spaces/{home}/members/{john_id}"), &p.john).await;
    assert_eq!((res.status, res.body["error"]["code"].as_str()), (StatusCode::CONFLICT, Some("last_owner")));
    let res =
        p.s.patch(&format!("/api/v1/spaces/{home}/members/{john_id}"), &p.john, json!({ "role": "editor" })).await;
    assert_eq!(res.body["error"]["code"], "last_owner");

    // Renaming works for owners; Ana can leave.
    let res = p.s.patch(&format!("/api/v1/spaces/{home}"), &p.john, json!({ "name": "Our home" })).await;
    assert_eq!(res.body["name"], "Our home");
    assert_eq!(
        p.s.delete(&format!("/api/v1/spaces/{home}/members/{ana_id}"), &p.ana).await.status,
        StatusCode::NO_CONTENT
    );
    assert_eq!(p.s.get(&format!("/api/v1/spaces/{home}"), &p.ana).await.status, StatusCode::NOT_FOUND);
}

#[sqlx::test]
async fn items_in_a_project_move_with_it(pool: PgPool) {
    let p = people(pool).await;
    let home = home_with_ana(&p, "editor").await;
    let project = create(&p.s, &p.john, "projects", json!({ "title": "Trip" })).await;
    let task = create(&p.s, &p.john, "tasks", json!({ "title": "Book", "project_id": id(&project) })).await;

    let res = p.s.patch(&format!("/api/v1/tasks/{}", id(&task)), &p.john, json!({ "space_id": home })).await;
    assert_eq!(res.body["error"]["code"], "move_with_parent");
    // Taking it out of the project in the same change is fine.
    let res =
        p.s.patch(&format!("/api/v1/tasks/{}", id(&task)), &p.john, json!({ "space_id": home, "project_id": null }))
            .await;
    assert_eq!(res.status, StatusCode::OK, "{}", res.body);
    assert_eq!(titles(&p.s.get("/api/v1/tasks", &p.ana).await.body), ["Book"]);

    // A space you're not in looks like one that doesn't exist.
    let bob_space = p.s.get("/api/v1/me", &p.bob).await.body["spaces"][0]["id"].as_str().unwrap().to_owned();
    let res = p.s.patch(&format!("/api/v1/projects/{}", id(&project)), &p.john, json!({ "space_id": bob_space })).await;
    assert_eq!(res.status, StatusCode::NOT_FOUND);
}

#[sqlx::test]
async fn devices_follow_moves_and_membership(pool: PgPool) {
    let p = people(pool).await;
    let groceries = create(&p.s, &p.john, "projects", json!({ "title": "Groceries" })).await;
    let milk = create(&p.s, &p.john, "tasks", json!({ "title": "Milk", "project_id": id(&groceries) })).await;
    let john_cursor = pull(&p.s, &p.john, None).await["cursor"].as_str().unwrap().to_owned();
    let ana_cursor = pull(&p.s, &p.ana, None).await["cursor"].as_str().unwrap().to_owned();

    // Ana joins Home: her next pull is a full one.
    let home = home_with_ana(&p, "editor").await;
    let after_join = pull(&p.s, &p.ana, Some(&ana_cursor)).await;
    assert_eq!(after_join["reset"], true);
    let ana_cursor = after_join["cursor"].as_str().unwrap().to_owned();
    // John created Home: his spaces changed too.
    let john_full = pull(&p.s, &p.john, Some(&john_cursor)).await;
    assert_eq!(john_full["reset"], true);
    let john_cursor = john_full["cursor"].as_str().unwrap().to_owned();

    // The project moves into Home.
    p.s.patch(&format!("/api/v1/projects/{}", id(&groceries)), &p.john, json!({ "space_id": home })).await;
    let ana_sees = pull(&p.s, &p.ana, Some(&ana_cursor)).await;
    assert_eq!(ana_sees["reset"], false);
    assert_eq!(ids(&ana_sees["changed"]), {
        let mut v = vec![id(&groceries), id(&milk)];
        v.sort();
        v
    });
    // John sees both spaces: the items are changed, never deleted.
    let john_sees = pull(&p.s, &p.john, Some(&john_cursor)).await;
    assert_eq!(ids(&john_sees["changed"]).len(), 2);
    assert!(john_sees["deleted"].as_array().unwrap().is_empty(), "{john_sees}");

    // Moving it back out: gone for Ana.
    let personal = p.s.get("/api/v1/me", &p.john).await.body["spaces"][0]["id"].as_str().unwrap().to_owned();
    p.s.patch(&format!("/api/v1/projects/{}", id(&groceries)), &p.john, json!({ "space_id": personal })).await;
    let gone = pull(&p.s, &p.ana, ana_sees["cursor"].as_str()).await;
    assert_eq!(ids(&gone["deleted"]).len(), 2);
    assert!(gone["changed"].as_array().unwrap().is_empty());

    // Removed from Home: a full sync without it.
    let ana_id = user_id(&p.s, &p.ana).await;
    p.s.delete(&format!("/api/v1/spaces/{home}/members/{ana_id}"), &p.john).await;
    let removed = pull(&p.s, &p.ana, gone["cursor"].as_str()).await;
    assert_eq!(removed["reset"], true);
}

#[sqlx::test]
async fn deleting_a_shared_space(pool: PgPool) {
    let p = people(pool).await;
    let home = home_with_ana(&p, "editor").await;
    let note = create(&p.s, &p.ana, "notes", json!({ "title": "Wifi password", "space_id": home })).await;
    let cursor = pull(&p.s, &p.john, None).await["cursor"].as_str().unwrap().to_owned();

    let res = p.s.delete(&format!("/api/v1/spaces/{home}"), &p.ana).await;
    assert_eq!(res.body["error"]["code"], "owner_only");
    assert_eq!(p.s.delete(&format!("/api/v1/spaces/{home}"), &p.john).await.status, StatusCode::NO_CONTENT);

    assert_eq!(p.s.get(&format!("/api/v1/notes/{}", id(&note)), &p.ana).await.status, StatusCode::NOT_FOUND);
    assert_eq!(p.s.get("/api/v1/me", &p.ana).await.body["spaces"].as_array().unwrap().len(), 1);
    assert_eq!(pull(&p.s, &p.john, Some(&cursor)).await["reset"], true, "John's spaces changed");
    // The note's delete marker stays, so the id can't be recreated.
    let deleted: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM changes WHERE state = 'deleted')")
        .fetch_one(&p.s.pool)
        .await
        .unwrap();
    assert!(deleted);
}

#[sqlx::test]
async fn event_streams_follow_new_spaces(pool: PgPool) {
    let p = people(pool).await;
    let home = create(&p.s, &p.john, "spaces", json!({ "name": "Home" })).await;
    let req = Request::builder()
        .uri("/api/v1/sync/events")
        .header("authorization", format!("Bearer {}", p.ana))
        .body(Body::empty())
        .unwrap();
    let mut body = p.s.app.clone().oneshot(req).await.unwrap().into_body();
    let mut next = async || {
        let frame =
            tokio::time::timeout(Duration::from_secs(5), body.frame()).await.expect("an event").unwrap().unwrap();
        String::from_utf8(frame.into_data().unwrap().to_vec()).unwrap()
    };

    p.s.post(
        &format!("/api/v1/spaces/{}/members", id(&home)),
        Some(&p.john),
        json!({ "username": "ana", "role": "editor" }),
    )
    .await;
    assert_eq!(next().await, "event: changes\ndata: {\"spaces\":true}\n\n");

    // The open stream now covers Home too.
    create(&p.s, &p.john, "notes", json!({ "title": "Hello", "space_id": id(&home) })).await;
    assert_eq!(next().await, format!("event: changes\ndata: {{\"space_id\":\"{}\"}}\n\n", id(&home)));
}
