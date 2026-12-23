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
  The roadmap is in [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) and
  [docs/plans/](docs/plans/).

## How the code is written

Read [docs/CONVENTIONS.md](docs/CONVENTIONS.md) before changing code. It has
checklists for adding properties, filters and endpoints. The rules that
matter most:

- The server serves resources with filters; it never shapes screens.
- Every write goes through `Content`'s `*_inner` methods and
  `Store::save`/`delete`, in one transaction (row, change log, field clocks).
- Schema changes are new numbered migrations in
  `crates/pronto-server/migrations/`. Never edit one that is already there:
  deployed servers have real data.
- API tests go through HTTP, each with its own database (`#[sqlx::test]`).

If your change alters what apps see, update
[docs/CLIENT_GUIDE.md](docs/CLIENT_GUIDE.md) (including its *Changes* list)
and refresh the OpenAPI spec.

## Setting up and checking your change

You need Rust (see `rust-version` in `Cargo.toml`) and Docker for the test
database.

```sh
docker compose -f compose.dev.yaml up -d        # Postgres on localhost:5433
cargo fmt --all --check
cargo clippy --all-targets --locked -- -D warnings
UPDATE_OPENAPI=1 cargo test --test openapi      # only after API changes
cargo test --locked
```

A pull request is ready when CI passes: these checks, against the supported
Postgres versions, plus `cargo-deny` and a Docker smoke test. Changes to
`examples/showcase` should also be tried in a real browser.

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
