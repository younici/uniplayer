import type HlsType from "hls.js";
import type { ErrorData } from "hls.js";
import { EQ_BANDS } from "@shared/ipc";
import { isAndroid, isTauri } from "@shared/platform";
import type { AudioDiagnostics, AudioOutputDevice, ErrorCode, NormalizeLevel, StreamInfo, Track } from "@shared/types";
import { call, errorCode, invokeRaw, onRaw } from "@/lib/sky";

/**
 * Playback. SoundCloud streams AAC over HLS (hls.js feeds it through Media Source Extensions); a progressive MP3
 * plays directly. Stream URLs are signed and short-lived, so a network failure mid-track asks main for a fresh URL
 * once and resumes at the same position.
 *
 * Two decks (an <audio> each) make the crossfade: near the end of a track the next one starts on the other deck and
 * the two volumes cross over. The equalizer is a Web Audio chain that is only built once it's switched on; until
 * then the decks play straight to the speakers and cost nothing extra.
 */
export interface NextTrackInfo {
  track: Track;
  streamId: number;
  queueIndex?: number;
}

export interface OutputChangedInfo {
  requestedId?: string | null;
  activeId?: string | null;
  activeName?: string | null;
  fallbackToDefault: boolean;
  reason?: string | null;
}

export interface DeviceLostInfo {
  deviceId?: string | null;
  deviceName?: string | null;
  message: string;
}

export interface ConfirmedOutput {
  id: string;
  activeName: string | null;
}

export interface EngineEvents {
  loading(): void;
  playing(): void;
  paused(): void;
  ended(): void;
  duration(seconds: number): void;
  time(seconds: number): void;
  error(code: ErrorCode): void;
  /** the next track to crossfade into (and whose stream to play: a substitute upload's id), or null */
  peekNext(): NextTrackInfo | null;
  /** the track's own stream turned out to be a 30 s preview */
  snippet(track: Track): void;
  /** a crossfade moved playback on to `track` */
  advanced(track: Track, opts?: { queueIndex?: number; positionSec?: number }): void;
  /** active native audio output device changed or fell back to system default */
  outputChanged?(info: OutputChangedInfo): void;
  /** explicitly selected output device disconnected */
  deviceLost?(info: DeviceLostInfo): void;
}

let Hls: typeof HlsType | null = null;
const loadHls = async () => (Hls ??= (await import("hls.js/light")).default);

let events: EngineEvents | null = null;
let volume = 0.8;
let muted = false;
let crossfade = 0;
let sinkId = "";

// ---- the optional Web Audio chain (equalizer & volume normalization) ----------------------------------------------

const NORM_TARGETS_DB: Record<NormalizeLevel, number> = {
  quiet: -19,
  normal: -14,
  loud: -11,
};
const NORM_GATE_DB = -55;
const NORM_MIN_DB = -18;
const NORM_MAX_DB = 9;
const NORM_ATTACK_SEC = 0.08;
const NORM_RELEASE_SEC = 0.6;
const NORM_INTERVAL_MS = 100;

let ctx: AudioContext | null = null;
let bus: GainNode | null = null;
let filters: BiquadFilterNode[] = [];
let normAnalyser: AnalyserNode | null = null;
let normBuffer: Float32Array<ArrayBuffer> | null = null;
let normalizeGain: GainNode | null = null;
let limiter: DynamicsCompressorNode | null = null;
let masterGain: GainNode | null = null;
let normTimer = 0;
let eq = { enabled: false, gains: EQ_BANDS.map(() => 0) as number[] };
let normEnabled = false;
let normLevel: NormalizeLevel = "normal";

function graph() {
  if (ctx) return ctx;
  ctx = new AudioContext({ latencyHint: "playback" });
  bus = ctx.createGain();
  filters = EQ_BANDS.map((hz, i) => {
    const f = ctx!.createBiquadFilter();
    f.type = i === 0 ? "lowshelf" : i === EQ_BANDS.length - 1 ? "highshelf" : "peaking";
    f.frequency.value = hz;
    f.Q.value = 1.1;
    return f;
  });
  // Measure loudness after EQ and crossfade mix, but before normalization and master volume so user volume never feeds back into the follower.
  normAnalyser = ctx.createAnalyser();
  normAnalyser.fftSize = 2048;
  normBuffer = new Float32Array(normAnalyser.fftSize);
  normalizeGain = ctx.createGain();
  normalizeGain.gain.value = 1;
  limiter = ctx.createDynamicsCompressor();
  masterGain = ctx.createGain();

  bus.connect(filters[0]!);
  filters.forEach((f, i) => {
    if (i < filters.length - 1) f.connect(filters[i + 1]!);
  });
  const eqOut = filters[filters.length - 1]!;
  eqOut.connect(normAnalyser);
  eqOut.connect(normalizeGain);
  normalizeGain.connect(limiter);
  limiter.connect(masterGain);
  masterGain.connect(ctx.destination);

  for (const deck of decks) deck.route();
  applyMasterGain();
  applyEq();
  applyNormalization();
  if (sinkId) void applySink(sinkId).catch(() => undefined);
  return ctx;
}

function applyMasterGain() {
  if (masterGain) masterGain.gain.value = muted ? 0 : volume * volume;
}

function applyEq() {
  filters.forEach((f, i) => (f.gain.value = eq.enabled ? (eq.gains[i] ?? 0) : 0));
}

function applyNormalization() {
  if (!ctx || !normalizeGain || !limiter) return;
  const now = ctx.currentTime;
  if (normEnabled) {
    limiter.threshold.setValueAtTime(-1.5, now);
    limiter.knee.setValueAtTime(6, now);
    limiter.ratio.setValueAtTime(12, now);
    limiter.attack.setValueAtTime(0.003, now);
    limiter.release.setValueAtTime(0.15, now);
  } else {
    // Ratio 1:1 with a 0 dB threshold turns the compressor into a click-free bypass.
    limiter.threshold.setValueAtTime(0, now);
    limiter.knee.setValueAtTime(0, now);
    limiter.ratio.setValueAtTime(1, now);
    normalizeGain.gain.cancelScheduledValues(now);
    normalizeGain.gain.setTargetAtTime(1, now, 0.12);
  }
}

function resetNormalizationGain() {
  if (!ctx || !normalizeGain) return;
  const now = ctx.currentTime;
  normalizeGain.gain.cancelScheduledValues(now);
  normalizeGain.gain.setValueAtTime(1, now);
}

