import { useState } from "react";
import { Plus } from "@phosphor-icons/react";
import { useSite } from "../state";
import Reveal from "./Reveal";

/** Objection handling in plain question and answer blocks. */
export default function Faq() {
  const { t } = useSite();
  const [openIndex, setOpenIndex] = useState<number | null>(0);

  return (
    <section id="faq" className="px-6 py-24">
      <div className="mx-auto max-w-3xl">
        <Reveal className="mx-auto mb-12 flex max-w-[680px] flex-col items-center gap-4 text-center">
          <p className="caption-3 text-accent">{t.faq.eyebrow}</p>
          <h2 className="heading-2">{t.faq.title}</h2>
        </Reveal>

        <div className="flex flex-col gap-3">
          {t.faq.items.map((item, i) => {
            const isOpen = openIndex === i;
            const panelId = `faq-panel-${i}`;
            return (
              <Reveal key={item.q} delay={i * 40} className="rounded-2xl border border-line bg-surface">
                <button
                  type="button"
                  aria-expanded={isOpen}
                  aria-controls={panelId}
                  onClick={() => setOpenIndex(isOpen ? null : i)}
                  className="flex w-full items-center justify-between gap-4 rounded-2xl p-6 text-left transition duration-300 ease-out-soft hover:bg-raised active:scale-[0.99]"
                >
                  <span className="title-2 text-ink">{item.q}</span>
                  <Plus
                    size={20}
                    aria-hidden
                    className={`shrink-0 text-muted transition-transform duration-300 ease-out-soft ${isOpen ? "rotate-45 text-ink" : ""}`}
                  />
                </button>
                {isOpen && (
                  <div id={panelId} className="px-6 pb-6">
                    <p className="body-3 break-words text-muted">{item.a}</p>
                  </div>
                )}
              </Reveal>
            );
          })}
        </div>
      </div>
    </section>
  );
}
