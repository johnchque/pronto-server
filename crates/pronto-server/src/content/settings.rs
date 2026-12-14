//! A user's settings (theme, time zone, first day of the week), synced
//! across their devices.
//!
//! Settings merge like item fields: each one remembers when it was last
//! written, and the latest edit wins, whichever device syncs first.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::hlc::Hlc;
use super::patch::{Nullable, nullable};
use super::store::SettingsRow;
use super::{Content, ContentError, Result};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum Theme {
    /// Follow the device.
    #[default]
    System,
    Light,
    Dark,
}

impl Theme {
    fn as_str(self) -> &'static str {
        match self {
            Theme::System => "system",
            Theme::Light => "light",
            Theme::Dark => "dark",
        }
    }

    fn parse(s: &str) -> Self {
        match s {
            "light" => Theme::Light,
            "dark" => Theme::Dark,
            _ => Theme::System,
        }
    }
}

/// The first day of the week: for "times a week" habits and week views.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum WeekStart {
    /// ISO weeks.
    #[default]
    Monday,
    Sunday,
}

impl WeekStart {
    fn as_str(self) -> &'static str {
        match self {
            WeekStart::Monday => "monday",
            WeekStart::Sunday => "sunday",
        }
    }

    fn parse(s: &str) -> Self {
        if s == "sunday" { WeekStart::Sunday } else { WeekStart::Monday }
    }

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
    pub timezone: Option<String>,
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
                timezone: None,
                etag: "0".into(),
                updated_at: None,
                seq: 0,
            },
            Some(r) => Settings {
                theme: Theme::parse(&r.theme),
                week_start: WeekStart::parse(&r.week_start),
                timezone: r.timezone.clone(),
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
    pub timezone: Nullable<String>,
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
        if let Some(Some(tz)) = &patch.timezone
            && jiff::tz::TimeZone::get(tz).is_err()
        {
            return Err(ContentError::invalid(
                "invalid_timezone",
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
        let mut row = stored.unwrap_or(SettingsRow {
            theme: Theme::System.as_str().into(),
            timezone: None,
            theme_clock: None,
            timezone_clock: None,
            week_start: WeekStart::Monday.as_str().into(),
            week_start_clock: None,
            seq: 0,
            version: 0,
            updated_at: jiff::Timestamp::now(),
        });
        // Latest edit wins; an equal clock is the same edit arriving again.
        let newer =
            |clock: &Option<String>| clock.as_deref().and_then(|c| c.parse::<Hlc>().ok()).is_none_or(|c| c < at);
        let (mut ignored, mut written) = (Vec::new(), false);
        if let Some(theme) = patch.theme {
            if newer(&row.theme_clock) {
                row.theme = theme.unwrap_or_default().as_str().into();
                row.theme_clock = Some(at.to_string());
                written = true;
            } else {
                ignored.push("theme");
            }
        }
        if let Some(timezone) = patch.timezone {
            if newer(&row.timezone_clock) {
                row.timezone = timezone.map(|tz| tz.trim().to_owned()).filter(|tz| !tz.is_empty());
                row.timezone_clock = Some(at.to_string());
                written = true;
            } else {
                ignored.push("timezone");
            }
        }
        if let Some(week_start) = patch.week_start {
            if newer(&row.week_start_clock) {
                row.week_start = week_start.unwrap_or_default().as_str().into();
                row.week_start_clock = Some(at.to_string());
                written = true;
            } else {
                ignored.push("week_start");
            }
        }
        if !written {
            return Ok(SettingsOutcome { settings: current, ignored, written });
        }
        let saved = self.store.save_settings(user, &row).await?;
        self.notify(super::Changed::Settings(user));
        Ok(SettingsOutcome { settings: Settings::from_row(Some(&saved)), ignored, written })
    }
}
