//! Ready-made views (`/views/…`) and search (`/search`).
//!
//! Date-based views take `tz` (IANA name, e.g. `Europe/Berlin`; default UTC)
//! so "today" means the viewer's today.

use std::sync::Arc;

use axum::extract::State;
use chrono::NaiveDate;
use chrono_tz::Tz;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use pronto_vault::{Kind, Status};

use super::ErrorBody;
use super::items::{ItemView, scoped_spaces, view, views};
use super::{Json, Path, Query};
use crate::AppState;
use crate::auth::AuthUser;
use crate::content::Item;
use crate::content::index::Filter;
use crate::content::views::{self as v, Agenda};
use crate::error::{ApiError, ApiResult};

const MAX_DAYS: u32 = 92;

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

#[derive(Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct DayQuery {
    space_id: Option<String>,
    tz: Option<String>,
    /// Show this day instead of today.
    date: Option<NaiveDate>,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct TodayView {
    date: NaiveDate,
    timezone: String,
    overdue: Vec<ItemView>,
    tasks: Vec<ItemView>,
    events: Vec<ItemView>,
}

/// `GET /api/v1/views/today`: open tasks dated today, overdue tasks, and
/// today's events.
#[utoipa::path(get, path = "/views/today", tag = "views", operation_id = "getToday", security(("token" = [])), params(DayQuery), responses((status = 200, body = TodayView), (status = 400, description = "Invalid request", body = ErrorBody), (status = 401, description = "Missing or invalid token", body = ErrorBody), (status = 404, description = "Not found", body = ErrorBody)))]
pub async fn today(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Query(q): Query<DayQuery>,
) -> ApiResult<Json<TodayView>> {
    let tz = parse_tz(q.tz.as_deref())?;
    let date = q.date.unwrap_or_else(|| v::today_in(tz));
    let (spaces, folders) = scoped_spaces(&state, &auth, q.space_id.as_deref()).await?;
    let items = state.content.list(&Filter { spaces: folders, ..Filter::default() }).await?;
    let Agenda { overdue, mut days } = v::agenda(items, date, 1, tz);
    let day = days.pop().expect("one day requested");
    Ok(Json(TodayView {
        date,
        timezone: tz.name().to_owned(),
        overdue: views(overdue, &spaces),
        tasks: views(day.tasks, &spaces),
        events: views(day.events, &spaces),
    }))
}

#[derive(Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct UpcomingQuery {
    space_id: Option<String>,
    tz: Option<String>,
    /// First day; default today.
    start: Option<NaiveDate>,
    /// Number of days, 1–92; default 7.
    days: Option<u32>,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct DayView {
    date: NaiveDate,
    tasks: Vec<ItemView>,
    events: Vec<ItemView>,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct UpcomingView {
    start: NaiveDate,
    end: NaiveDate,
    timezone: String,
    overdue: Vec<ItemView>,
    days: Vec<DayView>,
}

/// `GET /api/v1/views/upcoming`: day by day, e.g. "what's on this week".
#[utoipa::path(get, path = "/views/upcoming", tag = "views", operation_id = "getUpcoming", security(("token" = [])), params(UpcomingQuery), responses((status = 200, body = UpcomingView), (status = 400, description = "Invalid request", body = ErrorBody), (status = 401, description = "Missing or invalid token", body = ErrorBody), (status = 404, description = "Not found", body = ErrorBody)))]
pub async fn upcoming(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Query(q): Query<UpcomingQuery>,
) -> ApiResult<Json<UpcomingView>> {
    let tz = parse_tz(q.tz.as_deref())?;
    let start = q.start.unwrap_or_else(|| v::today_in(tz));
    let days = q.days.unwrap_or(7);
    if !(1..=MAX_DAYS).contains(&days) {
        return Err(ApiError::bad_request("invalid_query", format!("`days` must be between 1 and {MAX_DAYS}.")));
    }
    let (spaces, folders) = scoped_spaces(&state, &auth, q.space_id.as_deref()).await?;
    let items = state.content.list(&Filter { spaces: folders, ..Filter::default() }).await?;
    let agenda = v::agenda(items, start, days, tz);
    Ok(Json(UpcomingView {
        start,
        end: agenda.days.last().map_or(start, |d| d.date),
        timezone: tz.name().to_owned(),
        overdue: views(agenda.overdue, &spaces),
        days: agenda
            .days
            .into_iter()
            .map(|d| DayView { date: d.date, tasks: views(d.tasks, &spaces), events: views(d.events, &spaces) })
            .collect(),
    }))
}

#[derive(Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct InboxQuery {
    space_id: Option<String>,
    tz: Option<String>,
}

