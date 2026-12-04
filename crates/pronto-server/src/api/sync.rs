//! `/sync`: keeping offline-first devices up to date.
//!
//! A device keeps a full local copy. It **pulls** changes since its cursor,
//! **pushes** the edits it made (possibly offline) as numbered mutations, and
//! listens on **`/sync/events`** to know when to pull. See `content::sync` for
//! the merge rules.

use std::collections::HashMap;
use std::convert::Infallible;
use std::sync::Arc;

use axum::extract::State;
use axum::response::sse::{Event, KeepAlive, Sse};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use futures_util::stream::{self, Stream};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use tokio::sync::broadcast::error::RecvError;
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

use pronto_vault::Kind;

use super::resources::*;
use super::{ErrorBody, Json, Query};
use crate::AppState;
use crate::accounts::{self, SpaceAccess};
use crate::auth::AuthUser;
use crate::content::hlc::Hlc;
use crate::content::patch::ItemPatch;
use crate::content::sync::{Mutation, Op, Status};
use crate::error::{ApiError, ApiResult};

const DEFAULT_PULL_LIMIT: u32 = 500;
const MAX_PULL_LIMIT: u32 = 2000;
const MAX_PUSH: usize = 500;

// ---------- cursors ----------

/// Where a device is in the change log. Opaque to devices. It also records
/// the index epoch and which spaces the user had, so a rebuilt index or a
/// newly shared space makes the next pull a full one.
struct Cursor {
    epoch: String,
    seq: i64,
    spaces: String,
}

impl Cursor {
    fn encode(&self) -> String {
        URL_SAFE_NO_PAD.encode(format!("1:{}:{}:{}", self.epoch, self.seq, self.spaces))
    }

    fn decode(s: &str) -> Option<Cursor> {
        let text = String::from_utf8(URL_SAFE_NO_PAD.decode(s).ok()?).ok()?;
        let mut parts = text.split(':');
        (parts.next()? == "1").then_some(())?;
        let epoch = parts.next()?.to_owned();
        let seq = parts.next()?.parse().ok()?;
        let spaces = parts.next()?.to_owned();
        Some(Cursor { epoch, seq, spaces })
    }
}

/// A short fingerprint of the set of spaces a user can see.
fn spaces_fingerprint(folders: &[String]) -> String {
    let mut sorted = folders.to_vec();
    sorted.sort();
    let digest = Sha256::digest(sorted.join("\n").as_bytes());
    digest[..6].iter().map(|b| format!("{b:02x}")).collect()
}

async fn user_spaces(state: &AppState, auth: &AuthUser) -> ApiResult<(Vec<SpaceAccess>, Vec<String>)> {
    let spaces = accounts::list_spaces(&state.db, auth.user.id).await?;
    let folders = spaces.iter().map(|s| s.folder.clone()).collect();
    Ok((spaces, folders))
}

// ---------- pull ----------

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct PullQuery {
    /// From your last pull. Leave out for a full sync.
    cursor: Option<String>,
    /// 1–2000; default 500. If `has_more`, pull again right away.
    limit: Option<u32>,
}

#[derive(Serialize, ToSchema)]
pub struct Deleted {
    pub id: Uuid,
    pub kind: Kind,
}

#[derive(Serialize, ToSchema)]
pub struct Pull {
    /// True when this is a full sync: replace everything you have with what
    /// follows (more pages may come while `has_more`).
    pub reset: bool,
    /// Items created or changed, in their current state, with bodies.
    pub changed: Vec<AnyItem>,
    /// Items deleted since your cursor.
    pub deleted: Vec<Deleted>,
    /// Pass back as `cursor` next time.
    pub cursor: String,
    /// More changes are waiting: pull again with the new cursor.
    pub has_more: bool,
    /// The highest mutation id the server has applied from this device.
    /// Mutations up to here can be dropped from your outbox.
    pub last_mutation_id: i64,
    /// The server's clock. Move your clock past it, and send it as `seen`
    /// with the edits you make from now on.
    pub clock: Hlc,
}