function stepNormalization() {
  if (!normEnabled || !ctx || ctx.state !== "running" || !normAnalyser || !normBuffer || !normalizeGain) return;
  if (decks.every((d) => d.audio.paused)) {
    stopNormTimer();
    return;
  }
  normAnalyser.getFloatTimeDomainData(normBuffer);
  let sum = 0;
  for (let i = 0; i < normBuffer.length; i++) {
    const s = normBuffer[i]!;
    sum += s * s;
  }
  const rms = Math.sqrt(sum / normBuffer.length);
  if (rms <= 0) return;
  const rmsDb = 20 * Math.log10(rms);
  if (rmsDb < NORM_GATE_DB) return;
  const targetDb = NORM_TARGETS_DB[normLevel];
  const gainDb = Math.max(NORM_MIN_DB, Math.min(NORM_MAX_DB, targetDb - rmsDb));
  const desiredGain = 10 ** (gainDb / 20);
  const current = normalizeGain.gain.value;
  // Pull loud passages down quickly and let quiet passages rise gently so dynamics stay natural.
  const tc = desiredGain < current ? NORM_ATTACK_SEC : NORM_RELEASE_SEC;
  normalizeGain.gain.setTargetAtTime(desiredGain, ctx.currentTime, tc);
}

function stopNormTimer() {
  if (!normTimer) return;
  window.clearInterval(normTimer);
  normTimer = 0;
}

function syncNormTimer() {
  if (normEnabled && !isTauri() && ctx && decks.some((d) => !d.audio.paused)) {
    if (!normTimer) normTimer = window.setInterval(stepNormalization, NORM_INTERVAL_MS);
    if (ctx.state === "suspended") void ctx.resume();
  } else {
    stopNormTimer();
  }
}

/** with the equalizer on, the audio graph sleeps while nothing plays (it would keep a thread busy) */
let sleepTimer = 0;
function sleepSoon() {
  window.clearTimeout(sleepTimer);
  sleepTimer = window.setTimeout(() => {
    if (ctx && decks.every((d) => d.audio.paused)) {
      stopNormTimer();
      void ctx.suspend();
    }
  }, 1500);
}

// ---- decks --------------------------------------------------------------------------------------------------------

class Deck {
  readonly audio = new Audio();
  hls: HlsType | null = null;
  track: Track | null = null;
  /** the track whose stream plays: the track itself, or the other upload substituted for it */
  streamId = 0;
  /** bumped on every load: answers for an older track are ignored */
  gen = 0;
  refreshed = false;
  mediaRecovered = false;
  /** a track is starting: the pause events the old source fires while switching are not a real pause */
  starting = false;
  /** tracks whether the pending load should begin playback once the stream resolves */
  loadAutoplay = false;
  /** initial seek target waiting for HTMLAudioElement metadata (e.g. paused Connect transfer) */
  pendingStartAt: number | null = null;
  /** 0..1, the crossfade's share of this deck */
  level = 1;
  gain: GainNode | null = null;

  constructor() {
    this.audio.preload = "auto";
    // so the equalizer may read the samples (SoundCloud's CDN answers with CORS; main adds the header if missing)
    this.audio.crossOrigin = "anonymous";
    const on = (ev: string, fn: () => void) => this.audio.addEventListener(ev, () => this === active && fn());
    on("playing", () => {
      this.starting = false;
      syncNormTimer();
      events?.playing();
    });
    on("pause", () => {
      if (!this.audio.ended && !this.starting) events?.paused();
      if (decks.every((d) => d.audio.paused)) stopNormTimer();
      sleepSoon();
    });
    on("waiting", () => events?.loading());
    on("ended", () => {
      if (decks.every((d) => d.audio.paused)) stopNormTimer();
      events?.ended();
    });
    on("durationchange", () => {
      if (Number.isFinite(this.audio.duration)) events?.duration(this.audio.duration);
    });
    on("timeupdate", () => {
      events?.time(this.audio.currentTime);
      maybeCrossfade();
      maybePrefetch();
    });
    this.audio.addEventListener("error", () => {
      if (!this.hls && this.track) void this.recover("offline");
    });
  }

  /** connect into the Web Audio chain once it exists */
  route() {
    if (!ctx || !bus || this.gain) return;
    const src = ctx.createMediaElementSource(this.audio);
    this.gain = ctx.createGain();
    src.connect(this.gain).connect(bus);
    this.audio.volume = 1;
    this.applyLevel();
  }

  applyLevel() {
    // Once routed through Web Audio, masterGain handles user volume/mute after the limiter so deck gain carries only crossfade level.
    if (this.gain) this.gain.gain.value = this.level;
    else {
      const v = muted ? 0 : volume * volume * this.level;
      this.audio.volume = Math.max(0, Math.min(1, v));
    }
  }

  teardown() {
    this.hls?.destroy();
    this.hls = null;
    this.pendingStartAt = null;
    this.audio.removeAttribute("src");
    this.audio.load();
  }

  attach(info: StreamInfo, startAt: number, autoplay: boolean) {
    this.teardown();
    this.pendingStartAt = startAt > 0 ? startAt : null;
    const H = Hls;
    if (info.protocol === "hls" && H?.isSupported()) {
      // no worker: the page's CSP stays strict, and remuxing a single audio stream is light
      const hls = new H({ enableWorker: false, startPosition: startAt > 0 ? startAt : -1, maxBufferLength: 60, backBufferLength: 30 });
      this.hls = hls;
      hls.on(H.Events.ERROR, (_e, data: ErrorData) => {
        if (!data.fatal) return;
        if (data.type === H.ErrorTypes.MEDIA_ERROR && !this.mediaRecovered) {
          this.mediaRecovered = true;
          hls.recoverMediaError();
          return;
        }
        void this.recover(data.type === H.ErrorTypes.NETWORK_ERROR ? "offline" : "unknown");
      });
      hls.loadSource(info.url);
      hls.attachMedia(this.audio);
      if (startAt > 0) this.audio.addEventListener("loadedmetadata", () => (this.pendingStartAt = null), { once: true });
    } else {
      this.audio.src = info.url;
      if (startAt > 0) {
        this.audio.addEventListener(
          "loadedmetadata",
          () => {
            this.audio.currentTime = startAt;
            this.pendingStartAt = null;
          },
          { once: true },
        );
      }
    }
    if (autoplay) {
      this.starting = true;
      void ctx?.resume();
      void this.audio.play().catch(() => {
        this.starting = false;
        if (this === active) events?.paused();
      });
    }
  }

  /** The signed URL probably expired: get a new one once and continue where we were. */
  async recover(code: ErrorCode) {
    const track = this.track;
    if (!track) return;
    if (this.refreshed) {
      if (this === active) events?.error(code);
      return;
    }
    this.refreshed = true;
    const at = this.audio.currentTime;
    const wasPlaying = !this.audio.paused;
    const gen = this.gen;
    try {
      const info = await call("data:stream", this.streamId);
      if (info.protocol === "hls") await loadHls();
      if (gen !== this.gen) return;
      this.attach(info, at, wasPlaying);
    } catch (err) {
      if (gen === this.gen && this === active) events?.error(errorCode(err));
    }
  }

