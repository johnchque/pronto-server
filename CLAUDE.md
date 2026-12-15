# Pronto server

Self-hostable Rust server (axum, sqlx/Postgres) for tasks, events and notes.
Postgres is the source of truth; the server has no files. Apps keep their own
copies (Markdown vaults on Mac/Android) and sync through the API.

Read before changing code:
- `docs/CONVENTIONS.md`: how code is written here, with checklists for adding
  properties, filters and endpoints. Follow it; update it in the same change
  if a convention changes.
- `docs/ARCHITECTURE.md`: design decisions and the roadmap (milestones M0…).
- `docs/VAULT_FORMAT.md`: the file format for the apps and import/export.
- `docs/DEPLOY.md`: running it (compose, Koyeb + Aiven, backups, upgrades).
- `docs/CLIENT_GUIDE.md`: what apps rely on. Update it (and its Changes
  list) whenever API behaviour changes.

Key rules (details in CONVENTIONS.md):
- The server never shapes screens: resource endpoints with filters only.
- Each kind (project/task/event/note/habit) has its own typed API schemas.
- Every write is one transaction (row + change log + field clocks) through
  `Content`'s `*_inner` methods and `Store::save`/`delete`; never write items
  any other way. Conflicts are per field, latest edit wins, text never lost.
- Deletes are final on the server and leave markers (cleared after
  `PRONTO_TOMBSTONE_DAYS`); unknown properties are kept in `extra`.
- Schema changes are new numbered migrations (`migrations/0002_…`, …;
  `0001_init.sql` is the published baseline): a
  deployed server has real data. Never edit an applied migration.
- Plans: `docs/plans/` (upcoming: M10 hardening after the review, M14
  standards alignment, M15 Apple/Google Calendar, enterprise readiness;
  done: M12 recurrence, M13 habits).
- Decisions and why: `docs/decisions/` (0001: the server stores data in
  Postgres; files live on the devices).
- Run one server instance per database (see ARCHITECTURE.md, "Running one
  instance").

Done means CI passes (tests need Postgres: `docker compose -f compose.dev.yaml up -d`):
```sh
cargo fmt --all --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked                       # after API changes first: UPDATE_OPENAPI=1 cargo test --test openapi
```
UI changes (e.g. `examples/showcase`) must be checked in a real browser.