/// Changes since your cursor (a full sync without one).
#[utoipa::path(get, path = "/sync", tag = "sync", operation_id = "pull",
    security(("token" = [])), params(PullQuery),
    responses(
        (status = 200, body = Pull),
        (status = 400, description = "Invalid cursor or limit", body = ErrorBody),
        (status = 401, description = "Missing or invalid token", body = ErrorBody),
    ))]
pub async fn pull(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Query(q): Query<PullQuery>,
) -> ApiResult<Json<Pull>> {
    let limit = q.limit.unwrap_or(DEFAULT_PULL_LIMIT);
    if !(1..=MAX_PULL_LIMIT).contains(&limit) {
        return Err(ApiError::bad_request("invalid_query", format!("`limit` must be between 1 and {MAX_PULL_LIMIT}.")));
    }
    let (spaces, folders) = user_spaces(&state, &auth).await?;
    let fingerprint = spaces_fingerprint(&folders);
    let epoch = state.content.epoch().to_owned();
    let max_seq = state.content.max_seq().await?;

    let after = match q.cursor.as_deref() {
        None => None,
        Some(raw) => {
            let c = Cursor::decode(raw)
                .ok_or_else(|| ApiError::bad_request("invalid_cursor", "This cursor isn't valid."))?;
            // Another index, other spaces, or a cursor "from the future"
            // (the index lost its last writes): start over.
            (c.epoch == epoch && c.spaces == fingerprint && c.seq <= max_seq).then_some(c.seq)
        }
    };
    let reset = after.is_none();

    let changes = state.content.changes_since(after.unwrap_or(0), &folders, limit + 1).await?;
    let has_more = changes.len() > limit as usize;
    let page = &changes[..changes.len().min(limit as usize)];
    let last_seq = page.last().map_or(after.unwrap_or(0), |(c, _)| c.seq);

    let space_ids: HashMap<&str, String> = spaces.iter().map(|s| (s.folder.as_str(), s.id.to_string())).collect();
    let mut changed = Vec::new();
    let mut deleted = Vec::new();
    for (change, item) in page {
        match item {
            Some(item) => {
                if let Some(space_id) = space_ids.get(item.space.as_str()) {
                    changed.push(AnyItem::build(item.clone(), space_id.clone()));
                }
            }
            // On a full sync the device starts empty: tombstones are noise.
            None if !reset => deleted.push(Deleted { id: change.item_id, kind: change.kind }),
            None => {}
        }
    }

    Ok(Json(Pull {
        reset,
        changed,
        deleted,
        cursor: Cursor { epoch, seq: last_seq, spaces: fingerprint }.encode(),
        has_more,
        last_mutation_id: state.content.last_mutation_id(auth.device_id).await?,
        clock: state.content.now(),
    }))
}

// ---------- push ----------

#[derive(Debug, Clone, Copy, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum MutationOp {
    Create,
    Update,
    Delete,
}

/// One edit made on the device.
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PushMutation {
    /// Increasing per device (1, 2, 3…). Mutations at or below the server's
    /// `last_mutation_id` are skipped as already applied.
    pub id: i64,
    pub op: MutationOp,
    pub kind: Kind,
    /// Generated on the device for creates (UUIDv7).
    pub item_id: Uuid,
    /// When the edit was made.
    pub at: Hlc,
    /// The server `clock` from your last pull when you made the edit.
    pub seen: Option<Hlc>,
    /// Create only; defaults to the project's space, else your personal space.
    pub space_id: Option<String>,
    /// The fields, as in the kind's create body (`CreateTask`, …) or update
    /// body (`TaskPatch`, …). Not used for deletes.
    #[schema(value_type = Option<Object>)]
    pub fields: Option<Map<String, Value>>,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PushRequest {
    /// In order. At most 500 per request.
    pub mutations: Vec<PushMutation>,
}

#[derive(Debug, Clone, Copy, Serialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum MutationStatus {
    /// Every field was written.
    Applied,
    /// Some fields had newer edits on the server and were skipped (`ignored`).
    Partial,
    /// Every field had a newer edit; nothing was written.
    Superseded,
    /// The item was deleted; nothing was written.
    Deleted,
    /// Already applied earlier (a retried push).
    Duplicate,
    /// Invalid (see `error`). Skipped, so later mutations still apply.
    Rejected,
}

