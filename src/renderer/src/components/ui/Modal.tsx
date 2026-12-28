import { AnimatePresence, motion } from "framer-motion";
import { useEffect, useLayoutEffect, useRef, type ReactNode } from "react";
import { createPortal } from "react-dom";
import { registerBackHandler } from "@/lib/androidBack";

const FOCUSABLE =
  'button:not(:disabled), [href], input:not(:disabled), select:not(:disabled), textarea:not(:disabled), [tabindex]:not([tabindex="-1"])';

function getFocusable(root: HTMLElement): HTMLElement[] {
  return Array.from(root.querySelectorAll<HTMLElement>(FOCUSABLE)).filter((el) => el.getClientRects().length > 0);
}

interface ModalEntry {
  id: number;
  priority: number;
}

const openModals: ModalEntry[] = [];
let nextModalId = 0;

/** Extracts numeric z-index from a Tailwind z-index class so stacked modals order by visual layer. */
function modalPriority(zClass: string): number {
  const bracket = /z-\[(\d+)\]/.exec(zClass);
  if (bracket) return Number(bracket[1]);
  const plain = /\bz-(\d+)\b/.exec(zClass);
  if (plain) return Number(plain[1]);
  return 70;
}

function topModal(): ModalEntry | undefined {
  let best: ModalEntry | undefined;
  for (const m of openModals) {
    if (!best || m.priority > best.priority || (m.priority === best.priority && m.id > best.id)) {
      best = m;
    }
  }
  return best;
}

export interface ModalProps {
  open: boolean;
  onClose: () => void;
  label: string;
  /** Optional z-index class, defaults to "z-[70]" */
  zClass?: string;
  /** Panel width/layout classes, e.g. "w-[25rem] max-w-[92vw]" */
  className?: string;
  /** Allow closing via Escape and backdrop click (default true; false during blocking checks) */
  dismissible?: boolean;
  children: ReactNode;
}

/**
 * Shared Studio dialog portal with backdrop dismiss, LIFO Escape/Back handling, focus trapping, and focus restoration.
 * Respects reduced motion via the root `<MotionConfig reducedMotion="user">`.
 */
export function Modal({
  open,
  onClose,
  label,
  zClass = "z-[70]",
  className = "",
  dismissible = true,
  children,
}: ModalProps) {
  const panelRef = useRef<HTMLDivElement>(null);
  const onCloseRef = useRef(onClose);
  const priority = modalPriority(zClass);

  useEffect(() => {
    onCloseRef.current = onClose;
  }, [onClose]);

  useLayoutEffect(() => {
    if (!open) return;
    if (!dismissible) {
      // Blocking dialogs consume Android Back without closing anything underneath.
      return registerBackHandler(priority, () => true);
    }
    const unregister = registerBackHandler(priority, () => {
      unregister();
      onCloseRef.current();
      return true;
    });
    return unregister;
  }, [open, dismissible, priority]);

  useEffect(() => {
    if (!open) return;
    const entry: ModalEntry = { id: ++nextModalId, priority };
    openModals.push(entry);
    const panel = panelRef.current;
    const prev = document.activeElement instanceof HTMLElement ? document.activeElement : null;

    if (panel && !panel.contains(document.activeElement)) {
      const target = panel.querySelector<HTMLElement>("[autofocus], [data-autofocus]") ?? getFocusable(panel)[0] ?? panel;
      target.focus();
    }

    const onKeyDown = (e: KeyboardEvent) => {
      if (topModal()?.id !== entry.id) return;
      if (e.key === "Escape") {
        e.preventDefault();
        e.stopImmediatePropagation();
        if (!dismissible) return;
        const idx = openModals.indexOf(entry);
        if (idx >= 0) openModals.splice(idx, 1);
        onCloseRef.current();
        return;
      }
      if (e.key !== "Tab" || !panel) return;
      const items = getFocusable(panel);
      if (items.length === 0) {
        e.preventDefault();
        panel.focus();
        return;
      }
      const first = items[0];
      const last = items[items.length - 1];
      if (!first || !last) return;
      const active = document.activeElement;
      if (e.shiftKey) {
        if (active === first || !panel.contains(active)) {
          e.preventDefault();
          last.focus();
        }
      } else if (active === last || !panel.contains(active)) {
        e.preventDefault();
        first.focus();
      }
    };

    window.addEventListener("keydown", onKeyDown);
    return () => {
      const idx = openModals.indexOf(entry);
      if (idx >= 0) openModals.splice(idx, 1);
      window.removeEventListener("keydown", onKeyDown);
      if (prev && (!panel || !panel.contains(prev)) && prev.isConnected) {
        prev.focus();
      }
    };
  }, [open, dismissible, priority]);

  return createPortal(
    <AnimatePresence>
      {open && (
        <motion.div
          className={`modal-scrim fixed inset-0 ${zClass} grid place-items-center bg-black/55 backdrop-blur-[2px]`}
          initial={{ opacity: 0 }}
          animate={{ opacity: 1 }}
          exit={{ opacity: 0 }}
          transition={{ duration: 0.12, ease: "easeOut" }}
          onPointerDown={(e) => {
            if (dismissible && e.target === e.currentTarget) onClose();
          }}
        >
          <motion.div
            ref={panelRef}
            role="dialog"
            aria-modal="true"
            aria-label={label}
            tabIndex={-1}
            initial={{ opacity: 0, scale: 0.96 }}
            animate={{ opacity: 1, scale: 1 }}
            exit={{ opacity: 0, scale: 0.96 }}
            transition={{ duration: 0.12, ease: "easeOut" }}
            className={`s-pop overflow-y-auto rounded-lg shadow-[0_24px_60px_rgba(0,0,0,0.55)] outline-none ${className}`}
          >
            {children}
          </motion.div>
        </motion.div>
      )}
    </AnimatePresence>,
    document.body,
  );
}

export default Modal;