  /** Resolves true once the stream is attached (and playing, with autoplay). */
  async load(track: Track, opts: { autoplay: boolean; startAt?: number; streamId?: number }): Promise<boolean> {
    const gen = ++this.gen;
    this.track = track;
    this.streamId = opts.streamId ?? track.id;
    this.refreshed = false;
    this.mediaRecovered = false;
    this.loadAutoplay = opts.autoplay;
    this.starting = opts.autoplay;
    this.teardown();
    this.pendingStartAt = opts.startAt && opts.startAt > 0 ? opts.startAt : null;
    try {
      let info = consumePrefetched(this.streamId);
      if (!info && prefetchingId === this.streamId && prefetchPromise) {
        await prefetchPromise;
        if (gen !== this.gen) return false;
        info = consumePrefetched(this.streamId);
      }
      if (!info) info = await call("data:stream", this.streamId);
      if (info.protocol === "hls") await loadHls();
      if (gen !== this.gen) return false;
      const shouldPlay = this.loadAutoplay;
      this.starting = shouldPlay;
      this.attach(info, opts.startAt ?? 0, shouldPlay);
      if (info.snipped && this.streamId === track.id && track.playability === "ok") events?.snippet(track);
      return true;
    } catch (err) {
      if (gen === this.gen) {
        this.starting = false;
        if (this === active) events?.error(errorCode(err));
      }
      return false;
    }
  }

  stop() {
    this.gen++;
    this.loadAutoplay = false;
    this.starting = false;
    this.track = null;
    this.audio.pause();
    this.teardown();
  }
}

const decks = [new Deck(), new Deck()] as const;
let active: Deck = decks[0];
const other = () => (active === decks[0] ? decks[1] : decks[0]);

// ---- native Rust / Media3 audio bridge (Tauri v2) -----------------------------------------------------------------

interface NativeTrackMeta {
  id: number;
  title: string;
  artist: string;
  artworkUrl: string | null;
  durationMs: number;
}

type NativeAudioCommand =
  | {
      load: {
        url: string;
        protocol: StreamInfo["protocol"];
        startAtSec: number;
        autoplay: boolean;
        meta: NativeTrackMeta;
      };
    }
  | "play"
  | "pause"
  | "stop"
  | { seek: { positionSec: number } }
  | { setGain: { volume: number; muted: boolean; seq: number } }
  | { setEq: { enabled: boolean; gains: number[] } }
  | { setNormalization: { enabled: boolean; level: NormalizeLevel } }
  | { setCrossfade: { seconds: number } }
  | { setOutputDevice: { deviceId: string | null } }
  | { prefetch: { url: string; protocol: StreamInfo["protocol"]; meta?: NativeTrackMeta; transitionId?: number } };

type NativeRemoteAction =
  | "playPause"
  | "play"
  | "pause"
  | "next"
  | "previous"
  | { seek: { positionSec: number } };

type NativeAudioEvent =
  | "loading"
  | "playing"
  | "paused"
  | "stopped"
  | "ended"
  | { time: { positionSec: number } }
  | { duration: { durationSec: number } }
  | { error: { code: ErrorCode; message: string } }
  | { snippetDetected: { trackId: number } }
  | { advanced: { trackId: number; transitionId?: number; positionSec?: number } }
  | { fftFrame: { bands: number[] } }
  | { remoteAction: NativeRemoteAction }
  | { gainApplied: { volume: number; muted: boolean; seq: number } }
  | { outputChanged: OutputChangedInfo }
  | { deviceLost: DeviceLostInfo };

const NATIVE_FFT_SIZE = 1024;
const NATIVE_FFT_BINS = NATIVE_FFT_SIZE / 2;
const NATIVE_SAMPLE_RATE = 48_000;
const nativeFftBins = new Uint8Array(NATIVE_FFT_BINS);
let nativeBandMap: Int16Array | null = null;
let nativeBandCount = 0;

function ensureNativeBandMap(bandCount: number): Int16Array {
  if (nativeBandMap && nativeBandCount === bandCount) return nativeBandMap;
  const map = new Int16Array(NATIVE_FFT_BINS);
  const hzPerBin = NATIVE_SAMPLE_RATE / NATIVE_FFT_SIZE;
  const minHz = 40;
  const maxHz = 14_000;
  const logRatio = Math.log(maxHz / minHz);
  for (let bin = 0; bin < NATIVE_FFT_BINS; bin++) {
    const hz = Math.max(minHz, Math.min(maxHz, bin * hzPerBin));
    const t = Math.log(hz / minHz) / logRatio;
    map[bin] = Math.max(0, Math.min(bandCount - 1, Math.floor(t * bandCount)));
  }
  nativeBandMap = map;
  nativeBandCount = bandCount;
  return map;
}

function updateNativeFft(bands: number[]) {
  if (!bands.length) {
    nativeFftBins.fill(0);
    return;
  }
  const map = ensureNativeBandMap(bands.length);
  for (let i = 0; i < NATIVE_FFT_BINS; i++) {
    const raw = bands[map[i]!] ?? 0;
    nativeFftBins[i] = Math.max(0, Math.min(255, Math.round(raw)));
  }
}

/** Read-only AnalyserNode shim backed by FFT frames streamed from the Rust audio backend. */
const nativeAnalyser = {
  fftSize: NATIVE_FFT_SIZE,
  frequencyBinCount: NATIVE_FFT_BINS,
  smoothingTimeConstant: 0.3,
  context: { sampleRate: NATIVE_SAMPLE_RATE },
  getByteFrequencyData(target: Uint8Array<ArrayBufferLike>) {
    const len = Math.min(target.length, nativeFftBins.length);
    for (let i = 0; i < len; i++) target[i] = nativeFftBins[i]!;
  },
} as unknown as AnalyserNode;

interface PendingNativeTransition {
  transitionId: number;
  track: Track;
  streamId: number;
  queueIndex?: number;
}

let nativeTrack: Track | null = null;
let nativeStreamId = 0;
let nativeGen = 0;
let nativeTime = 0;
let nativeTimeAt = 0;
let nativeDuration = 0;
let nativePaused = true;
let nativePlaying = false;
let nativeLoadAutoplay = false;
let nativeTrackEnded = false;
let nativeOffEvent: (() => void) | null = null;
let nativePrefetchSentId = 0;
let nativeEndedForGen = 0;
let nativeTransitionSeq = 0;
let pendingNativeTransition: PendingNativeTransition | null = null;

interface GainState {
  volume: number;
  muted: boolean;
  seq: number;
}

const GAIN_RETRY_DELAYS_MS = [150, 400, 900];
let gainSeq = 0;
let desiredGain: GainState = { volume: 0.8, muted: false, seq: 0 };
let confirmedGain: GainState | null = null;
let gainRetryTimer = 0;
let gainRetryAttempt = 0;
let gainResyncBudget = 0;
let gainSendInFlight = false;

let confirmedOutput: ConfirmedOutput = { id: "", activeName: null };
const outputListeners = new Set<(output: ConfirmedOutput) => void>();

function notifyOutputListeners() {
  const snapshot = { ...confirmedOutput };
  for (const fn of outputListeners) fn(snapshot);
}

function gainMatches(a: { volume: number; muted: boolean } | null, b: { volume: number; muted: boolean }): boolean {
  if (!a) return false;
  return a.muted === b.muted && Math.abs(a.volume - b.volume) <= 1e-4;
}

