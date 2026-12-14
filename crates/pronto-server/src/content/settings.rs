//! A user's settings (theme, time zone, first day of the week), synced
//! across their devices.
//!
//! Settings merge like item fields: each one remembers when it was last
//! written, and the latest edit wins, whichever device syncs first.

use serde::Deserialize;

use crate::model::keyword_enum;
use uuid::Uuid;

use super::hlc::Hlc;
use super::patch::{Nullable, nullable};
use super::store::SettingsRow;
use super::{Content, ContentError, Result};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Theme {
    /// Follow the device.
    #[default]
    System,
    Light,
    Dark,
}

keyword_enum!(Theme { System => "system", Light => "light", Dark => "dark" });

/// The first day of the week: for "times a week" habits and week views.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum WeekStart {
    /// ISO 8601 weeks.
    #[default]
    Monday,
    Sunday,
}

keyword_enum!(
    "The first day of the week: for \"times a week\" habits and week views."
    WeekStart { Monday => "monday", Sunday => "sunday" });

impl WeekStart {
    pub fn weekday(self) -> jiff::civil::Weekday {
        match self {
            WeekStart::Monday => jiff::civil::Weekday::Monday,
            WeekStart::Sunday => jiff::civil::Weekday::Sunday,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Settings {
    pub theme: Theme,
    pub week_start: WeekStart,
    /// IANA name, e.g. `Europe/Berlin`. `None`: not set.
    pub time_zone: Option<String>,
    /// Changes on every write; for `If-Match`.
    pub etag: String,
    /// When they last changed; `None` if never.
    pub updated_at: Option<jiff::Timestamp>,
    /// Change number of the last write (0: never written). Pulls include the
    /// settings when this is after the device's cursor.
    pub seq: i64,
}

impl Settings {
    fn from_row(row: Option<&SettingsRow>) -> Self {
        match row {
            None => Settings {
                theme: Theme::System,
                week_start: WeekStart::Monday,
                time_zone: None,
                etag: "0".into(),
                updated_at: None,
                seq: 0,
            },
            Some(r) => Settings {
                theme: r.theme.parse().unwrap_or_default(),
                week_start: r.week_start.parse().unwrap_or_default(),
                time_zone: r.time_zone.clone(),
                etag: r.version.to_string(),
                updated_at: Some(r.updated_at),
                seq: r.seq,
            },
        }
    }
}

/// A change to settings: absent = keep, `null` = back to the default.
#[derive(Debug, Default, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SettingsPatch {
    #[serde(default, deserialize_with = "nullable")]
    pub theme: Nullable<Theme>,
    #[serde(default, deserialize_with = "nullable")]
    pub time_zone: Nullable<String>,
    #[serde(default, deserialize_with = "nullable")]
    pub week_start: Nullable<WeekStart>,
}

/// What a settings change did.
#[derive(Debug)]
pub struct SettingsOutcome {
    pub settings: Settings,
    /// Fields that had a newer edit already and were left alone.
    pub ignored: Vec<&'static str>,
    /// Whether anything was written.
    pub written: bool,
}

impl Content {
    pub async fn settings(&self, user: Uuid) -> Result<Settings> {
        Ok(Settings::from_row(self.store.settings(user).await?.as_ref()))
    }

    /// Change `user`'s settings. `at` is when the edit was made on a device
    /// (sync push); without it, now. `if_match` works as for items.
    pub async fn update_settings(
        &self,
        user: Uuid,
        patch: SettingsPatch,
        if_match: Option<&str>,
        at: Option<&Hlc>,
    ) -> Result<SettingsOutcome> {
        if let Some(Some(tz)) = &patch.time_zone
            && jiff::tz::TimeZone::get(tz).is_err()
        {
            return Err(ContentError::invalid(
                "invalid_time_zone",
                format!("Unknown time zone {tz:?}; use a name like Europe/Berlin."),
            ));
        }
        let _guard = self.write_lock.lock().await;
        let stored = self.store.settings(user).await?;
        let current = Settings::from_row(stored.as_ref());
        if if_match.is_some_and(|expected| expected != current.etag) {
            return Err(ContentError::Conflict);
        }
        let at = match at {
            Some(at) => self.clock.receive(at),
            None => self.clock.now(),
        };
        let clocks = self.store.setting_clocks(user).await?;
        let mut row = stored.unwrap_or(SettingsRow {
            theme: Theme::System.as_str().into(),
            time_zone: None,
            week_start: WeekStart::Monday.as_str().into(),
            seq: 0,
            version: 0,
            updated_at: jiff::Timestamp::now(),
        });
        // Latest edit wins, per setting; an equal clock is the same edit
        // arriving again.
        let (mut ignored, mut written) = (Vec::new(), Vec::new());
        let mut set = |field: &'static str, apply: &mut dyn FnMut(&mut SettingsRow)| {
            if clocks.get(field).is_none_or(|c| *c < at) {
                apply(&mut row);
                written.push(field);
            } else {
                ignored.push(field);
            }
        };
        if let Some(theme) = patch.theme {
            set("theme", &mut |r| r.theme = theme.unwrap_or_default().as_str().into());
        }
        if let Some(time_zone) = &patch.time_zone {
            set("time_zone", &mut |r| {
                r.time_zone = time_zone.as_ref().map(|tz| tz.trim().to_owned()).filter(|tz| !tz.is_empty());
            });
        }
        if let Some(week_start) = patch.week_start {
            set("week_start", &mut |r| r.week_start = week_start.unwrap_or_default().as_str().into());
        }
        if written.is_empty() {
            return Ok(SettingsOutcome { settings: current, ignored, written: false });
        }
        let saved = self.store.save_settings(user, &row, &written, &at).await?;
        self.notify(super::Changed::Settings(user));
        Ok(SettingsOutcome { settings: Settings::from_row(Some(&saved)), ignored, written: true })
    }
}
