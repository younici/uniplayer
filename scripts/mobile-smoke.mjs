// Run against the Vite bundle. Playwright fulfils only our static files and fakes the
// native bridge, so this never reads app data, streams audio or contacts a real host.
import assert from "node:assert/strict";
import { existsSync, mkdirSync } from "node:fs";
import { resolve } from "node:path";
import { chromium } from "playwright";

const root = resolve("out/renderer");
const screenshots = process.env.MOBILE_SCREENSHOTS;
const failureScreenshots = resolve("out/mobile-smoke-failures");
if (screenshots) mkdirSync(screenshots, { recursive: true });
const origin = "http://127.0.0.1:8099";
assert(existsSync(resolve(root, "index.html")), "Build the renderer with npm run build first.");

const USER_AGENT = "Mozilla/5.0 (Linux; Android 15; Test; wv) AppleWebKit/537.36 Chrome/138.0 Mobile Safari/537.36";

function mockNative({ language, insets, initialResponses, initialFail }) {
  window.__calls = [];
  const pages = { collection: [], items: [], next: null, nextHref: null };
  const responses = {
    "store:get": { prefs: { language, autopilot: true }, history: [], pinnedPlaylists: [] },
    "auth:status": { mode: "public", user: null },
    "room:state": { room: null, me: null, connected: false },
    "data:likedIds": [], "lyricsSync:status": { state: "missing" },
    "connect:state": { connected: false, selfId: null, activeDevice: null, devices: [], playback: null, now: 0 },
    "social:status": { available: true, profile: null },
    "offline:covers": {},
    "offline:list": { playlists: [], trackIds: [], activeTrackIds: [], trackCount: 0, totalBytes: 0 },
    "data:playlists": pages, "data:likes": pages, "data:search": pages, "data:suggest": [],
    "data:tracks": [], "local:list": [], "local:likes": [], "lyrics:get": null,
    ...(initialResponses || {}),
  };
  let id = 0;
  const callbacks = new Map();
  const listeners = new Map();
  const fail = new Set(initialFail || []);
  window.__mock = { responses, fail, emit(event, payload) {
    for (const [handler, name] of listeners) {
      if (event === name) callbacks.get(handler)?.({ payload });
    }
  } };
  window.__TAURI_INTERNALS__ = {
    convertFileSrc: (path) => "http://asset.localhost/" + encodeURIComponent(path),
    transformCallback(cb) {
      callbacks.set(++id, cb);
      return id;
    },
    unregisterCallback(handler) { callbacks.delete(handler); },
    async invoke(cmd, { channel, args, event, handler, eventId } = {}) {
      if (cmd === "plugin:event|listen") {
        listeners.set(handler, event);
        return handler;
      }
      if (cmd === "plugin:event|unlisten") listeners.delete(eventId);
      if (cmd !== "sky_invoke") return;
      window.__calls.push({ channel, args });
      if (window.__mock.fail.has(channel)) throw new Error("Test offline");
      if (channel === "log:write") console.warn(...args);
      if (channel in responses) return responses[channel];
      return null;
    },
  };
  document.addEventListener("DOMContentLoaded", () => {
    for (const [i, side] of ["top", "right", "bottom", "left"].entries()) {
      document.documentElement.style.setProperty("--safe-" + side, insets[i] + "px");
    }
  });
}

async function captureFailure(page, scenarioName) {
  try {
    mkdirSync(failureScreenshots, { recursive: true });
    const safeName = scenarioName.replace(/[^a-zA-Z0-9._-]+/g, "-");
    const filePath = resolve(failureScreenshots, `${safeName}.png`);
    await page.screenshot({ path: filePath, fullPage: true });
    console.error(`Failure screenshot saved: ${filePath}`);
  } catch (screenshotError) {
    console.error(`Could not capture failure screenshot for ${scenarioName}:`, screenshotError);
  }
}

async function withScenario(scenarioName, createPage, fn) {
  const page = await createPage();
  const errors = [];
  page.on("pageerror", (error) => errors.push(error.message));
  if (process.env.DEBUG_MOBILE) page.on("console", (msg) => console.log(msg.type(), msg.text().slice(0, 240)));
  try {
    await fn(page, errors);
  } catch (error) {
    const recentCalls = await page.evaluate(() => window.__calls?.map((c) => c.channel).slice(-20)).catch(() => []);
    console.error(scenarioName, errors, recentCalls);
    await captureFailure(page, scenarioName);
    throw error;
  } finally {
    await page.close();
  }
}

async function createMobilePage(browser, {
  mobile = true,
  width = 393,
  height = 851,
  language = "uk",
  insets = [32, 0, 22, 0],
  reducedMotion = "reduce",
  offline = false,
  initialResponses = null,
  initialFail = null,
} = {}) {
  const page = await browser.newPage({
    viewport: { width, height }, hasTouch: mobile, isMobile: mobile, deviceScaleFactor: 1,
    userAgent: mobile ? USER_AGENT : undefined,
    reducedMotion, locale: language, serviceWorkers: "block",
  });
  page.setDefaultTimeout(5500);
  if (offline) await page.context().setOffline(true);
  await page.route("**/*", async (route) => {
    const url = new URL(route.request().url());
    if (url.origin === "http://asset.localhost") return route.fulfill({ path: resolve("build/icon.png") });
    if (url.origin !== origin || !/^\/(?:assets\/[\w.-]+)?$/.test(url.pathname)) return route.abort();
    await route.fulfill({ path: resolve(root, url.pathname === "/" ? "index.html" : url.pathname.slice(1)) });
  });
  await page.addInitScript(mockNative, { language, insets, initialResponses, initialFail });
  return page;
}

async function swipe(session, from, to, cancel = false) {
  const send = (type, points) => session.send("Input.dispatchTouchEvent", { type, touchPoints: points });
  await send("touchStart", [from]);
  for (let i = 1; i <= 6; i++) {
    await send("touchMove", [{ x: from.x + ((to.x - from.x) * i) / 6, y: from.y + ((to.y - from.y) * i) / 6 }]);
  }
  await send(cancel ? "touchCancel" : "touchEnd", []);
}

async function checkTargets(page, id, selector, insets, minimum = 44) {
  const results = await page.locator(selector).evaluateAll((els, { minimum, insets }) => els.flatMap((el) => {
    const b = el.getBoundingClientRect();
    const [top, right, bottom, left] = insets;
    const center = document.elementFromPoint(b.x + b.width / 2, b.y + b.height / 2);
    if (b.width + 0.5 < minimum || b.height + 0.5 < minimum || b.x < left - 1 || b.y < top - 1 ||
        b.right > innerWidth - right + 1 || b.bottom > innerHeight - bottom + 1 || !el.contains(center))
      return [el.outerHTML.slice(0, 95) + " " + [b.x, b.y, b.width, b.height].map(Math.round).join(",")];
    return [];
  }), { minimum, insets });
  assert(await page.locator(selector).count(), id + " missing " + selector);
  assert.deepEqual(results, [], id + " obscured or small " + selector + " " + results.join(" "));
}

