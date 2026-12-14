# Vault format (v1)

How Pronto data looks as Markdown files: in the apps' local copies (the Mac
and Android apps keep a vault on the device) and in `pronto export` /
`pronto import`. The server itself stores everything in its database and has
no files (since M9).

This document is the contract for every app that keeps files, so a vault
written by one app reads correctly in another, and in a text editor. The
format is designed to read naturally in Obsidian (properties work with Bases
and Dataview). The server's implementation (for import/export) is in
`crates/pronto-server/src/vault/`; its tests are useful examples.

## Layout

```text
vault/
  <space>/                       one folder per space
    Inbox/                       default home for items without a project
      Call dentist.md
    work/                        a project folder…
      _project.md                …because this file has `type: project`
      Fix login bug.md           task in project "Work"
      Sprint review.md           event in project "Work"
      Docs/Architecture.md       note in project "Work" (any depth)
      website/                   nested project
        _project.md
        Launch.md
    attachments/…                non-Markdown files are kept, not indexed
```

Rules:

- A **project** is defined by a Markdown file with `type: project`. Its folder
  is the project folder. Its frontmatter holds the project's metadata (title,
  color, tags, your own properties) and its body is the project's overview
  doc. Pronto names this file `_project.md`, but any file name works (e.g. a
  folder note `Home/Home.md`).
- Pronto names a new project's folder with a **slug** of its title
  (`Trip to Lisbon` → `trip-to-lisbon`, clashes → `trip-to-lisbon-2`). The
  folder keeps that name when the project is renamed, so renames never move
  files. Moving a project into another project moves its folder.
- An item belongs to the **nearest ancestor project folder**. Outside any
  project folder → no project. Pronto puts new project-less items in `Inbox/`,
  but you may move files anywhere.
- Folders and files starting with `.` (e.g. `.obsidian`, `.git`, `.trash`) are
  ignored.
- When an app deletes an item, it should move the file (or a project's whole
  folder) to `<space>/.trash/`, like Obsidian does, so it can be restored.
- An app adds an `id` to files that have none (touching only that line). If
  two files share an id, the oldest keeps it and the copy gets a new one.
- File location carries meaning only through these rules. Moving a file
  between projects moves the item.

## Files

UTF-8 Markdown, optionally starting with YAML frontmatter between `---` lines.

```markdown
---
id: 0193a1f2-7c4e-7b3a-9d10-5f2e8c1a4b6d
type: task
status: todo
priority: high
due: 2026-12-05
scheduled: 2026-12-04T09:00
duration: 1h30m
tags:
  - errands
created: 2026-12-02T22:40:00Z
---
Bring the insurance card.

- [ ] checklist items in the body are just Markdown
```

### Title

- **Projects:** the `title` property, which Pronto always writes. Without
  one, the folder name.
- **Tasks, events, notes:** the **file name** without `.md`. Renaming renames
  the file. Characters that can't be used in file names
  (`/ \ : * ? " < > | # ^ [ ]`) are replaced; when that changes the title, the
  real title is stored in a `title` property. Two items with the same title in
  one folder get `Title (2).md`.

### Properties

Names follow the API (iCalendar / JSCalendar, see CLIENT_GUIDE "Dates and
times"). Files written before M14 used older names (`scheduled`,
`timezone`, `repeat`, `repeat_from`, `occurrence`, `skip`, `completed`,
`created`; a task's `duration`; an event's inclusive `end`): they are still
read, and Pronto writes the new names.

