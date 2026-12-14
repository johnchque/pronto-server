//! `/sync`: keeping offline-first devices up to date.
//!
//! A device keeps a full local copy. It **pulls** changes since its cursor,
//! **pushes** the edits it made (possibly offline) as numbered mutations, and
//! listens on **`/sync/events`** to know when to pull. See `content::sync` for
//! the merge rules.

use std::collections::HashSet;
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

use crate::model::Kind;

use super::resources::*;
use super::{ErrorBody, Json, Query};
use crate::AppState;
use crate::accounts::{self, SpaceAccess};
use crate::api::account::{SettingsPatch, SettingsView};
use crate::auth::AuthUser;
use crate::content::Changed;
use crate::content::habits::{CheckinChange, CheckinMutation};
use crate::content::hlc::Hlc;
use crate::content::patch::ItemPatch;
use crate::content::store::{Checkin, CheckinState, Entity};
use crate::content::sync::Synced;
use crate::content::sync::{Mutation, Op, Status};
use crate::error::{ApiError, ApiResult};

const DEFAULT_PULL_LIMIT: u32 = 500;
const MAX_PULL_LIMIT: u32 = 2000;
const MAX_PUSH: usize = 500;

// ---------- cursors ----------

/// Where a device is in the change log. Opaque to devices. It also records
/// the database epoch and which spaces the user had, so a restored database
/// or a newly shared space makes the next pull a full one.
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
fn spaces_fingerprint(spaces: &[Uuid]) -> String {
    let mut sorted: Vec<String> = spaces.iter().map(Uuid::to_string).collect();
    sorted.sort();
    let digest = Sha256::digest(sorted.join("\n").as_bytes());
    digest[..6].iter().map(|b| format!("{b:02x}")).collect()
}

async fn user_spaces(state: &AppState, auth: &AuthUser) -> ApiResult<(Vec<SpaceAccess>, Vec<Uuid>)> {
    let spaces = accounts::list_spaces(&state.db, auth.user.id).await?;
    let ids = spaces.iter().map(|s| s.id).collect();
    Ok((spaces, ids))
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

/// What a sync entry is: one of the five kinds of item, or a check-in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum SyncKind {
    Project,
    Task,
    Event,
    Note,
    Habit,
    Checkin,
}

impl SyncKind {
    fn item_kind(self) -> Option<Kind> {
        Some(match self {
            SyncKind::Project => Kind::Project,
            SyncKind::Task => Kind::Task,
            SyncKind::Event => Kind::Event,
            SyncKind::Note => Kind::Note,
            SyncKind::Habit => Kind::Habit,
            SyncKind::Checkin => return None,
        })
    }
}

/// The `fields` of a check-in mutation (`kind: checkin`, `op: update`);
/// `item_id` is the check-in's id, a UUIDv5 of `{habit_id}/{day}` in the
/// namespace `1c4e7b2a-9f30-4d61-8a5e-0b7c2d94e613`. Deletes need no fields.
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CheckinFields {
    pub habit_id: Uuid,
    #[schema(value_type = String, format = Date)]
    pub day: jiff::civil::Date,
    pub state: CheckinState,
    pub amount: Option<u32>,
    pub note: Option<String>,
}

impl From<Entity> for SyncKind {
    fn from(e: Entity) -> Self {
        match e {
            Entity::Item(Kind::Project) => SyncKind::Project,
            Entity::Item(Kind::Task) => SyncKind::Task,
            Entity::Item(Kind::Event) => SyncKind::Event,
            Entity::Item(Kind::Note) => SyncKind::Note,
            Entity::Item(Kind::Habit) => SyncKind::Habit,
            Entity::Checkin => SyncKind::Checkin,
        }
    }
}

#[derive(Serialize, ToSchema)]
pub struct Deleted {
    pub id: Uuid,
    /// `checkin`: a check-in was removed (its `id`); otherwise an item.
    pub kind: SyncKind,
}

