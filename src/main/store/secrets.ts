import { readFileSync, rmSync } from "node:fs";
import { join } from "node:path";
import { app, safeStorage } from "electron";
import { log } from "../system/log";
import { quarantineCorruptFile, writeFileAtomic } from "./atomic";

/**
 * Tokens and secrets, encrypted with the OS (DPAPI on Windows) through safeStorage. If encryption is unavailable they
 * stay in memory for this run only (Linux without a keyring: see prepare()).
 *
 * A secret that can't be opened is not the same as no secret: a run whose encryption key never reached the disk (seen
 * after installing over a running app) writes values the next run can't open, and the older value it overwrote was
 * the user's account. So every account value replaced or removed is kept sealed under "<key>~old" (the last few), and when
 * the current one can't be opened the newest old one that can is put back.
 */
type Key = "sessionToken" | "officialClientSecret" | "officialRefreshToken" | "proxyPassword" | "socialSecret" | "subscriptionToken" | "moderatorToken" | "moderatorRoles" | "backupKey" | "vaultKey" | "accountSession" | "deviceCookie";

const KEEP_OLD = 4;
/** the ones that are an account: kept when replaced (a removed moderator key or proxy password is simply gone) */
const GUARDED = new Set<Key>(["sessionToken", "officialRefreshToken", "socialSecret", "subscriptionToken", "backupKey", "vaultKey", "accountSession"]);
const memory = new Map<Key, string>();
const path = () => join(app.getPath("userData"), "secrets.bin");

/**
 * Linux without a keyring (a window manager like Hyprland or i3, or a desktop Chromium doesn't know): safeStorage has
 * no key there and every sign-in would last one run. Like Chrome and VS Code on such systems, the values are then
 * sealed with Chromium's built-in key — the file is readable by this user only. Asked once, after the app is ready.
 */
let prepared = false;
function prepare() {
  if (prepared || process.platform !== "linux" || !app.isReady()) return;
  prepared = true;
  const backend = safeStorage.getSelectedStorageBackend();
  if (backend === "basic_text") {
    safeStorage.setUsePlainTextEncryption(true);
    log("main", "secrets: no keyring on this desktop — kept in a file only this user can read");
  } else log("main", `secrets: ${backend}`);
}
/** Set when secrets.bin is corrupt and could not be moved aside, so future writes don't clobber it. */
let corruptUnrecovered = false;

const save = (all: Sealed) => {
  if (corruptUnrecovered) {
    log("main", `secrets: refusing to overwrite unquarantined corrupt file ${path()}`);
    return;
  }
  writeFileAtomic(path(), JSON.stringify(all), { mode: 0o600, backup: true });
};

type Sealed = Record<string, string | string[]>;

const isPlainObject = (value: unknown): value is Sealed =>
  typeof value === "object" && value !== null && !Array.isArray(value);

function readSealedFile(filePath: string): Sealed {
  const parsed: unknown = JSON.parse(readFileSync(filePath, "utf8"));
  if (!isPlainObject(parsed)) throw new Error("expected a JSON object");
  return parsed;
}

function load(): Sealed {
  const filePath = path();
  try {
    return readSealedFile(filePath);
  } catch (err) {
    if ((err as NodeJS.ErrnoException)?.code === "ENOENT") return {};
    const quarantined = quarantineCorruptFile(filePath);
    if (!quarantined) corruptUnrecovered = true;
    const moved = quarantined ? ` (moved to ${quarantined})` : " (could not quarantine)";
    const backupPath = `${filePath}.bak`;
    try {
      const recovered = readSealedFile(backupPath);
      log("main", `secrets: corrupt file ${filePath}${moved}; recovered from ${backupPath}`);
      // Restore secrets.bin immediately so subsequent reads do not hit ENOENT and drop remaining keys.
      if (quarantined) {
        try {
          writeFileAtomic(filePath, JSON.stringify(recovered), { mode: 0o600 });
        } catch (restoreErr) {
          const r = restoreErr instanceof Error ? restoreErr.message : String(restoreErr);
          log("main", `secrets: could not restore ${filePath} from backup (${r})`);
        }
      }
      return recovered;
    } catch {
      const reason = err instanceof Error ? err.message : String(err);
      log("main", `secrets: corrupt file ${filePath}${moved} (${reason}); starting empty`);
      return {};
    }
  }
}

function open(sealed: string): string | null {
  try {
    return safeStorage.decryptString(Buffer.from(sealed, "base64"));
  } catch {
    return null;
  }
}

const olds = (all: Sealed, key: Key) => {
  const v = all[`${key}~old`];
  return Array.isArray(v) ? v.filter((x): x is string => typeof x === "string" && !!x) : [];
};
const keepOld = (all: Sealed, key: Key, sealed: string, drop?: string) => {
  all[`${key}~old`] = [sealed, ...olds(all, key).filter((s) => s !== sealed && s !== drop)].slice(0, KEEP_OLD);
};

export function getSecret(key: Key): string | null {
  prepare();
  if (memory.has(key)) return memory.get(key) ?? null;
  if (!safeStorage.isEncryptionAvailable()) return null;
  const all = load();
  const sealed = all[key];
  if (typeof sealed !== "string" || !sealed) return null;
  const value = open(sealed);
  if (value !== null) {
    memory.set(key, value);
    return value;
  }
  // sealed with a key this run doesn't have: an older value that opens is the one to use
  const back = olds(all, key).find((s) => open(s) !== null);
  if (!back) {
    log("main", `secret ${key} can't be opened (kept as it is)`);
    return null;
  }
  log("main", `secret ${key} can't be opened: an earlier one is put back`);
  all[key] = back;
  keepOld(all, key, sealed, back);
  save(all);
  const restored = open(back)!;
  memory.set(key, restored);
  return restored;
}

/** The stored values this run can't open (nothing is changed): a sign that it started with another encryption key. */
export function unopenedSecrets(): string[] {
  prepare();
  if (!safeStorage.isEncryptionAvailable()) return [];
  return Object.entries(load()).flatMap(([k, v]) => (!k.includes("~") && typeof v === "string" && v && open(v) === null ? [v] : []));
}

export function setSecret(key: Key, value: string | null) {
  if (value === null) memory.delete(key);
  else memory.set(key, value);
  prepare();
  if (!safeStorage.isEncryptionAvailable()) return;
  const all = load();
  const was = all[key];
  if (GUARDED.has(key) && typeof was === "string" && was && open(was) !== value) keepOld(all, key, was);
  if (value === null) delete all[key];
  else all[key] = safeStorage.encryptString(value).toString("base64");
  save(all);
}

export function clearSecrets() {
  memory.clear();
  corruptUnrecovered = false;
  rmSync(path(), { force: true });
  rmSync(`${path()}.bak`, { force: true });
}
