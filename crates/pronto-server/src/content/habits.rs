//! Check-ins: one per item and day, for habits and repeating tasks, set and
//! removed by people (REST) or devices (sync). Like item fields, the latest
//! edit wins, by clock. Setting a task's check-in corrects its history; it
//! doesn't move the task (completing it does).

use jiff::Timestamp;
use jiff::civil::Date;
use uuid::Uuid;

use crate::model::Kind;

use jiff::civil::Weekday;

use super::hlc::Hlc;
use super::store::{Checkin, CheckinState, Filter};
use super::streaks::{self, HabitDef, Log, Schedule, Stats};
use super::sync::{Op, Outcome, Status};
use super::{Changed, Content, ContentError, Item, Result};

/// The most a check-in's note can hold, in characters.
const MAX_NOTE: usize = 1000;

/// What to record for a day.
#[derive(Debug, Clone)]
pub struct CheckinChange {
    pub state: CheckinState,
    /// Towards the habit's goal (e.g. 6 of 8 glasses).
    pub amount: Option<u32>,
    pub note: Option<String>,
}

/// A check-in pushed by a device.
#[derive(Debug, Clone)]
pub struct CheckinMutation {
    /// Increasing per device, shared with item mutations.
    pub id: i64,
    pub op: Op,
    /// The check-in's id: `Checkin::id_for(habit, day)`.
    pub checkin_id: Uuid,
    /// Sets only: which habit and day, and what to record.
    pub target: Option<(Uuid, Date, CheckinChange)>,
    pub at: Hlc,
}

/// What removing a check-in did.
#[derive(Debug, PartialEq, Eq)]
pub enum Removal {
    Done,
    /// There was none.
    Missing,
    /// It was set again after this removal was made (sync).
    Superseded,
}

impl Content {
    /// Set `habit`'s check-in for `day`, recorded as done by `by`.
    pub async fn set_checkin(&self, habit: Uuid, day: Date, change: CheckinChange, by: Uuid) -> Result<Checkin> {
        let _guard = self.write_lock.lock().await;
        let at = self.clock.now();
        let written = self.set_checkin_inner(habit, day, change, by, &at).await?;
        Ok(written.expect("the server's clock is newer than any stored edit"))
    }

    /// Remove `habit`'s check-in for `day`.
    pub async fn remove_checkin(&self, habit: Uuid, day: Date) -> Result<Removal> {
        let _guard = self.write_lock.lock().await;
        let at = self.clock.now();
        self.remove_checkin_inner(Checkin::id_for(habit, day), &at).await
    }

    /// A habit's check-in for a day, if any.
    pub async fn checkin(&self, habit: Uuid, day: Date) -> Result<Option<Checkin>> {
        Ok(self.store.checkins_by_id(&[Checkin::id_for(habit, day)]).await?.pop())
    }

    /// A check-in by its id.
    pub async fn checkin_by_id(&self, id: Uuid) -> Result<Option<Checkin>> {
        Ok(self.store.checkins_by_id(&[id]).await?.pop())
    }

    /// The habit or task `id` (the kinds with check-ins), or not found.
    async fn checkin_owner(&self, id: Uuid) -> Result<Item> {
        self.store
            .get(id, false)
            .await?
            .filter(|i| matches!(i.kind, Kind::Habit | Kind::Task))
            .ok_or(ContentError::NotFound)
    }

    /// Write the check-in unless a newer edit of it exists (`None` then).
    async fn set_checkin_inner(
        &self,
        habit: Uuid,
        day: Date,
        change: CheckinChange,
        by: Uuid,
        at: &Hlc,
    ) -> Result<Option<Checkin>> {
        let habit = self.checkin_owner(habit).await?;
        // Devices pick the day in their own zone, which can be ahead of UTC.
        let latest = jiff::tz::TimeZone::UTC.to_datetime(Timestamp::now()).date().tomorrow().unwrap_or(day);
        if day > latest {
            return Err(ContentError::invalid("checkin_in_future", "You can't check in for a day that hasn't come."));
        }
        if change.amount.is_some_and(|a| a > 1_000_000) {
            return Err(ContentError::invalid("invalid_checkin", "`amount` must be at most 1000000."));
        }
        let note = change.note.map(|n| n.trim().to_owned()).filter(|n| !n.is_empty());
        if note.as_ref().is_some_and(|n| n.chars().count() > MAX_NOTE) {
            return Err(ContentError::invalid("invalid_checkin", "`note` must be at most 1000 characters."));
        }
        let id = Checkin::id_for(habit.id, day);
        if let Some(stored) = self.store.checkins_by_id(&[id]).await?.pop()
            && stored.clock.parse::<Hlc>().is_ok_and(|c| c >= *at)
        {
            return Ok(None);
        }
        let checkin = Checkin {
            id,
            item_id: habit.id,
            day,
            state: change.state,
            amount: change.amount.and_then(|a| i32::try_from(a).ok()),
            note,
            by_user: Some(by),
            at: super::now(),
            clock: at.to_string(),
        };
        self.store.put_checkin(&checkin, habit.space_id).await?;
        self.notify(Changed::Space(habit.space_id));
        Ok(Some(checkin))
    }

    async fn remove_checkin_inner(&self, id: Uuid, at: &Hlc) -> Result<Removal> {
        let Some(stored) = self.store.checkins_by_id(&[id]).await?.pop() else { return Ok(Removal::Missing) };
        if stored.clock.parse::<Hlc>().is_ok_and(|c| c >= *at) {
            return Ok(Removal::Superseded);
        }
        let habit = self.checkin_owner(stored.item_id).await?;
        self.store.delete_checkin(id, habit.space_id).await?;
        self.notify(Changed::Space(habit.space_id));
        Ok(Removal::Done)
    }

