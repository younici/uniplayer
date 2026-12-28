//! Spotify Connect–style multi-device playback sync and remote control client.
//!
//! Keeps an SSE stream open to `/v1/connect/events` while an account session is present, falls
//! back to polling `/v1/connect/state` on stream disconnects, strictly sanitizes every untrusted
//! payload arriving from the server or peer devices, and broadcasts live [`ConnectState`] and
//! [`ConnectCommand`] events.

use std::sync::Arc;
use std::time::Duration;

use futures_util::StreamExt;
use reqwest::header::{ACCEPT, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue, USER_AGENT};
use reqwest::{Method, StatusCode};
use serde_json::{Map, Value};
use tokio::sync::{Mutex, broadcast, watch};
use tokio::task::JoinHandle;
use uniplayer_core::CoreError;
use uniplayer_types::{
    ConnectCommand, ConnectDevice, ConnectPlayback, ConnectState, Playability, RepeatMode, Track,
    UserRef, is_local_track,
};
use url::Url;

use crate::social::{SECRET_ACCOUNT_SESSION, SocialClient, now_unix_ms};
use crate::sse::{SseEvent, SseParser};

const COMMAND_CHANNEL_CAPACITY: usize = 64;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
const POLL_TIMEOUT: Duration = Duration::from_secs(5);
const STREAM_IDLE_TIMEOUT: Duration = Duration::from_secs(75);
const WATCHDOG_INTERVAL: Duration = Duration::from_secs(15);
const INITIAL_BACKOFF_MS: u64 = 1_000;
const MAX_BACKOFF_MS: u64 = 30_000;
const MAX_QUEUE_LEN: usize = 50;
const MAX_URL_LEN: usize = 500;
const MAX_JS_SAFE_INT: u64 = 9_007_199_254_740_991;

/// Empty disconnected [`ConnectState`].
fn empty_state() -> ConnectState {
    ConnectState {
        connected: false,
        self_id: None,
        active_device: None,
        devices: Vec::new(),
        playback: None,
        now: 0,
    }
}

struct ConnectControl {
    running: bool,
    active_token: Option<String>,
    stopped_token: Option<String>,
    stream_task: Option<JoinHandle<()>>,
    watchdog_task: Option<JoinHandle<()>>,
}

/// Manages Connect hub streaming, polling fallback, command dispatch, and playback transfer.
pub struct ConnectManager {
    social: Arc<SocialClient>,
    state_tx: watch::Sender<ConnectState>,
    cmd_tx: broadcast::Sender<ConnectCommand>,
    cancel_tx: watch::Sender<u64>,
    control: Arc<Mutex<ConnectControl>>,
}

impl ConnectManager {
    /// Creates a new [`ConnectManager`] backed by `social`'s server URL, HTTP factory, and vault.
    pub fn new(social: Arc<SocialClient>) -> Self {
        let (state_tx, _) = watch::channel(empty_state());
        let (cmd_tx, _) = broadcast::channel(COMMAND_CHANNEL_CAPACITY);
        let (cancel_tx, _) = watch::channel(0_u64);
        Self {
            social,
            state_tx,
            cmd_tx,
            cancel_tx,
            control: Arc::new(Mutex::new(ConnectControl {
                running: false,
                active_token: None,
                stopped_token: None,
                stream_task: None,
                watchdog_task: None,
            })),
        }
    }

    /// Returns a cloned snapshot of the current [`ConnectState`] (`connect:state`).
    #[must_use]
    pub fn state(&self) -> ConnectState {
        self.state_tx.borrow().clone()
    }

    /// Subscribes to live [`ConnectState`] snapshots.
    #[must_use]
    pub fn subscribe_state(&self) -> watch::Receiver<ConnectState> {
        self.state_tx.subscribe()
    }

    /// Subscribes to incoming remote [`ConnectCommand`] events.
    #[must_use]
    pub fn subscribe_commands(&self) -> broadcast::Receiver<ConnectCommand> {
        self.cmd_tx.subscribe()
    }

    /// Starts the Connect SSE stream (when signed in) and a periodic session watchdog.
    pub async fn start(&self) {
        if let Some(prev) = self.control.lock().await.watchdog_task.take() {
            prev.abort();
        }
        if let Some(session) = self.current_session().await {
            if self.social.server_base().is_some() {
                self.start_stream(session).await;
            }
        }
        let social = Arc::clone(&self.social);
        let state_tx = self.state_tx.clone();
        let cmd_tx = self.cmd_tx.clone();
        let cancel_tx = self.cancel_tx.clone();
        let control = Arc::clone(&self.control);

        let task = tokio::spawn(async move {
            let mut ticker = tokio::time::interval(WATCHDOG_INTERVAL);
            ticker.tick().await;
            loop {
                ticker.tick().await;
                let session = social
                    .get_secret(SECRET_ACCOUNT_SESSION)
                    .await
                    .ok()
                    .flatten()
                    .filter(|s| !s.is_empty());
                match (session, social.server_base()) {
                    (Some(tok), Some(_)) => {
                        let need_start = {
                            let ctrl = control.lock().await;
                            ctrl.stopped_token.as_deref() != Some(tok.as_str())
                                && (!ctrl.running
                                    || ctrl.active_token.as_deref() != Some(tok.as_str()))
                        };
                        if need_start {
                            start_stream_shared(
                                tok, &social, &state_tx, &cmd_tx, &cancel_tx, &control,
                            )
                            .await;
                        }
                    }
                    _ => {
                        let should_disconnect = {
                            let ctrl = control.lock().await;
                            let st = state_tx.borrow();
                            ctrl.running || st.connected || st.self_id.is_some()
                        };
                        if should_disconnect {
                            stop_and_reset(&state_tx, &cancel_tx, &control, None).await;
                        }
                    }
                }
            }
        });
        self.control.lock().await.watchdog_task = Some(task);
    }

