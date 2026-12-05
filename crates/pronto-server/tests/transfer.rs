//! `pronto import` / `pronto export`: Markdown vaults in and out of the
//! database (see docs/VAULT_FORMAT.md).

mod common;

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use axum::http::StatusCode;
use common::TestServer;
use pronto_server::config::SignupMode;
use pronto_server::transfer::{export, import};
use serde_json::{Value, json};
use sqlx::PgPool;

async fn server_with_user(pool: PgPool) -> (TestServer, String) {
    let s = TestServer::start(pool, SignupMode::Open).await;
    let token = s.signup("john").await;
    (s, token)
}

fn write(root: &Path, rel: &str, text: &str) {
    let path = root.join(rel);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

/// Every file under `root`, relative path → contents.
fn snapshot(root: &Path) -> BTreeMap<String, String> {
    fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<String, String>) {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(root, &path, out);
            } else {
                let rel = path.strip_prefix(root).unwrap().to_string_lossy().into_owned();
                out.insert(rel, fs::read_to_string(&path).unwrap());
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, &mut out);
    out
}

fn titles(page: &Value) -> Vec<&str> {
    page["items"].as_array().unwrap().iter().map(|i| i["title"].as_str().unwrap()).collect()
}

const TULIPS_ID: &str = "0193a1f2-7c4e-7b3a-9d10-5f2e8c1a4b6d";

/// A vault as someone might have it, with a few hand-made oddities.
fn sample_vault(root: &Path) {
    write(root, "john/Garden/Garden.md", "---\ntype: project\ncolor: '#43A047'\n---\nSpring plans.\n");
    write(
        root,
        "john/Garden/Plant tulips.md",
        &format!("---\nid: {TULIPS_ID}\ntype: task\ndue: 2026-10-01\nduration: 45m\nmood: hopeful\n---\nRed ones.\n"),
    );
    // Copied in Obsidian: same id as the original.
    write(root, "john/Garden/Plant tulips copy.md", &format!("---\nid: {TULIPS_ID}\ntype: task\n---\n"));
    write(root, "john/Garden/Beds/_project.md", "---\ntype: project\ntitle: Raised beds\n---\n");
    write(root, "john/Garden/Beds/Buy wood.md", "---\ntype: task\n---\n");
    write(root, "john/Inbox/Loose thought.md", "Just text.\n");
    // A note with a task property; an event with no start; broken YAML.
    write(root, "john/Inbox/Odd note.md", "---\ndue: 2026-10-01\n---\n");
    write(root, "john/Inbox/Broken event.md", "---\ntype: event\n---\n");
    write(root, "john/Inbox/Unreadable.md", "---\ntitle: [unclosed\n---\n");
    write(root, "john/.obsidian/workspace.md", "ignored\n");
}

#[sqlx::test]
async fn import_reads_a_vault_without_changing_it(pool: PgPool) {
    let (s, t) = server_with_user(pool).await;
    let dir = tempfile::tempdir().unwrap();
    sample_vault(dir.path());
    let before = snapshot(dir.path());

    let report = import(&s.pool, dir.path(), "john").await.unwrap();
    assert_eq!(snapshot(dir.path()), before, "the vault is only read");
    assert_eq!((report.created, report.updated), (7, 0));
    let skipped: Vec<String> = report.skipped.iter().map(|(p, _)| p.to_string_lossy().into_owned()).collect();
    assert_eq!(skipped, ["john/Inbox/Unreadable.md", "john/Inbox/Broken event.md"]);

    let projects = s.get("/api/v1/projects?sort=title", &t).await.body;
    let garden = projects["items"].as_array().unwrap().iter().find(|p| p["title"] == "Garden").unwrap();
    let beds = projects["items"].as_array().unwrap().iter().find(|p| p["title"] == "Raised beds").unwrap();
    assert_eq!(garden["color"], "#43A047");
    assert_eq!(beds["project_id"], garden["id"], "nested folders are nested projects");

    let tasks = s.get("/api/v1/tasks?sort=title&include=body", &t).await.body;
    assert_eq!(titles(&tasks), ["Buy wood", "Plant tulips", "Plant tulips copy"]);
    let tulips = &tasks["items"][1];
    assert_eq!(tulips["id"], TULIPS_ID, "the original keeps its id");
    assert_ne!(tasks["items"][2]["id"], TULIPS_ID, "the copy gets its own");
    assert_eq!(tulips["project_id"], garden["id"]);
    assert_eq!((tulips["due"].as_str(), tulips["duration_minutes"].as_u64()), (Some("2026-10-01"), Some(45)));
    assert_eq!(tulips["extra"], json!({ "mood": "hopeful" }));
    assert_eq!(tulips["body"], "Red ones.\n");
    assert_eq!(tasks["items"][0]["project_id"], beds["id"]);

    let notes = s.get("/api/v1/notes?sort=title", &t).await.body;
    assert_eq!(titles(&notes), ["Loose thought", "Odd note"]);
    assert_eq!(notes["items"][1]["extra"], json!({ "due": "2026-10-01" }), "a property of another kind is kept");
    assert!(report.warnings.iter().any(|(p, m)| p.ends_with("Odd note.md") && m.contains("`due`")));
    assert!(titles(&s.get("/api/v1/events", &t).await.body).is_empty());
}

