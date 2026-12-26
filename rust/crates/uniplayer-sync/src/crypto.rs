//! Exact `SCS1` end-to-end encryption envelope, recovery codes, and key derivation.
//!
//! Matches `src/main/sync/crypto.ts` and `server/api/test/vectors.json` bit for bit:
//! - Recovery code: 32 Crockford base32 characters (`0123456789ABCDEFGHJKMNPQRSTVWXYZ`).
//! - Password keys: NFKC-normalized UTF-8 password -> Argon2id -> HKDF-SHA256 (empty salt) into
//!   `authKey` (`"sc player/v1/auth"`) and `kek` (`"sc player/v1/kek"`).
//! - DEK wrap: `nonce(12) | AES-256-GCM(KEK, DEK, aad="scp-wrap-v1:<vaultId>") | tag(16)`.
//! - Document envelope: `"SCS1" | flags(1) | nonce(12) | AES-256-GCM(DEK, body, aad) | tag(16)`
//!   where flag bit 0 marks raw RFC 1951 deflate compression (capped at 32 MiB on inflate).

use std::fmt;
use std::io::{Read, Write};

use aes_gcm::aead::{Aead, Payload};
use aes_gcm::{Aes256Gcm, KeyInit, Nonce};
use flate2::Compression;
use flate2::read::DeflateDecoder;
use flate2::write::DeflateEncoder;
use hkdf::Hkdf;
use hmac::{Hmac, Mac};
use rand::RngCore;
use sha2::{Digest, Sha256};
use unicode_normalization::UnicodeNormalization;
use zeroize::Zeroizing;

use crate::argon2_kdf::{Kdf, derive_argon2id, derive_argon2id_async};
use crate::error::SyncError;

type HmacSha256 = Hmac<Sha256>;

/// Crockford's base32 alphabet (omits `I`, `L`, `O`, `U`).
pub const CODE_ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
/// Magic prefix for sealed sync documents.
pub const DOC_MAGIC: &[u8; 4] = b"SCS1";
/// Magic prefix for legacy backup blobs (`SCB1`).
pub const LEGACY_MAGIC: &[u8; 4] = b"SCB1";
/// Hard upper bound on inflated document payload size (32 MiB).
pub const MAX_DECOMPRESSED_BYTES: usize = 32 * 1024 * 1024;
/// Required salt length for password derivation.
pub const PASSWORD_SALT_LEN: usize = 16;
/// Length of AES-256-GCM nonces used by `SCS1` and key wrapping.
pub const NONCE_LEN: usize = 12;
/// Length of a wrapped DEK (`nonce(12) + dek(32) + tag(16)`).
pub const WRAPPED_DEK_LEN: usize = 60;

/// Logins reserved by the server and disallowed for user accounts.
pub const RESERVED_LOGINS: &[&str] = &[
    "admin",
    "root",
    "support",
    "moderator",
    "sc",
    "scplayer",
    "uniplayer",
    "sky",
    "system",
    "api",
];

/// Keys derived from a clean 32-character recovery code.
pub struct CodeKeys {
    /// Hex-encoded vault identifier (`SHA-256("scp-backup-id:<code>")`).
    pub vault_id: String,
    /// Hex-encoded proof of holding the recovery code (`SHA-256("scp-backup-write:<code>")`).
    pub write_token: Zeroizing<String>,
    /// 32-byte data encryption key (`SHA-256("scp-backup-enc:<code>")`).
    pub dek: Zeroizing<[u8; 32]>,
}

impl fmt::Debug for CodeKeys {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CodeKeys")
            .field("vault_id", &self.vault_id)
            .field("write_token", &"***")
            .field("dek", &"***")
            .finish()
    }
}

/// Pair of HKDF-SHA256 keys derived from the Argon2id master key.
pub struct PasswordKeys {
    /// Sent to the server for authentication (`info = "sc player/v1/auth"`).
    pub auth_key: Zeroizing<[u8; 32]>,
    /// Key-encryption key that never leaves this device (`info = "sc player/v1/kek"`).
    pub kek: Zeroizing<[u8; 32]>,
}

