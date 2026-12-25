import { isMac } from "@shared/platform";
import { tr as t } from "@/i18n";
import { useNav } from "@/state/nav";
import { player, usePlayer } from "@/state/player";
import { useUi } from "@/state/ui";
import { openLink } from "./links";
import { call } from "./sky";

/**
 * Shortcuts inside the window: Space plays / pauses (unless an interactive control has focus), ← / → jump 5 s,
 * Ctrl/Cmd+F goes to search, Ctrl/Cmd+L opens the SoundCloud link on the clipboard.
 * Typing in a field, a slider or the shortcut recorder keeps its keys.
 */
const typing = (el: Element | null) =>
  !!el && (el instanceof HTMLInputElement || el instanceof HTMLTextAreaElement || el instanceof HTMLSelectElement || (el as HTMLElement).isContentEditable || el.getAttribute("role") === "slider" || !!el.closest("[data-keys-own]"));

const INTERACTIVE = 'button, a[href], [role="button"], [role="switch"], [role="checkbox"], [role="radio"], [role="tab"], [role="menuitem"], summary';

function focusSearch() {
  // studio: the box in the title bar
  const top = document.querySelector<HTMLInputElement>("input[data-titlebar-search], [data-titlebar-search] input");
  if (top) {
    top.focus();
    top.select();
    return;
  }
  useNav.getState().open("search", { name: "search" });
  // the screen mounts on the next frames
  let tries = 0;
  const focus = () => {
    const box = document.querySelector<HTMLInputElement>('input[type="search"]');
    if (box) {
      box.focus();
      box.select();
    } else if (++tries < 10) requestAnimationFrame(focus);
  };
  requestAnimationFrame(focus);
}

async function openClipboardLink() {
  const text = (await call("clipboard:read").catch(() => "")).trim();
  if (!/^(https?:\/\/)?(www\.|m\.|on\.)?soundcloud\.(com|app\.goo\.gl)\//i.test(text)) {
    useUi.getState().showToast(t.noClipboardLink);
    return;
  }
  try {
    await openLink(text);
  } catch {
    useUi.getState().showToast(t.linkDidntOpen);
  }
}

export function initKeys() {
  window.addEventListener("keydown", (e) => {
    if (e.defaultPrevented || e.altKey) return;
    const mod = isMac() ? e.metaKey && !e.ctrlKey : e.ctrlKey && !e.metaKey;
    if (mod && !e.shiftKey && (e.code === "KeyF" || e.code === "KeyL")) {
      e.preventDefault();
      if (e.code === "KeyF") focusSearch();
      else void openClipboardLink();
      return;
    }
    if (e.ctrlKey || e.metaKey || e.shiftKey || typing(document.activeElement)) return;
    const hasTrack = usePlayer.getState().index >= 0;
    if (e.code === "Space") {
      // let focused buttons, links, tabs, switches and other controls activate normally on Space
      if (document.activeElement instanceof HTMLElement && document.activeElement.matches(INTERACTIVE)) return;
      e.preventDefault();
      if (!e.repeat && hasTrack) player.toggle();
    } else if ((e.code === "ArrowLeft" || e.code === "ArrowRight") && hasTrack) {
      e.preventDefault();
      player.seekBy(e.code === "ArrowLeft" ? -5 : 5);
    }
  });
}
