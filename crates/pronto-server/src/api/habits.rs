//! Habit check-ins, the habits due on a day, and streaks. The rules live in
//! `content::streaks`, so every app shows the same "due today" and streak.

use std::sync::Arc;

use axum::extract::State;
use axum::http::StatusCode;
use jiff::Timestamp;
use jiff::civil::Date;
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

use super::lists::{scoped_spaces, user_tz};
use super::resources::{CheckinView, Habit, Resource};
use super::{ErrorBody, Json, Path, Query};
use crate::AppState;
use crate::accounts;
use crate::auth::AuthUser;
use crate::content::habits::{CheckinChange, Removal};
use crate::content::store::CheckinState;
use crate::content::streaks::Stats;
use crate::error::{ApiError, ApiResult};

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct DueQuery {
    /// The day; default: today in `tz`.
    #[param(value_type = Option<String>, format = Date)]
    day: Option<Date>,
    /// IANA zone for "today". Default: your `timezone` setting, else UTC.
    tz: Option<String>,
    space_id: Option<String>,
}

/// A "times per period" habit's progress in the period.
#[derive(Serialize, ToSchema)]
pub struct Progress {
    pub done: u32,
    /// `times`, lowered by skipped days (and a late first day).
    pub target: u32,
}

#[derive(Serialize, ToSchema)]
pub struct DueHabit {
    pub habit: Habit,
    /// That day's check-in, if any (a habit done today still shows).
    pub checkin: Option<CheckinView>,
    /// For "times per period" habits.
    pub progress: Option<Progress>,
}

#[derive(Serialize, ToSchema)]
pub struct DueList {
    #[schema(value_type = String, format = Date)]
    pub day: Date,
    /// By title.
    pub items: Vec<DueHabit>,
}

/// `GET /api/v1/habits/due`: the habits expected on a day (the "Today"
/// list), each with that day's check-in.
#[utoipa::path(get, path = "/habits/due", tag = "habits", operation_id = "listDueHabits",
    security(("token" = [])), params(DueQuery),
    responses(
        (status = 200, body = DueList),
        (status = 400, description = "Invalid request", body = ErrorBody),
        (status = 401, description = "Missing or invalid token", body = ErrorBody),
    ))]
pub async fn due(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Query(q): Query<DueQuery>,
) -> ApiResult<Json<DueList>> {
    let tz = user_tz(&state, &auth, q.tz.as_deref()).await?;
    let day = q.day.unwrap_or_else(|| tz.to_datetime(Timestamp::now()).date());
    let spaces = scoped_spaces(&state, &auth, q.space_id.as_deref()).await?;
    let week_start = state.content.settings(auth.user.id).await?.week_start.weekday();
    let items = state
        .content
        .due_habits(spaces, day, week_start)
        .await?
        .into_iter()
        .map(|d| DueHabit {
            habit: Habit::build(d.habit),
            checkin: d.checkin.map(CheckinView::from),
            progress: d.progress.map(|(done, target)| Progress { done, target }),
        })
        .collect();
    Ok(Json(DueList { day, items }))
}

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct RangeQuery {
    /// From this day (inclusive).
    #[param(value_type = Option<String>, format = Date)]
    from: Option<Date>,
    /// Up to this day (inclusive).
    #[param(value_type = Option<String>, format = Date)]
    to: Option<Date>,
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
pub async fn checkins(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(id): Path<Uuid>,
    Query(q): Query<RangeQuery>,
) -> ApiResult<Json<Vec<CheckinView>>> {
    super::items::accessible::<Habit>(&state, &auth, id, false).await?;
    let checkins = state.content.checkins(id, q.from, q.to).await?;
    Ok(Json(checkins.into_iter().map(CheckinView::from).collect()))
}

/// What to record for a day.
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SetCheckin {
    /// `done`, or `skipped`: a rest day (sick, travelling) that doesn't break
    /// the streak.
    pub state: CheckinState,
    /// Towards the goal, e.g. 6 (glasses). With a goal, a day is done when
    /// this reaches it; `done` without an amount counts as done.
    pub amount: Option<u32>,
    /// At most 1000 characters.
    pub note: Option<String>,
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
pub async fn set_checkin(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path((id, day)): Path<(Uuid, Date)>,
    Json(body): Json<SetCheckin>,
) -> ApiResult<Json<CheckinView>> {
    super::items::accessible::<Habit>(&state, &auth, id, false).await?;
    let change = CheckinChange { state: body.state, amount: body.amount, note: body.note };
    let checkin = state.content.set_checkin(id, day, change, auth.user.id).await?;
    Ok(Json(CheckinView::from(checkin)))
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
pub async fn delete_checkin(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path((id, day)): Path<(Uuid, Date)>,
) -> ApiResult<StatusCode> {
    let habit = super::items::accessible::<Habit>(&state, &auth, id, false).await?;
    let existing = state.content.checkin(id, day).await?.ok_or_else(ApiError::not_found)?;
    let spaces = accounts::list_spaces(&state.db, auth.user.id).await?;
    check_remove(&spaces, habit.space_id, existing.by_user, auth.user.id)?;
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

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct StatsQuery {
    /// From this day (default: the habit's first day).
    #[param(value_type = Option<String>, format = Date)]
    from: Option<Date>,
    /// Up to this day (default: today).
    #[param(value_type = Option<String>, format = Date)]
    to: Option<Date>,
    /// IANA zone for "today". Default: your `timezone` setting, else UTC.
    tz: Option<String>,
}

/// `GET /api/v1/habits/{id}/stats`: current and longest streak, and how the
/// range went. Streaks always look at the whole history.
#[utoipa::path(get, path = "/habits/{id}/stats", tag = "habits", operation_id = "getHabitStats",
    security(("token" = [])),
    params(("id" = Uuid, Path), StatsQuery),
    responses(
        (status = 200, body = Stats),
        (status = 400, description = "Invalid request", body = ErrorBody),
        (status = 401, description = "Missing or invalid token", body = ErrorBody),
        (status = 404, description = "Not found", body = ErrorBody),
    ))]
pub async fn stats(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(id): Path<Uuid>,
    Query(q): Query<StatsQuery>,
) -> ApiResult<Json<Stats>> {
    let habit = super::items::accessible::<Habit>(&state, &auth, id, false).await?;
    let tz = user_tz(&state, &auth, q.tz.as_deref()).await?;
    let today = tz.to_datetime(Timestamp::now()).date();
    let week_start = state.content.settings(auth.user.id).await?.week_start.weekday();
    Ok(Json(state.content.habit_stats(&habit, q.from, q.to, today, week_start).await?))
}
