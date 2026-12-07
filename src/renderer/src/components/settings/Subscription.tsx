import { useQuery, useQueryClient } from "@tanstack/react-query";
import { useState, type FormEvent } from "react";
import { dateLocale, useT } from "@/i18n";
import { call, errorCode } from "@/lib/sky";
import { ask } from "@/state/dialog";
import { useUi } from "@/state/ui";
import { useSocial } from "@/state/social";
import { PaperButton } from "../ui/Buttons";
import { Row, Section } from "./Controls";

export const subStatusKey = ["sub-status"] as const;

/**
 * Settings → Subscription: manages the Telegram Stars subscription token for Listening Rooms and Theme Workshop.
 */
export default function Subscription() {
  const t = useT();
  const client = useQueryClient();
  const toast = useUi((s) => s.showToast);
  const socialStatus = useSocial((s) => s.status);

  const { data: status } = useQuery({
    queryKey: subStatusKey,
    queryFn: () => call("sub:status"),
  });

  const [token, setToken] = useState("");
  const [busy, setBusy] = useState(false);

  if (!status?.available || !socialStatus?.available) return null;

  const handleActivate = async (e: FormEvent) => {
    e.preventDefault();
    const trimmed = token.trim();
    if (!trimmed) return;
    setBusy(true);
    try {
      const updated = await call("sub:activate", trimmed);
      client.setQueryData(subStatusKey, updated);
      void client.invalidateQueries({ queryKey: subStatusKey });
      void client.invalidateQueries({ queryKey: ["ws"] });
      void client.invalidateQueries({ queryKey: ["ws-theme"] });
      setToken("");
      toast(t.subConnected);
    } catch (err) {
      const code = errorCode(err);
      if (code === "unauthorized" || code === "subscription") {
        toast(t.subBadToken);
      } else if (code === "device_limit_reached") {
        toast(t.subDeviceLimit);
      } else {
        toast(t.serverOffline);
      }
    } finally {
      setBusy(false);
    }
  };

  const handleDisconnect = async () => {
    if (!(await ask(t.subDisconnectConfirm, t.subDisconnect, true))) return;
    setBusy(true);
    try {
      const updated = await call("sub:disconnect");
      client.setQueryData(subStatusKey, updated);
      void client.invalidateQueries({ queryKey: subStatusKey });
      void client.invalidateQueries({ queryKey: ["ws"] });
      void client.invalidateQueries({ queryKey: ["ws-theme"] });
      toast(t.subDisconnected);
    } catch {
      toast(t.serverOffline);
    } finally {
      setBusy(false);
    }
  };

  const planName = status.plan === "basic" ? t.subPlanBasic : status.plan === "pro" ? t.subPlanPro : status.plan === "max" ? t.subPlanMax : "";
  const expiryDate = status.expiresAt ? new Date(status.expiresAt).toLocaleDateString(dateLocale()) : "";

  return (
    <Section title={t.subSection}>
      <p className="px-3 pb-1 text-sm text-muted">{t.subHint}</p>
      {status.active ? (
        <>
          <Row label={t.subStatusActive(planName, status.usedDevices, status.maxDevices, expiryDate)}>
            <PaperButton disabled={busy} onClick={() => void handleDisconnect()}>
              {t.subDisconnect}
            </PaperButton>
          </Row>
          <Row label={t.subTokenLabel} hint={t.subHint}>
            <form onSubmit={(e) => void handleActivate(e)} className="flex items-center gap-2">
              <label className="field sketch sketch-thin paper-fill flex rounded-md">
                <input
                  type="password"
                  autoComplete="off"
                  spellCheck={false}
                  value={token}
                  onChange={(e) => setToken(e.target.value)}
                  placeholder={t.subTokenPlaceholder}
                  aria-label={t.subTokenLabel}
                  className="w-56 px-3 py-1.5 text-sm text-text"
                />
              </label>
              <PaperButton type="submit" disabled={!token.trim() || busy}>
                {t.subActivate}
              </PaperButton>
            </form>
          </Row>
        </>
      ) : (
        <Row label={t.subStatusInactive} hint={t.subHint}>
          <form onSubmit={(e) => void handleActivate(e)} className="flex items-center gap-2">
            <label className="field sketch sketch-thin paper-fill flex rounded-md">
              <input
                type="password"
                autoComplete="off"
                spellCheck={false}
                value={token}
                onChange={(e) => setToken(e.target.value)}
                placeholder={t.subTokenPlaceholder}
                aria-label={t.subTokenLabel}
                className="w-56 px-3 py-1.5 text-sm text-text"
              />
            </label>
            <PaperButton type="submit" disabled={!token.trim() || busy}>
              {t.subActivate}
            </PaperButton>
          </form>
        </Row>
      )}
    </Section>
  );
}
