//! The rules of each kind, applied after a patch: one function per kind,
//! called from one place (`Content::kind_rules`) on every create and update.
//! Field-by-field checks (formats, which kinds a field applies to) are in
//! `patch::apply`; these are the rules that look at the item as a whole.

use jiff::Timestamp;
use jiff::tz::TimeZone;
use uuid::Uuid;

use crate::model::{CheckinState, Kind, Period, RepeatFrom, Status, When};

use super::hlc::Hlc;
use super::patch::ItemPatch;
use super::store::Checkin;
use super::{Content, ContentError, Item, Result, dates, repeat, today_utc};

/// Which write the rules run for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Write {
    Create,
    Update,
}

impl Content {
    /// Apply the rules of `item`'s kind. Returns the check-in to save with
    /// the item (completing a repeating task).
    pub(super) async fn kind_rules(
        &self,
        item: &mut Item,
        patch: &ItemPatch,
        write: Write,
        at: &Hlc,
        by: Option<Uuid>,
    ) -> Result<Option<Checkin>> {
        let not_for = |field: &str, kinds: &str| {
            Err(ContentError::invalid("field_not_allowed", format!("`{field}` is for {kinds}.")))
        };
        if patch.series_id.is_some() && item.kind != Kind::Event {
            return not_for("series_id", "events");
        }
        if patch.recurrence_id.is_some() && !matches!(item.kind, Kind::Task | Kind::Event) {
            return not_for("recurrence_id", "tasks and events");
        }
        if patch.uid.is_some() && !matches!(item.kind, Kind::Task | Kind::Event) {
            return not_for("uid", "tasks and events");
        }
        let checkin = match item.kind {
            Kind::Task => self.task_rules(item, patch, at, by).await?,
            Kind::Event => self.event_rules(item, patch, write).await.map(|()| None)?,
            Kind::Habit => habit_rules(item, write).map(|()| None)?,
            Kind::Project | Kind::Note => None,
        };
        normalize_until(item);
        Ok(checkin)
    }

    /// Events need a `start`. An override (`series_id` + `recurrence_id`) is
    /// made on create, from one real occurrence of a series in the same
    /// space, and stays tied to it; it doesn't repeat itself.
    async fn event_rules(&self, item: &mut Item, patch: &ItemPatch, write: Write) -> Result<()> {
        if item.start.is_none() {
            return Err(ContentError::invalid("start_required", "Events need a `start`."));
        }
        let invalid = |message: &str| Err(ContentError::invalid("invalid_override", message.to_owned()));
        match (write, patch.series_id) {
            (Write::Create, Some(series)) => self.attach_override(item, series, patch.recurrence_id).await?,
            (Write::Update, _) if patch.series_id.is_some() || patch.recurrence_id.is_some() => {
                return invalid("An override stays tied to its occurrence: delete it and create a new one.");
            }
            _ => {}
        }
        if item.series_id.is_some()
            && (item.recurrence_rule.is_some()
                || !item.excluded_recurrence_ids.is_empty()
                || !item.recurrence_dates.is_empty())
        {
            return invalid("An override is one occurrence: it can't repeat.");
        }
        Ok(())
    }

    /// Make `item` (a new event) the override of one occurrence of `series`.
    async fn attach_override(&self, item: &mut Item, series: Uuid, recurrence_id: Option<When>) -> Result<()> {
        let invalid = |message: &str| ContentError::invalid("invalid_override", message.to_owned());
        let recurrence_id = recurrence_id
            .ok_or_else(|| invalid("An override needs `recurrence_id`: the original start it replaces."))?;
        let series = self
            .store
            .get(series, false)
            .await?
            .filter(|s| s.kind == Kind::Event && s.space_id == item.space_id && s.series_id.is_none())
            .ok_or_else(|| invalid("`series_id` must be a repeating event in the same space."))?;
        let (Some(rule), Some(start)) = (series.rule(), series.start) else {
            return Err(invalid("`series_id` must be a repeating event in the same space."));
        };
        let tz = dates::item_zone(&series);
        if !repeat::is_occurrence(start, &rule, tz.as_ref(), &series.recurrence_dates, recurrence_id) {
            return Err(invalid("`recurrence_id` isn't one of the series' occurrences."));
        }
        item.series_id = Some(series.id);
        item.recurrence_id = Some(recurrence_id);
        Ok(())
    }

