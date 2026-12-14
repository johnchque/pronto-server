//! A repeating task's history and next dates.

use std::sync::Arc;

use axum::extract::State;
use jiff::civil::Date;
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

use super::resources::{CheckinView, Task};
use super::{ErrorBody, Json, Path, Query};
use crate::AppState;
use crate::auth::AuthUser;
use crate::error::{ApiError, ApiResult};
use crate::model::When;

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct OccurrencesQuery {
    /// Up to this day (inclusive).
    #[param(value_type = String, format = Date)]
    to: Date,
    /// 1–500; default 50.
    limit: Option<usize>,
}

#[derive(Serialize, ToSchema)]
pub struct Occurrences {
    /// The current occurrence first, then the next ones, in the task's date
    /// form (a date, or a date and time).
    pub occurrences: Vec<When>,
}

/// `GET /api/v1/tasks/{id}/occurrences?to=…`: the dates a repeating task will
/// come back on (a preview, e.g. for an "upcoming" view). Empty for a task
/// that doesn't repeat. Counted-from-completion tasks can't know theirs.
#[utoipa::path(get, path = "/tasks/{id}/occurrences", tag = "tasks", operation_id = "listTaskOccurrences",
    security(("token" = [])),
    params(("id" = Uuid, Path), OccurrencesQuery),
    responses(
        (status = 200, body = Occurrences),
        (status = 400, description = "Invalid request", body = ErrorBody),
        (status = 401, description = "Missing or invalid token", body = ErrorBody),
        (status = 404, description = "Not found", body = ErrorBody),
    ))]
pub async fn occurrences(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(id): Path<Uuid>,
    Query(q): Query<OccurrencesQuery>,
) -> ApiResult<Json<Occurrences>> {
    let limit = q.limit.unwrap_or(50);
    if !(1..=500).contains(&limit) {
        return Err(ApiError::bad_request("invalid_query", "`limit` must be between 1 and 500."));
    }
    let task = super::items::accessible::<Task>(&state, &auth, id, false).await?;
    let from_completion = task.repeat_from == Some(crate::model::RepeatFrom::Completion);
    let occurrences = if from_completion {
        task.occurrence.into_iter().collect()
    } else {
        state.content.task_occurrences(&task, q.to, limit)
    };
    Ok(Json(Occurrences { occurrences }))
}

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct CheckinsQuery {
    /// From this day (inclusive).
    #[param(value_type = Option<String>, format = Date)]
    from: Option<Date>,
    /// Up to this day (inclusive).
    #[param(value_type = Option<String>, format = Date)]
    to: Option<Date>,
}

/// `GET /api/v1/tasks/{id}/checkins?from=…&to=…`: when a repeating task was
/// done or skipped, oldest first.
#[utoipa::path(get, path = "/tasks/{id}/checkins", tag = "tasks", operation_id = "listTaskCheckins",
    security(("token" = [])),
    params(("id" = Uuid, Path), CheckinsQuery),
    responses(
        (status = 200, body = Vec<CheckinView>),
        (status = 401, description = "Missing or invalid token", body = ErrorBody),
        (status = 404, description = "Not found", body = ErrorBody),
    ))]
pub async fn checkins(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(id): Path<Uuid>,
    Query(q): Query<CheckinsQuery>,
) -> ApiResult<Json<Vec<CheckinView>>> {
    super::items::accessible::<Task>(&state, &auth, id, false).await?;
    let checkins = state.content.checkins(id, q.from, q.to).await?;
    Ok(Json(checkins.into_iter().map(CheckinView::from).collect()))
}
