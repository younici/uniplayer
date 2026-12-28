import type { EventMap, InvokeChannel, InvokeMap, Result } from "@shared/ipc";
import { isAndroid, isTauri } from "@shared/platform";
import type { ErrorCode } from "@shared/types";

interface TauriInternals {
  convertFileSrc?(path: string, protocol?: string): string;
  invoke<T = unknown>(cmd: string, args?: Record<string, unknown>): Promise<T>;
  transformCallback?<T = unknown>(callback: (response: T) => void, once?: boolean): number;
  unregisterCallback?(id: number): void;
}

interface TauriEventEnvelope<T> {
  event: string;
  id: number;
  payload: T;
}

interface SkyEventPayload {
  channel: string;
  payload: unknown;
}

function getTauriInternals(): TauriInternals | null {
  if (!isTauri()) return null;
  const candidate = (window as unknown as { __TAURI_INTERNALS__?: TauriInternals }).__TAURI_INTERNALS__;
  return candidate && typeof candidate.invoke === "function" ? candidate : null;
}

/** Let the platform choose the correct scoped asset URL for this WebView. */
export function localAssetUrl(path: string): string | undefined {
  return getTauriInternals()?.convertFileSrc?.(path, "asset");
}

function getElectronSky() {
  return typeof window !== "undefined" && typeof window.sky?.invoke === "function" ? window.sky : null;
}

function isResultEnvelope<T>(value: unknown): value is Result<T> {
  return typeof value === "object" && value !== null && "ok" in value && typeof (value as { ok?: unknown }).ok === "boolean";
}

function unwrapResult<T>(value: unknown): T {
  if (isResultEnvelope<T>(value)) {
    if (value.ok) return value.data;
    throw new SkyError(value.error.code, value.error.message);
  }
  return value as T;
}

function toSkyError(err: unknown): SkyError {
  if (err instanceof SkyError) return err;
  if (typeof err === "object" && err !== null && "code" in err && "message" in err) {
    const code = String((err as { code: unknown }).code) as ErrorCode;
    const message = String((err as { message: unknown }).message);
    return new SkyError(code, message);
  }
  return new SkyError("unknown", err instanceof Error ? err.message : String(err));
}

function listenTauriEvent<T>(eventName: string, listener: (payload: T) => void): () => void {
  const tauri = getTauriInternals();
  if (!tauri || typeof tauri.transformCallback !== "function") return () => undefined;

  let disposed = false;
  let eventId: number | null = null;
  const callbackId = tauri.transformCallback<TauriEventEnvelope<T>>((msg) => {
    if (disposed) return;
    listener(msg.payload);
  });

  void tauri
    .invoke<number>("plugin:event|listen", {
      event: eventName,
      target: { kind: "Any" },
      handler: callbackId,
    })
    .then((id) => {
      if (disposed) {
        void tauri.invoke("plugin:event|unlisten", { event: eventName, eventId: id }).catch(() => undefined);
        tauri.unregisterCallback?.(callbackId);
        return;
      }
      eventId = id;
    })
    .catch(() => {
      tauri.unregisterCallback?.(callbackId);
    });

  return () => {
    if (disposed) return;
    disposed = true;
    if (eventId !== null) {
      const id = eventId;
      eventId = null;
      void tauri.invoke("plugin:event|unlisten", { event: eventName, eventId: id }).catch(() => undefined);
    }
    tauri.unregisterCallback?.(callbackId);
  };
}

/** A failure from main, with the code the UI turns into a readable message. */
export class SkyError extends Error {
  constructor(
    readonly code: ErrorCode,
    message: string,
  ) {
    super(message);
    this.name = "SkyError";
  }
}

/**
 * Recursively converts binary views (`Uint8Array`, `Float32Array`, `ArrayBuffer`, etc.) into
 * plain JSON number arrays so `serde_json` receives `[...]` instead of `{"0": ...}`.
 */
function serializeTauriArg(val: unknown): unknown {
  if (val instanceof ArrayBuffer) {
    return Array.from(new Uint8Array(val));
  }
  if (ArrayBuffer.isView(val)) {
    if (
      val instanceof Uint8Array ||
      val instanceof Int8Array ||
      val instanceof Uint8ClampedArray ||
      val instanceof Int16Array ||
      val instanceof Uint16Array ||
      val instanceof Int32Array ||
      val instanceof Uint32Array ||
      val instanceof Float32Array ||
      val instanceof Float64Array
    ) {
      return Array.from(val);
    }
    return Array.from(new Uint8Array(val.buffer, val.byteOffset, val.byteLength));
  }
  if (Array.isArray(val)) {
    return val.map(serializeTauriArg);
  }
  if (val !== null && typeof val === "object") {
    const proto = Object.getPrototypeOf(val);
    if (proto === Object.prototype || proto === null) {
      const out: Record<string, unknown> = {};
      for (const [k, v] of Object.entries(val)) {
        out[k] = serializeTauriArg(v);
      }
      return out;
    }
  }
  return val;
}

