//! Discord Rich Presence over the desktop client's local IPC socket.

use std::{io, sync::Arc, time::Duration};

use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::watch;
use tokio::time::{Instant, sleep, sleep_until, timeout};
use uniplayer_types::{
    AppErrorInfo, ArtworkSize, ErrorCode, IpcResult, PlayerInfo, artwork, is_local_track,
};
use url::Url;

// Discord displays the name and icon of the registered UniPlayer application.
const CLIENT_ID: &str = "1587938436093054978";
const RETRY: Duration = Duration::from_secs(15);
const UPDATE_GAP: Duration = Duration::from_secs(4);
const IO_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_FRAME: usize = 64 * 1024;
const MAX_URL_LEN: usize = 2048;
const MAX_BUTTON_LABEL_UTF16: usize = 32;

const HANDSHAKE: u32 = 0;
const FRAME: u32 = 1;
const CLOSE: u32 = 2;
const PING: u32 = 3;
const PONG: u32 = 4;

struct Status {
    enabled: bool,
    activity: Option<Arc<Value>>,
}

impl Status {
    fn active(&self) -> bool {
        self.enabled && self.activity.is_some()
    }
}

/// Retains only the latest song so the IPC worker never queues up obsolete track changes.
pub(super) struct Presence(watch::Sender<Status>);

impl Presence {
    /// Start the worker under Tauri's Tokio runtime. It sleeps until a track is actually playing.
    pub(super) fn new(enabled: bool) -> Self {
        let (tx, rx) = watch::channel(Status {
            enabled,
            activity: None,
        });
        tokio::spawn(run(rx, connect, RETRY, UPDATE_GAP));
        Self(tx)
    }

    /// Enabling mid-track should publish the current song without waiting for another player event.
    pub(super) fn set_enabled(&self, enabled: bool) {
        self.0.send_if_modified(|state| {
            let changed = state.enabled != enabled;
            state.enabled = enabled;
            changed
        });
    }

    /// Accept the shared player event and optional localized labels without doing any socket I/O.
    pub(super) fn update(&self, args: Vec<Value>) -> IpcResult<Value> {
        let mut args = args.into_iter();
        let Ok(info) = serde_json::from_value::<PlayerInfo>(args.next().unwrap_or_default()) else {
            // A broken report must not keep the previous song visible or restore it on reconnect.
            self.0.send_if_modified(|s| s.activity.take().is_some());
            return IpcResult::Err(AppErrorInfo::new(
                ErrorCode::Unknown,
                "invalid player:state",
            ));
        };
        let next = activity(info, &args.next().unwrap_or_default()).map(Arc::new);
        self.0.send_if_modified(move |s| {
            if s.activity == next {
                return false;
            }
            s.activity = next;
            true
        });
        IpcResult::Ok(Value::Null)
    }
}

// Clamp text to `max_utf16` UTF-16 code units without splitting a Unicode scalar value.
fn clamp_utf16(text: &str, max_utf16: usize) -> String {
    let mut used = 0usize;
    text.trim()
        .chars()
        .take_while(|c| {
            let width = c.len_utf16();
            if used + width > max_utf16 {
                return false;
            }
            used += width;
            true
        })
        .collect()
}

// Discord limits text fields to 128 UTF-16 code units. Keep a complete code point at the boundary.
fn field(text: &str) -> String {
    let mut out = clamp_utf16(text, 128);
    if out.chars().count() == 1 {
        out.push(' ');
    }
    out
}

// Discord rejects or truncates overly long button labels; clamp to 32 UTF-16 code units with a non-empty fallback.
fn button_label(raw: Option<&str>, fallback: &str) -> String {
    let clamped = raw
        .map(|s| clamp_utf16(s, MAX_BUTTON_LABEL_UTF16))
        .unwrap_or_default();
    if clamped.is_empty() {
        clamp_utf16(fallback, MAX_BUTTON_LABEL_UTF16)
    } else {
        clamped
    }
}