    /// Apply a check-in pushed by `user`'s `device`. `spaces` are the spaces
    /// the user may write to. Like [`Content::apply_mutation`]: retries are
    /// answered `duplicate`, and only server failures are errors.
    pub async fn apply_checkin_mutation(
        &self,
        user: Uuid,
        device_id: Uuid,
        spaces: &[Uuid],
        m: CheckinMutation,
    ) -> anyhow::Result<Outcome> {
        let _guard = self.write_lock.lock().await;
        if m.id <= self.store.last_mutation_id(device_id).await? {
            return Ok(Outcome::status(Status::Duplicate));
        }
        let at = self.clock.receive(&m.at);
        let result = async {
            match (m.op, m.target) {
                (Op::Delete, _) => {
                    if let Some(stored) = self.store.checkins_by_id(&[m.checkin_id]).await?.pop() {
                        let habit = self.store.get(stored.item_id, false).await?;
                        if !habit.is_some_and(|h| spaces.contains(&h.space_id)) {
                            return Err(ContentError::NotFound);
                        }
                    }
                    Ok(match self.remove_checkin_inner(m.checkin_id, &at).await? {
                        Removal::Superseded => Status::Superseded,
                        Removal::Done | Removal::Missing => Status::Applied,
                    })
                }
                (_, Some((habit, day, change))) => {
                    if self.store.is_deleted(habit).await? {
                        return Ok(Status::Deleted);
                    }
                    if !self.checkin_owner(habit).await.is_ok_and(|h| spaces.contains(&h.space_id)) {
                        return Err(ContentError::NotFound);
                    }
                    Ok(match self.set_checkin_inner(habit, day, change, user, &at).await? {
                        Some(_) => Status::Applied,
                        None => Status::Superseded,
                    })
                }
                (_, None) => {
                    Err(ContentError::invalid("invalid_mutation", "A check-in needs `item_id` and `day` in `fields`."))
                }
            }
        }
        .await;
        let outcome = match result {
            Ok(status) => Outcome::status(status),
            Err(ContentError::Internal(e)) => return Err(e),
            Err(error) => Outcome { error: Some(error), ..Outcome::status(Status::Rejected) },
        };
        self.store.set_last_mutation_id(device_id, m.id).await?;
        Ok(outcome)
    }
}

/// A habit expected on a day, with that day's check-in.
pub struct Due {
    pub habit: Item,
    pub checkin: Option<Checkin>,
    /// "Times per period" habits: (done, target) in the day's period.
    pub progress: Option<(u32, u32)>,
}

/// The rules' view of a habit; `None` if its stored schedule can't be read.
fn definition(habit: &Item) -> Option<HabitDef> {
    let schedule = match (&habit.recurrence_rule, habit.times, habit.period) {
        (Some(_), ..) => Schedule::Days(habit.rule()?),
        (None, Some(times), Some(period)) => Schedule::Times(times, period),
        _ => return None,
    };
    Some(HabitDef { schedule, starts_on: habit.starts_on?, archived: habit.archived })
}

fn log_of(checkins: &[Checkin], goal: Option<u32>) -> Log {
    checkins.iter().map(|c| (c.day, streaks::mark(c.state == CheckinState::Done, c.amount, goal))).collect()
}

impl Content {
    /// The habits in `spaces` due on `day`, by title.
    pub async fn due_habits(&self, spaces: Vec<Uuid>, day: Date, week_start: Weekday) -> Result<Vec<Due>> {
        let filter = Filter { spaces, kind: Some(Kind::Habit), archived: Some(false), ..Filter::default() };
        let mut habits = self.store.list(&filter).await?;
        super::dates::sort_by_title(&mut habits);
        let mut due = Vec::new();
        for habit in habits {
            let Some(def) = definition(&habit) else { continue };
            // A month around the day covers any period it's in.
            let from = day.first_of_month().checked_sub(jiff::ToSpan::days(7)).unwrap_or(day);
            let to = day.last_of_month().checked_add(jiff::ToSpan::days(7)).unwrap_or(day);
            let checkins = self.store.checkins_of(habit.id, Some(from), Some(to)).await?;
            let log = log_of(&checkins, habit.goal);
            if !streaks::is_due(&def, &log, day, week_start) {
                continue;
            }
            let progress = streaks::period_progress(&def, &log, day, week_start);
            let checkin = checkins.into_iter().find(|c| c.day == day);
            due.push(Due { habit, checkin, progress });
        }
        Ok(due)
    }

    /// A habit's streaks and stats over `from`..=`to`, as of `today`.
    pub async fn habit_stats(
        &self,
        habit: &Item,
        from: Option<Date>,
        to: Option<Date>,
        today: Date,
        week_start: Weekday,
    ) -> Result<Stats> {
        let def = definition(habit).ok_or_else(|| {
            ContentError::invalid(
                "invalid_habit",
                "This habit's schedule can't be read: set `recurrence_rule` or `times`.",
            )
        })?;
        let checkins = self.store.checkins_of(habit.id, None, None).await?;
        let log = log_of(&checkins, habit.goal);
        Ok(streaks::stats(&def, &log, from.unwrap_or(def.starts_on), to.unwrap_or(today), today, week_start))
    }
}