impl fmt::Debug for PasswordKeys {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PasswordKeys")
            .field("auth_key", &"***")
            .field("kek", &"***")
            .finish()
    }
}

/// Reason a normalized login cannot be registered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LoginProblem {
    /// Shorter than 3 or longer than 32 characters.
    Length,
    /// Contains disallowed characters or starts with punctuation.
    Chars,
    /// Matches one of [`RESERVED_LOGINS`].
    Reserved,
}

impl LoginProblem {
    /// Returns the wire/i18n problem code matching `loginProblem` in TypeScript.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Length => "length",
            Self::Chars => "chars",
            Self::Reserved => "reserved",
        }
    }
}

/// Cleans a typed recovery code into 32 uppercase Crockford base32 characters.
///
/// Maps look-alike characters (`O` -> `0`, `I`/`L` -> `1`) and returns `None` if the cleaned
/// string is not 32 characters or contains `U`.
#[must_use]
pub fn clean_code(typed: &str) -> Option<String> {
    let mut out = String::with_capacity(32);
    for upper in typed.chars().flat_map(char::to_uppercase) {
        if !upper.is_ascii_alphanumeric() {
            continue;
        }
        let mapped = match upper {
            'O' => '0',
            'I' | 'L' => '1',
            'U' => return None,
            ch => ch,
        };
        out.push(mapped);
    }
    if out.len() == 32 { Some(out) } else { None }
}

/// Generates a new cryptographically random 32-character recovery code.
#[must_use]
pub fn new_code() -> Zeroizing<String> {
    let bytes: [u8; 32] = random_bytes();
    let mut out = Zeroizing::new(String::with_capacity(32));
    for b in bytes {
        out.push(char::from(CODE_ALPHABET[usize::from(b & 31)]));
    }
    out
}

/// Formats a clean 32-character code into `XXXX-XXXX-...` groups for display and saving.
#[must_use]
pub fn format_code(clean: &str) -> String {
    let bytes = clean.as_bytes();
    let mut out = String::with_capacity(bytes.len() + bytes.len() / 4);
    for (idx, chunk) in bytes.chunks(4).enumerate() {
        if idx > 0 {
            out.push('-');
        }
        if let Ok(s) = std::str::from_utf8(chunk) {
            out.push_str(s);
        }
    }
    out
}

fn labelled_hash(clean: &str, label: &str) -> Zeroizing<[u8; 32]> {
    let mut hasher = Sha256::new();
    hasher.update(b"scp-backup-");
    hasher.update(label.as_bytes());
    hasher.update(b":");
    hasher.update(clean.as_bytes());
    let digest = hasher.finalize();
    let mut out = Zeroizing::new([0u8; 32]);
    out.copy_from_slice(&digest);
    out
}

/// Derives the vault ID, write token, and DEK from a clean recovery code.
#[must_use]
pub fn code_keys(clean: &str) -> CodeKeys {
    let id = labelled_hash(clean, "id");
    let write = labelled_hash(clean, "write");
    let dek = labelled_hash(clean, "enc");
    CodeKeys {
        vault_id: hex_encode(&*id),
        write_token: Zeroizing::new(hex_encode(&*write)),
        dek,
    }
}

/// Normalizes a login by trimming surrounding whitespace and lowercasing.
#[must_use]
pub fn normalize_login(raw: &str) -> String {
    raw.trim().to_lowercase()
}

