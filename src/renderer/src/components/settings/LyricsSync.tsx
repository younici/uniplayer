import { Row, Section, Toggle } from "@/components/settings/Controls";
import { PaperButton } from "@/components/ui/Buttons";
import { useT } from "@/i18n";
import { useLyricsSync } from "@/lib/lyricsSync";
import { call } from "@/lib/sky";
import { useSettings } from "@/state/settings";

function isAndroidPlatform(): boolean {
  const p = (window as { sky?: { platform?: string } }).sky?.platform;
  return p === "android" || (typeof navigator !== "undefined" && /Android/i.test(navigator.userAgent));
}

/** Settings → AI voice-to-text: master toggle for local Whisper speech-to-text lyrics sync and model management. */
export default function LyricsSync() {
  const t = useT();
  const android = isAndroidPlatform();
  const on = useSettings((s) => s.prefs.autoSyncLyrics);
  const setPref = useSettings((s) => s.setPref);
  const status = useLyricsSync((s) => s.status);
  const accurate = useSettings((s) => s.prefs.accurateSync);
  const download = () => void call("lyricsSync:download").then((s) => useLyricsSync.setState({ status: s }));
  const remove = () => void call("lyricsSync:deleteModel").then((s) => useLyricsSync.setState({ status: s }));

  const turnOff = () => {
    setPref("autoSyncLyrics", false);
    if (accurate) setPref("accurateSync", false);
  };

  const state =
    status?.model === "downloading" ? (
      t.syncDownloading(Math.round(status.progress * 100))
    ) : status?.model === "ready" ? (
      t.syncReady
    ) : status?.model === "error" ? (
      <>
        {t.syncFailed(status.error)}{" "}
        <button type="button" className="text-text underline underline-offset-2" onClick={download}>
          {t.tryAgain}
        </button>
      </>
    ) : null;

  return (
    <Section title={t.aiLyricsTitle}>
      <p className="px-3 pb-1 text-sm text-muted">{android ? t.aiLyricsDesktopOnly : t.aiLyricsDesc}</p>
      <Row
        label={t.aiLyricsEnabled}
        hint={
          android ? (
            t.aiLyricsDesktopOnly
          ) : (
            <>
              {on ? t.autoSyncHint(status?.sizeMb ?? 77) : t.aiLyricsDisabledState}
              {on && state && <span className="mt-1 block text-text/80">{state}</span>}
            </>
          )
        }
      >
        <Toggle
          on={!android && on}
          disabled={android}
          label={t.aiLyricsEnabled}
          onChange={(v) => {
            if (android) return;
            if (v) {
              setPref("autoSyncLyrics", true);
              if (status?.model !== "ready") download();
            } else {
              turnOff();
            }
          }}
        />
      </Row>
      {!android && on && (
        <Row label={t.accurateSync} hint={t.accurateSyncHint}>
          <Toggle
            on={accurate}
            label={t.accurateSync}
            onChange={(v) => {
              setPref("accurateSync", v);
              // the settings reach main first: then the status (and the download) is of the model just chosen
              download();
            }}
          />
        </Row>
      )}
      {status?.model === "ready" && (
        <Row label={t.syncRemove} hint={on ? undefined : t.syncReady}>
          <PaperButton onClick={remove}>{t.syncRemove}</PaperButton>
        </Row>
      )}
    </Section>
  );
}
