# M10: Hardening after the architecture review

**Status:** A1, A2, A4, A5, A6, A7 and B2 done (5 Dec 2026). A3 and B1
open. Items are ticked off here as they land.

The architecture review of December 2026 found the base sound. These are the
remaining improvements, ordered by impact for the work involved. Part A is
small and affects the deployed server directly; part B matters before other
people (e.g. a partner) get accounts; part C is optional.

Every item follows the usual rules (CONVENTIONS.md): tests through HTTP,
`CLIENT_GUIDE.md` updated with a *Changes* entry when apps are affected,
spec refreshed, CI green.

## Part A: quick wins

### A1. Limit concurrent password hashing ✅

**Done.** `auth::Passwords` (in `AppState`): a semaphore, 10 s queue, then
`503 busy` with `Retry-After`; `PRONTO_MAX_PASSWORD_HASHES`. Unit tests check
that 8 hashes never run more than 2 at once, and the busy answer.

**Why.** Login and signup run Argon2, which is slow on purpose (it makes
stolen password hashes hard to crack). Nothing limits how many run at once.
The per-username login limiter doesn't help against made-up usernames, so a
few requests per second can use all of a small instance's CPU (Koyeb's free
instance has 0.1 vCPU) and the server stops answering everyone.

**What.**

- A semaphore around `hash_password` and `verify_password` in `auth.rs`: at
  most 2 run at once, the rest wait in line.
- Waiting has a limit (e.g. 10 s), after which the request gets
  `503` with `Retry-After`, instead of piling up.
- `PRONTO_MAX_PASSWORD_HASHES` (default 2) for bigger machines.

**Done when.** A test runs many logins at once and sees at most 2 hashes
running together; normal logins still work; the setting is in README and
DEPLOY.md.

### A2. End event streams on shutdown ✅

**Done.** `build` returns an `App` with a `Shutdown` handle; `main` triggers
it on SIGTERM/Ctrl-C and event streams end. Measured with the real binary and
an open stream: stopped 0.18 s after SIGTERM.

**Why.** On stop, the server waits for open connections to finish. Event
streams (`/sync/events`) never finish by themselves, so every deploy or
restart hangs until the platform kills the container (usually 10–30 s), and
in-flight requests may be cut off rather than finished.

**What.**

- A shutdown signal shared with the event streams (e.g. a
  `tokio_util::sync::CancellationToken` or a `watch` channel in `AppState`).
- When the server is stopping, each stream ends; apps reconnect (they
  already must, with backoff).

**Done when.** A test opens an event stream, triggers shutdown, and the
stream ends promptly; locally, `docker compose restart pronto` with an open
stream takes about a second, not the full kill timeout.

### A3. Admin can reset a user's password

**Why.** There is no email, so a forgotten password can't be recovered:
admins can list and create users, nothing else. In a family setup this
locks someone out for good.

**What.**

- `POST /admin/users/{id}/password` with `{new_password}`: sets it and logs
  out all of that user's devices (they log in again with the new one).
- Admin only; 404 for unknown users; same password rules as signup.
- Logged (who reset whose password, never the password).

**Done when.** Tests: admin resets, old password and old tokens stop
working, new password works; non-admins get `403 admin_only`. Spec and
CLIENT_GUIDE (admin section) updated.

### A4. Dependency checks in CI ✅

**Done.** `deny.toml` + a `cargo-deny` CI job; `.github/dependabot.yml`
(Cargo, Actions, Docker; minor and patch updates grouped). The first run
found that `chrono` and `chrono-tz` were declared unmaintained; A7 replaced
them, and `deny.toml` has no exceptions.
Pronto's own crate is marked `publish = false` (see "Found along the way").

**Why.** Unmaintained or vulnerable libraries should be caught by a machine,
not by an occasional review (this would have flagged the archived
`serde_yaml`).

**What.**

- A `cargo-deny` job in CI (`deny.toml`): security advisories (RustSec),
  unmaintained crates, allowed licenses, no duplicate-source surprises.
- Dependabot (`.github/dependabot.yml`), weekly: Cargo, GitHub Actions and
  the Docker base images.

**Done when.** CI runs `cargo deny check` and is green; Dependabot opens its
first pull requests.

### A5. `/readyz`: is the database reachable? ✅

**Done.** `/readyz` (2 s timeout); a test closes the database pool and sees
`/healthz` stay `200` while `/readyz` turns `503`.

**Why.** `/healthz` only says the process is up. If the database stops (e.g.
Aiven's free plan pauses an unused service), the server looks healthy while
every request fails.

**What.**

- `GET /readyz`: `200 ok` when a `SELECT 1` succeeds within 2 s, `503`
  otherwise. Public, no details in the body.
- `/healthz` stays as it is, and stays the platform's restart check: a
  database outage must not make Koyeb restart Pronto in a loop.
- DEPLOY.md: use `/readyz` for uptime monitoring.

**Done when.** Tests for both answers (the unreachable case with a closed
pool); DEPLOY.md explains which check is for what.

### A6. Mark `kind` as the discriminator in the spec ✅

**Done.** A spec modifier adds `discriminator: {propertyName: kind}` with a
mapping to `Project`/`Task`/`Event`/`Note`; a test checks it.

**Why.** Search results and sync pulls mix the four kinds (`AnyItem`, a
`oneOf`). Without a discriminator in the spec, generators for Swift or the
web can't tell the variants apart. (Android's hand-written models aren't
affected.)

