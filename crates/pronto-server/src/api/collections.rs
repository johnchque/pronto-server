//! `/projects`, `/tasks`, `/events`, `/notes`.
//!
//! Each is a plain resource collection: list with filters, create, get,
//! update, delete. Screens (Today, a project page, …) are built by the
//! clients from these lists.
//!
//! Access rule: you can see and change an item if you're a member of its
//! space. Items in other spaces, or of another kind (`/tasks/{a note's id}`),
//! answer 404.

use std::sync::Arc;

use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::NaiveDate;
use chrono_tz::Tz;
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

use pronto_vault::{Kind, Priority, Status};

use super::resources::*;
use super::{ErrorBody, Json, Path, Query};
use crate::AppState;
use crate::accounts::{self, SpaceAccess};
use crate::auth::AuthUser;
use crate::content::index::Filter;
use crate::content::patch::ItemPatch;
use crate::content::{ContentError, Item, dates};
use crate::error::{ApiError, ApiResult};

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

fn parse_tz(tz: Option<&str>) -> ApiResult<Tz> {
    match tz {
        None => Ok(chrono_tz::UTC),
        Some(name) => name.parse().map_err(|_| {
            ApiError::bad_request(
                "invalid_timezone",
                format!("Unknown time zone {name:?}; use a name like Europe/Berlin."),
            )
        }),
    }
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

/// The user's spaces, and the folders to look in: all of them, or just
/// `space_id` (404 if it isn't theirs).
async fn scoped_spaces(
    state: &AppState,
    auth: &AuthUser,
    space_id: Option<&str>,
) -> ApiResult<(Vec<SpaceAccess>, Vec<String>)> {
    let spaces = accounts::list_spaces(&state.db, auth.user.id).await?;
    let folders = match space_id {
        Some(id) => {
            vec![spaces.iter().find(|s| s.id.to_string() == id).ok_or_else(ApiError::not_found)?.folder.clone()]
        }
        None => spaces.iter().map(|s| s.folder.clone()).collect(),
    };
    Ok((spaces, folders))
}

fn space_id_of(item: &Item, spaces: &[SpaceAccess]) -> Option<String> {
    spaces.iter().find(|s| s.folder == item.space).map(|s| s.id.to_string())
}

/// Turn stored items into API resources (dropping any outside the spaces).
fn build_all<R: Resource>(items: Vec<Item>, spaces: &[SpaceAccess]) -> Vec<R> {
    items.into_iter().filter_map(|i| Some(R::build(i.clone(), space_id_of(&i, spaces)?))).collect()
}

/// The item `id` of kind `R`, if the user may access it, plus their spaces.
async fn accessible<R: Resource>(
    state: &AppState,
    auth: &AuthUser,
    id: Uuid,
    with_body: bool,
) -> ApiResult<(Item, Vec<SpaceAccess>)> {
    let spaces = accounts::list_spaces(&state.db, auth.user.id).await?;
    let item = state.content.get(id, with_body).await?.ok_or_else(ApiError::not_found)?;
    if item.kind != R::KIND || !spaces.iter().any(|s| s.folder == item.space) {
        return Err(ApiError::not_found());
    }
    Ok((item, spaces))
}

/// An etag from `If-Match` / `If-None-Match`, without quotes or `W/`.
/// `*` (any version) counts as no condition.
fn etag_header(headers: &HeaderMap, name: header::HeaderName) -> Option<String> {
    let value = headers.get(name)?.to_str().ok()?.trim();
    let tag = value.strip_prefix("W/").unwrap_or(value).trim_matches('"');
    (!tag.is_empty() && tag != "*").then(|| tag.to_owned())
}

fn with_etag(mut response: Response, etag: &str) -> Response {
    if let Ok(value) = HeaderValue::from_str(&format!("\"{etag}\"")) {
        response.headers_mut().insert(header::ETAG, value);
    }
    response
}

/// One resource as JSON, with its `ETag` header.
fn respond<R: Resource>(status: StatusCode, item: Item, spaces: &[SpaceAccess]) -> ApiResult<Response> {
    let space_id = space_id_of(&item, spaces).ok_or_else(ApiError::not_found)?;
    let etag = item.etag.clone();
    Ok(with_etag((status, Json(R::build(item, space_id))).into_response(), &etag))
}

// ---------- get / create / update / delete, the same for every kind ----------

async fn get_one<R: Resource>(state: &AppState, auth: &AuthUser, id: Uuid, headers: &HeaderMap) -> ApiResult<Response> {
    let (item, spaces) = accessible::<R>(state, auth, id, true).await?;
    if etag_header(headers, header::IF_NONE_MATCH).as_deref() == Some(item.etag.as_str()) {
        return Ok(with_etag(StatusCode::NOT_MODIFIED.into_response(), &item.etag));
    }
    respond::<R>(StatusCode::OK, item, &spaces)
}

async fn create_one<R: Resource>(
    state: &AppState,
    auth: &AuthUser,
    space_id: Option<String>,
    patch: ItemPatch,
) -> ApiResult<Response> {
    let spaces = accounts::list_spaces(&state.db, auth.user.id).await?;
    let space = match (&space_id, patch.project_id) {
        (Some(id), _) => spaces.iter().find(|s| s.id.to_string() == *id).ok_or_else(ApiError::not_found)?,
        (None, Some(Some(project_id))) => {
            let project = state.content.get(project_id, false).await?;
            project
                .and_then(|p| spaces.iter().find(|s| s.folder == p.space))
                .ok_or_else(|| ApiError::bad_request("invalid_project", "No such project in your spaces."))?
        }
        (None, _) => spaces
            .iter()
            .find(|s| s.personal)
            .ok_or_else(|| ApiError::bad_request("space_required", "You have no personal space; pass `space_id`."))?,
    };
    let item = state.content.create(&space.folder, R::KIND, patch).await?;
    respond::<R>(StatusCode::CREATED, item, &spaces)
}

async fn update_one<R: Resource>(
    state: &AppState,
    auth: &AuthUser,
    id: Uuid,
    headers: &HeaderMap,
    patch: ItemPatch,
) -> ApiResult<Response> {
    let (_, spaces) = accessible::<R>(state, auth, id, false).await?;
    let if_match = etag_header(headers, header::IF_MATCH);
    let item = state.content.update(id, patch, if_match.as_deref()).await?;
    respond::<R>(StatusCode::OK, item, &spaces)
}

async fn delete_one<R: Resource>(
    state: &AppState,
    auth: &AuthUser,
    id: Uuid,
    headers: &HeaderMap,
) -> ApiResult<StatusCode> {
    accessible::<R>(state, auth, id, false).await?;
    state.content.delete(id, etag_header(headers, header::IF_MATCH).as_deref()).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// The four documented member endpoints of one resource, as thin wrappers
/// around the generic functions above.
macro_rules! member_endpoints {
    (
        $module:ident, $res:ident, $create:ident, $patch:ident,
        tag = $tag:tt, collection = $collection:tt, member = $member:tt,
        ops = ($create_op:tt, $get_op:tt, $update_op:tt, $delete_op:tt)
    ) => {
        pub mod $module {
            use super::*;

            /// Create one. Returns it with its `ETag`.
            #[utoipa::path(post, path = $collection, tag = $tag, operation_id = $create_op,
                security(("token" = [])), request_body = $create,
                responses(
                    (status = 201, body = $res, headers(("ETag" = String))),
                    (status = 400, description = "Invalid request", body = ErrorBody),
                    (status = 401, description = "Missing or invalid token", body = ErrorBody),
                    (status = 404, description = "Space not found", body = ErrorBody),
                ))]
            pub async fn create(
                State(state): State<Arc<AppState>>,
                auth: AuthUser,
                Json(body): Json<$create>,
            ) -> ApiResult<Response> {
                let (space_id, patch) = body.into_parts();
                create_one::<$res>(&state, &auth, space_id, patch).await
            }

            /// Get one, with its body. `If-None-Match` answers 304 when unchanged.
            #[utoipa::path(get, path = $member, tag = $tag, operation_id = $get_op,
                security(("token" = [])),
                params(
                    ("id" = Uuid, Path),
                    ("If-None-Match" = Option<String>, Header, description = "An etag you have; 304 if unchanged."),
                ),
                responses(
                    (status = 200, body = $res, headers(("ETag" = String))),
                    (status = 304, description = "Unchanged since the etag you sent"),
                    (status = 401, description = "Missing or invalid token", body = ErrorBody),
                    (status = 404, description = "Not found", body = ErrorBody),
                ))]
            pub async fn get(
                State(state): State<Arc<AppState>>,
                auth: AuthUser,
                Path(id): Path<Uuid>,
                headers: HeaderMap,
            ) -> ApiResult<Response> {
                get_one::<$res>(&state, &auth, id, &headers).await
            }

            /// Change fields: absent = keep, `null` = clear. Send `If-Match`
            /// with the etag you have to avoid overwriting others' edits.
            #[utoipa::path(patch, path = $member, tag = $tag, operation_id = $update_op,
                security(("token" = [])),
                params(
                    ("id" = Uuid, Path),
                    ("If-Match" = Option<String>, Header, description = "The etag you have; 412 if the file changed since."),
                ),
                request_body = $patch,
                responses(
                    (status = 200, body = $res, headers(("ETag" = String))),
                    (status = 400, description = "Invalid request", body = ErrorBody),
                    (status = 401, description = "Missing or invalid token", body = ErrorBody),
                    (status = 404, description = "Not found", body = ErrorBody),
                    (status = 409, description = "The file can't be parsed any more; it was left untouched", body = ErrorBody),
                    (status = 412, description = "Changed since your etag; reload and retry", body = ErrorBody),
                ))]
            pub async fn update(
                State(state): State<Arc<AppState>>,
                auth: AuthUser,
                Path(id): Path<Uuid>,
                headers: HeaderMap,
                Json(patch): Json<$patch>,
            ) -> ApiResult<Response> {
                update_one::<$res>(&state, &auth, id, &headers, patch.into()).await
            }

            /// Move to the space's `.trash/` (a project with everything in it;
            /// a task with its subtasks).
            #[utoipa::path(delete, path = $member, tag = $tag, operation_id = $delete_op,
                security(("token" = [])),
                params(
                    ("id" = Uuid, Path),
                    ("If-Match" = Option<String>, Header, description = "The etag you have; 412 if the file changed since."),
                ),
                responses(
                    (status = 204, description = "Moved to .trash/"),
                    (status = 401, description = "Missing or invalid token", body = ErrorBody),
                    (status = 404, description = "Not found", body = ErrorBody),
                    (status = 412, description = "Changed since your etag; reload and retry", body = ErrorBody),
                ))]
            pub async fn delete(
                State(state): State<Arc<AppState>>,
                auth: AuthUser,
                Path(id): Path<Uuid>,
                headers: HeaderMap,
            ) -> ApiResult<StatusCode> {
                delete_one::<$res>(&state, &auth, id, &headers).await
            }
        }
    };
}

