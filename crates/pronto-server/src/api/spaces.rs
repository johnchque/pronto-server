//! `/spaces`: shared spaces and their members.
//!
//! A shared space (e.g. "Home") holds projects and items that several people
//! see and edit. Personal spaces are always private: you share by moving a
//! project into a shared space. Roles: `owner` (everything, plus members and
//! the space itself), `editor` (create, edit, delete), `contributor`
//! (create and edit; not delete, nor move things out).
//!
//! Spaces you're not in answer 404, like items.

use std::sync::Arc;

use axum::extract::State;
use axum::http::StatusCode;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use super::{ErrorBody, Json, Path};
use crate::AppState;
use crate::accounts::{self, Member, MembershipError, Role, SpaceAccess};
use crate::auth::{self as authn, AuthUser};
use crate::error::{ApiError, ApiResult};

#[derive(Serialize, ToSchema)]
pub struct SpaceView {
    pub id: Uuid,
    pub name: String,
    /// Your personal space: always private.
    pub personal: bool,
    /// Your role here.
    pub role: Role,
    /// Everyone in the space, owners first.
    pub members: Vec<Member>,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateSpace {
    /// E.g. "Home". 1–100 characters.
    pub name: String,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateSpace {
    pub name: String,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct AddMember {
    /// The account to add (it must exist).
    pub username: String,
    pub role: Role,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateMember {
    pub role: Role,
}

/// The space `id` as you see it; 404 if you're not in it.
async fn yours(state: &AppState, auth: &AuthUser, id: Uuid) -> ApiResult<SpaceAccess> {
    let spaces = accounts::list_spaces(&state.db, auth.user.id).await?;
    spaces.into_iter().find(|s| s.id == id).ok_or_else(ApiError::not_found)
}

/// Yours, and you're an owner.
async fn owned(state: &AppState, auth: &AuthUser, id: Uuid) -> ApiResult<SpaceAccess> {
    let space = yours(state, auth, id).await?;
    if space.role != Role::Owner {
        return Err(ApiError::forbidden("owner_only", "Only an owner of this space can do this."));
    }
    Ok(space)
}

/// Shared spaces only: personal spaces never get members.
fn shared(space: &SpaceAccess) -> ApiResult<()> {
    if space.personal {
        return Err(ApiError::bad_request(
            "personal_space",
            "Your personal space is always private. Create a shared space and move projects into it.",
        ));
    }
    Ok(())
}

async fn view(state: &AppState, space: SpaceAccess) -> ApiResult<SpaceView> {
    let members = accounts::members(&state.db, space.id).await?;
    Ok(SpaceView { id: space.id, name: space.name, personal: space.personal, role: space.role, members })
}

fn membership_error(e: MembershipError) -> ApiError {
    match e {
        MembershipError::UnknownUser => ApiError::bad_request("unknown_user", "There's no account with that username."),
        MembershipError::AlreadyMember => ApiError::conflict("already_member", "That person is already in this space."),
        MembershipError::NotMember => ApiError::not_found(),
        MembershipError::LastOwner => ApiError::conflict(
            "last_owner",
            "A space needs an owner. Make someone else owner first, or delete the space.",
        ),
        MembershipError::Other(e) => e.into(),
    }
}

/// `POST /api/v1/spaces`: create a shared space; you're its owner.
#[utoipa::path(post, path = "/spaces", tag = "spaces", operation_id = "createSpace", security(("token" = [])),
    request_body = CreateSpace,
    responses(
        (status = 201, body = SpaceView),
        (status = 400, description = "Invalid request", body = ErrorBody),
        (status = 401, description = "Missing or invalid token", body = ErrorBody),
    ))]
pub async fn create(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Json(req): Json<CreateSpace>,
) -> ApiResult<(StatusCode, Json<SpaceView>)> {
    let name = authn::clean_name(Some(&req.name), "")?;
    if name.is_empty() {
        return Err(ApiError::bad_request("name_required", "A space needs a name."));
    }
    let space = accounts::create_space(&state.db, auth.user.id, &name).await?;
    state.content.spaces_changed(auth.user.id);
    Ok((StatusCode::CREATED, Json(view(&state, space).await?)))
}

/// `GET /api/v1/spaces/{id}`: a space and its members.
#[utoipa::path(get, path = "/spaces/{id}", tag = "spaces", operation_id = "getSpace", security(("token" = [])),
    params(("id" = Uuid, Path)),
    responses(
        (status = 200, body = SpaceView),
        (status = 401, description = "Missing or invalid token", body = ErrorBody),
        (status = 404, description = "Not found", body = ErrorBody),
    ))]
pub async fn get(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<SpaceView>> {
    let space = yours(&state, &auth, id).await?;
    Ok(Json(view(&state, space).await?))
}

/// `PATCH /api/v1/spaces/{id}`: rename (owners).
#[utoipa::path(patch, path = "/spaces/{id}", tag = "spaces", operation_id = "updateSpace", security(("token" = [])),
    params(("id" = Uuid, Path)), request_body = UpdateSpace,
    responses(
        (status = 200, body = SpaceView),
        (status = 400, description = "Invalid request", body = ErrorBody),
        (status = 401, description = "Missing or invalid token", body = ErrorBody),
        (status = 403, description = "`owner_only`", body = ErrorBody),
        (status = 404, description = "Not found", body = ErrorBody),
    ))]
