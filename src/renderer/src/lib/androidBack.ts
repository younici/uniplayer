import { isAndroid } from "@shared/platform";
import { useNav } from "@/state/nav";
import { useUi } from "@/state/ui";

export type BackHandler = () => boolean | void;

interface BackEntry {
  id: number;
  priority: number;
  onBack: BackHandler;
}

const handlers = new Map<number, BackEntry>();
let nextId = 0;
let syncFn: (() => void) | null = null;

/**
 * Registers a handler on the Android hardware/gesture Back stack.
 * Higher `priority` runs first; equal priorities run LIFO (most recently registered first).
 * Returning `false` falls through to lower handlers; returning `true` or `void` consumes Back.
 */
export function registerBackHandler(priority: number, onBack: BackHandler): () => void {
  const id = ++nextId;
  handlers.set(id, { id, priority, onBack });
  syncFn?.();
  return () => {
    if (handlers.delete(id)) {
      syncFn?.();
    }
  };
}

function dispatchBack(): boolean {
  const ordered = [...handlers.values()].sort((a, b) => b.priority - a.priority || b.id - a.id);
  for (const entry of ordered) {
    if (!handlers.has(entry.id)) continue;
    if (entry.onBack() !== false) return true;
  }
  if (useNav.getState().stack.length > 0) {
    useNav.getState().back();
    return true;
  }
  return false;
}

/**
 * Tauri's Android activity calls WebView.goBack() when a history entry exists.
 * Keep a single sentinel entry while a registered handler or page can handle Back and leave the root
 * untouched so Android can background the app normally.
 */
export function initAndroidBack() {
  if (!isAndroid()) return;
  let removing = false;
  let dispatching = false;
  const active = () => !!history.state?.uniplayerBack;
  const sync = () => {
    if (removing || dispatching) return;
    const needed = handlers.size > 0 || useNav.getState().stack.length > 0 || useUi.getState().fullOpen;
    if (needed && !active()) history.pushState({ uniplayerBack: true }, "");
    if (!needed && active()) {
      removing = true;
      history.back();
    }
  };
  syncFn = sync;
  window.addEventListener("popstate", () => {
    if (removing) {
      removing = false;
    } else if (!active()) {
      dispatching = true;
      try {
        dispatchBack();
      } finally {
        dispatching = false;
      }
    }
    sync();
  });
  useNav.subscribe(sync);
  useUi.subscribe(sync);
  sync();
}
