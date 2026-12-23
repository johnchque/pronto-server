# Pronto server

Self-hostable Rust server (axum, sqlx/Postgres) for tasks, events and notes.
Postgres is the source of truth; the server has no files. Apps keep their own
copies (Markdown vaults on Mac/Android) and sync through the API.

Read before changing code:
- `docs/DECISIONS.md`: why it's built this way, then the conventions and
  checklists for adding properties, filters and endpoints. Follow them. A
  changed decision gets a new entry instead of an edited one; a changed
  convention is updated in the same change.
- `docs/ARCHITECTURE.md`: how it's structured, including the vault format
  (the Markdown files the apps keep, and import/export).
- `docs/ROADMAP.md`: every milestone, done, in progress and planned.
- `docs/CLIENT_GUIDE.md`: what apps rely on, with the endpoint table. Update
  it whenever API behaviour changes; list breaking changes in the
  milestone's plan.
- `docs/DEPLOY.md`: running it (compose, Koyeb + Aiven, backups, upgrades).

Key rules (details in DECISIONS.md):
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
- Plans: `docs/plans/` holds designs for work not finished yet. When a
  milestone is done, move its decisions into DECISIONS.md, mark it done in
  ROADMAP.md, and delete the plan.
- Run one server instance per database (see ARCHITECTURE.md, "Running one
  instance").

Done means CI passes (tests need Postgres: `docker compose -f compose.dev.yaml up -d`):
```sh
cargo fmt --all --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked                       # after API changes first: UPDATE_OPENAPI=1 cargo test --test openapi
```
UI changes (e.g. `examples/showcase`) must be checked in a real browser.