function isGainConfirmed(): boolean {
  return !!confirmedGain && confirmedGain.seq === desiredGain.seq && gainMatches(confirmedGain, desiredGain);
}

function cancelGainRetry() {
  if (gainRetryTimer) {
    window.clearTimeout(gainRetryTimer);
    gainRetryTimer = 0;
  }
}

function scheduleGainRetry() {
  if (gainRetryTimer || gainRetryAttempt >= GAIN_RETRY_DELAYS_MS.length) return;
  const delay = GAIN_RETRY_DELAYS_MS[gainRetryAttempt]!;
  gainRetryAttempt++;
  gainRetryTimer = window.setTimeout(() => {
    gainRetryTimer = 0;
    if (!isTauri() || isGainConfirmed()) return;
    const next: GainState = { volume: desiredGain.volume, muted: desiredGain.muted, seq: ++gainSeq };
    desiredGain = next;
    void sendGainCommand(next);
  }, delay);
}

async function sendGainCommand(target: GainState): Promise<void> {
  gainSendInFlight = true;
  try {
    await invokeRaw<void>("audio:command", { setGain: target } satisfies NativeAudioCommand);
  } catch {
    if (target.seq === desiredGain.seq && !isGainConfirmed()) {
      scheduleGainRetry();
    }
    return;
  } finally {
    if (target.seq === desiredGain.seq) gainSendInFlight = false;
  }
  if (isAndroid()) {
    // Android applies SetGain synchronously via the Media3 bridge without emitting gainApplied.
    if (target.seq >= (confirmedGain?.seq ?? 0)) {
      confirmedGain = { ...target };
    }
    if (target.seq === desiredGain.seq) {
      cancelGainRetry();
      gainRetryAttempt = 0;
      gainResyncBudget = 0;
    }
    return;
  }
  if (target.seq === desiredGain.seq && !isGainConfirmed()) {
    scheduleGainRetry();
  }
}

function syncGainIfNeeded() {
  if (!isTauri()) return;
  if (gainSeq === 0 && confirmedGain === null) return;
  if (isGainConfirmed() || gainSendInFlight) return;
  cancelGainRetry();
  gainRetryAttempt = 0;
  gainResyncBudget = Math.max(gainResyncBudget, 1);
  const next: GainState = { volume: desiredGain.volume, muted: desiredGain.muted, seq: ++gainSeq };
  desiredGain = next;
  void sendGainCommand(next);
}

function nativeTrackMeta(track: Track): NativeTrackMeta {
  return {
    id: track.id,
    title: track.title,
    artist: track.artist,
    artworkUrl: track.artworkUrl ?? null,
    durationMs: Math.max(0, Math.round(track.durationMs)),
  };
}

function sendNativeCommand(cmd: NativeAudioCommand): Promise<void> {
  return invokeRaw<void>("audio:command", cmd).catch(() => undefined);
}

interface AndroidPosition {
  mediaId: string;
  positionSec: number;
  durationSec: number;
  playing: boolean;
  buffering: boolean;
  ended: boolean;
}

let positionTimer = 0;
let clockEpoch = 0;
let lastPositionEvent = 0;

function stopPositionCheck() {
  clockEpoch++;
  window.clearTimeout(positionTimer);
  positionTimer = 0;
}

// Media3 pushes the clock every 250 ms. Query it only when the WebView has missed several
// ticks, never estimate elapsed time while the player may actually be buffering.
function watchAndroidPosition() {
  if (!isAndroid() || positionTimer || !nativeTrack || document.hidden) return;
  const epoch = clockEpoch;
  const track = nativeTrack;
  const check = async () => {
    if (clockEpoch !== epoch || track !== nativeTrack || document.hidden) {
      if (clockEpoch === epoch) positionTimer = 0;
      return;
    }
    if (performance.now() - lastPositionEvent > 1100) {
      const before = lastPositionEvent;
      const snapshot = await invokeRaw<AndroidPosition | null>("audio:position").catch(() => null);
      if (clockEpoch !== epoch || track !== nativeTrack || document.hidden) {
        if (clockEpoch === epoch) positionTimer = 0;
        return;
      }
      if (snapshot && snapshot.mediaId && snapshot.mediaId !== String(track.id)) {
        const next = events?.peekNext();
        if (next && snapshot.mediaId === String(next.track.id)) {
          handleNativeEvent({
            advanced: {
              trackId: next.track.id,
              ...(pendingNativeTransition && pendingNativeTransition.track.id === next.track.id
                ? { transitionId: pendingNativeTransition.transitionId }
                : {}),
              ...(Number.isFinite(snapshot.positionSec) ? { positionSec: Math.max(0, snapshot.positionSec) } : {}),
            },
          });
          if (snapshot.durationSec > 0) handleNativeEvent({ duration: { durationSec: snapshot.durationSec } });
          if (Number.isFinite(snapshot.positionSec)) {
            nativeTime = Math.max(0, snapshot.positionSec);
            nativeTimeAt = performance.now();
            events?.time(nativeTime);
          }
          if (snapshot.ended) handleNativeEvent("ended");
          else if (snapshot.buffering) handleNativeEvent("loading");
          else if (!snapshot.playing) handleNativeEvent("paused");
        }
      } else if (snapshot?.mediaId === String(track.id) && before === lastPositionEvent && Number.isFinite(snapshot.positionSec)) {
        if (snapshot.durationSec > 0 && snapshot.durationSec !== nativeDuration) {
          handleNativeEvent({ duration: { durationSec: snapshot.durationSec } });
        }
        if (snapshot.playing && !nativePlaying) handleNativeEvent("playing");
        nativeTime = Math.max(0, snapshot.positionSec);
        nativeTimeAt = performance.now();
        events?.time(nativeTime);
        if (snapshot.ended) handleNativeEvent("ended");
        else if (snapshot.buffering && nativePlaying) handleNativeEvent("loading");
        else if (!snapshot.playing && !snapshot.buffering) handleNativeEvent("paused");
      }
    }
    if (clockEpoch === epoch) positionTimer = window.setTimeout(check, 550);
  };
  positionTimer = window.setTimeout(check, 550);
}

function handleRemoteAction(action: NativeRemoteAction) {
  void import("@/state/player").then(({ transport }) => {
    if (typeof action === "string") {
      switch (action) {
        case "playPause":
          transport.toggle();
          break;
        case "play":
          transport.play();
          break;
        case "pause":
          transport.pause();
          break;
        case "next":
          transport.next();
          break;
        case "previous":
          transport.prev();
          break;
      }
      return;
    }
    if (action && typeof action === "object" && "seek" in action) {
      const pos = action.seek?.positionSec;
      if (Number.isFinite(pos)) transport.seek(pos);
    }
  });
}

