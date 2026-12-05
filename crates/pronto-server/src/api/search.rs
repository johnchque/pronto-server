//! `/search`: full-text search across all kinds.

use std::sync::Arc;

use axum::extract::State;
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

use super::lists::scoped_spaces;
use super::resources::*;
use super::{ErrorBody, Json, Query};
use crate::AppState;
use crate::auth::AuthUser;
use crate::content::store::Filter;
use crate::error::{ApiError, ApiResult};
use crate::model::{Kind, Status};

// ---------- search ----------

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct SearchQuery {
    /// What to look for. Every word must match; the last may be a prefix.
    q: String,
    space_id: Option<String>,
    project_id: Option<Uuid>,
    kind: Option<Kind>,
    status: Option<Status>,
    /// 1–200; default 50.
    limit: Option<u32>,
}

#[derive(Serialize, ToSchema)]
pub struct SearchHit {
    pub item: AnyItem,
    /// Part of the body around the match; matches wrapped in `<mark>…</mark>`.
    pub snippet: String,
}

/// Full-text search over titles, bodies and tags, best matches first.
/// Accents are ignored.
#[utoipa::path(get, path = "/search", tag = "search", operation_id = "search",
    security(("token" = [])), params(SearchQuery),
    responses(
        (status = 200, body = Vec<SearchHit>),
        (status = 400, description = "Invalid request", body = ErrorBody),
        (status = 401, description = "Missing or invalid token", body = ErrorBody),
    ))]
pub async fn search(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Query(q): Query<SearchQuery>,
) -> ApiResult<Json<Vec<SearchHit>>> {
    let limit = q.limit.unwrap_or(50);
    if !(1..=200).contains(&limit) {
        return Err(ApiError::bad_request("invalid_query", "`limit` must be between 1 and 200."));
    }
    let spaces = scoped_spaces(&state, &auth, q.space_id.as_deref()).await?;
    let filter =
        Filter { spaces, project: q.project_id.map(Some), kind: q.kind, status: q.status, ..Filter::default() };
    let hits = state.content.search(&q.q, &filter, limit).await?;
    Ok(Json(hits.into_iter().map(|h| SearchHit { item: AnyItem::build(h.item), snippet: h.snippet }).collect()))
}
