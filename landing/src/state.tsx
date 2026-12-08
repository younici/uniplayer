import { createContext, useContext, useEffect, useState, type ReactNode } from "react";
import { dicts, initialLang, type Dict, type Lang } from "./i18n";
import { detectOs, fetchRelease, isIntelMac, type Os, type Release } from "./release";

export type ReleaseState = { status: "loading" } | { status: "ready"; release: Release } | { status: "error" };

interface Site {
  lang: Lang;
  t: Dict;
  setLang(l: Lang): void;
  os: Os;
  intel: boolean;
  release: ReleaseState;
}

const SiteContext = createContext<Site | null>(null);

/** Language, the visitor's system and the latest release, shared by the hero, the download section and the final CTA. */
export function SiteProvider({ children }: { children: ReactNode }) {
  const [lang, setLangState] = useState<Lang>(initialLang);
  const [os] = useState<Os>(detectOs);
  const [intel, setIntel] = useState(false);
  const [release, setRelease] = useState<ReleaseState>({ status: "loading" });

  useEffect(() => {
    document.documentElement.lang = lang;
    const { seo } = dicts[lang];
    document.title = seo.title;
    const desc = document.querySelector('meta[name="description"]');
    if (desc) desc.setAttribute("content", seo.description);
  }, [lang]);

  useEffect(() => {
    if (os === "mac") void isIntelMac().then(setIntel);
    const ctrl = new AbortController();
    fetchRelease(ctrl.signal)
      .then((r) => setRelease({ status: "ready", release: r }))
      .catch((err: unknown) => {
        if (!ctrl.signal.aborted) {
          console.warn("release:", err);
          setRelease({ status: "error" });
        }
      });
    return () => ctrl.abort();
  }, [os]);

  const setLang = (l: Lang) => {
    try {
      localStorage.setItem("lang", l);
    } catch {
      /* storage unavailable */
    }
    setLangState(l);
  };

  return <SiteContext.Provider value={{ lang, t: dicts[lang], setLang, os, intel, release }}>{children}</SiteContext.Provider>;
}

export function useSite(): Site {
  const s = useContext(SiteContext);
  if (!s) throw new Error("useSite outside SiteProvider");
  return s;
}