function handleNativeEvent(ev: NativeAudioEvent) {
  if (typeof ev === "string") {
    switch (ev) {
      case "loading":
        nativePlaying = false;
        if (!nativePaused || nativeLoadAutoplay) events?.loading();
        break;
      case "playing":
        watchAndroidPosition();
        nativeTrackEnded = false;
        nativePaused = false;
        nativePlaying = true;
        nativeTimeAt = performance.now();
        syncGainIfNeeded();
        events?.playing();
        maybeNativePrefetch();
        break;
      case "paused":
        stopPositionCheck();
        nativeTime = currentTime();
        nativePlaying = false;
        nativePaused = true;
        nativeTimeAt = performance.now();
        events?.paused();
        break;
      case "stopped":
        stopPositionCheck();
        nativeTrackEnded = false;
        nativePlaying = false;
        nativePaused = true;
        nativeFftBins.fill(0);
        break;
      case "ended":
        if (nativeEndedForGen === nativeGen) break;
        nativeEndedForGen = nativeGen;
        nativeTrackEnded = true;
        stopPositionCheck();
        nativePlaying = false;
        nativePaused = true;
        events?.ended();
        break;
    }
    return;
  }
  if ("time" in ev) {
    if (Number.isFinite(ev.time.positionSec)) {
      if (ev.time.positionSec !== nativeTime) lastPositionEvent = performance.now();
      nativeTime = ev.time.positionSec;
      nativeTimeAt = performance.now();
      events?.time(nativeTime);
      maybeNativePrefetch();
    }
    return;
  }
  if ("duration" in ev) {
    if (Number.isFinite(ev.duration.durationSec)) {
      nativeDuration = ev.duration.durationSec;
      events?.duration(nativeDuration);
    }
    return;
  }
  if ("error" in ev) {
    stopPositionCheck();
    if (ev.error.code === "audio_device") {
      nativeTime = currentTime();
      nativeTimeAt = performance.now();
      nativeLoadAutoplay = false;
      nativePlaying = false;
      nativePaused = true;
    }
    events?.error(ev.error.code);
    return;
  }
  if ("gainApplied" in ev) {
    const applied = ev.gainApplied;
    if (confirmedGain && applied.seq < confirmedGain.seq) return;
    confirmedGain = {
      volume: applied.volume,
      muted: applied.muted,
      seq: applied.seq,
    };
    if (applied.seq === desiredGain.seq && gainMatches(confirmedGain, desiredGain)) {
      cancelGainRetry();
      gainRetryAttempt = 0;
      gainResyncBudget = 0;
      return;
    }
    if (applied.seq < desiredGain.seq && (gainSendInFlight || gainRetryTimer !== 0)) {
      return;
    }
    if (!gainMatches(confirmedGain, desiredGain) && gainResyncBudget > 0) {
      gainResyncBudget--;
      cancelGainRetry();
      gainRetryAttempt = 0;
      const next: GainState = { volume: desiredGain.volume, muted: desiredGain.muted, seq: ++gainSeq };
      desiredGain = next;
      void sendGainCommand(next);
    }
    return;
  }
  if ("outputChanged" in ev) {
    const info = ev.outputChanged;
    const requestedDefault = info.requestedId == null || info.requestedId === "";
    const activeId = info.activeId ?? "";
    sinkId = info.fallbackToDefault || requestedDefault ? "" : activeId;
    confirmedOutput = {
      id: info.fallbackToDefault ? "" : activeId,
      activeName: info.activeName ?? null,
    };
    notifyOutputListeners();
    events?.outputChanged?.(info);
    return;
  }
  if ("deviceLost" in ev) {
    stopPositionCheck();
    nativeTime = currentTime();
    nativeTimeAt = performance.now();
    nativeLoadAutoplay = false;
    nativePlaying = false;
    nativePaused = true;
    if (sinkId && (!ev.deviceLost.deviceId || ev.deviceLost.deviceId === sinkId)) {
      sinkId = "";
    }
    confirmedOutput = { id: "", activeName: null };
    notifyOutputListeners();
    events?.deviceLost?.(ev.deviceLost);
    return;
  }
  if ("snippetDetected" in ev) {
    if (nativeTrack && nativeTrack.id === ev.snippetDetected.trackId && nativeStreamId === nativeTrack.id && nativeTrack.playability === "ok") {
      events?.snippet(nativeTrack);
    }
    return;
  }
  if ("advanced" in ev) {
    let resolved: { track: Track; streamId: number; queueIndex?: number } | null = null;
    if (ev.advanced.transitionId != null) {
      if (!pendingNativeTransition || ev.advanced.transitionId !== pendingNativeTransition.transitionId) {
        return;
      }
      resolved = {
        track: pendingNativeTransition.track,
        streamId: pendingNativeTransition.streamId,
        queueIndex: pendingNativeTransition.queueIndex,
      };
    } else {
      const next = events?.peekNext();
      if (next && next.track.id === ev.advanced.trackId) {
        resolved = next;
      }
    }
    if (!resolved) return;
    const positionSec =
      ev.advanced.positionSec != null && Number.isFinite(ev.advanced.positionSec)
        ? Math.max(0, ev.advanced.positionSec)
        : 0;
    nativeGen++;
    nativeEndedForGen = 0;
    nativeTrackEnded = false;
    nativeTrack = resolved.track;
    nativeStreamId = resolved.streamId;
    nativeTime = positionSec;
    nativeTimeAt = performance.now();
    nativeDuration = Number.isFinite(resolved.track.durationMs) ? resolved.track.durationMs / 1000 : 0;
    nativePlaying = true;
    nativePaused = false;
    nativeLoadAutoplay = true;
    nativePrefetchSentId = 0;
    pendingNativeTransition = null;
    events?.advanced(resolved.track, { queueIndex: resolved.queueIndex, positionSec });
    stopPositionCheck();
    watchAndroidPosition();
    maybeNativePrefetch();
    return;
  }
  if ("fftFrame" in ev) {
    updateNativeFft(ev.fftFrame.bands);
    return;
  }
  if ("remoteAction" in ev) {
    handleRemoteAction(ev.remoteAction);
  }
}

function ensureNativeListener() {
  if (nativeOffEvent) return;
  nativeOffEvent = onRaw<NativeAudioEvent>("audio:event", handleNativeEvent);
  if (isAndroid()) document.addEventListener("visibilitychange", () => {
    stopPositionCheck();
    if (document.hidden) {
      // Queue the next track into ExoPlayer before the OS finishes backgrounding the WebView.
      maybeNativePrefetch(true);
      return;
    }
    if (nativeTrack) {
      lastPositionEvent = 0;
      watchAndroidPosition();
    }
  });
}

/** Computes whether the active native track is within the prefetch window for the upcoming track. */
export function shouldNativePrefetch(opts: {
  paused: boolean;
  durationSec: number;
  positionSec: number;
  crossfadeSec: number;
  android: boolean;
  hidden: boolean;
  backgroundEager: boolean;
}): boolean {
  if (opts.paused) return false;
  const remaining = opts.durationSec - opts.positionSec;
  if (!Number.isFinite(opts.durationSec) || !Number.isFinite(remaining) || opts.durationSec <= 0) return false;
  // On Android while backgrounded/locked, queue the next MediaItem eagerly (up to 10 min ahead,
  // safely within SoundCloud signed URL lifetimes) so ExoPlayer transitions gaplessly even if the
  // OS aggressively throttles background WebView timers.
  const leadSec = opts.android
    ? opts.backgroundEager || opts.hidden
      ? 600
      : Math.max(45, opts.crossfadeSec + 8)
    : Math.max(20, opts.crossfadeSec + 8);
  const minRemaining =
    opts.android || (opts.crossfadeSec > 0 && opts.durationSec < opts.crossfadeSec + 8)
      ? 1
      : Math.max(0.5, opts.crossfadeSec + 0.5);
  return remaining <= leadSec && remaining > minRemaining;
}

