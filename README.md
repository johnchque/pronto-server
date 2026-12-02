# Pronto server

A self-hostable, open-source server for tasks, events and notes, synced
across your devices. Your data is a folder of plain Markdown files: open it in
any editor or in Obsidian, back it up, put it in git.

- **Projects** with their own docs, **tasks**, **events** and **notes**
- **Spaces** to share projects with someone else
- One server for every client: native Android, native macOS, web
- One small Docker container

Status: early. See [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) for the design
and roadmap, and [docs/VAULT_FORMAT.md](docs/VAULT_FORMAT.md) for the file format.

## Run

```sh
docker compose up --build
curl localhost:8080/api/v1/server
```

Or without Docker:

```sh
cargo run -p pronto-server          # data goes to ./data
```

| Variable          | Default        |                                   |
|-------------------|----------------|-----------------------------------|
| `PRONTO_DATA_DIR` | `./data`       | holds `vault/` and the databases  |
| `PRONTO_BIND`     | `0.0.0.0:8080` | listen address                    |

## Develop

```sh
cargo test
```

| Crate                  | What it does                                         |
|------------------------|------------------------------------------------------|
| `crates/pronto-vault`  | The file format: parse/write Markdown + frontmatter, scan a vault |
| `crates/pronto-server` | The HTTP server (`pronto` binary)                     |