async function run(browser, width, height, language, insets) {
  const id = `${width}x${height}-${language}`;
  await withScenario(
    id,
    () => createMobilePage(browser, { width, height, language, insets }),
    async (page, errors) => {
      const session = await page.context().newCDPSession(page);
      const check = (selector, minimum = 44) => checkTargets(page, id, selector, insets, minimum);
      const back = async () => {
        await page.waitForFunction(() => history.state?.uniplayerBack);
        await page.evaluate(() => history.back());
      };
      const capture = async (name) => {
        await page.evaluate(() => document.fonts.ready.then(() => undefined));
        if (screenshots) await page.screenshot({ path: resolve(screenshots, id + "-" + name + ".png") });
        if (process.env.DEBUG_MOBILE) console.log(name, await page.evaluate(() =>
          Object.fromEntries([".m-main", ".m-dock", ".m-np-body", ".np-cover", ".s-pp", ".s-vol", ".m-np-dock", ".s-fullq", ".s-qi"].map((s) => {
            const el = document.querySelector(s);
            const b = el?.getBoundingClientRect();
            return [s, b && [b.x, b.y, b.width, b.height].map(Math.round)];
          }).filter(([, b]) => b))));
      };

      await page.goto(origin + "/?sc-debug");
      await page.locator(".m-tabs").waitFor();
      await page.evaluate(() => {
        const queue = Array.from({ length: 26 }, (_, i) => ({
          id: 100 + i, title: (i + 1) + " · Невиданно длинное название трека ".repeat(3),
          artist: "Студия инструментальной музыки", user: { id: 2, username: "Studio" },
          durationMs: 231000, artworkUrl: null, waveformUrl: null, permalinkUrl: "", playability: "ok",
        }));
        window.__sc.usePlayer.setState({
          status: "paused", queue, original: queue, pending: [], duration: 231, index: 0, autoFrom: 20,
          source: { kind: "search", query: "Длинное название поисковой выдачи" },
        });
      });
      await page.locator(".m-mini-main:enabled").waitFor();
      await capture("dock");
      await check(".m-tab, .m-touch-btn, .m-mini-main");
      const clipped = await page.locator(".m-tab-label").evaluateAll((labels) =>
        labels.filter((el) => el.scrollWidth > el.clientWidth + 1).map((el) => el.textContent));
      assert.deepEqual(clipped, [], id + " clipped tab " + clipped);

      // Auto-lite checks: Android WebView disables backdrop-filter, .studio-field/.studio-media filter, and WebGL liquid shader.
      const autoLite = await page.evaluate(() => {
        const fieldProbe = document.createElement("div");
        fieldProbe.className = "studio-field";
        const mediaProbe = document.createElement("div");
        mediaProbe.className = "studio-media";
        document.body.append(fieldProbe, mediaProbe);
        const result = {
          attr: document.documentElement.dataset.autoLite,
          hasLiquidCanvas: !!document.querySelector("canvas.studio-field"),
          tabsBackdrop: getComputedStyle(document.querySelector(".m-tabs")).backdropFilter,
          miniBackdrop: getComputedStyle(document.querySelector(".m-mini")).backdropFilter,
          fieldFilter: getComputedStyle(fieldProbe).filter,
          mediaFilter: getComputedStyle(mediaProbe).filter,
        };
        fieldProbe.remove();
        mediaProbe.remove();
        return result;
      });
      assert.equal(autoLite.attr, "true", id + " missing data-auto-lite");
      assert.equal(autoLite.hasLiquidCanvas, false, id + " liquid WebGL canvas should be coerced to cover in auto-lite");
      assert.equal(autoLite.tabsBackdrop, "none", id + " .m-tabs backdropFilter should be none");
      assert.equal(autoLite.miniBackdrop, "none", id + " .m-mini backdropFilter should be none");
      assert.equal(autoLite.fieldFilter, "none", id + " .studio-field filter should be none");
      assert.equal(autoLite.mediaFilter, "none", id + " .studio-media filter should be none");

      // Toast & SkipNotice safe-area bounds and non-overlap with .m-dock in portrait and landscape.
      await page.evaluate(() => {
        window.__sc.useUi.getState().showToast("Повідомлення з довгим текстом для перевірки меж екрану");
        window.__sc.useUi.getState().noteSkipped(window.__sc.usePlayer.getState().queue[0]);
      });
      await page.locator(".toast-host > div").waitFor();
      await page.locator(".skip-notice").waitFor();
      await page.waitForFunction(() =>
        Number(getComputedStyle(document.querySelector(".toast-host > div")).opacity) === 1 &&
        Number(getComputedStyle(document.querySelector(".skip-notice")).opacity) === 1);
      const overlayBounds = await page.evaluate((ins) => {
        const [top, right, bottom, left] = ins;
        const dock = document.querySelector(".m-dock").getBoundingClientRect();
        const checkBox = (name, el) => {
          const b = el.getBoundingClientRect();
          const issues = [];
          if (b.left < left - 1) issues.push(`${name}.left=${Math.round(b.left)}<${left}`);
          if (b.right > innerWidth - right + 1) issues.push(`${name}.right=${Math.round(b.right)}>${innerWidth - right}`);
          if (b.top < top - 1) issues.push(`${name}.top=${Math.round(b.top)}<${top}`);
          if (b.bottom > innerHeight - bottom + 1) issues.push(`${name}.bottom=${Math.round(b.bottom)}>${innerHeight - bottom}`);
          if (b.bottom > dock.top + 1) issues.push(`${name}.bottom=${Math.round(b.bottom)}>dock.top=${Math.round(dock.top)}`);
          return issues;
        };
        return [
          ...checkBox("toast", document.querySelector(".toast-host > div")),
          ...checkBox("skipNotice", document.querySelector(".skip-notice")),
        ];
      }, insets);
      assert.deepEqual(overlayBounds, [], id + " overlay safe-area/dock overlap: " + overlayBounds.join(", "));
      await page.evaluate(() => {
        window.__sc.useUi.getState().dismissToast();
        window.__sc.useUi.getState().clearSkipped();
      });
      await page.locator(".skip-notice").waitFor({ state: "detached" });

      // Modal footer wrap, >= 44px touch targets, and auto-lite scrim backdrop-filter.
      await page.evaluate(() => {
        void window.__sc.ask("Підтвердити дію з довгим підписом для перевірки перенесення кнопок?", "Підтвердити дію зараз", true);
      });
      await page.locator('[role="dialog"]').waitFor();
      await page.waitForFunction(() => Number(getComputedStyle(document.querySelector(".modal-scrim")).opacity) === 1);
      await check('.modal-scrim .s-btn', 44);
      const modalCheck = await page.evaluate(() => {
        const scrim = document.querySelector(".modal-scrim");
        const dialog = scrim.querySelector('[role="dialog"]');
        const footer = dialog.querySelector("form > div:last-child");
        const db = dialog.getBoundingClientRect();
        const overflowing = [...footer.querySelectorAll("button")]
          .filter((btn) => btn.getBoundingClientRect().right > db.right + 1)
          .map((btn) => btn.textContent);
        return {
          scrimBackdrop: getComputedStyle(scrim).backdropFilter,
          flexWrap: getComputedStyle(footer).flexWrap,
          overflowing,
        };
      });
      assert.equal(modalCheck.scrimBackdrop, "none", id + " .modal-scrim backdropFilter should be none");
      assert.equal(modalCheck.flexWrap, "wrap", id + " dialog footer should flex-wrap");
      assert.deepEqual(modalCheck.overflowing, [], id + " overflowing dialog buttons: " + modalCheck.overflowing);
      await back();
      await page.locator('[role="dialog"]').waitFor({ state: "detached" });

      await page.locator(".m-mini-main").tap();
      await page.locator(".m-np-body .s-pp").waitFor();
      await page.waitForFunction(() => Number(getComputedStyle(document.querySelector(".m-np")).opacity) === 1);
      await capture("player");
      await check(".m-stage-controls button, .m-stage-volume input, .m-stage-volume button, .m-np-tab, .m-np-icon, .m-np-top > button");
      await check(".m-stage [role=slider]");
      const wave = await page.locator(".m-stage [role=slider]").boundingBox();
      const point = (r) => ({ x: wave.x + wave.width * r, y: wave.y + wave.height * 0.5 });
      await swipe(session, point(0.1), point(0.65));
      await page.waitForFunction(() => window.__calls.some((c) => c.args?.[0]?.seek?.positionSec > 140));
      const seeks = () => page.evaluate(() => window.__calls.filter((c) => c.args?.[0]?.seek).length);
      const seekCount = await seeks();
      await swipe(session, point(0.2), point(0.8), true);
      assert.equal(await seeks(), seekCount);
      const slider = await page.locator(".m-stage-volume input").boundingBox();
      await swipe(session, { x: slider.x + slider.width * 0.8, y: slider.y + 22 }, { x: slider.x + slider.width * 0.2, y: slider.y + 22 });
      await page.waitForFunction(() => window.__sc.usePlayer.getState().volume < 0.35);
      for (const toggle of [".m-np [data-spectrum-toggle]", ".m-np [data-appearance-toggle]"]) {
        await page.locator(toggle).tap();
        await page.locator(".player-options").waitFor();
        await page.waitForFunction(() => getComputedStyle(document.querySelector(".player-options")).opacity === "1");
        await check(".player-options", 1);
        const popBackdrop = await page.evaluate(() => getComputedStyle(document.querySelector(".player-options")).backdropFilter);
        assert.equal(popBackdrop, "none", id + " .player-options backdropFilter should be none");
        await back();
        await page.locator(".player-options").waitFor({ state: "detached" });
      }

      // Navigating from an overlay opened inside NowPlaying must close NowPlaying.
      await page.locator(".m-np [data-appearance-toggle]").tap();
      await page.locator(".player-options").waitFor();
      await page.waitForFunction(() => getComputedStyle(document.querySelector(".player-options")).opacity === "1");
      const allSettingsBtn = page.locator(".player-options > div:last-child button");
      await allSettingsBtn.scrollIntoViewIfNeeded();
      await allSettingsBtn.tap();
      await page.locator(".m-np").waitFor({ state: "detached" });
      assert.equal(await page.evaluate(() => window.__sc.useNav.getState().route.name), "settings", id + " appearance nav should open settings");
      assert.equal(await page.evaluate(() => window.__sc.useUi.getState().fullOpen), false, id + " appearance nav should close NowPlaying");
      await back();
      await page.waitForFunction(() => window.__sc.useNav.getState().route.name === "home");

      // Re-open NowPlaying and test Queue view, search Back, last-track tap clearance, and autopilot Back.
      await page.locator(".m-mini-main").tap();
      await page.locator(".m-np-body .s-pp").waitFor();
      await page.waitForFunction(() => Number(getComputedStyle(document.querySelector(".m-np")).opacity) === 1);
      await page.locator(".m-np-tab").nth(2).tap();
      await page.locator(".s-qi").first().waitFor({ state: "attached" });
      await capture("queue");
      await check(".m-queue .s-qi:first-child .m-move, .m-queue .s-qi:first-child .queue-actions button, .queue-filter");
      const first = page.locator(".m-queue .m-move").first();
      await first.tap();
      await page.locator('[role="dialog"]').waitFor();
      await back();
      await page.locator('[role="dialog"]').waitFor({ state: "detached" });
      if (height >= 380) {
        const handle = await first.boundingBox();
        const start = { x: handle.x + handle.width / 2, y: handle.y + 22 };
        await swipe(session, start, { x: start.x, y: start.y + 52 });
        await page.waitForFunction(() => window.__sc.usePlayer.getState().queue[1]?.id === 102);
        assert.equal(await page.locator('[role="dialog"]').count(), 0);
      }
      await page.locator(".queue-filter").tap();
      await page.locator(".m-queue input[type=search]").fill("26 ·");
      await page.locator(".m-queue .s-qi .queue-actions button").last().tap();
      assert.equal(await page.evaluate(() => window.__sc.usePlayer.getState().queue.at(-1).id), 124);
      // Back closes Queue search before leaving the queue tab.
      await back();
      await page.locator(".m-queue input[type=search]").waitFor({ state: "detached" });
      assert.equal(await page.locator(".m-queue").count(), 1, id + " queue search Back should stay on queue tab");

      // Last queue track must scroll clear of system nav safe-area & bottom dock and remain tappable.
      const lastQueueItem = page.locator(".m-queue .s-qi").last();
      await lastQueueItem.scrollIntoViewIfNeeded();
      const lastQueueClearance = await page.evaluate((ins) => {
        const rows = document.querySelectorAll(".m-queue .s-qi");
        const last = rows[rows.length - 1];
        const dock = document.querySelector(".m-np-dock").getBoundingClientRect();
        const b = last.getBoundingClientRect();
        const center = document.elementFromPoint(b.x + b.width / 2, b.y + b.height / 2);
        return {
          height: b.height,
          bottom: b.bottom,
          dockTop: dock.top,
          maxSafeBottom: innerHeight - ins[2],
          tappable: last.contains(center),
        };
      }, insets);
      assert(lastQueueClearance.height >= 44, id + " last queue item height < 44: " + lastQueueClearance.height);
      assert(lastQueueClearance.bottom <= lastQueueClearance.dockTop + 1, id + " last queue item overlaps bottom dock");
      assert(lastQueueClearance.bottom <= lastQueueClearance.maxSafeBottom + 1, id + " last queue item overlaps system nav inset");
      assert(lastQueueClearance.tappable, id + " last queue item center obscured");
      await page.evaluate(() => {
        window.__mock.responses["data:stream"] = { url: "file:///fixture", protocol: "progressive", snipped: false };
      });
      const expectedLastId = await page.evaluate(() => window.__sc.usePlayer.getState().queue.at(-1).id);
      await lastQueueItem.tap();
      await page.waitForFunction((idTarget) => {
        const p = window.__sc.usePlayer.getState();
        return p.queue[p.index]?.id === idTarget;
      }, expectedLastId);

      await page.locator(".m-current .m-np-icon").tap();
      await page.locator("#mobile-autopilot").waitFor();
      await back();
      await page.locator("#mobile-autopilot").waitFor({ state: "hidden" });
      await back();
      await page.locator(".m-stage").waitFor();
      await back();
      await page.locator(".m-np").waitFor({ state: "detached" });
      await page.locator(".m-tab").nth(1).tap();
      await page.locator(".m-search").waitFor();
      await back();
      await page.locator(".m-search").waitFor({ state: "detached" });
      assert.equal(await page.evaluate(() => window.__sc.useNav.getState().route.name), "home");
      assert.deepEqual(errors, [], id);
      console.log("OK", id);
    },
  );
}

