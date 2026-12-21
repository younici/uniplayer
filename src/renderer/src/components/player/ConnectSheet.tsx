import { AnimatePresence, motion } from "framer-motion";
import { useEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { artwork, type ConnectCommand, type ConnectDevice } from "@shared/types";
import { useT } from "@/i18n";
import { connectActions, useConnect } from "@/state/connect";
import { useNav } from "@/state/nav";
import { useUi } from "@/state/ui";
import Icon from "../ui/Icon";

/** Human-readable OS label for a device's platform badge. */
function formatPlatform(platform: string): string {
  const p = platform.toLowerCase();
  if (p.includes("win")) return "Windows";
  if (p.includes("darwin") || p.includes("mac")) return "macOS";
  if (p.includes("linux")) return "Linux";
  return platform ? platform.charAt(0).toUpperCase() + platform.slice(1) : "";
}

/**
 * Spotify Connect–style modal for viewing online devices on the same UniPlayer account,
 * transferring playback between them, and controlling playback on a remote device.
 */
export default function ConnectSheet() {
  const t = useT();
  const state = useConnect((s) => s.state);
  const open = useConnect((s) => s.open);
  const setOpen = useConnect((s) => s.setOpen);
  const toast = useUi((s) => s.showToast);
  const [busy, setBusy] = useState<number | "cmd" | null>(null);
  const ref = useRef<HTMLDivElement>(null);

  const close = () => setOpen(false);

  useEffect(() => {
    if (!open) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") setOpen(false);
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [open, setOpen]);

  const onlineDevices = state.devices.filter((d) => d.online);
  const remoteActive = state.connected && state.activeDevice !== null && state.selfId !== null && state.activeDevice !== state.selfId;
  const remoteDevice = remoteActive ? (state.devices.find((d) => d.id === state.activeDevice) ?? null) : null;
  const remotePlayback = remoteActive ? state.playback : null;
  const remoteTrack = remotePlayback?.track ?? null;

  const transferTo = async (device: ConnectDevice) => {
    if (busy !== null) return;
    setBusy(device.id);
    try {
      await connectActions.transferTo(device.id);
      toast(t.connectTransferred(device.name));
    } catch {
      toast(t.connectFailed);
    } finally {
      setBusy(null);
    }
  };

  const transferHere = async () => {
    if (busy !== null || state.selfId === null) return;
    const self = state.devices.find((d) => d.id === state.selfId);
    setBusy(state.selfId);
    try {
      await connectActions.transferTo(state.selfId);
      toast(t.connectTransferred(self?.name || t.connectThisDevice));
    } catch {
      toast(t.connectFailed);
    } finally {
      setBusy(null);
    }
  };

  const sendCommand = async (cmd: ConnectCommand) => {
    if (busy !== null) return;
    setBusy("cmd");
    try {
      await connectActions.command(cmd);
    } catch {
      toast(t.connectFailed);
    } finally {
      setBusy(null);
    }
  };

  const openSettings = () => {
    close();
    useNav.getState().open("settings", { name: "settings" });
  };

  return createPortal(
    <AnimatePresence>
      {open && (
        <motion.div
          className="fixed inset-0 z-[70] grid place-items-center bg-black/40"
          initial={{ opacity: 0 }}
          animate={{ opacity: 1 }}
          exit={{ opacity: 0, transition: { duration: 0.08 } }}
          onPointerDown={(e) => {
            if (!ref.current?.contains(e.target as Node)) close();
          }}
        >
          <div ref={ref} role="dialog" aria-label={t.connectDevices} className="float-card paper-fill sketch sketch-thin flex w-[25rem] max-w-[92vw] flex-col rounded-md py-2 shadow-[0_24px_60px_rgba(0,0,0,0.5)]">
            <div className="flex items-center justify-between px-4 pb-2 pt-1">
              <div className="flex items-center gap-2 font-type text-xs uppercase tracking-wider text-muted">
                <Icon name="device" size={14} className={remoteActive ? "text-glow" : ""} />
                <span>{t.connectDevices}</span>
              </div>
              <button type="button" onClick={close} aria-label={t.close} title={t.close} className="grid h-7 w-7 place-items-center rounded-md text-muted hover:bg-[var(--row-hover)] hover:text-text">
                <Icon name="close" size={15} />
              </button>
            </div>

            {!state.connected ? (
              <div className="px-4 pb-2 pt-1">
                <p className="text-[13px] leading-snug text-muted">{t.connectSignInHint}</p>
                <div className="mt-4 flex items-center justify-end gap-2">
                  <button type="button" onClick={close} className="rounded-md px-3 py-1.5 text-sm text-muted hover:text-text">
                    {t.close}
                  </button>
                  <button type="button" onClick={openSettings} className="marker-fill sketch sketch-thin flex items-center gap-1.5 rounded-md px-3.5 py-1.5 text-sm font-semibold">
                    <Icon name="settings" size={15} />
                    {t.settings}
                  </button>
                </div>
              </div>
            ) : (
              <>
                {remoteActive && remoteDevice && (
                  <div className="mx-3 mb-2 rounded-md border border-glow/35 bg-glow/10 p-3">
                    <div className="mb-2 flex items-center gap-2 text-[11px] font-medium uppercase tracking-wide text-glow">
                      <span className={`inline-block h-2 w-2 rounded-full bg-glow ${remotePlayback?.playing ? "animate-pulse" : "opacity-60"}`} aria-hidden="true" />
                      <span className="min-w-0 flex-1 truncate">{t.connectPlayingOn(remoteDevice.name)}</span>
                    </div>
                    <div className="flex items-center gap-2.5">
                      <div className="h-10 w-10 shrink-0 overflow-hidden rounded-sm bg-[var(--paper)]">
                        {remoteTrack?.artworkUrl && <img src={artwork(remoteTrack.artworkUrl, "t300x300") ?? undefined} alt="" className="h-full w-full object-cover" draggable={false} />}
                      </div>
                      <div className="min-w-0 flex-1">
                        <div className="truncate text-sm font-semibold text-text">{remoteTrack ? remoteTrack.title : t.nothingPlaying}</div>
                        {remoteTrack && <div className="truncate text-xs text-muted">{remoteTrack.artist}</div>}
                      </div>
                      <div className="flex shrink-0 items-center gap-0.5">
                        <button type="button" onClick={() => void sendCommand({ op: "prev" })} disabled={busy !== null} aria-label={t.previous} title={t.previous} className="grid h-8 w-8 place-items-center rounded-full text-muted hover:bg-[var(--row-hover)] hover:text-text disabled:opacity-50">
                          <Icon name="prev" size={16} />
                        </button>
                        <button
                          type="button"
                          onClick={() => void sendCommand({ op: "toggle" })}
                          disabled={busy !== null || !remoteTrack}
                          aria-label={remotePlayback?.playing ? t.pause : t.play}
                          title={remotePlayback?.playing ? t.pause : t.play}
                          className="sketch sketch-thin marker-fill grid h-8 w-8 place-items-center rounded-full disabled:opacity-50"
                        >
                          <Icon name={remotePlayback?.playing ? "pause" : "play"} size={15} />
                        </button>
                        <button type="button" onClick={() => void sendCommand({ op: "next" })} disabled={busy !== null} aria-label={t.next} title={t.next} className="grid h-8 w-8 place-items-center rounded-full text-muted hover:bg-[var(--row-hover)] hover:text-text disabled:opacity-50">
                          <Icon name="next" size={16} />
                        </button>
                      </div>
                    </div>
                    {state.selfId !== null && (
                      <button
                        type="button"
                        onClick={() => void transferHere()}
                        disabled={busy !== null}
                        className="marker-fill sketch sketch-thin mt-3 flex w-full items-center justify-center gap-1.5 rounded-md px-3 py-1.5 text-sm font-semibold disabled:opacity-50"
                      >
                        <Icon name="device" size={15} />
                        {t.connectTransferHere}
                      </button>
                    )}
                  </div>
                )}

                <div className="max-h-[44vh] overflow-y-auto px-1.5 pb-1">
                  {onlineDevices.map((d) => {
                    const isSelf = d.id === state.selfId;
                    const isActive = d.id === state.activeDevice;
                    const platform = formatPlatform(d.platform);
                    return (
                      <button
                        key={d.id}
                        type="button"
                        disabled={busy !== null}
                        onClick={() => void transferTo(d)}
                        className={`flex w-full items-center gap-3 rounded-md px-2.5 py-2.5 text-left outline-none transition-colors hover:bg-[var(--row-hover)] disabled:opacity-60 ${isActive ? "bg-[var(--row-hover)]" : ""}`}
                      >
                        <span className={`grid h-9 w-9 shrink-0 place-items-center rounded-md border ${isActive ? "border-glow/50 bg-glow/15 text-glow" : "border-white/10 bg-white/[0.04] text-muted"}`}>
                          <Icon name="device" size={18} />
                        </span>
                        <span className="min-w-0 flex-1">
                          <span className="flex items-center gap-1.5">
                            <span className={`truncate text-sm font-medium ${isActive ? "text-glow" : "text-text"}`}>
                              {d.name}
                              {isSelf ? ` (${t.connectThisDevice})` : ""}
                            </span>
                            {platform && <span className="shrink-0 rounded border border-white/15 bg-white/[0.06] px-1.5 py-px font-type text-[10px] text-muted">{platform}</span>}
                          </span>
                          <span className="mt-0.5 flex items-center gap-1.5 text-xs text-muted">
                            <span
                              className={`inline-block h-1.5 w-1.5 rounded-full ${isActive ? "bg-glow" : "bg-emerald-400/80"} ${isActive && state.playback?.playing ? "animate-pulse" : ""}`}
                              aria-hidden="true"
                            />
                            <span className={isActive ? "text-glow/90" : ""}>{isActive ? (isSelf ? t.connectPlayHere : t.connectPlayingOn(d.name)) : t.connectOnline}</span>
                          </span>
                        </span>
                        {isActive && (
                          <span className="shrink-0 text-glow" aria-hidden="true">
                            <Icon name="wave" size={16} />
                          </span>
                        )}
                      </button>
                    );
                  })}
                </div>

                {onlineDevices.length <= 1 && <p className="px-4 pb-2 pt-1 text-[12.5px] leading-snug text-muted">{t.connectNoOtherDevices}</p>}
              </>
            )}
          </div>
        </motion.div>
      )}
    </AnimatePresence>,
    document.body,
  );
}
