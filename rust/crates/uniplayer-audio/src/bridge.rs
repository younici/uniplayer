//! Command/event bridge backing external platform audio engines (Android Media3/ExoPlayer, iOS `AVPlayer`).
//!
//! [`ExternalAudioBackend`] implements [`uniplayer_core::AudioBackend`] by forwarding commands into
//! a bounded queue consumed by the platform plugin via [`ExternalAudioHandle`], while the plugin
//! publishes playback and remote-control events back onto a broadcast channel.

use async_trait::async_trait;
use tokio::sync::{Mutex, broadcast, mpsc};
use uniplayer_core::{AudioBackend, AudioCommand, AudioEvent, CoreError};

/// Default bounded capacity for pending commands sent to the platform audio host.
pub const DEFAULT_COMMAND_CAPACITY: usize = 64;

/// Default capacity for the broadcast channel carrying [`AudioEvent`] updates.
pub const DEFAULT_EVENT_CAPACITY: usize = 128;

/// [`AudioBackend`] implementation that delegates playback to an external OS media player.
#[derive(Debug, Clone)]
pub struct ExternalAudioBackend {
    cmd_tx: mpsc::Sender<AudioCommand>,
    event_tx: broadcast::Sender<AudioEvent>,
    name: &'static str,
}

impl ExternalAudioBackend {
    /// Creates a new backend/handle pair using the default command and event queue capacities.
    #[must_use]
    pub fn new(name: &'static str) -> (Self, ExternalAudioHandle) {
        Self::with_capacity(name, DEFAULT_COMMAND_CAPACITY, DEFAULT_EVENT_CAPACITY)
    }

    /// Creates a new backend/handle pair with explicit command and event channel capacities.
    #[must_use]
    pub fn with_capacity(
        name: &'static str,
        command_capacity: usize,
        event_capacity: usize,
    ) -> (Self, ExternalAudioHandle) {
        let cmd_cap = command_capacity.max(1);
        let event_cap = event_capacity.max(1);
        let (cmd_tx, cmd_rx) = mpsc::channel(cmd_cap);
        let (event_tx, _) = broadcast::channel(event_cap);
        let backend = Self {
            cmd_tx,
            event_tx: event_tx.clone(),
            name,
        };
        let handle = ExternalAudioHandle {
            cmd_rx: Mutex::new(cmd_rx),
            event_tx,
        };
        (backend, handle)
    }

    /// Attempts to enqueue a command without awaiting queue capacity.
    pub fn try_send(&self, cmd: AudioCommand) -> Result<(), CoreError> {
        self.cmd_tx.try_send(cmd).map_err(|err| match err {
            mpsc::error::TrySendError::Full(_) => {
                CoreError::Unavailable(format!("{} command queue is full", self.name))
            }
            mpsc::error::TrySendError::Closed(_) => {
                CoreError::Unavailable(format!("{} backend is disconnected", self.name))
            }
        })
    }
}

#[async_trait]
impl AudioBackend for ExternalAudioBackend {
    async fn send(&self, cmd: AudioCommand) -> Result<(), CoreError> {
        self.cmd_tx
            .send(cmd)
            .await
            .map_err(|_| CoreError::Unavailable(format!("{} backend is disconnected", self.name)))
    }

    fn subscribe(&self) -> broadcast::Receiver<AudioEvent> {
        self.event_tx.subscribe()
    }

    fn backend_name(&self) -> &'static str {
        self.name
    }
}

/// Host-side handle consumed by a Tauri Android / UniFFI Swift plugin to drive the platform player.
#[derive(Debug)]
pub struct ExternalAudioHandle {
    cmd_rx: Mutex<mpsc::Receiver<AudioCommand>>,
    event_tx: broadcast::Sender<AudioEvent>,
}

impl ExternalAudioHandle {
    /// Waits for the next [`AudioCommand`] dispatched by `uniplayer-core`.
    ///
    /// Returns `None` once all [`ExternalAudioBackend`] senders have been dropped.
    pub async fn recv_command(&self) -> Option<AudioCommand> {
        let mut rx = self.cmd_rx.lock().await;
        rx.recv().await
    }

    /// Attempts to dequeue the next [`AudioCommand`] without waiting.
    ///
    /// Returns `None` when the queue is empty, closed, or currently locked by another consumer.
    pub fn try_recv_command(&self) -> Option<AudioCommand> {
        let mut rx = self.cmd_rx.try_lock().ok()?;
        rx.try_recv().ok()
    }

    /// Publishes an [`AudioEvent`] reported by the platform player to all active subscribers.
    ///
    /// Returns the number of subscribers that received the event (`0` if nobody is subscribed).
    pub fn emit_event(&self, event: AudioEvent) -> usize {
        self.event_tx.send(event).unwrap_or(0)
    }

