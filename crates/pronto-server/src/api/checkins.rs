//! Check-ins, the same for every kind that has them (repeating tasks and
//! habits): generic handlers, documented once per kind.

use std::sync::Arc;

use axum::extract::State;
use axum::http::StatusCode;
use jiff::civil::Date;
use serde::Deserialize;
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

use super::resources::{CheckinView, Habit, Resource, Task};
use super::{ErrorBody, Json, Path, Query};
use crate::AppState;
use crate::accounts;
use crate::auth::AuthUser;
use crate::content::habits::{CheckinChange, Removal};
use crate::content::store::CheckinState;
use crate::error::{ApiError, ApiResult};

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct RangeQuery {
    /// From this day (inclusive).
    #[param(value_type = Option<String>, format = Date)]
    pub from: Option<Date>,
    /// Up to this day (inclusive).
    #[param(value_type = Option<String>, format = Date)]
    pub to: Option<Date>,
}

/// An item's check-ins in a range, oldest first.
async fn list<R: Resource>(state: &AppState, auth: &AuthUser, id: Uuid, q: RangeQuery) -> ApiResult<Vec<CheckinView>> {
    super::items::accessible::<R>(state, auth, id, false).await?;
    let checkins = state.content.checkins(id, q.from, q.to).await?;
    Ok(checkins.into_iter().map(CheckinView::from).collect())
}

/// `GET /api/v1/tasks/{id}/checkins?from=…&to=…`: when a repeating task was
/// done or skipped, oldest first.
#[utoipa::path(get, path = "/tasks/{id}/checkins", tag = "tasks", operation_id = "listTaskCheckins",
    security(("token" = [])),
    params(("id" = Uuid, Path), RangeQuery),
    responses(
        (status = 200, body = Vec<CheckinView>),
        (status = 401, description = "Missing or invalid token", body = ErrorBody),
        (status = 404, description = "Not found", body = ErrorBody),
    ))]
pub async fn list_for_task(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(id): Path<Uuid>,
    Query(q): Query<RangeQuery>,
) -> ApiResult<Json<Vec<CheckinView>>> {
    Ok(Json(list::<Task>(&state, &auth, id, q).await?))
}

/// `GET /api/v1/habits/{id}/checkins?from=…&to=…`: check-ins, oldest first
/// (e.g. for a calendar).
#[utoipa::path(get, path = "/habits/{id}/checkins", tag = "habits", operation_id = "listHabitCheckins",
    security(("token" = [])),
    params(("id" = Uuid, Path), RangeQuery),
    responses(
        (status = 200, body = Vec<CheckinView>),
        (status = 401, description = "Missing or invalid token", body = ErrorBody),
        (status = 404, description = "Not found", body = ErrorBody),
    ))]
pub async fn list_for_habit(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(id): Path<Uuid>,
    Query(q): Query<RangeQuery>,
) -> ApiResult<Json<Vec<CheckinView>>> {
    Ok(Json(list::<Habit>(&state, &auth, id, q).await?))
}

/// What to record for a day.
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SetCheckin {
    /// `done`, or `skipped`: a rest day (sick, travelling) that doesn't break
    /// a habit's streak.
    pub state: CheckinState,
    /// Habits: towards the goal, e.g. 6 (glasses). With a goal, a day is
    /// done when this reaches it; `done` without an amount counts as done.
    pub amount: Option<u32>,
    /// At most 1000 characters.
    pub note: Option<String>,
}

async fn set<R: Resource>(
    state: &AppState,
    auth: &AuthUser,
    id: Uuid,
    day: Date,
    body: SetCheckin,
) -> ApiResult<CheckinView> {
    super::items::accessible::<R>(state, auth, id, false).await?;
    let change = CheckinChange { state: body.state, amount: body.amount, note: body.note };
    Ok(CheckinView::from(state.content.set_checkin(id, day, change, auth.user.id).await?))
}

async fn remove<R: Resource>(state: &AppState, auth: &AuthUser, id: Uuid, day: Date) -> ApiResult<StatusCode> {
    let item = super::items::accessible::<R>(state, auth, id, false).await?;
    let existing = state.content.checkin(id, day).await?.ok_or_else(ApiError::not_found)?;
    let spaces = accounts::list_spaces(&state.db, auth.user.id).await?;
    check_remove(&spaces, item.space_id, existing.by_user, auth.user.id)?;
    match state.content.remove_checkin(id, day).await? {
        Removal::Done => Ok(StatusCode::NO_CONTENT),
        Removal::Missing | Removal::Superseded => Err(ApiError::not_found()),
    }
}

