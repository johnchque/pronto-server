# M15: Working with Apple Calendar and Google Calendar

**Status:** Planned. Depends on M12 (recurring tasks and events) and M14
([standards alignment](m14-standards.md)), which simplifies the mapping
below (no end-date conversion, `uid`, `RDATE`).
Researched in December 2026; sources at the end.

## Why

People already live in Apple Calendar and Google Calendar. Pronto should
show up there, and their calendars should show up in Pronto, without moving
anyone's data into Google.

## Pronto and iCalendar

Calendars speak **iCalendar (RFC 5545)**, and Pronto's model was built close
to it, so most of the mapping is direct:

| Pronto | iCalendar | Notes |
|---|---|---|
| Event (`start`, `duration`, `time_zone`, `location`) | `VEVENT` (`DTSTART`, `DURATION`, `TZID`, `LOCATION`) | Direct (M14) |
| Task (`start`, `due`, `estimated_duration`, `status`, `priority`, `completed_at`, `parent_id`) | `VTODO` (`DTSTART`, `DUE`, `DURATION`, `STATUS`, `PRIORITY`, `COMPLETED`, `RELATED-TO`) | Priority: urgent 1, high 3, medium 5, low 9 |
| `recurrence_rule`, `excluded_recurrence_ids`, `recurrence_dates`, `recurrence_id` | `RRULE`, `EXDATE`, `RDATE`, `RECURRENCE-ID` | Direct (M12, M14) |
| Date / local time + `time_zone` / instants (`_at`) | `VALUE=DATE` / `TZID` or floating / UTC | Same forms |
| `uid` | `UID` | The `id` unless imported |
| `tags` | `CATEGORIES` | |
| Project | a calendar (in a feed: one per project, or one for everything) | |
| Note | `VJOURNAL` | Hardly any app shows journals: not exported |
| Habit (M13) | — | No standard: only as an optional recurring reminder |

Time zones: `TZID` with IANA names is what Apple and Google read. RFC 5545
asks for a `VTIMEZONE` block per zone; generate it (from jiff's time zone
data) if a client needs it, otherwise IANA names alone.

## The options, and what we do

### 1. Calendar feed: Pronto → calendar apps (do)

A private subscription URL per user, read-only:
`https://…/api/v1/calendar/<secret>.ics` (`webcal://` for one-click
subscribe).

- **Contents:** events, and tasks with a `start` time as time blocks
  (`VEVENT`s, because calendar apps don't show `VTODO`s from feeds), with
  their recurrence rules and exceptions.
- **Scope:** all your spaces, or one space or project per feed.
- **Secret URL:** a long random token in the path (calendar apps can't send
  headers), shown once, revocable and replaceable in settings. It's
  read-only access, like the "secret address" Google offers.
- **Freshness:** Apple Calendar lets the user refresh every 5 minutes to
  weekly. Google Calendar decides by itself: often 12–24 hours, with no
  setting, and it ignores refresh hints. Say so in the apps.
- **Done when:** a feed URL added to Apple Calendar and Google Calendar shows
  events, timed tasks and repeating events (with a skipped and a moved
  occurrence) correctly, including all-day multi-day events.

### 2. Calendar import: other calendars → Pronto (do)

Add a calendar by its iCal address (Google's "secret address in iCal
format", iCloud's public link, any `.ics` URL). Pronto fetches it every few
minutes and shows its events in the apps, next to tasks, read-only (as
Routine or Akiflow do).

- Stored as read-only events in a space, marked with their source calendar
  and the source `UID`; changed and removed events follow the source.
- Repeating events expand with the M12 engine, so they appear in `/events`
  lists like Pronto's own.
- The fetch runs on the server (one place, all devices get it through sync),
  with a size limit, a timeout and conditional requests (ETag).
- **Done when:** a Google Calendar and an iCloud calendar show up in
  `/events` and sync to the apps, and edits at the source arrive within one
  fetch interval.

### 3. CalDAV server: two-way with Apple (later, if wanted)

Pronto as a calendar server: Apple Calendar and Reminders add it as an
account and edit both ways; Android via DAVx⁵ (whose calendars also show in
the Google Calendar app). Google Calendar on the web can't add CalDAV
servers.

Big: WebDAV discovery, `PROPFIND`/`REPORT`, sync reports, app-specific
passwords. Rust libraries exist but are young (`dav-server`, `mailrs-dav`;
the latter lacks time-range queries). There's at least one unanswered
report of macOS CalDAV breaking after an update in 2026. Decide when 1 and 2
are in use.

### 4. Google Calendar API: two-way with Google (not planned)

The only way to edit Pronto items from Google's own apps, but it sends data
to Google (against Pronto's EU-sovereignty goal), and each self-hoster needs
their own Google Cloud project or a verified app for calendar access.

## What M12 must do for this

Recorded on the roadmap as part of M12:

- Implement `RRULE` as RFC 5545 defines it (the subset Pronto uses), so
  rules round-trip with any calendar.
- **Single occurrences:** "change or delete only this one" for repeating
  tasks and events, stored the iCal way (`EXDATE` for skipped occurrences,
  an override keyed by the original start for changed ones, like
  `RECURRENCE-ID`), plus "this and following" by ending the rule (`UNTIL`)
  and starting a new one.
- Lists (`/events?from=…&to=…`, task date filters) expand repeating items
  into occurrences within the range, with the time zone rules that already
  exist.

## Sources

- [Google Calendar ICS refresh rate](https://usecarly.com/blog/google-calendar-ics-refresh-rate/)
- [Why subscribed calendars don't update instantly](https://nocal.app/help/ics-and-subscriptions/why-subscribed-calendars-dont-update-instantly)
- [Subscribe in Google Calendar link for an ICS feed](https://til.simonwillison.net/ics/google-calendar-ics-subscribe-link)
- [Google CalDAV API guide](https://developers.google.com/calendar/caldav/v2/guide)
- [DAVx⁵ tested with Google](https://www.davx5.com/tested-with/google/)
- [Proton Calendar and CalDAV (Mailfence)](https://blog.mailfence.com/proton-calendar-support-caldav/)
- [Atlassian: Team Calendars in Google Calendar on Android](https://support.atlassian.com/confluence-cloud/docs/subscribe-to-team-calendars-from-google-calendar-android/)
- [Self-hosted alternatives to iCloud Calendar](https://selfhosting.sh/replace/icloud-calendar/)
- [Tududi CalDAV docs](https://raw.githubusercontent.com/chrisvel/tududi/main/docs/11-caldav-sync.md)
- [Apple Community: CalDAV stopped working after a macOS update](https://discussions.apple.com/thread/256263715)
- [dav-server CalDAV](https://docs.rs/crate/dav-server/0.11.0/source/README.CalDAV.md)
- [mailrs-dav](https://docs.rs/crate/mailrs-dav/1.1.0)
