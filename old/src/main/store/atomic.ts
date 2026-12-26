import { chmodSync, closeSync, copyFileSync, fsyncSync, mkdirSync, openSync, readFileSync, renameSync, rmSync, writeFileSync } from "node:fs";
import { chmod, copyFile, mkdir, open, readFile, rename, rm, type FileHandle } from "node:fs/promises";
import { dirname } from "node:path";

export interface AtomicWriteOptions {
  /** File mode applied on creation and, on non-Windows platforms, enforced before rename. */
  mode?: number;
  /** When true, preserves the existing file at `${filePath}.bak` before replacing it. */
  backup?: boolean;
}

export interface AsyncAtomicWriteOptions extends AtomicWriteOptions {
  /** Checked before backing up and before committing the rename; when true, aborts without overwriting. */
  isStale?: () => boolean;
}

const RETRYABLE_RENAME_CODES = new Set(["EPERM", "EACCES", "EBUSY"]);
const sleepBuf = new Int32Array(new SharedArrayBuffer(4));

function sleepSync(ms: number): void {
  Atomics.wait(sleepBuf, 0, 0, ms);
}

/** Retries atomic rename briefly for transient Windows file-lock errors (antivirus/indexers). */
function renameWithRetry(src: string, dest: string, attempts = 5): void {
  for (let i = 0; i < attempts; i++) {
    try {
      renameSync(src, dest);
      return;
    } catch (err) {
      const code = (err as NodeJS.ErrnoException)?.code;
      if (!code || !RETRYABLE_RENAME_CODES.has(code) || i === attempts - 1) throw err;
      sleepSync(15 * 2 ** i);
    }
  }
}

/**
 * Writes data to a unique temporary file in the same directory, flushes it to disk with fsync,
 * and atomically renames it over the target path.
 */
export function writeFileAtomic(filePath: string, data: string | Uint8Array, opts?: AtomicWriteOptions): void {
  mkdirSync(dirname(filePath), { recursive: true });
  if (opts?.backup) {
    const backupPath = `${filePath}.bak`;
    try {
      if (opts.mode !== undefined) {
        // Write sensitive backups atomically with the target mode so they never briefly inherit a looser umask.
        writeFileAtomic(backupPath, readFileSync(filePath), { mode: opts.mode });
      } else {
        copyFileSync(filePath, backupPath);
      }
    } catch (err) {
      if ((err as NodeJS.ErrnoException)?.code !== "ENOENT") throw err;
    }
  }

  const tmp = `${filePath}.tmp-${process.pid}-${Date.now()}-${Math.random().toString(36).slice(2, 8)}`;
  let fd: number | null = null;
  try {
    fd = openSync(tmp, "w", opts?.mode);
    writeFileSync(fd, data);
    fsyncSync(fd);
    closeSync(fd);
    fd = null;
  } catch (err) {
    if (fd !== null) {
      try {
        closeSync(fd);
      } catch {
        /* ignore close error during cleanup */
      }
    }
    try {
      rmSync(tmp, { force: true });
    } catch {
      /* best-effort cleanup */
    }
    throw err;
  }

  try {
    if (opts?.mode !== undefined && process.platform !== "win32") chmodSync(tmp, opts.mode);
    renameWithRetry(tmp, filePath);
  } catch (err) {
    try {
      rmSync(tmp, { force: true });
    } catch {
      /* best-effort cleanup */
    }
    throw err;
  }
}

/**
 * Moves a corrupt or unparseable file aside to `${filePath}.corrupt-<timestamp>`.
 * Returns the destination path on success, or null if the rename fails.
 */
export function quarantineCorruptFile(filePath: string): string | null {
  const dest = `${filePath}.corrupt-${Date.now()}`;
  try {
    renameWithRetry(filePath, dest);
    return dest;
  } catch {
    return null;
  }
}

const sleepAsync = (ms: number) => new Promise<void>((resolve) => setTimeout(resolve, ms));

/** Non-blocking counterpart to `renameWithRetry` for transient Windows file-lock errors. */
async function renameWithRetryAsync(
  src: string,
  dest: string,
  attempts = 5,
  isStale?: () => boolean,
): Promise<void> {
  for (let i = 0; i < attempts; i++) {
    if (isStale?.()) {
      await rm(src, { force: true }).catch(() => undefined);
      return;
    }
    try {
      await rename(src, dest);
      return;
    } catch (err) {
      const code = (err as NodeJS.ErrnoException)?.code;
      if (!code || !RETRYABLE_RENAME_CODES.has(code) || i === attempts - 1) throw err;
      await sleepAsync(15 * 2 ** i);
    }
  }
}

/**
 * Asynchronously writes data to a unique temporary file in the same directory, flushes it to disk
 * with fsync, and atomically renames it over the target path without blocking the main thread.
 */
export async function writeFileAtomicAsync(
  filePath: string,
  data: string | Uint8Array,
  opts?: AsyncAtomicWriteOptions,
): Promise<void> {
  if (opts?.isStale?.()) return;
  await mkdir(dirname(filePath), { recursive: true });
  if (opts?.isStale?.()) return;

  if (opts?.backup) {
    const backupPath = `${filePath}.bak`;
    try {
      if (opts.mode !== undefined) {
        // Write sensitive backups atomically with the target mode so they never briefly inherit a looser umask.
        const existing = await readFile(filePath);
        if (opts.isStale?.()) return;
        await writeFileAtomicAsync(backupPath, existing, { mode: opts.mode, isStale: opts.isStale });
      } else {
        await copyFile(filePath, backupPath);
      }
    } catch (err) {
      if ((err as NodeJS.ErrnoException)?.code !== "ENOENT") throw err;
    }
  }

  if (opts?.isStale?.()) return;
  const tmp = `${filePath}.tmp-${process.pid}-${Date.now()}-${Math.random().toString(36).slice(2, 8)}`;
  let fh: FileHandle | null = null;
  try {
    fh = await open(tmp, "w", opts?.mode);
    await fh.writeFile(data);
    await fh.sync();
    await fh.close();
    fh = null;
  } catch (err) {
    if (fh !== null) {
      try {
        await fh.close();
      } catch {
        /* ignore close error during cleanup */
      }
    }
    try {
      await rm(tmp, { force: true });
    } catch {
      /* best-effort cleanup */
    }
    throw err;
  }

  try {
    if (opts?.isStale?.()) {
      await rm(tmp, { force: true }).catch(() => undefined);
      return;
    }
    if (opts?.mode !== undefined && process.platform !== "win32") await chmod(tmp, opts.mode);
    await renameWithRetryAsync(tmp, filePath, 5, opts?.isStale);
  } catch (err) {
    try {
      await rm(tmp, { force: true });
    } catch {
      /* best-effort cleanup */
    }
    throw err;
  }
}