member_endpoints!(
    projects,
    Project,
    CreateProject,
    ProjectPatch,
    tag = "projects",
    collection = "/projects",
    member = "/projects/{id}",
    ops = ("createProject", "getProject", "updateProject", "deleteProject")
);
member_endpoints!(
    tasks,
    Task,
    CreateTask,
    TaskPatch,
    tag = "tasks",
    collection = "/tasks",
    member = "/tasks/{id}",
    ops = ("createTask", "getTask", "updateTask", "deleteTask")
);
member_endpoints!(
    events,
    Event,
    CreateEvent,
    EventPatch,
    tag = "events",
    collection = "/events",
    member = "/events/{id}",
    ops = ("createEvent", "getEvent", "updateEvent", "deleteEvent")
);
member_endpoints!(
    notes,
    Note,
    CreateNote,
    NotePatch,
    tag = "notes",
    collection = "/notes",
    member = "/notes/{id}",
    ops = ("createNote", "getNote", "updateNote", "deleteNote")
);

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
    let (spaces, folders) = scoped_spaces(&state, &auth, q.space_id.as_deref()).await?;
    let filter = Filter {
        spaces: folders,
        kind: Some(Kind::Project),
        project: id_or_none(q.project_id.as_deref(), "project_id")?,
        tag: clean_tag(q.tag),
        with_body: q.include == Some(Include::Body),
        ..Filter::default()
    };
    let mut items = state.content.list(&filter).await?;
    dates::sort_by_title(&mut items);
    Ok(Json(paginate(build_all(items, &spaces), q.limit, q.cursor.as_deref())?))
}

