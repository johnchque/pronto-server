# Deploying Pronto

Pronto is one container plus a Postgres database (17 or newer). It keeps no
files, so the container can run anywhere; only the database needs a disk.

On the internet, Pronto must be behind **HTTPS**: tokens and your data
travel in every request. Hosting platforms like Koyeb provide it; on your
own server, put a reverse proxy in front.

**Tested** marks what has been run end to end; the rest follows the
providers' documentation and hasn't been tried with Pronto yet.

## Configuration

| Variable | Default | |
|---|---|---|
| `PRONTO_DATABASE_URL` | (required) | `postgres://user:password@host:port/db`. Add `?sslmode=verify-full` when the database is on another machine. |
| `PRONTO_DATABASE_CA` | (none) | The PEM text of the CA that signs the database's certificate, for databases using their own CA (Aiven does). Without it, `verify-full` only trusts public CAs. |
| `PRONTO_DATABASE_MAX_CONNECTIONS` | `5` | Keep it below your database plan's connection limit. |
| `PRONTO_SIGNUP` | `closed` | `closed`: only the first account can sign up, and becomes admin. `open`: anyone who can reach the server can sign up. |
| `PRONTO_TOMBSTONE_DAYS` | `180` | How long delete markers are kept; devices offline longer do one full sync. |
| `PRONTO_MAX_PASSWORD_HASHES` | `2` | Password checks (deliberately slow) running at once. Protects small instances from login floods; raise it on machines with more cores. |
| `PRONTO_BIND` | `0.0.0.0:8080` | Address and port inside the container. |
| `RUST_LOG` | `info` | Log level. Logs never contain tokens, passwords or note content. |

Health:
- `GET /healthz` answers `ok` while the process runs. Use it for the
  platform's restart check (Koyeb's health check, the image's
  `HEALTHCHECK` via `pronto healthcheck`).
- `GET /readyz` answers `ok` only when the database answers too, else `503`.
  Use it for uptime monitoring (e.g. a free uptime checker), **not** for
  restarts: a database outage would otherwise restart Pronto in a loop.

On stop (SIGTERM), Pronto ends the apps' live event streams and exits within
a second; the apps reconnect.

**Right after the first deploy, sign up.** With `PRONTO_SIGNUP=closed` the
first account becomes the admin, so create yours before sharing the
address; the admin then creates other accounts.

## Koyeb + Aiven (free, for trying it out)

A free Koyeb instance runs the container; a free Aiven database holds the
data. Both companies are European (Koyeb: France; Aiven: Finland).

Limits to know about:
- Koyeb's free instance sleeps when idle, so the first request after a
  quiet period is slow, and the apps' live event stream drops (they
  reconnect and pull, as the client guide asks them to).
- Aiven's free database is small (around 1 GB, plenty for text) and is
  stopped when unused for a long time. Aiven picks its cloud and region:
  check it's in the EU.
- Both providers can change their free plans. For daily use, consider a
  paid plan or a VPS (below).

### 1. Database (Aiven)

1. Create a free **PostgreSQL** service in the Aiven console. Check that the
   region is in the EU.
2. On the service's overview, copy the **Service URI**
   (`postgres://avnadmin:…@….aivencloud.com:12345/defaultdb?sslmode=require`)
   and download the **CA certificate** (`ca.pem`).
3. Change `sslmode=require` to `sslmode=verify-full` in the URI. With the CA
   (next step), Pronto then checks it's really talking to your database, not
   only that the connection is encrypted.

Pronto creates its tables on first start, including the `unaccent`
extension for accent-free search.

### 2. App (Koyeb)

1. Create a **Web Service** from your GitHub repository (Koyeb builds the
   `Dockerfile`), or from an image you pushed to a registry.
2. Region: **Frankfurt** (or another EU region). Instance: **Free**.
   Scaling: exactly **1** instance (Pronto doesn't support several
   instances on one database yet; see ARCHITECTURE.md).
3. Port: **8080**, HTTP. Health check: HTTP `GET /healthz` on 8080.
4. Environment variables (store the URI and CA as Koyeb **secrets**):
   - `PRONTO_DATABASE_URL`: the URI from step 1, with `verify-full`
   - `PRONTO_DATABASE_CA`: the full contents of `ca.pem`, including the
     `-----BEGIN CERTIFICATE-----` lines
   - `PRONTO_DATABASE_MAX_CONNECTIONS`: `5`
5. Deploy. Koyeb gives the service an `https://….koyeb.app` address (HTTPS
   included); open `https://…/api/v1/server` to check it answers.
