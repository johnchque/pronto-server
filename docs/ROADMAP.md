# Roadmap

What Pronto can do, and what comes next. Each milestone ends with something
usable and tested. Why things were built the way they were is in
[DECISIONS.md](DECISIONS.md). A milestone that needs design work gets a plan
in [plans/](plans/) before it starts, and the plan is deleted once its
decisions are in DECISIONS.md (git keeps it).

## Done

M0 to M8 kept the data as Markdown files on the server, with a SQLite index.
M9 moved it into Postgres, with the files on the devices
([decision 2](DECISIONS.md#2-the-database-is-the-source-of-truth-files-live-on-the-devices-5-dec-2026-m9)).

| # | Milestone | Usable when |
| --- | --- | --- |
| M0 | Foundation: vault format, server skeleton, Docker | `docker compose up` serves `/api/v1/server` |
| M1 | Accounts: signup and login, a token per device, a personal space on signup | Log in from two devices, revoke one |
| M2 | Content API: create, read, update and delete projects, tasks, events and notes | Create a task with curl |
| M3 | Views and search: inbox, today, upcoming, per project, full-text search | "What's due this week?" is one request |
| M4 | Developer experience: OpenAPI spec, CI (tests and image build), API tests through HTTP | Kotlin and Swift clients generate from the spec |
| M5 | Hardening: request ids, logs, timeouts, compression, security headers, ETag / If-Match | Two devices can't silently overwrite each other |
| M6 | Resource API: `/projects`, `/tasks`, `/events`, `/notes` with typed schemas, filters and pagination, replacing the view endpoints | Apps get exact types and build their own screens |
| M7 | Sync: change log, per-field clocks (HLC), push and pull, conflict copies for text, live events (SSE) | Offline edits on two devices merge correctly |
| M8 | First app on top of M1–M7 | Daily use on one device, plus web and curl |
| M9 | Postgres: data as rows, files on the devices, delete markers, user settings, `pronto import` / `export` | Two devices sync with no files on the server |
| M11 | Sharing: shared spaces, members with roles (owner, editor, contributor), moving projects between spaces | Your partner edits a shared project |
| M12 | Repeating tasks and events (RFC 5545 rules): completing moves a task to its next date, with a history of check-ins; one occurrence of an event can be moved or skipped | A weekly task comes back next week when completed |
| M13 | Habits: a fifth kind with a schedule, an optional goal, daily check-ins, streaks and stats computed on the server | Check in on the phone, see the streak on the Mac |

M10's done items: a limit on password checks at once, event streams that
end on shutdown, dependency checks in CI (`cargo-deny`, Dependabot),
`/readyz`, `kind` as the discriminator in the spec, `jiff` instead of
`chrono`, the AGPL license.

## In progress

| # | Milestone | What's left |
| --- | --- | --- |
| M10 | Hardening after the architecture review | **Admin resets a password** (`POST /admin/users/{id}/password`, logging out that user's devices): without email, a forgotten password locks someone out for good. **Delete your account, download your data** (`DELETE /me`, `GET /me/export` as a zip of the vault, `DELETE /admin/users/{id}`), for GDPR access, portability and erasure; the last admin can't delete themselves. Optional: move `crates/pronto-server/` to the repository root. |
| M14 | Consistency and standards alignment: one time model, calendar names, breaking for apps once. [Plan](plans/m14-standards.md) | Done on the server (14 Dec 2026). The Android and Mac apps still have to adopt the renames. |

## Planned

| # | Milestone | Usable when |
| --- | --- | --- |
| M15 | Calendars: a private read-only feed for Apple and Google Calendar (`webcal://`), and importing other calendars by their iCal address. [Plan](plans/m15-calendars.md) | Pronto items show in Apple and Google Calendar; your Google events show in Pronto |
| M16 | Reminders: stored on items ("15 minutes before"); each app schedules its own notifications | A reminder set on the phone rings on the Mac too |
| M17 | Attachments. First a storage decision: Postgres (simple, small files) or EU object storage (photos, PDFs) | A photo on a task syncs to every device |
| – | Enterprise readiness: audit log, token lifetime, metrics, single sign-on, signed releases, several instances. [Plan](plans/enterprise-readiness.md) | A company can rely on it |

**Apps**, in their own repositories, built from
[CLIENT_GUIDE.md](CLIENT_GUIDE.md): Android (in progress), macOS (with a
local vault it watches, so edits in Obsidian sync), and web.

**Later, not planned yet:** CalDAV (two-way with Apple Calendar and
Reminders), a three-way merge for note bodies, invite links, server push
notifications, import from Todoist.

## Old milestone numbers

Milestones were renumbered to whole numbers in December 2026; git history
uses the old numbers: M4.5 → M5, M4.6 → M6, M5 → M7, M6 → M8, M6.5 → M9,
M6.6 → M10, M7 → M11, M8 → M12, M8.5 → M13, M8.6 → M15, M9 → M16,
M10 → M17.