/// Removing a check-in: roles that can delete, or a contributor's own.
pub(super) fn check_remove(
    spaces: &[accounts::SpaceAccess],
    space: Uuid,
    by: Option<Uuid>,
    user: Uuid,
) -> ApiResult<()> {
    if by == Some(user) && spaces.iter().any(|s| s.id == space) {
        return Ok(());
    }
    super::items::check_delete(spaces, space)
}

/// `PUT /api/v1/habits/{id}/checkins/{day}`: set the check-in for a day
/// (replacing any). `day` is the calendar day where you are.
#[utoipa::path(put, path = "/habits/{id}/checkins/{day}", tag = "habits", operation_id = "setHabitCheckin",
    security(("token" = [])),
    params(("id" = Uuid, Path), ("day" = String, Path, format = Date)),
    request_body = SetCheckin,
    responses(
        (status = 200, body = CheckinView),
        (status = 400, description = "Invalid request (`checkin_in_future`, `invalid_checkin`)", body = ErrorBody),
        (status = 401, description = "Missing or invalid token", body = ErrorBody),
        (status = 404, description = "Not found", body = ErrorBody),
    ))]
pub async fn set_for_habit(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path((id, day)): Path<(Uuid, Date)>,
    Json(body): Json<SetCheckin>,
) -> ApiResult<Json<CheckinView>> {
    Ok(Json(set::<Habit>(&state, &auth, id, day, body).await?))
}

/// `DELETE /api/v1/habits/{id}/checkins/{day}`: remove a day's check-in
/// (tapped by mistake). Contributors can remove only their own.
#[utoipa::path(delete, path = "/habits/{id}/checkins/{day}", tag = "habits", operation_id = "deleteHabitCheckin",
    security(("token" = [])),
    params(("id" = Uuid, Path), ("day" = String, Path, format = Date)),
    responses(
        (status = 204, description = "Removed"),
        (status = 401, description = "Missing or invalid token", body = ErrorBody),
        (status = 403, description = "`delete_not_allowed`: someone else's, and you're a contributor", body = ErrorBody),
        (status = 404, description = "Not found, or no check-in that day", body = ErrorBody),
    ))]
pub async fn delete_for_habit(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path((id, day)): Path<(Uuid, Date)>,
) -> ApiResult<StatusCode> {
    remove::<Habit>(&state, &auth, id, day).await
}

/// `PUT /api/v1/tasks/{id}/checkins/{day}`: correct a repeating task's
/// history (e.g. mark a missed day done). Doesn't move the task; completing
/// it does.
#[utoipa::path(put, path = "/tasks/{id}/checkins/{day}", tag = "tasks", operation_id = "setTaskCheckin",
    security(("token" = [])),
    params(("id" = Uuid, Path), ("day" = String, Path, format = Date)),
    request_body = SetCheckin,
    responses(
        (status = 200, body = CheckinView),
        (status = 400, description = "Invalid request (`checkin_in_future`, `invalid_checkin`)", body = ErrorBody),
        (status = 401, description = "Missing or invalid token", body = ErrorBody),
        (status = 404, description = "Not found", body = ErrorBody),
    ))]
pub async fn set_for_task(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path((id, day)): Path<(Uuid, Date)>,
    Json(body): Json<SetCheckin>,
) -> ApiResult<Json<CheckinView>> {
    Ok(Json(set::<Task>(&state, &auth, id, day, body).await?))
}

/// `DELETE /api/v1/tasks/{id}/checkins/{day}`: remove a day from a repeating
/// task's history (a mistaken "done"). Doesn't move the task.
#[utoipa::path(delete, path = "/tasks/{id}/checkins/{day}", tag = "tasks", operation_id = "deleteTaskCheckin",
    security(("token" = [])),
    params(("id" = Uuid, Path), ("day" = String, Path, format = Date)),
    responses(
        (status = 204, description = "Removed"),
        (status = 401, description = "Missing or invalid token", body = ErrorBody),
        (status = 403, description = "`delete_not_allowed`: someone else's, and you're a contributor", body = ErrorBody),
        (status = 404, description = "Not found, or no check-in that day", body = ErrorBody),
    ))]
pub async fn delete_for_task(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path((id, day)): Path<(Uuid, Date)>,
) -> ApiResult<StatusCode> {
    remove::<Task>(&state, &auth, id, day).await
}
