import { useEffect, useRef } from "react";
import { useSite } from "../state";

/**
 * The big tagline: each word transitions from muted to full opacity one at a time in reading order as the section
 * moves through the viewport. Uses a single scroll listener throttled through requestAnimationFrame and removes it
 * once every word is lit. Under reduced motion, CSS shows every word at full opacity from the start.
 */
export default function Tagline() {
  const { t } = useSite();
  const ref = useRef<HTMLParagraphElement>(null);

  useEffect(() => {
    const el = ref.current;
    if (!el) return;
    const words = Array.from(el.querySelectorAll<HTMLElement>(".tagline-word"));
    words.forEach((w) => w.classList.remove("is-on"));
    let lit = 0;
    let frame = 0;
    const update = () => {
      frame = 0;
      const rect = el.getBoundingClientRect();
      const start = window.innerHeight * 0.85;
      const end = window.innerHeight * 0.35;
      const progress = Math.min(1, Math.max(0, (start - rect.top) / Math.max(1, start - end)));
      const target = Math.ceil(progress * words.length);
      while (lit < target && lit < words.length) words[lit++]!.classList.add("is-on");
      if (lit >= words.length) window.removeEventListener("scroll", onScroll);
    };
    const onScroll = () => {
      if (!frame) frame = requestAnimationFrame(update);
    };
    window.addEventListener("scroll", onScroll, { passive: true });
    update();
    return () => {
      window.removeEventListener("scroll", onScroll);
      if (frame) cancelAnimationFrame(frame);
    };
  }, [t]);

  return (
    <section aria-label={t.tagline} className="px-6 py-24">
      <p ref={ref} className="heading-2 mx-auto max-w-[680px] text-center" aria-hidden="true">
        {t.tagline.split(" ").map((w, i) => (
          <span key={`${w}-${i}`} className="tagline-word">
            {w}{" "}
          </span>
        ))}
      </p>
    </section>
  );
}
