import assert from "node:assert/strict";
import { existsSync, mkdtempSync, rmSync, statSync } from "node:fs";
import type { IncomingMessage, ServerResponse } from "node:http";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { Readable } from "node:stream";
import { after, test } from "node:test";

const tempDir = mkdtempSync(join(tmpdir(), "uniplayer-sec-test-"));
process.env.DATA_DIR = tempDir;
process.env.ADMIN_TOKEN = "unit-test-admin-token-0123456789";
process.env.ADMIN_TOKEN_WORKSHOP = "unit-test-workshop-token-0123456789";

const [{ normalizeIpForLimit, loadPepper }, { db, DATA }, { HttpError }, { checkCss, isValidAdminToken, route }, { rooms }] = await Promise.all([
  import("../src/account.ts"),
  import("../src/db.ts"),
  import("../src/http.ts"),
  import("../src/routes.ts"),
  import("../src/room-routes.ts"),
]);

after(() => {
  try {
    db.close();
  } catch {
    /* already closed */
  }
  rmSync(tempDir, { recursive: true, force: true });
});

async function callRoute(
  method: string,
  urlPath: string,
  opts: { ip?: string; headers?: Record<string, string>; body?: unknown; raw?: Buffer } = {},
): Promise<{ status: number; headers: Record<string, string | number | string[]>; body: unknown }> {
  const payload = opts.raw ?? (opts.body !== undefined ? Buffer.from(JSON.stringify(opts.body)) : Buffer.alloc(0));
  const req = Readable.from(payload.length ? [payload] : []) as unknown as IncomingMessage;
  req.method = method;
  req.url = urlPath;
  req.headers = { ...(opts.body !== undefined ? { "content-type": "application/json" } : {}), ...opts.headers };

  let status = 200;
  let resHeaders: Record<string, string | number | string[]> = {};
  const chunks: Buffer[] = [];
  const resObj = {
    headersSent: false,
    writeHead(s: number, h: Record<string, string | number | string[]> = {}) {
      status = s;
      resHeaders = h;
      resObj.headersSent = true;
      return resObj;
    },
    write(chunk: string | Buffer) {
      chunks.push(typeof chunk === "string" ? Buffer.from(chunk) : chunk);
      return true;
    },
    end(chunk?: string | Buffer) {
      if (chunk) chunks.push(typeof chunk === "string" ? Buffer.from(chunk) : chunk);
      resObj.headersSent = true;
    },
    on() {
      return resObj;
    },
    once() {
      return resObj;
    },
    destroy() {},
  };
  const res = resObj as unknown as ServerResponse;

  try {
    await route({ req, res, ip: opts.ip ?? "198.51.100.1" });
  } catch (e) {
    if (e instanceof HttpError) {
      status = e.status;
      resHeaders = e.headers;
      return { status, headers: resHeaders, body: { error: e.message, ...e.extra } };
    }
    throw e;
  }

  const text = Buffer.concat(chunks).toString("utf8");
  const ct = String(resHeaders["content-type"] ?? "");
  return { status, headers: resHeaders, body: text && ct.includes("json") ? JSON.parse(text) : text || null };
}

test("normalizeIpForLimit groups compressed IPv6 /64 prefixes and unwraps IPv4-mapped forms", () => {
  assert.equal(normalizeIpForLimit("2001:db8::1"), normalizeIpForLimit("2001:db8::2"));
  assert.equal(normalizeIpForLimit("2001:db8::1"), "2001:0db8:0000:0000");
  assert.equal(normalizeIpForLimit("2001:0db8:0:0:ffff::42"), "2001:0db8:0000:0000");
  assert.notEqual(normalizeIpForLimit("2001:db8:0:1::1"), normalizeIpForLimit("2001:db8::1"));
  assert.equal(normalizeIpForLimit("::ffff:1.2.3.4"), "1.2.3.4");
  assert.equal(normalizeIpForLimit("0:0:0:0:0:ffff:0102:0304"), "1.2.3.4");
  assert.equal(normalizeIpForLimit("fe80::1%eth0"), "fe80:0000:0000:0000");
});

