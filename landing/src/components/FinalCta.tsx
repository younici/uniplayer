import { ArrowUpRight } from "@phosphor-icons/react";
import { REPO_URL } from "../release";
import { useSite } from "../state";
import DownloadButton from "./DownloadButton";
import Reveal from "./Reveal";

/** Closing call to action matching the hero primary action, plus a link to the GitHub repository. */
export default function FinalCta() {
  const { t } = useSite();

  return (
    <section className="px-6 py-24">
      <Reveal className="mx-auto flex max-w-6xl flex-col items-center gap-6 rounded-2xl border border-line bg-surface px-6 py-16 text-center md:py-24">
        <div className="flex max-w-[680px] flex-col items-center gap-4">
          <h2 className="heading-2">{t.final.title}</h2>
          <p className="body-3 text-muted">{t.final.sub}</p>
        </div>
        <DownloadButton align="center" />
        <a
          href={REPO_URL}
          target="_blank"
          rel="noreferrer"
          className="inline-flex items-center gap-1 title-4 text-muted transition duration-300 ease-out-soft hover:text-ink"
        >
          {t.final.github}
          <ArrowUpRight size={16} aria-hidden />
        </a>
      </Reveal>
    </section>
  );
}
