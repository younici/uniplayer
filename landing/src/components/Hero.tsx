import { Fragment } from "react";
import { useSite } from "../state";
import DownloadButton from "./DownloadButton";
import Reveal from "./Reveal";

/**
 * Above the fold: headline, subheadline, the one primary CTA for the visitor's system, a factual proof line from the
 * repository and GitHub API, and the hero screenshot.
 */
export default function Hero() {
  const { t, lang, release } = useSite();

  const proofItems = [
    t.proof.license,
    t.proof.platforms,
    ...(release.status === "ready"
      ? [
          release.release.version,
          ...(release.release.downloads > 0 ? [t.proof.downloads(release.release.downloads.toLocaleString(lang))] : []),
        ]
      : []),
  ];

  return (
    <section id="top" className="px-6 pt-24 pb-16 md:pt-24 md:pb-24">
      <div className="mx-auto flex max-w-[680px] flex-col items-center pt-8 text-center">
        <h1 className="heading-1 text-hero">
          {t.hero.title.map((line, i) => (
            <Fragment key={line}>
              {i > 0 && <br />}
              {line}
            </Fragment>
          ))}
        </h1>
        <p className="body-3 mt-6 max-w-[680px] text-muted">{t.hero.sub}</p>
        <div className="mt-8">
          <DownloadButton align="center" />
        </div>
        <p className="caption-4 mt-6 flex flex-wrap items-center justify-center gap-x-3 gap-y-1 text-muted">
          {proofItems.map((item, i) => (
            <Fragment key={item}>
              {i > 0 && <span aria-hidden>·</span>}
              <span>{item}</span>
            </Fragment>
          ))}
        </p>
      </div>

      <Reveal className="mx-auto mt-12 max-w-6xl">
        <div className="rounded-2xl border border-line bg-surface p-2">
          <img
            src="/shots/hero.jpg"
            alt={t.hero.shotAlt}
            width={1600}
            height={1032}
            fetchPriority="high"
            className="block h-auto w-full rounded-lg"
          />
        </div>
      </Reveal>
    </section>
  );
}
