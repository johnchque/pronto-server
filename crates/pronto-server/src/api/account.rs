//! The logged-in user's own account and devices.

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use super::Json;
use crate::accounts::{self, SpaceAccess, User};
use crate::auth::{self as authn, AuthUser};
use crate::error::{ApiError, ApiResult};
use crate::AppState;

#[derive(Serialize)]
pub struct Me {
    user: User,
    /// Spaces this user can access; their personal space comes first.
    spaces: Vec<SpaceAccess>,
}

/// `GET /api/v1/me`
pub async fn me(State(state): State<Arc<AppState>>, auth: AuthUser) -> ApiResult<Json<Me>> {
    let spaces = accounts::list_spaces(&state.db, &auth.user.id).await?;
    Ok(Json(Me { user: auth.user, spaces }))
}

#[derive(Deserialize)]
pub struct ChangePassword {
    current_password: String,
    new_password: String,
}

/// `POST /api/v1/me/password`: also logs out every other device.
pub async fn change_password(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Json(req): Json<ChangePassword>,
) -> ApiResult<StatusCode> {
    authn::validate_password(&req.new_password)?;
    if !authn::verify_password(req.current_password, Some(auth.user.password_hash.clone())).await? {
        return Err(ApiError::forbidden("invalid_credentials", "Current password is wrong."));
    }
    let hash = authn::hash_password(req.new_password).await?;
    accounts::change_password(&state.db, &auth.user.id, &hash, &auth.device_id).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Serialize)]
pub struct DeviceView {
    id: String,
    name: String,
    created_at: DateTime<Utc>,
    last_seen_at: Option<DateTime<Utc>>,
    /// The device making this request.
    current: bool,
}

/// `GET /api/v1/devices`
pub async fn list_devices(State(state): State<Arc<AppState>>, auth: AuthUser) -> ApiResult<Json<Vec<DeviceView>>> {
    let devices = accounts::list_devices(&state.db, &auth.user.id).await?;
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
pub async fn revoke_device(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(id): Path<String>,
) -> ApiResult<StatusCode> {
    if accounts::delete_device(&state.db, &auth.user.id, &id).await? {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError::not_found())
    }
}
