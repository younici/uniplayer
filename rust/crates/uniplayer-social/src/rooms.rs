//! Listening rooms client with streaming SSE updates, clock-offset estimation, exponential
//! reconnect backoff, and clean `tokio::sync::watch` cancellation.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use futures_util::StreamExt;
use reqwest::header::{ACCEPT, AUTHORIZATION, HeaderMap, HeaderName, HeaderValue, USER_AGENT};
use reqwest::{Method, StatusCode};
use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex, watch};
use tokio::task::JoinHandle;
use uniplayer_core::CoreError;
use uniplayer_store::JsonFile;
use uniplayer_types::{Room, RoomOp, RoomState, SocialTrack};

use crate::room_sync::clock_offset_median;
use crate::social::{
    RequestOpts, SECRET_ACCOUNT_SESSION, SECRET_SOCIAL, SECRET_SUBSCRIPTION_TOKEN, SocialClient,
    encode_path_segment, now_unix_ms,
};
use crate::sse::SseParser;

const CLOCK_SAMPLES: usize = 5;
const CLOCK_TIMEOUT: Duration = Duration::from_secs(5);
const STREAM_IDLE_TIMEOUT: Duration = Duration::from_secs(75);
const INITIAL_BACKOFF_MS: u64 = 1_000;
const MAX_BACKOFF_MS: u64 = 10_000;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct SavedRoom {
    #[serde(default)]
    id: String,
}

/// Parameters for creating a new listening room (`room:create`).
#[derive(Debug, Clone)]
pub struct CreateRoomRequest {
    /// Wait for all members to buffer each track before starting playback.
    pub start_together: bool,
    /// Friend codes to invite immediately after creating the room.
    pub invite: Vec<String>,
    /// Currently playing track, if any.
    pub track: Option<SocialTrack>,
    /// Current playback position in seconds.
    pub position: f64,
    /// Whether playback is currently advancing.
    pub playing: bool,
}

/// Optional server feedback returned by [`RoomManager::do_op`] (`room:do`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomOpResult {
    /// For `suggest` / `suggestList`: `"suggested"` or `"already"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<String>,
}

struct RoomControl {
    stream_task: Option<JoinHandle<()>>,
}

/// Manages the active listening room, its SSE stream, clock offset, and state broadcasts.
pub struct RoomManager {
    social: Arc<SocialClient>,
    saved: JsonFile<SavedRoom>,
    state_tx: watch::Sender<RoomState>,
    cancel_tx: watch::Sender<u64>,
    control: Mutex<RoomControl>,
}

impl RoomManager {
    /// Creates a new [`RoomManager`] persisting the last room ID at `saved_path`.
    pub fn new(social: Arc<SocialClient>, saved_path: impl Into<PathBuf>) -> Self {
        let initial = RoomState {
            room: None,
            me: String::new(),
            offset: 0,
            connected: false,
            closed: false,
        };
        let (state_tx, _) = watch::channel(initial);
        let (cancel_tx, _) = watch::channel(0_u64);
        Self {
            social,
            saved: JsonFile::new(saved_path, SavedRoom::default()),
            state_tx,
            cancel_tx,
            control: Mutex::new(RoomControl { stream_task: None }),
        }
    }

    /// Returns a cloned snapshot of the current [`RoomState`] (`room:state`).
    #[must_use]
    pub fn state(&self) -> RoomState {
        self.state_tx.borrow().clone()
    }

    /// Subscribes to live [`RoomState`] updates.
    #[must_use]
    pub fn subscribe(&self) -> watch::Receiver<RoomState> {
        self.state_tx.subscribe()
    }

    fn room_id(&self) -> String {
        self.state_tx
            .borrow()
            .room
            .as_ref()
            .map(|r| r.id.clone())
            .unwrap_or_default()
    }

    fn need_room_id(&self) -> Result<String, CoreError> {
        let id = self.room_id();
        if id.is_empty() {
            return Err(CoreError::NotFound("not in a room".to_string()));
        }
        Ok(id)
    }

