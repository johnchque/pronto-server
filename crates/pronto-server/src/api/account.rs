//! The logged-in user's own account and devices.

use std::sync::Arc;

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use super::ErrorBody;
use super::{Json, Path};
use crate::AppState;
use crate::accounts::{self, SpaceAccess, User};
use crate::auth::{self as authn, AuthUser};
use crate::content::settings::{self, Settings, Theme, WeekStart};
use crate::error::{ApiError, ApiResult};

#[derive(Serialize, utoipa::ToSchema)]
pub struct Me {
    user: User,
    /// Spaces this user can access; their personal space comes first.
    spaces: Vec<SpaceAccess>,
}

/// `GET /api/v1/me`
#[utoipa::path(get, path = "/me", tag = "account", operation_id = "getMe", security(("token" = [])), responses((status = 200, body = Me), (status = 401, description = "Missing or invalid token", body = ErrorBody)))]
pub async fn me(State(state): State<Arc<AppState>>, auth: AuthUser) -> ApiResult<Json<Me>> {
    let spaces = accounts::list_spaces(&state.db, auth.user.id).await?;
    Ok(Json(Me { user: auth.user, spaces }))
}

#[derive(Deserialize, utoipa::ToSchema)]
pub struct ChangePassword {
    current_password: String,
    new_password: String,
}

/// `POST /api/v1/me/password`: also logs out every other device.
#[utoipa::path(post, path = "/me/password", tag = "account", operation_id = "changePassword", security(("token" = [])), request_body = ChangePassword, responses((status = 204, description = "Changed; other devices logged out"), (status = 400, description = "Invalid request", body = ErrorBody), (status = 401, description = "Missing or invalid token", body = ErrorBody), (status = 403, description = "Not allowed", body = ErrorBody)))]
pub async fn change_password(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Json(req): Json<ChangePassword>,
) -> ApiResult<StatusCode> {
    authn::validate_password(&req.new_password)?;
    if !state.passwords.verify(req.current_password, Some(auth.user.password_hash.clone())).await? {
        return Err(ApiError::forbidden("invalid_credentials", "Current password is wrong."));
    }
    let hash = state.passwords.hash(req.new_password).await?;
    accounts::change_password(&state.db, auth.user.id, &hash, auth.device_id).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct DeviceView {
    id: uuid::Uuid,
    name: String,
    #[schema(value_type = String, format = DateTime)]
    created_at: Timestamp,
    #[schema(value_type = Option<String>, format = DateTime)]
    last_seen_at: Option<Timestamp>,
    /// The device making this request.
    current: bool,
}

/// `GET /api/v1/devices`
#[utoipa::path(get, path = "/devices", tag = "account", operation_id = "listDevices", security(("token" = [])), responses((status = 200, body = Vec<DeviceView>), (status = 401, description = "Missing or invalid token", body = ErrorBody)))]
pub async fn list_devices(State(state): State<Arc<AppState>>, auth: AuthUser) -> ApiResult<Json<Vec<DeviceView>>> {
    let devices = accounts::list_devices(&state.db, auth.user.id).await?;
    Ok(Json(
        devices
            .into_iter()
            .map(|d| DeviceView {
                current: d.id == auth.device_id,
                id: d.id,
                name: d.name,
                created_at: d.created_at,
                last_seen_at: d.last_seen_at,
            })
            .collect(),
    ))
}

/// `DELETE /api/v1/devices/{id}`: log a device out (e.g. a lost phone).
#[utoipa::path(delete, path = "/devices/{id}", tag = "account", operation_id = "revokeDevice", security(("token" = [])), params(("id" = String, Path, description = "Device id")), responses((status = 204, description = "Device logged out"), (status = 401, description = "Missing or invalid token", body = ErrorBody), (status = 404, description = "Not found", body = ErrorBody)))]
pub async fn revoke_device(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(id): Path<String>,
) -> ApiResult<StatusCode> {
    // A malformed id can't be one of your devices: 404, like any other.
    let Ok(id) = id.parse() else { return Err(ApiError::not_found()) };
    if accounts::delete_device(&state.db, auth.user.id, id).await? {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError::not_found())
    }
}

