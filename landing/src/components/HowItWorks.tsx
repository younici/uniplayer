import { useSite } from "../state";
import Reveal from "./Reveal";

/** Three steps from download to playing your SoundCloud library. */
export default function HowItWorks() {
  const { t } = useSite();

  return (
    <section id="how" className="px-6 py-24">
      <div className="mx-auto max-w-6xl">
        <Reveal className="mx-auto mb-12 flex max-w-[680px] flex-col items-center gap-4 text-center">
          <p className="caption-3 text-accent">{t.how.eyebrow}</p>
          <h2 className="heading-2">{t.how.title}</h2>
        </Reveal>

        <ol className="grid gap-4 md:grid-cols-3">
          {t.how.steps.map((step, i) => (
            <Reveal key={step.title} as="li" delay={i * 80} className="flex flex-col gap-4 rounded-2xl border border-line bg-surface p-6">
              <span className="self-start rounded-lg bg-raised px-2 py-1 caption-3 text-accent">{`0${i + 1}`}</span>
              <h3 className="title-1">{step.title}</h3>
              <p className="body-6 text-muted">{step.body}</p>
            </Reveal>
          ))}
        </ol>
      </div>
    </section>
  );
}
