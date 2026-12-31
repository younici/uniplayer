import { createServer } from "node:http";
import { db } from "./db.ts";
import { HttpError, ipOf, limit, send } from "./http.ts";
import { route } from "./routes.ts";

/**
 * uni player's own server: the track messenger (friend codes, no accounts), the theme workshop and an anonymous count
 * of running apps. JSON over HTTP behind Caddy (TLS); data in SQLite under DATA_DIR.
 */
const PORT = Number(process.env.PORT ?? 8080);
const HOST = process.env.HOST || "127.0.0.1";
const TRUST_PROXY = process.env.TRUST_PROXY === "1";

const server = createServer(async (req, res) => {
  const ip = ipOf(req, TRUST_PROXY);
  try {
    limit(`ip:${ip}`, 300, 60_000);
    await route({ req, res, ip });
  } catch (e) {
    if (res.headersSent) return void res.destroy();
    if (e instanceof HttpError) {
      if (e.status === 413) res.once("finish", () => req.destroy());
      return send(res, e.status, { error: e.message, ...e.extra }, e.headers);
    }
    console.error(new Date().toISOString(), req.method, req.url, e);
    send(res, 500, { error: "server error" });
  }
});

server.requestTimeout = 60_000;
server.headersTimeout = 15_000;
server.listen(PORT, HOST, () => console.log(`uni player api on ${HOST}:${PORT}`));

let shuttingDown = false;
function shutdown() {
  if (shuttingDown) return;
  shuttingDown = true;
  // Exit with failure if closing hangs (for example a stuck socket or database handle).
  setTimeout(() => process.exit(1), 5000).unref();
  server.close(() => {
    try {
      db.close();
    } catch {
      /* already closed */
    }
    process.exit(0);
  });
  server.closeIdleConnections?.();
  // Give short in-flight requests a moment to finish before closing long-lived streams (such as room SSE).
  setTimeout(() => server.closeAllConnections?.(), 250).unref();
}

for (const sig of ["SIGINT", "SIGTERM"] as const) process.on(sig, shutdown);
