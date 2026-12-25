import { useState } from "react";
import { useT } from "@/i18n";
import { call } from "@/lib/sky";
import { closeCheck, useCheck } from "@/state/check";
import { useUi } from "@/state/ui";
import { MarkerButton, PaperButton } from "./ui/Buttons";
import Modal from "./ui/Modal";

/**
 * SoundCloud's bot protection stopped an action. Two ways on: do it on soundcloud.com in a window of the app (the
 * site runs its own check, a captcha if it wants one; after that the app's actions usually go through again for a
 * while), or in the browser. After the window closes the action is tried again.
 */
export default function CheckDialog() {
  const t = useT();
  const pending = useCheck((s) => s.pending);
  const toast = useUi((s) => s.showToast);
  const [state, setState] = useState<"ask" | "waiting" | "failed">("ask");

  const close = () => {
    closeCheck();
    setState("ask");
  };

  const inApp = async () => {
    if (!pending) return;
    setState("waiting");
    try {
      await call("auth:check", pending.url);
      if (await pending.retry()) {
        toast(t.checkDone);
        close();
      } else setState("failed");
    } catch {
      setState("failed");
    }
  };

  const inBrowser = () => {
    if (pending) void call("shell:open", pending.url);
    close();
  };

  return (
    <Modal
      open={!!pending}
      onClose={close}
      dismissible={state !== "waiting"}
      label={pending?.action || t.checkTitle}
      zClass="z-[75]"
      className="w-[26rem] max-w-[92vw] p-5"
    >
      {pending && (
        <div>
          <h2 className="text-[16px] font-semibold text-text">{t.checkTitle}</h2>
          <p className="mt-2.5 text-sm leading-relaxed text-text/90">{t.checkText(pending.action)}</p>
          {state === "waiting" && (
            <p role="status" className="mt-3 text-sm text-[var(--accent)]">
              {t.checkWaiting}
            </p>
          )}
          {state === "failed" && (
            <p role="alert" className="mt-3 text-sm text-[var(--blood)]">
              {t.checkFailed}
            </p>
          )}
          <div className="mt-5 flex flex-wrap justify-end gap-2">
            <PaperButton onClick={close} disabled={state === "waiting"}>
              {t.cancel}
            </PaperButton>
            <PaperButton onClick={inBrowser}>{t.checkBrowser}</PaperButton>
            <MarkerButton onClick={() => void inApp()} disabled={state === "waiting"}>
              {state === "failed" ? t.tryAgainHere : t.checkInApp}
            </MarkerButton>
          </div>
        </div>
      )}
    </Modal>
  );
}
