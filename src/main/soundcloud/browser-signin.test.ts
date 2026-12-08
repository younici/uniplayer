import test from "node:test";
import assert from "node:assert/strict";
import { parseFlexibleToken, parseTokenFromArgs, parseFriendFromArgs } from "./browser-signin-url.ts";

test("parseTokenFromArgs extracts clean token from uniplayer://signin URL", () => {
  const url = "uniplayer://signin?token=2-123456-7890abcdef";
  assert.equal(parseTokenFromArgs([url]), "2-123456-7890abcdef");
  assert.equal(parseTokenFromArgs(["scplayer://signin?token=2-123456-7890abcdef"]), "2-123456-7890abcdef");
});

test("parseTokenFromArgs handles trailing slash in path", () => {
  const url = "uniplayer://signin/?token=2-123456-7890abcdef";
  assert.equal(parseTokenFromArgs([url]), "2-123456-7890abcdef");
});

test("parseTokenFromArgs decodes percent-encoded token", () => {
  const raw = "2-123456-7890abcdef";
  const url = `uniplayer://signin?token=${encodeURIComponent(raw)}`;
  assert.equal(parseTokenFromArgs([url]), raw);
});

test("parseTokenFromArgs removes quotes around cookie value", () => {
  const url = 'uniplayer://signin?token="2-123456-7890abcdef"';
  assert.equal(parseTokenFromArgs([url]), "2-123456-7890abcdef");
});

test("parseTokenFromArgs returns null for invalid or missing URLs", () => {
  assert.equal(parseTokenFromArgs([]), null);
  assert.equal(parseTokenFromArgs(["https://soundcloud.com"]), null);
  assert.equal(parseTokenFromArgs(["uniplayer://signin"]), null);
  assert.equal(parseTokenFromArgs(["uniplayer://signin?token=short"]), null);
  assert.equal(parseTokenFromArgs(["uniplayer://signin?token=bad token with spaces"]), null);
});

test("parseFriendFromArgs extracts valid friend code", () => {
  assert.equal(parseFriendFromArgs(["uniplayer://friend/SKY-23456"]), "SKY-23456");
  assert.equal(parseFriendFromArgs(["uniplayer://friend/sky-23456/"]), "SKY-23456");
});

test("parseFriendFromArgs rejects invalid friend codes", () => {
  assert.equal(parseFriendFromArgs([]), null);
  assert.equal(parseFriendFromArgs(["uniplayer://friend/"]), null);
  assert.equal(parseFriendFromArgs(["uniplayer://friend/INVALID"]), null);
  assert.equal(parseFriendFromArgs(["uniplayer://friend/SKY-10000"]), null); // '0' and '1' are excluded
});

test("parseFlexibleToken extracts tokens from deep links, callbacks, cookies, and bare values", () => {
  const tok = "2-123456-7890abcdef";
  assert.equal(parseFlexibleToken(`  ${tok}  `), tok);
  assert.equal(parseFlexibleToken(`"${tok}"`), tok);
  assert.equal(parseFlexibleToken(`uniplayer://signin?token=${encodeURIComponent(tok)}`), tok);
  assert.equal(parseFlexibleToken(`scplayer://signin?token="${tok}"`), tok);
  assert.equal(parseFlexibleToken(`http://127.0.0.1:45821/callback?nonce=abc&token=${encodeURIComponent(tok)}`), tok);
  assert.equal(parseFlexibleToken(`sc_anonymous_id=123; oauth_token=${tok}; other=1`), tok);
  assert.equal(parseFlexibleToken(`oauth_token="${tok}"`), tok);
});

test("parseFlexibleToken rejects SoundCloud URLs, HTML, whitespace, and short strings", () => {
  assert.equal(parseFlexibleToken(""), null);
  assert.equal(parseFlexibleToken("short"), null);
  assert.equal(parseFlexibleToken("https://soundcloud.com/artist/track"), null);
  assert.equal(parseFlexibleToken("https://m.soundcloud.com/user"), null);
  assert.equal(parseFlexibleToken("https://on.soundcloud.com/abc123"), null);
  assert.equal(parseFlexibleToken("http://www.soundcloud.com/discover"), null);
  assert.equal(parseFlexibleToken("<html><body>2-123456-7890abcdef</body></html>"), null);
  assert.equal(parseFlexibleToken("bad token with spaces"), null);
  assert.equal(parseFlexibleToken("https://example.com/?token=2-123456-7890abcdef"), null);
});
