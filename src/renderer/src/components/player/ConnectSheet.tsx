import { useState, type CSSProperties } from "react";
import { artwork, type ConnectCommand, type ConnectDevice } from "@shared/types";
import { useT } from "@/i18n";
import { duration } from "@/lib/format";
import { useRemotePosition, useRemoteSliders } from "@/lib/useConnectBar";
import { connectActions, useConnect } from "@/state/connect";
import { useNav } from "@/state/nav";
import { useUi } from "@/state/ui";
import { setViewValue } from "@/state/viewState";
import Icon from "../ui/Icon";
import Modal from "../ui/Modal";

/** Human-readable OS label for a device's platform badge. */
function formatPlatform(platform: string): string {
  const p = platform.toLowerCase();
  if (p.includes("darwin") || p.includes("mac")) return "macOS";
  if (p.includes("win")) return "Windows";
  if (p.includes("android")) return "Android";
  if (p.includes("ios")) return "iOS";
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
  const [busy, setBusy] = useState<number | null>(null);

  const close = () => setOpen(false);

  const onlineDevices = state.devices.filter((d) => d.online);
  const remoteActive = state.connected && state.activeDevice !== null && state.selfId !== null && state.activeDevice !== state.selfId;
  const remoteDevice = remoteActive ? (state.devices.find((d) => d.id === state.activeDevice) ?? null) : null;
  const remotePlayback = remoteActive ? state.playback : null;
  const remoteTrack = remotePlayback?.track ?? null;
  const remoteDurationS = remoteTrack ? remoteTrack.durationMs / 1000 : 0;
  const liveRemotePos = useRemotePosition(open ? remotePlayback : null, state.now, remoteDurationS);
  const sliders = useRemoteSliders(
    remoteActive,
    state.activeDevice ?? undefined,
    liveRemotePos,
    remotePlayback?.volume ?? 0.8,
    remotePlayback?.muted ?? false,
    () => toast(t.connectFailed),
  );

  const transferTo = async (device: ConnectDevice) => {
    if (device.id === state.activeDevice) {
      close();
      return;
    }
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

  const sendCommand = (cmd: ConnectCommand) => {
    const target = state.activeDevice ?? undefined;
    void connectActions.command(cmd, target).catch(() => toast(t.connectFailed));
  };

  const openSettings = () => {
    close();
    useUi.getState().closeFull();
    setViewValue(JSON.stringify({ name: "settings" }), "settings:tab", "account");
    useNav.getState().open("settings", { name: "settings" });
  };

  return (
    <Modal open={open} onClose={close} label={t.connectDevices} className="connect-sheet flex w-[25rem] max-w-[92vw] flex-col py-2">
      <div className="flex items-center justify-between px-4 pb-2 pt-1">
        <div className="flex items-center gap-2 font-type text-xs uppercase tracking-wider text-muted">
          <Icon name="device" size={14} className={remoteActive ? "text-[var(--accent)]" : ""} />
          <span>{t.connectDevices}</span>
        </div>
        <button
          type="button"
          onClick={close}
          aria-label={t.close}
          title={t.close}
          className="modal-close grid h-7 w-7 place-items-center rounded-md text-muted hover:bg-[var(--row-hover)] hover:text-text focus-visible:outline-2 focus-visible:outline-[var(--accent)] focus-visible:outline-offset-[-2px]"
        >
          <Icon name="close" size={15} />
        </button>
      </div>

      {!state.connected ? (
        <div className="px-4 pb-2 pt-1">
          <p className="text-[13px] leading-snug text-muted">{t.connectSignInHint}</p>
          <div className="mt-4 flex flex-wrap items-center justify-end gap-2">
            <button type="button" onClick={close} className="s-btn">
              {t.close}
            </button>
            <button type="button" onClick={openSettings} className="s-btn pri">
              <Icon name="settings" size={15} />
              {t.settings}
            </button>
          </div>
        </div>
      ) : (
        <>
          {remoteActive && remoteDevice && (
            <div className="mx-3 mb-2 rounded-md border border-[var(--accent)]/35 bg-[var(--accent)]/10 p-3">
              <div className="mb-2 flex items-center gap-2 text-[11px] font-medium uppercase tracking-wide text-[var(--accent)]">
                <span className={`inline-block h-2 w-2 rounded-full bg-[var(--accent)] ${remotePlayback?.playing ? "animate-pulse" : "opacity-60"}`} aria-hidden="true" />
                <span className="min-w-0 flex-1 truncate">{t.connectPlayingOn(remoteDevice.name)}</span>
              </div>
              <div className="connect-track flex items-center gap-2.5">
                <div className="h-10 w-10 shrink-0 overflow-hidden rounded-sm bg-[var(--paper)]">
                  {remoteTrack?.artworkUrl && <img src={artwork(remoteTrack.artworkUrl, "t300x300") ?? undefined} alt="" className="h-full w-full object-cover" draggable={false} />}
                </div>
                <div className="min-w-0 flex-1">
                  <div className="truncate text-sm font-semibold text-text">{remoteTrack ? remoteTrack.title : t.nothingPlaying}</div>
                  {remoteTrack && <div className="truncate text-xs text-muted">{remoteTrack.artist}</div>}
                </div>
                <div className="connect-controls flex shrink-0 items-center gap-0.5">
                  <button
                    type="button"
                    onClick={() => sendCommand({ op: "prev" })}
                    aria-label={t.previous}
                    title={t.previous}
                    className="grid h-8 w-8 place-items-center rounded-full text-muted hover:bg-[var(--row-hover)] hover:text-text focus-visible:outline-2 focus-visible:outline-[var(--accent)]"
                  >
                    <Icon name="prev" size={16} />
                  </button>
                  <button
                    type="button"
                    onClick={() => sendCommand({ op: "toggle" })}
                    disabled={!remoteTrack}
                    aria-label={remotePlayback?.playing ? t.pause : t.play}
                    title={remotePlayback?.playing ? t.pause : t.play}
                    className="s-pp h-8 w-8 disabled:opacity-50"
                  >
                    <Icon name={remotePlayback?.playing ? "pause" : "play"} size={15} />
                  </button>
                  <button
                    type="button"
                    onClick={() => sendCommand({ op: "next" })}
                    aria-label={t.next}
                    title={t.next}
                    className="grid h-8 w-8 place-items-center rounded-full text-muted hover:bg-[var(--row-hover)] hover:text-text focus-visible:outline-2 focus-visible:outline-[var(--accent)]"
                  >
                    <Icon name="next" size={16} />
                  </button>
                </div>
              </div>
              <div className="mt-2.5 flex items-center gap-2">
                <span className="w-8 shrink-0 text-right text-[10.5px] tabular-nums text-muted">{duration(sliders.pos * 1000)}</span>
                <input
                  type="range"
                  min={0}
                  max={Math.max(1, remoteDurationS)}
                  step={0.5}
                  value={Math.min(sliders.pos, Math.max(1, remoteDurationS))}
                  disabled={!remoteTrack}
                  aria-label={t.seek}
                  onChange={(e) => sliders.seek(Number(e.target.value))}
                  className="s-vol !w-auto flex-1"
                  style={{ "--fill": `${remoteDurationS > 0 ? Math.min(100, (sliders.pos / remoteDurationS) * 100) : 0}%` } as CSSProperties}
                />
                <span className="w-8 shrink-0 text-[10.5px] tabular-nums text-muted">{duration(remoteDurationS * 1000)}</span>
              </div>
              <div className="mt-2 flex items-center gap-2">
                <button
                  type="button"
                  onClick={sliders.toggleMute}
                  aria-label={sliders.muted ? t.unmute : t.mute}
                  title={sliders.muted ? t.unmute : t.mute}
                  className="grid h-7 w-7 shrink-0 place-items-center rounded-md text-muted hover:bg-[var(--row-hover)] hover:text-text"
                >
                  <Icon name={sliders.muted || sliders.volume === 0 ? "mute" : "volume"} size={15} />
                </button>
                <input
                  type="range"
                  min={0}
                  max={1}
                  step={0.01}
                  value={sliders.muted ? 0 : sliders.volume}
                  aria-label={t.volume}
                  onChange={(e) => sliders.setVolume(Number(e.target.value))}
                  onWheel={(e) => sliders.setVolume(sliders.volume + (e.deltaY < 0 ? 0.05 : -0.05))}
                  className="s-vol !w-auto flex-1"
                  style={{ "--fill": `${(sliders.muted ? 0 : sliders.volume) * 100}%` } as CSSProperties}
                />
              </div>
              {state.selfId !== null && (
                <button
                  type="button"
                  onClick={() => void transferHere()}
                  disabled={busy !== null}
                  className="s-btn pri mt-3 w-full"
                >
                  <Icon name="device" size={15} />
                  {t.connectTransferHere}
                </button>
              )}
            </div>
          )}

          <div className="connect-devices max-h-[44vh] overflow-y-auto px-1.5 pb-1">
            {onlineDevices.map((d) => {
              const isSelf = d.id === state.selfId;
              const isActive = d.id === state.activeDevice;
              const platform = formatPlatform(d.platform);
              let statusText = t.connectOnline;
              if (isActive) {
                statusText = isSelf ? t.connectPlayHere : t.connectPlayingOn(d.name);
              }
              return (
                <button
                  key={d.id}
                  type="button"
                  disabled={busy !== null}
                  onClick={() => void transferTo(d)}
                  className={`flex w-full items-center gap-3 rounded-md px-2.5 py-2.5 text-left transition-colors hover:bg-[var(--row-hover)] focus-visible:outline-2 focus-visible:outline-[var(--accent)] focus-visible:outline-offset-[-2px] disabled:opacity-60 ${isActive ? "bg-[var(--row-hover)]" : ""}`}
                >
                  <span className={`grid h-9 w-9 shrink-0 place-items-center rounded-md border ${isActive ? "border-[var(--accent)]/50 bg-[var(--accent)]/15 text-[var(--accent)]" : "border-white/10 bg-white/[0.04] text-muted"}`}>
                    <Icon name="device" size={18} />
                  </span>
                  <span className="min-w-0 flex-1">
                    <span className="flex items-center gap-1.5">
                      <span className={`truncate text-sm font-medium ${isActive ? "text-[var(--accent)]" : "text-text"}`}>
                        {d.name}
                        {isSelf ? ` (${t.connectThisDevice})` : ""}
                      </span>
                      {platform && <span className="shrink-0 rounded border border-white/15 bg-white/[0.06] px-1.5 py-px font-type text-[10px] text-muted">{platform}</span>}
                    </span>
                    <span className="mt-0.5 flex items-center gap-1.5 text-xs text-muted">
                      <span
                        className={`inline-block h-1.5 w-1.5 rounded-full ${isActive ? "bg-[var(--accent)]" : "bg-emerald-400/80"} ${isActive && state.playback?.playing ? "animate-pulse" : ""}`}
                        aria-hidden="true"
                      />
                      <span className={isActive ? "text-[var(--accent)]/90" : ""}>{statusText}</span>
                    </span>
                  </span>
                  {isActive && (
                    <span className="shrink-0 text-[var(--accent)]" aria-hidden="true">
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
    </Modal>
  );
}
