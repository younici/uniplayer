import { useEffect, useState, type FormEvent } from "react";
import { PREFS_DEFAULTS, type AppInfo, type HotkeyAction, type NetCheck } from "@shared/ipc";
import { isAndroid, isTauri } from "@shared/platform";
import type { AudioOutputDevice, AutopilotMode, NormalizeLevel } from "@shared/types";
import * as engine from "@/audio/engine";
import Appearance from "@/components/settings/Appearance";
import Equalizer from "@/components/settings/Equalizer";
import HotkeyRecorder from "@/components/settings/HotkeyRecorder";
import LyricsSync from "@/components/settings/LyricsSync";
import Messenger, { ModeratorKey } from "@/components/settings/Messenger";
import Subscription from "@/components/settings/Subscription";
import SyncAccount from "@/components/settings/SyncAccount";
import { Choice, Row, Section, Slider, Toggle } from "@/components/settings/Controls";
import { MarkerButton, PaperButton } from "@/components/ui/Buttons";
import Tabs from "@/components/ui/Tabs";
import Icon from "@/components/ui/Icon";
import { Screen, ScreenTitle } from "@/components/ui/Screen";
import { useT } from "@/i18n";
import { shortVersion } from "@/lib/format";
import { call } from "@/lib/sky";
import { useSystem } from "@/lib/system";
import { useAuth } from "@/state/auth";
import { ask } from "@/state/dialog";
import { useNav } from "@/state/nav";
import { formatBytes, useOffline } from "@/state/offline";
import { useSettings } from "@/state/settings";
import { useSocial } from "@/state/social";
import { useUi } from "@/state/ui";
import { useViewState } from "@/state/viewState";

const RELEASES = "https://github.com/younici/uniplayer/releases/latest";

function OutputDevice() {
  const t = useT();
  const value = useSettings((s) => s.prefs.outputDevice);
  const setPref = useSettings((s) => s.setPref);
  const toast = useUi((s) => s.showToast);
  const [devices, setDevices] = useState<AudioOutputDevice[]>([]);
  const [confirmed, setConfirmed] = useState<engine.ConfirmedOutput>(() => engine.getConfirmedOutput());
  const [switching, setSwitching] = useState(false);
  const [audioUnavailable, setAudioUnavailable] = useState(false);
  // On web, enumerateDevices starts Chromium's media device service (~60 MB), so wait until the user interacts
  // or already chose a device. On Tauri desktop, native audio:devices has no Chromium overhead.
  const [wanted, setWanted] = useState(value !== "" || isTauri());

  useEffect(() => engine.subscribeOutput(setConfirmed), []);

  useEffect(() => {
    if (!isTauri()) return;
    let alive = true;
    void engine.getAudioDiagnostics().then((diag) => {
      if (alive && diag) setAudioUnavailable(!diag.available);
    });
    return () => {
      alive = false;
    };
  }, [confirmed]);

  useEffect(() => {
    if (!wanted) return;
    let alive = true;
    const load = () => {
      void engine.listOutputDevices().then((list) => {
        if (alive) setDevices(list);
      }, () => undefined);
    };
    load();
    if (!isTauri() && navigator.mediaDevices?.addEventListener) {
      navigator.mediaDevices.addEventListener("devicechange", load);
      return () => {
        alive = false;
        navigator.mediaDevices.removeEventListener("devicechange", load);
      };
    }
    return () => {
      alive = false;
    };
  }, [wanted, confirmed]);

  const want = () => setWanted(true);

  const select = async (nextId: string) => {
    if (switching) return;
    setSwitching(true);
    try {
      await engine.setOutput(nextId);
      setPref("outputDevice", nextId);
      const diag = await engine.getAudioDiagnostics();
      if (diag) setAudioUnavailable(!diag.available);
    } catch {
      toast(t.audioOutputSwitchFailed);
    } finally {
      setSwitching(false);
    }
  };

  const retryAudio = async () => {
    if (switching) return;
    setSwitching(true);
    try {
      await engine.setOutput("", { force: true });
      setPref("outputDevice", "");
      const [diag, list] = await Promise.all([engine.getAudioDiagnostics(), engine.listOutputDevices().catch(() => devices)]);
      setDevices(list);
      if (diag) setAudioUnavailable(!diag.available);
    } catch {
      toast(t.audioOutputSwitchFailed);
    } finally {
      setSwitching(false);
    }
  };

  const hasSavedOption = value === "" || devices.some((d) => d.id === value);
  const activeHint = audioUnavailable
    ? t.audioEngineUnavailable
    : confirmed.activeName
      ? confirmed.id === "" && value !== ""
        ? `${t.systemDefault} · ${confirmed.activeName}`
        : confirmed.activeName
      : undefined;

  return (
    <Row label={t.outputDevice} htmlFor="output-device" hint={activeHint}>
      {audioUnavailable && (
        <PaperButton disabled={switching} onClick={() => void retryAudio()}>
          {t.audioOutputRetry}
        </PaperButton>
      )}
      <select
        id="output-device"
        value={value}
        disabled={switching}
        onChange={(e) => void select(e.target.value)}
        onPointerEnter={want}
        onFocus={want}
        className="paper-fill sketch-select max-w-72 truncate rounded-md px-3 py-1.5 text-sm text-text"
      >
        <option value="">{t.systemDefault}</option>
        {devices.map((d, i) => (
          <option key={d.id} value={d.id}>
            {d.name || `${t.outputDevice} ${i + 1}`}
          </option>
        ))}
        {!hasSavedOption && (
          <option key={value} value={value}>
            {confirmed.id === value && confirmed.activeName ? confirmed.activeName : value}
          </option>
        )}
      </select>
    </Row>
  );
}

