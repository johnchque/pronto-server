# Vault format (v1)

The vault is the source of truth. This document is the contract: any tool that
reads and writes files following it is a valid Pronto client, including a text
editor. The format is designed to read naturally in Obsidian (properties work
with Bases and Dataview).

## Layout

```text
vault/
  <space>/                       one folder per space
    Inbox/                       default home for items without a project
      Call dentist.md
    Work/                        a project folder…
      Work.md                    …because this file has `type: project`
      Fix login bug.md           task in project "Work"
      Sprint review.md           event in project "Work"
      Docs/Architecture.md       note in project "Work" (any depth)
      Website/                   nested project
        Website.md
        Launch.md
    attachments/…                non-Markdown files are kept, not indexed
```

Rules:

- A **project** is defined by a Markdown file with `type: project`. Its folder
  is the project folder. Pronto writes it as `<Folder>/<Folder>.md`
  ("folder note"), but any filename works.
- An item belongs to the **nearest ancestor project folder**. Outside any
  project folder → no project. Pronto puts new project-less items in `Inbox/`,
  but you may move files anywhere.
- Folders and files starting with `.` (e.g. `.obsidian`, `.git`, `.trash`) are
  ignored.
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
tags:
  - errands
created: 2026-12-02T22:40:00Z
---
Bring the insurance card.

- [ ] checklist items in the body are just Markdown
```

### Title

The title is the **file name** without `.md`. Characters that can't be used in
file names (`/ \ : * ? " < > | # ^ [ ]`) are replaced; when that changes the
title, the real title is stored in a `title` property. Two items with the same
title in one folder get `Title (2).md`.

### Properties

| Property    | Applies to      | Value                                                     |
|-------------|-----------------|-----------------------------------------------------------|
| `id`        | all             | UUID (v7 when created by Pronto). Missing → assigned by the server and written back. |
| `type`      | all             | `project` · `task` · `event` · `note`. Missing → `note`.  |
| `title`     | all             | Only when the file name can't hold the title.             |
| `status`    | task            | `todo` (default) · `done` · `cancelled`                   |
| `priority`  | task            | `urgent` · `high` · `medium` · `low`. Missing → none.     |
| `due`       | task            | deadline (date or datetime)                               |
| `scheduled` | task            | when you plan to work on it (date or datetime)            |
| `completed` | task            | when it was done or cancelled                             |
| `repeat`    | task, event     | iCalendar RRULE, e.g. `FREQ=WEEKLY;BYDAY=MO`              |
| `parent`    | task            | `id` of the parent task (subtasks)                        |
| `section`   | task, event, note | section name inside the project                         |
| `start`     | event           | date (all-day) or datetime                                |
| `end`       | event           | date or datetime; missing → same as start                 |
| `timezone`  | event           | IANA zone, e.g. `Europe/Berlin`. Missing → floating local time. |
| `location`  | event           | free text                                                 |
| `color`     | project         | `#RRGGBB`                                                 |
| `tags`      | all             | list of strings (Obsidian `tags`)                         |
| `created`   | all             | datetime                                                  |

**Unknown properties are preserved** when Pronto rewrites a file, so you can
add your own.

### Dates and times

- Date: `2026-12-05`
- Local ("floating") datetime: `2026-12-05T09:00` or `2026-12-05T09:00:00`.
  Means 09:00 wherever you are, which is what you usually want for tasks.
- Absolute datetime: `2026-12-02T22:40:00Z` or `…+01:00`. Used for `created`
  and `completed`, and for events shared across time zones.

### Body

Free Markdown. For tasks and events it's the description; for notes and
projects it's the document itself.