    /// Restarts the Connect stream using the current account session, or disconnects if signed out.
    pub async fn reconnect(&self) {
        self.control.lock().await.stopped_token = None;
        match (self.current_session().await, self.social.server_base()) {
            (Some(session), Some(_)) => self.start_stream(session).await,
            _ => self.disconnect().await,
        }
    }

    /// Stops the Connect SSE stream and resets cached state to disconnected.
    pub async fn disconnect(&self) {
        stop_and_reset(&self.state_tx, &self.cancel_tx, &self.control, None).await;
    }

    /// Stops both the Connect SSE stream and the session watchdog cleanly.
    pub async fn shutdown(&self) {
        if let Some(watchdog) = self.control.lock().await.watchdog_task.take() {
            watchdog.abort();
        }
        stop_and_reset(&self.state_tx, &self.cancel_tx, &self.control, None).await;
    }

    /// Reports this device's playback snapshot to the hub (`connect:push`).
    ///
    /// Silently returns `Ok(())` when no server is configured or the user is signed out.
    pub async fn push(&self, playback: &ConnectPlayback, claim: bool) -> Result<(), CoreError> {
        let body = serde_json::json!({
            "playback": playback,
            "claim": claim,
        });
        self.request(Method::PUT, "/v1/connect/state", body, true)
            .await
    }

    /// Sends a playback command to the active device or `target_device` (`connect:command`).
    pub async fn send_command(
        &self,
        command: &ConnectCommand,
        target_device: Option<u64>,
    ) -> Result<(), CoreError> {
        let body = match target_device {
            Some(target) => serde_json::json!({
                "command": command,
                "targetDevice": target,
            }),
            None => serde_json::json!({ "command": command }),
        };
        self.request(Method::POST, "/v1/connect/command", body, false)
            .await
    }

    /// Transfers active playback to `target_device` (or this device when `None`), optionally
    /// supplying a fresh [`ConnectPlayback`] snapshot (`connect:transfer`).
    pub async fn transfer(
        &self,
        target_device: Option<u64>,
        playback: Option<ConnectPlayback>,
    ) -> Result<(), CoreError> {
        let body = build_transfer_body(target_device, playback.as_ref());
        self.request(Method::POST, "/v1/connect/transfer", body, false)
            .await
    }

    async fn current_session(&self) -> Option<String> {
        self.social
            .get_secret(SECRET_ACCOUNT_SESSION)
            .await
            .ok()
            .flatten()
            .filter(|s| !s.is_empty())
    }

    async fn start_stream(&self, session: String) {
        start_stream_shared(
            session,
            &self.social,
            &self.state_tx,
            &self.cmd_tx,
            &self.cancel_tx,
            &self.control,
        )
        .await;
    }

    async fn request(
        &self,
        method: Method,
        path: &str,
        body: Value,
        silent_if_signed_out: bool,
    ) -> Result<(), CoreError> {
        let base = match self.social.server_base() {
            Some(b) => b,
            None => {
                if silent_if_signed_out {
                    return Ok(());
                }
                return Err(CoreError::Unavailable(
                    "no server in this build".to_string(),
                ));
            }
        };
        let session = match self.current_session().await {
            Some(s) => s,
            None => {
                if silent_if_signed_out {
                    return Ok(());
                }
                return Err(CoreError::Unauthorized("not signed in".to_string()));
            }
        };
        let client = self.social.http_client()?;
        let mut headers = HeaderMap::new();
        if let Ok(v) = HeaderValue::from_str(&self.social.user_agent()) {
            headers.insert(USER_AGENT, v);
        }
        if let Ok(v) = HeaderValue::from_str(&session) {
            headers.insert(HeaderName::from_static("x-account-session"), v);
        }
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));

        let payload = serde_json::to_vec(&body).map_err(|e| CoreError::Other(e.to_string()))?;
        let res = client
            .request(method, format!("{base}{path}"))
            .headers(headers)
            .body(payload)
            .timeout(REQUEST_TIMEOUT)
            .send()
            .await
            .map_err(|_| CoreError::Offline("UniPlayer's server didn't answer".to_string()))?;

        let status = res.status();
        if status.is_success() {
            return Ok(());
        }
        if status == StatusCode::UNAUTHORIZED {
            stop_and_reset(
                &self.state_tx,
                &self.cancel_tx,
                &self.control,
                Some(session),
            )
            .await;
            return Err(CoreError::Unauthorized("session ended".to_string()));
        }
        let content_type = res
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();
        let text = res.text().await.unwrap_or_default();
        let mut message = format!("HTTP {}", status.as_u16());
        if !text.is_empty() && content_type.contains("json") {
            if let Ok(val) = serde_json::from_str::<Value>(&text) {
                if let Some(err) = val.get("error").and_then(Value::as_str) {
                    message = err.to_string();
                }
            }
        }
        let err = match status {
            StatusCode::NOT_FOUND => CoreError::NotFound(message),
            StatusCode::TOO_MANY_REQUESTS => CoreError::RateLimited(message),
            _ => CoreError::Other(message),
        };
        Err(err)
    }
}