// A public profile must never include a local path, credentials, a private share link, a signed query, or an oversized URL.
fn public_url(raw: &str, cover: bool) -> Option<String> {
    if raw.len() > MAX_URL_LEN {
        return None;
    }
    let mut url = Url::parse(raw).ok()?;
    if url.scheme() != "https"
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port().is_some()
    {
        return None;
    }
    let host = url.domain()?;
    if cover {
        if !host.ends_with(".sndcdn.com") {
            return None;
        }
    } else if !matches!(host, "soundcloud.com" | "www.soundcloud.com")
        || url.path().trim_matches('/').split('/').count() != 2
    {
        return None;
    }
    url.set_query(None);
    url.set_fragment(None);
    let out: String = url.into();
    if out.len() > MAX_URL_LEN {
        return None;
    }
    Some(out)
}

fn activity(info: PlayerInfo, labels: &Value) -> Option<Value> {
    let track = info
        .track
        .filter(|t| info.playing && !t.title.trim().is_empty())?;
    let title = field(&track.title);
    let name = button_label(labels["appName"].as_str(), "UniPlayer");
    let mut data = json!({"type": 2, "details": title});
    if !track.artist.trim().is_empty() {
        data["state"] = json!(field(&track.artist));
    }
    if let Some(start) = info.started_at.filter(|&v| v > 0) {
        data["timestamps"] = json!({"start": start});
        if let Some(end) = info
            .duration_ms
            .filter(|&d| d > 0)
            .and_then(|d| start.checked_add(d))
        {
            data["timestamps"]["end"] = json!(end);
        }
    }
    let mut buttons = Vec::new();
    if !is_local_track(track.id) {
        if let Some(url) = track
            .artwork_url
            .as_deref()
            .and_then(|u| public_url(u, true))
        {
            data["assets"] = json!({"large_image": artwork(Some(&url), ArtworkSize::T500x500), "large_text": title});
        }
        if let Some(url) = track
            .permalink_url
            .as_deref()
            .and_then(|u| public_url(u, false))
        {
            let label = button_label(labels["openOnSoundCloud"].as_str(), "Open on SoundCloud");
            buttons.push(json!({"label": label, "url": url}));
        }
    }
    buttons.push(
        json!({"label": name, "url": "https://github.com/younici/uniplayer/releases/latest"}),
    );
    data["buttons"] = Value::Array(buttons);
    Some(data)
}

#[cfg(windows)]
async fn connect() -> io::Result<tokio::net::windows::named_pipe::NamedPipeClient> {
    use tokio::net::windows::named_pipe::ClientOptions;
    // SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION prevents a rogue pipe server from impersonating the client.
    const SECURITY_SQOS_PRESENT_IDENTIFICATION: u32 = 0x0010_0000 | 0x0001_0000;
    for n in 0..10 {
        let mut opts = ClientOptions::new();
        opts.security_qos_flags(SECURITY_SQOS_PRESENT_IDENTIFICATION);
        if let Ok(pipe) = opts.open(format!(r"\\?\pipe\discord-ipc-{n}")) {
            return Ok(pipe);
        }
    }
    Err(io::ErrorKind::NotFound.into())
}

#[cfg(unix)]
fn current_uid() -> Option<u32> {
    tokio::net::UnixStream::pair()
        .ok()
        .and_then(|(a, _)| a.peer_cred().ok())
        .map(|c| c.uid())
}

#[cfg(unix)]
async fn connect() -> io::Result<tokio::net::UnixStream> {
    use std::path::PathBuf;
    // Match Discord's runtime directory selection. Only use shared /tmp as a last resort.
    let base = ["XDG_RUNTIME_DIR", "TMPDIR", "TMP", "TEMP"]
        .into_iter()
        .filter_map(std::env::var_os)
        .map(PathBuf::from)
        .find(|path| path.is_absolute())
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    #[cfg(target_os = "linux")]
    let dirs = [
        base.clone(),
        base.join("app/com.discordapp.Discord"),
        base.join("snap.discord"),
    ];
    #[cfg(not(target_os = "linux"))]
    let dirs = [base];
    let me = current_uid();
    for dir in dirs {
        for n in 0..10 {
            if let Ok(socket) =
                tokio::net::UnixStream::connect(dir.join(format!("discord-ipc-{n}"))).await
            {
                // Reject sockets owned by a different OS user before sending any IPC handshake.
                let peer_uid = socket.peer_cred().ok().map(|c| c.uid());
                if me.is_some() && peer_uid != me {
                    continue;
                }
                return Ok(socket);
            }
        }
    }
    Err(io::ErrorKind::NotFound.into())
}

