import assert from "node:assert/strict";
import { createServer, request, type IncomingMessage, type Server } from "node:http";
import type { AddressInfo } from "node:net";
import { after, before, test } from "node:test";
import { createLimiter, HttpError, ipOf, isTrustedProxyPeer, MAX_BUCKETS, readBody, send } from "../src/http.ts";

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

function mockReq(remoteAddress: string | undefined, xff?: string): IncomingMessage {
  return {
    headers: xff !== undefined ? { "x-forwarded-for": xff } : {},
    socket: { remoteAddress },
  } as unknown as IncomingMessage;
}

test("ipOf ignores X-Forwarded-For when trustProxy is false", () => {
  const req = mockReq("127.0.0.1", "203.0.113.9");
  assert.equal(ipOf(req, false), "127.0.0.1");
});

test("ipOf ignores X-Forwarded-For from untrusted public peers", () => {
  assert.equal(isTrustedProxyPeer("198.51.100.4"), false);
  assert.equal(isTrustedProxyPeer("2001:db8::5"), false);
  assert.equal(isTrustedProxyPeer("::ffff:198.51.100.4"), false);
  const req = mockReq("198.51.100.4", "203.0.113.9");
  assert.equal(ipOf(req, true), "198.51.100.4");
});

test("ipOf reads rightmost valid IP from trusted private/loopback peers", () => {
  for (const peer of ["127.0.0.1", "::1", "::ffff:127.0.0.1", "10.0.0.5", "172.16.4.2", "192.168.1.10", "fe80::1%en0", "fd00::1"]) {
    assert.equal(isTrustedProxyPeer(peer), true, `expected ${peer} to be trusted`);
  }
  const req = mockReq("172.18.0.2", "198.51.100.1, not-an-ip, 203.0.113.77, bad-tail");
  assert.equal(ipOf(req, true), "203.0.113.77");
});

test("rate limiter caps buckets at MAX_BUCKETS, pruning expired entries before evicting oldest", () => {
  assert.equal(MAX_BUCKETS, 20_000);
  const lim = createLimiter(3);
  const t0 = 1_000_000;
  lim.limit("expired-a", 5, 100, t0);
  lim.limit("active-b", 5, 10_000, t0);
  lim.limit("active-c", 5, 10_000, t0);
  assert.equal(lim.size(), 3);

  // Inserting at t0 + 200 prunes "expired-a" without evicting "active-b".
  lim.limit("active-d", 1, 10_000, t0 + 200);
  assert.equal(lim.size(), 3);
  assert.throws(() => lim.limit("active-d", 1, 10_000, t0 + 200), HttpError);

  // Inserting another key when all 3 are active evicts the oldest ("active-b").
  lim.limit("active-e", 1, 10_000, t0 + 200);
  assert.equal(lim.size(), 3);
  // "active-b" was evicted so it starts fresh with n = 1 instead of incrementing.
  lim.limit("active-b", 1, 10_000, t0 + 200);
  assert.equal(lim.size(), 3);
});
