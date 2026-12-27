import { useQuery, useQueryClient } from "@tanstack/react-query";
import { useEffect, useState, type FormEvent } from "react";
import { dateLocale, useT } from "@/i18n";
import { call, errorCode, on } from "@/lib/sky";
import { ask } from "@/state/dialog";
import { useNav } from "@/state/nav";
import { useUi } from "@/state/ui";
import { setViewValue } from "@/state/viewState";
import Icon from "../ui/Icon";
import { MarkerButton, PaperButton } from "../ui/Buttons";
import { Row, Section } from "./Controls";

export const subStatusKey = ["sub-status"] as const;
const FOREVER_THRESHOLD = 4_000_000_000_000;
const BOT_URL = "https://t.me/uniplayer_music_bot";

/**
 * Settings → Premium: shows the current Free/Premium tier, opens the Telegram bot, and activates or disconnects a token.
 */
export default function Subscription() {
  const t = useT();
  const client = useQueryClient();
  const toast = useUi((s) => s.showToast);

  const { data: status } = useQuery({
    queryKey: subStatusKey,
    queryFn: () => call("sub:status"),
  });
  const { data: syncStatus } = useQuery({
    queryKey: ["sync-status"] as const,
    queryFn: () => call("sync:status"),
  });

  const [token, setToken] = useState("");
  const [busy, setBusy] = useState(false);

  useEffect(
    () =>
      on("sync:status", (s) => {
        client.setQueryData(["sync-status"], s);
        void client.invalidateQueries({ queryKey: subStatusKey });
      }),
    [client],
  );

  const unavailable = !!status && !status.available;
  const syncLoaded = syncStatus !== undefined;
  const hasAccount = syncStatus?.mode === "account";
  const needsAccount = syncLoaded && !hasAccount;
  let tokenHint = t.subHint;
  if (unavailable) {
    tokenHint = t.subUnavailableHint;
  } else if (needsAccount) {
    tokenHint = t.subAccountRequiredHint;
  }
  const openAccountTab = () => {
    setViewValue(JSON.stringify({ name: "settings" }), "settings:tab", "account");
    useNav.getState().open("settings", { name: "settings" });
  };

  const handleActivate = async (e: FormEvent) => {
    e.preventDefault();
    const trimmed = token.trim();
    if (!trimmed || unavailable) return;
    if (!hasAccount) {
      toast(t.subAccountRequired);
      return;
    }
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
      const msg = err instanceof Error ? err.message : "";
      if (msg.includes("account_required")) {
        toast(t.subAccountRequired);
      } else if (msg.includes("token_bound_to_other_account")) {
        toast(t.subBoundOtherAccount);
      } else if (code === "device_limit_reached" || msg.includes("device_limit_reached")) {
        toast(t.subDeviceLimit);
      } else if (code === "unauthorized" || code === "subscription") {
        toast(t.subBadToken);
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

  const planName = status?.plan === "basic" ? t.subPlanBasic : status?.plan === "pro" ? t.subPlanPro : status?.plan === "max" ? t.subPlanMax : "";
  const isForever = !!status?.expiresAt && status.expiresAt >= FOREVER_THRESHOLD;
  const expiryDate = status?.expiresAt ? (isForever ? t.subForever : new Date(status.expiresAt).toLocaleDateString(dateLocale())) : "";
  const activeLabel = status?.active
    ? isForever
      ? t.subStatusActiveForever(planName, status.usedDevices, status.maxDevices)
      : t.subStatusActive(planName, status.usedDevices, status.maxDevices, expiryDate)
    : "";

  return (
    <Section title={t.secPremium}>
      {status?.active ? (
        <Row label={activeLabel} hint={t.subPremiumSummary}>
          <PaperButton disabled={busy} onClick={() => void handleDisconnect()}>
            {t.subDisconnect}
          </PaperButton>
        </Row>
      ) : (
        <Row
          label={t.subFreeStatus}
          hint={
            <div className="space-y-1">
              <p>{t.subFreeSummary}</p>
              <p>{t.subPremiumSummary}</p>
            </div>
          }
          wide
        >
          <MarkerButton onClick={() => void call("shell:open", BOT_URL)}>
            <Icon name="external" size={16} />
            {t.subOpenBot}
          </MarkerButton>
        </Row>
      )}
      <Row label={t.subTokenLabel} hint={tokenHint} wide>
        {needsAccount && !unavailable ? (
          <PaperButton onClick={openAccountTab}>{t.subOpenAccount}</PaperButton>
        ) : (
          <form onSubmit={(e) => void handleActivate(e)} className="flex flex-wrap items-center gap-2">
            <label className="field sketch sketch-thin paper-fill flex rounded-md">
              <input
                type="password"
                autoComplete="off"
                spellCheck={false}
                disabled={busy || unavailable || !syncLoaded}
                value={token}
                onChange={(e) => setToken(e.target.value)}
                placeholder={t.subTokenPlaceholder}
                aria-label={t.subTokenLabel}
                className="w-64 px-3 py-1.5 text-sm text-text disabled:opacity-50"
              />
            </label>
            <PaperButton type="submit" disabled={!token.trim() || busy || unavailable || !syncLoaded}>
              {t.subActivate}
            </PaperButton>
          </form>
        )}
      </Row>
    </Section>
  );
}
