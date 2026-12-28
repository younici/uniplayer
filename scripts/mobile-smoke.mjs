// Run against the Vite bundle. Playwright fulfils only our static files and fakes the
// native bridge, so this never reads app data, streams audio or contacts a real host.
import assert from "node:assert/strict";
import { existsSync, mkdirSync } from "node:fs";
import { resolve } from "node:path";
import { chromium } from "playwright";

const root = resolve("out/renderer");
const screenshots = process.env.MOBILE_SCREENSHOTS;
if (screenshots) mkdirSync(screenshots, { recursive: true });
const origin = "http://127.0.0.1:8099";
assert(existsSync(resolve(root, "index.html")), "Build the renderer with npm run build first.");

function mockNative({ language, insets }) {
  window.__calls = [];
  const pages = { collection: [], items: [], next: null, nextHref: null };
  const responses = {
    "store:get": { prefs: { language, autopilot: true }, history: [], pinnedPlaylists: [] },
    "auth:status": { mode: "public", user: null },
    "room:state": { room: null, me: null, connected: false },
    "data:likedIds": [], "lyricsSync:status": { state: "missing" },
    "connect:state": { connected: false, selfId: null, activeDevice: null, devices: [], playback: null, now: 0 },
    "social:status": { profile: null },
    "offline:list": { playlists: [], trackIds: [], activeTrackIds: [], trackCount: 0, totalBytes: 0 },
    "data:playlists": pages, "data:likes": pages, "data:search": pages, "data:suggest": [],
    "data:tracks": [], "local:list": [], "local:likes": [], "lyrics:get": null,
  };
  let id = 0;
  window.__TAURI_INTERNALS__ = {
    transformCallback: () => ++id,
    unregisterCallback() {},
    async invoke(cmd, { channel, args } = {}) {
      if (cmd === "plugin:event|listen") return ++id;
      if (cmd !== "sky_invoke") return;
      window.__calls.push({ channel, args });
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

async function swipe(session, from, to, cancel = false) {
  const send = (type, points) => session.send("Input.dispatchTouchEvent", { type, touchPoints: points });
  await send("touchStart", [from]);
  for (let i = 1; i <= 6; i++) {
    await send("touchMove", [{ x: from.x + ((to.x - from.x) * i) / 6, y: from.y + ((to.y - from.y) * i) / 6 }]);
  }
  await send(cancel ? "touchCancel" : "touchEnd", []);
}

async function run(browser, width, height, language, insets) {
  const id = `${width}x${height}-${language}`;
  const page = await browser.newPage({
    viewport: { width, height }, hasTouch: true, isMobile: true, deviceScaleFactor: 1,
    userAgent: "Mozilla/5.0 (Linux; Android 15; Test; wv) AppleWebKit/537.36 Chrome/138.0 Mobile Safari/537.36",
    reducedMotion: "reduce", locale: language, serviceWorkers: "block",
  });
  page.setDefaultTimeout(5500);
  const session = await page.context().newCDPSession(page);
  const check = async (selector, minimum = 44) => {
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
  };
  const back = async () => {
    await page.waitForFunction(() => history.state?.uniplayerBack);
    await page.evaluate(() => history.back());
  };
  const errors = [];
  page.on("pageerror", (error) => errors.push(error.message));
  if (process.env.DEBUG_MOBILE) page.on("console", (msg) => console.log(msg.type(), msg.text().slice(0, 240)));
  await page.route("**/*", async (route) => {
    const url = new URL(route.request().url());
    if (url.origin !== origin || !/^\/(?:assets\/[\w.-]+)?$/.test(url.pathname)) return route.abort();
    await route.fulfill({ path: resolve(root, url.pathname === "/" ? "index.html" : url.pathname.slice(1)) });
  });
  await page.addInitScript(mockNative, { language, insets });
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
  try {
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

    // Re-open NowPlaying and test Queue view, search Back, and autopilot Back.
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
  } catch (error) {
    console.error(id, errors, await page.evaluate(() => window.__calls?.map((c) => c.channel).slice(-20)));
    throw error;
  } finally {
    await page.close();
  }
}

/**
 * Verifies LIFO Back stacking and rapid double-Back with full animations enabled
 * (no reducedMotion), ensuring AnimatePresence 120ms exits never swallow a second Back press.
 */
async function runStackedBack(browser) {
  const id = "stacked-back-animated";
  const page = await browser.newPage({
    viewport: { width: 412, height: 915 }, hasTouch: true, isMobile: true, deviceScaleFactor: 1,
    userAgent: "Mozilla/5.0 (Linux; Android 15; Test; wv) AppleWebKit/537.36 Chrome/138.0 Mobile Safari/537.36",
    reducedMotion: "no-preference", locale: "uk", serviceWorkers: "block",
  });
  page.setDefaultTimeout(5500);
  const errors = [];
  page.on("pageerror", (error) => errors.push(error.message));
  await page.route("**/*", async (route) => {
    const url = new URL(route.request().url());
    if (url.origin !== origin || !/^\/(?:assets\/[\w.-]+)?$/.test(url.pathname)) return route.abort();
    await route.fulfill({ path: resolve(root, url.pathname === "/" ? "index.html" : url.pathname.slice(1)) });
  });
  await page.addInitScript(mockNative, { language: "uk", insets: [38, 0, 24, 0] });
  const back = async () => {
    await page.waitForFunction(() => history.state?.uniplayerBack);
    await page.evaluate(() => history.back());
  };
  try {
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
  } finally {
    await page.close();
  }
}

const browser = await chromium.launch();
try {
  await run(browser, 320, 568, "ru", [28, 0, 36, 0]);
  await run(browser, 320, 568, "uk", [28, 0, 36, 0]);
  await run(browser, 568, 320, "ru", [0, 20, 20, 44]);
  await run(browser, 667, 375, "uk", [0, 20, 20, 44]);
  await run(browser, 844, 390, "uk", [0, 26, 24, 44]);
  await run(browser, 412, 915, "en", [38, 0, 24, 0]);
  await runStackedBack(browser);
} finally {
  await browser.close();
}
