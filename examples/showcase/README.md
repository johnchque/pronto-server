# Showcase web page

A single HTML page that uses the Pronto API: log in (or create the first
account), Inbox, Today, Upcoming, project pages, search, and creating,
editing, completing and deleting items. Plain JavaScript, no build step.

It's a demo of the API, not the real web app.

## Run

```sh
cargo run -p pronto-server                 # terminal 1: the API on :8080
node examples/showcase/serve.mjs           # terminal 2: the page on :5173
```

Open <http://localhost:5173>.

`serve.mjs` (no dependencies) serves the page and forwards `/api/*` to Pronto,
so the browser talks to one origin and the server needs no CORS settings.
Opening `index.html` directly from disk won't work for that reason.

| Variable     | Default                 |
|--------------|-------------------------|
| `PRONTO_URL` | `http://localhost:8080` |
| `PORT`       | `5173`                  |

Every change you make is stored in the server's database and reaches your
other devices on their next sync. To see it all as Markdown, run
`pronto export` (see [Import and export](../../docs/ARCHITECTURE.md#import-and-export)).
