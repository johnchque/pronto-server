//! `pronto import` / `pronto export`: Markdown vaults in and out of the
//! database (see the vault format in docs/ARCHITECTURE.md).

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
    assert_eq!((tulips["due"].as_str(), tulips["estimated_duration"].as_str()), (Some("2026-10-01"), Some("PT45M")));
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
                "estimated_duration": "PT1H30M", "tags": ["writing"], "extra": { "reviewer": "ana" } }),
    )
    .await;
    create("tasks", json!({ "title": "Outline", "parent_id": report })).await;
    create("events", json!({ "title": "Review", "project_id": work, "start": "2026-12-21T10:00:00" })).await;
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
    assert!(task.contains("due: 2026-12-20\nestimated_duration: 1h30m\nsection: Now\n"), "{task}");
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

#[sqlx::test]
async fn repeating_items_and_their_history_round_trip(pool: PgPool) {
    let (s, t) = server_with_user(pool).await;
    let gym = s
        .post(
            "/api/v1/tasks",
            Some(&t),
            json!({ "title": "Gym", "start": "2027-01-04", "recurrence_rule": "FREQ=WEEKLY" }),
        )
        .await
        .body;
    let url = format!("/api/v1/tasks/{}", gym["id"].as_str().unwrap());
    s.patch(&url, &t, json!({ "status": "done" })).await;
    s.patch(&url, &t, json!({ "status": "cancelled" })).await;
    let standup = s
        .post(
            "/api/v1/events",
            Some(&t),
            json!({ "title": "Standup", "start": "2027-01-04T09:00:00", "recurrence_rule": "FREQ=DAILY",
                    "excluded_recurrence_ids": ["2027-01-05T09:00:00"] }),
        )
        .await
        .body;
    let res = s
        .post(
            "/api/v1/events",
            Some(&t),
            json!({ "title": "Standup moved", "start": "2027-01-06T11:00:00", "series_id": standup["id"],
                    "recurrence_id": "2027-01-06T09:00:00" }),
        )
        .await;
    assert_eq!(res.status, StatusCode::CREATED, "{}", res.body);

    let dir = tempfile::tempdir().unwrap();
    export(&s.pool, dir.path(), Some("john")).await.unwrap();
    let files = snapshot(dir.path());
    let gym_file = &files["john/Inbox/Gym.md"];
    assert!(gym_file.contains("recurrence_id: 2027-01-18"), "{gym_file}");
    assert!(gym_file.contains("done:\n- 2027-01-04\nskipped:\n- 2027-01-11"), "{gym_file}");
    assert!(files["john/Inbox/Standup.md"].contains("excluded_recurrence_ids:\n- 2027-01-05T09:00:00"));
    assert!(files["john/Inbox/Standup moved.md"].contains(&format!("series: {}", standup["id"].as_str().unwrap())));

    // Into another account (with new ids): the same week, the same history.
    let ana = s.signup("ana").await;
    let mut vault = snapshot(dir.path());
    vault = vault
        .into_iter()
        .map(|(k, v)| {
            (
                k.replace("john/", "ana/"),
                v.replace(gym["id"].as_str().unwrap(), "0193a1f2-0000-7000-8000-000000000001")
                    .replace(standup["id"].as_str().unwrap(), "0193a1f2-0000-7000-8000-000000000002"),
            )
        })
        .collect();
    let copy = tempfile::tempdir().unwrap();
    for (rel, text) in &vault {
        // Overrides keep their own ids; give them fresh ones too.
        let text = if rel.ends_with("Standup moved.md") {
            text.lines().filter(|l| !l.starts_with("id:")).collect::<Vec<_>>().join("\n") + "\n"
        } else {
            text.clone()
        };
        write(copy.path(), rel, &text);
    }
    let report = import(&s.pool, copy.path(), "ana").await.unwrap();
    assert_eq!((report.created, report.skipped.len()), (3, 0), "{:?} {:?}", report.skipped, report.warnings);
    let history = s.get("/api/v1/tasks/0193a1f2-0000-7000-8000-000000000001/checkins", &ana).await.body;
    assert_eq!(history.as_array().unwrap().len(), 2, "{history}");
    let week = s.get("/api/v1/events?from=2027-01-04&to=2027-01-07", &ana).await.body;
    let starts: Vec<&str> = week["items"].as_array().unwrap().iter().map(|e| e["start"].as_str().unwrap()).collect();
    assert_eq!(starts, ["2027-01-04T09:00:00", "2027-01-06T11:00:00", "2027-01-07T09:00:00"]);
}

