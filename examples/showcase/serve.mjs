// Serves the showcase page and forwards /api/* to a Pronto server, so the
// browser sees a single origin (no CORS needed). No dependencies.
//
//   node examples/showcase/serve.mjs
//   PRONTO_URL=http://localhost:9000 PORT=3000 node examples/showcase/serve.mjs

import http from "node:http";
import https from "node:https";
import { readFile } from "node:fs/promises";

const target = new URL(process.env.PRONTO_URL ?? "http://localhost:8080");
const port = Number(process.env.PORT ?? 5173);
const page = new URL("./index.html", import.meta.url);
const client = target.protocol === "https:" ? https : http;

const server = http.createServer(async (req, res) => {
  if (req.url.startsWith("/api/")) {
    const upstream = client.request(
      {
        protocol: target.protocol,
        hostname: target.hostname,
        port: target.port || (target.protocol === "https:" ? 443 : 80),
        path: req.url,
        method: req.method,
        headers: { ...req.headers, host: target.host },
      },
      (up) => {
        res.writeHead(up.statusCode ?? 502, up.headers);
        up.pipe(res);
      },
    );
    upstream.on("error", (e) => {
      res.writeHead(502, { "content-type": "application/json" });
      res.end(
        JSON.stringify({
          error: { code: "server_unreachable", message: `Can't reach Pronto at ${target.origin} (${e.message}). Is it running?` },
        }),
      );
    });
    req.pipe(upstream);
    return;
  }

  if (req.url === "/" || req.url === "/index.html") {
    res.writeHead(200, { "content-type": "text/html; charset=utf-8", "cache-control": "no-store" });
    res.end(await readFile(page));
    return;
  }

  res.writeHead(404, { "content-type": "text/plain" });
  res.end("Not found");
});

// Local only: this is a demo, not something to expose.
server.listen(port, "127.0.0.1", () => {
  console.log(`Pronto showcase: http://localhost:${port}  (API → ${target.origin})`);
});