test("checkCss rejects obfuscated and breakout payloads while accepting valid CSS", () => {
  const valid = `.panel { border-radius: 8px; --accent: #aabbcc; content: "hello"; /* subtle */ }`;
  assert.equal(checkCss(valid), valid);
  assert.equal(checkCss(""), "");

  const badPayloads = [
    `body{--a:"/*";background:url(https://evil.example/x);--b:"*/";}`,
    `body{background:\\75\r\nrl(https://evil.example/x)}`,
    `body{background:\\5c 75rl(https://evil.example/x)}`,
    `</style><script>alert(1)</script>`,
    `body{--a:"</style><script>"}`,
    `body{content:"\\3c/style\\3e"}`,
    `body{background:image-set("a" 1x)}`,
    `body{background:src("a")}`,
    `@font-face{font-family:x}`,
    `body{width:expression(alert(1))}`,
    `body{-moz-binding:none}`,
    `body{behavior:none}`,
    `body{--a:"unclosed}`,
    `body{/* unclosed`,
  ];
  for (const css of badPayloads) {
    assert.throws(() => checkCss(css), HttpError, `expected checkCss to reject: ${css}`);
  }
});

test("placeholder change-me-* tokens and production dev prefixes are rejected", () => {
  assert.equal(isValidAdminToken("change-me-01234567890123456789", false), false);
  assert.equal(isValidAdminToken("CHANGE-ME-01234567890123456789", true), false);
  assert.equal(isValidAdminToken("dev-admin-token-0123456789", false), true);
  assert.equal(isValidAdminToken("dev-admin-token-0123456789", true), false);
  assert.equal(isValidAdminToken("dev-lyrics-token-0123456789", true), false);
  assert.equal(isValidAdminToken("dev-workshop-token-0123456789", true), false);
  assert.equal(isValidAdminToken("short-token", false), false);
  assert.equal(isValidAdminToken("prod-admin-token-012345678901", true), true);

  assert.equal(loadPepper("change-me-0123456789012345678901234567", "production"), null);
  assert.equal(loadPepper("Change-Me-0123456789012345678901234567", "development"), null);
  assert.equal(loadPepper("dev-account-pepper-0123456789012345", "production"), null);
  assert.equal(loadPepper("", "production"), null);

  const devPepper = loadPepper("", "development");
  assert.ok(Buffer.isBuffer(devPepper) && devPepper.length === 32);
  assert.equal(existsSync(join(DATA, "dev-account-pepper")), false);
});

test("DATA_DIR and SQLite files receive restrictive POSIX permissions", { skip: process.platform === "win32" }, () => {
  assert.equal(statSync(DATA).mode & 0o777, 0o700);
  assert.equal(statSync(join(DATA, "themes")).mode & 0o777, 0o700);
  assert.equal(statSync(join(DATA, "sc-player.db")).mode & 0o777, 0o600);
});

test("getTheme accepts Authorization: Admin and enforces admin-miss limits without double counting", async () => {
  const reg = await callRoute("POST", "/v1/register", { ip: "198.51.100.10", body: { name: "theme-author" } });
  assert.equal(reg.status, 201);
  const { secret } = reg.body as { secret: string };

  const look = { design: "studio", bg: "none", bgBlur: 0, bgDim: 0, bgReact: 0, panelOpacity: 50, panelBlur: 10, accent: "#112233" };
  const created = await callRoute("POST", "/v1/themes", {
    ip: "198.51.100.10",
    headers: { authorization: `Bearer ${secret}` },
    body: { name: "Hidden", look, css: "" },
  });
  assert.equal(created.status, 201);
  const { id } = created.body as { id: string };

  const adminView = await callRoute("GET", `/v1/themes/${id}`, {
    ip: "198.51.100.11",
    headers: { authorization: `Admin ${process.env.ADMIN_TOKEN_WORKSHOP}` },
  });
  assert.equal(adminView.status, 200);

  // 10 failed admin attempts from one IP are allowed (404), and the 11th hits 429.
  for (let i = 0; i < 10; i++) {
    const miss = await callRoute("GET", `/v1/themes/${id}`, {
      ip: "198.51.100.12",
      headers: { authorization: "Admin wrong-guess-0123456789012345" },
    });
    assert.equal(miss.status, 404);
  }
  const throttled = await callRoute("GET", `/v1/themes/${id}`, {
    ip: "198.51.100.12",
    headers: { authorization: "Admin wrong-guess-0123456789012345" },
  });
  assert.equal(throttled.status, 429);

  // /v1/admin/me counts once per request (10 misses -> 11th 429, not 5 misses).
  for (let i = 0; i < 10; i++) {
    const miss = await callRoute("GET", "/v1/admin/me", {
      ip: "198.51.100.13",
      headers: { authorization: "admin wrong-guess-0123456789012345" },
    });
    assert.equal(miss.status, 404);
  }
  const meThrottled = await callRoute("GET", "/v1/admin/me", {
    ip: "198.51.100.13",
    headers: { authorization: "admin wrong-guess-0123456789012345" },
  });
  assert.equal(meThrottled.status, 429);
});

