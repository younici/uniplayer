import { CloudCheck, Playlist, SlidersHorizontal, Waveform, type Icon } from "@phosphor-icons/react";
import { useSite } from "../state";
import Reveal from "./Reveal";

const SHOTS = ["/shots/fullscreen.jpg", "/shots/rooms.jpg", "/shots/appearance.jpg"] as const;
const SMALL_ICONS: Icon[] = [CloudCheck, Playlist, Waveform, SlidersHorizontal];

/** Three flagship features paired with real app screenshots, followed by four compact capability cards. */
export default function Features() {
  const { t } = useSite();

  return (
    <section id="features" className="px-6 py-24">
      <div className="mx-auto max-w-6xl">
        <Reveal className="mx-auto mb-16 flex max-w-[680px] flex-col items-center gap-4 text-center">
          <p className="caption-3 text-accent">{t.features.eyebrow}</p>
          <h2 className="heading-2">{t.features.title}</h2>
        </Reveal>

        <div className="flex flex-col gap-16">
          {t.features.items.map((item, i) => {
            const reverse = i % 2 === 1;
            return (
              <Reveal key={item.title} as="article" className="grid items-center gap-8 lg:grid-cols-12">
                <div className={`flex flex-col gap-4 lg:col-span-5 ${reverse ? "lg:order-2" : ""}`}>
                  <h3 className="heading-3">{item.title}</h3>
                  <p className="body-3 text-muted">{item.body}</p>
                  {"note" in item && item.note && <p className="caption-4 text-muted">{item.note}</p>}
                </div>
                <div className={`lg:col-span-7 ${reverse ? "lg:order-1" : ""}`}>
                  <div className="rounded-2xl border border-line bg-surface p-2">
                    <img
                      src={SHOTS[i]}
                      alt={item.alt}
                      width={1600}
                      height={1032}
                      loading="lazy"
                      className="block h-auto w-full rounded-lg"
                    />
                  </div>
                </div>
              </Reveal>
            );
          })}
        </div>

        <div className="mt-16 grid gap-4 sm:grid-cols-2 lg:grid-cols-4">
          {t.features.small.map((card, i) => {
            const CardIcon = SMALL_ICONS[i] ?? Waveform;
            return (
              <Reveal key={card.title} as="article" delay={i * 60} className="flex flex-col gap-3 rounded-2xl border border-line bg-surface p-6">
                <CardIcon size={24} className="text-accent" aria-hidden />
                <h3 className="title-2">{card.title}</h3>
                <p className="body-6 text-muted">{card.body}</p>
              </Reveal>
            );
          })}
        </div>
      </div>
    </section>
  );
}
