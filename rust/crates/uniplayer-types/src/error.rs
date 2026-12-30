//! Error codes, IPC error payloads, and the `IpcResult<T>` wire envelope.

use std::fmt;

use serde::de::{self, MapAccess, Visitor};
use serde::ser::SerializeStruct;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use thiserror::Error;

/// Machine-readable error category returned across the IPC boundary.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    /// Network is unreachable or the client is offline.
    Offline,
    /// Authentication is missing, expired, or rejected.
    Unauthorized,
    /// The remote service rate-limited the request.
    RateLimited,
    /// The upstream response did not match the expected schema.
    ApiChanged,
    /// The requested resource does not exist.
    NotFound,
    /// The resource exists but cannot be accessed or played.
    Unavailable,
    /// SoundCloud's bot protection (DataDome) asked for a human check.
    Verify,
    /// The action requires an active subscription.
    Subscription,
    /// The account has reached its maximum number of signed-in devices.
    DeviceLimitReached,
    /// The local audio output device failed or is unavailable.
    AudioDevice,
    /// Any other unclassified error.
    #[default]
    Unknown,
}

/// Serializable error payload shared between backend and UI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Error)]
#[error("{message}")]
pub struct AppErrorInfo {
    /// Categorized error code.
    pub code: ErrorCode,
    /// Human-readable description of the error.
    pub message: String,
}

impl AppErrorInfo {
    /// Creates a new error payload from a code and message.
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

/// IPC response envelope matching `{ ok: true, data: T } | { ok: false, error: AppErrorInfo }`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IpcResult<T> {
    /// Successful response carrying payload `T`.
    Ok(T),
    /// Failed response carrying a structured error.
    Err(AppErrorInfo),
}

impl<T> IpcResult<T> {
    /// Converts this envelope into a standard `Result`.
    pub fn into_result(self) -> Result<T, AppErrorInfo> {
        match self {
            Self::Ok(data) => Ok(data),
            Self::Err(error) => Err(error),
        }
    }
}

impl<T> From<Result<T, AppErrorInfo>> for IpcResult<T> {
    fn from(value: Result<T, AppErrorInfo>) -> Self {
        match value {
            Ok(data) => Self::Ok(data),
            Err(error) => Self::Err(error),
        }
    }
}

impl<T> From<IpcResult<T>> for Result<T, AppErrorInfo> {
    fn from(value: IpcResult<T>) -> Self {
        value.into_result()
    }
}

impl<T: Serialize> Serialize for IpcResult<T> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut s = serializer.serialize_struct("IpcResult", 2)?;
        match self {
            Self::Ok(data) => {
                s.serialize_field("ok", &true)?;
                s.serialize_field("data", data)?;
            }
            Self::Err(error) => {
                s.serialize_field("ok", &false)?;
                s.serialize_field("error", error)?;
            }
        }
        s.end()
    }
}

impl<'de, T: Deserialize<'de>> Deserialize<'de> for IpcResult<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct IpcResultVisitor<T>(std::marker::PhantomData<T>);

        impl<'de, T: Deserialize<'de>> Visitor<'de> for IpcResultVisitor<T> {
            type Value = IpcResult<T>;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter
                    .write_str("an IPC result object { ok: true, data } or { ok: false, error }")
            }

            fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
                let mut ok: Option<bool> = None;
                let mut data: Option<serde_json::Value> = None;
                let mut error: Option<serde_json::Value> = None;

                while let Some(key) = map.next_key::<String>()? {
                    match key.as_str() {
                        "ok" => {
                            if ok.is_some() {
                                return Err(de::Error::duplicate_field("ok"));
                            }
                            ok = Some(map.next_value()?);
                        }
                        "data" => {
                            if data.is_some() {
                                return Err(de::Error::duplicate_field("data"));
                            }
                            data = Some(map.next_value()?);
                        }
                        "error" => {
                            if error.is_some() {
                                return Err(de::Error::duplicate_field("error"));
                            }
                            error = Some(map.next_value()?);
                        }
                        _ => {
                            let _ = map.next_value::<de::IgnoredAny>()?;
                        }
                    }
                }

                match ok.ok_or_else(|| de::Error::missing_field("ok"))? {
                    true => {
                        if error.is_some() {
                            return Err(de::Error::custom(
                                "unexpected `error` field when `ok` is true",
                            ));
                        }
                        let raw = data.ok_or_else(|| de::Error::missing_field("data"))?;
                        let parsed = T::deserialize(raw).map_err(de::Error::custom)?;
                        Ok(IpcResult::Ok(parsed))
                    }
                    false => {
                        if data.is_some() {
                            return Err(de::Error::custom(
                                "unexpected `data` field when `ok` is false",
                            ));
                        }
                        let raw = error.ok_or_else(|| de::Error::missing_field("error"))?;
                        let parsed = AppErrorInfo::deserialize(raw).map_err(de::Error::custom)?;
                        Ok(IpcResult::Err(parsed))
                    }
                }
            }
        }

        deserializer.deserialize_map(IpcResultVisitor(std::marker::PhantomData))
    }
}