#[derive(Serialize, ToSchema)]
pub struct Pull {
    /// True when this is a full sync: replace everything you have with what
    /// follows (more pages may come while `has_more`).
    pub reset: bool,
    /// Items created or changed, in their current state, with bodies.
    pub changed: Vec<AnyItem>,
    /// Check-ins (completions and skips of repeating tasks) created or
    /// changed. When an item is deleted, drop its check-ins too.
    pub checkins: Vec<CheckinView>,
    /// Items deleted since your cursor, or moved out of your spaces. Never
    /// lists an item that is also in `changed`.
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
    /// Your settings, when they changed since your cursor (always on a full
    /// sync); `null` otherwise.
    pub settings: Option<SettingsView>,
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
    let (_, space_ids) = user_spaces(&state, &auth).await?;
    let fingerprint = spaces_fingerprint(&space_ids);
    let epoch = state.content.epoch().to_owned();
    let max_seq = state.content.max_seq().await?;
    let purged_seq = state.content.purged_seq().await?;

    let after = match q.cursor.as_deref() {
        None => None,
        Some(raw) => {
            let c = Cursor::decode(raw)
                .ok_or_else(|| ApiError::bad_request("invalid_cursor", "This cursor isn't valid."))?;
            // Another database history, other spaces, a cursor "from the
            // future" (the database lost its last writes), or one from before
            // cleared delete markers (it may have missed a delete): start over.
            (c.epoch == epoch && c.spaces == fingerprint && c.seq <= max_seq && c.seq >= purged_seq).then_some(c.seq)
        }
    };
    let reset = after.is_none();

    let changes = state.content.changes_since(after.unwrap_or(0), &space_ids, limit + 1).await?;
    let has_more = changes.len() > limit as usize;
    let page = &changes[..changes.len().min(limit as usize)];
    let mut last_seq = page.last().map_or(after.unwrap_or(0), |(c, _)| c.seq);

    let settings = state.content.settings(auth.user.id).await?;
    let settings_changed = reset || settings.seq > after.unwrap_or(0);
    if !has_more {
        // The cursor covers the settings too, so they aren't sent again.
        last_seq = last_seq.max(settings.seq);
    }

    let mut changed = Vec::new();
    let mut checkins = Vec::new();
    let mut deleted = Vec::new();
    for (change, synced) in page {
        match synced {
            Some(Synced::Item(item)) => {
                if space_ids.contains(&item.space_id) {
                    changed.push(AnyItem::build((**item).clone()));
                }
            }
            Some(Synced::Checkin(c)) => checkins.push(CheckinView::from(c.clone())),
            // On a full sync the device starts empty: tombstones are noise.
            None if !reset => deleted.push(Deleted { id: change.item_id, kind: change.kind.into() }),
            None => {}
        }
    }
    // An item that moved between two of your spaces is "gone" from one and
    // "present" in the other. Within one page, report it only as changed, so
    // the order an app applies the two lists in doesn't matter.
    let present: HashSet<Uuid> = changed.iter().map(AnyItem::id).collect();
    deleted.retain(|d| !present.contains(&d.id));

