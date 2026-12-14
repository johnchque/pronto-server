//! `/projects`, `/tasks`, `/events`, `/notes`: create, get, update, delete
//! one item. The same for every kind (see `member_endpoints!`).
//!
//! Access rule: you can see and change an item if you're a member of its
//! space. Items in other spaces, or of another kind (`/tasks/{a note's id}`),
//! answer 404.

use std::sync::Arc;

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use uuid::Uuid;

use super::etag::{etag_header, with_etag};
use super::resources::*;
use super::{ErrorBody, Json, Path};
use crate::AppState;
use crate::accounts::{self, SpaceAccess};
use crate::auth::AuthUser;
use crate::content::Item;
use crate::content::patch::ItemPatch;
use crate::error::{ApiError, ApiResult};

/// The item `id` of kind `R`, if the user may access it.
pub(super) async fn accessible<R: Resource>(
    state: &AppState,
    auth: &AuthUser,
    id: Uuid,
    with_body: bool,
) -> ApiResult<Item> {
    let spaces = accounts::list_spaces(&state.db, auth.user.id).await?;
    let item = state.content.get(id, with_body).await?.ok_or_else(ApiError::not_found)?;
    if item.kind != R::KIND || !spaces.iter().any(|s| s.id == item.space_id) {
        return Err(ApiError::not_found());
    }
    Ok(item)
}

/// One resource as JSON, with its `ETag` header.
fn respond<R: Resource>(status: StatusCode, item: Item) -> Response {
    let etag = item.etag.clone();
    with_etag((status, Json(R::build(item))).into_response(), &etag)
}

// ---------- get / create / update / delete, the same for every kind ----------

async fn get_one<R: Resource>(state: &AppState, auth: &AuthUser, id: Uuid, headers: &HeaderMap) -> ApiResult<Response> {
    let item = accessible::<R>(state, auth, id, true).await?;
    if etag_header(headers, header::IF_NONE_MATCH).as_deref() == Some(item.etag.as_str()) {
        return Ok(with_etag(StatusCode::NOT_MODIFIED.into_response(), &item.etag));
    }
    Ok(respond::<R>(StatusCode::OK, item))
}

async fn create_one<R: Resource>(
    state: &AppState,
    auth: &AuthUser,
    space_id: Option<Uuid>,
    patch: ItemPatch,
) -> ApiResult<Response> {
    let spaces = accounts::list_spaces(&state.db, auth.user.id).await?;
    let space = target_space(state, &spaces, space_id, &patch).await?;
    let item = state.content.create(space, R::KIND, patch, Some(auth.user.id)).await?;
    Ok(respond::<R>(StatusCode::CREATED, item))
}

/// Where a new item goes: `space_id` if given (404 if it isn't yours), else
/// its project's space, else your personal space.
pub(super) async fn target_space(
    state: &AppState,
    spaces: &[SpaceAccess],
    space_id: Option<Uuid>,
    patch: &ItemPatch,
) -> ApiResult<Uuid> {
    let space = match (space_id, patch.project_id) {
        (Some(id), _) => spaces.iter().find(|s| s.id == id).ok_or_else(ApiError::not_found)?,
        (None, Some(Some(project_id))) => {
            let project = state.content.get(project_id, false).await?;
            project
                .and_then(|p| spaces.iter().find(|s| s.id == p.space_id))
                .ok_or_else(|| ApiError::bad_request("invalid_project", "No such project in your spaces."))?
        }
        (None, _) => spaces
            .iter()
            .find(|s| s.personal)
            .ok_or_else(|| ApiError::bad_request("space_required", "You have no personal space; pass `space_id`."))?,
    };
    Ok(space.id)
}

async fn update_one<R: Resource>(
    state: &AppState,
    auth: &AuthUser,
    id: Uuid,
    headers: &HeaderMap,
    patch: ItemPatch,
) -> ApiResult<Response> {
    let current = accessible::<R>(state, auth, id, false).await?;
    let spaces = accounts::list_spaces(&state.db, auth.user.id).await?;
    check_move(&spaces, &current, &patch)?;
    let if_match = etag_header(headers, header::IF_MATCH);
    let item = state.content.update(id, patch, if_match.as_deref(), auth.user.id).await?;
    Ok(respond::<R>(StatusCode::OK, item))
}