    fn remember(&self, id: Option<&str>) {
        self.saved.update(|s| {
            s.id = id.unwrap_or_default().to_string();
        });
        self.saved.flush();
    }

    /// Applies `room` only if it is newer than the currently cached snapshot for the same room ID.
    fn take_room(&self, room: Room) {
        self.state_tx.send_if_modified(|st| {
            if let Some(ref current) = st.room {
                if current.id == room.id && room.version < current.version {
                    return false;
                }
            }
            st.room = Some(room);
            st.closed = false;
            true
        });
    }

    fn set_connected(&self, connected: bool) {
        self.state_tx.send_if_modified(|st| {
            if st.connected == connected {
                return false;
            }
            st.connected = connected;
            true
        });
    }

    fn set_me(&self, me: String) {
        if me.is_empty() {
            return;
        }
        self.state_tx.send_if_modified(|st| {
            if st.me == me {
                return false;
            }
            st.me = me;
            true
        });
    }

    fn set_offset(&self, offset: i64) {
        self.state_tx.send_if_modified(|st| {
            if st.offset == offset {
                return false;
            }
            st.offset = offset;
            true
        });
    }

    async fn ended(&self, closed: bool) {
        let next = self.cancel_tx.borrow().wrapping_add(1);
        let _ = self.cancel_tx.send(next);
        if let Some(task) = self.control.lock().await.stream_task.take() {
            task.abort();
        }
        self.state_tx.send_modify(|st| {
            st.room = None;
            st.connected = false;
            st.closed = closed;
        });
        self.remember(None);
    }

    async fn connect(&self, id: String) {
        let mut ctrl = self.control.lock().await;
        // The first room has no receiver yet, so its generation must survive until subscribe.
        let generation = self.cancel_tx.borrow().wrapping_add(1);
        self.cancel_tx.send_replace(generation);
        if let Some(prev) = ctrl.stream_task.take() {
            prev.abort();
        }
        self.remember(Some(&id));

        let social = Arc::clone(&self.social);
        let state_tx = self.state_tx.clone();
        let saved = self.saved.clone();
        let mut cancel_rx = self.cancel_tx.subscribe();
        let cancel_tx = self.cancel_tx.clone();

        ctrl.stream_task = Some(tokio::spawn(async move {
            run_room_stream(
                id,
                generation,
                social,
                state_tx,
                saved,
                cancel_tx,
                &mut cancel_rx,
            )
            .await;
        }));
    }

    /// Creates a new room, starts streaming its events, and invites requested friends (`room:create`).
    pub async fn create(&self, req: CreateRoomRequest) -> Result<Room, CoreError> {
        let room: Room = self
            .social
            .api_json(
                Method::POST,
                "/v1/rooms",
                RequestOpts {
                    body: Some(serde_json::json!({
                        "startTogether": req.start_together,
                        "track": req.track,
                        "position": req.position,
                        "playing": req.playing,
                    })),
                    ..RequestOpts::default()
                },
            )
            .await?;
        if let Ok(st) = self.social.status().await {
            if let Some(profile) = st.profile {
                self.set_me(profile.code);
            }
        }
        self.take_room(room.clone());
        self.connect(room.id.clone()).await;
        if !req.invite.is_empty() {
            self.invite(&req.invite).await?;
        }
        Ok(room)
    }

    /// Invites friend codes into the active room (`room:invite`).
    pub async fn invite(&self, codes: &[String]) -> Result<(), CoreError> {
        let id = self.need_room_id()?;
        let room: Room = self
            .social
            .api_json(
                Method::POST,
                &format!("/v1/rooms/{}/invite", encode_path_segment(&id)),
                RequestOpts {
                    body: Some(serde_json::json!({ "to": codes })),
                    ..RequestOpts::default()
                },
            )
            .await?;
        self.take_room(room);
        Ok(())
    }