#[derive(Debug, Clone, Copy, Default, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum TaskSort {
    /// By date (`scheduled`, else `due`; undated last), then priority.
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
    /// Only tasks dated on or after this day. A task's date is `scheduled`,
    /// else `due`; undated tasks are left out when a date bound is set.
    date_from: Option<NaiveDate>,
    /// Only tasks dated on or before this day. Today and overdue:
    /// `status=todo&date_to=<today>`.
    date_to: Option<NaiveDate>,
    /// Time zone for dates and sorting (IANA name); default UTC.
    tz: Option<String>,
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
    let tz = parse_tz(q.tz.as_deref())?;
    let (spaces, folders) = scoped_spaces(&state, &auth, q.space_id.as_deref()).await?;
    let filter = Filter {
        spaces: folders,
        kind: Some(Kind::Task),
        project: id_or_none(q.project_id.as_deref(), "project_id")?,
        parent: id_or_none(q.parent_id.as_deref(), "parent_id")?,
        section: name_or_none(q.section),
        status: q.status,
        priority: q.priority,
        tag: clean_tag(q.tag),
        date_from: q.date_from,
        date_to: q.date_to,
        with_body: q.include == Some(Include::Body),
    };
    let mut items = state.content.list(&filter).await?;
    if q.date_from.is_some() || q.date_to.is_some() {
        items.retain(|t| dates::task_in_range(t, q.date_from, q.date_to, tz));
    }
    match q.sort.unwrap_or_default() {
        TaskSort::Date => dates::sort_tasks_by_date(&mut items, tz),
        TaskSort::Priority => dates::sort_tasks_by_priority(&mut items, tz),
        TaskSort::Created => dates::sort_by_created(&mut items),
        TaskSort::Title => dates::sort_by_title(&mut items),
    }
    Ok(Json(paginate(build_all(items, &spaces), q.limit, q.cursor.as_deref())?))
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
    from: Option<NaiveDate>,
    /// Only events starting on or before this day.
    to: Option<NaiveDate>,
    /// Time zone for dates and sorting (IANA name); default UTC.
    tz: Option<String>,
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
    let tz = parse_tz(q.tz.as_deref())?;
    let (spaces, folders) = scoped_spaces(&state, &auth, q.space_id.as_deref()).await?;
    let filter = Filter {
        spaces: folders,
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
        items.retain(|e| dates::event_in_range(e, q.from, q.to, tz));
    }
    dates::sort_events(&mut items, tz);
    Ok(Json(paginate(build_all(items, &spaces), q.limit, q.cursor.as_deref())?))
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
    let (spaces, folders) = scoped_spaces(&state, &auth, q.space_id.as_deref()).await?;
    let filter = Filter {
        spaces: folders,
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
    Ok(Json(paginate(build_all(items, &spaces), q.limit, q.cursor.as_deref())?))
}