/// `GET /api/v1/views/inbox`: open tasks that aren't in any project.
#[utoipa::path(get, path = "/views/inbox", tag = "views", operation_id = "getInbox", security(("token" = [])), params(InboxQuery), responses((status = 200, body = Vec<ItemView>), (status = 400, description = "Invalid request", body = ErrorBody), (status = 401, description = "Missing or invalid token", body = ErrorBody), (status = 404, description = "Not found", body = ErrorBody)))]
pub async fn inbox(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Query(q): Query<InboxQuery>,
) -> ApiResult<Json<Vec<ItemView>>> {
    let tz = parse_tz(q.tz.as_deref())?;
    let (spaces, folders) = scoped_spaces(&state, &auth, q.space_id.as_deref()).await?;
    let filter = Filter { spaces: folders, project: Some(None), kind: Some(Kind::Task), ..Filter::default() };
    let items = state.content.list(&filter).await?;
    Ok(Json(views(v::inbox(items, tz), &spaces)))
}

#[derive(Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ProjectQuery {
    tz: Option<String>,
    #[serde(default)]
    include_completed: bool,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct SectionView {
    name: Option<String>,
    items: Vec<ItemView>,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct ProjectView {
    /// Includes `body`: the project's overview doc.
    project: ItemView,
    sections: Vec<SectionView>,
    notes: Vec<ItemView>,
    projects: Vec<ItemView>,
    /// Only with `include_completed=true`.
    completed: Vec<ItemView>,
}

/// `GET /api/v1/views/projects/{id}`: a project's page.
#[utoipa::path(get, path = "/views/projects/{id}", tag = "views", operation_id = "getProjectPage", security(("token" = [])), params(("id" = Uuid, Path), ProjectQuery), responses((status = 200, body = ProjectView), (status = 400, description = "Invalid request", body = ErrorBody), (status = 401, description = "Missing or invalid token", body = ErrorBody), (status = 404, description = "Not found", body = ErrorBody)))]
pub async fn project(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(id): Path<Uuid>,
    Query(q): Query<ProjectQuery>,
) -> ApiResult<Json<ProjectView>> {
    let tz = parse_tz(q.tz.as_deref())?;
    let (spaces, _) = scoped_spaces(&state, &auth, None).await?;
    let project: Item = state
        .content
        .get(id)
        .await?
        .filter(|p| p.kind == Kind::Project && spaces.iter().any(|s| s.folder == p.space))
        .ok_or_else(ApiError::not_found)?;
    let filter = Filter { spaces: vec![project.space.clone()], project: Some(Some(id)), ..Filter::default() };
    let children = state.content.list(&filter).await?;
    let page = v::project_page(&project, children, q.include_completed, v::today_in(tz), tz);
    let body = state.content.body(id).await?;
    Ok(Json(ProjectView {
        project: view(project, &spaces, Some(body)).ok_or_else(ApiError::not_found)?,
        sections: page
            .sections
            .into_iter()
            .map(|s| SectionView { name: s.name, items: views(s.items, &spaces) })
            .collect(),
        notes: views(page.notes, &spaces),
        projects: views(page.projects, &spaces),
        completed: views(page.completed, &spaces),
    }))
}

#[derive(Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct SearchQuery {
    q: String,
    space_id: Option<String>,
    project_id: Option<Uuid>,
    kind: Option<Kind>,
    status: Option<Status>,
    /// 1–200; default 50.
    limit: Option<u32>,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct SearchHit {
    #[serde(flatten)]
    item: ItemView,
    /// Part of the body around the match; matches wrapped in `<mark>…</mark>`.
    snippet: String,
}

/// `GET /api/v1/search?q=…`: full-text search over titles, bodies and tags.
/// Every word must match; the last one may be a prefix. Accents are ignored.
#[utoipa::path(get, path = "/search", tag = "search", operation_id = "search", security(("token" = [])), params(SearchQuery), responses((status = 200, description = "Best matches first", body = Vec<SearchHit>), (status = 400, description = "Invalid request", body = ErrorBody), (status = 401, description = "Missing or invalid token", body = ErrorBody), (status = 404, description = "Not found", body = ErrorBody)))]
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
            .filter_map(|h| Some(SearchHit { item: view(h.item, &spaces, None)?, snippet: h.snippet }))
            .collect(),
    ))
}