#[sqlx::test]
async fn importing_again_updates_instead_of_duplicating(pool: PgPool) {
    let (s, t) = server_with_user(pool).await;
    let dir = tempfile::tempdir().unwrap();
    sample_vault(dir.path());
    import(&s.pool, dir.path(), "john").await.unwrap();

    // Files without an id are recognised by their path.
    write(dir.path(), "john/Inbox/Loose thought.md", "Just text, edited.\n");
    let again = import(&s.pool, dir.path(), "john").await.unwrap();
    assert_eq!((again.created, again.updated), (0, 7));
    let notes = s.get("/api/v1/notes?sort=title&include=body", &t).await.body;
    assert_eq!(titles(&notes), ["Loose thought", "Odd note"]);
    assert_eq!(notes["items"][0]["body"], "Just text, edited.\n");

    // Something deleted in Pronto isn't brought back by an old vault.
    s.delete(&format!("/api/v1/notes/{}", notes["items"][0]["id"].as_str().unwrap()), &t).await;
    let third = import(&s.pool, dir.path(), "john").await.unwrap();
    assert!(third.skipped.iter().any(|(p, m)| p.ends_with("Loose thought.md") && m.contains("deleted")));
    assert_eq!(titles(&s.get("/api/v1/notes", &t).await.body), ["Odd note"]);
}

#[sqlx::test]
async fn import_needs_an_account_and_respects_other_spaces(pool: PgPool) {
    let (s, _) = server_with_user(pool).await;
    let dir = tempfile::tempdir().unwrap();
    sample_vault(dir.path());
    let err = import(&s.pool, dir.path(), "nobody").await.unwrap_err();
    assert!(err.to_string().contains("no user named \"nobody\""), "{err}");
    let err = import(&s.pool, &dir.path().join("missing"), "john").await.unwrap_err();
    assert!(err.to_string().contains("not a folder"), "{err}");

    // The same files imported by someone else: ids already in john's space
    // are left alone.
    import(&s.pool, dir.path(), "john").await.unwrap();
    let ana = s.signup("ana").await;
    let report = import(&s.pool, dir.path(), "ana").await.unwrap();
    assert_eq!(report.created, 0);
    assert!(report.skipped.iter().any(|(_, m)| m.contains("another space")));
    assert!(titles(&s.get("/api/v1/tasks", &ana).await.body).is_empty());
}

