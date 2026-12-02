//! `/items`: projects, tasks, events and notes.
//!
//! Access rule: you can see and change an item if you're a member of its
//! space. Items in other spaces answer 404, as if they didn't exist.

use std::sync::Arc;

use axum::extract::State;
use axum::http::StatusCode;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use uuid::Uuid;

use pronto_vault::{Kind, Priority, Status};

use super::ErrorBody;
use super::{Json, Path, Query};
use crate::AppState;
use crate::accounts::{self, SpaceAccess};
use crate::auth::AuthUser;
use crate::content::index::Filter;
use crate::content::patch::ItemPatch;
use crate::content::{ContentError, Item};
use crate::error::{ApiError, ApiResult};

#[derive(Serialize, utoipa::ToSchema)]
pub struct ItemView {
    #[serde(flatten)]
    item: Item,
    space_id: String,
    /// Only in single-item responses; lists leave it out to stay small.
    #[serde(skip_serializing_if = "Option::is_none")]
    body: Option<String>,
}

/// Request body of `POST /items`: `kind`, optionally `space_id`, and any item
/// fields. `title` is required; events also need `start`.
#[derive(Deserialize, utoipa::ToSchema)]
#[allow(dead_code)] // Documents the body; parsed field by field in `create`.
pub struct CreateItem {
    kind: Kind,
    /// Defaults to the project's space, else your personal space.
    space_id: Option<String>,
    #[serde(flatten)]
    fields: ItemPatch,
}

#[derive(Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ListQuery {
    space_id: Option<String>,
    /// A project id, or `none` for items without a project.
    project_id: Option<String>,
    kind: Option<Kind>,
    status: Option<Status>,
    priority: Option<Priority>,
    tag: Option<String>,
    /// Direct subtasks of this task.
    parent_id: Option<Uuid>,
}

/// `GET /api/v1/items`
#[utoipa::path(get, path = "/items", tag = "items", operation_id = "listItems", security(("token" = [])), params(ListQuery), responses((status = 200, description = "Items, without bodies", body = Vec<ItemView>), (status = 400, description = "Invalid request", body = ErrorBody), (status = 401, description = "Missing or invalid token", body = ErrorBody), (status = 404, description = "Not found", body = ErrorBody)))]
pub async fn list(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Query(q): Query<ListQuery>,
) -> ApiResult<Json<Vec<ItemView>>> {
    let (spaces, folders) = scoped_spaces(&state, &auth, q.space_id.as_deref()).await?;
    let project = match q.project_id.as_deref() {
        None => None,
        Some("none") => Some(None),
        Some(id) => Some(Some(
            id.parse::<Uuid>()
                .map_err(|_| ApiError::bad_request("invalid_query", "`project_id` must be a project id or `none`."))?,
        )),
    };
    let tag = q.tag.map(|t| t.trim().trim_start_matches('#').to_owned());
    let filter = Filter {
        spaces: folders,
        project,
        kind: q.kind,
        status: q.status,
        priority: q.priority,
        tag,
        parent: q.parent_id,
    };
    let items = state.content.list(&filter).await?;
    Ok(Json(views(items, &spaces)))
}

/// `GET /api/v1/items/{id}`: includes the body.
#[utoipa::path(get, path = "/items/{id}", tag = "items", operation_id = "getItem", security(("token" = [])), params(("id" = Uuid, Path)), responses((status = 200, body = ItemView), (status = 401, description = "Missing or invalid token", body = ErrorBody), (status = 404, description = "Not found", body = ErrorBody)))]
pub async fn get(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<ItemView>> {
    let (item, spaces) = accessible(&state, &auth, id).await?;
    let body = state.content.body(id).await?;
    Ok(Json(view(item, &spaces, Some(body)).ok_or_else(ApiError::not_found)?))
}

/// `POST /api/v1/items`: `{kind, title, space_id?, project_id?, …fields}`.
///
/// Without `space_id`, the item goes to the project's space, or else to
/// your personal space.
#[utoipa::path(post, path = "/items", tag = "items", operation_id = "createItem", security(("token" = [])), request_body = CreateItem, responses((status = 201, body = ItemView), (status = 400, description = "Invalid request", body = ErrorBody), (status = 401, description = "Missing or invalid token", body = ErrorBody), (status = 404, description = "Not found", body = ErrorBody)))]
pub async fn create(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Json(mut body): Json<Map<String, Value>>,
) -> ApiResult<(StatusCode, Json<ItemView>)> {
    let kind: Kind = match body.remove("kind") {
        Some(v) => {
            serde_json::from_value(v).map_err(|e| ApiError::bad_request("invalid_body", format!("kind: {e}")))?
        }
        None => return Err(ApiError::bad_request("invalid_body", "`kind` is required: project, task, event or note.")),
    };
    let space_id = match body.remove("space_id") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(s),
        Some(_) => return Err(ApiError::bad_request("invalid_body", "`space_id` must be a string.")),
    };
    let patch: ItemPatch = serde_json::from_value(Value::Object(body))
        .map_err(|e| ApiError::bad_request("invalid_body", e.to_string()))?;

    let spaces = accounts::list_spaces(&state.db, &auth.user.id).await?;
    let space = match (&space_id, patch.project_id) {
        (Some(id), _) => spaces.iter().find(|s| &s.id == id).ok_or_else(ApiError::not_found)?,
        (None, Some(Some(project_id))) => {
            let project = state.content.get(project_id).await?;
            project
                .and_then(|p| spaces.iter().find(|s| s.folder == p.space))
                .ok_or_else(|| ApiError::bad_request("invalid_project", "No such project in your spaces."))?
        }
        (None, _) => spaces
            .iter()
            .find(|s| s.personal)
            .ok_or_else(|| ApiError::bad_request("space_required", "You have no personal space; pass `space_id`."))?,
    };

    let (item, body) = state.content.create(&space.folder, kind, patch).await?;
    let view = view(item, &spaces, Some(body)).ok_or_else(ApiError::not_found)?;
    Ok((StatusCode::CREATED, Json(view)))
}

