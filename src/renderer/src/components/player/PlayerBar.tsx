import { isLocalTrack, type Track } from "@shared/types";
import { useT } from "@/i18n";
import { toggleLike, useCanLike, useLiked } from "@/state/likes";
import { useSettings } from "@/state/settings";
import { useUi } from "@/state/ui";
import { IconButton } from "../ui/Buttons";

/** ♥ for the current track (signed in only); `white`: lit white instead of the accent (the full screen's colour choice). */
export function LikeButton({ track, white = false }: { track: Track; white?: boolean }) {
  const t = useT();
  const canLike = useCanLike();
  // files from this computer: only with likes kept here
  const local = useSettings((s) => s.prefs.localLikes);
  const liked = useLiked(track.id);
  if (!canLike || (isLocalTrack(track.id) && !local)) return null;
  return (
    <IconButton
      icon="heart"
      label={liked ? t.unlike : t.like}
      on={liked}
      filled={liked}
      aria-pressed={liked}
      onClick={() => void toggleLike(track)}
      {...(white && liked ? { style: { color: "#fff", filter: "drop-shadow(0 0 4px rgba(255, 255, 255, 0.45))" } } : {})}
    />
  );
}

/** "Add to playlist" for what plays, next to the ♥. */
export function AddToPlaylistButton({ track }: { track: Track }) {
  const t = useT();
  const openPicker = useUi((s) => s.openPicker);
  return <IconButton icon="playlistAdd" label={t.addToPlaylist} onClick={() => openPicker(track)} />;
}
