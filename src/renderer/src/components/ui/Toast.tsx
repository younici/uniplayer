import { AnimatePresence, motion } from "framer-motion";
import { useUi } from "@/state/ui";

/** A short Studio status message above the player ("Link copied"), optionally with an action button (e.g. Undo). */
export default function Toast() {
  const toast = useUi((s) => s.toast);
  const dismiss = useUi((s) => s.dismissToast);
  return (
    <div
      role="status"
      aria-live="polite"
      aria-atomic="true"
      className="pointer-events-none fixed bottom-[96px] left-1/2 z-[90] max-w-[calc(100vw-24px)] -translate-x-1/2 max-md:bottom-[calc(134px+var(--sab,env(safe-area-inset-bottom,0px)))]"
    >
      <AnimatePresence>
        {toast && (
          <motion.div
            key={toast.id}
            initial={{ opacity: 0, y: 8, scale: 0.98 }}
            animate={{ opacity: 1, y: 0, scale: 1 }}
            exit={{ opacity: 0, y: 6, scale: 0.98 }}
            transition={{ duration: 0.14, ease: "easeOut" }}
            className="s-pop pointer-events-auto flex items-center gap-3 rounded-lg px-4 py-2 text-[13px] font-medium text-text shadow-[0_14px_36px_rgba(0,0,0,0.5)]"
          >
            <span>{toast.text}</span>
            {toast.action && (
              <button
                type="button"
                onClick={() => {
                  const fn = toast.action?.onClick;
                  dismiss();
                  fn?.();
                }}
                className="pointer-events-auto rounded px-2 py-0.5 text-[12px] font-semibold text-[var(--accent)] transition-colors hover:bg-[var(--s-hover)]"
              >
                {toast.action.label}
              </button>
            )}
          </motion.div>
        )}
      </AnimatePresence>
    </div>
  );
}
