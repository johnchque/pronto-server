# Enterprise readiness

**Status:** Planned (Dec 2026). No milestone number yet: items are picked up
in the order below, or when someone needs them.

What a company (or a careful self-hoster) expects before relying on Pronto,
beyond what the server already does. Items are ordered by impact for the
work involved, as in the hardening plan (M10).

Every item follows the usual rules ([DECISIONS.md](../DECISIONS.md#conventions)): tests through HTTP,
`CLIENT_GUIDE.md` updated when apps are affected,
spec refreshed, CI green. New data goes in typed columns and tables (no
jsonb), through new numbered migrations.

## Already in place

- Device tokens stored hashed, listable and revocable per device.
- Argon2 passwords, throttled failed logins, a limit on password checks at
  once (`503 busy`).
- Roles per space (owner, editor, contributor); personal spaces stay
  private.
- Request size limits (2 MB, sync push 16 MB), request timeout, `/readyz`,
  Docker health check, clean shutdown of event streams.
- Dependency audit (`cargo-deny`) in CI, Dependabot, tests on two Postgres
  versions.
- Tested backups and encryption at rest documented in DEPLOY.md.
- Per-field conflict resolution; text is never lost.

## Phase 1: finish the basics

Small items, needed before other people rely on an instance.

| # | What | Why |
|---|---|---|
| 1 | **Admin password reset** (M10 A3) | A user who forgets their password is locked out for good today. |
| 2 | **Delete your account; download your data** (M10 B1) | GDPR rights to erasure and portability. |
| 3 | **Token lifetime**: expire tokens unused for a configurable time (e.g. 90 days, from `devices.last_seen_at`); an admin "log out everywhere" for a user | Device tokens never expire today. |
| 4 | **Audit log**: a typed table of security events (logins, failed logins, password changes, member and role changes, deletes, admin actions): who, what, when, from which device. Kept for a configurable time; admins can read it | The first thing security reviews ask for. |
| 5 | **`SECURITY.md` and `/.well-known/security.txt`**: how to report a vulnerability, which versions get fixes | Expected of any server people expose to the internet. |
| 6 | **Secrets from files**: `PRONTO_DATABASE_URL_FILE` and the like | Docker and Kubernetes secrets, instead of environment variables. |

## Phase 2: operating it

What an operations team expects to find.

| # | What | Why |
|---|---|---|
| 7 | **Prometheus `/metrics`** on a separate port or behind a token: requests and latency per endpoint, errors, database pool usage, sync pushes and pulls, open event streams | Dashboards and alerts. |
| 8 | **JSON logs** (`PRONTO_LOG_FORMAT=json`), with the existing request ids | For log collectors (Loki, ELK). |
| 9 | **Database pool tuning**: close idle connections after about a minute; document the pool size for small plans (`PRONTO_DATABASE_MAX_CONNECTIONS=3`) | Less memory on small managed databases; nothing else changes. |
| 10 | **Signed releases**: semantic versions, a changelog, an SBOM (CycloneDX), container images signed with cosign | Supply-chain checks before installing. |
| 11 | **Runbooks** in DEPLOY.md: restore from a backup, rotate the database password, revoke a lost device, upgrade without data loss | So someone other than the author can run it. |
| 12 | **Load test** (k6) with recorded results, e.g. "100 users syncing every minute on 1 CPU" | Turns "it should scale" into a number. |

## Phase 3: identity

Often what decides whether a company can use it at all.

| # | What | Why |
|---|---|---|
| 13 | **SSO with OpenID Connect** (Keycloak, Authentik, Microsoft Entra ID, Google Workspace): accounts linked by the provider's subject id; password login can be turned off | Companies won't manage separate passwords. |
| 14 | **Two-factor login**: TOTP first, passkeys later | For instances that keep passwords. |
| 15 | **Signup by email domain**: anyone with `@company.eu` may sign up, next to `open` and `closed` | Onboarding a team without opening the server to everyone. |
| 16 | **Disable a user**: keep their data and shared work, block login | Offboarding without deleting anything. |

## Phase 4: scale and availability

Only when one instance isn't enough.

| # | What | Why |
|---|---|---|
| 17 | **Several instances**: Postgres advisory locks instead of the in-process write lock; events through `LISTEN`/`NOTIFY` (ARCHITECTURE.md, "Running one instance") | Zero-downtime deploys and more capacity. |
| 18 | **Pagination in the database** (keyset): lists load everything that matches and page in memory today | Fine for thousands of items, not hundreds of thousands. |
| 19 | **Rate limits per token** across the whole API, not only login | One runaway client can't slow down a shared instance. |
| 20 | **Kubernetes**: a Helm chart or plain manifests, with liveness and readiness probes, resource limits, and migrations as a separate job | Where companies run services. |

## Phase 5: assurance

Ongoing rather than one-off.

- **Fuzzing** (`cargo-fuzz`) of the parsers that take untrusted input:
  RRULE, vault frontmatter, the habit log, dates.
- **Threat model** document: what's trusted, what an admin can see, what
  encryption at rest covers and what it doesn't.
- **External penetration test** before offering Pronto to companies.
- **Organizations above spaces** (org admins, groups): only if real users
  ask; it's a large change to the access model.

## Not recommended

- Replacing Postgres, or adding Redis or a queue: not needed at this size.
- Splitting into services: one binary is a strength for self-hosting.
- Two-way sync with the Google Calendar API: sends data to Google, against
  the EU-sovereignty goal (see the calendar plan).

## Order

Phase 1 (items 1–6) first; each is small. Then 7–9 and 13 (SSO). The rest
when someone needs it.