/// Checks whether a normalized login is valid for account registration.
#[must_use]
pub fn login_problem(login: &str) -> Option<LoginProblem> {
    let char_len = login.chars().count();
    if !(3..=32).contains(&char_len) {
        return Some(LoginProblem::Length);
    }
    let mut chars = login.chars();
    let Some(first) = chars.next() else {
        return Some(LoginProblem::Length);
    };
    if !(first.is_ascii_lowercase() || first.is_ascii_digit()) {
        return Some(LoginProblem::Chars);
    }
    if !chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '_' | '.' | '-'))
    {
        return Some(LoginProblem::Chars);
    }
    if RESERVED_LOGINS.contains(&login) {
        return Some(LoginProblem::Reserved);
    }
    None
}

/// Encodes a password using Unicode NFKC normalization followed by UTF-8.
#[must_use]
pub fn password_bytes(password: &str) -> Zeroizing<Vec<u8>> {
    Zeroizing::new(password.nfkc().collect::<String>().into_bytes())
}

/// Derives `authKey` and `kek` from an Argon2id master key via HKDF-SHA256 with an empty salt.
pub fn derive_keys(master: &[u8; 32]) -> Result<PasswordKeys, SyncError> {
    let hk = Hkdf::<Sha256>::new(None, master);
    let mut auth_key = Zeroizing::new([0u8; 32]);
    let mut kek = Zeroizing::new([0u8; 32]);
    hk.expand(b"sc player/v1/auth", &mut *auth_key)
        .map_err(|err| SyncError::Crypto(format!("hkdf auth expand failed: {err}")))?;
    hk.expand(b"sc player/v1/kek", &mut *kek)
        .map_err(|err| SyncError::Crypto(format!("hkdf kek expand failed: {err}")))?;
    Ok(PasswordKeys { auth_key, kek })
}

/// Synchronously derives `authKey` and `kek` from a password, 16-byte salt, and KDF parameters.
pub fn password_keys(password: &str, salt: &[u8], kdf: &Kdf) -> Result<PasswordKeys, SyncError> {
    if salt.len() != PASSWORD_SALT_LEN {
        return Err(SyncError::BadInput("salt must be 16 bytes".to_string()));
    }
    let pw = password_bytes(password);
    let master = derive_argon2id(&pw, salt, kdf)?;
    derive_keys(&master)
}

/// Asynchronously derives `authKey` and `kek` on Tokio's blocking threadpool.
pub async fn password_keys_async(
    password: Zeroizing<String>,
    salt: Vec<u8>,
    kdf: Kdf,
) -> Result<PasswordKeys, SyncError> {
    if salt.len() != PASSWORD_SALT_LEN {
        return Err(SyncError::BadInput("salt must be 16 bytes".to_string()));
    }
    let pw = password_bytes(&password);
    drop(password);
    let master = derive_argon2id_async(pw, salt, kdf).await?;
    derive_keys(&master)
}

/// Wraps a 32-byte DEK with a KEK using a fresh random 12-byte nonce.
pub fn wrap_dek(kek: &[u8; 32], dek: &[u8; 32], vault_id: &str) -> Result<Vec<u8>, SyncError> {
    let nonce: [u8; NONCE_LEN] = random_bytes();
    wrap_dek_with_nonce(kek, dek, vault_id, &nonce)
}

/// Wraps a 32-byte DEK with a KEK and caller-supplied 12-byte nonce (`nonce | ciphertext | tag`).
pub fn wrap_dek_with_nonce(
    kek: &[u8; 32],
    dek: &[u8; 32],
    vault_id: &str,
    nonce: &[u8; NONCE_LEN],
) -> Result<Vec<u8>, SyncError> {
    let cipher = Aes256Gcm::new_from_slice(kek)
        .map_err(|err| SyncError::Crypto(format!("aes-256-gcm init failed: {err}")))?;
    let aad = format!("scp-wrap-v1:{vault_id}");
    let ct = cipher
        .encrypt(
            Nonce::from_slice(nonce),
            Payload {
                msg: dek,
                aad: aad.as_bytes(),
            },
        )
        .map_err(|err| SyncError::Crypto(format!("wrap_dek failed: {err}")))?;
    let mut out = Vec::with_capacity(NONCE_LEN + ct.len());
    out.extend_from_slice(nonce);
    out.extend_from_slice(&ct);
    Ok(out)
}