    /// Joins an existing listening room and starts streaming its events (`room:join`).
    pub async fn join(&self, room_id: &str) -> Result<Room, CoreError> {
        let room: Room = self
            .social
            .api_json(
                Method::POST,
                &format!("/v1/rooms/{}/join", encode_path_segment(room_id)),
                RequestOpts::default(),
            )
            .await?;
        if let Ok(st) = self.social.status().await {
            if let Some(profile) = st.profile {
                self.set_me(profile.code);
            }
        }
        self.take_room(room.clone());
        self.connect(room.id.clone()).await;
        Ok(room)
    }

    /// Leaves the active listening room and cancels its event stream (`room:leave`).
    pub async fn leave(&self) -> Result<(), CoreError> {
        let id = self.room_id();
        self.ended(false).await;
        if !id.is_empty() {
            let _ = self
                .social
                .api_empty(
                    Method::POST,
                    &format!("/v1/rooms/{}/leave", encode_path_segment(&id)),
                    RequestOpts::default(),
                )
                .await;
        }
        Ok(())
    }

    /// Sends a [`RoomOp`] to the active room and optimistically applies the returned snapshot (`room:do`).
    pub async fn do_op(&self, op: RoomOp) -> Result<RoomOpResult, CoreError> {
        let id = self.need_room_id()?;
        #[derive(Deserialize)]
        struct DoResp {
            #[serde(default)]
            result: Option<String>,
            room: Room,
        }
        let body = serde_json::to_value(&op).map_err(|e| CoreError::Other(e.to_string()))?;
        let resp: DoResp = self
            .social
            .api_json(
                Method::POST,
                &format!("/v1/rooms/{}/do", encode_path_segment(&id)),
                RequestOpts {
                    body: Some(body),
                    ..RequestOpts::default()
                },
            )
            .await?;
        self.take_room(resp.room);
        Ok(RoomOpResult {
            result: resp.result,
        })
    }

    /// Fetches the full track history played in the active room (`room:history`).
    pub async fn history(&self) -> Result<Vec<SocialTrack>, CoreError> {
        let id = self.need_room_id()?;
        #[derive(Deserialize)]
        struct HistoryItem {
            track: SocialTrack,
        }
        #[derive(Deserialize)]
        struct HistoryResp {
            history: Vec<HistoryItem>,
        }
        let resp: HistoryResp = self
            .social
            .api_json(
                Method::GET,
                &format!("/v1/rooms/{}/history", encode_path_segment(&id)),
                RequestOpts::default(),
            )
            .await?;
        Ok(resp.history.into_iter().map(|h| h.track).collect())
    }

    /// Rejoins the remembered room from disk if the server reports it is still active.
    pub async fn restore(&self) -> Result<(), CoreError> {
        if !self.social.joined().await {
            return Ok(());
        }
        let id = self.saved.get().id;
        if id.is_empty() {
            return Ok(());
        }
        if let Ok(st) = self.social.status().await {
            if let Some(profile) = st.profile {
                self.set_me(profile.code);
            }
        }
        #[derive(Deserialize)]
        struct MineResp {
            room: Option<Room>,
        }
        let resp: MineResp = self
            .social
            .api_json(Method::GET, "/v1/rooms/mine", RequestOpts::default())
            .await?;
        if let Some(room) = resp.room {
            if room.id == id {
                self.take_room(room);
                self.connect(id).await;
                return Ok(());
            }
        }
        self.remember(None);
        Ok(())
    }

    /// Measures the server-minus-local clock offset using the median of 5 round trips.
    pub async fn measure_clock(&self) -> Result<i64, CoreError> {
        let offset = measure_clock_offset(&self.social).await?;
        self.set_offset(offset);
        Ok(offset)
    }

    /// Stops any active SSE stream cleanly without sending a server `leave` request.
    pub async fn shutdown(&self) {
        let next = self.cancel_tx.borrow().wrapping_add(1);
        let _ = self.cancel_tx.send(next);
        if let Some(task) = self.control.lock().await.stream_task.take() {
            task.abort();
        }
        self.set_connected(false);
    }
}

