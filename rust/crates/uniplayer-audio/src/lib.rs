//! Cross-platform audio backend, DSP primitives, and HLS playlist parser for UniPlayer v4.
//!
//! Mobile targets (Android Media3/ExoPlayer and future iOS `AVPlayer`) compile this crate with
//! default features and drive playback through [`ExternalAudioBackend`] and [`ExternalAudioHandle`].
//! Desktop targets enable the `desktop-audio` feature to pull in `symphonia` decoding and `cpal`
//! output via [`DesktopAudioBackend`].

pub mod bridge;
#[cfg(feature = "desktop-audio")]
pub mod desktop;
pub mod dsp;
pub mod hls;

pub use bridge::{
    DEFAULT_COMMAND_CAPACITY, DEFAULT_EVENT_CAPACITY, ExternalAudioBackend, ExternalAudioHandle,
};
#[cfg(feature = "desktop-audio")]
pub use desktop::{AudioOutputDevice, DesktopAudioBackend, list_output_devices};
pub use dsp::{
    BiquadFilter, CrossfadeCurve, CrossfadeState, EQ_BANDS, EQ_Q, FFT_BANDS, FFT_SIZE, FftAnalyzer,
    LoudnessNormalizer, TenBandEq, volume_gain,
};
pub use hls::{
    HlsByteRange, HlsInitSegment, HlsMediaPlaylist, HlsParseError, HlsPlaylist, HlsSegment,
    HlsVariant, best_variant, parse_byte_range, parse_playlist,
};
