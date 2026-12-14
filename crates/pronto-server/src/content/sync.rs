//! Sync: how changes from offline devices are merged.
//!
//! The protocol is push/pull (as in Replicache or Todoist's Sync API):
//!
//! - **Pull**: "everything that changed after cursor N". The change log keeps
//!   each item's latest change, so a device that was away a month gets one
//!   entry per changed item, not the whole history. Deletions are tombstones.
//! - **Push**: a batch of numbered *mutations* (create / update / delete).
//!   The server remembers the last number applied per device, so retrying a
//!   push after a dropped connection never applies anything twice.
//!
//! Conflicts are resolved **per field, latest edit wins**: every mutation
//! carries the time it was made (a hybrid logical clock), and every field
//! remembers when it was last written. Edits to different fields of the same
//! item all survive; for the same field, the later edit wins no matter which
//! device syncs first. Two rules on top:
//!
//! - **Text is never lost.** When two devices change the same body
//!   concurrently, the losing text is saved as a separate note titled
//!   "… (conflict from <device>)", next to the original.
//! - **Delete wins.** Edits to an item deleted elsewhere are dropped, and
//!   deleted items aren't recreated.

use uuid::Uuid;

use crate::model::Kind;

use super::hlc::Hlc;
use super::patch::ItemPatch;
use super::store::{Change, Checkin, SyncKind};
use super::{Content, ContentError, Item, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Op {
    Create,
    Update,
    Delete,
}

/// One change made on a device, possibly while offline.
#[derive(Debug, Clone)]
pub struct Mutation {
    /// Increasing per device; makes pushes idempotent.
    pub id: i64,
    pub op: Op,
    pub kind: Kind,
    pub item_id: Uuid,
    /// When the edit was made, on the device's clock.
    pub at: Hlc,
    /// The server `clock` the device had seen when it made the edit (from
    /// its last pull). Used to spot concurrent text edits.
    pub seen: Option<Hlc>,
    /// Create only: the space to create it in.
    pub space: Option<Uuid>,
    pub patch: ItemPatch,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    /// Every field was written.
    Applied,
    /// Some fields were older than what the server has and were skipped.
    Partial,
    /// Nothing was written: every field had a newer edit already.
    Superseded,
    /// The item was deleted (here or on another device); nothing was written.
    Deleted,
    /// This mutation was applied before (a retried push).
    Duplicate,
    /// Invalid; see the error. Skipped so it doesn't block the queue.
    Rejected,
}

#[derive(Debug)]
pub struct Outcome {
    pub status: Status,
    /// Fields skipped because a newer edit exists.
    pub ignored: Vec<&'static str>,
    /// A note holding text that would otherwise have been overwritten.
    pub conflict_copy: Option<Uuid>,
    pub error: Option<ContentError>,
}

impl Outcome {
    pub(super) fn status(status: Status) -> Self {
        Self { status, ignored: Vec::new(), conflict_copy: None, error: None }
    }
}

/// What a change in the log is about, in its current state.
pub enum Synced {
    Item(Box<Item>),
    Checkin(Checkin),
}

impl Content {
    /// Apply one pushed mutation from `device`. `spaces` are the spaces the
    /// user may write to. Errors are only returned for server failures, in
    /// which case nothing is recorded and the device should retry.
    pub async fn apply_mutation(
        &self,
        user: Uuid,
        device_id: Uuid,
        device_name: &str,
        spaces: &[Uuid],
        m: Mutation,
    ) -> anyhow::Result<Outcome> {
        let _guard = self.write_lock.lock().await;
        if m.id <= self.store.last_mutation_id(device_id).await? {
            return Ok(Outcome::status(Status::Duplicate));
        }
        let at = self.clock.receive(&m.at);
        let outcome = match self.apply(user, device_name, spaces, &m, &at).await {
            Ok(outcome) => outcome,
            Err(ContentError::Internal(e)) => return Err(e),
            Err(error) => Outcome { error: Some(error), ..Outcome::status(Status::Rejected) },
        };
        self.store.set_last_mutation_id(device_id, m.id).await?;
        Ok(outcome)
    }

    async fn apply(&self, user: Uuid, device_name: &str, spaces: &[Uuid], m: &Mutation, at: &Hlc) -> Result<Outcome> {
        if self.store.is_deleted(m.item_id).await? {
            return Ok(Outcome::status(Status::Deleted));
        }
        let current = self.store.get(m.item_id, true).await?;
        if let Some(item) = &current
            && (item.kind != m.kind || !spaces.contains(&item.space_id))
        {
            return Err(ContentError::NotFound);
        }

        match (m.op, current) {
            (Op::Delete, None) => Err(ContentError::NotFound),
            (Op::Delete, Some(_)) => {
                self.delete_inner(m.item_id, None).await?;
                Ok(Outcome::status(Status::Applied))
            }
            (Op::Create, None) => {
                let space = m.space.filter(|s| spaces.contains(s)).ok_or(ContentError::NotFound)?;
                self.create_inner(space, m.kind, m.patch.clone(), Some(m.item_id), at, Some(user)).await?;
                Ok(Outcome::status(Status::Applied))
            }
            (Op::Update, None) => Err(ContentError::NotFound),
            // An update, or a create the server already has (a retry, or the
            // same id created twice): merge field by field.
            (Op::Update | Op::Create, Some(item)) => self.merge(user, device_name, &item, m, at).await,
        }
    }

    /// Latest edit wins, per field. Text that loses is kept as a note.
    async fn merge(&self, user: Uuid, device_name: &str, current: &Item, m: &Mutation, at: &Hlc) -> Result<Outcome> {
        let clocks = self.store.clocks(current.id).await?;
        let mut patch = m.patch.clone();
        // A field is kept only if this edit is newer than its last write. An
        // equal timestamp is the same edit arriving again: nothing to do.
        let ignored: Vec<&'static str> =
            patch.fields().into_iter().filter(|f| clocks.get(*f).is_some_and(|c| c >= at)).collect();

        // Concurrent body edits: decide which text would be lost, and keep it.
        let mut kept_text = None;
        if let Some(incoming) = &patch.body {
            let server_body = current.body.as_deref().unwrap_or("");
            if incoming != server_body {
                if ignored.contains(&"body") {
                    // A newer edit wins; save the device's text.
                    kept_text = Some(incoming.clone());
                } else if let (Some(seen), Some(written)) = (&m.seen, clocks.get("body"))
                    && written > seen
                    && !server_body.trim().is_empty()
                {
                    // The device wins, but didn't know about the server's
                    // text when it edited: save the server's text.
                    kept_text = Some(server_body.to_owned());
                }
            }
        }

        for field in &ignored {
            patch.drop_field(field);
        }
        let status = if patch.fields().is_empty() {
            Status::Superseded
        } else {
            self.update_inner(current.id, patch, None, at, Some(user)).await?;
            if ignored.is_empty() { Status::Applied } else { Status::Partial }
        };

        let conflict_copy = match kept_text {
            Some(text) => Some(self.save_conflict_copy(current, device_name, text).await?),
            None => None,
        };
        Ok(Outcome { status, ignored, conflict_copy, error: None })
    }

    /// A note next to `item` holding `text`, linked back via `conflict_of`.
    async fn save_conflict_copy(&self, item: &Item, device_name: &str, text: String) -> Result<Uuid> {
        let project_id = if item.kind == Kind::Project { Some(item.id) } else { item.project_id };
        let mut extra = serde_json::Map::new();
        extra.insert("conflict_of".into(), item.id.to_string().into());
        let patch = ItemPatch {
            title: Some(format!("{} (conflict from {device_name})", item.title)),
            body: Some(text),
            project_id: Some(project_id),
            extra: Some(extra),
            ..ItemPatch::default()
        };
        let copy = self.create_inner(item.space_id, Kind::Note, patch, None, &self.clock.now(), None).await?;
        tracing::info!(item = %item.id, copy = %copy.id, "kept conflicting text as a note");
        Ok(copy.id)
    }

    // ---------- pull ----------

    /// Changes after `after` in `spaces`, oldest first, with the current
    /// state (including body) of every item that still exists.
    pub async fn changes_since(
        &self,
        after: i64,
        spaces: &[Uuid],
        limit: u32,
    ) -> Result<Vec<(Change, Option<Synced>)>> {
        let changes = self.store.changes_since(after, spaces, limit).await?;
        let live = |checkin: bool| -> Vec<Uuid> {
            changes
                .iter()
                .filter(|c| !c.removed && (c.kind == SyncKind::Checkin) == checkin)
                .map(|c| c.item_id)
                .collect()
        };
        let mut items: std::collections::HashMap<Uuid, Item> =
            self.store.get_many(&live(false)).await?.into_iter().map(|i| (i.id, i)).collect();
        let mut checkins: std::collections::HashMap<Uuid, Checkin> =
            self.store.checkins_by_id(&live(true)).await?.into_iter().map(|c| (c.id, c)).collect();
        Ok(changes
            .into_iter()
            .map(|change| {
                let synced = match (change.removed, change.kind) {
                    (true, _) => None,
                    (false, SyncKind::Checkin) => checkins.remove(&change.item_id).map(Synced::Checkin),
                    (false, _) => items.remove(&change.item_id).map(|i| Synced::Item(Box::new(i))),
                };
                (change, synced)
            })
            .collect())
    }

    pub fn epoch(&self) -> &str {
        self.store.epoch()
    }

    pub async fn max_seq(&self) -> Result<i64> {
        Ok(self.store.max_seq().await?)
    }

    /// Cursors before this change number may have missed a cleared delete
    /// marker.
    pub async fn purged_seq(&self) -> Result<i64> {
        Ok(self.store.purged_seq().await?)
    }

    pub async fn last_mutation_id(&self, device_id: Uuid) -> Result<i64> {
        Ok(self.store.last_mutation_id(device_id).await?)
    }

    /// The server's current clock, for devices to catch up with.
    pub fn now(&self) -> Hlc {
        self.clock.now()
    }
}