impl Drop for RoomManager {
    fn drop(&mut self) {
        let next = self.cancel_tx.borrow().wrapping_add(1);
        let _ = self.cancel_tx.send(next);
    }
}

async fn measure_clock_offset(social: &SocialClient) -> Result<i64, CoreError> {
    #[derive(Deserialize)]
    struct TimeResp {
        now: i64,
    }
    let mut samples = Vec::with_capacity(CLOCK_SAMPLES);
    for _ in 0..CLOCK_SAMPLES {
        let t0 = now_unix_ms() as i64;
        let resp: TimeResp = social
            .api_json(
                Method::GET,
                "/v1/rooms/time",
                RequestOpts {
                    timeout: CLOCK_TIMEOUT,
                    ..RequestOpts::default()
                },
            )
            .await?;
        let t1 = now_unix_ms() as i64;
        let midpoint = t0 + (t1 - t0) / 2;
        samples.push(resp.now - midpoint);
    }
    clock_offset_median(&samples)
        .ok_or_else(|| CoreError::Other("no clock samples collected".to_string()))
}

async fn run_room_stream(
    room_id: String,
    generation: u64,
    social: Arc<SocialClient>,
    state_tx: watch::Sender<RoomState>,
    saved: JsonFile<SavedRoom>,
    cancel_tx: watch::Sender<u64>,
    cancel_rx: &mut watch::Receiver<u64>,
) {
    let mut wait_ms = INITIAL_BACKOFF_MS;
    loop {
        if *cancel_rx.borrow() != generation {
            return;
        }
        let outcome = run_single_room_connection(
            &room_id,
            generation,
            &social,
            &state_tx,
            cancel_rx,
            &mut wait_ms,
        )
        .await;

        if *cancel_rx.borrow() != generation {
            return;
        }
        match outcome {
            StreamOutcome::RoomClosed => {
                let next = cancel_tx.borrow().wrapping_add(1);
                let _ = cancel_tx.send(next);
                state_tx.send_modify(|st| {
                    st.room = None;
                    st.connected = false;
                    st.closed = true;
                });
                saved.update(|s| s.id.clear());
                saved.flush();
                return;
            }
            StreamOutcome::Cancelled => return,
            StreamOutcome::Retry => {
                state_tx.send_if_modified(|st| {
                    if !st.connected {
                        return false;
                    }
                    st.connected = false;
                    true
                });
                tokio::select! {
                    _ = tokio::time::sleep(Duration::from_millis(wait_ms)) => {}
                    _ = cancel_rx.changed() => {
                        if *cancel_rx.borrow() != generation {
                            return;
                        }
                    }
                }
                wait_ms = (wait_ms * 2).min(MAX_BACKOFF_MS);
            }
        }
    }
}

enum StreamOutcome {
    RoomClosed,
    Cancelled,
    Retry,
}