test("putBackup checks vaults.write_hash ownership inside transaction", async () => {
  const vaultId = "f".repeat(64);
  const ownerToken = "1".repeat(64);
  const attackerToken = "2".repeat(64);

  const created = await callRoute("POST", "/v1/vault", {
    ip: "198.51.100.20",
    body: { id: vaultId, writeToken: ownerToken },
  });
  assert.equal(created.status, 201);

  const blob = Buffer.concat([Buffer.from("SCB1"), Buffer.alloc(60, 5)]);
  const denied = await callRoute("PUT", `/v1/backup/${vaultId}`, {
    ip: "198.51.100.21",
    headers: { "x-backup-write": attackerToken },
    raw: blob,
  });
  assert.equal(denied.status, 403);

  const ok = await callRoute("PUT", `/v1/backup/${vaultId}`, {
    ip: "198.51.100.21",
    headers: { "x-backup-write": ownerToken },
    raw: blob,
  });
  assert.equal(ok.status, 204);
});

test("friend endpoints do not leak code existence via error differences", async () => {
  const a = (await callRoute("POST", "/v1/register", { ip: "198.51.100.30", body: { name: "alice" } })).body as { code: string; secret: string };
  const b = (await callRoute("POST", "/v1/register", { ip: "198.51.100.31", body: { name: "bob" } })).body as { code: string; secret: string };
  const missingCode = "SKY-ZZZZZ";

  const acceptReal = await callRoute("POST", `/v1/friends/${b.code}/accept`, { ip: "198.51.100.30", headers: { authorization: `Bearer ${a.secret}` } });
  const acceptMissing = await callRoute("POST", `/v1/friends/${missingCode}/accept`, { ip: "198.51.100.30", headers: { authorization: `Bearer ${a.secret}` } });
  assert.equal(acceptReal.status, 404);
  assert.equal(acceptMissing.status, 404);
  assert.deepEqual(acceptReal.body, acceptMissing.body);

  const removeReal = await callRoute("DELETE", `/v1/friends/${b.code}`, { ip: "198.51.100.30", headers: { authorization: `Bearer ${a.secret}` } });
  const removeMissing = await callRoute("DELETE", `/v1/friends/${missingCode}`, { ip: "198.51.100.30", headers: { authorization: `Bearer ${a.secret}` } });
  assert.equal(removeReal.status, 200);
  assert.equal(removeMissing.status, 200);
  assert.deepEqual(removeReal.body, removeMissing.body);

  const seenNotFriend = await callRoute("POST", `/v1/chat/${b.code}/seen`, { ip: "198.51.100.30", headers: { authorization: `Bearer ${a.secret}` } });
  assert.equal(seenNotFriend.status, 403);
});

