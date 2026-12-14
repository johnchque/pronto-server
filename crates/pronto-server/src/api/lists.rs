//! Listing projects, tasks, events and notes, with filters, sorting and
//! pagination. Screens (Today, a project page, …) are built by the clients
//! from these lists.

use std::sync::Arc;

use axum::extract::State;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use jiff::civil::Date;
use jiff::tz::TimeZone;
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

use super::resources::*;
use super::{ErrorBody, Json, Query};
use crate::AppState;
use crate::accounts;
use crate::auth::AuthUser;
use crate::content::store::Filter;
use crate::content::{Item, dates};
use crate::error::{ApiError, ApiResult};
use crate::model::{Kind, Priority, Status};

// ---------- shared plumbing ----------

/// One page of a list.
#[derive(Serialize, ToSchema)]
pub struct Page<T> {
    pub items: Vec<T>,
    /// Pass as `cursor` to get the next page; `null` on the last page.
    pub next_cursor: Option<String>,
}

const DEFAULT_LIMIT: u32 = 100;
const MAX_LIMIT: u32 = 500;

/// Cut `items` to the page `cursor`/`limit` asks for. Cursors are opaque to
/// clients (today they encode a position; that may change).
fn paginate<T>(items: Vec<T>, limit: Option<u32>, cursor: Option<&str>) -> ApiResult<Page<T>> {
    let limit = limit.unwrap_or(DEFAULT_LIMIT);
    if !(1..=MAX_LIMIT).contains(&limit) {
        return Err(ApiError::bad_request("invalid_query", format!("`limit` must be between 1 and {MAX_LIMIT}.")));
    }
    let start = match cursor {
        None => 0,
        Some(c) => URL_SAFE_NO_PAD
            .decode(c)
            .ok()
            .and_then(|b| String::from_utf8(b).ok())
            .and_then(|s| s.strip_prefix("o:")?.parse::<usize>().ok())
            .ok_or_else(|| ApiError::bad_request("invalid_cursor", "This cursor isn't valid."))?,
    };
    let end = start.saturating_add(limit as usize);
    let next_cursor = (end < items.len()).then(|| URL_SAFE_NO_PAD.encode(format!("o:{end}")));
    let items = items.into_iter().skip(start).take(limit as usize).collect();
    Ok(Page { items, next_cursor })
}

/// What a list may include beyond the default fields.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum Include {
    /// The Markdown body of each item.
    Body,
}

/// The time zone for dates: `time_zone` if given, else the user's `time_zone`
/// setting, else UTC.
pub(super) async fn user_tz(state: &AppState, auth: &AuthUser, tz: Option<&str>) -> ApiResult<TimeZone> {
    match tz {
        Some(name) => parse_tz(name),
        None => {
            let setting = state.content.settings(auth.user.id).await?.time_zone;
            Ok(setting.and_then(|name| TimeZone::get(&name).ok()).unwrap_or(TimeZone::UTC))
        }
    }
}

fn parse_tz(name: &str) -> ApiResult<TimeZone> {
    TimeZone::get(name).map_err(|_| {
        ApiError::bad_request(
            "invalid_time_zone",
            format!("Unknown time zone {name:?}; use a name like Europe/Berlin."),
        )
    })
}

/// `"<uuid>"` → `Some(Some(id))`, `"none"` → `Some(None)`, absent → `None`.
fn id_or_none(value: Option<&str>, name: &str) -> ApiResult<Option<Option<Uuid>>> {
    match value {
        None => Ok(None),
        Some("none") => Ok(Some(None)),
        Some(v) => v
            .parse()
            .map(|id| Some(Some(id)))
            .map_err(|_| ApiError::bad_request("invalid_query", format!("`{name}` must be an id or `none`."))),
    }
}

/// Tags can be written with or without `#`, like in Obsidian.
fn clean_tag(tag: Option<String>) -> Option<String> {
    tag.map(|t| t.trim().trim_start_matches('#').to_owned()).filter(|t| !t.is_empty())
}

/// `"<name>"` → `Some(Some(name))`, `"none"` → `Some(None)`, absent → `None`.
fn name_or_none(value: Option<String>) -> Option<Option<String>> {
    value.map(|v| (v != "none").then_some(v))
}

/// The spaces to look in: all of the user's, or just `space_id` (404 if it
/// isn't theirs).
pub(super) async fn scoped_spaces(state: &AppState, auth: &AuthUser, space_id: Option<&str>) -> ApiResult<Vec<Uuid>> {
    let spaces = accounts::list_spaces(&state.db, auth.user.id).await?;
    match space_id {
        Some(id) => {
            let id: Uuid = id.parse().map_err(|_| ApiError::not_found())?;
            spaces.iter().find(|s| s.id == id).map(|s| vec![s.id]).ok_or_else(ApiError::not_found)
        }
        None => Ok(spaces.iter().map(|s| s.id).collect()),
    }
}

fn build_all<R: Resource>(items: Vec<Item>) -> Vec<R> {
    items.into_iter().map(R::build).collect()
}