impl Drop for ConnectManager {
    fn drop(&mut self) {
        let next = self.cancel_tx.borrow().wrapping_add(1);
        let _ = self.cancel_tx.send(next);
    }
}

async fn stop_and_reset(
    state_tx: &watch::Sender<ConnectState>,
    cancel_tx: &watch::Sender<u64>,
    control: &Arc<Mutex<ConnectControl>>,
    stop_for_session: Option<String>,
) {
    let next = cancel_tx.borrow().wrapping_add(1);
    let _ = cancel_tx.send(next);
    let mut ctrl = control.lock().await;
    ctrl.running = false;
    ctrl.active_token = None;
    ctrl.stopped_token = stop_for_session;
    if let Some(task) = ctrl.stream_task.take() {
        task.abort();
    }
    drop(ctrl);
    state_tx.send_replace(empty_state());
}

async fn start_stream_shared(
    session: String,
    social: &Arc<SocialClient>,
    state_tx: &watch::Sender<ConnectState>,
    cmd_tx: &broadcast::Sender<ConnectCommand>,
    cancel_tx: &watch::Sender<u64>,
    control: &Arc<Mutex<ConnectControl>>,
) {
    let mut ctrl = control.lock().await;
    // The first stream subscribes below. A plain send would discard its generation
    // while there are no receivers, so the new task would immediately exit.
    let generation = cancel_tx.borrow().wrapping_add(1);
    cancel_tx.send_replace(generation);
    if let Some(prev) = ctrl.stream_task.take() {
        prev.abort();
    }
    ctrl.running = true;
    ctrl.active_token = Some(session.clone());

    let social_c = Arc::clone(social);
    let state_tx_c = state_tx.clone();
    let cmd_tx_c = cmd_tx.clone();
    let cancel_tx_c = cancel_tx.clone();
    let control_c = Arc::clone(control);
    let mut cancel_rx = cancel_tx.subscribe();

    ctrl.stream_task = Some(tokio::spawn(async move {
        run_connect_loop(
            session,
            generation,
            social_c,
            state_tx_c,
            cmd_tx_c,
            cancel_tx_c,
            control_c,
            &mut cancel_rx,
        )
        .await;
    }));
}