#[derive(Serialize, ToSchema)]
pub struct MutationResult {
    pub id: i64,
    pub status: MutationStatus,
    /// Fields skipped because a newer edit exists.
    pub ignored: Vec<String>,
    /// A note created to keep text that would otherwise be overwritten.
    pub conflict_copy_id: Option<Uuid>,
    pub error: Option<super::super::error::ErrorDetail>,
}

#[derive(Serialize, ToSchema)]
pub struct PushResponse {
    pub results: Vec<MutationResult>,
    pub last_mutation_id: i64,
    /// The server's clock; move your clock past it.
    pub clock: Hlc,
}

/// Apply edits made on this device. Merges per field, latest edit wins; see
/// the result of each mutation. Pull afterwards to get the merged state.
#[utoipa::path(post, path = "/sync", tag = "sync", operation_id = "push",
    security(("token" = [])), request_body = PushRequest,
    responses(
        (status = 200, body = PushResponse),
        (status = 400, description = "Invalid request", body = ErrorBody),
        (status = 401, description = "Missing or invalid token", body = ErrorBody),
    ))]
pub async fn push(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Json(req): Json<PushRequest>,
) -> ApiResult<Json<PushResponse>> {
    if req.mutations.len() > MAX_PUSH {
        return Err(ApiError::bad_request("too_many_mutations", format!("Push at most {MAX_PUSH} mutations at once.")));
    }
    let (spaces, folders) = user_spaces(&state, &auth).await?;
    let device_name =
        accounts::device_name(&state.db, auth.device_id).await?.unwrap_or_else(|| "another device".into());

    let mut results = Vec::with_capacity(req.mutations.len());
    for raw in req.mutations {
        let id = raw.id;
        let result = match to_mutation(&state, &spaces, raw).await {
            Err(error) => MutationResult {
                id,
                status: MutationStatus::Rejected,
                ignored: Vec::new(),
                conflict_copy_id: None,
                error: Some(error.into_detail()),
            },
            Ok(m) => {
                let outcome = state.content.apply_mutation(auth.device_id, &device_name, &folders, m).await?;
                MutationResult {
                    id,
                    status: match outcome.status {
                        Status::Applied => MutationStatus::Applied,
                        Status::Partial => MutationStatus::Partial,
                        Status::Superseded => MutationStatus::Superseded,
                        Status::Deleted => MutationStatus::Deleted,
                        Status::Duplicate => MutationStatus::Duplicate,
                        Status::Rejected => MutationStatus::Rejected,
                    },
                    ignored: outcome.ignored.iter().map(|f| (*f).to_owned()).collect(),
                    conflict_copy_id: outcome.conflict_copy,
                    error: outcome.error.map(|e| ApiError::from(e).into_detail()),
                }
            }
        };
        results.push(result);
    }
    Ok(Json(PushResponse {
        results,
        last_mutation_id: state.content.last_mutation_id(auth.device_id).await?,
        clock: state.content.now(),
    }))
}