**What.** Declare `kind` as the discriminator of `AnyItem` (utoipa's
discriminator support, or a small spec modifier), with each variant
declaring its `kind`.

**Done when.** `docs/openapi.json` has `discriminator: {propertyName: kind}`
on `AnyItem`; the spec test checks it; CLIENT_GUIDE Changes entry.

### A7. Replace `chrono` and `chrono-tz` ✅

**Done.** Decision: **`jiff` 1** (what the advisory recommends first; IANA
time zones built in; one library instead of two), **`jiff-sqlx` 1** for
`timestamptz`, and the time zone database **compiled in**
(`tzdb-bundle-always`), because the Docker image is `FROM scratch` with no
zone files. Notes:

- `When::Absolute` keeps the instant and the offset it was written with, so
  `…+01:00` is written back as `…+01:00`, as before. All input forms still
  parse, and output is the same.
- A small `db::OptionalTimestamp` covers nullable `timestamptz` columns,
  which `jiff-sqlx` doesn't convert by itself.
- utoipa only knows jiff 0.2, so timestamp and date fields declare their
  format (`date-time`, `date`); the spec stayed byte for byte the same.
- Write timestamps are rounded to microseconds (Postgres' precision), so an
  item returned by a write equals the same item read back (new test).
- Checked in the scratch image: `Europe/Berlin` works, and the date filter
  moves a 23:30 UTC task to the next day for Berlin but not for New York.
  `chrono` is gone from `Cargo.lock`; `cargo deny check` passes with no
  ignores.

**Why.** Found by A4: RustSec declared both unmaintained in December 2026
(RUSTSEC-2026-0543, RUSTSEC-2026-0555; no fixed version). Pronto uses them
for every date, floating time, time zone and timestamp, and sqlx uses chrono
for `timestamptz`. Unmaintained isn't vulnerable, but security fixes and
time zone data updates would stop.

**What.** First a short decision, then the migration:

- **`jiff`** (what the advisory recommends first): modern, with IANA time zones
  built in. sqlx has no native support; the separate `jiff-sqlx` crate
  connects them.
- **`time`**: supported by sqlx directly, but has no IANA time zone database
  of its own, so time zones would need another crate.

Then: `model::When`, `content/dates.rs`, settings and list time zones,
`timestamptz` columns, `hlc.rs`, and the vault format's dates. The tests cover
all of these, and the API's date formats must not change.

**Done when.** `chrono` is gone from `Cargo.lock`, the two ignores are gone
from `deny.toml`, all tests pass, and the spec is unchanged.

## Found along the way

- **License (decided).** The repository had no license. Pronto is now under
  AGPL-3.0-or-later (`LICENSE`, the `license` field in `Cargo.toml`, a
  section in the README): anyone offering a modified Pronto as a service
  must share their changes. The apps (separate repositories) may choose
  their own; MPL-2.0 or MIT avoids conflicts with Apple's App Store terms.

## Part B: before other people have accounts

### B1. Delete your account; download your data

**Why.** For an EU-focused app, people should be able to get their data and
delete their account themselves (GDPR rights of access, portability and
erasure). Today only the server operator can export, via the command line.

**What.**

- `GET /me/export`: your spaces as a Markdown vault in a `.zip` (reusing
  the export code), streamed.
- `DELETE /me` with `{password}`: deletes the account, its devices, its
  settings and its personal space with everything in it. Shared spaces
  (M11) stay for the other members.
- The last admin can't delete themselves while other users exist (someone
  must be able to manage the server).
- Admin: `DELETE /admin/users/{id}`, same effects.

**Done when.** Tests for export contents, deletion (nothing of the user's
left in any table; other users untouched), the last-admin rule; CLIENT_GUIDE
updated.

### B2. Split `api/collections.rs` ✅

**Done.** `api/items.rs` (254 lines), `api/lists.rs` (362),
`api/search.rs` (64); the spec stayed byte for byte the same.

**Why.** At 650 lines it mixes the item endpoints, list queries and search.
Readability only; no behaviour change.

**What.** `api/items.rs` (the `member_endpoints!` macro and shared plumbing),
`api/lists.rs` (list endpoints and their query types), `api/search.rs`.

**Done when.** Same spec byte for byte, all tests pass.

## Part C: optional simplifications

### C1. Flatten the workspace

**Why.** With one crate left, `crates/pronto-server/` could be the repository
root. Slightly simpler, but it changes paths in the Dockerfile, CI and docs;
low impact.

## Not in this plan

Written down elsewhere, not urgent:
- **Several server instances** (one transaction per write, events through
  Postgres `LISTEN`/`NOTIFY`): ARCHITECTURE.md, "Running one instance".
- **Pagination in the database:** only matters at tens of thousands of items.

## Order

Done: A1, A2, A4, A5, A6, A7, B2. Next: A3 (password reset), B1. C1 only if
wanted.
