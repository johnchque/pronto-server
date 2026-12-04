# Pronto server

Self-hostable Rust server (axum, sqlx/Postgres) for tasks, events and notes.
The Markdown vault is the source of truth; databases are caches or accounts.

Read before changing code:
- `docs/CONVENTIONS.md`: how code is written here, with checklists for adding
  properties, filters and endpoints. Follow it; update it in the same change
  if a convention changes.
- `docs/ARCHITECTURE.md`: design decisions and the roadmap (milestones M0…).
- `docs/VAULT_FORMAT.md`: the file format contract.
- `docs/CLIENT_GUIDE.md`: what apps rely on. Update it (and its Changes
  list) whenever API behaviour changes.

Key rules (details in CONVENTIONS.md):
- The server never shapes screens: resource endpoints with filters only.
- Each kind (project/task/event/note) has its own typed API schemas.
- File system access only inside `content::blocking`; re-read files before writing.
- Never destroy user data: trash instead of delete, keep unknown properties.
- Before 1.0: no migrations (edit `migrations/0001_init.sql` in place).
- M6.5 is in progress: the database is becoming the source of truth and the
  server stops writing files. Plan and status: `docs/M6.5_DATABASE.md`.
- Sync: every write goes through `Content`'s `*_inner` methods so it's logged
  and clock-stamped; conflicts are per field, latest edit wins, text never lost.

Done means CI passes (tests need Postgres: `docker compose -f compose.dev.yaml up -d`):
```sh
cargo fmt --all --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked                       # after API changes first: UPDATE_OPENAPI=1 cargo test --test openapi
```
UI changes (e.g. `examples/showcase`) must be checked in a real browser.
