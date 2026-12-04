//! M1: accounts, devices and spaces, tested through the HTTP API.

mod common;

use sqlx::PgPool;

use axum::http::StatusCode;
use common::TestServer;
use pronto_server::config::SignupMode;
use serde_json::json;

#[sqlx::test]
async fn first_signup_becomes_admin_and_closes_signup(pool: PgPool) {
    let s = TestServer::start(pool, SignupMode::Closed).await;
    let info = s.request("GET", "/api/v1/server", None, None).await;
    assert_eq!(info.body["setup_required"], true);
    assert_eq!(info.body["signup"], "closed");

    let res = s
        .post(
            "/api/v1/auth/signup",
            None,
            json!({ "username": "John", "password": "password123", "display_name": "John C", "device_name": "MacBook" }),
        )
        .await;
    assert_eq!(res.status, StatusCode::CREATED);
    assert_eq!(res.body["user"]["username"], "john", "usernames are lowercased");
    assert_eq!(res.body["user"]["is_admin"], true);
    assert_eq!(res.body["device"]["name"], "MacBook");
    assert!(res.body["user"].get("password_hash").is_none(), "hash must never be returned");

    let info = s.request("GET", "/api/v1/server", None, None).await;
    assert_eq!(info.body["setup_required"], false);

    let res = s.post("/api/v1/auth/signup", None, json!({ "username": "ana", "password": "password123" })).await;
    assert_eq!(res.status, StatusCode::FORBIDDEN);
    assert_eq!(res.body["error"]["code"], "signup_closed");
}

#[sqlx::test]
async fn open_signup_allows_more_users_but_not_more_admins(pool: PgPool) {
    let s = TestServer::start(pool, SignupMode::Open).await;
    s.signup("john").await;
    let ana = s.signup("ana").await;
    assert_eq!(s.get("/api/v1/me", &ana).await.body["user"]["is_admin"], false);

    let res = s.post("/api/v1/auth/signup", None, json!({ "username": "ANA", "password": "password123" })).await;
    assert_eq!(res.status, StatusCode::CONFLICT);
    assert_eq!(res.body["error"]["code"], "username_taken");
}

#[sqlx::test]
async fn signup_creates_personal_space_on_disk(pool: PgPool) {
    let s = TestServer::start(pool, SignupMode::Closed).await;
    let token = s.signup("john").await;
    assert!(s.dir.path().join("vault/john").is_dir());

    let me = s.get("/api/v1/me", &token).await;
    assert_eq!(me.status, StatusCode::OK);
    let spaces = me.body["spaces"].as_array().unwrap();
    assert_eq!(spaces.len(), 1);
    assert_eq!(spaces[0]["folder"], "john");
    assert_eq!(spaces[0]["role"], "owner");
    assert_eq!(spaces[0]["personal"], true);
}

#[sqlx::test]
async fn existing_vault_folder_is_adopted(pool: PgPool) {
    let dir = tempfile::tempdir().unwrap();
    let note = dir.path().join("vault/john/Ideas.md");
    std::fs::create_dir_all(note.parent().unwrap()).unwrap();
    std::fs::write(&note, "# My ideas\n").unwrap();

    let s = TestServer::start_in(pool, dir, SignupMode::Closed).await;
    s.signup("john").await;
    // The content is kept; only an `id` was added so the note can be tracked.
    let text = std::fs::read_to_string(&note).unwrap();
    assert!(text.starts_with("---\nid: ") && text.ends_with("\n---\n# My ideas\n"), "{text}");
}

#[sqlx::test]
async fn validation_errors_are_json(pool: PgPool) {
    let s = TestServer::start(pool, SignupMode::Closed).await;
    let cases = [
        (json!({ "username": "jo", "password": "password123" }), "invalid_username"),
        (json!({ "username": "../etc", "password": "password123" }), "invalid_username"),
        (json!({ "username": "john", "password": "short" }), "weak_password"),
        (json!({ "username": "john" }), "invalid_body"),
    ];
    for (body, code) in cases {
        let res = s.post("/api/v1/auth/signup", None, body).await;
        assert_eq!(res.body["error"]["code"], code);
        assert!(res.status.is_client_error());
    }
    let res = s.request("GET", "/api/v1/nope", None, None).await;
    assert_eq!((res.status, res.body["error"]["code"].as_str()), (StatusCode::NOT_FOUND, Some("not_found")));
}

#[sqlx::test]
async fn login_and_token_auth(pool: PgPool) {
    let s = TestServer::start(pool, SignupMode::Closed).await;
    s.signup("john").await;

    let bad = s.login("john", "wrong-password", "Phone").await;
    assert_eq!(bad.status, StatusCode::UNAUTHORIZED);
    assert_eq!(bad.body["error"]["code"], "invalid_credentials");
    let unknown = s.login("nobody", "password123", "Phone").await;
    assert_eq!(unknown.body, bad.body, "unknown user and wrong password look the same");

    let ok = s.login(" JOHN ", "password123", "Phone").await;
    assert_eq!(ok.status, StatusCode::OK);
    let token = ok.body["token"].as_str().unwrap();
    assert_eq!(s.get("/api/v1/me", token).await.body["user"]["username"], "john");

    assert_eq!(s.request("GET", "/api/v1/me", None, None).await.status, StatusCode::UNAUTHORIZED);
    assert_eq!(s.get("/api/v1/me", "pronto_forged").await.status, StatusCode::UNAUTHORIZED);
    assert_eq!(s.get("/api/v1/me", "not-even-a-token").await.status, StatusCode::UNAUTHORIZED);
}