function maybeNativePrefetch(backgroundEager = false) {
  if (
    !shouldNativePrefetch({
      paused: nativePaused,
      durationSec: nativeDuration,
      positionSec: nativeTime,
      crossfadeSec: crossfade,
      android: isAndroid(),
      hidden: typeof document !== "undefined" ? document.hidden : false,
      backgroundEager,
    })
  ) {
    return;
  }
  const next = events?.peekNext();
  if (!next) return;
  const id = next.streamId;
  if (prefetchingId === id) return;
  if (
    nativePrefetchSentId === id &&
    pendingNativeTransition?.streamId === id &&
    pendingNativeTransition.track.id === next.track.id &&
    pendingNativeTransition.queueIndex === next.queueIndex
  ) {
    return;
  }
  const meta = nativeTrackMeta(next.track);
  if (prefetched && prefetched.streamId === id && Date.now() - prefetched.at < PREFETCH_TTL) {
    if (prefetched.info.snipped && id === next.track.id && next.track.playability === "ok") return;
    const transitionId = ++nativeTransitionSeq;
    nativePrefetchSentId = id;
    pendingNativeTransition = {
      transitionId,
      track: next.track,
      streamId: id,
      queueIndex: next.queueIndex,
    };
    void sendNativeCommand({
      prefetch: {
        url: prefetched.info.url,
        protocol: prefetched.info.protocol,
        meta,
        transitionId,
      },
    });
    return;
  }
  const gen = ++prefetchGen;
  const startNativeGen = nativeGen;
  const targetTrack = next.track;
  const targetQueueIndex = next.queueIndex;
  prefetchingId = id;
  prefetchPromise = call("data:stream", id)
    .then((info) => {
      if (gen !== prefetchGen || startNativeGen !== nativeGen) return;
      prefetched = { streamId: id, info, at: Date.now() };
      const currentNext = events?.peekNext();
      if (
        !currentNext ||
        currentNext.track.id !== targetTrack.id ||
        currentNext.streamId !== id ||
        currentNext.queueIndex !== targetQueueIndex
      ) {
        return;
      }
      // Let normal ended -> load handle 30 s preview substitution instead of queueing a snippet into native decks.
      if (info.snipped && id === currentNext.track.id && currentNext.track.playability === "ok") return;
      const transitionId = ++nativeTransitionSeq;
      nativePrefetchSentId = id;
      pendingNativeTransition = {
        transitionId,
        track: currentNext.track,
        streamId: id,
        queueIndex: currentNext.queueIndex,
      };
      return sendNativeCommand({
        prefetch: {
          url: info.url,
          protocol: info.protocol,
          meta: nativeTrackMeta(currentNext.track),
          transitionId,
        },
      });
    })
    .catch(() => {
      /* prefetching is best-effort; load fetches normally if it fails */
    })
    .finally(() => {
      if (gen === prefetchGen) {
        prefetchingId = 0;
        prefetchPromise = null;
      }
    });
}

// ---- stream prefetching -------------------------------------------------------------------------------------------

const PREFETCH_TTL = 90_000;
let prefetched: { streamId: number; info: StreamInfo; at: number } | null = null;
let prefetchingId = 0;
let prefetchGen = 0;
let prefetchPromise: Promise<void> | null = null;

/** Drops any cached or in-flight stream prefetch (for example when playback stops or the queue changes). */
export function clearPrefetch() {
  prefetchGen++;
  prefetched = null;
  prefetchingId = 0;
  prefetchPromise = null;
  if (isTauri() && (nativePrefetchSentId !== 0 || pendingNativeTransition !== null)) {
    nativePrefetchSentId = 0;
    pendingNativeTransition = null;
    void sendNativeCommand({ prefetch: { url: "", protocol: "progressive" } });
  } else {
    nativePrefetchSentId = 0;
    pendingNativeTransition = null;
  }
}

function consumePrefetched(streamId: number): StreamInfo | null {
  if (!prefetched) return null;
  if (prefetched.streamId !== streamId) {
    prefetched = null;
    return null;
  }
  const hit = Date.now() - prefetched.at < PREFETCH_TTL ? prefetched.info : null;
  prefetched = null;
  return hit;
}

/** Resolves the upcoming track's signed stream URL near the end of playback so the next transition is gapless. */
function maybePrefetch() {
  if (active.audio.paused) return;
  const duration = active.audio.duration;
  const remaining = duration - active.audio.currentTime;
  if (!Number.isFinite(duration) || !Number.isFinite(remaining)) return;
  if (!(duration > 20 && remaining <= Math.max(15, crossfade + 5) && remaining > crossfade + 1)) return;
  const next = events?.peekNext();
  if (!next) return;
  const id = next.streamId;
  if (prefetchingId === id) return;
  if (prefetched && prefetched.streamId === id && Date.now() - prefetched.at < PREFETCH_TTL) return;
  const gen = ++prefetchGen;
  prefetchingId = id;
  prefetchPromise = call("data:stream", id)
    .then((info) => {
      if (gen !== prefetchGen) return;
      prefetched = { streamId: id, info, at: Date.now() };
      return info.protocol === "hls" ? loadHls().then(() => undefined) : undefined;
    })
    .catch(() => {
      /* prefetching is best-effort; Deck.load fetches normally if it fails */
    })
    .finally(() => {
      if (gen === prefetchGen) {
        prefetchingId = 0;
        prefetchPromise = null;
      }
    });
}

// ---- crossfade ----------------------------------------------------------------------------------------------------

let fade: { from: Deck; to: Deck; startedAt: number; length: number; timer: number } | null = null;
let preparing = false;

function endFade() {
  if (!fade) return;
  window.clearInterval(fade.timer);
  fade.from.stop();
  fade.from.level = 1;
  fade.to.level = 1;
  fade.from.applyLevel();
  fade.to.applyLevel();
  fade = null;
}