#[allow(clippy::too_many_arguments)]
async fn run_connect_loop(
    session: String,
    generation: u64,
    social: Arc<SocialClient>,
    state_tx: watch::Sender<ConnectState>,
    cmd_tx: broadcast::Sender<ConnectCommand>,
    cancel_tx: watch::Sender<u64>,
    control: Arc<Mutex<ConnectControl>>,
    cancel_rx: &mut watch::Receiver<u64>,
) {
    let mut wait_ms = INITIAL_BACKOFF_MS;
    loop {
        if *cancel_rx.borrow() != generation {
            return;
        }
        let current = social
            .get_secret(SECRET_ACCOUNT_SESSION)
            .await
            .ok()
            .flatten();
        if current.as_deref() != Some(session.as_str()) {
            stop_and_reset(&state_tx, &cancel_tx, &control, None).await;
            return;
        }
        let outcome = run_single_connect_stream(
            &session,
            generation,
            &social,
            &state_tx,
            &cmd_tx,
            cancel_rx,
            &mut wait_ms,
        )
        .await;

        if *cancel_rx.borrow() != generation {
            return;
        }
        match outcome {
            ConnectOutcome::StopForSession => {
                stop_and_reset(&state_tx, &cancel_tx, &control, Some(session)).await;
                return;
            }
            ConnectOutcome::Cancelled => return,
            ConnectOutcome::RetryWithPoll => {
                // Polling fallback: fetch `/v1/connect/state` while SSE reconnects.
                let poll_res = poll_connect_state(&session, &social, &state_tx).await;
                if matches!(poll_res, PollOutcome::Unauthorized) {
                    stop_and_reset(&state_tx, &cancel_tx, &control, Some(session)).await;
                    return;
                }
                if !matches!(poll_res, PollOutcome::Updated) {
                    state_tx.send_if_modified(|st| {
                        if !st.connected {
                            return false;
                        }
                        st.connected = false;
                        true
                    });
                }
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ConnectOutcome {
    StopForSession,
    Cancelled,
    RetryWithPoll,
}

fn build_transfer_body(target_device: Option<u64>, playback: Option<&ConnectPlayback>) -> Value {
    let mut map = Map::new();
    if let Some(target) = target_device {
        map.insert("targetDevice".to_string(), serde_json::json!(target));
    }
    if let Some(pb) = playback {
        if let Ok(val) = serde_json::to_value(pb) {
            map.insert("playback".to_string(), val);
        }
    }
    Value::Object(map)
}

fn outcome_for_http_status(status: StatusCode) -> Option<ConnectOutcome> {
    if status.is_success() {
        return None;
    }
    // Only 401 invalidates the session; 404/501/5xx can happen transiently during server redeploys.
    if status == StatusCode::UNAUTHORIZED {
        return Some(ConnectOutcome::StopForSession);
    }
    tracing::debug!("connect events HTTP {}", status.as_u16());
    Some(ConnectOutcome::RetryWithPoll)
}

enum PollOutcome {
    Updated,
    Unauthorized,
    Unavailable,
}

async fn poll_connect_state(
    session: &str,
    social: &SocialClient,
    state_tx: &watch::Sender<ConnectState>,
) -> PollOutcome {
    let Some(base) = social.server_base() else {
        return PollOutcome::Unavailable;
    };
    let Ok(client) = social.http_client() else {
        return PollOutcome::Unavailable;
    };
    let mut headers = HeaderMap::new();
    if let Ok(v) = HeaderValue::from_str(&social.user_agent()) {
        headers.insert(USER_AGENT, v);
    }
    if let Ok(v) = HeaderValue::from_str(session) {
        headers.insert(HeaderName::from_static("x-account-session"), v);
    }
    let res = match client
        .get(format!("{base}/v1/connect/state"))
        .headers(headers)
        .timeout(POLL_TIMEOUT)
        .send()
        .await
    {
        Ok(r) => r,
        Err(_) => return PollOutcome::Unavailable,
    };
    if res.status() == StatusCode::UNAUTHORIZED {
        return PollOutcome::Unauthorized;
    }
    if !res.status().is_success() {
        return PollOutcome::Unavailable;
    }
    let Ok(payload) = res.json::<Value>().await else {
        return PollOutcome::Unavailable;
    };
    if let Some(next) = sanitize_state(&payload) {
        state_tx.send_replace(next);
        return PollOutcome::Updated;
    }
    PollOutcome::Unavailable
}

async fn run_single_connect_stream(
    session: &str,
    generation: u64,
    social: &SocialClient,
    state_tx: &watch::Sender<ConnectState>,
    cmd_tx: &broadcast::Sender<ConnectCommand>,
    cancel_rx: &mut watch::Receiver<u64>,
    wait_ms: &mut u64,
) -> ConnectOutcome {
    let Some(base) = social.server_base() else {
        return ConnectOutcome::StopForSession;
    };
    let client = match social.streaming_client() {
        Ok(c) => c,
        Err(err) => {
            tracing::debug!("connect client build failed: {err}");
            return ConnectOutcome::RetryWithPoll;
        }
    };
    let mut headers = HeaderMap::new();
    if let Ok(v) = HeaderValue::from_str(&social.user_agent()) {
        headers.insert(USER_AGENT, v);
    }
    if let Ok(v) = HeaderValue::from_str(session) {
        headers.insert(HeaderName::from_static("x-account-session"), v);
    }
    headers.insert(ACCEPT, HeaderValue::from_static("text/event-stream"));

    let url = format!("{base}/v1/connect/events");
    let send_res = tokio::select! {
        timed = tokio::time::timeout(STREAM_IDLE_TIMEOUT, client.get(&url).headers(headers).send()) => match timed {
            Ok(res) => res,
            Err(_) => {
                tracing::debug!(
                    "connect stream header timeout ({}s), reconnecting",
                    STREAM_IDLE_TIMEOUT.as_secs()
                );
                return ConnectOutcome::RetryWithPoll;
            }
        },
        _ = cancel_rx.changed() => {
            if *cancel_rx.borrow() != generation {
                return ConnectOutcome::Cancelled;
            }
            return ConnectOutcome::RetryWithPoll;
        }
    };
    let res = match send_res {
        Ok(r) => r,
        Err(err) => {
            tracing::debug!("connect stream failed: {err}");
            return ConnectOutcome::RetryWithPoll;
        }
    };
    if let Some(outcome) = outcome_for_http_status(res.status()) {
        return outcome;
    }

    *wait_ms = INITIAL_BACKOFF_MS;
    let mut parser = SseParser::new();
    let mut stream = res.bytes_stream();
    loop {
        let next_chunk = tokio::select! {
            timed = tokio::time::timeout(STREAM_IDLE_TIMEOUT, stream.next()) => match timed {
                Ok(item) => item,
                Err(_) => {
                    tracing::debug!(
                        "connect stream idle timeout ({}s), reconnecting",
                        STREAM_IDLE_TIMEOUT.as_secs()
                    );
                    break;
                }
            },
            _ = cancel_rx.changed() => {
                if *cancel_rx.borrow() != generation {
                    return ConnectOutcome::Cancelled;
                }
                continue;
            }
        };
        let events = match next_chunk {
            Some(Ok(bytes)) => parser.push(&bytes),
            Some(Err(err)) => {
                tracing::debug!("connect stream read error: {err}");
                break;
            }
            None => {
                dispatch_events(&parser.finish(), state_tx, cmd_tx);
                break;
            }
        };
        dispatch_events(&events, state_tx, cmd_tx);
    }
    ConnectOutcome::RetryWithPoll
}

fn dispatch_events(
    events: &[SseEvent],
    state_tx: &watch::Sender<ConnectState>,
    cmd_tx: &broadcast::Sender<ConnectCommand>,
) {
    for ev in events {
        let payload: Value = match serde_json::from_str(&ev.data) {
            Ok(v) => v,
            Err(err) => {
                tracing::debug!("connect event parse failed: {err}");
                continue;
            }
        };
        match ev.event.as_str() {
            "state" => {
                if let Some(next) = sanitize_state(&payload) {
                    state_tx.send_replace(next);
                }
            }
            "command" => {
                if let Some(cmd) = sanitize_command(&payload) {
                    let _ = cmd_tx.send(cmd);
                }
            }
            _ => {}
        }
    }
}

// ---- payload sanitization (untrusted server/peer payloads) ------------------------------------

fn truncate_chars(input: &str, max_chars: usize) -> String {
    input.chars().take(max_chars).collect()
}

fn pos_int(v: Option<&Value>) -> Option<u64> {
    let val = v?;
    if let Some(u) = val.as_u64() {
        return if u > 0 && u <= MAX_JS_SAFE_INT {
            Some(u)
        } else {
            None
        };
    }
    let f = val.as_f64()?;
    if f.is_finite() && f > 0.0 && f.fract() == 0.0 && f <= MAX_JS_SAFE_INT as f64 {
        Some(f as u64)
    } else {
        None
    }
}

fn non_neg_int(v: Option<&Value>) -> u64 {
    let Some(val) = v else {
        return 0;
    };
    if let Some(u) = val.as_u64() {
        return u.min(MAX_JS_SAFE_INT);
    }
    match val.as_f64() {
        Some(f) if f.is_finite() && f >= 0.0 && f.fract() == 0.0 && f <= MAX_JS_SAFE_INT as f64 => {
            f as u64
        }
        _ => 0,
    }
}

fn non_neg_finite(v: Option<&Value>, fallback: f64) -> f64 {
    match v.and_then(Value::as_f64) {
        Some(f) if f.is_finite() && f >= 0.0 => f,
        _ => fallback,
    }
}

fn non_neg_u64(v: Option<&Value>, fallback: u64) -> u64 {
    match v.and_then(Value::as_f64) {
        Some(f) if f.is_finite() && f >= 0.0 => f.round() as u64,
        _ => fallback,
    }
}

fn parse_repeat_mode(v: Option<&Value>) -> RepeatMode {
    match v.and_then(Value::as_str) {
        Some("all") => RepeatMode::All,
        Some("one") => RepeatMode::One,
        _ => RepeatMode::Off,
    }
}

fn safe_https_url(v: Option<&Value>) -> String {
    let Some(s) = v.and_then(Value::as_str) else {
        return String::new();
    };
    if s.is_empty() || s.len() > MAX_URL_LEN {
        return String::new();
    }
    match Url::parse(s) {
        Ok(u) if u.scheme() == "https" => s.to_string(),
        _ => String::new(),
    }
}

fn safe_https_or_null(v: Option<&Value>) -> Option<String> {
    let s = safe_https_url(v);
    if s.is_empty() { None } else { Some(s) }
}

fn sanitize_track(v: Option<&Value>) -> Option<Track> {
    let obj: &Map<String, Value> = v?.as_object()?;
    let id = pos_int(obj.get("id"))?;
    if is_local_track(id) {
        return None;
    }
    let user_obj = obj.get("user").and_then(Value::as_object);
    let playability = match obj.get("playability").and_then(Value::as_str) {
        Some("preview") => Playability::Preview,
        Some("blocked") => Playability::Blocked,
        Some("drm") => Playability::Drm,
        _ => Playability::Ok,
    };
    let duration_ms = match obj.get("durationMs").and_then(Value::as_f64) {
        Some(f) if f.is_finite() && f >= 0.0 => f.round() as u64,
        _ => 0,
    };
    Some(Track {
        id,
        title: obj
            .get("title")
            .and_then(Value::as_str)
            .map(|s| truncate_chars(s, 300))
            .unwrap_or_default(),
        artist: obj
            .get("artist")
            .and_then(Value::as_str)
            .map(|s| truncate_chars(s, 300))
            .unwrap_or_default(),
        user: UserRef {
            id: non_neg_int(user_obj.and_then(|u| u.get("id"))),
            username: user_obj
                .and_then(|u| u.get("username"))
                .and_then(Value::as_str)
                .map(|s| truncate_chars(s, 200))
                .unwrap_or_default(),
            permalink_url: safe_https_url(user_obj.and_then(|u| u.get("permalinkUrl"))),
        },
        duration_ms,
        artwork_url: safe_https_or_null(obj.get("artworkUrl")),
        waveform_url: safe_https_or_null(obj.get("waveformUrl")),
        permalink_url: safe_https_url(obj.get("permalinkUrl")),
        playability,
        genre: None,
        tags: None,
        plays: None,
        likes: None,
    })
}

fn sanitize_device(v: &Value) -> Option<ConnectDevice> {
    let obj = v.as_object()?;
    let id = pos_int(obj.get("id"))?;
    Some(ConnectDevice {
        id,
        name: obj
            .get("name")
            .and_then(Value::as_str)
            .map(|s| truncate_chars(s, 100))
            .unwrap_or_default(),
        platform: obj
            .get("platform")
            .and_then(Value::as_str)
            .map(|s| truncate_chars(s, 32))
            .unwrap_or_default(),
        online: obj.get("online").and_then(Value::as_bool) == Some(true),
        last_seen: non_neg_u64(obj.get("lastSeen"), 0),
    })
}

fn sanitize_queue(v: Option<&Value>) -> Vec<Track> {
    let Some(arr) = v.and_then(Value::as_array) else {
        return Vec::new();
    };
    arr.iter()
        .take(MAX_QUEUE_LEN)
        .filter_map(|item| sanitize_track(Some(item)))
        .collect()
}

/// Validates and clamps an untrusted [`ConnectPlayback`] JSON value.
#[must_use]
pub fn sanitize_playback(value: &Value) -> Option<ConnectPlayback> {
    let obj = value.as_object()?;
    let track = sanitize_track(obj.get("track"));
    let queue = sanitize_queue(obj.get("queue"));
    let max_idx = queue.len() as i64 - 1;
    let raw_idx = match obj.get("index").and_then(Value::as_f64) {
        Some(f) if f.is_finite() => f.floor() as i64,
        _ => -1,
    };
    let volume = match obj.get("volume").and_then(Value::as_f64) {
        Some(f) if f.is_finite() => f.clamp(0.0, 1.0),
        _ => 0.8,
    };
    Some(ConnectPlayback {
        track,
        queue,
        index: raw_idx.clamp(-1, max_idx),
        position: non_neg_finite(obj.get("position"), 0.0),
        playing: obj.get("playing").and_then(Value::as_bool) == Some(true),
        volume,
        muted: obj.get("muted").and_then(Value::as_bool) == Some(true),
        shuffle: obj.get("shuffle").and_then(Value::as_bool) == Some(true),
        repeat: parse_repeat_mode(obj.get("repeat")),
        at: non_neg_u64(obj.get("at"), now_unix_ms()),
    })
}

/// Validates and clamps an untrusted [`ConnectState`] JSON value received over SSE or polling.
#[must_use]
pub fn sanitize_state(value: &Value) -> Option<ConnectState> {
    let obj = value.as_object()?;
    let devices = obj
        .get("devices")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().filter_map(sanitize_device).collect())
        .unwrap_or_default();
    let playback = obj.get("playback").and_then(sanitize_playback);
    Some(ConnectState {
        connected: true,
        self_id: pos_int(obj.get("selfId")),
        active_device: pos_int(obj.get("activeDevice")),
        devices,
        playback,
        now: non_neg_u64(obj.get("now"), 0),
    })
}

/// Validates and clamps an untrusted remote [`ConnectCommand`] JSON value.
#[must_use]
pub fn sanitize_command(value: &Value) -> Option<ConnectCommand> {
    let obj = value.as_object()?;
    match obj.get("op").and_then(Value::as_str)? {
        "play" => Some(ConnectCommand::Play),
        "pause" => Some(ConnectCommand::Pause),
        "toggle" => Some(ConnectCommand::Toggle),
        "next" => Some(ConnectCommand::Next),
        "prev" => Some(ConnectCommand::Prev),
        "seek" => {
            let pos = obj.get("position").and_then(Value::as_f64)?;
            if !pos.is_finite() {
                return None;
            }
            Some(ConnectCommand::Seek {
                position: pos.max(0.0),
            })
        }
        "volume" => {
            let vol = obj.get("volume").and_then(Value::as_f64)?;
            if !vol.is_finite() {
                return None;
            }
            let muted = obj.get("muted").map(|m| m.as_bool() == Some(true));
            Some(ConnectCommand::Volume {
                volume: vol.clamp(0.0, 1.0),
                muted,
            })
        }
        "shuffle" => Some(ConnectCommand::Shuffle {
            shuffle: obj.get("shuffle").and_then(Value::as_bool) == Some(true),
        }),
        "repeat" => Some(ConnectCommand::Repeat {
            repeat: parse_repeat_mode(obj.get("repeat")),
        }),
        "playTrack" => {
            let track = sanitize_track(obj.get("track"))?;
            let queue = obj
                .get("queue")
                .and_then(Value::as_array)
                .map(|_| sanitize_queue(obj.get("queue")));
            let max_idx = queue
                .as_ref()
                .map(|q| (q.len() as i64 - 1).max(0))
                .unwrap_or(0);
            let index = obj
                .get("index")
                .and_then(Value::as_f64)
                .filter(|f| f.is_finite())
                .map(|f| (f.floor() as i64).clamp(0, max_idx));
            Some(ConnectCommand::PlayTrack {
                track,
                queue,
                index,
            })
        }
        "queueAdd" => {
            let track = sanitize_track(obj.get("track"))?;
            let next = obj.get("next").map(|n| n.as_bool() == Some(true));
            Some(ConnectCommand::QueueAdd { track, next })
        }
        "transfer" => {
            let playback = obj.get("playback").and_then(sanitize_playback)?;
            Some(ConnectCommand::Transfer {
                playback,
                from_device: pos_int(obj.get("fromDevice")),
            })
        }
        _ => None,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use tempfile::tempdir;
    use uniplayer_net::HttpClientFactory;
    use uniplayer_store::{MemoryVault, SecretVault};
    use uniplayer_types::LOCAL_TRACK_BASE;

    use super::*;
    use crate::social::SocialConfig;

    #[test]
    fn sanitize_state_filters_local_tracks_unsafe_urls_and_clamps_values() {
        let raw = serde_json::json!({
            "selfId": 10,
            "activeDevice": 20,
            "devices": [
                { "id": 10, "name": "Desktop", "platform": "macos", "online": true, "lastSeen": 500 },
                { "id": -1, "name": "Bad" }
            ],
            "playback": {
                "track": {
                    "id": 123,
                    "title": "Song",
                    "artist": "Artist",
                    "user": { "id": 7, "username": "Uploader", "permalinkUrl": "http://insecure.test" },
                    "durationMs": 180000.4,
                    "artworkUrl": "https://i1.sndcdn.com/art.jpg",
                    "waveformUrl": "javascript:alert(1)",
                    "permalinkUrl": "https://soundcloud.com/a/b",
                    "playability": "preview"
                },
                "queue": [
                    { "id": LOCAL_TRACK_BASE, "title": "Local" },
                    { "id": 456, "title": "Remote" }
                ],
                "index": 99,
                "position": -5.0,
                "playing": true,
                "volume": 2.5,
                "muted": false,
                "shuffle": true,
                "repeat": "one",
                "at": 9000
            },
            "now": 9100
        });

        let st = sanitize_state(&raw).unwrap();
        assert!(st.connected);
        assert_eq!(st.self_id, Some(10));
        assert_eq!(st.active_device, Some(20));
        assert_eq!(st.devices.len(), 1);
        let pb = st.playback.unwrap();
        assert_eq!(pb.queue.len(), 1);
        assert_eq!(pb.queue[0].id, 456);
        assert_eq!(pb.index, 0);
        assert!((pb.position - 0.0).abs() < 1e-12);
        assert!((pb.volume - 1.0).abs() < 1e-12);
        assert_eq!(pb.repeat, RepeatMode::One);
        let tr = pb.track.unwrap();
        assert_eq!(tr.user.permalink_url, "");
        assert_eq!(tr.waveform_url, None);
        assert_eq!(
            tr.artwork_url.as_deref(),
            Some("https://i1.sndcdn.com/art.jpg")
        );
        assert_eq!(tr.playability, Playability::Preview);
    }

    #[test]
    fn sanitize_command_validates_variants() {
        assert_eq!(
            sanitize_command(&serde_json::json!({ "op": "toggle" })),
            Some(ConnectCommand::Toggle)
        );
        assert_eq!(
            sanitize_command(&serde_json::json!({ "op": "seek", "position": -3 })),
            Some(ConnectCommand::Seek { position: 0.0 })
        );
        assert_eq!(
            sanitize_command(&serde_json::json!({ "op": "volume", "volume": 0.4, "muted": true })),
            Some(ConnectCommand::Volume {
                volume: 0.4,
                muted: Some(true),
            })
        );
        assert_eq!(
            sanitize_command(&serde_json::json!({ "op": "unknown" })),
            None
        );
        assert_eq!(
            sanitize_command(
                &serde_json::json!({ "op": "playTrack", "track": { "id": LOCAL_TRACK_BASE } })
            ),
            None
        );
    }

    #[tokio::test]
    async fn receives_state_and_commands_on_first_connection_and_after_restart() {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        use tokio::net::TcpListener;
        use tokio::time::timeout;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let dir = tempdir().unwrap();
        let vault = Arc::new(MemoryVault::new());
        vault.set(SECRET_ACCOUNT_SESSION, "test").await.unwrap();
        let mgr = ConnectManager::new(Arc::new(SocialClient::new(
            SocialConfig::new(Some(base), "4.0.0", "test"),
            Arc::new(HttpClientFactory::new(None)),
            vault,
            dir.path().join("social.json"),
        )));
        async fn respond(
            listener: &TcpListener,
            path: &str,
            response: &str,
        ) -> tokio::net::TcpStream {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut lines = BufReader::new(&mut stream).lines();
            let request = lines.next_line().await.unwrap().unwrap();
            assert!(request.starts_with(&format!("GET /v1/connect/{path} ")));
            while lines
                .next_line()
                .await
                .unwrap()
                .is_some_and(|s| !s.is_empty())
            {}
            stream.write_all(response.as_bytes()).await.unwrap();
            stream
        }

        let mut commands = mgr.subscribe_commands();
        let mut snapshots = mgr.subscribe_state();
        mgr.start().await;
        timeout(Duration::from_secs(6), async {
            for id in [1, 2, 3] {
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\n\
                     event: state\ndata: {{\"selfId\":{id}}}\n\n\
                     event: command\ndata: {{\"op\":\"pause\"}}\n\n"
                );
                let stream = respond(&listener, "events", &response).await;
                assert_eq!(commands.recv().await.unwrap(), ConnectCommand::Pause);
                assert_eq!(mgr.state().self_id, Some(id));
                if id == 1 {
                    // Simulate a dropped connection. Polling should cover the gap before SSE resumes.
                    drop(stream);
                    let fallback = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n{\"selfId\":1,\"now\":42}";
                    drop(respond(&listener, "state", fallback).await);
                    let _snapshot = snapshots.wait_for(|s| s.now == 42).await.unwrap();
                } else {
                    mgr.disconnect().await;
                    assert!(!mgr.state().connected);
                    if id == 2 {
                        mgr.reconnect().await;
                    }
                }
            }
            mgr.shutdown().await;
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn push_is_silent_without_server_while_command_errors() {
        let dir = tempdir().unwrap();
        let http = Arc::new(HttpClientFactory::new(None));
        let vault: Arc<dyn SecretVault> = Arc::new(MemoryVault::new());
        let social = Arc::new(SocialClient::new(
            SocialConfig::new(None, "4.0.0", "test"),
            http,
            vault,
            dir.path().join("social.json"),
        ));
        let mgr = ConnectManager::new(social);
        let pb = ConnectPlayback {
            track: None,
            queue: Vec::new(),
            index: -1,
            position: 0.0,
            playing: false,
            volume: 0.8,
            muted: false,
            shuffle: false,
            repeat: RepeatMode::Off,
            at: 0,
        };
        mgr.push(&pb, false).await.unwrap();
        assert!(matches!(
            mgr.send_command(&ConnectCommand::Play, None).await,
            Err(CoreError::Unavailable(_))
        ));
        assert!(matches!(
            mgr.transfer(None, None).await,
            Err(CoreError::Unavailable(_))
        ));
    }

    #[test]
    fn http_status_only_stops_session_on_unauthorized() {
        assert_eq!(outcome_for_http_status(StatusCode::OK), None);
        assert_eq!(
            outcome_for_http_status(StatusCode::UNAUTHORIZED),
            Some(ConnectOutcome::StopForSession)
        );
        for transient in [
            StatusCode::NOT_FOUND,
            StatusCode::NOT_IMPLEMENTED,
            StatusCode::BAD_GATEWAY,
            StatusCode::SERVICE_UNAVAILABLE,
            StatusCode::INTERNAL_SERVER_ERROR,
            StatusCode::TOO_MANY_REQUESTS,
        ] {
            assert_eq!(
                outcome_for_http_status(transient),
                Some(ConnectOutcome::RetryWithPoll),
                "status {transient} should retry instead of stopping session"
            );
        }
    }

    #[test]
    fn transfer_body_serializes_optional_target_and_playback() {
        assert_eq!(build_transfer_body(None, None), serde_json::json!({}));
        assert_eq!(
            build_transfer_body(Some(42), None),
            serde_json::json!({ "targetDevice": 42 })
        );

        let pb = ConnectPlayback {
            track: None,
            queue: Vec::new(),
            index: -1,
            position: 12.5,
            playing: true,
            volume: 0.75,
            muted: false,
            shuffle: true,
            repeat: RepeatMode::One,
            at: 1_700_000_000_000,
        };
        let with_playback = build_transfer_body(Some(42), Some(&pb));
        assert_eq!(with_playback["targetDevice"], 42);
        assert_eq!(with_playback["playback"]["position"], 12.5);
        assert_eq!(with_playback["playback"]["playing"], true);
        assert_eq!(with_playback["playback"]["repeat"], "one");

        let self_with_playback = build_transfer_body(None, Some(&pb));
        assert!(self_with_playback.get("targetDevice").is_none());
        assert_eq!(self_with_playback["playback"]["volume"], 0.75);
    }
}