#[sqlx::test]
async fn devices_can_be_listed_and_revoked(pool: PgPool) {
    let s = TestServer::start(pool, SignupMode::Closed).await;
    let mac = s.signup("john").await;
    let phone = s.login("john", "password123", "Pixel").await.body["token"].as_str().unwrap().to_owned();

    let devices = s.get("/api/v1/devices", &mac).await.body;
    let devices = devices.as_array().unwrap();
    assert_eq!(devices.len(), 2);
    let pixel = devices.iter().find(|d| d["name"] == "Pixel").unwrap();
    assert_eq!(pixel["current"], false);
    assert!(devices.iter().any(|d| d["current"] == true));

    // Lost phone: revoke it from the laptop.
    let path = format!("/api/v1/devices/{}", pixel["id"].as_str().unwrap());
    assert_eq!(s.request("DELETE", &path, Some(&mac), None).await.status, StatusCode::NO_CONTENT);
    assert_eq!(s.get("/api/v1/me", &phone).await.status, StatusCode::UNAUTHORIZED);
    assert_eq!(s.request("DELETE", &path, Some(&mac), None).await.status, StatusCode::NOT_FOUND);

    // Logout revokes the current token only.
    let res = s.request("POST", "/api/v1/auth/logout", Some(&mac), None).await;
    assert_eq!(res.status, StatusCode::NO_CONTENT);
    assert_eq!(s.get("/api/v1/me", &mac).await.status, StatusCode::UNAUTHORIZED);
}

#[sqlx::test]
async fn users_cannot_touch_each_others_devices(pool: PgPool) {
    let s = TestServer::start(pool, SignupMode::Open).await;
    let john = s.signup("john").await;
    let ana = s.signup("ana").await;
    let ana_device = s.get("/api/v1/devices", &ana).await.body[0]["id"].as_str().unwrap().to_owned();

    let res = s.request("DELETE", &format!("/api/v1/devices/{ana_device}"), Some(&john), None).await;
    assert_eq!(res.status, StatusCode::NOT_FOUND);
    assert_eq!(s.get("/api/v1/me", &ana).await.status, StatusCode::OK);
}

#[sqlx::test]
async fn changing_password_logs_out_other_devices(pool: PgPool) {
    let s = TestServer::start(pool, SignupMode::Closed).await;
    let mac = s.signup("john").await;
    let phone = s.login("john", "password123", "Pixel").await.body["token"].as_str().unwrap().to_owned();

    let wrong = s
        .post(
            "/api/v1/me/password",
            Some(&mac),
            json!({ "current_password": "nope", "new_password": "new-password-1" }),
        )
        .await;
    assert_eq!(wrong.status, StatusCode::FORBIDDEN);

    let res = s
        .post(
            "/api/v1/me/password",
            Some(&mac),
            json!({ "current_password": "password123", "new_password": "new-password-1" }),
        )
        .await;
    assert_eq!(res.status, StatusCode::NO_CONTENT);
    assert_eq!(s.get("/api/v1/me", &mac).await.status, StatusCode::OK);
    assert_eq!(s.get("/api/v1/me", &phone).await.status, StatusCode::UNAUTHORIZED);
    assert_eq!(s.login("john", "password123", "x").await.status, StatusCode::UNAUTHORIZED);
    assert_eq!(s.login("john", "new-password-1", "x").await.status, StatusCode::OK);
}

#[sqlx::test]
async fn admin_creates_accounts_for_others(pool: PgPool) {
    let s = TestServer::start(pool, SignupMode::Closed).await;
    let admin = s.signup("john").await;

    let res = s
        .post(
            "/api/v1/admin/users",
            Some(&admin),
            json!({ "username": "ana", "password": "password123", "display_name": "Ana" }),
        )
        .await;
    assert_eq!(res.status, StatusCode::CREATED, "{}", res.body);
    assert_eq!(res.body["is_admin"], false);
    assert!(s.dir.path().join("vault/ana").is_dir());

    let ana = s.login("ana", "password123", "Phone").await.body["token"].as_str().unwrap().to_owned();
    let res = s.post("/api/v1/admin/users", Some(&ana), json!({ "username": "eve", "password": "password123" })).await;
    assert_eq!(res.status, StatusCode::FORBIDDEN);
    assert_eq!(res.body["error"]["code"], "admin_only");

    let users = s.get("/api/v1/admin/users", &admin).await.body;
    assert_eq!(users.as_array().unwrap().len(), 2);
}

#[sqlx::test]
async fn repeated_failed_logins_are_throttled(pool: PgPool) {
    let s = TestServer::start(pool, SignupMode::Closed).await;
    s.signup("john").await;
    for _ in 0..5 {
        assert_eq!(s.login("john", "wrong-password", "x").await.status, StatusCode::UNAUTHORIZED);
    }
    let res = s.login("john", "password123", "x").await;
    assert_eq!(res.status, StatusCode::TOO_MANY_REQUESTS, "even the right password is refused while locked");
    assert_eq!(res.body["error"]["code"], "too_many_attempts");
}

#[sqlx::test]
async fn data_survives_restart(pool: PgPool) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().to_path_buf();
    let s = TestServer::start_in(pool, dir, SignupMode::Closed).await;
    let token = s.signup("john").await;
    let TestServer { app, dir, pool, .. } = s;
    drop(app);

    let s = TestServer::start_in(pool, dir, SignupMode::Closed).await;
    assert_eq!(s.dir.path(), path);
    assert_eq!(s.get("/api/v1/me", &token).await.status, StatusCode::OK);
}
