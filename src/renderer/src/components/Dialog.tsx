import { useState, type FormEvent } from "react";
import { useT } from "@/i18n";
import { answer, useDialog } from "@/state/dialog";
import Modal from "./ui/Modal";

/** The app's own confirm / prompt (state/dialog): a Studio modal over a dimmed window. Esc or a click outside cancels. */
export default function Dialog() {
  const t = useT();
  const pending = useDialog((s) => s.pending);
  const [text, setText] = useState("");
  // a new question: an empty field
  const [shown, setShown] = useState(pending);
  if (shown !== pending) {
    setShown(pending);
    setText("");
  }

  const submit = (e: FormEvent) => {
    e.preventDefault();
    if (!pending) return;
    answer(pending.input ? text.trim() : "yes");
  };

  return (
    <Modal
      open={!!pending}
      onClose={() => answer(null)}
      label={pending?.message || pending?.confirm || t.cancel}
      zClass="z-[80]"
      className="w-[24rem] max-w-[92vw] p-5"
    >
      {pending && (
        <form onSubmit={submit}>
          <p className="text-[14px] leading-relaxed text-text">{pending.message}</p>
          {pending.input && (
            <label className="mt-3 flex rounded-[var(--r2)] border border-[var(--s-line)] bg-white/[0.04] focus-within:border-[var(--accent)]">
              <input
                autoFocus
                value={text}
                maxLength={pending.input.maxLength}
                onChange={(e) => setText(e.target.value)}
                placeholder={pending.input.placeholder}
                aria-label={pending.input.placeholder}
                className="min-w-0 flex-1 bg-transparent px-3 py-2 text-sm text-text outline-none placeholder:text-muted/70"
              />
            </label>
          )}
          <div className="mt-5 flex flex-wrap justify-end gap-2">
            <button type="button" onClick={() => answer(null)} className="s-btn">
              {t.cancel}
            </button>
            <button
              type="submit"
              autoFocus={!pending.input}
              disabled={!!pending.input && !text.trim()}
              className={`s-btn ${pending.danger ? "danger" : "pri"} disabled:opacity-50`}
            >
              {pending.confirm}
            </button>
          </div>
        </form>
      )}
    </Modal>
  );
}