function Keywords() {
  const t = useT();
  const words = useSettings((s) => s.prefs.hiddenKeywords);
  const setPref = useSettings((s) => s.setPref);
  const [text, setText] = useState("");
  const add = (e: FormEvent) => {
    e.preventDefault();
    const w = text.trim();
    if (w && !words.some((x) => x.toLowerCase() === w.toLowerCase())) setPref("hiddenKeywords", [...words, w]);
    setText("");
  };
  return (
    <div className="rounded-md px-3 py-2.5">
      <div className="font-medium text-text">{t.hiddenKeywords}</div>
      <div className="mt-0.5 text-sm text-muted">{t.hiddenKeywordsHint}</div>
      <form onSubmit={add} className="mt-2 flex max-w-md gap-2">
        <label className="field sketch sketch-thin paper-fill flex flex-1 rounded-md">
          <input value={text} onChange={(e) => setText(e.target.value)} placeholder={t.addKeyword} aria-label={t.addKeyword} className="min-w-0 flex-1 px-3 py-1.5 text-sm text-text placeholder:text-muted/70" />
        </label>
        <PaperButton type="submit">{t.add}</PaperButton>
      </form>
      {words.length > 0 && (
        <div className="mt-3 flex flex-wrap gap-2">
          {words.map((w) => (
            <span key={w} className="paper-fill torn flex items-center gap-1.5 py-1 pl-3 pr-1.5 text-sm text-text">
              {w}
              <button type="button" aria-label={`${t.remove}: ${w}`} onClick={() => setPref("hiddenKeywords", words.filter((x) => x !== w))} className="grid h-5 w-5 place-items-center rounded-full text-muted hover:text-blood">
                <Icon name="close" size={11} />
              </button>
            </span>
          ))}
        </div>
      )}
    </div>
  );
}