/// `PATCH /api/v1/items/{id}`: absent fields are kept, `null` clears.
#[utoipa::path(patch, path = "/items/{id}", tag = "items", operation_id = "updateItem", security(("token" = [])), params(("id" = Uuid, Path)), request_body = ItemPatch, responses((status = 200, body = ItemView), (status = 400, description = "Invalid request", body = ErrorBody), (status = 401, description = "Missing or invalid token", body = ErrorBody), (status = 404, description = "Not found", body = ErrorBody), (status = 409, description = "The file can't be parsed any more; it was left untouched", body = ErrorBody)))]
pub async fn update(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(id): Path<Uuid>,
    Json(patch): Json<ItemPatch>,
) -> ApiResult<Json<ItemView>> {
    let (_, spaces) = accessible(&state, &auth, id).await?;
    let (item, body) = state.content.update(id, patch).await?;
    Ok(Json(view(item, &spaces, Some(body)).ok_or_else(ApiError::not_found)?))
}

/// `DELETE /api/v1/items/{id}`: moves the file (or a project's folder, with
/// everything in it) to the space's `.trash/`.
#[utoipa::path(delete, path = "/items/{id}", tag = "items", operation_id = "deleteItem", security(("token" = [])), params(("id" = Uuid, Path)), responses((status = 204, description = "Moved to the space's .trash/"), (status = 401, description = "Missing or invalid token", body = ErrorBody), (status = 404, description = "Not found", body = ErrorBody)))]
pub async fn delete(State(state): State<Arc<AppState>>, auth: AuthUser, Path(id): Path<Uuid>) -> ApiResult<StatusCode> {
    accessible(&state, &auth, id).await?;
    state.content.delete(id).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// The item, if the user may access it, plus their spaces.
async fn accessible(state: &AppState, auth: &AuthUser, id: Uuid) -> ApiResult<(Item, Vec<SpaceAccess>)> {
    let spaces = accounts::list_spaces(&state.db, &auth.user.id).await?;
    let item = state.content.get(id).await?.ok_or_else(ApiError::not_found)?;
    if !spaces.iter().any(|s| s.folder == item.space) {
        return Err(ApiError::not_found());
    }
    Ok((item, spaces))
}

/// The user's spaces, and the folders to look in: all of them, or just
/// `space_id` (404 if it isn't theirs).
pub(super) async fn scoped_spaces(
    state: &AppState,
    auth: &AuthUser,
    space_id: Option<&str>,
) -> ApiResult<(Vec<SpaceAccess>, Vec<String>)> {
    let spaces = accounts::list_spaces(&state.db, &auth.user.id).await?;
    let folders = match space_id {
        Some(id) => vec![spaces.iter().find(|s| s.id == id).ok_or_else(ApiError::not_found)?.folder.clone()],
        None => spaces.iter().map(|s| s.folder.clone()).collect(),
    };
    Ok((spaces, folders))
}

pub(super) fn view(item: Item, spaces: &[SpaceAccess], body: Option<String>) -> Option<ItemView> {
    let space_id = spaces.iter().find(|s| s.folder == item.space)?.id.clone();
    Some(ItemView { item, space_id, body })
}

/// List views (no bodies), dropping anything outside the user's spaces.
pub(super) fn views(items: Vec<Item>, spaces: &[SpaceAccess]) -> Vec<ItemView> {
    items.into_iter().filter_map(|item| view(item, spaces, None)).collect()
}

impl From<ContentError> for ApiError {
    fn from(e: ContentError) -> Self {
        match e {
            ContentError::NotFound => ApiError::not_found(),
            ContentError::Invalid { code, message } => ApiError::bad_request(code, message),
            ContentError::Unreadable(detail) => ApiError::conflict(
                "file_unreadable",
                format!("The file can't be read any more, so it was left untouched. Fix it in the vault: {detail}"),
            ),
            ContentError::Internal(e) => e.into(),
        }
    }
}