/**
 * Verifies LIFO Back stacking and rapid double-Back with full animations enabled
 * (no reducedMotion), ensuring AnimatePresence 120ms exits never swallow a second Back press.
 */
async function runStackedBack(browser) {
  const id = "stacked-back-animated";
  await withScenario(
    id,
    () => createMobilePage(browser, {
      width: 412,
      height: 915,
      language: "uk",
      insets: [38, 0, 24, 0],
      reducedMotion: "no-preference",
    }),
    async (page, errors) => {
      const back = async () => {
        await page.waitForFunction(() => history.state?.uniplayerBack);
        await page.evaluate(() => history.back());
      };
      await page.goto(origin + "/?sc-debug");
      await page.locator(".m-tabs").waitFor();
      await page.evaluate(() => {
        const queue = [{
          id: 100, title: "Track", artist: "Artist", user: { id: 2, username: "Artist" },
          durationMs: 180000, artworkUrl: null, waveformUrl: null, permalinkUrl: "", playability: "ok",
        }];
        window.__sc.usePlayer.setState({ status: "paused", queue, original: queue, pending: [], duration: 180, index: 0, autoFrom: -1 });
        window.__sc.useUi.getState().openFull();
      });
      await page.locator(".m-np").waitFor();

      // Stack ConnectSheet (z-[70]) + Dialog (z-[80]) over NowPlaying (priority 30).
      await page.evaluate(() => {
        window.__sc.useConnect.getState().setOpen(true);
        void window.__sc.ask("Confirm stacked dialog?", "OK");
      });
      await page.waitForFunction(() => document.querySelectorAll('[role="dialog"]').length === 2);

      // Back #1 closes only Dialog (higher z-index / LIFO), leaving ConnectSheet open.
      await back();
      await page.waitForFunction(() => window.__sc.useDialog.getState().pending === null);
      assert.equal(await page.evaluate(() => window.__sc.useConnect.getState().open), true, id + " Back #1 should keep lower modal open");

      // Immediately fire Back #2 while Dialog's 120ms AnimatePresence exit is still running.
      await back();
      await page.waitForFunction(() => window.__sc.useConnect.getState().open === false);
      assert.equal(await page.evaluate(() => window.__sc.useUi.getState().fullOpen), true, id + " Back #2 should keep NowPlaying open");

      // Back #3 closes NowPlaying while ConnectSheet's exit animation may still be running.
      await back();
      await page.waitForFunction(() => window.__sc.useUi.getState().fullOpen === false);
      await page.locator(".m-np").waitFor({ state: "detached" });

      // ConnectSheet navigation to settings closes NowPlaying.
      await page.evaluate(() => {
        window.__sc.useUi.getState().openFull();
        window.__sc.useConnect.getState().setOpen(true);
      });
      await page.locator(".modal-scrim .s-btn.pri").waitFor();
      await page.locator(".modal-scrim .s-btn.pri").tap();
      await page.locator(".m-np").waitFor({ state: "detached" });
      assert.equal(await page.evaluate(() => window.__sc.useUi.getState().fullOpen), false, id + " ConnectSheet nav should close NowPlaying");
      assert.equal(await page.evaluate(() => window.__sc.useNav.getState().route.name), "settings", id + " ConnectSheet nav should open settings");

      assert.deepEqual(errors, [], id);
      console.log("OK", id);
    },
  );
}