| Property    | Applies to      | Value                                                     |
|-------------|-----------------|-----------------------------------------------------------|
| `id`        | all             | UUID (v7 when created by Pronto). Missing → an app assigns one and writes it back; `pronto import` (which never writes) derives one from the file's path instead. |
| `type`      | all             | `project` · `task` · `event` · `note` · `habit`. Missing → `note`. |
| `title`     | all             | Always for projects; otherwise only when the file name can't hold the title. |
| `status`    | task            | `todo` (default) · `done` · `cancelled`                   |
| `priority`  | task            | `urgent` · `high` · `medium` · `low`. Missing → none.     |
| `start`     | task, event     | date (all day) or local date-time. Tasks: when you plan to work on it. |
| `due`       | task            | deadline (date or local date-time)                        |
| `time_zone` | task, event     | IANA zone, e.g. `Europe/Berlin`. Missing → floating local time. |
| `duration`  | event           | how long: `1h`, `90m`, `3d`, or ISO 8601 (`PT1H30M`, `P3D`). The end is `start + duration` (exclusive). Missing → a day for all-day events, else zero. |
| `estimated_duration` | task   | how long it takes: `45m`, `2h`, `1h30m` (a plain number means minutes; at most one week). With a `start` time it's a block in the calendar; without one, an estimate. Missing → not set. |
| `completed_at` | task         | when it was done or cancelled (`…Z`)                      |
| `recurrence_rule` | task, event | iCalendar RRULE, e.g. `FREQ=WEEKLY;BYDAY=MO`. A repeating task needs `start` or `due`. |
| `recurrence_from` | task      | `schedule` (default) · `completion`: the next date counts from the day it was done |
| `recurrence_id` | task, event | Repeating task: the rule date the open task stands for (missing → its date). Override event: the original start it replaces. |
| `excluded_recurrence_ids` | event | repeating event: list of original starts that don't happen (iCal EXDATE) |
| `recurrence_dates` | event    | repeating event: list of extra one-off occurrences (iCal RDATE) |
| `series`    | event           | `id` of the repeating event this one replaces one occurrence of (with `recurrence_id`) |
| `uid`       | task, event     | the iCalendar UID, when it isn't the `id` (items from other calendars) |
| `done`      | task            | repeating task: list of days it was done, e.g. `[2027-01-04, 2027-01-11]` |
| `skipped`   | task            | repeating task: list of days it was skipped               |
| `parent`    | task            | `id` of the parent task (subtasks)                        |
| `section`   | task, event, note, habit | section name inside the project                  |
| `location`  | event           | free text                                                 |
| `color`     | project         | `#RRGGBB`                                                 |
| `sections`  | project         | list of section names, in display order                   |
| `tags`      | all             | list of strings (Obsidian `tags`)                         |
| `created_at` | all            | when it was created (`…Z`)                                |
| `habit`     | habit           | the schedule: an RRULE (`FREQ=WEEKLY;BYDAY=MO,WE,FR`) or times per period (`3/week`, `10/month`). Missing → daily. |
| `goal`      | habit           | an amount per day, e.g. `8`                               |
| `unit`      | habit           | the goal's unit, e.g. `glasses`                           |
| `starts`    | habit           | the first day it counts (date). Missing → `created_at`, else the first logged day. |
| `archived`  | habit           | `true`: paused or finished; kept, never due               |

**Unknown properties are preserved** when Pronto rewrites a file, so you can
add your own.

### Dates and times

- Date: `2026-12-05` (all day).
- Local date-time: `2026-12-05T09:00:00` (`2026-12-05T09:00` is read too).
  In the file's `time_zone`; without one it's *floating*: 09:00 wherever you
  are, which is what you usually want for tasks.
- Instants (`created_at`, `completed_at`): `2026-12-02T22:40:00Z`. An instant
  written by hand in `start` or `due` (`…Z`, `…+01:00`) is read as local
  time in `time_zone` (UTC if the file has none, and the item gets
  `time_zone: UTC`).

### Body

Free Markdown. For tasks and events it's the description; for notes and
projects it's the document itself.

A habit's check-ins are a `## Log` section at the end of its body, one line
per day, oldest first: `done` or `skipped`, an optional amount, and an
optional note after `: `.

```markdown
---
type: habit
habit: 3/week
goal: 30
unit: minutes
starts: 2026-11-30
---
Easy pace, after work.

## Log
- 2026-11-30 done 35: by the river
- 2026-12-02 skipped: sick
- 2026-12-03 done
```

If a log line can't be read, `pronto import` leaves the whole log in the
body (nothing is lost) and reports the line.
