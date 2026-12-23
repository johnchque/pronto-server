//! M4: the OpenAPI spec. `docs/openapi.json` is what client projects generate
//! from, so it must always match the code.

mod common;

use sqlx::PgPool;

use std::path::PathBuf;

use common::TestServer;
use pronto_server::config::SignupMode;

fn committed_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../docs/openapi.json")
}

fn current_spec() -> String {
    pronto_server::api::openapi().to_pretty_json().unwrap() + "\n"
}

#[test]
fn committed_spec_is_up_to_date() {
    let spec = current_spec();
    if std::env::var_os("UPDATE_OPENAPI").is_some() {
        std::fs::write(committed_path(), &spec).unwrap();
        return;
    }
    let committed = std::fs::read_to_string(committed_path()).unwrap_or_default();
    assert!(
        committed == spec,
        "docs/openapi.json is out of date with the code. Refresh it with:\n\n    UPDATE_OPENAPI=1 cargo test --test openapi\n"
    );
}

#[sqlx::test]
async fn server_serves_the_same_spec(pool: PgPool) {
    let s = TestServer::start(pool, SignupMode::Closed).await;
    let res = s.request("GET", "/api/v1/openapi.json", None, None).await;
    assert_eq!(res.status, 200);
    let expected: serde_json::Value = serde_json::from_str(&current_spec()).unwrap();
    assert_eq!(res.body, expected);
}

#[test]
fn every_operation_is_documented_for_clients() {
    let spec: serde_json::Value = serde_json::from_str(&current_spec()).unwrap();
    let mut ids = Vec::new();
    for (path, ops) in spec["paths"].as_object().unwrap() {
        assert!(path.starts_with("/api/v1/"), "{path}");
        for (method, op) in ops.as_object().unwrap() {
            let id = op["operationId"].as_str().unwrap_or_else(|| panic!("{method} {path} has no operationId"));
            assert!(!id.contains('_'), "operationIds are camelCase for generated clients: {id}");
            assert!(op["tags"].as_array().is_some_and(|t| !t.is_empty()), "{id} has no tag");
            let public = matches!(id, "getServerInfo" | "signup" | "login");
            assert_eq!(op.get("security").is_none(), public, "{id}: security doesn't match");
            ids.push(id.to_owned());
        }
    }
    let unique: std::collections::BTreeSet<_> = ids.iter().collect();
    assert_eq!(unique.len(), ids.len(), "duplicate operationIds");
    assert_eq!(ids.len(), 57);
}

#[test]
fn every_response_has_a_description() {
    // Required by OpenAPI 3.1; strict generators reject a spec without it.
    let spec: serde_json::Value = serde_json::from_str(&current_spec()).unwrap();
    for (path, ops) in spec["paths"].as_object().unwrap() {
        for (method, op) in ops.as_object().unwrap() {
            for (status, response) in op["responses"].as_object().unwrap() {
                let description = response["description"].as_str().unwrap_or_default();
                assert!(!description.is_empty(), "{method} {path} {status} has no description");
            }
        }
    }
}

#[test]
fn mixed_kinds_have_a_discriminator() {
    let spec: serde_json::Value = serde_json::from_str(&current_spec()).unwrap();
    let any = &spec["components"]["schemas"]["AnyItem"];
    assert_eq!(any["discriminator"]["propertyName"], "kind");
    for (kind, schema) in [("project", "Project"), ("task", "Task"), ("event", "Event"), ("note", "Note")] {
        let target = format!("#/components/schemas/{schema}");
        assert_eq!(any["discriminator"]["mapping"][kind], target.as_str());
        assert!(spec["components"]["schemas"][schema].is_object(), "{schema} exists");
    }
}
