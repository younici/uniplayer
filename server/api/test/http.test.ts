import assert from "node:assert/strict";
import { createServer, request, type Server } from "node:http";
import type { AddressInfo } from "node:net";
import { after, before, test } from "node:test";
import { HttpError, readBody, send } from "../src/http.ts";

const BODY_LIMIT = 1024;

let server: Server;
let port = 0;

before(
  () =>
    new Promise<void>((resolve) => {
      server = createServer(async (req, res) => {
        try {
          const body = await readBody(req, BODY_LIMIT);
          send(res, 200, { size: body.length });
        } catch (e) {
          if (e instanceof HttpError) {
            if (e.status === 413) res.once("finish", () => req.destroy());
            return send(res, e.status, { error: e.message, ...e.extra }, e.headers);
          }
          send(res, 500, { error: "server error" });
        }
      });
      server.listen(0, "127.0.0.1", () => {
        port = (server.address() as AddressInfo).port;
        resolve();
      });
    }),
);

after(
  () =>
    new Promise<void>((resolve) => {
      server.closeAllConnections?.();
      server.close(() => resolve());
    }),
);

function post(opts: { chunks: Buffer[]; contentLength?: number }): Promise<{ status: number; headers: Record<string, string | string[] | undefined>; body: unknown }> {
  return new Promise((resolve, reject) => {
    const headers: Record<string, string | number> = { "content-type": "application/octet-stream" };
    if (opts.contentLength !== undefined) headers["content-length"] = opts.contentLength;
    const req = request({ hostname: "127.0.0.1", port, path: "/upload", method: "POST", headers }, (res) => {
      const parts: Buffer[] = [];
      res.on("data", (chunk: Buffer) => parts.push(chunk));
      res.on("end", () => {
        const text = Buffer.concat(parts).toString("utf8");
        resolve({
          status: res.statusCode ?? 0,
          headers: res.headers,
          body: text ? JSON.parse(text) : null,
        });
      });
    });
    // Sending after the server replies 413 + Connection: close can trigger ECONNRESET on the request side;
    // the response listener still settles the promise with the server's HTTP response.
    req.on("error", (err) => {
      if ((err as NodeJS.ErrnoException).code === "ECONNRESET" || (err as NodeJS.ErrnoException).code === "EPIPE") return;
      reject(err);
    });
    for (const chunk of opts.chunks) req.write(chunk);
    req.end();
  });
}

test("normal body within limit succeeds", async () => {
  const payload = Buffer.alloc(512, 0x41);
  const res = await post({ chunks: [payload], contentLength: payload.length });
  assert.equal(res.status, 200);
  assert.deepEqual(res.body, { size: 512 });
});

test("Content-Length exceeding limit returns 413 with connection: close", async () => {
  const payload = Buffer.alloc(BODY_LIMIT + 256, 0x42);
  const res = await post({ chunks: [payload], contentLength: payload.length });
  assert.equal(res.status, 413);
  assert.equal(res.headers.connection, "close");
  assert.deepEqual(res.body, { error: "too large" });
});

test("chunked body exceeding limit returns clean 413 instead of ECONNRESET", async () => {
  const chunks = Array.from({ length: 8 }, () => Buffer.alloc(512, 0x43));
  const res = await post({ chunks });
  assert.equal(res.status, 413);
  assert.equal(res.headers.connection, "close");
  assert.deepEqual(res.body, { error: "too large" });
});