#[sqlx::test]
async fn habits_and_their_log_round_trip(pool: PgPool) {
    let (s, t) = server_with_user(pool).await;
    let water = s
        .post(
            "/api/v1/habits",
            Some(&t),
            json!({ "title": "Water", "goal": 8, "unit": "glasses", "starts_on": "2026-12-01", "body": "Before coffee." }),
        )
        .await
        .body;
    let id = water["id"].as_str().unwrap();
    for (day, body) in [
        ("2026-12-01", json!({ "state": "done", "amount": 8, "note": "easy" })),
        ("2026-12-02", json!({ "state": "skipped" })),
    ] {
        let res = s.request("PUT", &format!("/api/v1/habits/{id}/checkins/{day}"), Some(&t), Some(body)).await;
        assert_eq!(res.status, StatusCode::OK, "{}", res.body);
    }

    let dir = tempfile::tempdir().unwrap();
    export(&s.pool, dir.path(), Some("john")).await.unwrap();
    let file = &snapshot(dir.path())["john/Inbox/Water.md"];
    assert!(file.contains("type: habit\n"), "{file}");
    assert!(file.contains("habit: FREQ=DAILY\ngoal: 8\nunit: glasses\nstarts: 2026-12-01\n"), "{file}");
    assert!(file.ends_with("Before coffee.\n\n## Log\n- 2026-12-01 done 8: easy\n- 2026-12-02 skipped\n"), "{file}");

    // A habit written by hand, into another account.
    let source = tempfile::tempdir().unwrap();
    write(
        source.path(),
        "ana/Health/Run.md",
        "---\ntype: habit\nhabit: 3/week\nstarts: 2026-11-30\n---\nEasy pace.\n\n## Log\n- 2026-12-01 done\n- 2026-11-30 done 5: rainy\n",
    );
    write(source.path(), "ana/Health/Stretch.md", "---\ntype: habit\n---\n## Log\n- someday done\n");
    let ana = s.signup("ana").await;
    let report = import(&s.pool, source.path(), "ana").await.unwrap();
    assert_eq!((report.created, report.skipped.len()), (2, 0), "{:?}", report.skipped);
    assert!(
        report.warnings.iter().any(|(p, w)| p.ends_with("Stretch.md") && w.contains("log line")),
        "{:?}",
        report.warnings
    );
    let habits = s.get("/api/v1/habits?include=body", &ana).await.body;
    let run = habits["items"].as_array().unwrap().iter().find(|h| h["title"] == "Run").unwrap();
    assert_eq!(
        (run["times"].clone(), run["period"].clone(), run["recurrence_rule"].clone()),
        (json!(3), json!("week"), Value::Null)
    );
    assert_eq!(run["body"], "Easy pace.\n");
    let log = s.get(&format!("/api/v1/habits/{}/checkins", run["id"].as_str().unwrap()), &ana).await.body;
    assert_eq!(
        (log[0]["day"].as_str(), log[0]["amount"].clone(), log[0]["note"].as_str()),
        (Some("2026-11-30"), json!(5), Some("rainy"))
    );
    let stretch = habits["items"].as_array().unwrap().iter().find(|h| h["title"] == "Stretch").unwrap();
    assert_eq!(stretch["recurrence_rule"], "FREQ=DAILY", "no schedule: daily");
    assert!(stretch["body"].as_str().unwrap().contains("- someday done"), "the unreadable log stays in the body");
}