#[sqlx::test]
async fn export_writes_a_vault(pool: PgPool) {
    let (s, t) = server_with_user(pool).await;
    let create = |collection: &'static str, body: Value| {
        let (s, t) = (&s, &t);
        async move {
            let res = s.post(&format!("/api/v1/{collection}"), Some(t), body).await;
            assert_eq!(res.status, StatusCode::CREATED, "{}", res.body);
            res.body["id"].as_str().unwrap().to_owned()
        }
    };
    let work = create(
        "projects",
        json!({ "title": "Work", "color": "#E44232", "sections": ["Now", "Later"], "body": "Overview.\n" }),
    )
    .await;
    create("projects", json!({ "title": "Website", "project_id": work })).await;
    let report = create(
        "tasks",
        json!({ "title": "Report", "project_id": work, "section": "Now", "due": "2026-12-20",
                "duration_minutes": 90, "tags": ["writing"], "extra": { "reviewer": "ana" } }),
    )
    .await;
    create("tasks", json!({ "title": "Outline", "parent_id": report })).await;
    create("events", json!({ "title": "Review", "project_id": work, "start": "2026-12-21T10:00" })).await;
    create("notes", json!({ "title": "Q1: goals / budget" })).await;
    create("notes", json!({ "title": "Plan" })).await;
    create("notes", json!({ "title": "Plan", "body": "The second one.\n" })).await;

    let out = tempfile::tempdir().unwrap();
    let done = export(&s.pool, out.path(), None).await.unwrap();
    assert_eq!((done.spaces, done.files), (1, 8));
    let files = snapshot(out.path());
    let mut names: Vec<&str> = files.keys().map(String::as_str).collect();
    names.sort();
    assert_eq!(
        names,
        [
            "john/Inbox/Plan (2).md",
            "john/Inbox/Plan.md",
            "john/Inbox/Q1 goals budget.md",
            "john/work/Outline.md",
            "john/work/Report.md",
            "john/work/Review.md",
            "john/work/_project.md",
            "john/work/website/_project.md",
        ]
    );
    let project = &files["john/work/_project.md"];
    assert!(project.contains("type: project\ntitle: Work\n"), "{project}");
    assert!(project.contains("color: '#E44232'\nsections:\n- Now\n- Later\n"), "{project}");
    assert!(project.ends_with("---\nOverview.\n"), "{project}");
    let task = &files["john/work/Report.md"];
    assert!(task.starts_with(&format!("---\nid: {report}\ntype: task\nstatus: todo\n")), "{task}");
    assert!(task.contains("due: 2026-12-20\nduration: 1h30m\nsection: Now\n"), "{task}");
    assert!(task.contains("tags:\n- writing\n") && task.contains("reviewer: ana\n"), "{task}");
    assert!(!task.contains("title:"), "the title is the file name");
    assert!(files["john/work/Outline.md"].contains(&format!("parent: {report}\n")));
    assert!(files["john/Inbox/Q1 goals budget.md"].contains("title: 'Q1: goals / budget'\n"));
    assert!(files["john/Inbox/Plan (2).md"].contains("title: Plan\n"));

    let err = export(&s.pool, out.path(), None).await.unwrap_err();
    assert!(err.to_string().contains("isn't empty"), "{err}");
}

#[sqlx::test]
async fn export_and_import_round_trip(pool: PgPool) {
    let (s, t) = server_with_user(pool).await;
    let source = tempfile::tempdir().unwrap();
    sample_vault(source.path());
    import(&s.pool, source.path(), "john").await.unwrap();
    s.post("/api/v1/tasks", Some(&t), json!({ "title": "Made in the app", "priority": "high" })).await;
    let ana = s.signup("ana").await;
    s.post("/api/v1/notes", Some(&ana), json!({ "title": "Ana's note" })).await;

    let first = tempfile::tempdir().unwrap();
    let report = export(&s.pool, first.path(), Some("john")).await.unwrap();
    assert_eq!(report.spaces, 1, "only john's spaces");

    // Importing the export changes nothing, and exporting again gives the
    // same files, byte for byte.
    let before = s.get("/api/v1/tasks?sort=title&include=body", &t).await.body;
    let again = import(&s.pool, first.path(), "john").await.unwrap();
    assert_eq!((again.created, again.skipped.len()), (0, 0), "{:?}", again.skipped);
    let after = s.get("/api/v1/tasks?sort=title&include=body", &t).await.body;
    let strip = |v: &Value| -> Vec<Value> {
        v["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| {
                let mut i = i.clone();
                for volatile in ["etag", "updated_at"] {
                    i.as_object_mut().unwrap().remove(volatile);
                }
                i
            })
            .collect()
    };
    assert_eq!(strip(&after), strip(&before));

    let second = tempfile::tempdir().unwrap();
    export(&s.pool, second.path(), Some("john")).await.unwrap();
    assert_eq!(snapshot(second.path()), snapshot(first.path()));

    let everyone = tempfile::tempdir().unwrap();
    let all = export(&s.pool, everyone.path(), None).await.unwrap();
    assert_eq!(all.spaces, 2);
    assert!(everyone.path().join("ana/Inbox/Ana's note.md").exists());
}