/// Unwraps a 60-byte wrapped DEK, returning `None` if length or authentication tag is invalid.
#[must_use]
pub fn unwrap_dek(kek: &[u8; 32], wrapped: &[u8], vault_id: &str) -> Option<Zeroizing<[u8; 32]>> {
    if wrapped.len() != WRAPPED_DEK_LEN {
        return None;
    }
    let cipher = Aes256Gcm::new_from_slice(kek).ok()?;
    let aad = format!("scp-wrap-v1:{vault_id}");
    let pt = Zeroizing::new(
        cipher
            .decrypt(
                Nonce::from_slice(&wrapped[..NONCE_LEN]),
                Payload {
                    msg: &wrapped[NONCE_LEN..],
                    aad: aad.as_bytes(),
                },
            )
            .ok()?,
    );
    if pt.len() != 32 {
        return None;
    }
    let mut out = Zeroizing::new([0u8; 32]);
    out.copy_from_slice(&pt);
    Some(out)
}

/// Computes the opaque server document ID (`HMAC-SHA256(DEK, "scp-doc:<name>")`, first 16 bytes as hex).
#[must_use]
pub fn doc_id(dek: &[u8; 32], name: &str) -> String {
    let mut mac = match <HmacSha256 as Mac>::new_from_slice(dek) {
        Ok(m) => m,
        Err(_) => return String::new(),
    };
    mac.update(b"scp-doc:");
    mac.update(name.as_bytes());
    let result = mac.finalize().into_bytes();
    hex_encode(&result[..16])
}

fn doc_aad(vault_id: &str, id: &str) -> String {
    format!("scp-doc-v1:{vault_id}:{id}")
}

/// Seals a JSON sync document into the `SCS1` envelope using a fresh random 12-byte nonce.
pub fn seal_doc(
    dek: &[u8; 32],
    vault_id: &str,
    id: &str,
    json: &str,
    compress: bool,
) -> Result<Vec<u8>, SyncError> {
    let nonce: [u8; NONCE_LEN] = random_bytes();
    seal_doc_with_nonce(dek, vault_id, id, json, compress, &nonce)
}

/// Seals a JSON sync document into the `SCS1` envelope using an explicit 12-byte nonce.
pub fn seal_doc_with_nonce(
    dek: &[u8; 32],
    vault_id: &str,
    id: &str,
    json: &str,
    compress: bool,
    nonce: &[u8; NONCE_LEN],
) -> Result<Vec<u8>, SyncError> {
    let body = if compress {
        let mut encoder = DeflateEncoder::new(Vec::new(), Compression::default());
        encoder
            .write_all(json.as_bytes())
            .map_err(|err| SyncError::Crypto(format!("deflate failed: {err}")))?;
        encoder
            .finish()
            .map_err(|err| SyncError::Crypto(format!("deflate finish failed: {err}")))?
    } else {
        json.as_bytes().to_vec()
    };

    let cipher = Aes256Gcm::new_from_slice(dek)
        .map_err(|err| SyncError::Crypto(format!("aes-256-gcm init failed: {err}")))?;
    let aad = doc_aad(vault_id, id);
    let ct = cipher
        .encrypt(
            Nonce::from_slice(nonce),
            Payload {
                msg: &body,
                aad: aad.as_bytes(),
            },
        )
        .map_err(|err| SyncError::Crypto(format!("seal_doc failed: {err}")))?;

    let mut out = Vec::with_capacity(4 + 1 + NONCE_LEN + ct.len());
    out.extend_from_slice(DOC_MAGIC);
    out.push(if compress { 1 } else { 0 });
    out.extend_from_slice(nonce);
    out.extend_from_slice(&ct);
    Ok(out)
}