pub async fn update(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(id): Path<Uuid>,
    Json(req): Json<UpdateSpace>,
) -> ApiResult<Json<SpaceView>> {
    let mut space = owned(&state, &auth, id).await?;
    let name = authn::clean_name(Some(&req.name), "")?;
    if name.is_empty() {
        return Err(ApiError::bad_request("name_required", "A space needs a name."));
    }
    accounts::rename_space(&state.db, id, &name).await?;
    space.name = name;
    Ok(Json(view(&state, space).await?))
}

/// `DELETE /api/v1/spaces/{id}`: delete a shared space with everything in it
/// (owners). Every member's devices remove it on their next sync.
#[utoipa::path(delete, path = "/spaces/{id}", tag = "spaces", operation_id = "deleteSpace", security(("token" = [])),
    params(("id" = Uuid, Path)),
    responses(
        (status = 204, description = "Deleted, with everything in it"),
        (status = 400, description = "`personal_space`", body = ErrorBody),
        (status = 401, description = "Missing or invalid token", body = ErrorBody),
        (status = 403, description = "`owner_only`", body = ErrorBody),
        (status = 404, description = "Not found", body = ErrorBody),
    ))]
pub async fn delete(State(state): State<Arc<AppState>>, auth: AuthUser, Path(id): Path<Uuid>) -> ApiResult<StatusCode> {
    let space = owned(&state, &auth, id).await?;
    shared(&space)?;
    let members = accounts::members(&state.db, id).await?;
    state.content.delete_space_contents(id).await?;
    accounts::delete_space(&state.db, id).await?;
    for m in members {
        state.content.spaces_changed(m.user_id);
    }
    tracing::info!(space = %id, by = %auth.user.username, "shared space deleted");
    Ok(StatusCode::NO_CONTENT)
}

/// `POST /api/v1/spaces/{id}/members`: add someone by username (owners).
#[utoipa::path(post, path = "/spaces/{id}/members", tag = "spaces", operation_id = "addMember", security(("token" = [])),
    params(("id" = Uuid, Path)), request_body = AddMember,
    responses(
        (status = 201, body = Member),
        (status = 400, description = "`unknown_user`, `personal_space`", body = ErrorBody),
        (status = 401, description = "Missing or invalid token", body = ErrorBody),
        (status = 403, description = "`owner_only`", body = ErrorBody),
        (status = 404, description = "Not found", body = ErrorBody),
        (status = 409, description = "`already_member`", body = ErrorBody),
    ))]
pub async fn add_member(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path(id): Path<Uuid>,
    Json(req): Json<AddMember>,
) -> ApiResult<(StatusCode, Json<Member>)> {
    let space = owned(&state, &auth, id).await?;
    shared(&space)?;
    let username = req.username.trim().to_lowercase();
    let member = accounts::add_member(&state.db, id, &username, req.role).await.map_err(membership_error)?;
    state.content.spaces_changed(member.user_id);
    Ok((StatusCode::CREATED, Json(member)))
}

/// `PATCH /api/v1/spaces/{id}/members/{user_id}`: change someone's role
/// (owners). A space always keeps an owner.
#[utoipa::path(patch, path = "/spaces/{id}/members/{user_id}", tag = "spaces", operation_id = "updateMember",
    security(("token" = [])),
    params(("id" = Uuid, Path), ("user_id" = Uuid, Path)), request_body = UpdateMember,
    responses(
        (status = 204, description = "Role changed"),
        (status = 401, description = "Missing or invalid token", body = ErrorBody),
        (status = 403, description = "`owner_only`", body = ErrorBody),
        (status = 404, description = "Not found", body = ErrorBody),
        (status = 409, description = "`last_owner`", body = ErrorBody),
    ))]
pub async fn update_member(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path((id, user_id)): Path<(Uuid, Uuid)>,
    Json(req): Json<UpdateMember>,
) -> ApiResult<StatusCode> {
    let space = owned(&state, &auth, id).await?;
    shared(&space)?;
    accounts::set_member(&state.db, id, user_id, Some(req.role)).await.map_err(membership_error)?;
    state.content.spaces_changed(user_id);
    Ok(StatusCode::NO_CONTENT)
}

/// `DELETE /api/v1/spaces/{id}/members/{user_id}`: remove someone (owners),
/// or leave (your own id). Their devices drop the space on their next sync.
#[utoipa::path(delete, path = "/spaces/{id}/members/{user_id}", tag = "spaces", operation_id = "removeMember",
    security(("token" = [])),
    params(("id" = Uuid, Path), ("user_id" = Uuid, Path)),
    responses(
        (status = 204, description = "Removed (or left)"),
        (status = 400, description = "`personal_space`", body = ErrorBody),
        (status = 401, description = "Missing or invalid token", body = ErrorBody),
        (status = 403, description = "`owner_only`", body = ErrorBody),
        (status = 404, description = "Not found", body = ErrorBody),
        (status = 409, description = "`last_owner`", body = ErrorBody),
    ))]
pub async fn remove_member(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Path((id, user_id)): Path<(Uuid, Uuid)>,
) -> ApiResult<StatusCode> {
    let space =
        if user_id == auth.user.id { yours(&state, &auth, id).await? } else { owned(&state, &auth, id).await? };
    shared(&space)?;
    accounts::set_member(&state.db, id, user_id, None).await.map_err(membership_error)?;
    state.content.spaces_changed(user_id);
    Ok(StatusCode::NO_CONTENT)
}