    Ok(Json(Pull {
        reset,
        changed,
        checkins,
        deleted,
        cursor: Cursor { epoch, seq: last_seq, spaces: fingerprint }.encode(),
        has_more,
        last_mutation_id: state.content.last_mutation_id(auth.device_id).await?,
        clock: state.content.now(),
        settings: settings_changed.then(|| settings.into()),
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
    /// An item kind, or `checkin` (habits; see `CheckinFields`).
    pub kind: SyncKind,
    /// Generated on the device for creates (UUIDv7). For a check-in, its id.
    pub item_id: Uuid,
    /// When the edit was made.
    pub at: Hlc,
    /// The server `clock` from your last pull when you made the edit.
    pub seen: Option<Hlc>,
    /// Create only; defaults to the project's space, else your personal space.
    pub space_id: Option<Uuid>,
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
    /// A change to your settings made on the device. Merged per setting,
    /// latest edit wins; sending the same change again is harmless.
    #[serde(default)]
    pub settings: Option<PushSettings>,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PushSettings {
    /// When the change was made.
    pub at: Hlc,
    pub fields: SettingsPatch,
}

#[derive(Serialize, ToSchema)]
pub struct SettingsResult {
    /// `applied`, `partial`, `superseded` or `rejected`.
    pub status: MutationStatus,
    /// Settings skipped because a newer edit exists.
    pub ignored: Vec<String>,
    pub error: Option<super::super::error::ErrorDetail>,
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
    /// The result of `settings`, if you sent it.
    pub settings: Option<SettingsResult>,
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
        (status = 413, description = "`payload_too_large`: the body is over 16 MB. Send fewer mutations per \
            request (e.g. halve the batch) and continue.", body = ErrorBody),
    ))]
pub async fn push(
    State(state): State<Arc<AppState>>,
    auth: AuthUser,
    Json(req): Json<PushRequest>,
) -> ApiResult<Json<PushResponse>> {
    if req.mutations.len() > MAX_PUSH {
        return Err(ApiError::bad_request("too_many_mutations", format!("Push at most {MAX_PUSH} mutations at once.")));
    }
    let (spaces, space_ids) = user_spaces(&state, &auth).await?;
    let device_name =
        accounts::device_name(&state.db, auth.device_id).await?.unwrap_or_else(|| "another device".into());

    let mut results = Vec::with_capacity(req.mutations.len());
    for raw in req.mutations {
        let id = raw.id;
        let result = match to_mutation(&state, &spaces, auth.user.id, raw).await {
            Err(error) => MutationResult {
                id,
                status: MutationStatus::Rejected,
                ignored: Vec::new(),
                conflict_copy_id: None,
                error: Some(error.into_detail()),
            },
            Ok(m) => {
                let outcome = match m {
                    Pushed::Item(m) => {
                        state.content.apply_mutation(auth.user.id, auth.device_id, &device_name, &space_ids, *m).await?
                    }
                    Pushed::Checkin(m) => {
                        state.content.apply_checkin_mutation(auth.user.id, auth.device_id, &space_ids, m).await?
                    }
                };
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
    let settings = match req.settings {
        None => None,
        Some(change) => {
            let wanted = usize::from(change.fields.theme.is_some())
                + usize::from(change.fields.timezone.is_some())
                + usize::from(change.fields.week_start.is_some());
            Some(
                match state.content.update_settings(auth.user.id, change.fields.into(), None, Some(&change.at)).await {
                    Ok(outcome) => SettingsResult {
                        status: match outcome.ignored.len() {
                            0 => MutationStatus::Applied,
                            n if n == wanted => MutationStatus::Superseded,
                            _ => MutationStatus::Partial,
                        },
                        ignored: outcome.ignored.iter().map(|f| (*f).to_owned()).collect(),
                        error: None,
                    },
                    Err(crate::content::ContentError::Internal(e)) => return Err(e.into()),
                    Err(e) => SettingsResult {
                        status: MutationStatus::Rejected,
                        ignored: Vec::new(),
                        error: Some(ApiError::from(e).into_detail()),
                    },
                },
            )
        }
    };
    Ok(Json(PushResponse {
        results,
        settings,
        last_mutation_id: state.content.last_mutation_id(auth.device_id).await?,
        clock: state.content.now(),
    }))
}

enum Pushed {
    Item(Box<Mutation>),
    Checkin(CheckinMutation),
}

/// Validate a pushed mutation's fields with the kind's typed bodies, so
/// sync accepts exactly what the REST endpoints accept.
async fn to_mutation(state: &AppState, spaces: &[SpaceAccess], user: Uuid, raw: PushMutation) -> ApiResult<Pushed> {
    if raw.id < 1 {
        return Err(ApiError::bad_request("invalid_mutation", "Mutation ids start at 1."));
    }
    let Some(kind) = raw.kind.item_kind() else {
        return to_checkin_mutation(state, spaces, user, raw).await.map(Pushed::Checkin);
    };
    let fields = raw.fields.unwrap_or_default();
    let invalid = |e: serde_json::Error| ApiError::bad_request("invalid_body", e.to_string());
    let (space_id, patch) = match raw.op {
        MutationOp::Delete => (None, ItemPatch::default()),
        MutationOp::Create => {
            let mut fields = fields;
            if let Some(space_id) = raw.space_id {
                fields.insert("space_id".into(), space_id.to_string().into());
            }
            let value = Value::Object(fields);
            match kind {
                Kind::Project => serde_json::from_value::<CreateProject>(value).map_err(invalid)?.into_parts(),
                Kind::Task => serde_json::from_value::<CreateTask>(value).map_err(invalid)?.into_parts(),
                Kind::Event => serde_json::from_value::<CreateEvent>(value).map_err(invalid)?.into_parts(),
                Kind::Note => serde_json::from_value::<CreateNote>(value).map_err(invalid)?.into_parts(),
                Kind::Habit => serde_json::from_value::<CreateHabit>(value).map_err(invalid)?.into_parts(),
            }
        }
        MutationOp::Update => {
            let value = Value::Object(fields);
            let patch: ItemPatch = match kind {
                Kind::Project => serde_json::from_value::<ProjectPatch>(value).map_err(invalid)?.into(),
                Kind::Task => serde_json::from_value::<TaskPatch>(value).map_err(invalid)?.into(),
                Kind::Event => serde_json::from_value::<EventPatch>(value).map_err(invalid)?.into(),
                Kind::Note => serde_json::from_value::<NotePatch>(value).map_err(invalid)?.into(),
                Kind::Habit => serde_json::from_value::<HabitPatch>(value).map_err(invalid)?.into(),
            };
            (None, patch)
        }
    };

    // Roles, like the REST endpoints: deleting, or moving out of a space,
    // needs a role that can delete there. (Unknown or deleted items are
    // answered by the merge itself.)
    if matches!(raw.op, MutationOp::Delete | MutationOp::Update)
        && let Some(item) = state.content.get(raw.item_id, false).await?
        && spaces.iter().any(|s| s.id == item.space_id)
    {
        match raw.op {
            MutationOp::Delete => super::items::check_delete(spaces, item.space_id)?,
            _ => super::items::check_move(spaces, &item, &patch)?,
        }
    }

    // Creates: the space, like `POST /{collection}`.
    let space = match raw.op {
        MutationOp::Create => Some(super::items::target_space(state, spaces, space_id, &patch).await?),
        _ => None,
    };

    Ok(Pushed::Item(Box::new(Mutation {
        id: raw.id,
        op: op(raw.op),
        kind,
        item_id: raw.item_id,
        at: raw.at,
        seen: raw.seen,
        space,
        patch,
    })))
}

fn op(op: MutationOp) -> Op {
    match op {
        MutationOp::Create => Op::Create,
        MutationOp::Update => Op::Update,
        MutationOp::Delete => Op::Delete,
    }
}

/// A pushed check-in: its fields, its id, and the role to remove it.
async fn to_checkin_mutation(
    state: &AppState,
    spaces: &[SpaceAccess],
    user: Uuid,
    raw: PushMutation,
) -> ApiResult<CheckinMutation> {
    let target = match raw.op {
        MutationOp::Delete => {
            if let Some(existing) = state.content.checkin_by_id(raw.item_id).await?
                && let Some(habit) = state.content.get(existing.item_id, false).await?
                && spaces.iter().any(|s| s.id == habit.space_id)
            {
                super::habits::check_remove(spaces, habit.space_id, existing.by_user, user)?;
            }
            None
        }
        MutationOp::Create | MutationOp::Update => {
            let f: CheckinFields = serde_json::from_value(Value::Object(raw.fields.unwrap_or_default()))
                .map_err(|e| ApiError::bad_request("invalid_body", e.to_string()))?;
            if Checkin::id_for(f.habit_id, f.day) != raw.item_id {
                return Err(ApiError::bad_request(
                    "invalid_mutation",
                    "A check-in's `item_id` must be the UUIDv5 of `{habit_id}/{day}` (see `CheckinFields`).",
                ));
            }
            Some((f.habit_id, f.day, CheckinChange { state: f.state, amount: f.amount, note: f.note }))
        }
    };
    Ok(CheckinMutation { id: raw.id, op: op(raw.op), checkin_id: raw.item_id, target, at: raw.at })
}

// ---------- events ----------

/// The `data` of a `changes` event on `/sync/events`. Either way: pull.
#[derive(Default, Serialize, ToSchema)]
pub struct SyncEvent {
    /// Set when something changed in this space.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub space_id: Option<Uuid>,
    /// `true` when your settings changed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub settings: Option<bool>,
    /// `true` when your spaces changed (you joined or left one, your role
    /// changed, or a space was deleted). The next pull is a full sync.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub spaces: Option<bool>,
}

impl SyncEvent {
    fn event(self) -> Event {
        Event::default()
            .event("changes")
            .json_data(self)
            .unwrap_or_else(|_| Event::default().event("changes").data("{}"))
    }
}

/// A stream of Server-Sent Events (`text/event-stream`). Every event is named
/// `changes` and means "pull now"; its `data` is a `SyncEvent` JSON object:
/// `{"space_id": "…"}` when something changed in one of your spaces,
/// `{"settings": true}` when your settings changed, `{"spaces": true}` when
/// your spaces changed (the next pull is a full sync), or `{}` when the server
/// can't tell what (it fell behind). Keep-alive comments (`:`) come every few
/// seconds; ignore them.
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
    let (_, space_ids) = user_spaces(&state, &auth).await?;
    let space_ids: HashSet<Uuid> = space_ids.into_iter().collect();
    let user_id = auth.user.id;
    let rx = state.content.subscribe();
    let stopping = Box::pin(state.shutdown.stopping());
    let state = state.clone();
    let stream = stream::unfold((rx, space_ids, stopping), move |(mut rx, mut space_ids, mut stopping)| {
        let state = state.clone();
        async move {
            loop {
                let received = tokio::select! {
                    // The server is stopping: end the stream (apps reconnect).
                    () = &mut stopping => return None,
                    received = rx.recv() => received,
                };
                match received {
                    Ok(Changed::Settings(user)) if user == user_id => {
                        let event = SyncEvent { settings: Some(true), ..SyncEvent::default() }.event();
                        return Some((Ok(event), (rx, space_ids, stopping)));
                    }
                    Ok(Changed::Spaces(user)) if user == user_id => {
                        // Follow the new set of spaces from now on.
                        if let Ok(spaces) = accounts::list_spaces(&state.db, user_id).await {
                            space_ids = spaces.into_iter().map(|s| s.id).collect();
                        }
                        let event = SyncEvent { spaces: Some(true), ..SyncEvent::default() }.event();
                        return Some((Ok(event), (rx, space_ids, stopping)));
                    }
                    Ok(Changed::Settings(_) | Changed::Spaces(_)) => {}
                    Ok(Changed::Space(space)) => {
                        if space_ids.contains(&space) {
                            let event = SyncEvent { space_id: Some(space), ..SyncEvent::default() }.event();
                            return Some((Ok(event), (rx, space_ids, stopping)));
                        }
                    }
                    // Missed some: tell the device to pull, without a space.
                    Err(RecvError::Lagged(_)) => {
                        return Some((Ok(SyncEvent::default().event()), (rx, space_ids, stopping)));
                    }
                    Err(RecvError::Closed) => return None,
                }
            }
        }
    });
    Ok(Sse::new(stream).keep_alive(KeepAlive::default()))
}