async fn run_single_room_connection(
    room_id: &str,
    generation: u64,
    social: &SocialClient,
    state_tx: &watch::Sender<RoomState>,
    cancel_rx: &mut watch::Receiver<u64>,
    wait_ms: &mut u64,
) -> StreamOutcome {
    let clock_res = tokio::select! {
        res = measure_clock_offset(social) => res,
        _ = cancel_rx.changed() => {
            if *cancel_rx.borrow() != generation {
                return StreamOutcome::Cancelled;
            }
            return StreamOutcome::Retry;
        }
    };
    match clock_res {
        Ok(offset) => {
            state_tx.send_if_modified(|st| {
                if st.offset == offset {
                    return false;
                }
                st.offset = offset;
                true
            });
        }
        Err(err) => {
            tracing::debug!("room clock sync failed: {err}");
            return StreamOutcome::Retry;
        }
    }

    let Some(base) = social.server_base() else {
        return StreamOutcome::RoomClosed;
    };
    let client = match social.streaming_client() {
        Ok(c) => c,
        Err(err) => {
            tracing::debug!("room stream client error: {err}");
            return StreamOutcome::Retry;
        }
    };

    let secret = social
        .get_secret(SECRET_SOCIAL)
        .await
        .ok()
        .flatten()
        .unwrap_or_default();
    let sub_token = social
        .get_secret(SECRET_SUBSCRIPTION_TOKEN)
        .await
        .ok()
        .flatten();
    let acc_session = social
        .get_secret(SECRET_ACCOUNT_SESSION)
        .await
        .ok()
        .flatten();
    let instance = social.instance_tag();

    let mut headers = HeaderMap::new();
    if let Ok(v) = HeaderValue::from_str(&social.user_agent()) {
        headers.insert(USER_AGENT, v);
    }
    if let Ok(v) = HeaderValue::from_str(&format!("Bearer {secret}")) {
        headers.insert(AUTHORIZATION, v);
    }
    if let Ok(v) = HeaderValue::from_str(&instance) {
        headers.insert(HeaderName::from_static("x-instance"), v.clone());
        headers.insert(HeaderName::from_static("x-sub-device"), v);
    }
    headers.insert(ACCEPT, HeaderValue::from_static("text/event-stream"));
    headers.insert(
        HeaderName::from_static("x-sc-features"),
        HeaderValue::from_static("rooms"),
    );
    if let Some(ref tok) = sub_token {
        if !tok.is_empty() {
            if let Ok(v) = HeaderValue::from_str(tok) {
                headers.insert(HeaderName::from_static("x-sub-token"), v);
            }
        }
    }
    if let Some(ref sess) = acc_session {
        if !sess.is_empty() {
            if let Ok(v) = HeaderValue::from_str(sess) {
                headers.insert(HeaderName::from_static("x-account-session"), v);
            }
        }
    }

    let url = format!("{base}/v1/rooms/{}/events", encode_path_segment(room_id));
    let send_res = tokio::select! {
        timed = tokio::time::timeout(STREAM_IDLE_TIMEOUT, client.get(&url).headers(headers).send()) => match timed {
            Ok(res) => res,
            Err(_) => {
                tracing::debug!(
                    "room stream header timeout ({}s), reconnecting",
                    STREAM_IDLE_TIMEOUT.as_secs()
                );
                return StreamOutcome::Retry;
            }
        },
        _ = cancel_rx.changed() => {
            if *cancel_rx.borrow() != generation {
                return StreamOutcome::Cancelled;
            }
            return StreamOutcome::Retry;
        }
    };

    let res = match send_res {
        Ok(r) => r,
        Err(err) => {
            tracing::debug!("room stream connect error: {err}");
            return StreamOutcome::Retry;
        }
    };

    let status = res.status();
    if matches!(
        status,
        StatusCode::NOT_FOUND | StatusCode::FORBIDDEN | StatusCode::PAYMENT_REQUIRED
    ) {
        return StreamOutcome::RoomClosed;
    }
    if !status.is_success() {
        tracing::debug!("room stream HTTP {}", status.as_u16());
        return StreamOutcome::Retry;
    }

    *wait_ms = INITIAL_BACKOFF_MS;
    state_tx.send_if_modified(|st| {
        if st.connected {
            return false;
        }
        st.connected = true;
        true
    });

    let mut parser = SseParser::new();
    let mut stream = res.bytes_stream();
    loop {
        let next_chunk = tokio::select! {
            timed = tokio::time::timeout(STREAM_IDLE_TIMEOUT, stream.next()) => match timed {
                Ok(item) => item,
                Err(_) => {
                    tracing::debug!(
                        "room stream idle timeout ({}s), reconnecting",
                        STREAM_IDLE_TIMEOUT.as_secs()
                    );
                    break;
                }
            },
            _ = cancel_rx.changed() => {
                if *cancel_rx.borrow() != generation {
                    return StreamOutcome::Cancelled;
                }
                continue;
            }
        };
        let events = match next_chunk {
            Some(Ok(bytes)) => parser.push(&bytes),
            Some(Err(err)) => {
                tracing::debug!("room stream read error: {err}");
                break;
            }
            None => {
                let tail = parser.finish();
                if handle_room_events(&tail, state_tx) {
                    return StreamOutcome::RoomClosed;
                }
                break;
            }
        };
        if handle_room_events(&events, state_tx) {
            return StreamOutcome::RoomClosed;
        }
    }
    StreamOutcome::Retry
}

