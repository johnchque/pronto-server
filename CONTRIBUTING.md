# Contributing to Pronto

Thanks for wanting to help. Bug reports, ideas, documentation fixes and code
are all welcome.

Found a security problem? Don't open an issue: see [SECURITY.md](SECURITY.md).

## Before you start

- **Bugs:** open an issue with what you did, what you expected and what
  happened (the `x-request-id` of a failing request and the server's log
  line for it help a lot).
- **Small fixes** (typos, docs, an obvious bug): send a pull request
  directly.
- **Bigger changes** (new endpoints, properties, schema changes): open an
  issue first, so we can agree on the design before you spend time on it.
  The roadmap is in [docs/ROADMAP.md](docs/ROADMAP.md).

## How the code is written

Read the conventions in [docs/DECISIONS.md](docs/DECISIONS.md#conventions)
before changing code. They have checklists for adding properties, filters and endpoints. The rules that
matter most:

- The server serves resources with filters; it never shapes screens.
- Every write goes through `Content`'s `*_inner` methods and
  `Store::save`/`delete`, in one transaction (row, change log, field clocks).
- Schema changes are new numbered migrations in
  `crates/pronto-server/migrations/`. Never edit one that is already there:
  deployed servers have real data.
- API tests go through HTTP, each with its own database (`#[sqlx::test]`).

If your change alters what apps see, update
[docs/CLIENT_GUIDE.md](docs/CLIENT_GUIDE.md) and refresh the OpenAPI spec.

## Setting up and checking your change

You need Rust (see `rust-version` in `Cargo.toml`) and Docker for the test
database.

```sh
docker compose -f compose.dev.yaml up -d        # Postgres on localhost:5433
PRONTO_DATABASE_URL=postgres://pronto:pronto@localhost:5433/pronto \
  cargo run -p pronto-server                    # the server on :8080, without Docker
cargo fmt --all --check
cargo clippy --all-targets --locked -- -D warnings
UPDATE_OPENAPI=1 cargo test --test openapi      # only after API changes
cargo test --locked
```

Each API test gets its own fresh database (`#[sqlx::test]`) on the server in
`DATABASE_URL`, which `.cargo/config.toml` points at the development
database. All code is in `crates/pronto-server` (the `pronto` binary); its
modules are described in
[docs/ARCHITECTURE.md](docs/ARCHITECTURE.md#code).

A pull request is ready when CI passes. CI (`.github/workflows/ci.yml`) runs
format, clippy and tests against Postgres 18 and 19, checks dependencies
with `cargo-deny` (`deny.toml`: security advisories, unmaintained crates,
licenses), then builds the Docker image and smoke-tests it with
`docker compose`. On `main` (and version tags `v*`) it then publishes the
image to `ghcr.io/<owner>/<repo>`; `deploy.yml` can deploy it to Koyeb
([docs/DEPLOY.md](docs/DEPLOY.md#4-deploy-from-github-actions)). Dependabot
opens weekly pull requests for Rust crates, GitHub Actions and the Docker
image.

Changes to `examples/showcase` should also be tried in a real browser.

## Pull requests

- Keep each pull request to one change, with tests.
- Say what it changes and why; link the issue if there is one.
- Update docs in the same pull request when behaviour changes.

## Sign-off (DCO)

Every commit must be signed off, certifying the
[Developer Certificate of Origin](https://developercertificate.org/): that
you wrote the change or otherwise have the right to submit it under the
project's license. Add the line with `git commit -s`:

```
Signed-off-by: Your Name <you@example.com>
```

## License

Pronto is licensed under the [GNU AGPL, version 3 or later](LICENSE). By
contributing, you agree that your contributions are licensed under the same
terms.