async fn write_packet(
    writer: &mut (impl AsyncWrite + Unpin),
    op: u32,
    body: &[u8],
) -> io::Result<()> {
    if body.len() > MAX_FRAME {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "outbound frame too large",
        ));
    }
    let len = u32::try_from(body.len()).map_err(|_| io::ErrorKind::InvalidInput)?;
    let mut packet = Vec::with_capacity(8 + body.len());
    packet.extend_from_slice(&op.to_le_bytes());
    packet.extend_from_slice(&len.to_le_bytes());
    packet.extend_from_slice(body);
    timeout(IO_TIMEOUT, async {
        writer.write_all(&packet).await?;
        writer.flush().await
    })
    .await?
}

async fn read_packet(reader: &mut (impl AsyncRead + Unpin)) -> io::Result<(u32, Vec<u8>)> {
    let op = reader.read_u32_le().await?;
    let len = reader.read_u32_le().await? as usize;
    if len > MAX_FRAME {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut body = vec![0; len];
    reader.read_exact(&mut body).await?;
    Ok((op, body))
}

async fn set_activity(
    writer: &mut (impl AsyncWrite + Unpin),
    activity: Option<&Value>,
) -> io::Result<()> {
    let body = json!({
        "cmd": "SET_ACTIVITY",
        "args": { "pid": std::process::id(), "activity": activity },
        "nonce": rand::random::<u64>().to_string()
    });
    write_packet(writer, FRAME, &serde_json::to_vec(&body)?).await
}

async fn session(
    mut stream: impl AsyncRead + AsyncWrite + Unpin,
    state: &mut watch::Receiver<Status>,
    next_send: &mut Instant,
    gap: Duration,
) -> io::Result<()> {
    let hello = json!({"v": 1, "client_id": CLIENT_ID});
    write_packet(&mut stream, HANDSHAKE, &serde_json::to_vec(&hello)?).await?;
    let (mut reader, mut writer) = tokio::io::split(stream);
    let mut ready = false;
    let deadline = Instant::now() + IO_TIMEOUT;
    let mut sent = None;
    loop {
        // A watch notification must not cancel a partially read IPC header or body.
        let incoming = read_packet(&mut reader);
        tokio::pin!(incoming);
        let (op, body) = loop {
            let wanted = {
                let s = state.borrow_and_update();
                if s.enabled { s.activity.clone() } else { None }
            };
            if wanted.is_none() || state.has_changed().is_err() {
                if sent.is_some() {
                    set_activity(&mut writer, None).await?;
                }
                return Ok(());
            }
            tokio::select! {
                biased;
                _ = state.changed() => continue,
                packet = &mut incoming => break packet?,
                _ = sleep_until(deadline), if !ready => return Err(io::ErrorKind::TimedOut.into()),
                _ = sleep_until(*next_send), if ready && sent != wanted => {
                    set_activity(&mut writer, wanted.as_deref()).await?;
                    sent = wanted;
                    *next_send = Instant::now() + gap;
                }
            }
        };
        match op {
            PING => write_packet(&mut writer, PONG, &body).await?,
            CLOSE => return Err(io::ErrorKind::ConnectionAborted.into()),
            FRAME => {
                let message: Value = serde_json::from_slice(&body)?;
                match message["evt"].as_str() {
                    Some("READY") if message["cmd"] == "DISPATCH" => ready = true,
                    Some("ERROR") => return Err(io::ErrorKind::InvalidData.into()),
                    _ => {}
                }
            }
            _ => {}
        }
    }
}

async fn run<S, F>(
    mut state: watch::Receiver<Status>,
    open: impl Fn() -> F,
    retry: Duration,
    gap: Duration,
) where
    S: AsyncRead + AsyncWrite + Unpin,
    F: Future<Output = io::Result<S>>,
{
    // Rapid skips can pass through a loading state and reopen the socket. Keep the limit across sessions.
    let mut next_send = Instant::now();
    while state.wait_for(Status::active).await.is_ok() {
        if state.has_changed().is_err() {
            return;
        }
        let result = match timeout(IO_TIMEOUT, open()).await {
            Ok(Ok(stream)) => session(stream, &mut state, &mut next_send, gap).await,
            Ok(Err(e)) => Err(e),
            Err(e) => Err(e.into()),
        };
        if let Err(err) = result {
            // Discord may be closed or restarting. Never log a frame, as it can contain profile data.
            tracing::debug!(kind = ?err.kind(), "Discord IPC unavailable");
            tokio::select! {
                _ = sleep(retry) => {}
                _ = state.wait_for(|s| !s.active()) => {}
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use tokio::io::{DuplexStream, duplex};
    use uniplayer_types::LOCAL_TRACK_BASE;

    fn song(title: &str) -> Value {
        json!({
            "track": {
                "id": 7, "title": title, "artist": "Группа",
                "artworkUrl": "https://i1.sndcdn.com/art-large.jpg?private=1",
                "permalinkUrl": "https://soundcloud.com/artist/track?token=private#fragment"
            },
            "playing": true, "startedAt": 1700000000000_u64, "durationMs": 100000
        })
    }

    #[test]
    fn listening_activity_has_progress_localized_buttons_and_public_artwork() {
        let labels = json!({"appName":"UniPlayer", "openOnSoundCloud":"Открыть на SoundCloud"});
        let data = activity(serde_json::from_value(song("Трек")).unwrap(), &labels).unwrap();
        assert_eq!(data["type"], 2);
        assert_eq!(data["details"], "Трек");
        assert_eq!(data["state"], "Группа");
        assert_eq!(
            data["timestamps"],
            json!({"start":1700000000000_u64,"end":1700000100000_u64})
        );
        assert_eq!(
            data["assets"]["large_image"],
            "https://i1.sndcdn.com/art-t500x500.jpg"
        );
        assert_eq!(data["buttons"][0]["label"], "Открыть на SoundCloud");
        assert_eq!(
            data["buttons"][0]["url"],
            "https://soundcloud.com/artist/track"
        );
        assert_eq!(data["buttons"][1]["label"], "UniPlayer");
        assert!(!data.to_string().contains("private"));
    }

    #[test]
    fn local_files_and_private_links_never_supply_discord_urls() {
        let mut local = song("Я");
        local["track"]["id"] = json!(LOCAL_TRACK_BASE);
        let data = activity(serde_json::from_value(local).unwrap(), &Value::Null).unwrap();
        assert!(data.get("assets").is_none());
        assert_eq!(data["buttons"].as_array().unwrap().len(), 1);
        assert_eq!(data["details"], "Я ");
        assert_eq!(field(&"🎵".repeat(100)), "🎵".repeat(64));
        for url in [
            "file:///Users/user/music.jpg",
            "https://soundcloud.com/name/song/s-private",
            "https://user:pass@soundcloud.com/name/song",
            "https://i1.sndcdn.com.example.com/cover.jpg",
            "http://127.0.0.1/audio",
        ] {
            assert!(public_url(url, true).is_none() && public_url(url, false).is_none());
        }
        assert!(activity(serde_json::from_value(song("  ")).unwrap(), &Value::Null).is_none());
    }

    #[test]
    fn invalid_report_cannot_restore_an_old_track_on_enable() {
        let (tx, rx) = watch::channel(Status {
            enabled: true,
            activity: None,
        });
        let presence = Presence(tx);
        presence.update(vec![song("Previous")]);
        assert!(rx.borrow().active());
        presence.set_enabled(false);
        let invalid = json!({"track": {}, "playing": true});
        assert!(matches!(presence.update(vec![invalid]), IpcResult::Err(_)));
        presence.set_enabled(true);
        assert!(!rx.borrow().active());
        presence.update(vec![song("Current")]);
        assert!(rx.borrow().active());
    }

    async fn command(peer: &mut DuplexStream, expected_op: u32) -> Value {
        let (op, body) = read_packet(peer).await.unwrap();
        assert_eq!(op, expected_op);
        serde_json::from_slice(&body).unwrap()
    }

    async fn ready(peer: &mut DuplexStream) {
        assert_eq!(
            command(peer, 0).await,
            json!({"v": 1, "client_id": "1587938436093054978"})
        );
        // A ping before READY must get a pong without disclosing the song.
        write_packet(peer, 3, b"123").await.unwrap();
        assert_eq!(command(peer, 4).await, 123);
        write_packet(peer, 1, br#"{"cmd":"DISPATCH","evt":"READY"}"#)
            .await
            .unwrap();
    }

    async fn published(peer: &mut DuplexStream) -> Value {
        let msg = command(peer, 1).await;
        assert_eq!(msg["cmd"], "SET_ACTIVITY");
        assert_eq!(msg["args"]["pid"], std::process::id());
        assert!(msg["nonce"].is_string());
        msg["args"].get("activity").unwrap().clone()
    }

    #[tokio::test]
    async fn worker_reconnects_coalesces_and_clears_on_disable_and_pause() {
        let (tx, rx) = watch::channel(Status {
            enabled: false,
            activity: None,
        });
        let presence = Presence(tx);
        let (peers, mut clients) = tokio::sync::mpsc::unbounded_channel();
        let open = move || {
            let (socket, peer) = duplex(4096);
            peers.send(peer).unwrap();
            std::future::ready(Ok(socket))
        };
        let worker = tokio::spawn(run(rx, open, Duration::ZERO, Duration::from_millis(40)));
        timeout(Duration::from_secs(3), async {
            assert!(matches!(presence.update(vec![]), IpcResult::Err(_)));
            presence.update(vec![song("First")]);
            tokio::task::yield_now().await;
            assert!(clients.try_recv().is_err());
            presence.set_enabled(true);
            let mut peer = clients.recv().await.unwrap();
            ready(&mut peer).await;
            assert_eq!(published(&mut peer).await["details"], "First");
            // Discord restarts and playback moves on while the new handshake is in progress.
            drop(peer);
            let mut peer = clients.recv().await.unwrap();
            presence.update(vec![song("Skipped")]);
            ready(&mut peer).await;
            presence.update(vec![song("Current")]);
            assert_eq!(published(&mut peer).await["details"], "Current");
            presence.update(vec![song("Queued")]);
            presence.set_enabled(false);
            assert!(published(&mut peer).await.is_null());
            assert!(read_packet(&mut peer).await.is_err());
            assert!(clients.try_recv().is_err());
            presence.set_enabled(true);
            let mut peer = clients.recv().await.unwrap();
            ready(&mut peer).await;
            assert_eq!(published(&mut peer).await["details"], "Queued");
            presence.update(vec![json!({"track": null, "playing": false})]);
            assert!(published(&mut peer).await.is_null());
            drop(presence);
            worker.await.unwrap();
            assert!(clients.recv().await.is_none());
        })
        .await
        .expect("the mock IPC session timed out");
    }

    #[tokio::test]
    async fn rejects_oversized_packets_before_reading_the_body() {
        let (mut client, mut server) = duplex(16);
        server.write_u32_le(FRAME).await.unwrap();
        server.write_u32_le(u32::MAX).await.unwrap();
        drop(server);
        assert_eq!(
            read_packet(&mut client).await.unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
    }

    #[test]
    fn rejects_oversized_urls_and_clamps_or_falls_back_button_labels() {
        let long_cover = format!("https://i1.sndcdn.com/{}.jpg", "a".repeat(2048));
        let long_track = format!("https://soundcloud.com/artist/{}", "a".repeat(2048));
        assert!(public_url(&long_cover, true).is_none());
        assert!(public_url(&long_track, false).is_none());

        let emoji_label = "🎵".repeat(25);
        let data = activity(
            serde_json::from_value(song("Track")).unwrap(),
            &json!({"appName": "   ", "openOnSoundCloud": emoji_label}),
        )
        .unwrap();
        assert_eq!(data["buttons"][0]["label"], "🎵".repeat(16));
        assert_eq!(data["buttons"][1]["label"], "UniPlayer");

        let fallback = activity(
            serde_json::from_value(song("Track")).unwrap(),
            &json!({"appName": "A".repeat(48), "openOnSoundCloud": " \t "}),
        )
        .unwrap();
        assert_eq!(fallback["buttons"][0]["label"], "Open on SoundCloud");
        assert_eq!(fallback["buttons"][1]["label"], "A".repeat(32));
    }

    #[tokio::test]
    async fn rejects_oversized_outbound_packets() {
        let (mut client, _server) = duplex(16);
        let oversized = vec![b'a'; MAX_FRAME + 1];
        let err = write_packet(&mut client, FRAME, &oversized)
            .await
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn current_uid_matches_unix_socket_pair_peer_uid() {
        let (a, _b) = tokio::net::UnixStream::pair().unwrap();
        let peer_uid = a.peer_cred().unwrap().uid();
        assert_eq!(current_uid(), Some(peer_uid));
    }
}
