import * as nodeCrypto from "node:crypto";
import { argon2id } from "hash-wasm";
import type { Argon2 } from "./crypto";

type NativeArgon2Fn = (
  algorithm: "argon2id",
  parameters: {
    message: Uint8Array;
    nonce: Uint8Array;
    parallelism: number;
    tagLength: number;
    memory: number;
    passes: number;
  },
  callback: (err: Error | null, derivedKey: Buffer) => void,
) => void;

const nativeArgon2 = (nodeCrypto as unknown as { argon2?: NativeArgon2Fn }).argon2;
let nativeAvailable = typeof nativeArgon2 === "function";

function argon2Native(
  password: Uint8Array,
  salt: Uint8Array,
  kdf: { p: number; t: number; m: number; len: number },
): Promise<Uint8Array> {
  return new Promise((resolve, reject) => {
    try {
      nativeArgon2!(
        "argon2id",
        {
          message: password,
          nonce: salt,
          parallelism: kdf.p,
          tagLength: kdf.len,
          memory: kdf.m,
          passes: kdf.t,
        },
        (err, derived) => {
          if (err) {
            reject(err);
            return;
          }
          const out = new Uint8Array(derived);
          derived.fill(0);
          resolve(out);
        },
      );
    } catch (err) {
      reject(err);
    }
  });
}

/**
 * Argon2id for the app. Uses Node's native async `crypto.argon2` on libuv's threadpool when available (Node 24.7+,
 * zero main-thread blocking). Electron's BoringSSL lacks Argon2 and fails at call time, so on absence or error it
 * disables the native path and falls back to hash-wasm, pinned in package-lock and verified against Node's Argon2 by
 * the test vectors.
 */
export const argon2: Argon2 = async (password, salt, kdf) => {
  if (nativeAvailable) {
    try {
      return await argon2Native(password, salt, kdf);
    } catch {
      // Cache the fallback so runtimes without Argon2 support do not retry a failing native call on every sign-in.
      nativeAvailable = false;
    }
  }
  return argon2id({
    password,
    salt,
    parallelism: kdf.p,
    iterations: kdf.t,
    memorySize: kdf.m,
    hashLength: kdf.len,
    outputType: "binary",
  });
};
