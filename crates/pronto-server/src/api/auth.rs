//! Signup, login, logout.

use std::sync::Arc;

use axum::extract::State;
use axum::http::StatusCode;
use serde::{Deserialize, Serialize};

use super::ErrorBody;
use super::Json;
use crate::AppState;
use crate::accounts::{self, CreateUserError, Device, NewUser, User};
use crate::auth::{self as authn, AuthUser};
use crate::config::SignupMode;
use crate::error::{ApiError, ApiResult};

#[derive(Deserialize, utoipa::ToSchema)]
pub struct SignupRequest {
    username: String,
    password: String,
    display_name: Option<String>,
    device_name: Option<String>,
}

#[derive(Deserialize, utoipa::ToSchema)]
pub struct LoginRequest {
    username: String,
    password: String,
    device_name: Option<String>,
}

/// Returned by signup and login. The token is only ever shown here.
#[derive(Serialize, utoipa::ToSchema)]
pub struct Session {
    token: String,
    device: Device,
    user: User,
}

const DEFAULT_DEVICE_NAME: &str = "Unnamed device";

/// `POST /api/v1/auth/signup`. With `PRONTO_SIGNUP=closed` (default) only
/// works while the server has no users; that first user becomes admin.
#[utoipa::path(post, path = "/auth/signup", tag = "auth", operation_id = "signup", request_body = SignupRequest, responses((status = 201, description = "Account created and logged in", body = Session), (status = 400, description = "Invalid request", body = ErrorBody), (status = 403, description = "Not allowed", body = ErrorBody), (status = 409, description = "Conflict", body = ErrorBody)))]
pub async fn signup(
    State(state): State<Arc<AppState>>,
    Json(req): Json<SignupRequest>,
) -> ApiResult<(StatusCode, Json<Session>)> {
    let username = authn::normalize_username(&req.username)?;
    authn::validate_password(&req.password)?;
    let display_name = authn::clean_name(req.display_name.as_deref(), &username)?;
    let device_name = authn::clean_name(req.device_name.as_deref(), DEFAULT_DEVICE_NAME)?;

    let only_if_first = state.config.signup == SignupMode::Closed;
    if only_if_first && accounts::user_count(&state.db).await? > 0 {
        // Fast path; `create_user` re-checks atomically.
        return Err(signup_closed());
    }
    let password_hash = authn::hash_password(req.password).await?;
    let user = accounts::create_user(
        &state.db,
        &state.config.vault_dir(),
        NewUser { username, display_name, password_hash },
        only_if_first,
    )
    .await
    .map_err(create_user_error)?;

    let (device, token) = accounts::create_device(&state.db, &user.id, &device_name).await?;
    tracing::info!(username = %user.username, admin = user.is_admin, "user signed up");
    Ok((StatusCode::CREATED, Json(Session { token, device, user })))
}

/// `POST /api/v1/auth/login`
#[utoipa::path(post, path = "/auth/login", tag = "auth", operation_id = "login", request_body = LoginRequest, responses((status = 200, body = Session), (status = 400, description = "Invalid request", body = ErrorBody), (status = 401, description = "Wrong username or password", body = ErrorBody), (status = 429, description = "Too many failed attempts; see Retry-After", body = ErrorBody)))]
pub async fn login(State(state): State<Arc<AppState>>, Json(req): Json<LoginRequest>) -> ApiResult<Json<Session>> {
    // Normalize for lookup, but don't reveal validation rules on login.
    let username = req.username.trim().to_lowercase();
    let device_name = authn::clean_name(req.device_name.as_deref(), DEFAULT_DEVICE_NAME)?;

    state.login_limiter.check(&username).map_err(ApiError::too_many_requests)?;
    let user = accounts::find_user_by_username(&state.db, &username).await?;
    let ok = authn::verify_password(req.password, user.as_ref().map(|u| u.password_hash.clone())).await?;
    let Some(user) = user.filter(|_| ok) else {
        state.login_limiter.record_failure(&username);
        return Err(ApiError::new(StatusCode::UNAUTHORIZED, "invalid_credentials", "Wrong username or password."));
    };
    state.login_limiter.record_success(&username);

    let (device, token) = accounts::create_device(&state.db, &user.id, &device_name).await?;
    Ok(Json(Session { token, device, user }))
}

/// `POST /api/v1/auth/logout`: revokes the token used for this request.
#[utoipa::path(post, path = "/auth/logout", tag = "auth", operation_id = "logout", security(("token" = [])), responses((status = 204, description = "Token revoked"), (status = 401, description = "Missing or invalid token", body = ErrorBody)))]
pub async fn logout(State(state): State<Arc<AppState>>, auth: AuthUser) -> ApiResult<StatusCode> {
    accounts::delete_device(&state.db, &auth.user.id, &auth.device_id).await?;
    Ok(StatusCode::NO_CONTENT)
}

fn signup_closed() -> ApiError {
    ApiError::forbidden("signup_closed", "Signup is closed on this server. Ask the admin for an account.")
}

pub(super) fn create_user_error(e: CreateUserError) -> ApiError {
    match e {
        CreateUserError::UsernameTaken => ApiError::conflict("username_taken", "That username is taken."),
        CreateUserError::NotFirstUser => signup_closed(),
        CreateUserError::Other(e) => e.into(),
    }
}