function Updates({ info }: { info: AppInfo | null }) {
  const t = useT();
  const update = useSystem((s) => s.update);
  const auto = useSettings((s) => s.prefs.checkUpdates);
  const setPref = useSettings((s) => s.setPref);
  const toast = useUi((s) => s.showToast);
  const [installing, setInstalling] = useState(false);
  const installNow = () => {
    if (installing) return;
    setInstalling(true);
    void call("update:installNow")
      .catch((err) => {
        toast(err instanceof Error ? err.message : t.upError);
      })
      .finally(() => setInstalling(false));
  };
  let line: string;
  switch (update.state) {
    case "checking":
      line = t.upChecking;
      break;
    case "none":
      line = t.upNone;
      break;
    case "available":
      line = update.portable ? t.upAvailable(update.version) : `${t.upAvailable(update.version)} ${t.upAutoHint}`;
      break;
    case "downloading":
      line = t.upDownloadingAuto(update.percent);
      break;
    case "ready":
      line = t.upReady(update.version);
      break;
    case "error":
      line = t.upError;
      break;
    default:
      line = "";
  }
  const canInstall = (update.state === "available" && !update.portable) || update.state === "ready";
  return (
    <>
      <Row
        label={t.versionLine(info ? shortVersion(info.version) : __APP_VERSION__)}
        hint={
          info && !info.packaged ? (
            t.upDev
          ) : (
            <>
              {line}
              {update.state === "downloading" && (
                <div className="mt-2 h-1.5 w-full max-w-xs overflow-hidden rounded-full bg-white/10">
                  <div className="h-full rounded-full bg-[var(--accent)] transition-[width] duration-150" style={{ width: `${Math.max(2, Math.min(100, update.percent))}%` }} />
                </div>
              )}
            </>
          )
        }
      >
        {canInstall && (
          <MarkerButton disabled={installing} onClick={installNow}>
            {t.upInstallNow}
          </MarkerButton>
        )}
        {update.state === "downloading" && (
          <MarkerButton disabled>{`${Math.round(update.percent)}%`}</MarkerButton>
        )}
        {!canInstall && update.state !== "downloading" && (
          <PaperButton disabled={!info?.packaged || update.state === "checking"} onClick={() => void call("update:check").then((s) => useSystem.setState({ update: s }))}>
            {t.checkNow}
          </PaperButton>
        )}
      </Row>
      {update.state === "available" && update.portable && (
        <Row label={t.upPortable}>
          <PaperButton onClick={() => void call("shell:open", RELEASES)}>
            <Icon name="external" size={16} /> {t.upOpenRelease}
          </PaperButton>
        </Row>
      )}
      <Row label={t.checkUpdatesAuto}>
        <Toggle on={auto} onChange={(v) => setPref("checkUpdates", v)} label={t.checkUpdatesAuto} />
      </Row>
    </>
  );
}

const ZAPRET_GUIDE = "https://github.com/Flowseal/zapret-discord-youtube/issues/7449";
const REPO = "https://github.com/younici/uniplayer";
const PROXY_RE = /^(?:(https?|socks[45]?):\/\/)?(?:[^@/\s]*@)?([\w.-]+|\[[0-9a-f:]+\]):(\d{1,5})\/?$/i;

