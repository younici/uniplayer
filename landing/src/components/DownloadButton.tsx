import { DownloadSimple, GithubLogo } from "@phosphor-icons/react";
import { RELEASES_URL, formatSize, primaryBuild } from "../release";
import { useSite } from "../state";

const OS_NAME = { windows: "Windows", mac: "macOS", linux: "Linux", ios: "iPhone", android: "Android" } as const;

export const primaryBtn =
  "inline-flex max-w-full items-center justify-center gap-2 rounded-xl bg-white px-3 py-2 button-md text-black transition duration-300 ease-out-soft hover:bg-[#dcdce0] hover:-translate-y-0.5 active:translate-y-0 active:scale-[0.98]";

/**
 * The page's one primary action: the build for the visitor's system from the latest release. Phones and unknown
 * systems are sent to the download section; a failed GitHub request falls back to the releases page with the reason.
 */
export default function DownloadButton({ align = "start" }: { align?: "start" | "center" }) {
  const { t, os, intel, release } = useSite();
  const wrap = `flex flex-col gap-3 ${align === "center" ? "items-center text-center" : "items-start"}`;

  if (release.status === "loading") {
    return (
      <div className={wrap} aria-busy="true" aria-label={t.download.loading}>
        <div className="h-10 w-56 animate-pulse rounded-xl bg-raised sm:w-64" />
        <div className="h-4 w-48 animate-pulse rounded-full bg-surface" />
      </div>
    );
  }

  if (release.status === "error") {
    return (
      <div className={wrap}>
        <a className={primaryBtn} href={RELEASES_URL} target="_blank" rel="noreferrer">
          <GithubLogo size={20} weight="bold" aria-hidden />
          {t.cta.fromGithub}
        </a>
        <p className="caption-5 max-w-sm text-muted" role="status">
          {t.cta.failed}
        </p>
      </div>
    );
  }

  const id = primaryBuild(os, intel);
  const build = id ? release.release.builds[id] : undefined;
  if (!id || !build || os === "unknown") {
    return (
      <div className={wrap}>
        <a className={primaryBtn} href="#download">
          <DownloadSimple size={20} weight="bold" aria-hidden />
          {t.cta.desktop}
        </a>
        <p className="caption-5 text-muted">{os === "ios" || os === "android" ? t.cta.mobileSoon : release.release.version}</p>
      </div>
    );
  }

  return (
    <div className={wrap}>
      <a className={primaryBtn} href={build.url}>
        <DownloadSimple size={20} weight="bold" aria-hidden />
        {t.cta.downloadFor(OS_NAME[os])}
      </a>
      <p className="caption-5 text-muted">
        {t.cta.meta(release.release.version, formatSize(build.size), t.download.builds[id])}
        {" · "}
        <a href="#download" className="text-ink underline decoration-line-strong underline-offset-4 transition duration-300 ease-out-soft hover:decoration-ink">
          {t.hero.other}
        </a>
      </p>
    </div>
  );
}