// The hub transfers its last confirmed snapshot. A seek or pause must reach it first.
async function connectHandoff(page, shot) {
  await page.evaluate(() => {
    window.__sc.useUi.getState().closeFull();
    const { responses, emit } = window.__mock;
    const item = window.__sc.usePlayer.getState().queue[0];
    const track = { ...item, id: 201, title: "Remote track" };
    const now = Date.now();
    responses["connect:state"] = {
      connected: true, selfId: 2, activeDevice: 1, now,
      devices: [
        { id: 1, name: "Laptop", platform: "mac", online: true, lastSeen: now },
        { id: 2, name: "Phone", platform: "android", online: true, lastSeen: now },
      ],
      playback: { track, queue: [item, track], index: 1, position: 5, playing: true, at: now,
        volume: 0.7, muted: false, repeat: "all", shuffle: false },
    };
    emit("sky_event", { channel: "connect:state", payload: responses["connect:state"] });
  });
  await page.locator(".m-mini-title").filter({ hasText: "Remote track" }).waitFor();
  await page.locator(".m-mini-actions button").first().tap();
  const devices = page.locator("[role=dialog]").last();
  await devices.getByText("Перенести сюди").waitFor();
  await page.waitForFunction(() => getComputedStyle(document.querySelector(".connect-sheet")).opacity === "1");
  await shot("connect");
  for (const [width, height] of [[320, 568], [568, 320]]) {
    await page.setViewportSize({ width, height });
    await devices.locator(".connect-devices button").last().scrollIntoViewIfNeeded();
    assert(await devices.evaluate((el) => el.scrollWidth <= el.clientWidth + 1 &&
      [...el.querySelectorAll("button, input[type=range]")].every((button) => {
        const box = button.getBoundingClientRect();
        return box.width >= 43.5 && box.height >= 43.5;
      })), "The Connect controls must fit the screen and be tappable");
  }
  await page.setViewportSize({ width: 393, height: 829 });
  const seek = devices.locator("input[type=range]").first();
  await seek.fill("18");
  await seek.fill("35");
  await devices.getByText("Перенести сюди").tap();
  await page.waitForFunction(() => window.__calls.some((c) => c.channel === "connect:command"));
  const controls = await page.evaluate(() => window.__calls.filter((c) => c.channel === "connect:command" || c.channel === "connect:transfer"));
  assert.deepEqual(controls, [{ channel: "connect:command", args: [{ op: "seek", position: 35 }, 1] }]);
  await page.evaluate(() => {
    const { responses, emit } = window.__mock;
    const old = responses["connect:state"];
    const playback = { ...old.playback, position: 35, at: old.now + 500 };
    responses["connect:state"] = { ...old, playback, now: playback.at };
    emit("sky_event", { channel: "connect:state", payload: responses["connect:state"] });
  });
  await page.waitForFunction(() => window.__calls.some((c) => c.channel === "connect:transfer" && c.args[0] === 2));
  await page.evaluate(() => {
    const { responses, emit } = window.__mock;
    const state = responses["connect:state"];
    emit("sky_event", { channel: "connect:command", payload: { op: "transfer", playback: state.playback, fromDevice: 1 } });
    emit("sky_event", { channel: "connect:state", payload: { ...state, activeDevice: 2 } });
  });
  await page.waitForFunction(() => window.__calls.some((c) =>
    c.channel === "audio:command" && c.args[0]?.load?.meta.id === 201 && c.args[0].load.startAtSec === 35 && c.args[0].load.autoplay));
  await page.evaluate(() => window.__mock.emit("audio:event", "playing"));
  await page.waitForFunction(() => window.__calls.some((c) => c.channel === "connect:push" && c.args[0].track.id === 201));
  await page.evaluate(() => window.__sc.player.pause());
  await devices.getByText("Laptop", { exact: true }).tap();
  await page.waitForFunction(() => window.__calls.some((c) => c.channel === "connect:transfer" && c.args[0] === 1));
  const last = await page.evaluate(() => window.__calls.filter((c) => c.channel === "connect:push" || c.channel === "connect:transfer").slice(-2));
  assert.equal(last[0].channel, "connect:push");
  assert.equal(last[0].args[0].playing, false);
  assert.deepEqual(last[0].args[0].queue.map((t) => t.id), [100, 201]);
  assert.equal(last[1].channel, "connect:transfer");
}

/**
 * Stage 1 §1 & Stage 4 system controls:
 * Two-device Connect session with an empty local queue (queue: [], index: -1, status: "idle").
 * Verifies on-screen Next, Android Media3 remoteAction, desktop/system player:command,
 * connection-loss fallback, and bidirectional playback transfer with single-device enforcement.
 */
async function connectEmptyLocalQueue(browser) {
  const id = "connect-empty-local-queue";
  await withScenario(
    id,
    () => createMobilePage(browser, { width: 393, height: 851, language: "en", insets: [32, 0, 22, 0] }),
    async (page, errors) => {
      await page.goto(origin + "/?sc-debug");
      await page.locator(".m-tabs").waitFor();

      await page.evaluate(() => {
        const { responses, emit } = window.__mock;
        responses["data:stream"] = { url: "file:///fixture", protocol: "progressive", snipped: false };
        const p = window.__sc.usePlayer.getState();
        if (p.queue.length !== 0 || p.index !== -1 || p.status !== "idle") {
          throw new Error("Expected empty idle local queue");
        }
        const now = Date.now();
        const track201 = {
          id: 201, title: "Laptop active track", artist: "Laptop Studio",
          user: { id: 2, username: "Laptop Studio" }, durationMs: 200000,
          artworkUrl: null, waveformUrl: null, permalinkUrl: "", playability: "ok",
        };
        const track202 = {
          id: 202, title: "Laptop second track", artist: "Laptop Studio",
          user: { id: 2, username: "Laptop Studio" }, durationMs: 195000,
          artworkUrl: null, waveformUrl: null, permalinkUrl: "", playability: "ok",
        };
        responses["connect:state"] = {
          connected: true,
          selfId: 2,
          activeDevice: 1,
          now,
          devices: [
            { id: 1, name: "Laptop", platform: "mac", online: true, lastSeen: now },
            { id: 2, name: "Phone", platform: "android", online: true, lastSeen: now },
          ],
          playback: {
            track: track201,
            queue: [track201, track202],
            index: 0,
            position: 30,
            playing: true,
            at: now,
            volume: 0.7,
            muted: false,
            repeat: "off",
            shuffle: false,
          },
        };
        emit("sky_event", { channel: "connect:state", payload: responses["connect:state"] });
      });
      await page.locator(".m-mini-title").filter({ hasText: "Laptop active track" }).waitFor();

      const clearCalls = () => page.evaluate(() => { window.__calls.length = 0; });
      const getCmdCalls = () => page.evaluate(() =>
        window.__calls.filter((c) => c.channel === "connect:command" || c.channel === "audio:command"),
      );

      // 1. Clicking on-screen Next emits connect:command { op: "next" } targeting device 1.
      await clearCalls();
      await page.locator(".m-mini-actions button").last().tap();
      await page.waitForFunction(() => window.__calls.some((c) => c.channel === "connect:command"));
      assert.deepEqual(await getCmdCalls(), [
        { channel: "connect:command", args: [{ op: "next" }, 1] },
      ], "on-screen Next should route to device 1");

      // 2. Emitting native Android audio:event { remoteAction: "next" } emits connect:command { op: "next" } and NO audio:command.
      await clearCalls();
      await page.evaluate(() => window.__mock.emit("audio:event", { remoteAction: "next" }));
      await page.waitForFunction(() => window.__calls.some((c) => c.channel === "connect:command"));
      assert.deepEqual(await getCmdCalls(), [
        { channel: "connect:command", args: [{ op: "next" }, 1] },
      ], "remoteAction next should route to device 1 without local audio:command");

      // 3. Emitting sky_event player:command playPause emits connect:command { op: "toggle" } and NO audio:command.
      await clearCalls();
      await page.evaluate(() => window.__mock.emit("sky_event", { channel: "player:command", payload: "playPause" }));
      await page.waitForFunction(() => window.__calls.some((c) => c.channel === "connect:command"));
      assert.deepEqual(await getCmdCalls(), [
        { channel: "connect:command", args: [{ op: "toggle" }, 1] },
      ], "player:command playPause should route toggle to device 1 without local audio:command");

      // 4. Emitting audio:event { remoteAction: { seek: { positionSec: 45 } } } emits connect:command { op: "seek", position: 45 }.
      await clearCalls();
      await page.evaluate(() => window.__mock.emit("audio:event", { remoteAction: { seek: { positionSec: 45 } } }));
      await page.waitForFunction(() => window.__calls.some((c) => c.channel === "connect:command"));
      assert.deepEqual(await getCmdCalls(), [
        { channel: "connect:command", args: [{ op: "seek", position: 45 }, 1] },
      ], "remoteAction seek should route seek 45s to device 1");

      // 5. Connection-loss fallback: Laptop offline clears remote controls and ignores remoteAction: "next".
      await clearCalls();
      await page.evaluate(() => {
        const { responses, emit } = window.__mock;
        const prev = responses["connect:state"];
        responses["connect:state"] = {
          ...prev,
          devices: prev.devices.map((d) => (d.id === 1 ? { ...d, online: false } : d)),
        };
        emit("sky_event", { channel: "connect:state", payload: responses["connect:state"] });
      });
      await page.locator(".m-mini-title").waitFor({ state: "detached" });
      await page.waitForFunction(() => {
        const buttons = document.querySelectorAll(".m-mini-actions button");
        return buttons[1]?.disabled === true && buttons[2]?.disabled === true;
      });
      await page.evaluate(() => window.__mock.emit("audio:event", { remoteAction: "next" }));
      await page.waitForTimeout(150);
      assert.deepEqual(await getCmdCalls(), [], "offline activeDevice must not emit connect:command or audio:command");

      // 6. Bidirectional transfer & single-device playback: Laptop (1) -> Phone (2) at 35s playing, then Laptop (1) takes back.
      await clearCalls();
      await page.evaluate(() => {
        const { responses, emit } = window.__mock;
        const prev = responses["connect:state"];
        const now = Date.now();
        const playback = { ...prev.playback, position: 35, playing: true, at: now };
        const onlineState = {
          ...prev,
          now,
          activeDevice: 1,
          devices: prev.devices.map((d) => (d.id === 1 ? { ...d, online: true, lastSeen: now } : d)),
          playback,
        };
        responses["connect:state"] = onlineState;
        emit("sky_event", { channel: "connect:state", payload: onlineState });
        emit("sky_event", { channel: "connect:command", payload: { op: "transfer", playback, fromDevice: 1 } });
        responses["connect:state"] = { ...onlineState, activeDevice: 2 };
        emit("sky_event", { channel: "connect:state", payload: responses["connect:state"] });
      });
      await page.waitForFunction(() => window.__calls.some((c) =>
        c.channel === "audio:command" &&
        c.args?.[0]?.load?.meta?.id === 201 &&
        c.args[0].load.startAtSec === 35 &&
        c.args[0].load.autoplay === true,
      ));
      await page.evaluate(() => window.__mock.emit("audio:event", "playing"));
      await page.waitForFunction(() => window.__sc.usePlayer.getState().status === "playing");
      await page.waitForFunction(() => window.__calls.some((c) =>
        c.channel === "connect:push" && c.args?.[0]?.track?.id === 201,
      ));

      // Laptop takes back playback -> Phone must pause locally so only one device plays.
      await clearCalls();
      await page.evaluate(() => {
        const { responses, emit } = window.__mock;
        const prev = responses["connect:state"];
        responses["connect:state"] = { ...prev, activeDevice: 1, now: Date.now() };
        emit("sky_event", { channel: "connect:state", payload: responses["connect:state"] });
      });
      await page.waitForFunction(() => window.__calls.some((c) =>
        c.channel === "audio:command" && c.args?.[0] === "pause",
      ));
      assert.equal(await page.evaluate(() => window.__sc.usePlayer.getState().status), "paused", "Phone must pause when Laptop reclaims activeDevice");
      assert.deepEqual(errors, [], id);
      console.log("OK", id);
    },
  );
}