// ---------- settings ----------

/// Your settings, the same on every device.
#[derive(Serialize, ToSchema)]
pub struct SettingsView {
    pub theme: Theme,
    /// IANA name, e.g. `Europe/Berlin`; `null` when not set. Lists and
    /// filters use it when a request has no `time_zone`.
    pub time_zone: Option<String>,
    /// The first day of the week: for "times a week" habits and week views.
    pub week_start: WeekStart,
    /// When they last changed; `null` if never.
    #[schema(value_type = Option<String>, format = DateTime)]
    pub updated_at: Option<Timestamp>,
    /// Send back as `If-Match` so you don't overwrite a change you haven't seen.
    pub etag: String,
}

impl From<Settings> for SettingsView {
    fn from(s: Settings) -> Self {
        Self {
            theme: s.theme,
            time_zone: s.time_zone,
            week_start: s.week_start,
            updated_at: s.updated_at,
            etag: s.etag,
        }
    }
}

/// A change to your settings: absent = keep, `null` = back to the default.
#[derive(Debug, Default, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SettingsPatch {
    /// `null` resets it to `system`.
    #[serde(default, deserialize_with = "crate::content::patch::nullable")]
    #[schema(value_type = Option<Theme>)]
    pub theme: Option<Option<Theme>>,
    /// IANA name, e.g. `Europe/Berlin`; `null` clears it.
    #[serde(default, deserialize_with = "crate::content::patch::nullable")]
    #[schema(value_type = Option<String>)]
    pub time_zone: Option<Option<String>>,
    /// `monday` or `sunday`; `null` resets it to `monday`.
    #[serde(default, deserialize_with = "crate::content::patch::nullable")]
    #[schema(value_type = Option<WeekStart>)]
    pub week_start: Option<Option<WeekStart>>,
}

impl From<SettingsPatch> for settings::SettingsPatch {
    fn from(p: SettingsPatch) -> Self {
        Self { theme: p.theme, time_zone: p.time_zone, week_start: p.week_start }
    }
}

fn settings_response(settings: Settings) -> Response {
    let etag = settings.etag.clone();
    super::etag::with_etag(Json(SettingsView::from(settings)).into_response(), &etag)
}

/// `GET /api/v1/me/settings`
#[utoipa::path(get, path = "/me/settings", tag = "account", operation_id = "getSettings", security(("token" = [])),
    responses(
        (status = 200, body = SettingsView, headers(("ETag" = String))),
        (status = 401, description = "Missing or invalid token", body = ErrorBody),
    ))]
pub async fn get_settings(State(state): State<Arc<AppState>>, auth: AuthUser) -> ApiResult<Response> {
    Ok(settings_response(state.content.settings(auth.user.id).await?))
}

/// `PATCH /api/v1/me/settings`: change some settings. Your other devices get
/// them on their next pull.
#[utoipa::path(patch, path = "/me/settings", tag = "account", operation_id = "updateSettings", security(("token" = [])),
    params(("If-Match" = Option<String>, Header, description = "The etag you have; 412 if they changed since.")),
    request_body = SettingsPatch,
    responses(
        (status = 200, body = SettingsView, headers(("ETag" = String))),
        (status = 400, description = "Invalid request (e.g. `invalid_time_zone`)", body = ErrorBody),
        (status = 401, description = "Missing or invalid token", body = ErrorBody),
        (status = 412, description = "Changed since your etag; reload and retry", body = ErrorBody),
    ))]
pub async fn update_settings(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    headers: HeaderMap,
    Json(patch): Json<SettingsPatch>,
) -> ApiResult<Response> {
    let if_match = super::etag::etag_header(&headers, header::IF_MATCH);
    let outcome = state.content.update_settings(auth.user.id, patch.into(), if_match.as_deref(), None).await?;
    Ok(settings_response(outcome.settings))
}
