import { ArrowLeft } from "@phosphor-icons/react";
import { useSite } from "../state";
import { primaryBtn } from "./DownloadButton";

/** Branded 404 screen with a direct way back to the landing page. */
export default function NotFound() {
  const { t } = useSite();

  return (
    <main className="flex min-h-screen flex-col items-center justify-center gap-6 px-6 text-center">
      <img src="/icon.png" alt="UniPlayer" width={64} height={64} className="size-16 rounded-2xl" />
      <p className="caption-3 text-accent">{t.notFound.code}</p>
      <div className="flex max-w-[680px] flex-col items-center gap-3">
        <h1 className="heading-2">{t.notFound.title}</h1>
        <p className="body-3 text-muted">{t.notFound.body}</p>
      </div>
      <a href="/" className={primaryBtn}>
        <ArrowLeft size={18} weight="bold" aria-hidden />
        {t.notFound.back}
      </a>
    </main>
  );
}