/**
 * Stage 4 Offline acceptance criterion:
 * Cold start in airplane/offline mode plays downloaded tracks and displays cached covers
 * in the mini-player, full player, and queue.
 */
async function offlineColdStart(browser) {
  const id = "offline-cold-start";
  const plArt = "https://i1.sndcdn.com/offline-pl.jpg";
  const track301Art = "https://i1.sndcdn.com/offline-301.jpg";
  const track302Art = "https://i1.sndcdn.com/offline-302.jpg";
  const pl = {
    id: "pl-offline-1",
    title: "Offline Cold Mix",
    artworkUrl: plArt,
    trackCount: 2,
    isAlbum: false,
    permalinkUrl: "",
    user: { id: 7, username: "Offline Studio" },
  };
  const tracks = [
    {
      id: 301, title: "Cached Track One", artist: "Offline Studio",
      user: { id: 7, username: "Offline Studio" }, durationMs: 180000,
      artworkUrl: track301Art, waveformUrl: null, permalinkUrl: "", playability: "ok",
    },
    {
      id: 302, title: "Cached Track Two", artist: "Offline Studio",
      user: { id: 7, username: "Offline Studio" }, durationMs: 210000,
      artworkUrl: track302Art, waveformUrl: null, permalinkUrl: "", playability: "ok",
    },
  ];

  await withScenario(
    id,
    () => createMobilePage(browser, {
      width: 393,
      height: 851,
      language: "en",
      insets: [32, 0, 22, 0],
      offline: true,
      initialFail: ["data:playlists", "social:status"],
      initialResponses: {
        "offline:list": {
          playlists: [{ playlist: pl, status: "downloaded", totalTracks: 2, downloadedTracks: 2, bytes: 102400 }],
          trackIds: [301, 302],
          activeTrackIds: [],
          trackCount: 2,
          totalBytes: 102400,
        },
        "offline:covers": {
          [plArt]: "/offline/covers/pl.jpg",
          [track301Art]: "/offline/covers/301.jpg",
          [track302Art]: "/offline/covers/302.jpg",
        },
        "data:playlist": pl,
        "data:playlistTracks": { items: tracks, next: null },
        "data:stream": { url: "file:///offline/301.mp3", protocol: "progressive", snipped: false },
        "audio:position": { mediaId: "301", positionSec: 12, durationSec: 180, playing: true, ended: false, buffering: false },
      },
    }),
    async (page, errors) => {
      await page.goto(origin + "/?sc-debug");
      await page.locator(".m-tabs").waitFor();
      assert.equal(await page.evaluate(() => navigator.onLine), false, "Cold start must be offline");

      // Open Library -> Playlists and tap the downloaded playlist.
      await page.locator(".m-tab").nth(2).tap();
      await page.getByText("Offline Cold Mix", { exact: true }).waitFor();
      await page.getByText("Offline Cold Mix", { exact: true }).tap();
      await page.getByText("Cached Track One", { exact: true }).waitFor();
      await page.getByText("Cached Track One", { exact: true }).tap();

      await page.waitForFunction(() => window.__calls.some((c) =>
        c.channel === "audio:command" &&
        c.args?.[0]?.load?.url === "file:///offline/301.mp3" &&
        c.args[0].load.meta?.id === 301,
      ));
      await page.evaluate(() => window.__mock.emit("audio:event", "playing"));
      await page.evaluate(() => window.__mock.emit("audio:event", { time: { positionSec: 12 } }));

      // Mini-player cached cover.
      await page.waitForFunction(() => {
        const img = document.querySelector(".m-mini-art img");
        return img && img.complete && img.naturalWidth > 0 && /^http:\/\/asset\.localhost\//.test(img.src);
      });

      // Full player cached cover.
      await page.locator(".m-mini-main").tap();
      await page.locator(".m-np-body .s-pp").waitFor();
      await page.waitForFunction(() => {
        const img = document.querySelector(".np-cover img");
        return img && img.complete && img.naturalWidth > 0 && /^http:\/\/asset\.localhost\//.test(img.src);
      });

      // Queue cached covers (both current banner and upcoming track row).
      await page.locator(".m-np-tab").nth(2).tap();
      await page.waitForFunction(() => {
        const cur = document.querySelector(".m-current img");
        const nextRow = document.querySelector(".m-queue .s-qi img");
        return (
          cur && cur.complete && cur.naturalWidth > 0 && /^http:\/\/asset\.localhost\//.test(cur.src) &&
          nextRow && nextRow.complete && nextRow.naturalWidth > 0 && /^http:\/\/asset\.localhost\//.test(nextRow.src)
        );
      });

      assert.deepEqual(errors, [], id);
      console.log("OK", id);
    },
  );
}

/**
 * Stage 4 checks for increased root font size (125% / 20px) and open virtual keyboard (height 460px)
 * across EN, RU, and UK at 320px and 393px widths.
 */
