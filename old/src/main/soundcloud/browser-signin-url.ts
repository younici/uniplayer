export const PROTOCOL = "uniplayer";

/**
 * Any printable token without spaces is taken: SoundCloud checks it right after (the account is asked for), and
 * some accounts' cookies are longer or carry other characters than "2-123-456-abc" — those links were refused here.
 */
export const TOKEN = /^[\x21-\x7e]{8,4096}$/;

/** The code from a friend link (`uniplayer://friend/SKY-XXXXX`) among arguments, if there is one. */
export function parseFriendFromArgs(argv: string[]): string | null {
  for (const arg of argv) {
    if (!arg.toLowerCase().startsWith(`${PROTOCOL}://friend/`)) continue;
    const code = arg.slice(`${PROTOCOL}://friend/`.length).replace(/\/+$/, "").toUpperCase();
    if (/^SKY-[2-9A-HJ-NP-Z]{5}$/.test(code)) return code;
  }
  return null;
}

const SIGNIN_PREFIX = /^(?:uniplayer|scplayer):\/\/signin/i;

function cleanToken(raw: string): string | null {
  let token = raw.trim().replace(/\/+$/, "");
  // a cookie kept percent-encoded arrives encoded once more
  if (/%[0-9a-f]{2}/i.test(token)) {
    try {
      token = decodeURIComponent(token);
    } catch {
      /* kept as it came */
    }
  }
  // a cookie value may come in quotes
  token = token.replace(/^"(.*)"$/, "$1").trim();
  return TOKEN.test(token) ? token : null;
}

/**
 * Extracts a SoundCloud `oauth_token` from whatever the user pasted: a deep link (`uniplayer://signin?token=...` or
 * `scplayer://`), a loopback callback URL (`http://127.0.0.1.../callback?...token=...`), cookie/DevTools text
 * (`oauth_token=...`), or a bare token. Rejects SoundCloud profile/track URLs and HTML/whitespace noise.
 */
export function parseFlexibleToken(raw: string): string | null {
  const trimmed = raw.trim();
  if (!trimmed) return null;

  if (/^https?:\/\//i.test(trimmed)) {
    try {
      const url = new URL(trimmed);
      if (url.hostname === "127.0.0.1") {
        const tok = url.searchParams.get("token");
        return tok ? cleanToken(tok) : null;
      }
    } catch {
      return null;
    }
    return null;
  }

  if (SIGNIN_PREFIX.test(trimmed)) {
    try {
      const tok = new URL(trimmed).searchParams.get("token");
      return tok ? cleanToken(tok) : null;
    } catch {
      return null;
    }
  }

  const cookieMatch = /\boauth_token=([^;\s]+)/i.exec(trimmed);
  if (cookieMatch?.[1]) return cleanToken(cookieMatch[1]);

  if (/[\s<>]/.test(trimmed) || trimmed.includes("://")) return null;
  return cleanToken(trimmed);
}

/** The nonce from a `uniplayer://signin?nonce=…&token=…` link among arguments, if present. */
export function parseNonceFromArgs(argv: string[]): string | null {
  for (const arg of argv) {
    if (!SIGNIN_PREFIX.test(arg)) continue;
    try {
      const nonce = new URL(arg).searchParams.get("nonce")?.trim() ?? "";
      if (nonce) return nonce;
    } catch {
      continue;
    }
  }
  return null;
}

/** The token from a `uniplayer://signin?token=…` (or `scplayer://signin?token=…`) link among arguments, if there is one. */
export function parseTokenFromArgs(argv: string[], onLog?: (msg: string) => void): string | null {
  for (const arg of argv) {
    if (!SIGNIN_PREFIX.test(arg)) continue;
    let rawToken: string;
    try {
      rawToken = new URL(arg).searchParams.get("token") ?? "";
    } catch {
      onLog?.("login: browser link that isn't a link");
      continue;
    }
    const token = cleanToken(rawToken);
    if (token) return token;
    // what was wrong with it, never the token itself
    const decoded = rawToken.trim().replace(/\/+$/, "").replace(/^"(.*)"$/, "$1");
    const odd = [...new Set(decoded.replace(/[\w.-]/g, ""))].map((c) => (c.charCodeAt(0) < 0x21 || c.charCodeAt(0) > 0x7e ? `U+${c.charCodeAt(0).toString(16)}` : c)).join(" ");
    onLog?.(`login: browser link without a usable token (length ${decoded.length}${odd ? `, other characters: ${odd}` : ""})`);
  }
  return null;
}