async fn delete_one<R: Resource>(
    state: &AppState,
    auth: &AuthUser,
    id: Uuid,
    headers: &HeaderMap,
) -> ApiResult<StatusCode> {
    let item = accessible::<R>(state, auth, id, false).await?;
    let spaces = accounts::list_spaces(&state.db, auth.user.id).await?;
    check_delete(&spaces, item.space_id)?;
    state.content.delete(id, etag_header(headers, header::IF_MATCH).as_deref()).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Your role must allow deleting in `space` (contributors can't).
pub(super) fn check_delete(spaces: &[SpaceAccess], space: Uuid) -> ApiResult<()> {
    match spaces.iter().find(|s| s.id == space) {
        Some(s) if s.role.can_delete() => Ok(()),
        Some(_) => Err(ApiError::forbidden(
            "delete_not_allowed",
            "Your role in this space lets you create and edit, not delete or move things out.",
        )),
        None => Err(ApiError::not_found()),
    }
}

/// A change that moves `item` to another space: the target must be one of
/// your spaces (404 otherwise, like anything you can't see), and moving out
/// of the current space needs a role that can delete there.
pub(super) fn check_move(spaces: &[SpaceAccess], item: &Item, patch: &ItemPatch) -> ApiResult<()> {
    let Some(target) = patch.space_id.filter(|t| *t != item.space_id) else { return Ok(()) };
    if !spaces.iter().any(|s| s.id == target) {
        return Err(ApiError::not_found());
    }
    check_delete(spaces, item.space_id)
}

/// The four documented member endpoints of one resource, as thin wrappers
/// around the generic functions above.
macro_rules! member_endpoints {
    (
        $module:ident, $res:ident, $create:ident, $patch:ident,
        tag = $tag:tt, collection = $collection:tt, member = $member:tt,
        ops = ($create_op:tt, $get_op:tt, $update_op:tt, $delete_op:tt)
    ) => {
        pub mod $module {
            use super::*;

            /// Create one. Returns it with its `ETag`.
            #[utoipa::path(post, path = $collection, tag = $tag, operation_id = $create_op,
                security(("token" = [])), request_body = $create,
                responses(
                    (status = 201, body = $res, headers(("ETag" = String))),
                    (status = 400, description = "Invalid request", body = ErrorBody),
                    (status = 401, description = "Missing or invalid token", body = ErrorBody),
                    (status = 404, description = "Space not found", body = ErrorBody),
                ))]
            pub async fn create(
                State(state): State<Arc<AppState>>,
                auth: AuthUser,
                Json(body): Json<$create>,
            ) -> ApiResult<Response> {
                let (space_id, patch) = body.into_parts();
                create_one::<$res>(&state, &auth, space_id, patch).await
            }

            /// Get one, with its body. `If-None-Match` answers 304 when unchanged.
            #[utoipa::path(get, path = $member, tag = $tag, operation_id = $get_op,
                security(("token" = [])),
                params(
                    ("id" = Uuid, Path),
                    ("If-None-Match" = Option<String>, Header, description = "An etag you have; 304 if unchanged."),
                ),
                responses(
                    (status = 200, body = $res, headers(("ETag" = String))),
                    (status = 304, description = "Unchanged since the etag you sent"),
                    (status = 401, description = "Missing or invalid token", body = ErrorBody),
                    (status = 404, description = "Not found", body = ErrorBody),
                ))]
            pub async fn get(
                State(state): State<Arc<AppState>>,
                auth: AuthUser,
                Path(id): Path<Uuid>,
                headers: HeaderMap,
            ) -> ApiResult<Response> {
                get_one::<$res>(&state, &auth, id, &headers).await
            }

            /// Change fields: absent = keep, `null` = clear. Send `If-Match`
            /// with the etag you have to avoid overwriting others' edits.
            #[utoipa::path(patch, path = $member, tag = $tag, operation_id = $update_op,
                security(("token" = [])),
                params(
                    ("id" = Uuid, Path),
                    ("If-Match" = Option<String>, Header, description = "The etag you have; 412 if it changed since."),
                ),
                request_body = $patch,
                responses(
                    (status = 200, body = $res, headers(("ETag" = String))),
                    (status = 400, description = "Invalid request", body = ErrorBody),
                    (status = 401, description = "Missing or invalid token", body = ErrorBody),
                    (status = 404, description = "Not found", body = ErrorBody),
                    (status = 412, description = "Changed since your etag; reload and retry", body = ErrorBody),
                ))]
            pub async fn update(
                State(state): State<Arc<AppState>>,
                auth: AuthUser,
                Path(id): Path<Uuid>,
                headers: HeaderMap,
                Json(patch): Json<$patch>,
            ) -> ApiResult<Response> {
                update_one::<$res>(&state, &auth, id, &headers, patch.into()).await
            }

            /// Delete it, with everything under it (a project's contents,
            /// nested projects included; a task's subtasks). Devices learn
            /// about it on their next sync.
            #[utoipa::path(delete, path = $member, tag = $tag, operation_id = $delete_op,
                security(("token" = [])),
                params(
                    ("id" = Uuid, Path),
                    ("If-Match" = Option<String>, Header, description = "The etag you have; 412 if it changed since."),
                ),
                responses(
                    (status = 204, description = "Deleted"),
                    (status = 401, description = "Missing or invalid token", body = ErrorBody),
                    (status = 404, description = "Not found", body = ErrorBody),
                    (status = 412, description = "Changed since your etag; reload and retry", body = ErrorBody),
                ))]
            pub async fn delete(
                State(state): State<Arc<AppState>>,
                auth: AuthUser,
                Path(id): Path<Uuid>,
                headers: HeaderMap,
            ) -> ApiResult<StatusCode> {
                delete_one::<$res>(&state, &auth, id, &headers).await
            }
        }
    };
}

member_endpoints!(
    projects,
    Project,
    CreateProject,
    ProjectPatch,
    tag = "projects",
    collection = "/projects",
    member = "/projects/{id}",
    ops = ("createProject", "getProject", "updateProject", "deleteProject")
);
member_endpoints!(
    tasks,
    Task,
    CreateTask,
    TaskPatch,
    tag = "tasks",
    collection = "/tasks",
    member = "/tasks/{id}",
    ops = ("createTask", "getTask", "updateTask", "deleteTask")
);
member_endpoints!(
    events,
    Event,
    CreateEvent,
    EventPatch,
    tag = "events",
    collection = "/events",
    member = "/events/{id}",
    ops = ("createEvent", "getEvent", "updateEvent", "deleteEvent")
);
member_endpoints!(
    habits,
    Habit,
    CreateHabit,
    HabitPatch,
    tag = "habits",
    collection = "/habits",
    member = "/habits/{id}",
    ops = ("createHabit", "getHabit", "updateHabit", "deleteHabit")
);
member_endpoints!(
    notes,
    Note,
    CreateNote,
    NotePatch,
    tag = "notes",
    collection = "/notes",
    member = "/notes/{id}",
    ops = ("createNote", "getNote", "updateNote", "deleteNote")
);
