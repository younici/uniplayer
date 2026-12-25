import assert from "node:assert/strict";
import { mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterEach, beforeEach, test } from "node:test";
import { JsonFile } from "./json-file.ts";

let dir = "";

beforeEach(() => {
  dir = mkdtempSync(join(tmpdir(), "uniplayer-jsonfile-"));
});

afterEach(() => {
  if (dir) rmSync(dir, { recursive: true, force: true });
});

test("missing file starts from defaults without creating .corrupt-* files", () => {
  const filePath = join(dir, "settings.json");
  const errors: string[] = [];
  const store = new JsonFile(filePath, { theme: "dark", count: 0 }, 50, (msg) => errors.push(msg));

  assert.deepEqual(store.get(), { theme: "dark", count: 0 });
  assert.deepEqual(errors, []);
  assert.deepEqual(readdirSync(dir), []);
});

test("corrupt JSON is quarantined to .corrupt-* and falls back to defaults when no .bak exists", () => {
  const filePath = join(dir, "likes.json");
  const corruptContent = '{"liked":[1,2,3';
  writeFileSync(filePath, corruptContent, "utf8");
  const errors: string[] = [];

  const store = new JsonFile(filePath, { liked: [] as number[], label: "default" }, 50, (msg) => errors.push(msg));

  assert.deepEqual(store.get(), { liked: [], label: "default" });
  const files = readdirSync(dir);
  const corruptFiles = files.filter((f) => f.startsWith("likes.json.corrupt-"));
  assert.equal(corruptFiles.length, 1);
  assert.equal(readFileSync(join(dir, corruptFiles[0]!), "utf8"), corruptContent);
  assert.equal(files.includes("likes.json"), false);
  assert.equal(errors.length, 1);
});

test("non-object JSON (null or array) is quarantined and falls back to defaults", () => {
  for (const raw of ["null", "[1,2,3]", '"hello"']) {
    const sub = mkdtempSync(join(dir, "sub-"));
    const filePath = join(sub, "doc.json");
    writeFileSync(filePath, raw, "utf8");
    const errors: string[] = [];

    const store = new JsonFile(filePath, { ok: true }, 50, (msg) => errors.push(msg));

    assert.deepEqual(store.get(), { ok: true });
    const corruptFiles = readdirSync(sub).filter((f) => f.startsWith("doc.json.corrupt-"));
    assert.equal(corruptFiles.length, 1);
    assert.equal(readFileSync(join(sub, corruptFiles[0]!), "utf8"), raw);
    assert.equal(errors.length, 1);
  }
});

test("corrupt primary file with valid .bak recovers backup data and quarantines corrupt primary", () => {
  const filePath = join(dir, "playlists.json");
  const corruptContent = "{not valid json";
  writeFileSync(filePath, corruptContent, "utf8");
  writeFileSync(`${filePath}.bak`, JSON.stringify({ lists: ["Chill", "Focus"] }), "utf8");
  const errors: string[] = [];

  const store = new JsonFile(filePath, { lists: [] as string[], version: 2 }, 50, (msg) => errors.push(msg));

  assert.deepEqual(store.get(), { lists: ["Chill", "Focus"], version: 2 });
  const files = readdirSync(dir);
  const corruptFiles = files.filter((f) => f.startsWith("playlists.json.corrupt-"));
  assert.equal(corruptFiles.length, 1);
  assert.equal(readFileSync(join(dir, corruptFiles[0]!), "utf8"), corruptContent);
  assert.equal(errors.length, 1);
  assert.match(errors[0]!, /recovered|backup|\.bak/i);

  // Verify the primary file was restored on disk so a subsequent startup without flush() still recovers the data.
  const reloadedErrors: string[] = [];
  const reloaded = new JsonFile(filePath, { lists: [] as string[], version: 2 }, 50, (msg) => reloadedErrors.push(msg));
  assert.deepEqual(reloaded.get(), { lists: ["Chill", "Focus"], version: 2 });
  assert.deepEqual(reloadedErrors, []);
});