/// Opens an `SCS1`-sealed sync document, enforcing AAD verification and a 32 MiB inflate cap.
pub fn open_doc(
    dek: &[u8; 32],
    vault_id: &str,
    id: &str,
    data: &[u8],
) -> Result<String, SyncError> {
    if data.len() < 33 || &data[..4] != DOC_MAGIC {
        return Err(SyncError::BadFormat("not a sync document".to_string()));
    }
    let flags = data[4];
    if flags & !1 != 0 {
        return Err(SyncError::BadFormat("unknown document flags".to_string()));
    }
    let cipher = Aes256Gcm::new_from_slice(dek)
        .map_err(|err| SyncError::Crypto(format!("aes-256-gcm init failed: {err}")))?;
    let aad = doc_aad(vault_id, id);
    let body = cipher
        .decrypt(
            Nonce::from_slice(&data[5..17]),
            Payload {
                msg: &data[17..],
                aad: aad.as_bytes(),
            },
        )
        .map_err(|_| SyncError::Crypto("document authentication failed".to_string()))?;

    let plain = if flags & 1 != 0 {
        let decoder = DeflateDecoder::new(body.as_slice());
        let cap = (MAX_DECOMPRESSED_BYTES as u64).saturating_add(1);
        let mut out = Vec::new();
        decoder
            .take(cap)
            .read_to_end(&mut out)
            .map_err(|err| SyncError::BadFormat(format!("inflate failed: {err}")))?;
        if out.len() > MAX_DECOMPRESSED_BYTES {
            return Err(SyncError::DecompressLimit);
        }
        out
    } else {
        body
    };

    String::from_utf8(plain)
        .map_err(|err| SyncError::BadFormat(format!("document is not valid utf-8: {err}")))
}

/// Opens a legacy `SCB1` backup blob (`"SCB1" | nonce(12) | ciphertext | tag(16)`).
pub fn open_legacy_backup(dek: &[u8; 32], data: &[u8]) -> Result<String, SyncError> {
    if data.len() < 32 || &data[..4] != LEGACY_MAGIC {
        return Err(SyncError::BadFormat("not a backup".to_string()));
    }
    let cipher = Aes256Gcm::new_from_slice(dek)
        .map_err(|err| SyncError::Crypto(format!("aes-256-gcm init failed: {err}")))?;
    let plain = cipher
        .decrypt(Nonce::from_slice(&data[4..16]), &data[16..])
        .map_err(|_| SyncError::Crypto("legacy backup authentication failed".to_string()))?;
    String::from_utf8(plain)
        .map_err(|err| SyncError::BadFormat(format!("legacy backup is not valid utf-8: {err}")))
}

/// Generates `N` cryptographically random bytes using the OS CSPRNG.
#[must_use]
pub fn random_bytes<const N: usize>() -> [u8; N] {
    let mut out = [0u8; N];
    rand::rng().fill_bytes(&mut out);
    out
}

/// Encodes raw bytes as lowercase hexadecimal.
#[must_use]
pub fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push(char::from(HEX[usize::from(b >> 4)]));
        out.push(char::from(HEX[usize::from(b & 0x0f)]));
    }
    out
}

/// Decodes a hexadecimal string into raw bytes, returning `None` on invalid input.
#[must_use]
pub fn hex_decode(hex: &str) -> Option<Vec<u8>> {
    let bytes = hex.as_bytes();
    if bytes.len() % 2 != 0 {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.chunks_exact(2) {
        let hi = hex_nibble(pair[0])?;
        let lo = hex_nibble(pair[1])?;
        out.push((hi << 4) | lo);
    }
    Some(out)
}

/// Decodes a 64-character hex string into a zeroizing 32-byte key.
#[must_use]
pub fn hex_decode_32(hex: &str) -> Option<Zeroizing<[u8; 32]>> {
    let bytes = hex_decode(hex)?;
    if bytes.len() != 32 {
        return None;
    }
    let mut out = Zeroizing::new([0u8; 32]);
    out.copy_from_slice(&bytes);
    Some(out)
}

const fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}
