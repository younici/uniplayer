import { AnimatePresence, motion } from "framer-motion";
import { useEffect, useRef, type ReactNode } from "react";
import { createPortal } from "react-dom";

const FOCUSABLE =
  'button:not(:disabled), [href], input:not(:disabled), select:not(:disabled), textarea:not(:disabled), [tabindex]:not([tabindex="-1"])';

function getFocusable(root: HTMLElement): HTMLElement[] {
  return Array.from(root.querySelectorAll<HTMLElement>(FOCUSABLE)).filter((el) => el.getClientRects().length > 0);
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
 * Shared Studio dialog portal with backdrop dismiss, Escape handling, focus trapping, and focus restoration.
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

  useEffect(() => {
    onCloseRef.current = onClose;
  }, [onClose]);

  useEffect(() => {
    if (!open) return;
    const panel = panelRef.current;
    const prev = document.activeElement instanceof HTMLElement ? document.activeElement : null;

    if (panel && !panel.contains(document.activeElement)) {
      const target = panel.querySelector<HTMLElement>("[autofocus], [data-autofocus]") ?? getFocusable(panel)[0] ?? panel;
      target.focus();
    }

    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        if (!dismissible) return;
        e.preventDefault();
        e.stopPropagation();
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
      window.removeEventListener("keydown", onKeyDown);
      if (prev && (!panel || !panel.contains(prev)) && prev.isConnected) {
        prev.focus();
      }
    };
  }, [open, dismissible]);

  return createPortal(
    <AnimatePresence>
      {open && (
        <motion.div
          className={`fixed inset-0 ${zClass} grid place-items-center bg-black/55 px-3 pt-[calc(12px+var(--sat,env(safe-area-inset-top,0px)))] pb-[calc(12px+var(--sab,env(safe-area-inset-bottom,0px)))] backdrop-blur-[2px]`}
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
            className={`s-pop max-h-[calc(100dvh-24px-var(--sat,env(safe-area-inset-top,0px))-var(--sab,env(safe-area-inset-bottom,0px)))] overflow-y-auto rounded-lg shadow-[0_24px_60px_rgba(0,0,0,0.55)] outline-none ${className}`}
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