// ---------- search ----------

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct SearchQuery {
    /// What to look for. Every word must match; the last may be a prefix.
    q: String,
    space_id: Option<String>,
    project_id: Option<Uuid>,
    kind: Option<Kind>,
    status: Option<Status>,
    /// 1–200; default 50.
    limit: Option<u32>,
}

#[derive(Serialize, ToSchema)]
pub struct SearchHit {
    pub item: AnyItem,
    /// Part of the body around the match; matches wrapped in `<mark>…</mark>`.
    pub snippet: String,
}

/// Full-text search over titles, bodies and tags, best matches first.
/// Accents are ignored.
#[utoipa::path(get, path = "/search", tag = "search", operation_id = "search",
    security(("token" = [])), params(SearchQuery),
    responses(
        (status = 200, body = Vec<SearchHit>),
        (status = 400, description = "Invalid request", body = ErrorBody),
        (status = 401, description = "Missing or invalid token", body = ErrorBody),
    ))]
pub async fn search(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Query(q): Query<SearchQuery>,
) -> ApiResult<Json<Vec<SearchHit>>> {
    let limit = q.limit.unwrap_or(50);
    if !(1..=200).contains(&limit) {
        return Err(ApiError::bad_request("invalid_query", "`limit` must be between 1 and 200."));
    }
    let (spaces, folders) = scoped_spaces(&state, &auth, q.space_id.as_deref()).await?;
    let filter = Filter {
        spaces: folders,
        project: q.project_id.map(Some),
        kind: q.kind,
        status: q.status,
        ..Filter::default()
    };
    let hits = state.content.search(&q.q, &filter, limit).await?;
    Ok(Json(
        hits.into_iter()
            .filter_map(|h| {
                let space_id = space_id_of(&h.item, &spaces)?;
                Some(SearchHit { item: AnyItem::build(h.item, space_id), snippet: h.snippet })
            })
            .collect(),
    ))
}

impl From<ContentError> for ApiError {
    fn from(e: ContentError) -> Self {
        match e {
            ContentError::NotFound => ApiError::not_found(),
            ContentError::Invalid { code, message } => ApiError::bad_request(code, message),
            ContentError::Conflict => ApiError::new(
                StatusCode::PRECONDITION_FAILED,
                "edit_conflict",
                "This item changed since you loaded it. Reload it and try again.",
            ),
            ContentError::Unreadable(detail) => ApiError::conflict(
                "file_unreadable",
                format!("The file can't be read any more, so it was left untouched. Fix it in the vault: {detail}"),
            ),
            ContentError::Internal(e) => e.into(),
        }
    }
}
