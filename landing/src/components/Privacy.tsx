import { ChatCircleDots, Cpu, LockKey, type Icon } from "@phosphor-icons/react";
import { useSite } from "../state";
import Reveal from "./Reveal";

const ICONS: Icon[] = [LockKey, ChatCircleDots, Cpu];

/** Factual breakdown of what stays on the user's computer and what touches the server. */
export default function Privacy() {
  const { t } = useSite();

  return (
    <section id="privacy" className="px-6 py-24">
      <div className="mx-auto max-w-6xl">
        <Reveal className="mx-auto mb-12 flex max-w-[680px] flex-col items-center gap-4 text-center">
          <p className="caption-3 text-accent">{t.privacy.eyebrow}</p>
          <h2 className="heading-2">{t.privacy.title}</h2>
        </Reveal>

        <div className="grid gap-4 md:grid-cols-3">
          {t.privacy.items.map((item, i) => {
            const ItemIcon = ICONS[i] ?? LockKey;
            return (
              <Reveal key={item.title} as="article" delay={i * 80} className="flex flex-col gap-4 rounded-2xl border border-line bg-surface p-6">
                <ItemIcon size={24} className="text-accent" aria-hidden />
                <h3 className="title-1">{item.title}</h3>
                <p className="body-6 text-muted">{item.body}</p>
              </Reveal>
            );
          })}
        </div>
      </div>
    </section>
  );
}