async function runAccessibilityAndKeyboard(browser) {
  for (const language of ["en", "ru", "uk"]) {
    const id = `font-keyboard-${language}`;
    await withScenario(
      id,
      () => createMobilePage(browser, { width: 393, height: 851, language, insets: [32, 0, 22, 0] }),
      async (page, errors) => {
        await page.goto(origin + "/?sc-debug");
        await page.locator(".m-tabs").waitFor();
        await page.evaluate(() => {
          document.documentElement.style.fontSize = "20px";
          const queue = Array.from({ length: 8 }, (_, i) => ({
            id: 400 + i,
            title: `${i + 1} · Long Track Title For Accessibility Font Scaling`,
            artist: "Acoustic Ensemble",
            user: { id: 9, username: "Ensemble" },
            durationMs: 185000,
            artworkUrl: null,
            waveformUrl: null,
            permalinkUrl: "",
            playability: "ok",
          }));
          window.__sc.usePlayer.setState({
            status: "paused",
            queue,
            original: queue,
            pending: [],
            duration: 185,
            index: 0,
            autoFrom: -1,
            source: { kind: "static" },
          });
        });

        // 1. Increased font size (125%) across 393px and 320px: tabs, mini-player, NowPlaying, Queue.
        for (const [width, height] of [[393, 851], [320, 568]]) {
          await page.setViewportSize({ width, height });
          await checkTargets(page, `${id}-${width}`, ".m-tab, .m-touch-btn, .m-mini-main", [32, 0, 22, 0]);
          const shellCheck = await page.evaluate(() => ({
            overflow: document.documentElement.scrollWidth > window.innerWidth + 1,
            clippedTabs: [...document.querySelectorAll(".m-tab-label")]
              .filter((el) => el.scrollWidth > el.clientWidth + 1)
              .map((el) => el.textContent),
          }));
          assert.equal(shellCheck.overflow, false, `${id}-${width} horizontal overflow at 20px font`);
          assert.deepEqual(shellCheck.clippedTabs, [], `${id}-${width} clipped tabs at 20px font: ${shellCheck.clippedTabs}`);
        }

        // Open NowPlaying & Queue at 320px with 20px font.
        await page.locator(".m-mini-main").tap();
        await page.locator(".m-np-body .s-pp").waitFor();
        await page.waitForFunction(() => Number(getComputedStyle(document.querySelector(".m-np")).opacity) === 1);
        await checkTargets(page, `${id}-320-np`, ".m-stage-controls button, .m-np-tab, .m-np-icon, .m-np-top > button", [32, 0, 22, 0]);
        await page.locator(".m-np-tab").nth(2).tap();
        await page.locator(".m-queue .s-qi").first().waitFor();

        // 2. Open virtual keyboard on Queue search (393x460).
        await page.setViewportSize({ width: 393, height: 460 });
        await page.locator(".queue-filter").tap();
        const queueInput = page.locator(".m-queue input[type=search]");
        await queueInput.waitFor();
        await queueInput.fill("4 ·");
        const queueKbCheck = await page.evaluate(() => {
          const input = document.querySelector(".m-queue input[type=search]");
          const row = document.querySelector(".m-queue .s-qi");
          const ib = input.getBoundingClientRect();
          const rb = row?.getBoundingClientRect();
          return {
            overflow: document.documentElement.scrollWidth > window.innerWidth + 1,
            inputVisible: ib.width > 100 && ib.right <= innerWidth + 1 && ib.bottom <= innerHeight + 1,
            rowFits: !!rb && rb.right <= innerWidth + 1,
          };
        });
        assert.equal(queueKbCheck.overflow, false, `${id} queue search overflow with keyboard`);
        assert.equal(queueKbCheck.inputVisible, true, `${id} queue search input must be visible with keyboard`);
        assert.equal(queueKbCheck.rowFits, true, `${id} filtered queue row must fit width with keyboard`);

        // Close Queue search and NowPlaying before testing Search and Inbox forms.
        await page.evaluate(() => window.__sc.useUi.getState().closeFull());
        await page.locator(".m-np").waitFor({ state: "detached" });

        // 3. Open virtual keyboard on Search input (393x460).
        await page.locator(".m-tab").nth(1).tap();
        const searchInput = page.locator(".m-search input[type=search]");
        await searchInput.waitFor();
        await searchInput.fill("ambient");
        const searchKbCheck = await page.evaluate(() => {
          const box = document.querySelector(".m-search");
          const b = box.getBoundingClientRect();
          return {
            overflow: box.scrollWidth > box.clientWidth + 1 || document.documentElement.scrollWidth > window.innerWidth + 1,
            visible: b.bottom <= innerHeight + 1 && b.right <= innerWidth + 1,
          };
        });
        assert.equal(searchKbCheck.overflow, false, `${id} search bar overflow with keyboard`);
        assert.equal(searchKbCheck.visible, true, `${id} search bar clipped with keyboard`);

        // 4. Open virtual keyboard + 20px font on Inbox Join form, AddFriend form, Chat messages, and SendSheet.
        await page.locator(".m-tab").nth(3).tap();
        const joinForm = page.locator(".m-main form[data-keys-own]").first();
        await joinForm.waitFor();
        for (const width of [393, 320]) {
          await page.setViewportSize({ width, height: 460 });
          await joinForm.locator("button[type=submit]").scrollIntoViewIfNeeded();
          const joinCheck = await joinForm.evaluate((el) => {
            const btn = el.querySelector("button[type=submit]");
            const b = btn.getBoundingClientRect();
            return {
              fitsWidth: el.scrollWidth <= el.clientWidth + 1 && el.getBoundingClientRect().right <= innerWidth + 1,
              submitVisible: b.bottom <= innerHeight + 1 && b.right <= innerWidth + 1 && b.height >= 44,
            };
          });
          assert.equal(joinCheck.fitsWidth, true, `${id}-${width} join form overflow`);
          assert.equal(joinCheck.submitVisible, true, `${id}-${width} join submit obscured/small`);
        }

        // Switch to registered Inbox with friends + messages and verify AddFriend form, chat bubbles, and SendSheet.
        await page.setViewportSize({ width: 393, height: 460 });
        await page.evaluate(() => {
          const { responses } = window.__mock;
          const friend = { code: "SKY-FRIEND", name: "Alex Studio", since: 10, now: null };
          const profile = { name: "Listener", code: "SKY-SELF1", shareNow: false };
          responses["social:status"] = { available: true, profile };
          responses["social:friends"] = { incoming: [], outgoing: [], friends: [friend] };
          responses["social:addFriend"] = { incoming: [], outgoing: [{ code: "SKY-NEW01", name: "New", since: 11 }], friends: [friend] };
          responses["social:send"] = [901];
          responses["social:chat"] = [
            {
              id: 1, mine: false, state: "", sent: 1000, seen: true,
              track: { id: 501, title: "Very Long Incoming Track Title For Chat Bubble Width Check", artist: "Artist", durationMs: 120000, artworkUrl: null, permalinkUrl: "" },
            },
            {
              id: 2, mine: true, state: "liked", sent: 2000, seen: true,
              track: { id: 502, title: "Outgoing Track Title", artist: "Studio", durationMs: 95000, artworkUrl: null, permalinkUrl: "" },
            },
          ];
          window.__sc.useSocial.getState().setStatus(responses["social:status"]);
          window.__sc.useSocial.getState().setFriends(responses["social:friends"]);
        });

        const addFriendForm = page.locator(".m-main form[data-keys-own]").first();
        await addFriendForm.waitFor();
        await addFriendForm.locator("input").fill("SKY-NEW01");
        const addBtn = addFriendForm.locator("button[type=submit]");
        await addBtn.scrollIntoViewIfNeeded();
        assert(await addFriendForm.evaluate((el) => el.scrollWidth <= el.clientWidth + 1 && el.getBoundingClientRect().right <= innerWidth + 1), `${id} add friend form overflow`);
        await addBtn.tap();
        await page.waitForFunction(() => window.__calls.some((c) => c.channel === "social:addFriend"));

        // Open chat and verify messages fit width and chatHint collapses on 460px keyboard viewport.
        await page.getByText("Alex Studio", { exact: true }).tap();
        await page.getByText("Outgoing Track Title", { exact: true }).waitFor();
        for (const width of [393, 320]) {
          await page.setViewportSize({ width, height: 460 });
          const chatCheck = await page.evaluate(() => {
            const chat = document.querySelector(".inbox-chat");
            const header = chat.querySelector("header");
            const hint = chat.querySelector(":scope > p:last-child");
            const bubbles = [...chat.querySelectorAll("button.group")];
            return {
              chatOverflow: chat.scrollWidth > chat.clientWidth + 1 || chat.getBoundingClientRect().right > innerWidth + 1,
              headerOverflow: header.scrollWidth > header.clientWidth + 1,
              hintHidden: hint ? getComputedStyle(hint).display === "none" : true,
              bubblesFit: bubbles.length >= 2 && bubbles.every((b) => b.getBoundingClientRect().right <= innerWidth + 1 && b.scrollWidth <= b.clientWidth + 1),
            };
          });
          assert.equal(chatCheck.chatOverflow, false, `${id}-${width} chat container overflow`);
          assert.equal(chatCheck.headerOverflow, false, `${id}-${width} chat header overflow`);
          assert.equal(chatCheck.hintHidden, true, `${id}-${width} chat hint should hide when keyboard open (height 460)`);
          assert.equal(chatCheck.bubblesFit, true, `${id}-${width} chat bubbles overflow`);
        }

        // Open SendSheet at 393x460 with 20px font and verify friend selection + Send button remain operable.
        await page.setViewportSize({ width: 393, height: 460 });
        await page.evaluate(() => {
          window.__sc.useSocial.getState().openSend(window.__sc.usePlayer.getState().queue[0]);
        });
        const sendDialog = page.locator('[role="dialog"]').last();
        await sendDialog.waitFor();
        await sendDialog.locator('[role="checkbox"]').first().tap();
        const sendBtn = sendDialog.locator(".s-btn.pri");
        await sendBtn.scrollIntoViewIfNeeded();
        assert(await sendDialog.evaluate((el) => el.scrollWidth <= el.clientWidth + 1 && el.getBoundingClientRect().right <= innerWidth + 1), `${id} SendSheet overflow`);
        await sendBtn.tap();
        await page.waitForFunction(() => window.__calls.some((c) => c.channel === "social:send"));

        assert.deepEqual(errors, [], id);
        console.log("OK", id);
      },
    );
  }
}

