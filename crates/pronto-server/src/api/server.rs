use std::sync::Arc;

use axum::extract::State;
use serde::Serialize;

use super::Json;
use crate::AppState;
use crate::accounts;
use crate::config::SignupMode;
use crate::error::ApiResult;

#[derive(Serialize, utoipa::ToSchema)]
pub struct ServerInfo {
    name: &'static str,
    version: &'static str,
    api: u32,
    /// Who may sign up. `closed`: only the very first account (which becomes
    /// the admin); after that the admin creates accounts. `open`: anyone.
    signup: SignupMode,
    /// No account exists yet. Signup is then allowed even when `signup` is
    /// `closed`: offer to create the first (admin) account.
    setup_required: bool,
}

/// `GET /api/v1/server` (public). Lets a client confirm it's talking to a
/// Pronto server and decide what to show before login.
#[utoipa::path(get, path = "/server", tag = "server", operation_id = "getServerInfo", responses((status = 200, body = ServerInfo)))]
pub async fn info(State(state): State<Arc<AppState>>) -> ApiResult<Json<ServerInfo>> {
    Ok(Json(ServerInfo {
        name: "pronto",
        version: env!("CARGO_PKG_VERSION"),
        api: 1,
        signup: state.config.signup,
        setup_required: accounts::user_count(&state.db).await? == 0,
    }))
}