// ---------- lists ----------

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ProjectQuery {
    space_id: Option<String>,
    /// A parent project id, or `none` for top-level projects only.
    project_id: Option<String>,
    tag: Option<String>,
    include: Option<Include>,
    /// 1–500; default 100.
    limit: Option<u32>,
    cursor: Option<String>,
}

/// List projects, by title.
#[utoipa::path(get, path = "/projects", tag = "projects", operation_id = "listProjects",
    security(("token" = [])), params(ProjectQuery),
    responses(
        (status = 200, body = Page<Project>),
        (status = 400, description = "Invalid request", body = ErrorBody),
        (status = 401, description = "Missing or invalid token", body = ErrorBody),
    ))]
pub async fn list_projects(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Query(q): Query<ProjectQuery>,
) -> ApiResult<Json<Page<Project>>> {
    let spaces = scoped_spaces(&state, &auth, q.space_id.as_deref()).await?;
    let filter = Filter {
        spaces,
        kind: Some(Kind::Project),
        project: id_or_none(q.project_id.as_deref(), "project_id")?,
        tag: clean_tag(q.tag),
        with_body: q.include == Some(Include::Body),
        ..Filter::default()
    };
    let mut items = state.content.list(&filter).await?;
    dates::sort_by_title(&mut items);
    Ok(Json(paginate(build_all(items), q.limit, q.cursor.as_deref())?))
}

#[derive(Debug, Clone, Copy, Default, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum TaskSort {
    /// By date (`start`, else `due`; undated last), then priority.
    #[default]
    Date,
    /// Urgent first, then by date.
    Priority,
    /// Oldest first.
    Created,
    Title,
}

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct TaskQuery {
    space_id: Option<String>,
    /// A project id, or `none` for tasks without a project (the Inbox).
    project_id: Option<String>,
    /// A parent task id, or `none` for top-level tasks only.
    parent_id: Option<String>,
    /// A section name, or `none` for tasks without a section.
    section: Option<String>,
    status: Option<Status>,
    priority: Option<Priority>,
    tag: Option<String>,
    /// Only tasks dated on or after this day. A task's date is `start`,
    /// else `due`; undated tasks are left out when a date bound is set.
    #[param(value_type = Option<String>, format = Date)]
    from: Option<Date>,
    /// Only tasks dated on or before this day. Today and overdue:
    /// `status=todo&to=<today>`.
    #[param(value_type = Option<String>, format = Date)]
    to: Option<Date>,
    /// Time zone for dates and sorting (IANA name); default: your
    /// `time_zone` setting, else UTC.
    time_zone: Option<String>,
    sort: Option<TaskSort>,
    include: Option<Include>,
    /// 1–500; default 100.
    limit: Option<u32>,
    cursor: Option<String>,
}

/// List tasks. Filters combine; e.g. the Inbox is
/// `status=todo&project_id=none`.
#[utoipa::path(get, path = "/tasks", tag = "tasks", operation_id = "listTasks",
    security(("token" = [])), params(TaskQuery),
    responses(
        (status = 200, body = Page<Task>),
        (status = 400, description = "Invalid request", body = ErrorBody),
        (status = 401, description = "Missing or invalid token", body = ErrorBody),
    ))]
pub async fn list_tasks(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Query(q): Query<TaskQuery>,
) -> ApiResult<Json<Page<Task>>> {
    let tz = user_tz(&state, &auth, q.time_zone.as_deref()).await?;
    let spaces = scoped_spaces(&state, &auth, q.space_id.as_deref()).await?;
    let filter = Filter {
        spaces,
        kind: Some(Kind::Task),
        project: id_or_none(q.project_id.as_deref(), "project_id")?,
        parent: id_or_none(q.parent_id.as_deref(), "parent_id")?,
        section: name_or_none(q.section),
        status: q.status,
        priority: q.priority,
        tag: clean_tag(q.tag),
        date_from: q.from,
        date_to: q.to,
        with_body: q.include == Some(Include::Body),
        ..Filter::default()
    };
    let mut items = state.content.list(&filter).await?;
    if q.from.is_some() || q.to.is_some() {
        items.retain(|t| dates::task_in_range(t, q.from, q.to, &tz));
    }
    match q.sort.unwrap_or_default() {
        TaskSort::Date => dates::sort_tasks_by_date(&mut items, &tz),
        TaskSort::Priority => dates::sort_tasks_by_priority(&mut items, &tz),
        TaskSort::Created => dates::sort_by_created(&mut items),
        TaskSort::Title => dates::sort_by_title(&mut items),
    }
    Ok(Json(paginate(build_all(items), q.limit, q.cursor.as_deref())?))
}

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct EventQuery {
    space_id: Option<String>,
    /// A project id, or `none` for events without a project.
    project_id: Option<String>,
    /// A section name, or `none` for events without a section.
    section: Option<String>,
    tag: Option<String>,
    /// Only events still going on or after this day.
    #[param(value_type = Option<String>, format = Date)]
    from: Option<Date>,
    /// Only events starting on or before this day.
    #[param(value_type = Option<String>, format = Date)]
    to: Option<Date>,
    /// Time zone for dates and sorting (IANA name); default: your
    /// `time_zone` setting, else UTC.
    time_zone: Option<String>,
    include: Option<Include>,
    /// 1–500; default 100.
    limit: Option<u32>,
    cursor: Option<String>,
}

