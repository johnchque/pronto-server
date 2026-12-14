//! Check-in history, the same for every kind that has check-ins (repeating
//! tasks and habits): one generic handler, documented once per kind.

use std::sync::Arc;

use axum::extract::State;
use jiff::civil::Date;
use serde::Deserialize;
use utoipa::IntoParams;
use uuid::Uuid;

use super::resources::{CheckinView, Habit, Resource, Task};
use super::{ErrorBody, Json, Path, Query};
use crate::AppState;
use crate::auth::AuthUser;
use crate::error::ApiResult;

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
