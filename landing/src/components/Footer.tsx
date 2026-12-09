import { RELEASES_URL, REPO_URL } from "../release";
import { useSite } from "../state";

/** Footer with full border, repository, release, license, terms, security, and privacy links. */
export default function Footer() {
  const { t } = useSite();
  const links = [
    { label: t.footer.source, href: REPO_URL, external: true },
    { label: t.footer.releases, href: RELEASES_URL, external: true },
    { label: t.footer.license, href: `${REPO_URL}/blob/main/LICENSE`, external: true },
    { label: t.footer.terms, href: `${REPO_URL}/blob/main/LICENSE`, external: true },
    { label: t.footer.security, href: `${REPO_URL}/blob/main/SECURITY.md`, external: true },
    { label: t.footer.privacy, href: "#privacy", external: false },
  ];

  return (
    <footer className="px-6 pt-8 pb-16">
      <div className="mx-auto flex max-w-6xl flex-col gap-6 rounded-2xl border border-line bg-surface p-6 md:p-8">
        <div className="flex flex-col justify-between gap-6 md:flex-row md:items-center">
          <a href="#top" className="flex items-center gap-2 self-start title-3 text-ink">
            <img src="/icon.png" alt="" width={24} height={24} className="size-6 rounded-md" />
            UniPlayer
          </a>
          <ul className="flex flex-wrap gap-x-6 gap-y-3">
            {links.map((link) => (
              <li key={link.label}>
                <a
                  href={link.href}
                  {...(link.external ? { target: "_blank", rel: "noreferrer" } : {})}
                  className="body-6 text-muted transition duration-300 ease-out-soft hover:text-ink"
                >
                  {link.label}
                </a>
              </li>
            ))}
          </ul>
        </div>
        <div className="flex flex-col gap-2 md:flex-row md:items-center md:justify-between">
          <p className="caption-5 text-muted">{t.footer.unofficial}</p>
          <p className="shrink-0 caption-5 text-muted">
            forked and modified by{" "}
            <a
              href="https://younici.com"
              target="_blank"
              rel="noreferrer"
              className="text-ink underline decoration-line-strong underline-offset-4 transition duration-300 ease-out-soft hover:decoration-ink"
            >
              younici
            </a>
          </p>
        </div>
      </div>
    </footer>
  );
}