fn handle_room_events(
    events: &[crate::sse::SseEvent],
    state_tx: &watch::Sender<RoomState>,
) -> bool {
    for ev in events {
        if ev.event == "closed" {
            return true;
        }
        if ev.event == "room" {
            match serde_json::from_str::<Room>(&ev.data) {
                Ok(room) => {
                    state_tx.send_if_modified(|st| {
                        if let Some(ref current) = st.room {
                            if current.id == room.id && room.version < current.version {
                                return false;
                            }
                        }
                        st.room = Some(room);
                        st.closed = false;
                        true
                    });
                }
                Err(err) => {
                    tracing::debug!("room event parse failed: {err}");
                }
            }
        }
    }
    false
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use tempfile::tempdir;
    use uniplayer_net::HttpClientFactory;
    use uniplayer_store::{MemoryVault, SecretVault};

    use super::*;
    use crate::social::SocialConfig;

    fn sample_room(id: &str, version: u64) -> Room {
        Room {
            id: id.to_string(),
            version,
            now: 1_000,
            host: "SKY-AAAAA".to_string(),
            start_together: false,
            members: Vec::new(),
            track: None,
            position: 0.0,
            at: 1_000,
            playing: false,
            by: "SKY-AAAAA".to_string(),
            waiting: None,
            queue: Vec::new(),
            list: None,
            suggestions: Vec::new(),
            history: Vec::new(),
        }
    }

    #[tokio::test]
    async fn take_room_ignores_older_versions_for_same_room() {
        let dir = tempdir().unwrap();
        let http = Arc::new(HttpClientFactory::new(None));
        let vault: Arc<dyn SecretVault> = Arc::new(MemoryVault::new());
        let social = Arc::new(SocialClient::new(
            SocialConfig::new(None, "4.0.0", "test"),
            http,
            vault,
            dir.path().join("social.json"),
        ));
        let manager = RoomManager::new(social, dir.path().join("room.json"));

        manager.take_room(sample_room("room-1", 5));
        assert_eq!(manager.state().room.as_ref().unwrap().version, 5);

        manager.take_room(sample_room("room-1", 3));
        assert_eq!(manager.state().room.as_ref().unwrap().version, 5);

        manager.take_room(sample_room("room-1", 6));
        assert_eq!(manager.state().room.as_ref().unwrap().version, 6);

        manager.take_room(sample_room("room-2", 1));
        assert_eq!(manager.state().room.as_ref().unwrap().id, "room-2");
        assert_eq!(manager.state().room.as_ref().unwrap().version, 1);
    }

    #[tokio::test]
    async fn operations_without_active_room_return_not_found() {
        let dir = tempdir().unwrap();
        let http = Arc::new(HttpClientFactory::new(None));
        let vault: Arc<dyn SecretVault> = Arc::new(MemoryVault::new());
        let social = Arc::new(SocialClient::new(
            SocialConfig::new(None, "4.0.0", "test"),
            http,
            vault,
            dir.path().join("social.json"),
        ));
        let manager = RoomManager::new(social, dir.path().join("room.json"));

        assert!(matches!(
            manager.invite(&["SKY-BBBBB".into()]).await,
            Err(CoreError::NotFound(_))
        ));
        assert!(matches!(
            manager.do_op(RoomOp::Next).await,
            Err(CoreError::NotFound(_))
        ));
        assert!(matches!(
            manager.history().await,
            Err(CoreError::NotFound(_))
        ));
    }
}