/// Validate a pushed mutation's fields with the kind's typed bodies, so
/// sync accepts exactly what the REST endpoints accept.
async fn to_mutation(state: &AppState, spaces: &[SpaceAccess], raw: PushMutation) -> ApiResult<Mutation> {
    if raw.id < 1 {
        return Err(ApiError::bad_request("invalid_mutation", "Mutation ids start at 1."));
    }
    let fields = raw.fields.unwrap_or_default();
    let invalid = |e: serde_json::Error| ApiError::bad_request("invalid_body", e.to_string());
    let (space_id, patch) = match raw.op {
        MutationOp::Delete => (None, ItemPatch::default()),
        MutationOp::Create => {
            let mut fields = fields;
            if let Some(space_id) = &raw.space_id {
                fields.insert("space_id".into(), space_id.clone().into());
            }
            let value = Value::Object(fields);
            match raw.kind {
                Kind::Project => serde_json::from_value::<CreateProject>(value).map_err(invalid)?.into_parts(),
                Kind::Task => serde_json::from_value::<CreateTask>(value).map_err(invalid)?.into_parts(),
                Kind::Event => serde_json::from_value::<CreateEvent>(value).map_err(invalid)?.into_parts(),
                Kind::Note => serde_json::from_value::<CreateNote>(value).map_err(invalid)?.into_parts(),
            }
        }
        MutationOp::Update => {
            let value = Value::Object(fields);
            let patch: ItemPatch = match raw.kind {
                Kind::Project => serde_json::from_value::<ProjectPatch>(value).map_err(invalid)?.into(),
                Kind::Task => serde_json::from_value::<TaskPatch>(value).map_err(invalid)?.into(),
                Kind::Event => serde_json::from_value::<EventPatch>(value).map_err(invalid)?.into(),
                Kind::Note => serde_json::from_value::<NotePatch>(value).map_err(invalid)?.into(),
            };
            (None, patch)
        }
    };

    // Creates: the space, like `POST /{collection}`: given, else the
    // project's, else the personal space.
    let space = match raw.op {
        MutationOp::Create => Some(match (&space_id, patch.project_id) {
            (Some(id), _) => {
                spaces.iter().find(|s| s.id.to_string() == *id).ok_or_else(ApiError::not_found)?.folder.clone()
            }
            (None, Some(Some(project_id))) => {
                let project = state.content.get(project_id, false).await?;
                project
                    .and_then(|p| spaces.iter().find(|s| s.folder == p.space))
                    .ok_or_else(|| ApiError::bad_request("invalid_project", "No such project in your spaces."))?
                    .folder
                    .clone()
            }
            (None, _) => spaces
                .iter()
                .find(|s| s.personal)
                .ok_or_else(|| ApiError::bad_request("space_required", "You have no personal space; pass `space_id`."))?
                .folder
                .clone(),
        }),
        _ => None,
    };

    Ok(Mutation {
        id: raw.id,
        op: match raw.op {
            MutationOp::Create => Op::Create,
            MutationOp::Update => Op::Update,
            MutationOp::Delete => Op::Delete,
        },
        kind: raw.kind,
        item_id: raw.item_id,
        at: raw.at,
        seen: raw.seen,
        space,
        patch,
    })
}

// ---------- events ----------

/// A stream of Server-Sent Events. Each `changes` event (data:
/// `{"space_id": "…"}`) means something changed in one of your spaces: pull.
/// Keep-alive comments are sent every few seconds.
#[utoipa::path(get, path = "/sync/events", tag = "sync", operation_id = "syncEvents",
    security(("token" = [])),
    responses(
        (status = 200, description = "An event stream", content_type = "text/event-stream", body = String),
        (status = 401, description = "Missing or invalid token", body = ErrorBody),
    ))]
pub async fn events(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
) -> ApiResult<Sse<impl Stream<Item = Result<Event, Infallible>>>> {
    let (spaces, _) = user_spaces(&state, &auth).await?;
    let space_ids: HashMap<String, String> = spaces.into_iter().map(|s| (s.folder, s.id.to_string())).collect();
    let rx = state.content.subscribe();
    let stream = stream::unfold((rx, space_ids), |(mut rx, space_ids)| async move {
        loop {
            match rx.recv().await {
                Ok(space) => {
                    if let Some(id) = space_ids.get(&space) {
                        let event = Event::default().event("changes").data(format!("{{\"space_id\":\"{id}\"}}"));
                        return Some((Ok(event), (rx, space_ids)));
                    }
                }
                // Missed some: tell the device to pull, without a space.
                Err(RecvError::Lagged(_)) => {
                    return Some((Ok(Event::default().event("changes").data("{}")), (rx, space_ids)));
                }
                Err(RecvError::Closed) => return None,
            }
        }
    });
    Ok(Sse::new(stream).keep_alive(KeepAlive::default()))
}