test("patch() + flush() writes atomically, updates .bak on subsequent flushes, and leaves no .tmp-* files", () => {
  const filePath = join(dir, "nested", "state.json");
  const store = new JsonFile(filePath, { count: 0, name: "a" }, 50);

  store.patch({ count: 1, name: "first" });
  store.flush();
  assert.deepEqual(JSON.parse(readFileSync(filePath, "utf8")), { count: 1, name: "first" });
  assert.equal(readdirSync(join(dir, "nested")).some((f) => f.includes(".tmp-")), false);

  store.patch({ count: 2, name: "second" });
  store.flush();
  assert.deepEqual(JSON.parse(readFileSync(filePath, "utf8")), { count: 2, name: "second" });
  assert.deepEqual(JSON.parse(readFileSync(`${filePath}.bak`, "utf8")), { count: 1, name: "first" });
  const files = readdirSync(join(dir, "nested"));
  assert.equal(files.some((f) => f.includes(".tmp")), false);
});

test("flush() does not throw when target path is a non-empty directory", () => {
  const targetDir = join(dir, "blocked.json");
  const errors: string[] = [];

  const store = new JsonFile(targetDir, { count: 0 }, 50, (msg) => errors.push(msg));
  // Create the blocking non-empty directory after load so it isn't quarantined during construction.
  mkdirSync(targetDir, { recursive: true });
  writeFileSync(join(targetDir, "keep.txt"), "data", "utf8");
  store.patch({ count: 42 });

  assert.doesNotThrow(() => store.flush());
  assert.ok(errors.length >= 1);
  assert.equal(readdirSync(dir).some((f) => f.includes(".tmp")), false);
});

test("debounced patch() writes asynchronously, updates .bak, and leaves no .tmp-* files", async () => {
  const filePath = join(dir, "async", "state.json");
  const errors: string[] = [];
  const store = new JsonFile(filePath, { count: 0, name: "a" }, 20, (msg) => errors.push(msg));

  const waitForFile = async (expected: { count: number; name: string }) => {
    const deadline = Date.now() + 2000;
    while (Date.now() < deadline) {
      try {
        const parsed = JSON.parse(readFileSync(filePath, "utf8")) as { count: number; name: string };
        if (parsed.count === expected.count && parsed.name === expected.name) return;
      } catch {
        /* not written yet */
      }
      await new Promise((resolve) => setTimeout(resolve, 10));
    }
    assert.fail(`Timed out waiting for ${JSON.stringify(expected)}`);
  };

  store.patch({ count: 1, name: "first" });
  await waitForFile({ count: 1, name: "first" });
  assert.deepEqual(errors, []);
  assert.equal(readdirSync(join(dir, "async")).some((f) => f.includes(".tmp-")), false);

  store.patch({ count: 2, name: "second" });
  await waitForFile({ count: 2, name: "second" });
  assert.deepEqual(JSON.parse(readFileSync(filePath, "utf8")), { count: 2, name: "second" });
  assert.deepEqual(JSON.parse(readFileSync(`${filePath}.bak`, "utf8")), { count: 1, name: "first" });
  assert.deepEqual(errors, []);
  assert.equal(readdirSync(join(dir, "async")).some((f) => f.includes(".tmp")), false);
});

test("synchronous flush() supersedes an in-flight debounced write without stale overwrite", async () => {
  const filePath = join(dir, "race.json");
  const errors: string[] = [];
  const store = new JsonFile(filePath, { count: 0 }, 10, (msg) => errors.push(msg));

  store.patch({ count: 1 });
  // Wait just past the debounce timer so the async write is starting/in-flight, then supersede synchronously.
  await new Promise((resolve) => setTimeout(resolve, 11));
  store.patch({ count: 2 });
  store.flush();

  await new Promise((resolve) => setTimeout(resolve, 100));
  assert.deepEqual(JSON.parse(readFileSync(filePath, "utf8")), { count: 2 });
  assert.deepEqual(errors, []);
  assert.equal(readdirSync(dir).some((f) => f.includes(".tmp")), false);
});
