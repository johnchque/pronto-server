//! Habit check-ins, the habits due on a day, and streaks. The rules live in
//! `content::streaks`, so every app shows the same "due today" and streak.

use std::sync::Arc;

use axum::extract::State;
use jiff::Timestamp;
use jiff::civil::Date;
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

use super::lists::{scoped_spaces, user_tz};
use super::resources::{CheckinView, Habit, Resource};
use super::{ErrorBody, Json, Path, Query};
use crate::AppState;
use crate::auth::AuthUser;
use crate::content::streaks::Stats;
use crate::error::ApiResult;

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct DueQuery {
    /// The day; default: today in `time_zone`.
    #[param(value_type = Option<String>, format = Date)]
    day: Option<Date>,
    /// IANA zone for "today". Default: your `time_zone` setting, else UTC.
    time_zone: Option<String>,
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
    let tz = user_tz(&state, &auth, q.time_zone.as_deref()).await?;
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
pub struct StatsQuery {
    /// From this day (default: the habit's first day).
    #[param(value_type = Option<String>, format = Date)]
    from: Option<Date>,
    /// Up to this day (default: today).
    #[param(value_type = Option<String>, format = Date)]
    to: Option<Date>,
    /// IANA zone for "today". Default: your `time_zone` setting, else UTC.
    time_zone: Option<String>,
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
    let tz = user_tz(&state, &auth, q.time_zone.as_deref()).await?;
    let today = tz.to_datetime(Timestamp::now()).date();
    let week_start = state.content.settings(auth.user.id).await?.week_start.weekday();
    Ok(Json(state.content.habit_stats(&habit, q.from, q.to, today, week_start).await?))
}