/** Proxy: Windows settings / none / an address; an HTTP proxy's username and password (kept encrypted by main). */
function Proxy() {
  const t = useT();
  const proxy = useSettings((s) => s.prefs.proxy);
  const setPref = useSettings((s) => s.setPref);
  const toast = useUi((s) => s.showToast);
  const [url, setUrl] = useState(proxy.url);
  const [user, setUser] = useState(proxy.username);
  const [password, setPassword] = useState("");
  const [hasPassword, setHasPassword] = useState(false);
  // uni player's own proxy is offered only when the build carries one
  const [builtin, setBuiltin] = useState(false);
  const [route, setRoute] = useState<"own" | "ours" | null>(null);
  useEffect(() => {
    void call("proxy:hasPassword").then(setHasPassword);
    void call("app:info").then((i) => {
      setBuiltin(i.builtinProxy);
      setRoute(i.proxyRoute);
    });
  }, [proxy.mode]);
  // without uni player's proxy in the build "auto" is just Windows settings
  const mode = proxy.mode === "auto" && !builtin ? "system" : proxy.mode;
  const valid = PROXY_RE.test(url.trim());
  const socks = /^socks/i.test(url.trim());

  const save = async (e: FormEvent) => {
    e.preventDefault();
    if (!valid) return;
    if (password) setHasPassword(await call("proxy:setPassword", password));
    setPassword("");
    setPref("proxy", { ...proxy, mode: "custom", url: url.trim(), username: user.trim() });
    toast(t.saved);
  };

  return (
    <>
      <Row label={t.proxy} hint={t.proxyHint} wide>
        <Choice
          label={t.proxy}
          value={mode}
          options={[
            ...(builtin ? [["auto", t.proxyAuto] as ["auto", string]] : []),
            ["system", t.proxySystem],
            ["direct", t.proxyDirect],
            ...(builtin || proxy.mode === "builtin" ? [["builtin", t.proxyBuiltin] as ["builtin", string]] : []),
            ["custom", t.proxyCustom],
          ]}
          onChange={(mode) => setPref("proxy", { ...proxy, mode })}
        />
      </Row>
      {mode === "auto" && <p className="px-3 pb-2 text-sm text-muted">{route === "ours" ? t.proxyAutoOurs : t.proxyAutoOwn}</p>}
      {proxy.mode === "builtin" && <p className="px-3 pb-2 text-sm text-muted">{t.proxyBuiltinHint}</p>}
      {proxy.mode === "custom" && (
        <form onSubmit={(e) => void save(e)} className="flex flex-col gap-2 rounded-md px-3 py-2.5">
          <label className="text-sm text-muted" htmlFor="proxy-url">
            {t.proxyAddress} <span className="font-type text-xs">({t.proxyAddressHint})</span>
          </label>
          <div className="field sketch sketch-thin paper-fill flex max-w-md rounded-md">
            <input id="proxy-url" value={url} onChange={(e) => setUrl(e.target.value)} placeholder="socks5://127.0.0.1:1080" spellCheck={false} className="min-w-0 flex-1 px-3 py-1.5 font-type text-sm text-text placeholder:text-muted/60" />
          </div>
          {url.trim() && !valid && <p className="font-type text-xs text-blood">{t.proxyBad}</p>}
          {!socks && (
            <div className="flex max-w-md gap-2">
              <div className="field sketch sketch-thin paper-fill flex flex-1 rounded-md">
                <input value={user} onChange={(e) => setUser(e.target.value)} placeholder={t.proxyUser} aria-label={t.proxyUser} spellCheck={false} className="min-w-0 flex-1 px-3 py-1.5 text-sm text-text placeholder:text-muted/60" />
              </div>
              <div className="field sketch sketch-thin paper-fill flex flex-1 rounded-md">
                <input type="password" value={password} onChange={(e) => setPassword(e.target.value)} placeholder={hasPassword ? t.proxyPasswordSaved : t.proxyPassword} aria-label={t.proxyPassword} className="min-w-0 flex-1 px-3 py-1.5 text-sm text-text placeholder:text-muted/60" />
              </div>
            </div>
          )}
          {socks && <p className="text-xs text-muted">{t.proxyNoSocksAuth}</p>}
          <div>
            <MarkerButton type="submit" disabled={!valid}>
              {t.save}
            </MarkerButton>
          </div>
        </form>
      )}
      <div className="px-3 py-1">
        <button type="button" onClick={() => void call("shell:open", ZAPRET_GUIDE)} className="inline-flex items-center gap-1.5 font-type text-xs text-muted underline-offset-2 hover:text-text hover:underline">
          <Icon name="external" size={13} /> {t.zapretGuide}
        </button>
      </div>
    </>
  );
}

/** "Report a problem": a report file to attach, and the page to write on. */
function ReportButton() {
  const t = useT();
  const toast = useUi((s) => s.showToast);
  return (
    <PaperButton onClick={() => void call("diag:report").then((saved) => saved && toast(t.reportSaved), () => toast(t.reportFailed))}>
      {t.reportProblem}
    </PaperButton>
  );
}

