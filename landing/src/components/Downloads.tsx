import { AndroidLogo, AppleLogo, ArrowUpRight, DownloadSimple, LinuxLogo, WindowsLogo, type Icon } from "@phosphor-icons/react";
import { RELEASES_URL, formatSize, type BuildId, type Os } from "../release";
import { useSite } from "../state";
import Reveal from "./Reveal";

const DESKTOP: { os: Exclude<Os, "ios" | "android" | "unknown">; icon: Icon; builds: BuildId[] }[] = [
  { os: "windows", icon: WindowsLogo, builds: ["win-setup", "win-portable"] },
  { os: "mac", icon: AppleLogo, builds: ["mac-arm", "mac-x64"] },
  { os: "linux", icon: LinuxLogo, builds: ["linux-appimage", "linux-deb"] },
];

const MOBILE_BUILDS: { id: Extract<BuildId, "ios-ipa" | "android-apk">; labelKey: "ios" | "android" }[] = [
  { id: "ios-ipa", labelKey: "ios" },
  { id: "android-apk", labelKey: "android" },
];

/**
 * Every build of the latest release by system, the visitor's own marked, plus the mobile versions (downloadable
 * directly when present in the release, or marked "Soon" otherwise). Rows render as skeletons while loading.
 */
export default function Downloads() {
  const { t, os, release } = useSite();
  const card = "flex flex-col gap-6 rounded-2xl border p-6";
  const row =
    "flex items-center justify-between gap-4 rounded-lg border border-line bg-raised px-4 py-3 transition duration-300 ease-out-soft";

  const hasAndroidBuild = release.status === "ready" && !!release.release.builds["android-apk"];
  const hasIosBuild = release.status === "ready" && !!release.release.builds["ios-ipa"];
  const hasMobileBuild = hasAndroidBuild || hasIosBuild;
  const isMobileOs = os === "ios" || os === "android";

  return (
    <section id="download" className="px-6 py-24">
      <div className="mx-auto max-w-6xl">
        <Reveal className="mx-auto mb-12 flex max-w-[680px] flex-col items-center gap-4 text-center">
          <p className="caption-3 text-accent">{t.download.eyebrow}</p>
          <h2 className="heading-2">{t.download.title}</h2>
          <p className="body-3 text-muted">{t.download.sub}</p>
        </Reveal>

        <div className="grid gap-4 md:grid-cols-2 lg:grid-cols-4">
          {DESKTOP.map(({ os: platform, icon: PlatformIcon, builds }, i) => {
            const mine = os === platform;
            const p = t.download.platforms[platform];
            return (
              <Reveal key={platform} delay={i * 80} className={`${card} ${mine ? "border-line-strong bg-raised" : "border-line bg-surface"}`}>
                <div className="flex items-start justify-between gap-4">
                  <PlatformIcon size={32} aria-hidden />
                  {mine && <span className="rounded-full border border-line-strong px-2 py-1 caption-4 text-accent">{t.download.yours}</span>}
                </div>
                <div className="flex flex-col gap-1">
                  <h3 className="title-1">{p.name}</h3>
                  <p className="body-6 text-muted">{p.note}</p>
                </div>
                <ul className="mt-auto flex flex-col gap-2">
                  {builds.map((id) => {
                    if (release.status === "loading") return <li key={id} className="h-12 animate-pulse rounded-lg bg-raised" aria-hidden />;
                    const b = release.status === "ready" ? release.release.builds[id] : undefined;
                    if (release.status === "error") {
                      return (
                        <li key={id}>
                          <a href={RELEASES_URL} target="_blank" rel="noreferrer" className={`${row} hover:border-line-strong hover:bg-line active:scale-[0.98]`}>
                            <span className="title-4">{t.download.builds[id]}</span>
                            <ArrowUpRight size={16} aria-hidden />
                          </a>
                        </li>
                      );
                    }
                    if (!b) {
                      return (
                        <li key={id} className={`${row} opacity-50`} aria-disabled="true">
                          <span className="title-4">{t.download.builds[id]}</span>
                          <span className="caption-5 text-muted">{t.download.missing}</span>
                        </li>
                      );
                    }
                    return (
                      <li key={id}>
                        <a href={b.url} className={`${row} hover:border-line-strong hover:bg-line active:scale-[0.98]`}>
                          <span className="flex min-w-0 flex-col">
                            <span className="title-4">{t.download.builds[id]}</span>
                            <span className="caption-5 text-muted">{formatSize(b.size)}</span>
                          </span>
                          <DownloadSimple size={20} className="shrink-0" aria-hidden />
                        </a>
                      </li>
                    );
                  })}
                </ul>
              </Reveal>
            );
          })}

          <Reveal delay={240} className={`${card} ${isMobileOs ? "border-line-strong bg-raised" : "border-line bg-surface"}`}>
            <div className="flex items-start justify-between gap-4">
              <div className="flex gap-2">
                <AppleLogo size={32} aria-hidden />
                <AndroidLogo size={32} aria-hidden />
              </div>
              {isMobileOs ? (
                <span className="rounded-full border border-line-strong px-2 py-1 caption-4 text-accent">{t.download.yours}</span>
              ) : (
                !hasMobileBuild && <span className="rounded-full border border-line-strong px-2 py-1 caption-4 text-muted">{t.download.soon}</span>
              )}
            </div>
            <div className="flex flex-col gap-1">
              <h3 className="title-1">{t.download.platforms.mobile.name}</h3>
              <p className="body-6 text-muted">
                {hasAndroidBuild && !hasIosBuild
                  ? t.download.platforms.mobile.noteAndroidReady
                  : t.download.platforms.mobile.note}
              </p>
            </div>
            <ul className="mt-auto flex flex-col gap-2">
              {MOBILE_BUILDS.map(({ id, labelKey }) => {
                if (release.status === "loading") return <li key={id} className="h-12 animate-pulse rounded-lg bg-raised" aria-hidden />;
                if (release.status === "error") {
                  return (
                    <li key={id}>
                      <a href={RELEASES_URL} target="_blank" rel="noreferrer" className={`${row} hover:border-line-strong hover:bg-line active:scale-[0.98]`}>
                        <span className="min-w-0 title-4">{t.download[labelKey]}</span>
                        <ArrowUpRight size={18} className="shrink-0" aria-hidden />
                      </a>
                    </li>
                  );
                }
                const b = release.release.builds[id];
                if (b) {
                  return (
                    <li key={id}>
                      <a href={b.url} className={`${row} hover:border-line-strong hover:bg-line active:scale-[0.98]`}>
                        <span className="flex min-w-0 flex-col">
                          <span className="title-4">{t.download.builds[id]}</span>
                          <span className="caption-5 text-muted">{formatSize(b.size)}</span>
                        </span>
                        <DownloadSimple size={20} className="shrink-0" aria-hidden />
                      </a>
                    </li>
                  );
                }
                return (
                  <li key={id} className={`${row} opacity-50`} aria-disabled="true">
                    <span className="min-w-0 title-4">{t.download[labelKey]}</span>
                    <span className="shrink-0 caption-5 text-muted">{t.download.soon}</span>
                  </li>
                );
              })}
            </ul>
          </Reveal>
        </div>

        <div className="mt-8 flex flex-col items-center gap-2 text-center">
          {release.status === "ready" && <p className="caption-5 text-muted">{release.release.version}</p>}
          <a
            href={RELEASES_URL}
            target="_blank"
            rel="noreferrer"
            className="inline-flex items-center gap-1 title-4 text-ink underline decoration-line-strong underline-offset-4 transition duration-300 ease-out-soft hover:decoration-ink"
          >
            {t.download.all}
            <ArrowUpRight size={16} aria-hidden />
          </a>
        </div>
      </div>
    </section>
  );
}
