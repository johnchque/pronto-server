//! Server administration (admin only).

use std::sync::Arc;

use axum::extract::State;
use axum::http::StatusCode;
use serde::Deserialize;

use super::Json;
use crate::accounts::{self, NewUser, User};
use crate::auth::{self as authn, AdminUser};
use crate::error::ApiResult;
use crate::AppState;

/// `GET /api/v1/admin/users`
pub async fn list_users(State(state): State<Arc<AppState>>, _admin: AdminUser) -> ApiResult<Json<Vec<User>>> {
    Ok(Json(accounts::list_users(&state.db).await?))
}

#[derive(Deserialize)]
pub struct CreateUser {
    username: String,
    password: String,
    display_name: Option<String>,
}

/// `POST /api/v1/admin/users`: create an account for someone else, who can
/// then log in and change the password.
pub async fn create_user(
    State(state): State<Arc<AppState>>,
    AdminUser(admin): AdminUser,
    Json(req): Json<CreateUser>,
) -> ApiResult<(StatusCode, Json<User>)> {
    let username = authn::normalize_username(&req.username)?;
    authn::validate_password(&req.password)?;
    let display_name = authn::clean_name(req.display_name.as_deref(), &username)?;
    let password_hash = authn::hash_password(req.password).await?;
    let user = accounts::create_user(
        &state.db,
        &state.config.vault_dir(),
        NewUser { username, display_name, password_hash },
        false,
    )
    .await
    .map_err(super::auth::create_user_error)?;
    tracing::info!(by = %admin.user.username, username = %user.username, "admin created user");
    Ok((StatusCode::CREATED, Json(user)))
}