function Diagnostics() {
  const t = useT();
  const toast = useUi((s) => s.showToast);
  const [results, setResults] = useState<NetCheck[] | null>(null);
  const [busy, setBusy] = useState(false);
  const run = async () => {
    setBusy(true);
    try {
      setResults(await call("diag:netcheck"));
    } finally {
      setBusy(false);
    }
  };
  const report = () =>
    (results ?? []).map((r) => `${r.ok ? "OK  " : "FAIL"} ${r.name}: ${r.ms !== null ? `${r.ms} ms, ` : ""}${r.detail}`).join("\n");
  return (
    <>
      <div className="rounded-md px-3 py-2.5">
        <div className="flex flex-wrap gap-2">
          <PaperButton disabled={busy} onClick={() => void run()}>
            {busy ? t.netChecking : t.netCheck}
          </PaperButton>
          {results && (
            <PaperButton onClick={() => void call("clipboard:write", report()).then(() => toast(t.reportCopied))}>
              <Icon name="link" size={16} /> {t.copyReport}
            </PaperButton>
          )}
          <ReportButton />
          <PaperButton onClick={() => void call("diag:openLogs")}>{t.openLogs}</PaperButton>
          <PaperButton onClick={() => void call("diag:clearCache").then(() => toast(t.cacheCleared))}>{t.clearCache}</PaperButton>
        </div>
        {results && (
          <ul className="mt-3 flex flex-col gap-1 font-type text-sm">
            {results.map((r) => (
              <li key={r.name} className="flex gap-3">
                <span className={r.ok ? "text-glow" : "text-blood"} aria-hidden="true">
                  {r.ok ? "✦" : "✖"}
                </span>
                <span className="text-text">{r.name}</span>
                <span className="text-muted">{r.ms !== null ? `${r.ms} ms · ${r.detail}` : r.detail}</span>
              </li>
            ))}
          </ul>
        )}
      </div>
    </>
  );
}

function OfflineStorage() {
  const t = useT();
  const toast = useUi((s) => s.showToast);
  const playlists = useOffline((s) => s.playlists);
  const totalBytes = useOffline((s) => s.totalBytes);
  const trackCount = useOffline((s) => s.trackCount);
  const [busy, setBusy] = useState(false);

  const hasData = playlists.length > 0 || trackCount > 0 || totalBytes > 0;
  const hint = hasData ? t.offlineStorageSummary(formatBytes(totalBytes), playlists.length, trackCount) : t.offlineStorageEmpty;

  const clear = async () => {
    if (busy || !hasData) return;
    if (!(await ask(t.offlineClearAllConfirm(formatBytes(totalBytes)), t.offlineClearAll, true))) return;
    setBusy(true);
    try {
      await useOffline.getState().clearAll();
      toast(t.offlineCleared);
    } catch {
      toast(t.offlineFailed);
    } finally {
      setBusy(false);
    }
  };

  return (
    <Section title={t.secOffline}>
      <Row label={t.offlineStorageLabel} hint={hint}>
        <PaperButton danger disabled={busy || !hasData} onClick={() => void clear()}>
          {t.offlineClearAll}
        </PaperButton>
      </Row>
    </Section>
  );
}

/** Settings. Everything is saved at once; main applies what it is responsible for (tray, autostart, shortcuts). */
/** The settings in tabs, so nothing is far down a long page; the tab stays while the app runs. */
type Tab = "playback" | "ai" | "look" | "premium" | "app" | "hidden" | "network" | "account";