6. Sign up right away (see above), then point the apps at the address.

### 3. Backups

Aiven's backups depend on the plan; don't rely on them alone. From your own
computer, export now and then (or from a scheduled job):

```sh
# Markdown, readable in any editor (tested with the same binary locally):
PRONTO_DATABASE_URL='postgres://avnadmin:…/defaultdb?sslmode=verify-full' \
PRONTO_DATABASE_CA="$(cat ca.pem)" \
  pronto export ./pronto-backup-$(date +%F)

# Or a full database dump (accounts included), with Postgres' tools:
pg_dump 'postgres://avnadmin:…/defaultdb?sslmode=verify-full&sslrootcert=ca.pem' -Fc -f pronto.dump
```

`pronto export` needs the `pronto` binary (`cargo build --release` in this
repository, or the Docker image:
`docker run --rm --user "$(id -u):$(id -g)" -v ./backup:/backup -e PRONTO_DATABASE_URL -e PRONTO_DATABASE_CA pronto:dev export /backup/today`).

## Your own server (VPS or a machine at home)

On a small VPS (e.g. Hetzner, Scaleway, OVHcloud) or a home server with
Docker:

```sh
git clone <this repository> pronto && cd pronto
cp .env.example .env            # set POSTGRES_PASSWORD (openssl rand -hex 24)
docker compose up -d --build    # tested: both containers become healthy
```

Then, before opening it to the internet:

- **HTTPS:** put a reverse proxy in front and keep port 8080 private (set
  `PRONTO_PORT=127.0.0.1:8080` in `.env`). With [Caddy](https://caddyserver.com),
  which gets certificates automatically, the whole config is:
  ```text
  pronto.example.eu {
      reverse_proxy localhost:8080
  }
  ```
  (Not tested with Pronto yet. Caddy streams the `/sync/events` responses
  as they come, which the live event stream needs.)
- **Encrypted disk:** use the provider's encrypted volumes, or LUKS on your
  own machine, so a lost disk doesn't expose the database.
- **Firewall:** only 80 and 443 (and SSH) open.
- **Updates:** `git pull && docker compose up -d --build`.

### Backups (tested)

`deploy/backup.sh` writes a compressed `pg_dump`, encrypted with
[age](https://age-encryption.org) before it touches the disk, and keeps
the newest 14:

```sh
age-keygen -o pronto-backup-key.txt   # on your computer; keep this file OFF the server
deploy/backup.sh /var/backups/pronto age1…   # the public key age-keygen printed
```

Run it nightly with cron (instructions at the top of the script), and copy
the backup folder off the machine (e.g. with `rclone` to another provider).

Restore (tested: wipe everything, restore, data and logins are back):

```sh
docker compose up -d postgres
age -d -i pronto-backup-key.txt pronto-….dump.age \
  | docker compose exec -T postgres pg_restore -U pronto -d pronto --clean --if-exists --no-owner
docker compose up -d
```

After a restore, devices that synced after the backup do one full sync.

## Encryption at rest

Standard Postgres doesn't encrypt its own files, so this comes from below
it and around it:

- **The disk:** managed databases (Aiven) encrypt their storage; on your own
  server, use an encrypted disk.
- **Backups:** encrypted before they're written (`deploy/backup.sh`, or
  encrypt your exports).
- **In transit:** HTTPS to the apps; TLS with `verify-full` to a remote
  database.

The server itself reads your data while running: filtering, search and
merging edits need it. This protects against a stolen disk or a leaked
backup, not against whoever runs the server, so run it yourself or with a
provider you trust.

## Upgrading before 1.0

Until version 1.0, the database schema is changed in place instead of by
migrations. When an update changes it, the server refuses to start with
a message. Then:

1. With the old version still running: `pronto export ./before-upgrade`
   (and a database backup).
2. Stop Pronto, drop and recreate the database (or `docker compose down -v`
   for the bundled one).
3. Start the new version, sign up again, and
   `pronto import ./before-upgrade/<username> --user <username>`.
4. Devices log in again and do one full sync.

From 1.0 on, updates migrate the database by themselves.

## What has been tested

| | |
|---|---|
| `docker compose up` (Postgres + Pronto, health checks) | tested locally and in CI |
| Encrypted backup, wipe, restore | tested locally |
| `verify-full` TLS to a database with its own CA (`PRONTO_DATABASE_CA`) | tested locally against Postgres with a private CA; Aiven itself not yet |
| `pronto import` / `export`, also through `docker compose run` | tested |
| Koyeb + Aiven | not yet |
| Caddy in front | not yet |