function maybeCrossfade() {
  if (!crossfade || fade || preparing || active.audio.paused) return;
  const left = active.audio.duration - active.audio.currentTime;
  if (!Number.isFinite(left) || left > crossfade || left < 0.5) return;
  const next = events?.peekNext();
  if (!next) return;
  preparing = true;
  const from = active;
  const to = other();
  const length = Math.max(0.5, left);
  to.level = 0;
  to.applyLevel();
  void to.load(next.track, { autoplay: true, streamId: next.streamId }).then((ok) => {
    preparing = false;
    if (!ok || from !== active || from.audio.paused) {
      if (to !== active) to.stop();
      return;
    }
    // the next track is now the current one; the old deck fades out underneath
    active = to;
    events?.advanced(next.track, { queueIndex: next.queueIndex, positionSec: 0 });
    if (Number.isFinite(to.audio.duration)) events?.duration(to.audio.duration);
    const startedAt = performance.now();
    fade = {
      from,
      to,
      startedAt,
      length,
      timer: window.setInterval(() => {
        const k = Math.min(1, (performance.now() - startedAt) / (length * 1000));
        from.level = 1 - k;
        to.level = k;
        from.applyLevel();
        to.applyLevel();
        if (k >= 1) endFade();
      }, 50),
    };
  });
}

// ---- public -------------------------------------------------------------------------------------------------------

export const currentTime = () => {
  if (!isTauri()) {
    if (active.pendingStartAt !== null && active.audio.readyState < 1) return active.pendingStartAt;
    return active.audio.currentTime;
  }
  if (!nativePlaying || nativePaused) return nativeTime;
  const estimated = nativeTime + Math.min(Math.max(0, (performance.now() - nativeTimeAt) / 1000), 1.0);
  return nativeDuration > 0 ? Math.min(nativeDuration, estimated) : estimated;
};
/** whose stream the current deck plays (the track's own id, or a substitute upload's) */
export const activeStreamId = () => (isTauri() ? nativeStreamId : active.streamId);
/** Whether the active track has reached the end of playback and requires a fresh load to replay. */
export const hasEnded = () => (isTauri() ? nativeTrackEnded : active.audio.ended);

export function bindEngine(handlers: EngineEvents): EngineEvents | null {
  const prev = events;
  events = handlers;
  if (isTauri()) ensureNativeListener();
  return prev;
}

export async function load(track: Track, opts: { autoplay: boolean; startAt?: number; streamId?: number }) {
  if (isTauri()) {
    ensureNativeListener();
    stopPositionCheck();
    lastPositionEvent = performance.now();
    const gen = ++nativeGen;
    nativeEndedForGen = 0;
    nativeTrackEnded = false;
    const targetStreamId = opts.streamId ?? track.id;
    nativeTrack = track;
    nativeStreamId = targetStreamId;
    nativeTime = Math.max(0, opts.startAt ?? 0);
    nativeTimeAt = performance.now();
    nativeDuration = Number.isFinite(track.durationMs) ? track.durationMs / 1000 : 0;
    nativeLoadAutoplay = opts.autoplay;
    nativePlaying = false;
    nativePaused = !opts.autoplay;
    if (prefetched?.streamId !== targetStreamId && prefetchingId !== targetStreamId) clearPrefetch();
    nativePrefetchSentId = 0;
    pendingNativeTransition = null;
    events?.loading();
    try {
      let info = consumePrefetched(targetStreamId);
      if (!info && prefetchingId === targetStreamId && prefetchPromise) {
        await prefetchPromise;
        if (gen !== nativeGen) return;
        info = consumePrefetched(targetStreamId);
      }
      if (!info) info = await call("data:stream", targetStreamId);
      if (gen !== nativeGen) return;
      const shouldPlay = nativeLoadAutoplay;
      nativePaused = !shouldPlay;
      syncGainIfNeeded();
      await invokeRaw<void>("audio:command", {
        load: {
          url: info.url,
          protocol: info.protocol,
          startAtSec: opts.startAt ?? 0,
          autoplay: shouldPlay,
          meta: nativeTrackMeta(track),
        },
      } satisfies NativeAudioCommand);
      if (gen !== nativeGen) return;
      if (shouldPlay && nativeLoadAutoplay) watchAndroidPosition();
      if (info.snipped && targetStreamId === track.id && track.playability === "ok") events?.snippet(track);
      if (!shouldPlay) events?.paused();
    } catch (err) {
      if (gen === nativeGen) {
        nativePaused = true;
        events?.error(errorCode(err));
      }
    }
    return;
  }
  endFade();
  preparing = false;
  other().stop();
  resetNormalizationGain();
  const targetStreamId = opts.streamId ?? track.id;
  if (prefetched?.streamId !== targetStreamId && prefetchingId !== targetStreamId) clearPrefetch();
  active.level = 1;
  active.applyLevel();
  events?.loading();
  const ok = await active.load(track, opts);
  if (ok && !active.loadAutoplay) events?.paused();
}

export function stop() {
  if (isTauri()) {
    stopPositionCheck();
    nativeGen++;
    nativeEndedForGen = 0;
    nativeTrackEnded = false;
    nativeTrack = null;
    nativeStreamId = 0;
    nativeTime = 0;
    nativeDuration = 0;
    nativeLoadAutoplay = false;
    nativePlaying = false;
    nativePaused = true;
    nativeFftBins.fill(0);
    clearPrefetch();
    nativePrefetchSentId = 0;
    pendingNativeTransition = null;
    void sendNativeCommand("stop");
    return;
  }
  endFade();
  stopNormTimer();
  clearPrefetch();
  decks.forEach((d) => d.stop());
}

export function play() {
  if (isTauri()) {
    if (!nativeTrack) return;
    if (nativeTrackEnded) {
      void load(nativeTrack, {
        autoplay: true,
        startAt: 0,
        streamId: nativeStreamId || nativeTrack.id,
      });
      return;
    }
    if (nativePrefetchSentId !== 0 && (!prefetched || Date.now() - prefetched.at >= PREFETCH_TTL)) {
      clearPrefetch();
    }
    nativeLoadAutoplay = true;
    watchAndroidPosition();
    void sendNativeCommand("play");
    return;
  }
  if (!active.track) return;
  active.loadAutoplay = true;
  void ctx?.resume();
  void active.audio.play().catch(() => events?.paused());
}

export function pause() {
  if (isTauri()) {
    stopPositionCheck();
    nativeTime = currentTime();
    nativeTimeAt = performance.now();
    nativeLoadAutoplay = false;
    nativePlaying = false;
    nativePaused = true;
    void sendNativeCommand("pause");
    events?.paused();
    return;
  }
  endFade();
  active.loadAutoplay = false;
  active.starting = false;
  const wasPaused = active.audio.paused;
  active.audio.pause();
  if (wasPaused) events?.paused();
}

export function seek(seconds: number) {
  if (!Number.isFinite(seconds)) return;
  if (isTauri()) {
    stopPositionCheck();
    if (!nativePaused) watchAndroidPosition();
    lastPositionEvent = performance.now();
    nativeTime = Math.max(0, seconds);
    nativeTimeAt = performance.now();
    // Desktop cancels Deck B on Seek, so clear our sent-prefetch marker and allow re-preparing if near the end.
    nativePrefetchSentId = 0;
    pendingNativeTransition = null;
    void sendNativeCommand({ seek: { positionSec: nativeTime } });
    if (!nativePaused) maybeNativePrefetch();
    return;
  }
  endFade();
  active.pendingStartAt = null;
  active.audio.currentTime = Math.max(0, seconds);
}

/**
 * A touch faster or slower (a listening room catching up with the others), the pitch kept; a new track starts at 1.
 */
