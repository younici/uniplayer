import { useEffect, useRef, useState } from "react";
import { CaretDown, Check, GithubLogo, Translate } from "@phosphor-icons/react";
import { LANGS } from "../i18n";
import { REPO_URL } from "../release";
import { useSite } from "../state";

const SECTIONS = ["features", "how", "download", "faq"] as const;

/** Which section is on screen now, for the nav's current item (IntersectionObserver, no scroll listener). */
function useActiveSection() {
  const [active, setActive] = useState<string | null>(null);
  useEffect(() => {
    const io = new IntersectionObserver(
      (entries) => {
        for (const e of entries) if (e.isIntersecting) setActive(e.target.id);
      },
      { rootMargin: "-45% 0px -50% 0px" },
    );
    SECTIONS.forEach((id) => {
      const el = document.getElementById(id);
      if (el) io.observe(el);
    });
    return () => io.disconnect();
  }, []);
  return active;
}

const linkCls = (on: boolean) =>
  `rounded-full px-3 py-2 title-4 transition duration-300 ease-out-soft ${on ? "bg-raised text-ink" : "text-muted hover:text-ink"}`;

/**
 * The floating bar: logo, section links with the current one marked, a dropdown language picker (UK / EN / RU), and
 * GitHub. On phones the section links move into a full height panel whose items rise in one after another.
 */
export default function Nav() {
  const { t, lang, setLang } = useSite();
  const active = useActiveSection();
  const [open, setOpen] = useState(false);
  const [langOpen, setLangOpen] = useState(false);
  const langRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    document.body.style.overflow = open ? "hidden" : "";
    if (!open && !langOpen) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        setOpen(false);
        setLangOpen(false);
      }
    };
    window.addEventListener("keydown", onKey);
    return () => {
      document.body.style.overflow = "";
      window.removeEventListener("keydown", onKey);
    };
  }, [open, langOpen]);

  useEffect(() => {
    if (!langOpen) return;
    const onDown = (e: PointerEvent) => {
      if (!langRef.current?.contains(e.target as Node)) setLangOpen(false);
    };
    window.addEventListener("pointerdown", onDown);
    return () => window.removeEventListener("pointerdown", onDown);
  }, [langOpen]);

  const currentLang = LANGS.find((l) => l.code === lang) ?? LANGS[0]!;

  return (
    <>
      <header className="fixed inset-x-0 top-4 z-50 flex justify-center px-4">
        <nav aria-label="Main" className="flex max-w-full items-center gap-1 rounded-full border border-line bg-black/70 p-1 backdrop-blur-xl">
          <a
            href="#top"
            className="flex shrink-0 items-center gap-2 rounded-full py-1 pr-3 pl-1 title-4 text-ink"
            onClick={() => {
              setOpen(false);
              setLangOpen(false);
            }}
          >
            <img src="/icon.png" alt="" width={32} height={32} className="size-8 rounded-lg" />
            UniPlayer
          </a>
          <div className="hidden items-center gap-1 md:flex">
            {SECTIONS.map((id) => (
              <a key={id} href={`#${id}`} className={linkCls(active === id)} aria-current={active === id ? "true" : undefined}>
                {t.nav[id]}
              </a>
            ))}
          </div>

          <div ref={langRef} className="relative">
            <button
              type="button"
              onClick={() => {
                setLangOpen((o) => !o);
                setOpen(false);
              }}
              aria-expanded={langOpen}
              aria-haspopup="menu"
              aria-label={t.nav.language}
              className="flex items-center gap-1.5 rounded-full px-3 py-2 title-4 text-muted transition duration-300 ease-out-soft hover:bg-raised hover:text-ink active:scale-[0.98]"
            >
              <Translate size={16} aria-hidden />
              <span>{currentLang.short}</span>
              <CaretDown size={14} aria-hidden className={`transition-transform duration-300 ease-out-soft ${langOpen ? "rotate-180" : ""}`} />
            </button>

            <div
              role="menu"
              aria-label={t.nav.language}
              aria-hidden={!langOpen}
              inert={!langOpen}
              className={`absolute top-full right-0 mt-2 min-w-[160px] rounded-2xl border border-line bg-surface p-1 transition duration-300 ease-out-soft ${langOpen ? "translate-y-0 opacity-100" : "pointer-events-none -translate-y-2 opacity-0"}`}
            >
              {LANGS.map((item) => {
                const selected = lang === item.code;
                return (
                  <button
                    key={item.code}
                    type="button"
                    role="menuitemradio"
                    aria-checked={selected}
                    lang={item.code}
                    onClick={() => {
                      setLang(item.code);
                      setLangOpen(false);
                    }}
                    className={`flex w-full items-center justify-between gap-3 rounded-xl px-3 py-2 text-left title-4 transition duration-300 ease-out-soft active:scale-[0.98] ${selected ? "bg-raised text-ink" : "text-muted hover:bg-raised hover:text-ink"}`}
                  >
                    <span>{item.label}</span>
                    {selected && <Check size={16} className="shrink-0 text-accent" aria-hidden />}
                  </button>
                );
              })}
            </div>
          </div>

          <a
            href={REPO_URL}
            target="_blank"
            rel="noreferrer"
            className="flex shrink-0 items-center gap-2 rounded-full bg-raised px-3 py-2 button-sm text-ink transition duration-300 ease-out-soft hover:bg-line-strong active:scale-[0.98]"
          >
            <GithubLogo size={16} weight="bold" aria-hidden />
            <span className="hidden sm:inline">{t.nav.github}</span>
            <span className="sr-only sm:hidden">{t.nav.github}</span>
          </a>
          <button
            type="button"
            className="relative flex size-10 shrink-0 items-center justify-center rounded-full text-ink transition duration-300 ease-out-soft hover:bg-raised md:hidden"
            aria-expanded={open}
            aria-controls="mobile-menu"
            aria-label={open ? t.nav.close : t.nav.menu}
            onClick={() => {
              setOpen((o) => !o);
              setLangOpen(false);
            }}
          >
            <span className={`absolute h-0.5 w-4 rounded-full bg-current transition duration-500 ease-out-soft ${open ? "rotate-45" : "-translate-y-1"}`} />
            <span className={`absolute h-0.5 w-4 rounded-full bg-current transition duration-500 ease-out-soft ${open ? "-rotate-45" : "translate-y-1"}`} />
          </button>
        </nav>
      </header>

      <div
        id="mobile-menu"
        className={`fixed inset-0 z-40 overflow-y-auto bg-black/90 backdrop-blur-2xl transition-opacity duration-500 ease-out-soft md:hidden ${open ? "opacity-100" : "pointer-events-none opacity-0"}`}
        aria-hidden={!open}
        inert={!open}
      >
        <div className="flex min-h-full flex-col gap-2 px-6 pt-24 pb-8">
          {SECTIONS.map((id, i) => (
            <a
              key={id}
              href={`#${id}`}
              className={`heading-5 py-3 text-left transition duration-500 ease-out-soft ${open ? "translate-y-0 opacity-100" : "translate-y-6 opacity-0"} ${active === id ? "text-ink" : "text-muted"}`}
              style={{ transitionDelay: open ? `${Math.min(i * 60, 400)}ms` : "0ms" }}
              onClick={() => setOpen(false)}
            >
              {t.nav[id]}
            </a>
          ))}
        </div>
      </div>
    </>
  );
}
