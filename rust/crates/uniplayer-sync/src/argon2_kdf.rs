//! Native Argon2id key derivation matching `KDF_V1` (`m=65536, t=3, p=1, len=32`).

use argon2::{Algorithm, Argon2, Params, Version};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use zeroize::Zeroizing;

use crate::error::SyncError;

/// Canonical algorithm name for `KDF_V1`.
pub const KDF_ALG: &str = "argon2id";
/// Argon2 version `0x13` (19).
pub const KDF_VER: u32 = 19;
/// Default memory cost in KiB (64 MiB).
pub const KDF_M_V1: u32 = 65_536;
/// Default iteration count (3 passes).
pub const KDF_T_V1: u32 = 3;
/// Parallelism (lanes), always 1 for libsodium compatibility.
pub const KDF_P: u32 = 1;
/// Derived key length in bytes.
pub const KDF_LEN: u32 = 32;

/// Minimum allowed memory cost in KiB (OWASP floor: 19 MiB).
pub const KDF_M_MIN: u32 = 19_456;
/// Maximum allowed memory cost in KiB (1 GiB).
pub const KDF_M_MAX: u32 = 1_048_576;
/// Minimum allowed iteration count.
pub const KDF_T_MIN: u32 = 2;
/// Maximum allowed iteration count.
pub const KDF_T_MAX: u32 = 10;

/// Argon2id parameters stored by the server and returned on prelogin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Kdf {
    /// Algorithm identifier (`"argon2id"`).
    pub alg: String,
    /// Argon2 version (`19` = `0x13`).
    pub ver: u32,
    /// Memory cost in KiB (`libsodium` memlimit is `m * 1024`).
    pub m: u32,
    /// Number of passes (`libsodium` opslimit).
    pub t: u32,
    /// Parallelism lanes (always `1`).
    pub p: u32,
    /// Output length in bytes (always `32`).
    pub len: u32,
}

impl Kdf {
    /// Returns the default `KDF_V1` parameters (64 MiB, 3 passes, 1 lane, 32-byte key).
    #[must_use]
    pub fn v1() -> Self {
        Self {
            alg: KDF_ALG.to_string(),
            ver: KDF_VER,
            m: KDF_M_V1,
            t: KDF_T_V1,
            p: KDF_P,
            len: KDF_LEN,
        }
    }
}

impl Default for Kdf {
    fn default() -> Self {
        Self::v1()
    }
}

/// Validates server-supplied Argon2id parameters against allowed bounds.
///
/// Refuses unknown algorithms, versions, lane counts, lengths, or parameters weaker than OWASP's
/// floor (19 MiB, 2 passes) so a malicious server cannot downgrade password stretching.
pub fn check_kdf(kdf: &Kdf) -> Result<Kdf, SyncError> {
    if kdf.alg != KDF_ALG || kdf.ver != KDF_VER || kdf.p != KDF_P || kdf.len != KDF_LEN {
        return Err(SyncError::InvalidKdf("unknown key parameters".to_string()));
    }
    if kdf.m < KDF_M_MIN || kdf.m > KDF_M_MAX || kdf.t < KDF_T_MIN || kdf.t > KDF_T_MAX {
        return Err(SyncError::InvalidKdf("unsafe key parameters".to_string()));
    }
    Ok(kdf.clone())
}

/// Parses and validates Argon2id parameters from an untrusted JSON value.
///
/// Rejects non-integer numbers (matching JavaScript's `Number.isInteger` check) and out-of-range
/// costs.
pub fn check_kdf_value(value: &Value) -> Result<Kdf, SyncError> {
    let obj = value
        .as_object()
        .ok_or_else(|| SyncError::InvalidKdf("unknown key parameters".to_string()))?;
    let alg = obj
        .get("alg")
        .and_then(Value::as_str)
        .ok_or_else(|| SyncError::InvalidKdf("unknown key parameters".to_string()))?;
    let ver = obj
        .get("ver")
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok())
        .ok_or_else(|| SyncError::InvalidKdf("unknown key parameters".to_string()))?;
    let p = obj
        .get("p")
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok())
        .ok_or_else(|| SyncError::InvalidKdf("unknown key parameters".to_string()))?;
    let len = obj
        .get("len")
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok())
        .ok_or_else(|| SyncError::InvalidKdf("unknown key parameters".to_string()))?;
    let m = obj
        .get("m")
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok())
        .ok_or_else(|| SyncError::InvalidKdf("unsafe key parameters".to_string()))?;
    let t = obj
        .get("t")
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok())
        .ok_or_else(|| SyncError::InvalidKdf("unsafe key parameters".to_string()))?;

    check_kdf(&Kdf {
        alg: alg.to_string(),
        ver,
        m,
        t,
        p,
        len,
    })
}

/// Derives a 32-byte master key using native Argon2id (`0x13`).
///
/// The returned buffer is wrapped in [`Zeroizing`] so key material is wiped on drop.
pub fn derive_argon2id(
    password: &[u8],
    salt: &[u8],
    kdf: &Kdf,
) -> Result<Zeroizing<[u8; 32]>, SyncError> {
    let checked = check_kdf(kdf)?;
    let params = Params::new(checked.m, checked.t, checked.p, Some(checked.len as usize))
        .map_err(|err| SyncError::InvalidKdf(err.to_string()))?;
    let hasher = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);
    let mut out = Zeroizing::new([0u8; 32]);
    hasher
        .hash_password_into(password, salt, &mut *out)
        .map_err(|err| SyncError::Crypto(format!("argon2id failed: {err}")))?;
    Ok(out)
}

/// Offloads Argon2id derivation to Tokio's blocking threadpool so async tasks stay responsive.
pub async fn derive_argon2id_async(
    password: Zeroizing<Vec<u8>>,
    salt: Vec<u8>,
    kdf: Kdf,
) -> Result<Zeroizing<[u8; 32]>, SyncError> {
    tokio::task::spawn_blocking(move || derive_argon2id(&password, &salt, &kdf))
        .await
        .map_err(|err| SyncError::Crypto(format!("argon2id task failed: {err}")))?
}