export function setRate(rate: number) {
  if (isTauri()) return;
  const r = Math.max(0.9, Math.min(1.1, rate));
  for (const d of decks) {
    d.audio.preservesPitch = true;
    if (d.audio.playbackRate !== r) d.audio.playbackRate = r;
  }
}

/** 0..1 slider → a curve that feels even to the ear */
export function setVolume(v: number, m: boolean) {
  volume = Math.max(0, Math.min(1, v));
  muted = m;
  if (isTauri()) {
    ensureNativeListener();
    cancelGainRetry();
    gainRetryAttempt = 0;
    gainResyncBudget = 1;
    const next: GainState = { volume, muted, seq: ++gainSeq };
    desiredGain = next;
    // Rust DSP applies the quadratic volume curve and mute state atomically.
    void sendGainCommand(next);
    return;
  }
  applyMasterGain();
  decks.forEach((d) => d.applyLevel());
}

export function setCrossfade(seconds: number) {
  crossfade = Math.max(0, Math.min(12, Number.isFinite(seconds) ? Math.round(seconds) : 0));
  if (isTauri()) {
    void sendNativeCommand({ setCrossfade: { seconds: crossfade } });
  }
}

/** The equalizer: the Web Audio chain is built the first time it's switched on (and stays for the session). */
export function setEq(next: { enabled: boolean; gains: number[] }) {
  eq = next;
  if (isTauri()) {
    const gains = Array.from({ length: EQ_BANDS.length }, (_, i) => next.gains[i] ?? 0);
    void sendNativeCommand({ setEq: { enabled: next.enabled, gains } });
    return;
  }
  if (eq.enabled) graph();
  applyEq();
}

/** Spotify-style volume normalization toward quiet (-19), normal (-14), or loud (-11) dBFS with peak protection. */
export function setNormalization(enabled: boolean, level: NormalizeLevel) {
  normEnabled = enabled;
  normLevel = level;
  if (isTauri()) {
    void sendNativeCommand({ setNormalization: { enabled, level } });
    return;
  }
  if (normEnabled) graph();
  applyNormalization();
  syncNormTimer();
}

let analyserNode: AnalyserNode | null = null;

/**
 * The sound-reactive sky's ear: an analyser listening to the output, after the equalizer. Asking for it builds the
 * Web Audio chain if it isn't there yet (as switching the equalizer on does).
 */
export function analyser(): AnalyserNode {
  if (isTauri()) {
    ensureNativeListener();
    return nativeAnalyser;
  }
  const c = graph();
  if (!analyserNode) {
    analyserNode = c.createAnalyser();
    analyserNode.fftSize = 1024;
    analyserNode.smoothingTimeConstant = 0.3;
    filters[filters.length - 1]!.connect(analyserNode);
  }
  if (c.state === "suspended" && decks.some((d) => !d.audio.paused)) void c.resume();
  return analyserNode;
}

/** Returns the latest backend-confirmed output device ID and name. */
export function getConfirmedOutput(): ConfirmedOutput {
  return { ...confirmedOutput };
}

/** Subscribes to confirmed output device changes from the native backend or local switches. */
export function subscribeOutput(listener: (output: ConfirmedOutput) => void): () => void {
  outputListeners.add(listener);
  return () => {
    outputListeners.delete(listener);
  };
}

/** Lists available audio output devices via the native backend on Tauri or Web MediaDevices elsewhere. */
export async function listOutputDevices(): Promise<AudioOutputDevice[]> {
  if (isTauri()) {
    if (isAndroid()) return [];
    const list = await call("audio:devices");
    return Array.isArray(list) ? list : [];
  }
  if (typeof navigator === "undefined" || !navigator.mediaDevices?.enumerateDevices) return [];
  const all = await navigator.mediaDevices.enumerateDevices();
  let unnamed = 0;
  return all
    .filter((d) => d.kind === "audiooutput" && d.deviceId !== "default" && d.deviceId !== "communications")
    .map((d) => ({
      id: d.deviceId,
      name: d.label || `Output ${++unnamed}`,
      isDefault: false,
    }));
}

/** Queries the native audio backend's live diagnostics snapshot (returns null outside Tauri or on failure). */
export async function getAudioDiagnostics(): Promise<AudioDiagnostics | null> {
  if (!isTauri()) return null;
  try {
    return await call("audio:diagnostics");
  } catch {
    return null;
  }
}

/** Audio output device ("" = the system default). Only memorizes the ID after the backend confirms it. */
export async function setOutput(id: string, opts?: { force?: boolean }) {
  // the default device needs no call: setSinkId starts Chromium's media device service (and its video capture
  // helper, ~60 MB) even for ""
  if (id === sinkId && !opts?.force) return;
  if (isTauri()) {
    await invokeRaw<void>("audio:command", { setOutputDevice: { deviceId: id || null } });
    sinkId = id;
    confirmedOutput = {
      id,
      activeName: confirmedOutput.id === id ? confirmedOutput.activeName : null,
    };
    notifyOutputListeners();
    // Desktop cancels Deck B when switching audio output devices, so re-arm native prefetch afterward.
    nativePrefetchSentId = 0;
    pendingNativeTransition = null;
    if (!nativePaused) maybeNativePrefetch();
    return;
  }
  await applySink(id);
  sinkId = id;
  confirmedOutput = { id, activeName: null };
  notifyOutputListeners();
}

async function applySink(id: string) {
  if (ctx && "setSinkId" in ctx) await (ctx as AudioContext & { setSinkId(id: string): Promise<void> }).setSinkId(id);
  else await Promise.all(decks.map((d) => d.audio.setSinkId(id)));
}

/** Resets internal native engine state between isolated unit tests. */
export function resetEngineForTest() {
  stopPositionCheck();
  cancelGainRetry();
  nativeOffEvent?.();
  nativeOffEvent = null;
  events = null;
  volume = 0.8;
  muted = false;
  crossfade = 0;
  sinkId = "";
  confirmedOutput = { id: "", activeName: null };
  outputListeners.clear();
  gainSeq = 0;
  desiredGain = { volume: 0.8, muted: false, seq: 0 };
  confirmedGain = null;
  gainRetryAttempt = 0;
  gainResyncBudget = 0;
  gainSendInFlight = false;
  nativeTrack = null;
  nativeStreamId = 0;
  nativeGen = 0;
  nativeTime = 0;
  nativeTimeAt = 0;
  nativeDuration = 0;
  nativePaused = true;
  nativePlaying = false;
  nativeLoadAutoplay = false;
  nativeTrackEnded = false;
  nativePrefetchSentId = 0;
  nativeEndedForGen = 0;
  nativeTransitionSeq = 0;
  pendingNativeTransition = null;
  prefetchGen++;
  prefetched = null;
  prefetchingId = 0;
  prefetchPromise = null;
}

// dev only: drive the engine from DevTools (window.__engine.seek(25))
if (import.meta.env?.DEV) (window as unknown as { __engine: unknown }).__engine = { seek, currentTime, decks };
