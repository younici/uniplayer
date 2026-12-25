import { useQuery } from "@tanstack/react-query";
import { useState } from "react";
import { artwork, type Playlist } from "@shared/types";
import { useT } from "@/i18n";
import { addToPlaylist } from "@/lib/playlists";
import { call } from "@/lib/sky";
import { useUi } from "@/state/ui";
import NewPlaylist from "../playlists/NewPlaylist";
import Icon from "../ui/Icon";
import Modal from "../ui/Modal";

/** "Add to playlist": the user's own playlists in a centered Studio modal dialog. */
export default function PlaylistPicker() {
  const t = useT();
  const track = useUi((s) => s.picker);
  const close = useUi((s) => s.closePicker);
  const toast = useUi((s) => s.showToast);
  const [busy, setBusy] = useState<string | null>(null);
  const [making, setMaking] = useState(false);
  // opened for another track: the list again, not a half-typed new playlist
  const [shownFor, setShownFor] = useState(track?.id);
  if (shownFor !== track?.id) {
    setShownFor(track?.id);
    setMaking(false);
  }
  const q = useQuery({ queryKey: ["myPlaylists"], queryFn: () => call("data:myPlaylists"), enabled: !!track, staleTime: 60_000 });
  const lists = q.data ?? null;
  const failed = q.isError;

  const add = async (p: Playlist) => {
    if (!track) return;
    setBusy(p.id);
    try {
      await addToPlaylist(p.id, track.id);
      toast(t.addedTo(p.title));
      close();
    } catch {
      // a bot check on the way is offered by addToPlaylist itself; here it was turned down or failed
      toast(t.addFailed);
    } finally {
      setBusy(null);
    }
  };

  return (
    <Modal open={!!track} onClose={close} label={t.addToPlaylist} className="w-[22rem] max-w-[90vw] py-2">
      {track && (
        <>
          <div className="px-4 pb-2 pt-1">
            <div className="font-type text-xs text-muted">{t.addToPlaylist}</div>
            <div className="truncate text-sm text-text">{track.title}</div>
          </div>
          {making ? (
            <NewPlaylist
              className="px-4 pb-2"
              trackIds={[track.id]}
              onMade={(p) => {
                toast(t.addedTo(p.title));
                close();
              }}
            />
          ) : (
            <button
              type="button"
              onClick={() => setMaking(true)}
              className="flex w-full items-center gap-3 px-4 py-1.5 text-left text-sm text-text hover:bg-[var(--row-hover)] focus-visible:bg-[var(--row-hover)] focus-visible:outline-2 focus-visible:outline-[var(--accent)] focus-visible:outline-offset-[-2px]"
            >
              <span className="grid h-9 w-9 shrink-0 place-items-center rounded-sm border border-dashed border-white/20 text-muted">
                <Icon name="plus" size={16} />
              </span>
              <span className="min-w-0 flex-1 truncate">{t.newPlaylist}</span>
            </button>
          )}
          <div className="max-h-[50vh] overflow-y-auto">
            {failed && (
              <p role="status" className="px-4 py-3 text-sm text-muted">
                {t.playlistsFailed}
              </p>
            )}
            {!failed && !lists && (
              <p role="status" className="px-4 py-3 font-type text-sm text-muted">
                {t.loadingMore}
              </p>
            )}
            {lists?.length === 0 && (
              <p role="status" className="px-4 py-3 text-sm text-muted">
                {t.noOwnPlaylists}
              </p>
            )}
            {lists?.map((p) => (
              <button
                key={p.id}
                type="button"
                disabled={busy !== null}
                onClick={() => void add(p)}
                className="flex w-full items-center gap-3 px-4 py-1.5 text-left text-sm text-text hover:bg-[var(--row-hover)] focus-visible:bg-[var(--row-hover)] focus-visible:outline-2 focus-visible:outline-[var(--accent)] focus-visible:outline-offset-[-2px] disabled:opacity-60"
              >
                <span className="h-9 w-9 shrink-0 overflow-hidden rounded-sm bg-[var(--paper)]">
                  {p.artworkUrl && <img src={artwork(p.artworkUrl, "t67x67") ?? undefined} alt="" className="h-full w-full object-cover" />}
                </span>
                <span className="min-w-0 flex-1 truncate">{p.title}</span>
                {busy === p.id ? <span className="font-type text-xs text-muted">…</span> : <Icon name="plus" size={16} />}
              </button>
            ))}
          </div>
        </>
      )}
    </Modal>
  );
}