export default function Settings() {
  const t = useT();
  const android = window.sky?.platform === "android" || isAndroid();
  const [tab, setTab] = useViewState<Tab>("settings:tab", "playback");
  const tabs: [Tab, string][] = [
    ["playback", t.secPlayback],
    ["ai", t.secAiLyrics],
    ["look", t.secAppearance],
    ["premium", t.secPremium],
    ["app", t.settingsApp],
    ["hidden", t.secHidden],
    ["network", t.secNetwork],
    ["account", t.secAccount],
  ];
  const prefs = useSettings((s) => s.prefs);
  const setPref = useSettings((s) => s.setPref);
  const failed = useSystem((s) => s.hotkeysFailed);
  const status = useAuth((s) => s.status);
  const logout = useAuth((s) => s.logout);
  const socialStatus = useSocial((s) => s.status);
  const [info, setInfo] = useState<AppInfo | null>(null);
  useEffect(() => {
    void call("app:info").then(setInfo);
  }, []);
  const autostartOk = !!info?.packaged && !info.portable;

  const hotkeyRows: [HotkeyAction, string][] = [
    ["playPause", t.hkPlayPause],
    ["next", t.hkNext],
    ["previous", t.hkPrevious],
    ["showWindow", t.hkShowWindow],
  ];

  return (
    <Screen label={t.settings}>
      <ScreenTitle meta={`${t.version} ${__APP_VERSION__}`}>{t.settings.toLowerCase()}</ScreenTitle>

      <Tabs options={tabs} value={tab} onChange={setTab} label={t.settings} className="mb-6 max-w-full overflow-x-auto" />

      {tab === "playback" && (
        <>
          <Section title={t.secPlayback}>
            <Row label={t.localLikes} hint={t.localLikesHint}>
              <Toggle on={prefs.localLikes} onChange={(v) => setPref("localLikes", v)} label={t.localLikes} />
            </Row>
            <Row label={t.substitute} hint={t.substituteHint}>
              <Toggle on={prefs.substitute} onChange={(v) => setPref("substitute", v)} label={t.substitute} />
            </Row>
            {prefs.substitute && (
              <Row label={t.substituteTolerance}>
                <Choice
                  label={t.substituteTolerance}
                  value={String(prefs.substituteTolerance)}
                  options={[
                    ["2", t.strict(2)],
                    ["3", t.strict(3)],
                    ["5", t.strict(5)],
                  ]}
                  onChange={(v) => setPref("substituteTolerance", Number(v))}
                />
              </Row>
            )}
            <Row label={t.autopilot} hint={t.autopilotHint}>
              <Toggle on={prefs.autopilot} onChange={(v) => setPref("autopilot", v)} label={t.autopilot} />
            </Row>
            {prefs.autopilot && (
              <Row label={t.autopilotMode} hint={t.autopilotModeHint}>
                <Choice
                  label={t.autopilotMode}
                  value={prefs.autopilotMode}
                  options={[
                    ["similar", t.autopilotModeSimilar],
                    ["discovery", t.autopilotModeDiscovery],
                    ["familiar", t.autopilotModeFamiliar],
                  ]}
                  onChange={(v) => setPref("autopilotMode", v as AutopilotMode)}
                />
              </Row>
            )}
            <Row label={t.crossfade} hint={t.crossfadeHint}>
              <span className="w-12 text-right font-type text-sm text-muted">{prefs.crossfade ? t.seconds(prefs.crossfade) : t.off}</span>
              <Slider value={prefs.crossfade} min={0} max={12} step={1} onChange={(v) => setPref("crossfade", v)} label={t.crossfade} />
            </Row>
            <div className="rounded-md px-3 py-2.5 hover:bg-[var(--row-hover)]">
              <div className="flex items-center gap-6">
                <div className="min-w-0 flex-1">
                  <div className="font-medium text-text">{t.normalizeVolume}</div>
                  <div className="mt-0.5 text-sm text-muted">{t.normalizeVolumeHint}</div>
                </div>
                <Toggle on={prefs.normalizeVolume} onChange={(v) => setPref("normalizeVolume", v)} label={t.normalizeVolume} />
              </div>
              <div className={`mt-3 flex flex-col gap-1.5 transition-opacity ${prefs.normalizeVolume ? "" : "opacity-40"}`} aria-disabled={!prefs.normalizeVolume}>
                <Choice
                  label={t.normalizeLevel}
                  value={prefs.normalizeLevel}
                  disabled={!prefs.normalizeVolume}
                  options={[
                    ["quiet", t.normalizeQuiet],
                    ["normal", t.normalizeNormal],
                    ["loud", t.normalizeLoud],
                  ]}
                  onChange={(v) => setPref("normalizeLevel", v as NormalizeLevel)}
                />
                <div className="text-xs text-muted">
                  {{
                    quiet: t.normalizeQuietHint,
                    normal: t.normalizeNormalHint,
                    loud: t.normalizeLoudHint,
                  }[prefs.normalizeLevel]}
                </div>
              </div>
            </div>
            <Row label={t.streamQuality} hint={t.streamQualityHint}>
              <Choice
                label={t.streamQuality}
                value={prefs.streamQuality}
                options={[
                  ["high", t.qualityHigh],
                  ["low", t.qualityLow],
                ]}
                onChange={(v) => setPref("streamQuality", v)}
              />
            </Row>
          </Section>

          <Section title={t.secSound}>
            <Equalizer />
            {!android && <OutputDevice />}
          </Section>
        </>
      )}
      {tab === "ai" && <LyricsSync />}
      {tab === "look" && (
        <>
          <Appearance />
        </>
      )}
      {tab === "app" && (
        <>
          <Section title={t.language}>
            <Row label={t.language} hint={t.languageHint}>
              <Choice
                label={t.language}
                value={prefs.language}
                options={[
                  ["auto", t.languageAuto],
                  // each language by its own name, so it can be found whatever is shown now
                  ["en", "English"],
                  ["ru", "Русский"],
                  ["uk", "Українська"],
                ]}
                onChange={(v) => setPref("language", v)}
              />
            </Row>
          </Section>
          {!android && (
            <Section title={t.secMemory}>
              <Row label={t.memorySaver} hint={info && info.memorySaver !== prefs.memorySaver ? t.memorySaverRestart : t.memorySaverHint}>
                {info && info.memorySaver !== prefs.memorySaver && <PaperButton onClick={() => void call("app:relaunch")}>{t.restartNow}</PaperButton>}
                <Toggle on={prefs.memorySaver} onChange={(v) => setPref("memorySaver", v)} label={t.memorySaver} />
              </Row>
            </Section>
          )}
          <Section title={t.secWindow}>
            {!android && (
              <>
                <Row label={t.closeButton} hint={t.closeHint}>
                  <Choice
                    label={t.closeButton}
                    value={prefs.closeToTray ? "tray" : "quit"}
                    options={[
                      ["tray", t.closeToTray],
                      ["quit", t.closeQuits],
                    ]}
                    onChange={(v) => setPref("closeToTray", v === "tray")}
                  />
                </Row>
                <Row label={t.startWithWindows} hint={autostartOk ? undefined : t.autostartUnavailable}>
                  <Toggle on={prefs.startWithWindows} disabled={!autostartOk} onChange={(v) => setPref("startWithWindows", v)} label={t.startWithWindows} />
                </Row>
                <Row label={t.startMinimized}>
                  <Toggle on={prefs.startMinimized} disabled={!prefs.startWithWindows} onChange={(v) => setPref("startMinimized", v)} label={t.startMinimized} />
                </Row>
              </>
            )}
            <Row label={t.notifications} hint={t.notificationsHint}>
              <Toggle on={prefs.notifications} onChange={(v) => setPref("notifications", v)} label={t.notifications} />
            </Row>
            {!android && (
              <>
                <Row label={t.trackPopup} hint={t.trackPopupHint}>
                  <Toggle on={prefs.trackPopup} onChange={(v) => setPref("trackPopup", v)} label={t.trackPopup} />
                </Row>
                <Row label={t.discordPresence} hint={t.discordPresenceHint}>
                  <Toggle on={prefs.discordPresence} onChange={(v) => setPref("discordPresence", v)} label={t.discordPresence} />
                </Row>
                <Row label={t.popupCorner}>
                  <div className="flex flex-wrap items-center justify-end gap-2">
                    <Choice
                      value={prefs.popupCorner}
                      label={t.popupCorner}
                      onChange={(v) => setPref("popupCorner", v)}
                      options={[
                        ["bottom-right", t.cornerBottomRight],
                        ["top-right", t.cornerTopRight],
                        ["bottom-left", t.cornerBottomLeft],
                        ["top-left", t.cornerTopLeft],
                      ]}
                    />
                    <PaperButton onClick={() => void call("popup:preview")}>{t.showPopup}</PaperButton>
                  </div>
                </Row>
              </>
            )}
          </Section>

          {!android && (
            <Section title={t.secHotkeys}>
              <p className="px-3 pb-1 text-sm text-muted">{t.hkHint}</p>
              {hotkeyRows.map(([action, label]) => (
                <Row key={action} label={label}>
                  <HotkeyRecorder label={label} value={prefs.hotkeys[action]} taken={failed.includes(action)} onChange={(accel) => setPref("hotkeys", { ...prefs.hotkeys, [action]: accel })} />
                </Row>
              ))}
              <div className="px-3 pt-1">
                <button type="button" onClick={() => setPref("hotkeys", PREFS_DEFAULTS.hotkeys)} className="font-type text-xs text-muted underline-offset-2 hover:text-text hover:underline">
                  {t.hkReset}
                </button>
              </div>
            </Section>
          )}

          <OfflineStorage />

          <Section title={t.secUpdates}>
            <Updates info={info} />
          </Section>
        </>
      )}
      {tab === "hidden" && (
        <>
          <Section title={t.secHidden}>
            <div className="rounded-md px-3 py-2.5">
              <div className="font-medium text-text">{t.blockedArtists}</div>
              {prefs.blockedArtists.length ? (
                <ul className="mt-2 flex flex-wrap gap-2">
                  {prefs.blockedArtists.map((a) => (
                    <li key={a.id} className="paper-fill torn flex items-center gap-1.5 py-1 pl-3 pr-1.5 text-sm text-text">
                      {a.username}
                      <button
                        type="button"
                        aria-label={`${t.unblock}: ${a.username}`}
                        title={t.unblock}
                        onClick={() => setPref("blockedArtists", prefs.blockedArtists.filter((x) => x.id !== a.id))}
                        className="grid h-5 w-5 place-items-center rounded-full text-muted hover:text-glow"
                      >
                        <Icon name="close" size={11} />
                      </button>
                    </li>
                  ))}
                </ul>
              ) : (
                <div className="mt-0.5 text-sm text-muted">{t.blockedNone}</div>
              )}
            </div>
            <Keywords />
          </Section>
        </>
      )}
      {tab === "premium" && (
        <>
          <Subscription />
          {socialStatus?.available && socialStatus?.profile ? (
            <Messenger />
          ) : socialStatus?.available ? (
            <div className="mb-9 max-w-3xl">
              <ModeratorKey />
            </div>
          ) : null}
        </>
      )}
      {tab === "network" && (
        <>
          <Section title={t.secNetwork}>
            <Proxy />
          </Section>

          <Section title={t.secDiagnostics}>
            <Diagnostics />
          </Section>
        </>
      )}
      {tab === "account" && (
        <>
          <Section title={t.secAccount}>
            <Row label={status?.user ? t.signedInAs(status.user.username) : status?.mode === "session" ? t.connected : t.notSignedIn}>
              {status?.mode === "session" ? <PaperButton onClick={() => void logout()}>{t.logout}</PaperButton> : <PaperButton onClick={() => useNav.getState().open("signin", { name: "signin" })}>{t.signIn}</PaperButton>}
            </Row>
          </Section>

          <SyncAccount />

          <Section title={t.secAbout}>
            <p className="px-3 text-sm text-muted">{t.unofficial}</p>
            <Row label={t.reportProblem} hint={t.reportProblemHint}>
              <ReportButton />
            </Row>
            <div className="px-3 pt-2">
              <button type="button" onClick={() => void call("shell:open", REPO)} className="inline-flex items-center gap-1.5 font-type text-xs text-muted underline-offset-2 hover:text-text hover:underline">
                <Icon name="external" size={13} /> {t.sourceCode}
              </button>
            </div>
          </Section>
        </>
      )}
    </Screen>
  );
}