    /// Repeating tasks:
    ///
    /// - A repeating task needs a date; `recurrence_id` tracks the rule date
    ///   it stands for (re-anchored when `recurrence_rule` changes).
    /// - Completing (`done`) or skipping (`cancelled`) it records a check-in
    ///   and moves it to the next occurrence, still `todo`; when the rule has
    ///   ended, it stays completed. A check-in that already exists (another
    ///   device completed the same occurrence) changes nothing; one for a past
    ///   occurrence is recorded without moving the task.
    async fn task_rules(
        &self,
        item: &mut Item,
        patch: &ItemPatch,
        at: &Hlc,
        by: Option<Uuid>,
    ) -> Result<Option<Checkin>> {
        let completing = matches!(patch.status, Some(Some(Status::Done | Status::Cancelled)));
        let Some(mut rule) = item.rule() else {
            item.recurrence_id = None;
            item.recurrence_from = None;
            if patch.recurrence_id.is_some() {
                return Err(ContentError::invalid("not_repeating", "`recurrence_id` is for repeating tasks."));
            }
            return Ok(None);
        };
        let date = item.start.or(item.due).ok_or_else(|| {
            ContentError::invalid("recurrence_needs_date", "A repeating task needs a date (`start` or `due`).")
        })?;
        if patch.recurrence_rule.is_some() || item.recurrence_id.is_none() {
            item.recurrence_id = Some(date);
        }
        if patch.recurrence_id.is_some() && !completing {
            return Err(ContentError::invalid(
                "recurrence_id_needs_status",
                "`recurrence_id` names the occurrence you complete: send it with `status`.",
            ));
        }
        if !completing {
            return Ok(None);
        }
        let reopen = |item: &mut Item| {
            item.status = Some(Status::Todo);
            item.completed_at = None;
        };
        let current = item.recurrence_id.unwrap_or(date);
        let target = patch.recurrence_id.unwrap_or(current);
        let day = target.date();
        if self.store.checkin_exists(item.id, day).await? {
            reopen(item);
            return Ok(None);
        }
        let recorded_at =
            Timestamp::from_millisecond(i64::try_from(at.ms).unwrap_or(i64::MAX)).unwrap_or_else(|_| Timestamp::now());
        let checkin = Checkin {
            id: Checkin::id_for(item.id, day),
            item_id: item.id,
            day,
            state: if patch.status == Some(Some(Status::Done)) { CheckinState::Done } else { CheckinState::Skipped },
            amount: None,
            note: None,
            by_user: by,
            at: recorded_at,
            clock: at.to_string(),
        };
        if day != current.date() {
            // A past occurrence: remember it, the task stays where it is.
            reopen(item);
            return Ok(Some(checkin));
        }
        let zone = dates::item_zone(item);
        let user_zone = match by {
            Some(user) => self.settings(user).await?.time_zone.and_then(|t| TimeZone::get(&t).ok()),
            None => None,
        };
        let completed_on = repeat::today(zone.as_ref().or(user_zone.as_ref()).unwrap_or(&TimeZone::UTC), recorded_at);
        let from_completion = item.recurrence_from == Some(RepeatFrom::Completion);
        let next = repeat::next_for_task(current, &rule, zone.as_ref(), from_completion, completed_on);
        if let Some(next) = next {
            let days = repeat::days_between(current, next);
            if item.start.is_some() {
                item.start = Some(next);
                item.due = item.due.and_then(|d| repeat::shift_days(d, days));
            } else {
                item.due = Some(next);
            }
            item.recurrence_id = Some(next);
            // COUNT counts from the current occurrence: one used up.
            if let Some(count) = rule.count {
                rule.count = Some(count.saturating_sub(1).max(1));
                item.recurrence_rule = Some(rule.to_string());
            }
            reopen(item);
        }
        Ok(Some(checkin))
    }
}

/// Write the rule's `UNTIL` in the form RFC 5545 requires for the item's
/// start (see [`repeat::normalize_until`]).
fn normalize_until(item: &mut Item) {
    let start = match item.kind {
        Kind::Task => item.start.or(item.due),
        Kind::Event => item.start,
        Kind::Habit => item.starts_on.map(When::Date),
        Kind::Project | Kind::Note => None,
    };
    let (Some(start), Some(mut rule)) = (start, item.rule()) else { return };
    if repeat::normalize_until(&mut rule, start, dates::item_zone(item).as_ref()) {
        item.recurrence_rule = Some(rule.to_string());
    }
}

/// Habits: exactly one schedule (`recurrence_rule`, or `times` per `period`; a new
/// habit without one is daily), a first day (default: today, UTC; apps send
/// the user's), a unit only with a goal.
fn habit_rules(item: &mut Item, write: Write) -> Result<()> {
    let invalid = |message: &str| Err(ContentError::invalid("invalid_habit", message.to_owned()));
    if item.times.is_some() != item.period.is_some() {
        return invalid("`times` and `period` go together: e.g. `times: 3, period: week`.");
    }
    match (item.recurrence_rule.is_some(), item.times.is_some()) {
        (true, true) => {
            return invalid("A habit has one schedule: `recurrence_rule`, or `times` per `period`. Clear the other.");
        }
        (false, false) if write == Write::Create => item.recurrence_rule = Some("FREQ=DAILY".into()),
        (false, false) => return invalid("A habit needs a schedule: `recurrence_rule`, or `times` per `period`."),
        _ => {}
    }
    if item.period == Some(Period::Week) && item.times.is_some_and(|t| t > 7) {
        return invalid("At most 7 times a week.");
    }
    if item.goal.is_none() {
        item.unit = None;
    }
    if item.starts_on.is_none() {
        item.starts_on = Some(today_utc());
    }
    Ok(())
}
