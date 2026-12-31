import type { IncomingMessage, ServerResponse } from "node:http";
import { isIP } from "node:net";

/** An error with an HTTP status; its message goes to the client as { error }, with `extra` fields and `headers`. */
export class HttpError extends Error {
  status: number;
  extra: Record<string, unknown>;
  headers: Record<string, string>;
  constructor(status: number, message: string, extra: Record<string, unknown> = {}, headers: Record<string, string> = {}) {
    super(message);
    this.status = status;
    this.extra = extra;
    this.headers = headers;
  }
}

export const fail = (status: number, message: string, extra?: Record<string, unknown>, headers?: Record<string, string>): never => {
  throw new HttpError(status, message, extra, headers);
};

export function send(res: ServerResponse, status: number, body: unknown, headers: Record<string, string> = {}) {
  const text = body === null ? "" : JSON.stringify(body);
  res.writeHead(status, {
    "content-type": "application/json; charset=utf-8",
    "cache-control": "no-store",
    "x-content-type-options": "nosniff",
    ...headers,
  });
  res.end(text);
}

/** The whole request body, refused past `limit` bytes. */
export function readBody(req: IncomingMessage, limit: number): Promise<Buffer> {
  return new Promise((resolve, reject) => {
    const declared = Number(req.headers["content-length"] ?? 0);
    if (declared > limit) {
      req.on("error", () => {});
      req.resume();
      return reject(new HttpError(413, "too large", {}, { connection: "close" }));
    }
    const parts: Buffer[] = [];
    let size = 0;
    const cleanup = () => {
      req.off("data", onData);
      req.off("end", onEnd);
      req.off("error", onError);
    };
    const onData = (chunk: Buffer) => {
      size += chunk.length;
      if (size > limit) {
        // Stop buffering and drain incoming bytes so the 413 response can flush instead of resetting the socket.
        cleanup();
        req.on("error", () => {});
        req.resume();
        reject(new HttpError(413, "too large", {}, { connection: "close" }));
        return;
      }
      parts.push(chunk);
    };
    const onEnd = () => {
      cleanup();
      resolve(Buffer.concat(parts));
    };
    const onError = (err: Error) => {
      cleanup();
      reject(err);
    };
    req.on("data", onData);
    req.on("end", onEnd);
    req.on("error", onError);
  });
}

export async function readJson(req: IncomingMessage, limit = 64 * 1024): Promise<Record<string, unknown>> {
  const raw = await readBody(req, limit);
  if (!raw.length) return {};
  try {
    const v: unknown = JSON.parse(raw.toString("utf8"));
    if (v && typeof v === "object" && !Array.isArray(v)) return v as Record<string, unknown>;
  } catch {
    /* falls through */
  }
  return fail(400, "bad json");
}

// ---- input checks -------------------------------------------------------------------------------------------------

/** A trimmed one-line string of 1..max characters (control characters removed). */
export function text(v: unknown, max: number, field: string, required = true): string {
  if (v === undefined || v === null || v === "") {
    if (required) fail(400, `${field} missing`);
    return "";
  }
  if (typeof v !== "string") return fail(400, `${field} must be text`);
  // eslint-disable-next-line no-control-regex
  const s = v.replace(/[\u0000-\u001f\u007f]/g, " ").trim();
  if (required && !s) fail(400, `${field} missing`);
  if ([...s].length > max) fail(400, `${field} too long`);
  return s;
}

export function int(v: unknown, min: number, max: number, field: string): number {
  if (typeof v !== "number" || !Number.isInteger(v) || v < min || v > max) return fail(400, `${field} out of range`);
  return v;
}

export function url(v: unknown, hosts: RegExp, field: string): string | null {
  if (v === null || v === undefined || v === "") return null;
  if (typeof v !== "string" || v.length > 500) return fail(400, `${field} bad`);
  let u: URL;
  try {
    u = new URL(v);
  } catch {
    return fail(400, `${field} bad`);
  }
  if (u.protocol !== "https:" || !hosts.test(u.hostname) || u.username || u.password) fail(400, `${field} not allowed`);
  return u.toString();
}

// ---- rate limits --------------------------------------------------------------------------------------------------

export const MAX_BUCKETS = 20_000;