// Exercise the Android reports with a real renderer, an isolated bridge and local image bytes.
async function androidRegressions(browser) {
  const id = "android-regressions";
  await withScenario(
    id,
    () => createMobilePage(browser, { width: 393, height: 829, language: "uk", insets: [32, 0, 22, 0] }),
    async (page, errors) => {
      const shot = async (name) => {
        if (screenshots) await page.screenshot({ path: resolve(screenshots, "android-" + name + ".png") });
      };

      await page.goto(origin + "/?sc-debug");
      await page.locator(".m-tabs").waitFor();
      await page.locator(".m-tab").nth(3).tap();
      const form = page.locator(".m-main form[data-keys-own]").first();
      await form.waitFor();
      for (const width of [393, 320]) {
        await page.setViewportSize({ width, height: width === 393 ? 829 : 460 });
        await form.locator("input").first().scrollIntoViewIfNeeded();
        await shot("join-" + width);
        assert(await form.evaluate((el) => el.scrollWidth <= el.clientWidth + 1 && el.getBoundingClientRect().right <= innerWidth));
      }
      await page.setViewportSize({ width: 393, height: 829 });
      await page.evaluate(() => {
        const { responses, fail } = window.__mock;
        const { useSocial, useNav } = window.__sc;
        useNav.getState().open("home", { name: "home" });
        useSocial.setState({ status: null, refreshFailed: true });
        fail.add("social:status");
        fail.add("social:chat");
        responses["social:status"] = { available: true, profile: { name: "Test", code: "SKY-TEST1", shareNow: false } };
        responses["social:friends"] = { incoming: [], outgoing: [], friends: [{ code: "SKY-TEST2", name: "Studio example", since: 10, now: null }] };
      });
      await page.locator(".m-tab").nth(3).tap();
      const retry = page.locator(".m-main [role=status] button");
      await retry.waitFor();
      assert.equal(await form.count(), 0);
      await page.evaluate(() => window.__mock.fail.delete("social:status"));
      await retry.tap();
      await page.getByText("Studio example", { exact: true }).tap();
      await retry.waitFor();
      await page.evaluate(() => {
        window.__mock.fail.delete("social:chat");
        window.__mock.responses["social:chat"] = [1, 2].map((id) => ({
          id, mine: false, state: "", sent: 1000, seen: true,
          track: { id, title: "Example track " + id, artist: "Studio", durationMs: 84000, artworkUrl: null, permalinkUrl: "" },
        }));
      });
      await retry.tap();
      await page.getByText("Example track 2", { exact: true }).waitFor();
      await shot("chat");
      assert.equal(await page.locator(".m-back:visible").count(), 0);
      await page.setViewportSize({ width: 320, height: 568 });
      await shot("chat-320");
      assert(await page.locator(".inbox-chat header").evaluate((el) => el.scrollWidth <= el.clientWidth));
      await page.setViewportSize({ width: 393, height: 829 });
      await page.evaluate(() => history.back());
      await page.waitForFunction(() => window.__sc.useSocial.getState().open === null);

      // The first profile check can succeed before account sync restores the messenger.
      // Leave Inbox open throughout and deliver a late anonymous response after sign-in.
      await page.evaluate(() => {
        const { responses, emit } = window.__mock;
        window.__sc.useSocial.getState().setStatus({ available: true, profile: null });
        const profile = responses["social:status"];
        responses["social:status"] = new Promise((resolve) => {
          window.__mock.finishOldCheck = () => resolve({ available: true, profile: null });
        });
        emit("sky_event", { channel: "sync:status", payload: { state: "idle", mode: "account", signedOut: false } });
        responses["social:status"] = profile;
      });
      await form.waitFor();
      await page.evaluate(() => {
        const { emit, responses } = window.__mock;
        emit("sky_event", { channel: "social:status", payload: responses["social:status"] });
      });
      const friend = page.getByText("Studio example", { exact: true });
      await friend.waitFor();
      await page.evaluate(() => window.__mock.finishOldCheck());
      await friend.tap();
      await page.getByText("Example track 2", { exact: true }).waitFor();
      await page.evaluate(() => history.back());
      await page.waitForFunction(() => window.__sc.useSocial.getState().open === null);

      // Manual sync alone should also recover an Inbox that missed the restoration event.
      await page.evaluate(() => window.__sc.useSocial.getState().setStatus({ available: true, profile: null }));
      await form.waitFor();
      await page.evaluate(() => window.__mock.emit("sky_event", {
        channel: "sync:status", payload: { state: "idle", mode: "account", signedOut: false },
      }));
      await friend.waitFor();
      assert.equal(await page.evaluate(() => window.__calls.some((c) => c.channel === "social:join")), false);

      await page.evaluate(() => {
        const { responses, emit } = window.__mock;
        const artworkUrl = "https://i1.sndcdn.com/test-large.jpg";
        responses["offline:covers"] = { [artworkUrl]: "/offline/covers/100.jpg" };
        emit("sky_event", { channel: "offline:changed", payload: { playlists: [], trackIds: [100], activeTrackIds: [], trackCount: 1, totalBytes: 80 } });
        responses["data:stream"] = { url: "file:///fixture", protocol: "progressive", snipped: false };
        responses["audio:position"] = { mediaId: "100", positionSec: 23, durationSec: 84, playing: true, ended: false, buffering: false };
        window.__sc.useSettings.getState().setPref("autopilot", false);
        window.__sc.player.playFrom([{ id: 100, title: "Offline track", artist: "Studio", user: { id: 7 }, durationMs: 84000,
          artworkUrl, waveformUrl: null, permalinkUrl: "", playability: "ok" }], 0, { kind: "static" });
      });
      await page.locator(".m-mini-main:enabled").tap();
      await page.waitForFunction(() => document.querySelector(".np-cover img")?.naturalWidth > 0);
      assert.match(await page.locator(".np-cover img").getAttribute("src"), /^http:\/\/asset\.localhost\//);
      await page.waitForFunction(() => Number(document.querySelector(".m-stage [role=slider]")?.getAttribute("aria-valuenow")) === 23);
      await shot("progress");

      // Late position/ended snapshot from a previous track (mediaId mismatch) must not clobber current track.
      await page.evaluate(() => {
        window.__mock.responses["audio:position"] = { mediaId: "999", positionSec: 5, durationSec: 84, playing: false, ended: true, buffering: false };
        window.__mock.emit("audio:event", { time: { positionSec: 42 } });
      });
      await page.waitForFunction(() => document.querySelector(".m-stage [role=slider]")?.getAttribute("aria-valuenow") === "42");
      await page.waitForFunction(() => window.__calls.filter((c) => c.channel === "audio:position").length >= 2);
      assert.equal(await page.locator(".m-stage [role=slider]").getAttribute("aria-valuenow"), "42");
      assert.equal(await page.evaluate(() => window.__sc.usePlayer.getState().status), "playing");

      // Background / visibility restore recovers updated playback position from Media3.
      await page.evaluate(() => {
        Object.defineProperty(document, "hidden", { configurable: true, get: () => true });
        Object.defineProperty(document, "visibilityState", { configurable: true, get: () => "hidden" });
        document.dispatchEvent(new Event("visibilitychange"));
        window.__mock.responses["audio:position"] = { mediaId: "100", positionSec: 57, durationSec: 84, playing: true, ended: false, buffering: false };
        Object.defineProperty(document, "hidden", { configurable: true, get: () => false });
        Object.defineProperty(document, "visibilityState", { configurable: true, get: () => "visible" });
        document.dispatchEvent(new Event("visibilitychange"));
      });
      await page.waitForFunction(() => document.querySelector(".m-stage [role=slider]")?.getAttribute("aria-valuenow") === "57");

      // Pause stops Media3 polling.
      await page.evaluate(() => window.__sc.player.pause());
      const polls = () => page.evaluate(() => window.__calls.filter((c) => c.channel === "audio:position").length);
      const pausedCount = await polls();
      await page.waitForTimeout(1250);
      assert.equal(await polls(), pausedCount, "No Media3 polling while paused");
      await page.locator(".m-np-tab").nth(2).tap();
      await page.waitForFunction(() => document.querySelector(".m-current img")?.naturalWidth > 0);
      await connectHandoff(page, shot);
      assert.deepEqual(errors, []);
      console.log("OK Android covers, playback clock, chat recovery and Connect handoff");
    },
  );
}

/** Check filtered queue actions through the real player store in both shells. */
async function filteredQueue(browser, mobile) {
  const label = mobile ? "touch" : "desktop";
  await withScenario("filtered queue " + label, () => createMobilePage(browser, {
    width: mobile ? 393 : 1440, height: mobile ? 851 : 960, language: "en", mobile,
  }), async (page, errors) => {
    await page.goto(origin + "/?sc-debug");
    await page.locator(mobile ? ".m-tabs" : ".s-shell").waitFor();
    const initial = await page.evaluate(() => {
      const queue = Array.from({ length: 9 }, (_, i) => ({
        id: 200 + i, title: "Song " + i, artist: "Artist " + i, user: { id: i + 1, username: "Artist " + i },
        durationMs: 181000, artworkUrl: null, waveformUrl: null, permalinkUrl: "", playability: "ok",
      }));
      window.__sc.useUi.setState({ sideQueue: true });
      window.__sc.usePlayer.setState({
        status: "paused", queue, original: queue, pending: [], duration: 181, index: 0, autoFrom: 2,
        source: { kind: "static" },
      });
      return queue.map((t) => t.id);
    });
    if (mobile) {
      await page.locator(".m-mini-main").tap();
      await page.locator(".m-np-body .s-pp").waitFor();
      await page.locator(".m-np-tab").nth(2).tap();
    }
    const panel = page.locator(mobile ? ".m-queue" : ".s-queue");
    const act = (button) => mobile ? button.tap() : button.click();
    const ids = () => page.evaluate(() => window.__sc.usePlayer.getState().queue.map((t) => t.id));
    await act(panel.locator(".queue-filter"));
    const input = panel.locator("input[type=search]");
    await input.fill("Song 1");
    await panel.locator(".s-qi").first().waitFor();
    assert.equal(await panel.locator('[data-queue-action="dislike"]').count(), 0, "manual item");
    await input.fill("Song 6");
    const row = panel.locator(".s-qi").filter({ hasText: "Song 6" });
    if (!mobile) await row.hover();
    await act(row.locator('[data-queue-action="dislike"]'));
    assert.deepEqual(await ids(), initial.filter((id) => id !== 206));
    await act(page.locator(".toast-host button").filter({ hasText: "Undo" }));
    assert.deepEqual(await ids(), initial);
    assert.equal(await page.evaluate(() => window.__sc.usePlayer.getState().index), 0);
    assert.deepEqual(errors, []);
    console.log("OK filtered queue, 6/6 neighbors and Undo", label);
  });
}

async function searchTypes(browser, mobile) {
  const label = mobile ? "touch" : "desktop";
  await withScenario("search types " + label, () => createMobilePage(browser, {
    mobile, width: mobile ? 393 : 1280, height: mobile ? 851 : 800, language: "en",
  }), async (page, errors) => {
    page.setDefaultTimeout(6500);
    await page.goto(origin + "/?sc-debug");
    if (mobile) await page.locator(".m-tab").nth(1).tap();
    const input = page.locator("input[data-titlebar-search]");
    await input.click();
    const tabs = page.getByRole("tablist", { name: "Search" });
    const tab = (name) => tabs.getByRole("tab", { name, exact: true });
    await tabs.waitFor();
    assert.deepEqual(await tabs.getByRole("tab").allTextContents(), ["Tracks", "Playlists", "Albums", "Profiles", "Library"]);
    await tab("Tracks").press("ArrowRight");
    assert.equal(await tab("Playlists").getAttribute("aria-selected"), "true");
    assert.ok(await tab("Playlists").evaluate((el) => el === document.activeElement));
    await tab("Playlists").press("End");
    assert.equal(await tab("Library").getAttribute("aria-selected"), "true");
    await input.fill("ambient");
    await page.getByText("nothing found", { exact: true }).first().waitFor();
    assert.equal(await page.evaluate(() => window.__calls.some(({ channel }) => channel === "data:search")), false);
    await page.evaluate(() => {
      window.__mock.responses["data:search"] = {
        items: [false, true].map((isAlbum, id) => ({
          id: String(id + 1), isAlbum, durationMs: 600000, permalinkUrl: "", relation: null, releaseDate: null, genre: null,
          title: isAlbum ? "Ambient LP" : "Ambient Mix",
          user: { id: 10, username: "Studio" }, trackCount: 4, artworkUrl: null,
        })), next: null,
      };
    });
    await tab("Playlists").click();
    await page.getByText("Ambient Mix", { exact: true }).first().waitFor();
    assert.equal(await page.getByText("Ambient LP", { exact: true }).count(), 0);
    await tab("Albums").click();
    await page.getByText("Ambient LP", { exact: true }).first().waitFor();
    assert.equal(await page.getByText("Ambient Mix", { exact: true }).count(), 0);
    await page.evaluate(() => { window.__mock.responses["data:search"] = { items: [], next: null }; });
    await tab("Profiles").press("Enter");
    await page.waitForFunction(() => window.__calls.some(({ channel, args }) =>
      channel === "data:search" && args[0] === "ambient" && args[1] === "users"));
    if (!mobile) {
      await page.locator(".s-nav").filter({ hasText: "Home" }).click();
      await tabs.waitFor({ state: "detached" });
      const mac = (await page.locator(".s-search kbd").innerText()).includes("⌘");
      await page.keyboard.press(mac ? "Meta+k" : "Control+k");
      await tabs.waitFor();
      assert.equal(await tab("Profiles").getAttribute("aria-selected"), "true");
      assert.equal(await input.inputValue(), "ambient");
      assert.ok(await input.evaluate((el) => el === document.activeElement));
    }
    await input.fill("");
    await tab("Tracks").click();
    await input.fill("new query");
    await page.waitForFunction(() => window.__calls.some(({ channel, args }) =>
      channel === "data:search" && args[0] === "new query" && args[1] === "tracks"));
    assert.deepEqual(errors, []);
    await page.context().setOffline(true);
    await input.fill("offline query");
    await page.getByRole("button", { name: "Search your library" }).click();
    assert.equal(await tab("Library").getAttribute("aria-selected"), "true");
    assert.equal(await input.inputValue(), "offline query");
    assert.deepEqual(errors, []);
    console.log("OK search types", label);
  });
}

const browser = await chromium.launch();
try {
  await searchTypes(browser, false);
  await searchTypes(browser, true);
  await filteredQueue(browser, false);
  await filteredQueue(browser, true);
  await androidRegressions(browser);
  await connectEmptyLocalQueue(browser);
  await offlineColdStart(browser);
  await runAccessibilityAndKeyboard(browser);
  await run(browser, 320, 568, "en", [28, 0, 36, 0]);
  await run(browser, 320, 568, "ru", [28, 0, 36, 0]);
  await run(browser, 320, 568, "uk", [28, 0, 36, 0]);
  await run(browser, 393, 851, "en", [32, 0, 22, 0]);
  await run(browser, 393, 851, "ru", [32, 0, 22, 0]);
  await run(browser, 393, 851, "uk", [32, 0, 22, 0]);
  await run(browser, 568, 320, "ru", [0, 20, 20, 44]);
  await run(browser, 667, 375, "uk", [0, 20, 20, 44]);
  await run(browser, 844, 390, "uk", [0, 26, 24, 44]);
  await runStackedBack(browser);
} finally {
  await browser.close();
}