    /// Returns the current number of active [`AudioEvent`] subscribers.
    #[must_use]
    pub fn subscriber_count(&self) -> usize {
        self.event_tx.receiver_count()
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use uniplayer_core::{AudioTrackMeta, RemoteMediaAction};
    use uniplayer_types::{ErrorCode, StreamProtocol};

    fn sample_meta() -> AudioTrackMeta {
        AudioTrackMeta {
            id: 101,
            title: "Night Drive".into(),
            artist: "UniPlayer".into(),
            artwork_url: Some("https://example.com/art.jpg".into()),
            duration_ms: 210_000,
        }
    }

    #[tokio::test]
    async fn command_and_event_roundtrip() {
        let (backend, handle) = ExternalAudioBackend::new("android-media3");
        assert_eq!(backend.backend_name(), "android-media3");
        let mut rx = backend.subscribe();
        assert_eq!(handle.subscriber_count(), 1);

        backend
            .send(AudioCommand::Load {
                url: "https://example.com/stream.m3u8".into(),
                protocol: StreamProtocol::Hls,
                start_at_sec: 12.5,
                autoplay: true,
                meta: sample_meta(),
            })
            .await
            .unwrap();
        backend.send(AudioCommand::Play).await.unwrap();
        backend
            .send(AudioCommand::Seek { position_sec: 30.0 })
            .await
            .unwrap();

        let cmd1 = handle.recv_command().await.unwrap();
        assert!(matches!(
            cmd1,
            AudioCommand::Load {
                protocol: StreamProtocol::Hls,
                autoplay: true,
                ..
            }
        ));
        assert!(matches!(
            handle.recv_command().await.unwrap(),
            AudioCommand::Play
        ));
        assert!(matches!(
            handle.recv_command().await.unwrap(),
            AudioCommand::Seek { position_sec } if (position_sec - 30.0).abs() < f64::EPSILON
        ));

        assert_eq!(handle.emit_event(AudioEvent::Playing), 1);
        assert_eq!(
            handle.emit_event(AudioEvent::Time { position_sec: 30.5 }),
            1
        );
        assert_eq!(
            handle.emit_event(AudioEvent::Duration {
                duration_sec: 210.0
            }),
            1
        );
        assert_eq!(
            handle.emit_event(AudioEvent::RemoteAction(RemoteMediaAction::Next)),
            1
        );
        assert_eq!(
            handle.emit_event(AudioEvent::Error {
                code: ErrorCode::Offline,
                message: "network lost".into(),
            }),
            1
        );
        assert_eq!(handle.emit_event(AudioEvent::Ended), 1);

        assert!(matches!(rx.recv().await.unwrap(), AudioEvent::Playing));
        assert!(matches!(
            rx.recv().await.unwrap(),
            AudioEvent::Time { position_sec } if (position_sec - 30.5).abs() < f64::EPSILON
        ));
        assert!(matches!(
            rx.recv().await.unwrap(),
            AudioEvent::Duration { duration_sec } if (duration_sec - 210.0).abs() < f64::EPSILON
        ));
        assert!(matches!(
            rx.recv().await.unwrap(),
            AudioEvent::RemoteAction(RemoteMediaAction::Next)
        ));
        assert!(matches!(
            rx.recv().await.unwrap(),
            AudioEvent::Error {
                code: ErrorCode::Offline,
                ..
            }
        ));
        assert!(matches!(rx.recv().await.unwrap(), AudioEvent::Ended));
    }

    #[tokio::test]
    async fn send_errors_after_handle_dropped() {
        let (backend, handle) = ExternalAudioBackend::new("ios-avplayer");
        drop(handle);

        let err = backend.send(AudioCommand::Pause).await.unwrap_err();
        assert_eq!(err.code(), ErrorCode::Unavailable);

        let try_err = backend.try_send(AudioCommand::Play).unwrap_err();
        assert_eq!(try_err.code(), ErrorCode::Unavailable);
    }

    #[test]
    fn try_recv_returns_none_when_empty() {
        let (backend, handle) = ExternalAudioBackend::new("android-media3");
        assert!(handle.try_recv_command().is_none());
        backend.try_send(AudioCommand::Pause).unwrap();
        assert!(matches!(
            handle.try_recv_command(),
            Some(AudioCommand::Pause)
        ));
        assert!(handle.try_recv_command().is_none());
    }

    #[tokio::test]
    async fn multiple_subscribers_receive_broadcast() {
        let (backend, handle) = ExternalAudioBackend::new("android-media3");
        let mut rx1 = backend.subscribe();
        let mut rx2 = backend.subscribe();
        assert_eq!(handle.emit_event(AudioEvent::Paused), 2);
        assert!(matches!(rx1.recv().await.unwrap(), AudioEvent::Paused));
        assert!(matches!(rx2.recv().await.unwrap(), AudioEvent::Paused));
    }

    #[test]
    fn emit_without_subscribers_is_silent() {
        let (_backend, handle) = ExternalAudioBackend::new("android-media3");
        assert_eq!(handle.subscriber_count(), 0);
        assert_eq!(handle.emit_event(AudioEvent::Stopped), 0);
    }
}
