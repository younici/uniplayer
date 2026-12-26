import { readFileSync } from "node:fs";
import { quarantineCorruptFile, writeFileAtomic, writeFileAtomicAsync } from "./atomic.ts";

const isPlainObject = (value: unknown): value is Record<string, unknown> =>
  typeof value === "object" && value !== null && !Array.isArray(value);

function readJsonObject(filePath: string): Record<string, unknown> {
  const parsed: unknown = JSON.parse(readFileSync(filePath, "utf8"));
  if (!isPlainObject(parsed)) throw new Error("expected a JSON object");
  return parsed;
}

const MAX_FLUSH_RETRIES = 5;

/** A small JSON document on disk: read once, written atomically (fsync + tmp + rename), backed up, and debounced. */
export class JsonFile<T extends object> {
  private readonly path: string;
  private readonly delay: number;
  private readonly onError: (msg: string) => void;
  private data: T;
  private timer: NodeJS.Timeout | null = null;
  private retries = 0;
  private writing = false;
  private pendingWrite = false;
  private syncGen = 0;

  constructor(
    path: string,
    defaults: T,
    delay = 400,
    onError?: (msg: string) => void,
  ) {
    this.path = path;
    this.delay = delay;
    this.onError = onError ?? ((msg) => console.error(msg));

    let stored: Partial<T> = {};
    try {
      stored = readJsonObject(path) as Partial<T>;
    } catch (err) {
      if ((err as NodeJS.ErrnoException)?.code !== "ENOENT") {
        const quarantined = quarantineCorruptFile(path);
        const backupPath = `${path}.bak`;
        const moved = quarantined ? ` (moved to ${quarantined})` : " (could not quarantine)";
        try {
          stored = readJsonObject(backupPath) as Partial<T>;
          this.onError(`JsonFile: corrupt file ${path}${moved}; recovered from backup ${backupPath}`);
          // Restore the primary file immediately so a subsequent startup without a write does not hit ENOENT.
          if (quarantined) {
            try {
              writeFileAtomic(path, JSON.stringify(stored));
            } catch (restoreErr) {
              const r = restoreErr instanceof Error ? restoreErr.message : String(restoreErr);
              this.onError(`JsonFile: could not restore ${path} from backup (${r})`);
            }
          }
        } catch {
          const reason = err instanceof Error ? err.message : String(err);
          this.onError(`JsonFile: corrupt file ${path}${moved} (${reason}); falling back to defaults`);
        }
      }
    }
    this.data = { ...defaults, ...stored };
  }

  get(): Readonly<T> {
    return this.data;
  }

  patch(patch: Partial<T>) {
    this.data = { ...this.data, ...patch };
    this.retries = 0;
    if (this.timer) clearTimeout(this.timer);
    this.timer = setTimeout(() => {
      void this.flushAsync();
    }, this.delay);
  }

  flush() {
    if (this.timer) clearTimeout(this.timer);
    this.timer = null;
    // Invalidate any in-flight async write so it cannot overwrite or back up over this newer synchronous flush.
    this.syncGen++;
    this.pendingWrite = false;
    try {
      writeFileAtomic(this.path, JSON.stringify(this.data), { backup: true });
      this.retries = 0;
    } catch (err) {
      const reason = err instanceof Error ? err.message : String(err);
      this.scheduleRetry(reason, this.syncGen);
    }
  }

  private async flushAsync(): Promise<void> {
    if (this.timer) clearTimeout(this.timer);
    this.timer = null;
    if (this.writing) {
      this.pendingWrite = true;
      return;
    }
    this.writing = true;
    try {
      do {
        this.pendingWrite = false;
        const gen = this.syncGen;
        const snapshot = JSON.stringify(this.data);
        try {
          await writeFileAtomicAsync(this.path, snapshot, {
            backup: true,
            isStale: () => gen !== this.syncGen,
          });
          if (gen === this.syncGen) {
            this.retries = 0;
          }
        } catch (err) {
          if (gen === this.syncGen && !this.pendingWrite) {
            const reason = err instanceof Error ? err.message : String(err);
            this.scheduleRetry(reason, gen);
            return;
          }
        }
      } while (this.pendingWrite);
    } finally {
      this.writing = false;
    }
  }

  private scheduleRetry(reason: string, gen: number): void {
    if (gen !== this.syncGen) return;
    if (this.timer) clearTimeout(this.timer);
    this.timer = null;
    if (this.retries < MAX_FLUSH_RETRIES) {
      const backoff = Math.min(30_000, Math.max(this.delay, 1000) * 2 ** this.retries);
      this.retries++;
      this.onError(`JsonFile: failed to write ${this.path} (${reason}); retrying in ${backoff}ms (${this.retries}/${MAX_FLUSH_RETRIES})`);
      this.timer = setTimeout(() => {
        if (gen === this.syncGen) void this.flushAsync();
      }, backoff);
      this.timer.unref();
    } else {
      this.onError(`JsonFile: failed to write ${this.path} (${reason}); giving up after ${MAX_FLUSH_RETRIES} retries`);
    }
  }
}