test("theme reports require 3 distinct reporting IPs before auto-hiding", async () => {
  const author = (await callRoute("POST", "/v1/register", { ip: "198.51.100.40", body: { name: "maker" } })).body as { secret: string };
  const look = { design: "studio", bg: "none", bgBlur: 0, bgDim: 0, bgReact: 0, panelOpacity: 50, panelBlur: 10, accent: "#112233" };
  const { id } = (await callRoute("POST", "/v1/themes", { ip: "198.51.100.40", headers: { authorization: `Bearer ${author.secret}` }, body: { name: "PublicTheme", look, css: "" } })).body as { id: string };
  const png = Buffer.from("89504e470d0a1a0a0000000d49484452000000010000000108060000001f15c4890000000d49444154789c6360000002000001e221bc330000000049454e44ae426082", "hex");
  assert.equal((await callRoute("PUT", `/v1/themes/${id}/preview`, { ip: "198.51.100.40", headers: { authorization: `Bearer ${author.secret}` }, raw: png })).status, 204);

  const r1 = (await callRoute("POST", "/v1/register", { ip: "198.51.100.41", body: {} })).body as { secret: string };
  const r2 = (await callRoute("POST", "/v1/register", { ip: "198.51.100.42", body: {} })).body as { secret: string };
  const r3 = (await callRoute("POST", "/v1/register", { ip: "198.51.100.43", body: {} })).body as { secret: string };
  const r4 = (await callRoute("POST", "/v1/register", { ip: "198.51.100.44", body: {} })).body as { secret: string };

  // Three distinct accounts from the same IP do not auto-hide the theme.
  for (const r of [r1, r2, r3]) {
    assert.equal((await callRoute("POST", `/v1/themes/${id}/report`, { ip: "198.51.100.50", headers: { authorization: `Bearer ${r.secret}` }, body: { reason: "sybil" } })).status, 200);
  }
  assert.equal((await callRoute("GET", `/v1/themes/${id}`, { ip: "198.51.100.51" })).status, 200);

  // Two more distinct IPs bring distinct reporters to 3, which auto-hides it; keep clears theme_report_ips.
  assert.equal((await callRoute("POST", `/v1/themes/${id}/report`, { ip: "198.51.100.52", headers: { authorization: `Bearer ${r4.secret}` }, body: { reason: "real" } })).status, 200);
  assert.equal((await callRoute("GET", `/v1/themes/${id}`, { ip: "198.51.100.51" })).status, 200);
  assert.equal((await callRoute("POST", `/v1/themes/${id}/report`, { ip: "198.51.100.53", headers: { authorization: `Bearer ${author.secret}` }, body: { reason: "third-ip" } })).status, 200);
  assert.equal((await callRoute("GET", `/v1/themes/${id}`, { ip: "198.51.100.51" })).status, 404);

  assert.equal((await callRoute("POST", `/v1/admin/themes/${id}/keep`, { ip: "198.51.100.54", headers: { authorization: `Admin ${process.env.ADMIN_TOKEN}` } })).status, 204);
  assert.equal((await callRoute("GET", `/v1/themes/${id}`, { ip: "198.51.100.51" })).status, 200);
});

test("room events cap concurrent SSE streams per member at 5", async () => {
  const host = (await callRoute("POST", "/v1/register", { ip: "198.51.100.60", body: { name: "room-host" } })).body as { secret: string };
  const room = (await callRoute("POST", "/v1/rooms", { ip: "198.51.100.60", headers: { authorization: `Bearer ${host.secret}` }, body: { startTogether: false } })).body as { id: string };

  const streams: Array<{ close: () => void }> = [];
  for (let i = 0; i < 5; i++) {
    const req = Readable.from([]) as unknown as IncomingMessage;
    req.method = "GET";
    req.url = `/v1/rooms/${room.id}/events`;
    req.headers = { authorization: `Bearer ${host.secret}` };
    const closeListeners: Array<() => void> = [];
    req.on = ((ev: string, fn: () => void) => {
      if (ev === "close") closeListeners.push(fn);
      return req;
    }) as typeof req.on;

    let status = 0;
    const resObj = {
      headersSent: false,
      writeHead(s: number) {
        status = s;
        resObj.headersSent = true;
        return resObj;
      },
      write() {
        return true;
      },
      end() {},
      on() {
        return resObj;
      },
      once() {
        return resObj;
      },
    };
    const res = resObj as unknown as ServerResponse;

    await route({ req, res, ip: "198.51.100.60" });
    assert.equal(status, 200);
    streams.push({ close: () => closeListeners.forEach((fn) => fn()) });
  }

  const sixth = await callRoute("GET", `/v1/rooms/${room.id}/events`, {
    ip: "198.51.100.60",
    headers: { authorization: `Bearer ${host.secret}` },
  });
  assert.equal(sixth.status, 429);
  assert.deepEqual(sixth.body, { error: "too many streams" });

  for (const s of streams) s.close();
  rooms.leaveEverywhere(rooms.get(room.id)!.host);
});