/// List events, by start (all-day first on the same day).
#[utoipa::path(get, path = "/events", tag = "events", operation_id = "listEvents",
    security(("token" = [])), params(EventQuery),
    responses(
        (status = 200, body = Page<Event>),
        (status = 400, description = "Invalid request", body = ErrorBody),
        (status = 401, description = "Missing or invalid token", body = ErrorBody),
    ))]
pub async fn list_events(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Query(q): Query<EventQuery>,
) -> ApiResult<Json<Page<Event>>> {
    let tz = user_tz(&state, &auth, q.time_zone.as_deref()).await?;
    let spaces = scoped_spaces(&state, &auth, q.space_id.as_deref()).await?;
    let filter = Filter {
        spaces,
        kind: Some(Kind::Event),
        project: id_or_none(q.project_id.as_deref(), "project_id")?,
        section: name_or_none(q.section),
        tag: clean_tag(q.tag),
        date_from: q.from,
        date_to: q.to,
        with_body: q.include == Some(Include::Body),
        ..Filter::default()
    };
    let mut items = state.content.list(&filter).await?;
    if q.from.is_some() || q.to.is_some() {
        // A repeating event shows once per occurrence in the range.
        items = state.content.expand_series(items, q.from, q.to).await?;
        items.retain(|e| dates::event_in_range(e, q.from, q.to, &tz));
    }
    dates::sort_events(&mut items, &tz);
    Ok(Json(paginate(build_all(items), q.limit, q.cursor.as_deref())?))
}

#[derive(Debug, Clone, Copy, Default, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum NoteSort {
    #[default]
    Title,
    /// Most recently changed first.
    Updated,
}

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct NoteQuery {
    space_id: Option<String>,
    /// A project id, or `none` for notes without a project.
    project_id: Option<String>,
    /// A section name, or `none` for notes without a section.
    section: Option<String>,
    tag: Option<String>,
    sort: Option<NoteSort>,
    include: Option<Include>,
    /// 1–500; default 100.
    limit: Option<u32>,
    cursor: Option<String>,
}

/// List notes.
#[utoipa::path(get, path = "/notes", tag = "notes", operation_id = "listNotes",
    security(("token" = [])), params(NoteQuery),
    responses(
        (status = 200, body = Page<Note>),
        (status = 400, description = "Invalid request", body = ErrorBody),
        (status = 401, description = "Missing or invalid token", body = ErrorBody),
    ))]
pub async fn list_notes(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Query(q): Query<NoteQuery>,
) -> ApiResult<Json<Page<Note>>> {
    let spaces = scoped_spaces(&state, &auth, q.space_id.as_deref()).await?;
    let filter = Filter {
        spaces,
        kind: Some(Kind::Note),
        project: id_or_none(q.project_id.as_deref(), "project_id")?,
        section: name_or_none(q.section),
        tag: clean_tag(q.tag),
        with_body: q.include == Some(Include::Body),
        ..Filter::default()
    };
    let mut items = state.content.list(&filter).await?;
    match q.sort.unwrap_or_default() {
        NoteSort::Title => dates::sort_by_title(&mut items),
        NoteSort::Updated => dates::sort_by_updated(&mut items),
    }
    Ok(Json(paginate(build_all(items), q.limit, q.cursor.as_deref())?))
}

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct HabitQuery {
    space_id: Option<String>,
    /// A project id, or `none` for habits without a project.
    project_id: Option<String>,
    /// A section name, or `none`.
    section: Option<String>,
    tag: Option<String>,
    /// `false`: active habits only; `true`: archived ones. Default: both.
    archived: Option<bool>,
    include: Option<Include>,
    /// 1–500; default 100.
    limit: Option<u32>,
    cursor: Option<String>,
}

/// List habits, by title.
#[utoipa::path(get, path = "/habits", tag = "habits", operation_id = "listHabits",
    security(("token" = [])), params(HabitQuery),
    responses(
        (status = 200, body = Page<Habit>),
        (status = 400, description = "Invalid request", body = ErrorBody),
        (status = 401, description = "Missing or invalid token", body = ErrorBody),
    ))]
pub async fn list_habits(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Query(q): Query<HabitQuery>,
) -> ApiResult<Json<Page<Habit>>> {
    let spaces = scoped_spaces(&state, &auth, q.space_id.as_deref()).await?;
    let filter = Filter {
        spaces,
        kind: Some(Kind::Habit),
        project: id_or_none(q.project_id.as_deref(), "project_id")?,
        section: name_or_none(q.section),
        tag: clean_tag(q.tag),
        archived: q.archived,
        with_body: q.include == Some(Include::Body),
        ..Filter::default()
    };
    let mut items = state.content.list(&filter).await?;
    dates::sort_by_title(&mut items);
    Ok(Json(paginate(build_all(items), q.limit, q.cursor.as_deref())?))
}