/** Creates a fixed-window in-memory rate limiter whose map never grows past `maxBuckets`. */
export function createLimiter(maxBuckets = MAX_BUCKETS) {
  const buckets = new Map<string, { n: number; reset: number }>();

  // Forget expired windows periodically so idle entries do not linger indefinitely.
  setInterval(() => {
    const now = Date.now();
    for (const [k, b] of buckets) if (b.reset <= now) buckets.delete(k);
  }, 60_000).unref();

  function limit(key: string, max: number, windowMs: number, now = Date.now()) {
    let b = buckets.get(key);
    if (b && b.reset <= now) {
      buckets.delete(key);
      b = undefined;
    }
    if (!b) {
      if (buckets.size >= maxBuckets) {
        // Prune expired entries first, then evict the oldest entries so rotated IPs cannot exhaust memory.
        for (const [k, v] of buckets) if (v.reset <= now) buckets.delete(k);
        for (const k of buckets.keys()) {
          if (buckets.size < maxBuckets) break;
          buckets.delete(k);
        }
      }
      buckets.set(key, { n: 1, reset: now + windowMs });
      return;
    }
    if (++b.n > max) fail(429, "slow down");
  }

  return { limit, size: () => buckets.size, clear: () => buckets.clear() };
}

const defaultLimiter = createLimiter(MAX_BUCKETS);

/** At most `max` hits per `windowMs` for this key (an IP or a device); a 429 past that. */
export function limit(key: string, max: number, windowMs: number) {
  defaultLimiter.limit(key, max, windowMs);
}

/** Parses any valid IPv6 address (including compressed `::` and embedded IPv4) into 8 16-bit groups. */
export function parseIpv6Groups(raw: string): number[] | null {
  const zone = raw.indexOf("%");
  const s = (zone >= 0 ? raw.slice(0, zone) : raw).trim().toLowerCase();
  if (isIP(s) !== 6) return null;
  const halves = s.split("::");
  if (halves.length > 2) return null;

  const parseSide = (part: string): number[] | null => {
    if (!part) return [];
    const tokens = part.split(":");
    const out: number[] = [];
    for (let i = 0; i < tokens.length; i++) {
      const tok = tokens[i]!;
      if (tok.includes(".")) {
        if (i !== tokens.length - 1 || isIP(tok) !== 4) return null;
        const octets = tok.split(".").map(Number);
        out.push((octets[0]! << 8) | octets[1]!, (octets[2]! << 8) | octets[3]!);
      } else {
        if (!/^[0-9a-f]{1,4}$/.test(tok)) return null;
        out.push(parseInt(tok, 16));
      }
    }
    return out;
  };

  if (halves.length === 2) {
    const left = parseSide(halves[0]!);
    const right = parseSide(halves[1]!);
    if (!left || !right) return null;
    const missing = 8 - left.length - right.length;
    if (missing < 1) return null;
    return [...left, ...new Array<number>(missing).fill(0), ...right];
  }
  const groups = parseSide(halves[0]!);
  return groups && groups.length === 8 ? groups : null;
}

const isPrivateOrLoopbackV4 = (a: number, b: number) =>
  a === 127 || a === 10 || (a === 172 && b >= 16 && b <= 31) || (a === 192 && b === 168);

/** Returns true only when the direct TCP peer is loopback, RFC1918, IPv6 link-local, or ULA. */
export function isTrustedProxyPeer(addr: string | undefined): boolean {
  if (!addr) return false;
  const trimmed = addr.trim();
  const zone = trimmed.indexOf("%");
  const s = (zone >= 0 && trimmed.includes(":") ? trimmed.slice(0, zone) : trimmed).toLowerCase();
  const kind = isIP(s);
  if (kind === 4) {
    const [a, b] = s.split(".").map(Number);
    return isPrivateOrLoopbackV4(a!, b!);
  }
  if (kind === 6) {
    const g = parseIpv6Groups(s);
    if (!g) return false;
    if (g[0] === 0 && g[1] === 0 && g[2] === 0 && g[3] === 0 && g[4] === 0 && g[5] === 0xffff) {
      return isPrivateOrLoopbackV4(g[6]! >> 8, g[6]! & 0xff);
    }
    if (g[0] === 0 && g[1] === 0 && g[2] === 0 && g[3] === 0 && g[4] === 0 && g[5] === 0 && g[6] === 0 && g[7] === 1) {
      return true;
    }
    if ((g[0]! & 0xffc0) === 0xfe80) return true;
    if ((g[0]! & 0xfe00) === 0xfc00) return true;
  }
  return false;
}

/** The client's address: reads rightmost valid X-Forwarded-For only from a trusted proxy peer when enabled. */
export function ipOf(req: IncomingMessage, trustProxy: boolean): string {
  const peer = req.socket?.remoteAddress;
  if (trustProxy && isTrustedProxyPeer(peer)) {
    const raw = req.headers["x-forwarded-for"];
    const header = Array.isArray(raw) ? raw.join(",") : String(raw ?? "");
    if (header) {
      const parts = header.split(",");
      // Read from the right so a client cannot spoof earlier X-Forwarded-For entries.
      for (let i = parts.length - 1; i >= 0; i--) {
        const cand = parts[i]!.trim();
        if (cand && isIP(cand)) return cand;
      }
    }
  }
  return peer || "?";
}
