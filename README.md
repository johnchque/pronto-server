# Pronto server

[![CI](https://github.com/johnchque/pronto-server/actions/workflows/ci.yml/badge.svg)](https://github.com/johnchque/pronto-server/actions/workflows/ci.yml)
[![License: AGPL-3.0-or-later](https://img.shields.io/badge/license-AGPL--3.0--or--later-blue.svg)](LICENSE)

A self-hostable, open-source server for tasks, events and notes, synced
across your devices.

The apps keep your data as plain Markdown files on your devices, so you can
open them in any editor or in Obsidian. The server keeps everything in
Postgres and keeps every device in sync.

> **Status: early.** The API is pre-1.0 and can still change; breaking
> changes are announced in the [client guide](docs/CLIENT_GUIDE.md).

## Features

- **Projects** with their own docs, **tasks**, **events** and **notes**
- **Habits** with daily check-ins, streaks and stats, the same in every app
- **Repeating tasks and events** (iCalendar RRULE): a done task comes back on
  its next date, with its history kept; one meeting of a series can be moved
  or skipped
- **Shared spaces** with roles (owner, editor, contributor) to share projects
  with someone else
- **Offline-first sync**: conflicts merge per field, and text is never lost
- **No lock-in**: export everything as Markdown at any time
- One server for every client: native Android, native macOS, web
- One small Docker container, plus Postgres

## Quick start

Pronto needs Docker, or Postgres 17 or newer. `compose.yaml` runs both:

```sh
cp .env.example .env            # once; set POSTGRES_PASSWORD (openssl rand -hex 24)
docker compose up -d --build    # waits for Postgres, then serves on :8080
curl localhost:8080/api/v1/server
```

Then create your account. The first account becomes the admin; by default
nobody else can sign up, and the admin creates the other accounts.

```sh
curl -X POST localhost:8080/api/v1/auth/signup -H 'content-type: application/json' \
  -d '{"username": "john", "password": "a-long-password", "device_name": "laptop"}'
```

To try it in a browser, [examples/showcase](examples/showcase) is a small web
page built on the API (Inbox, Today, Upcoming, projects, search, editing):

```sh
node examples/showcase/serve.mjs      # → http://localhost:5173
```

On the internet, run Pronto behind HTTPS. To deploy it (Koyeb + Aiven, a VPS,
backups, upgrades) and for every setting, see [docs/DEPLOY.md](docs/DEPLOY.md).

## Documentation

| Document | What's in it |
| --- | --- |
| [Deploy](docs/DEPLOY.md) | Configuration, hosting, HTTPS, backups, encryption, upgrades |
| [Architecture](docs/ARCHITECTURE.md) | How it's structured: data, sharing, sync, accounts, code, and the Markdown vault format |
| [Decisions](docs/DECISIONS.md) | Why it's built this way, and the conventions for its code |
| [Roadmap](docs/ROADMAP.md) | Every milestone, done and planned |
| [Client guide](docs/CLIENT_GUIDE.md) | Building an app: every endpoint, the data, errors, and the sync algorithm step by step |
| [OpenAPI spec](docs/openapi.json) | The exact API types, for generating clients |

## Contributing

Bug reports, ideas, documentation fixes and code are all welcome. See
[CONTRIBUTING.md](CONTRIBUTING.md) for setting up, running the tests and
sending changes. Commits are signed off under the
[DCO](https://developercertificate.org/).

Found a security problem? Report it privately, see [SECURITY.md](SECURITY.md).

## License

Pronto is free software under the [GNU Affero General Public License,
version 3 or later](LICENSE). You may use, run, change and share it,
also commercially. If you offer a modified Pronto to others over a network,
you must make your changes available to them under the same license.
Running it for yourself (modified or not) asks nothing of you.