let androidAudioForwarderStarted = false;

/**
 * Registers a one-time Android Media3 plugin event forwarder so events emitted by
 * `UniPlayerMediaPlugin` flow back into Rust via `android_audio_event`.
 */
function ensureAndroidAudioForwarder() {
  if (androidAudioForwarderStarted || !isAndroid() || !isTauri()) return;
  const tauri = getTauriInternals();
  if (!tauri) return;
  androidAudioForwarderStarted = true;
  let seenPrefixed = false;
  const forward = (payload: unknown) => {
    const event =
      payload && typeof payload === "object" && "event" in payload
        ? (payload as { event: unknown }).event
        : payload;
    if (event === undefined || event === null) return;
    void tauri.invoke("android_audio_event", { event }).catch(() => undefined);
  };
  listenTauriEvent<unknown>("plugin:uniplayer-media|audioEvent", (payload) => {
    seenPrefixed = true;
    forward(payload);
  });
  listenTauriEvent<unknown>("audioEvent", (payload) => {
    if (!seenPrefixed) forward(payload);
  });
}

if (typeof window !== "undefined" && isAndroid() && isTauri()) {
  ensureAndroidAudioForwarder();
}

/** Calls main (Electron IPC or Tauri v2 `sky_invoke`); resolves with the data or throws SkyError. */
export async function call<K extends InvokeChannel>(channel: K, ...args: Parameters<InvokeMap[K]>): Promise<ReturnType<InvokeMap[K]>> {
  const electronSky = getElectronSky();
  if (electronSky) {
    const res = await electronSky.invoke(channel, ...args);
    if (res.ok) return res.data;
    throw new SkyError(res.error.code, res.error.message);
  }
  const tauri = getTauriInternals();
  if (tauri) {
    ensureAndroidAudioForwarder();
    try {
      const res = await tauri.invoke<unknown>("sky_invoke", { channel, args: args.map(serializeTauriArg) });
      return unwrapResult<ReturnType<InvokeMap[K]>>(res);
    } catch (err) {
      throw toSkyError(err);
    }
  }
  throw new SkyError("unknown", `Bridge unavailable for ${channel}`);
}

/**
 * Invokes an untyped or Rust-only IPC channel (such as `"audio:command"`,
 * `"update:installNow"`, or `"app:capabilities"`) without loosening `InvokeMap`.
 */
export async function invokeRaw<T>(channel: string, ...args: unknown[]): Promise<T> {
  const electronSky = getElectronSky();
  if (electronSky) {
    const invoke = electronSky.invoke as unknown as (ch: string, ...rest: unknown[]) => Promise<Result<T>>;
    const res = await invoke(channel, ...args);
    if (res.ok) return res.data;
    throw new SkyError(res.error.code, res.error.message);
  }
  const tauri = getTauriInternals();
  if (tauri) {
    ensureAndroidAudioForwarder();
    try {
      const res = await tauri.invoke<unknown>("sky_invoke", { channel, args: args.map(serializeTauriArg) });
      return unwrapResult<T>(res);
    } catch (err) {
      throw toSkyError(err);
    }
  }
  throw new SkyError("unknown", `Bridge unavailable for ${channel}`);
}

/** Subscribes to a typed backend event channel on Electron or Tauri v2 (`sky_event`). */
export function on<K extends keyof EventMap>(channel: K, listener: (payload: EventMap[K]) => void): () => void {
  const electronSky = getElectronSky();
  if (electronSky) {
    return electronSky.on(channel, listener);
  }
  if (isTauri()) {
    return listenTauriEvent<SkyEventPayload>("sky_event", (evt) => {
      if (evt && evt.channel === channel) {
        listener(evt.payload as EventMap[K]);
      }
    });
  }
  return () => undefined;
}

/**
 * Subscribes to a raw Tauri event name (such as `"audio:event"`).
 * For `"audio:event"`, listens to both the direct event and `"sky_event"` envelopes
 * with a direct-event latch so both emission styles work without duplicates.
 */
export function onRaw<T = unknown>(eventName: string, listener: (payload: T) => void): () => void {
  if (!isTauri()) return () => undefined;
  ensureAndroidAudioForwarder();
  if (eventName !== "audio:event") {
    return listenTauriEvent<T>(eventName, listener);
  }
  let seenDirect = false;
  const offDirect = listenTauriEvent<T>(eventName, (payload) => {
    seenDirect = true;
    listener(payload);
  });
  const offWrapped = listenTauriEvent<SkyEventPayload>("sky_event", (evt) => {
    if (!seenDirect && evt && evt.channel === eventName) {
      listener(evt.payload as T);
    }
  });
  return () => {
    offDirect();
    offWrapped();
  };
}

export const errorCode = (err: unknown): ErrorCode => (err instanceof SkyError ? err.code : "unknown");
