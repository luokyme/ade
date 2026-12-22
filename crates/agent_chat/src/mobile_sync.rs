//! Mirrors agent chats to the mobile web client through a relay (see `crates/ade_relay`).
//!
//! The relay only forwards frames: Ade connects out to it as the host, phones connect as clients,
//! and every chat stays in this process.

use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use agent_harness::{
    PermissionMode, ReasoningLevel, SkillRef, UserInputAnswer, usage::PlanUsage, view,
};
use anyhow::{Context as _, Result, anyhow, bail};
use async_tungstenite::tungstenite::Message;
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use collections::{HashMap, HashSet};
use editor::{Editor, EditorEvent};
use futures::{StreamExt as _, channel::mpsc};
use gpui::{
    App, AppContext as _, ClipboardItem, Context, DismissEvent, Entity, EventEmitter, FocusHandle,
    Focusable, Global, IntoElement, ParentElement, Render, SharedString, Styled, Subscription,
    Task, Window, div, px,
};
use i18n::t;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json, value::RawValue};
use settings::Settings as _;
use ui::{
    Button, ButtonCommon as _, ButtonStyle, Clickable as _, Color, Headline, HeadlineSize, Label,
    LabelCommon as _, LabelSize, Switch, ToggleState, h_flex, prelude::*, v_flex,
};
use util::ResultExt as _;
use workspace::{ModalView, Workspace};

use crate::{
    AgentChatSettings, AgentKind,
    session::{AgentSession, AgentStore, ChatReference, Entry, Prompt, StoreEvent, display_title},
};

const DEFAULT_RELAY_URL: &str = "wss://ade.ioto.top/ws";
const FLUSH_DELAY: Duration = Duration::from_millis(60);
/// The relay pings every 25 seconds, so silence this long means the connection is gone.
const IDLE_TIMEOUT: Duration = Duration::from_secs(80);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_BACKOFF: Duration = Duration::from_secs(60);
const QR_CELL: f32 = 4.;
const QR_QUIET_ZONE: f32 = 4.;

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SyncConfig {
    #[serde(default)]
    enabled: bool,
    #[serde(default = "default_relay_url")]
    relay_url: String,
    #[serde(default = "new_device_id")]
    device_id: String,
    #[serde(default = "new_secret")]
    secret: String,
    #[serde(default)]
    push_subscriptions: Vec<Value>,
}

impl Default for SyncConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            relay_url: default_relay_url(),
            device_id: new_device_id(),
            secret: new_secret(),
            push_subscriptions: Vec::new(),
        }
    }
}

fn default_relay_url() -> String {
    DEFAULT_RELAY_URL.to_string()
}

fn new_device_id() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

fn new_secret() -> String {
    format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    )
}

impl SyncConfig {
    /// The fragment never reaches the relay's access logs, only the page's script.
    fn pairing_url(&self) -> String {
        format!(
            "{}/#d={}&k={}",
            web_origin(&self.relay_url),
            self.device_id,
            self.secret
        )
    }
}

fn web_origin(relay_url: &str) -> String {
    let url = relay_url.trim().trim_end_matches('/');
    let url = url.strip_suffix("/ws").unwrap_or(url);
    if let Some(rest) = url.strip_prefix("wss://") {
        format!("https://{rest}")
    } else if let Some(rest) = url.strip_prefix("ws://") {
        format!("http://{rest}")
    } else {
        url.to_string()
    }
}

fn config_path() -> PathBuf {
    paths::data_dir()
        .join("agent_sessions")
        .join("mobile_sync.json")
}

fn write_config(path: &Path, config: &SyncConfig) -> Result<()> {
    let json = serde_json::to_vec_pretty(config)?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let temporary = path.with_extension("json.tmp");
    std::fs::write(&temporary, json)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&temporary, std::fs::Permissions::from_mode(0o600))?;
    }
    std::fs::rename(&temporary, path)?;
    Ok(())
}

#[derive(Clone, PartialEq)]
pub(crate) enum SyncStatus {
    Off,
    Connecting,
    Online { clients: usize },
    Offline(SharedString),
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct ViewKey {
    session: String,
    subagent: Option<String>,
}

#[derive(Default)]
struct ViewState {
    sent: Vec<Arc<RawValue>>,
    state: Option<Value>,
    /// The first update is sent even when empty, replacing whatever the phone still shows.
    synced: bool,
}

#[derive(Default)]
struct ClientState {
    views: HashMap<ViewKey, ViewState>,
}

struct WatchedSession {
    session: Entity<AgentSession>,
    _observation: Subscription,
}

struct GlobalMobileSync(Entity<MobileSync>);

impl Global for GlobalMobileSync {}

pub(crate) struct MobileSync {
    store: Entity<AgentStore>,
    config_path: PathBuf,
    config: SyncConfig,
    loaded: bool,
    status: SyncStatus,
    outgoing: Option<mpsc::UnboundedSender<String>>,
    clients: HashMap<u64, ClientState>,
    watched: HashMap<String, WatchedSession>,
    dirty: HashSet<String>,
    sessions_dirty: bool,
    last_sessions: Option<Value>,
    flush_task: Option<Task<()>>,
    connection: Task<Result<()>>,
    save_task: Task<()>,
    _subscriptions: Vec<Subscription>,
}

pub(crate) fn attach(store: &Entity<AgentStore>, cx: &mut App) {
    let sync = cx.new(|cx| MobileSync::new(store.clone(), config_path(), cx));
    cx.set_global(GlobalMobileSync(sync));
}

pub(crate) fn global(cx: &App) -> Option<Entity<MobileSync>> {
    cx.try_global::<GlobalMobileSync>()
        .map(|sync| sync.0.clone())
}

fn send_frame(outgoing: &Option<mpsc::UnboundedSender<String>>, frame: &impl Serialize) {
    let Some(outgoing) = outgoing else {
        return;
    };
    match serde_json::to_string(frame) {
        Ok(text) => {
            if outgoing.unbounded_send(text).is_err() {
                log::debug!("mobile sync connection closed before a frame was sent");
            }
        }
        Err(error) => log::error!("failed to encode a mobile sync frame: {error}"),
    }
}

#[derive(Serialize)]
struct ToClient<'a, T: Serialize> {
    to: Option<u64>,
    msg: &'a T,
}

#[derive(Serialize)]
struct EntriesEvent<'a> {
    event: &'static str,
    session: &'a str,
    subagent: Option<&'a str>,
    from: usize,
    entries: &'a [Arc<RawValue>],
}

#[derive(Deserialize)]
struct RelayFrame {
    #[serde(default)]
    relay: Option<String>,
    #[serde(default)]
    client: Option<u64>,
    #[serde(default)]
    from: Option<u64>,
    #[serde(default)]
    msg: Option<ClientRequest>,
    #[serde(default)]
    endpoint: Option<String>,
}

#[derive(Deserialize)]
struct ClientRequest {
    #[serde(default)]
    id: Option<u64>,
    method: String,
    #[serde(default)]
    params: Value,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SessionParams {
    session: String,
    #[serde(default)]
    subagent: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SendParams {
    session: String,
    #[serde(default)]
    text: String,
    #[serde(default)]
    images: Vec<UploadedImage>,
    #[serde(default)]
    attachment_paths: Vec<PathBuf>,
    #[serde(default)]
    skills: Vec<SkillRef>,
    #[serde(default)]
    chat_references: Vec<ChatReference>,
    #[serde(default)]
    steer: Option<bool>,
}

#[derive(Deserialize)]
struct UploadedImage {
    data: String,
    #[serde(rename = "type")]
    mime: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AnswerParams {
    session: String,
    question: String,
    answers: Vec<UserInputAnswer>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PermissionParams {
    session: String,
    question: String,
    allow: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct NewChatParams {
    kind: AgentKind,
    cwd: PathBuf,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct KindParams {
    kind: AgentKind,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SettingsParams {
    session: String,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    reasoning: Option<ReasoningLevel>,
    #[serde(default)]
    permission: Option<PermissionMode>,
    #[serde(default)]
    option: Option<(String, String)>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
enum QueueAction {
    Remove,
    SendNow,
    Steer,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct QueueParams {
    session: String,
    queued: u64,
    action: QueueAction,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TaskParams {
    session: String,
    task: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct IndexParams {
    session: String,
    index: usize,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RenameParams {
    session: String,
    title: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct FlagParams {
    session: String,
    value: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DirectoryParams {
    #[serde(default)]
    path: Option<PathBuf>,
    #[serde(default)]
    hidden: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PathParams {
    path: PathBuf,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ImageParams {
    session: String,
    path: PathBuf,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PushParams {
    subscription: Value,
}

#[derive(Deserialize)]
struct SpeechParams {
    text: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct EndpointParams {
    endpoint: String,
}

enum Reply {
    Now(Result<Value>),
    Later(Task<Result<Value>>),
}

fn parse<T: serde::de::DeserializeOwned>(params: Value) -> Result<T> {
    serde_json::from_value(params).context("invalid request parameters")
}

fn ok() -> Result<Value> {
    Ok(json!({}))
}

fn synthesize_speech(text: &str) -> Result<Value> {
    if text.chars().count() > 600 {
        bail!("the text is too long to speak");
    }
    let mut last_error = None;
    for program in ["espeak-ng", "espeak"] {
        match run_speech_program(program, text) {
            Ok(wav) => {
                let (mime, audio) = match compress_to_mp3(&wav) {
                    Ok(mp3) => ("audio/mpeg", mp3),
                    Err(error) => {
                        log::warn!("couldn't compress speech audio, sending WAV: {error:#}");
                        ("audio/wav", wav)
                    }
                };
                return Ok(json!({
                    "type": mime,
                    "data": BASE64.encode(audio),
                }));
            }
            Err(error) => last_error = Some(error),
        }
    }
    Err(last_error.unwrap_or_else(|| anyhow!("no local speech synthesizer is available")))
}

fn run_speech_program(program: &str, text: &str) -> Result<Vec<u8>> {
    use std::io::Write as _;
    use std::process::{Command, Stdio};
    let mut child = Command::new(program)
        .args(["--stdin", "-v", "cmn", "-s", "185", "--stdout", "-b", "1"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("couldn't start {program}"))?;
    {
        let mut stdin = child
            .stdin
            .take()
            .context("couldn't write to the speech synthesizer")?;
        stdin
            .write_all(text.as_bytes())
            .context("couldn't send text to the speech synthesizer")?;
    }
    let output = child
        .wait_with_output()
        .context("the speech synthesizer didn't finish")?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        bail!("{program} failed: {}", stderr.trim());
    }
    if output.stdout.is_empty() {
        bail!("{program} produced no audio");
    }
    Ok(output.stdout)
}

fn compress_to_mp3(wav: &[u8]) -> Result<Vec<u8>> {
    use std::io::Write as _;
    use std::process::{Command, Stdio};
    let mut child = Command::new("ffmpeg")
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-i",
            "pipe:0",
            "-f",
            "mp3",
            "-b:a",
            "32k",
            "-ac",
            "1",
            "-ar",
            "22050",
            "pipe:1",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("couldn't start ffmpeg")?;
    let mut stdin = child.stdin.take().context("couldn't write to ffmpeg")?;
    let audio = wav.to_vec();
    let writer = std::thread::spawn(move || stdin.write_all(&audio));
    let output = child.wait_with_output().context("ffmpeg didn't finish")?;
    let write_error = writer.join().ok().and_then(|result| result.err());
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        bail!("ffmpeg failed: {}", stderr.trim());
    }
    if let Some(error) = write_error {
        return Err(error).context("couldn't send WAV audio to ffmpeg");
    }
    if output.stdout.is_empty() {
        bail!("ffmpeg produced no audio");
    }
    Ok(output.stdout)
}

impl MobileSync {
    fn new(store: Entity<AgentStore>, config_path: PathBuf, cx: &mut Context<Self>) -> Self {
        let subscriptions = vec![
            cx.observe(&store, |this, _, cx| {
                if !this.clients.is_empty() {
                    this.sessions_dirty = true;
                    this.schedule_flush(cx);
                }
            }),
            cx.subscribe(&store, |this, store, event, cx| {
                this.store_event(&store, event, cx)
            }),
        ];
        let path = config_path.clone();
        cx.spawn(async move |this, cx| {
            let loaded = cx
                .background_spawn(async move {
                    match std::fs::read(&path) {
                        Ok(json) => serde_json::from_slice::<SyncConfig>(&json)
                            .context("failed to parse the mobile sync settings")
                            .map(Some),
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
                        Err(error) => Err(error).context("failed to read the mobile sync settings"),
                    }
                })
                .await;
            this.update(cx, |this, cx| {
                match loaded {
                    Ok(Some(config)) => this.config = config,
                    Ok(None) => {}
                    Err(error) => log::error!("{error:#}"),
                }
                this.loaded = true;
                this.connect(cx);
            })
            .log_err();
        })
        .detach();
        Self {
            store,
            config_path,
            config: SyncConfig::default(),
            loaded: false,
            status: SyncStatus::Off,
            outgoing: None,
            clients: HashMap::default(),
            watched: HashMap::default(),
            dirty: HashSet::default(),
            sessions_dirty: false,
            last_sessions: None,
            flush_task: None,
            connection: Task::ready(Ok(())),
            save_task: Task::ready(()),
            _subscriptions: subscriptions,
        }
    }

    pub(crate) fn status(&self) -> &SyncStatus {
        &self.status
    }

    pub(crate) fn enabled(&self) -> bool {
        self.config.enabled
    }

    pub(crate) fn relay_url(&self) -> &str {
        &self.config.relay_url
    }

    pub(crate) fn pairing_url(&self) -> String {
        self.config.pairing_url()
    }

    pub(crate) fn set_enabled(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if !self.loaded || self.config.enabled == enabled {
            return;
        }
        self.config.enabled = enabled;
        self.save_config(cx);
        self.connect(cx);
    }

    pub(crate) fn set_relay_url(&mut self, url: String, cx: &mut Context<Self>) {
        let url = url.trim().to_string();
        if !self.loaded || url.is_empty() || url == self.config.relay_url {
            return;
        }
        self.config.relay_url = url;
        self.save_config(cx);
        self.connect(cx);
    }

    /// Phones paired before lose access, and so do their notification subscriptions.
    pub(crate) fn reset_pairing(&mut self, cx: &mut Context<Self>) {
        if !self.loaded {
            return;
        }
        self.config.device_id = new_device_id();
        self.config.secret = new_secret();
        self.config.push_subscriptions.clear();
        self.save_config(cx);
        self.connect(cx);
    }

    fn save_config(&mut self, cx: &mut Context<Self>) {
        let config = self.config.clone();
        let path = self.config_path.clone();
        let previous = std::mem::replace(&mut self.save_task, Task::ready(()));
        self.save_task = cx.background_spawn(async move {
            previous.await;
            write_config(&path, &config)
                .context("failed to save the mobile sync settings")
                .log_err();
        });
        cx.notify();
    }

    fn reset_connection_state(&mut self) {
        self.outgoing = None;
        self.clients.clear();
        self.watched.clear();
        self.dirty.clear();
        self.sessions_dirty = false;
        self.last_sessions = None;
        self.flush_task = None;
    }

    fn connect(&mut self, cx: &mut Context<Self>) {
        self.connection = Task::ready(Ok(()));
        self.reset_connection_state();
        if !self.config.enabled {
            self.status = SyncStatus::Off;
            cx.notify();
            return;
        }
        let url = self.config.relay_url.clone();
        let hello = json!({
            "role": "host",
            "device": self.config.device_id,
            "secret": self.config.secret,
        })
        .to_string();
        self.status = SyncStatus::Connecting;
        cx.notify();
        self.connection = cx.spawn(async move |this, cx| {
            let mut backoff = Duration::from_secs(1);
            loop {
                let (outgoing_sender, outgoing_receiver) = mpsc::unbounded();
                let (incoming_sender, mut incoming_receiver) = mpsc::unbounded();
                let socket = gpui_tokio::Tokio::spawn_result(
                    cx,
                    run_socket(
                        url.clone(),
                        hello.clone(),
                        outgoing_receiver,
                        incoming_sender,
                    ),
                );
                this.update(cx, |this, _| this.outgoing = Some(outgoing_sender))?;
                while let Some(text) = incoming_receiver.next().await {
                    if text.starts_with(r#"{"relay":"ready""#) {
                        backoff = Duration::from_secs(1);
                    }
                    this.update(cx, |this, cx| this.relay_message(&text, cx))?;
                }
                let error = socket.await.err();
                this.update(cx, |this, cx| this.connection_lost(error, cx))?;
                cx.background_executor().timer(backoff).await;
                backoff = (backoff * 2).min(MAX_BACKOFF);
                this.update(cx, |this, cx| {
                    this.status = SyncStatus::Connecting;
                    cx.notify();
                })?;
            }
        });
    }

    fn connection_lost(&mut self, error: Option<anyhow::Error>, cx: &mut Context<Self>) {
        self.reset_connection_state();
        if !matches!(self.status, SyncStatus::Offline(_)) {
            self.status = SyncStatus::Offline(match error {
                Some(error) => {
                    log::info!("mobile sync relay connection lost: {error:#}");
                    format!("{error:#}").into()
                }
                None => t!("Disconnected from the relay"),
            });
        }
        cx.notify();
    }

    fn relay_message(&mut self, text: &str, cx: &mut Context<Self>) {
        let frame = match serde_json::from_str::<RelayFrame>(text) {
            Ok(frame) => frame,
            Err(error) => {
                log::warn!("mobile sync received an unreadable frame: {error}");
                return;
            }
        };
        if let Some(event) = frame.relay.as_deref() {
            match (event, frame.client) {
                ("ready", _) => {
                    self.status = SyncStatus::Online { clients: 0 };
                    cx.notify();
                }
                ("clientJoined", Some(client)) => self.client_joined(client, cx),
                ("clientLeft", Some(client)) => {
                    self.clients.remove(&client);
                    self.release_unviewed();
                    self.status = SyncStatus::Online {
                        clients: self.clients.len(),
                    };
                    cx.notify();
                }
                ("pushGone", _) => {
                    if let Some(endpoint) = frame.endpoint {
                        self.forget_push(&endpoint, cx);
                    }
                }
                ("unauthorized", _) => {
                    self.status = SyncStatus::Offline(t!(
                        "The relay refused this device. Reset pairing to get a new device ID."
                    ));
                    cx.notify();
                }
                _ => log::debug!("unknown relay event {event}"),
            }
            return;
        }
        if let (Some(client), Some(request)) = (frame.from, frame.msg)
            && self.clients.contains_key(&client)
        {
            self.request(client, request, cx);
        }
    }

    fn client_joined(&mut self, client: u64, cx: &mut Context<Self>) {
        self.clients.insert(client, ClientState::default());
        self.status = SyncStatus::Online {
            clients: self.clients.len(),
        };
        let host = self.host_info(cx);
        send_frame(
            &self.outgoing,
            &ToClient {
                to: Some(client),
                msg: &host,
            },
        );
        let sessions = self.sessions_event(cx);
        send_frame(
            &self.outgoing,
            &ToClient {
                to: Some(client),
                msg: &sessions,
            },
        );
        self.last_sessions = Some(sessions);
        cx.notify();
    }

    fn host_info(&self, cx: &App) -> Value {
        let settings = AgentChatSettings::get_global(cx);
        let agents: Vec<Value> = settings
            .agents()
            .iter()
            .map(|kind| {
                json!({
                    "kind": kind,
                    "label": kind.label(),
                    "permissions": PermissionMode::choices(kind.harness_id()),
                    "hasUsage": kind.has_plan_usage(),
                })
            })
            .collect();
        json!({
            "event": "host",
            "name": host_name(),
            "agents": agents,
            "home": paths::home_dir(),
            "steerByDefault": settings.steer_while_working,
        })
    }

    fn sessions_event(&self, cx: &App) -> Value {
        let sessions: Vec<Value> = self
            .store
            .read(cx)
            .summaries(|_| true, cx)
            .into_iter()
            .map(|summary| {
                json!({
                    "id": summary.id,
                    "kind": summary.kind,
                    "title": summary.title,
                    "createdAt": summary.created_at,
                    "updatedAt": summary.updated_at,
                    "working": summary.working,
                    "needsInput": summary.needs_input,
                    "pinned": summary.pinned,
                    "archived": summary.archived,
                    "parentId": summary.parent_id,
                    "sideChat": summary.side_chat,
                    "outcome": summary.outcome,
                    "unseen": summary.unseen,
                    "projectRoot": summary.project_root,
                    "branch": summary.branch,
                })
            })
            .collect();
        json!({ "event": "sessions", "sessions": sessions })
    }

    fn store_event(
        &mut self,
        store: &Entity<AgentStore>,
        event: &StoreEvent,
        cx: &mut Context<Self>,
    ) {
        if self.outgoing.is_none() {
            return;
        }
        let (id, kind, body) = match event {
            StoreEvent::SessionFinished { id, errored: false } => {
                (id, "finished", t!("Run finished"))
            }
            StoreEvent::SessionFinished { id, errored: true } => (id, "error", t!("Run failed")),
            StoreEvent::SessionNeedsInput { id } => (id, "needsInput", t!("Waiting on your input")),
        };
        let Some(metadata) = store
            .read(cx)
            .sessions_metadata()
            .find(|metadata| metadata.id == *id)
        else {
            return;
        };
        if metadata.side_chat {
            return;
        }
        let title = display_title(&metadata.title);
        let notice = json!({
            "event": "notify",
            "session": id,
            "kind": kind,
            "title": title,
            "body": body,
        });
        send_frame(
            &self.outgoing,
            &ToClient {
                to: None,
                msg: &notice,
            },
        );
        for subscription in &self.config.push_subscriptions {
            send_frame(
                &self.outgoing,
                &json!({
                    "push": {
                        "subscription": subscription,
                        "payload": {
                            "title": title,
                            "body": body,
                            "session": id,
                            "kind": kind,
                        },
                    },
                }),
            );
        }
    }

    fn forget_push(&mut self, endpoint: &str, cx: &mut Context<Self>) {
        let before = self.config.push_subscriptions.len();
        self.config
            .push_subscriptions
            .retain(|subscription| subscription["endpoint"].as_str() != Some(endpoint));
        if self.config.push_subscriptions.len() != before {
            self.save_config(cx);
        }
    }

    fn reply(&self, client: u64, id: Option<u64>, result: Result<Value>) {
        let Some(id) = id else {
            if let Err(error) = result {
                log::warn!("mobile client request failed: {error:#}");
            }
            return;
        };
        let message = match result {
            Ok(result) => json!({ "id": id, "result": result }),
            Err(error) => json!({ "id": id, "error": format!("{error:#}") }),
        };
        send_frame(
            &self.outgoing,
            &ToClient {
                to: Some(client),
                msg: &message,
            },
        );
    }

    fn request(&mut self, client: u64, request: ClientRequest, cx: &mut Context<Self>) {
        let id = request.id;
        match self.dispatch(client, &request.method, request.params, cx) {
            Reply::Now(result) => self.reply(client, id, result),
            Reply::Later(task) => cx
                .spawn(async move |this, cx| {
                    let result = task.await;
                    this.update(cx, |this, _| this.reply(client, id, result))
                        .log_err();
                })
                .detach(),
        }
    }

    fn live_session(&self, id: &str) -> Result<Entity<AgentSession>> {
        self.watched
            .get(id)
            .map(|watched| watched.session.clone())
            .ok_or_else(|| anyhow!("open the chat first"))
    }

    fn dispatch(
        &mut self,
        client: u64,
        method: &str,
        params: Value,
        cx: &mut Context<Self>,
    ) -> Reply {
        match method {
            "open" => Reply::Later(self.open(client, params, cx)),
            "openSubagent" => Reply::Now(self.open_subagent(client, params, cx)),
            "close" => Reply::Now(self.close_view(client, params)),
            "send" => self.send_message(params, cx),
            "stop" => Reply::Now(self.with_session(params, cx, |session, cx| {
                session.stop(cx);
                ok()
            })),
            "answer" => Reply::Now((|| {
                let params: AnswerParams = parse(params)?;
                let session = self.live_session(&params.session)?;
                session.update(cx, |session, cx| {
                    session.answer(&params.question, params.answers, cx)
                });
                ok()
            })()),
            "permission" => Reply::Now((|| {
                let params: PermissionParams = parse(params)?;
                let session = self.live_session(&params.session)?;
                session.update(cx, |session, cx| {
                    session.answer_permission(&params.question, params.allow, cx)
                });
                ok()
            })()),
            "newChat" => Reply::Now(self.new_chat(params, cx)),
            "models" => Reply::Now(self.models(params, cx)),
            "settings" => Reply::Now(self.update_settings(params, cx)),
            "queue" => Reply::Now((|| {
                let params: QueueParams = parse(params)?;
                let session = self.live_session(&params.session)?;
                session.update(cx, |session, cx| match params.action {
                    QueueAction::Remove => session.remove_queued(params.queued, cx),
                    QueueAction::SendNow => session.send_queued_now(params.queued, cx),
                    QueueAction::Steer => session.steer_queued(params.queued, cx),
                });
                ok()
            })()),
            "stopTask" => Reply::Now((|| {
                let params: TaskParams = parse(params)?;
                let session = self.live_session(&params.session)?;
                session.update(cx, |session, cx| {
                    session.stop_background_task(&params.task);
                    cx.notify();
                });
                ok()
            })()),
            "commands" => Reply::Now(self.commands(params, cx)),
            "usage" => Reply::Now(self.usage(params, cx)),
            "speech" => self.speech(params, cx),
            "editMessage" => Reply::Now(self.edit_message(params, cx)),
            "fork" => Reply::Later(self.fork(params, cx)),
            "rename" => Reply::Now((|| {
                let params: RenameParams = parse(params)?;
                self.store.update(cx, |store, cx| {
                    store.rename_session(&params.session, params.title, cx)
                });
                ok()
            })()),
            "pin" => Reply::Now((|| {
                let params: FlagParams = parse(params)?;
                self.store.update(cx, |store, cx| {
                    store.set_pinned(&params.session, params.value, cx)
                });
                ok()
            })()),
            "archive" => Reply::Now((|| {
                let params: FlagParams = parse(params)?;
                self.store.update(cx, |store, cx| {
                    store.set_archived(&params.session, params.value, cx)
                });
                ok()
            })()),
            "delete" => Reply::Now((|| {
                let params: SessionParams = parse(params)?;
                self.forget_session(&params.session);
                self.store
                    .update(cx, |store, cx| store.delete_session(&params.session, cx));
                ok()
            })()),
            "image" => Reply::Later(self.image(params, cx)),
            "registerPush" => Reply::Now((|| {
                let params: PushParams = parse(params)?;
                let endpoint = params.subscription["endpoint"]
                    .as_str()
                    .context("the subscription has no endpoint")?
                    .to_string();
                self.config
                    .push_subscriptions
                    .retain(|known| known["endpoint"].as_str() != Some(endpoint.as_str()));
                self.config.push_subscriptions.push(params.subscription);
                self.save_config(cx);
                ok()
            })()),
            "unregisterPush" => Reply::Now((|| {
                let params: EndpointParams = parse(params)?;
                self.forget_push(&params.endpoint, cx);
                ok()
            })()),
            "projects" => Reply::Later(self.projects(cx)),
            "listDirectory" => Reply::Later(list_directory(params, cx)),
            "openProject" => Reply::Later(open_project(params, cx)),
            other => Reply::Now(Err(anyhow!("unknown request {other}"))),
        }
    }

    fn with_session(
        &self,
        params: Value,
        cx: &mut Context<Self>,
        action: impl FnOnce(&mut AgentSession, &mut Context<AgentSession>) -> Result<Value>,
    ) -> Result<Value> {
        let params: SessionParams = parse(params)?;
        let session = self.live_session(&params.session)?;
        session.update(cx, action)
    }

    fn open(&mut self, client: u64, params: Value, cx: &mut Context<Self>) -> Task<Result<Value>> {
        let params: SessionParams = match parse(params) {
            Ok(params) => params,
            Err(error) => return Task::ready(Err(error)),
        };
        let opening = self
            .store
            .update(cx, |store, cx| store.open_session(&params.session, cx));
        cx.spawn(async move |this, cx| {
            let session = opening.await?;
            this.update(cx, |this, cx| {
                this.watch(session.clone(), cx);
                session.update(cx, |session, cx| session.mark_seen(cx));
                let key = ViewKey {
                    session: params.session.clone(),
                    subagent: None,
                };
                let client = this
                    .clients
                    .get_mut(&client)
                    .context("the phone disconnected")?;
                client.views.insert(key, ViewState::default());
                this.mark_dirty(&params.session, cx);
                ok()
            })?
        })
    }

    fn open_subagent(
        &mut self,
        client: u64,
        params: Value,
        cx: &mut Context<Self>,
    ) -> Result<Value> {
        let params: SessionParams = parse(params)?;
        let subagent = params.subagent.context("missing subagent")?;
        self.live_session(&params.session)?;
        let client = self
            .clients
            .get_mut(&client)
            .context("the phone disconnected")?;
        client.views.insert(
            ViewKey {
                session: params.session.clone(),
                subagent: Some(subagent),
            },
            ViewState::default(),
        );
        self.mark_dirty(&params.session, cx);
        ok()
    }

    fn close_view(&mut self, client: u64, params: Value) -> Result<Value> {
        let params: SessionParams = parse(params)?;
        if let Some(client) = self.clients.get_mut(&client) {
            client.views.remove(&ViewKey {
                session: params.session,
                subagent: params.subagent,
            });
        }
        self.release_unviewed();
        ok()
    }

    fn forget_session(&mut self, id: &str) {
        for client in self.clients.values_mut() {
            client.views.retain(|key, _| key.session != id);
        }
        self.watched.remove(id);
        self.dirty.remove(id);
    }

    fn watch(&mut self, session: Entity<AgentSession>, cx: &mut Context<Self>) {
        let id = session.read(cx).metadata().id.clone();
        if self.watched.contains_key(&id) {
            return;
        }
        let observation = cx.observe(&session, {
            let id = id.clone();
            move |this, _, cx| this.mark_dirty(&id, cx)
        });
        self.watched.insert(
            id,
            WatchedSession {
                session,
                _observation: observation,
            },
        );
    }

    fn release_unviewed(&mut self) {
        let clients = &self.clients;
        self.watched.retain(|id, _| {
            clients
                .values()
                .any(|client| client.views.keys().any(|key| key.session == *id))
        });
    }

    fn mark_dirty(&mut self, session: &str, cx: &mut Context<Self>) {
        self.dirty.insert(session.to_string());
        self.schedule_flush(cx);
    }

    fn schedule_flush(&mut self, cx: &mut Context<Self>) {
        if self.flush_task.is_some() || self.clients.is_empty() {
            return;
        }
        self.flush_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(FLUSH_DELAY).await;
            this.update(cx, |this, cx| {
                this.flush_task = None;
                this.flush(cx);
            })
            .log_err();
        }));
    }

    fn flush(&mut self, cx: &mut Context<Self>) {
        if std::mem::take(&mut self.sessions_dirty) {
            let sessions = self.sessions_event(cx);
            if self.last_sessions.as_ref() != Some(&sessions) {
                send_frame(
                    &self.outgoing,
                    &ToClient {
                        to: None,
                        msg: &sessions,
                    },
                );
                self.last_sessions = Some(sessions);
            }
        }
        for session_id in std::mem::take(&mut self.dirty) {
            let Some(watched) = self.watched.get(&session_id) else {
                continue;
            };
            let session = watched.session.clone();
            let mut subagents: Vec<Option<String>> = Vec::new();
            for client in self.clients.values() {
                for key in client.views.keys() {
                    if key.session == session_id && !subagents.contains(&key.subagent) {
                        subagents.push(key.subagent.clone());
                    }
                }
            }
            if subagents.is_empty() {
                continue;
            }
            let computed: Vec<(Option<String>, Value, Option<Vec<Arc<RawValue>>>)> = session
                .update(cx, |session, cx| {
                    subagents
                        .into_iter()
                        .map(|subagent| {
                            let state = view_state(session, subagent.as_deref());
                            let entries = session
                                .encoded_entries(subagent.as_deref(), cx)
                                .log_err()
                                .flatten();
                            (subagent, state, entries)
                        })
                        .collect()
                });
            let outgoing = self.outgoing.clone();
            for (client_id, client) in &mut self.clients {
                for (key, view) in &mut client.views {
                    if key.session != session_id {
                        continue;
                    }
                    let Some((_, state, entries)) = computed
                        .iter()
                        .find(|(subagent, _, _)| *subagent == key.subagent)
                    else {
                        continue;
                    };
                    if view.state.as_ref() != Some(state) {
                        send_frame(
                            &outgoing,
                            &ToClient {
                                to: Some(*client_id),
                                msg: &json!({
                                    "event": "state",
                                    "session": session_id,
                                    "subagent": key.subagent,
                                    "state": state,
                                }),
                            },
                        );
                        view.state = Some(state.clone());
                    }
                    let Some(entries) = entries else {
                        continue;
                    };
                    let unchanged = view
                        .sent
                        .iter()
                        .zip(entries.iter())
                        .take_while(|(sent, current)| Arc::ptr_eq(sent, current))
                        .count();
                    if view.synced && unchanged == view.sent.len() && unchanged == entries.len() {
                        continue;
                    }
                    send_frame(
                        &outgoing,
                        &ToClient {
                            to: Some(*client_id),
                            msg: &EntriesEvent {
                                event: "entries",
                                session: &session_id,
                                subagent: key.subagent.as_deref(),
                                from: unchanged,
                                entries: entries.get(unchanged..).unwrap_or_default(),
                            },
                        },
                    );
                    view.synced = true;
                    view.sent = entries.clone();
                }
            }
        }
    }

    fn send_message(&mut self, params: Value, cx: &mut Context<Self>) -> Reply {
        let params: SendParams = match parse(params) {
            Ok(params) => params,
            Err(error) => return Reply::Now(Err(error)),
        };
        let session = match self.live_session(&params.session) {
            Ok(session) => session,
            Err(error) => return Reply::Now(Err(error)),
        };
        let steer = params
            .steer
            .unwrap_or_else(|| AgentChatSettings::get_global(cx).steer_while_working);
        let images = params.images;
        let staging = cx.background_spawn(async move {
            let mut paths = params.attachment_paths;
            for image in images {
                let extension = match image.mime.as_str() {
                    "image/png" => "png",
                    "image/jpeg" | "image/jpg" => "jpg",
                    "image/gif" => "gif",
                    "image/webp" => "webp",
                    other => bail!("unsupported image type {other}"),
                };
                let bytes = BASE64
                    .decode(image.data.as_bytes())
                    .context("the image data is not valid base64")?;
                paths.push(crate::chat_view::stage_image_bytes(extension, &bytes)?);
            }
            anyhow::Ok(paths)
        });
        let text = params.text;
        let skills = params.skills;
        Reply::Later(cx.spawn(async move |_, cx| {
            let attachments = staging.await?;
            let prompt = Prompt {
                skills: skills
                    .into_iter()
                    .filter(|skill| text.contains(&format!("${}", skill.name)))
                    .collect(),
                chat_references: params
                    .chat_references
                    .into_iter()
                    .filter(|reference| text.contains(&reference.mention))
                    .collect(),
                text,
                attachments,
            };
            if prompt.text.trim().is_empty() && prompt.attachments.is_empty() {
                bail!("the message is empty");
            }
            session.update(cx, |session, cx| {
                if session.is_deleted() {
                    bail!("this chat was deleted");
                }
                session.send_message_steering(prompt, steer, cx);
                ok()
            })
        }))
    }

    fn new_chat(&mut self, params: Value, cx: &mut Context<Self>) -> Result<Value> {
        let params: NewChatParams = parse(params)?;
        if !params.cwd.is_dir() {
            bail!("{} is not a folder", params.cwd.display());
        }
        let session = self.store.update(cx, |store, cx| {
            store.start_new_chat(params.kind, params.cwd, cx)
        });
        let id = session.read(cx).metadata().id.clone();
        Ok(json!({ "session": id }))
    }

    fn speech(&mut self, params: Value, cx: &mut Context<Self>) -> Reply {
        let params: SpeechParams = match parse(params) {
            Ok(params) => params,
            Err(error) => return Reply::Now(Err(error)),
        };
        let text = params.text.trim().to_string();
        if text.is_empty() {
            return Reply::Now(Err(anyhow!("the text is empty")));
        }
        Reply::Later(cx.background_spawn(async move { synthesize_speech(&text) }))
    }

    fn models(&mut self, params: Value, cx: &mut Context<Self>) -> Result<Value> {
        let params: KindParams = parse(params)?;
        self.store
            .update(cx, |store, cx| store.ensure_models(params.kind, cx));
        let store = self.store.read(cx);
        Ok(json!({
            "loading": store.discovered_models(params.kind).is_none(),
            "models": store.picker_models(params.kind, None),
        }))
    }

    fn update_settings(&mut self, params: Value, cx: &mut Context<Self>) -> Result<Value> {
        let params: SettingsParams = parse(params)?;
        let session = self.live_session(&params.session)?;
        let kind = session.read(cx).kind();
        if let Some(model_id) = params.model {
            let previous = session.read(cx).settings().model.clone();
            let model = self
                .store
                .read(cx)
                .picker_models(kind, Some(&model_id))
                .into_iter()
                .find(|model| model.id == model_id)
                .context("unknown model")?;
            if let Some(previous) = previous {
                self.store.update(cx, |store, _| {
                    store.remember_unlisted_model(kind, &previous)
                });
            }
            session.update(cx, |session, cx| {
                session.update_settings(
                    |settings| {
                        settings.reasoning =
                            view::clamp_reasoning(settings.reasoning, &model.reasoning_levels);
                        settings.options =
                            view::offered_options(&model, std::mem::take(&mut settings.options));
                        settings.model = Some(model.id.clone());
                    },
                    cx,
                )
            });
        }
        if let Some(reasoning) = params.reasoning {
            session.update(cx, |session, cx| {
                session.update_settings(|settings| settings.reasoning = Some(reasoning), cx)
            });
        }
        if let Some(permission) = params.permission {
            if !PermissionMode::choices(kind.harness_id()).contains(&permission) {
                bail!("{} doesn't offer this permission mode", kind.label());
            }
            session.update(cx, |session, cx| {
                session.update_settings(|settings| settings.permission = permission, cx)
            });
        }
        if let Some((option, choice)) = params.option {
            session.update(cx, |session, cx| {
                session.update_settings(
                    |settings| {
                        settings.options.insert(option, Value::String(choice));
                    },
                    cx,
                )
            });
        }
        ok()
    }

    fn commands(&mut self, params: Value, cx: &mut Context<Self>) -> Result<Value> {
        let params: SessionParams = parse(params)?;
        let session = self.live_session(&params.session)?;
        let (kind, cwd) = {
            let session = session.read(cx);
            (session.kind(), session.metadata().cwd.clone())
        };
        let needs_commands = self
            .store
            .read(cx)
            .commands(kind, &cwd)
            .is_none_or(|catalog| !catalog.loaded && !catalog.is_loading());
        let needs_skills = self
            .store
            .read(cx)
            .skills(kind, &cwd)
            .is_none_or(|catalog| !catalog.loaded);
        self.store.update(cx, |store, cx| {
            if needs_commands {
                store.refresh_commands(kind, cwd.clone(), cx);
            }
            if needs_skills {
                store.refresh_skills(kind, cwd.clone(), cx);
            }
        });
        let store = self.store.read(cx);
        let commands = store.commands(kind, &cwd);
        let skills = store.skills(kind, &cwd);
        Ok(json!({
            "loading": commands.is_none_or(|catalog| !catalog.loaded)
                || skills.is_none_or(|catalog| !catalog.loaded),
            "commands": commands.map(|catalog| catalog.commands.clone()).unwrap_or_default(),
            "skills": skills
                .map(|catalog| catalog.skills.iter().filter(|skill| skill.enabled).cloned().collect::<Vec<_>>())
                .unwrap_or_default(),
        }))
    }

    fn usage(&mut self, params: Value, cx: &mut Context<Self>) -> Result<Value> {
        let params: KindParams = parse(params)?;
        if !params.kind.has_plan_usage() {
            return Ok(json!({ "usage": Value::Null, "loading": false }));
        }
        self.store.update(cx, |store, cx| {
            store.refresh_plan_usage(params.kind, false, cx)
        });
        let state = self.store.read(cx).plan_usage(params.kind);
        let usage: Option<&PlanUsage> = state.and_then(|state| state.usage.as_ref());
        Ok(json!({
            "usage": usage,
            "error": state.and_then(|state| state.error.clone()),
            "loading": state.is_some_and(|state| state.loading),
        }))
    }

    fn edit_message(&mut self, params: Value, cx: &mut Context<Self>) -> Result<Value> {
        let params: IndexParams = parse(params)?;
        let session = self.live_session(&params.session)?;
        if !session.read(cx).can_edit_message(params.index) {
            bail!("this message can't be edited");
        }
        let (target, prompt) = if session.read(cx).edits_in_fork() {
            self.store
                .update(cx, |store, cx| {
                    store.fork_for_edit(&session, params.index, cx)
                })
                .context("couldn't fork the chat to edit the message")?
        } else {
            let prompt = session
                .update(cx, |session, cx| session.edit_last_message(cx))
                .context("couldn't take the message back")?;
            (session, prompt)
        };
        let id = target.read(cx).metadata().id.clone();
        Ok(json!({
            "session": id,
            "text": prompt.text,
            "attachments": prompt.attachments,
            "skills": prompt.skills,
            "chatReferences": prompt.chat_references,
        }))
    }

    fn fork(&mut self, params: Value, cx: &mut Context<Self>) -> Task<Result<Value>> {
        let params: SessionParams = match parse(params) {
            Ok(params) => params,
            Err(error) => return Task::ready(Err(error)),
        };
        let forking = self.store.update(cx, |store, cx| {
            store.fork_session(&params.session, false, cx)
        });
        cx.spawn(async move |_, cx| {
            let fork = forking.await?;
            let id = fork.read_with(cx, |fork, _| fork.metadata().id.clone());
            Ok(json!({ "session": id }))
        })
    }

    /// Open projects first, then Ade's recent projects and the folders of earlier chats.
    fn projects(&mut self, cx: &mut Context<Self>) -> Task<Result<Value>> {
        let open = open_project_roots(cx);
        let mut known: Vec<(PathBuf, i64)> = self
            .store
            .read(cx)
            .sessions_metadata()
            .map(|metadata| (metadata.project_root().to_path_buf(), metadata.updated_at))
            .collect();
        let database = workspace::WorkspaceDb::global(cx);
        let fs = <dyn fs::Fs>::global(cx);
        cx.background_spawn(async move {
            let recent = database
                .recent_project_workspaces(fs.as_ref())
                .await
                .context("couldn't read Ade's recent projects")
                .log_err()
                .unwrap_or_default();
            for workspace in recent {
                if !matches!(
                    workspace.location,
                    workspace::SerializedWorkspaceLocation::Local
                ) {
                    continue;
                }
                for path in workspace.paths.paths() {
                    known.push((path.clone(), workspace.timestamp.timestamp()));
                }
            }
            let mut projects: Vec<(PathBuf, i64)> = Vec::new();
            for (path, used_at) in known {
                match projects.iter_mut().find(|(known, _)| *known == path) {
                    Some((_, latest)) => *latest = (*latest).max(used_at),
                    None => projects.push((path, used_at)),
                }
            }
            projects
                .sort_by_key(|(path, used_at)| (!open.contains(path), std::cmp::Reverse(*used_at)));
            let projects: Vec<Value> = projects
                .into_iter()
                .filter(|(path, _)| path.is_dir())
                .map(|(path, used_at)| {
                    json!({
                        "path": path,
                        "name": path
                            .file_name()
                            .map(|name| name.to_string_lossy().into_owned())
                            .unwrap_or_else(|| path.display().to_string()),
                        "open": open.contains(&path),
                        "usedAt": used_at,
                    })
                })
                .collect();
            Ok(json!(projects))
        })
    }

    fn image(&mut self, params: Value, cx: &mut Context<Self>) -> Task<Result<Value>> {
        let params: ImageParams = match parse(params) {
            Ok(params) => params,
            Err(error) => return Task::ready(Err(error)),
        };
        let allowed = self
            .live_session(&params.session)
            .map(|session| session.read(cx).references_file(&params.path));
        match allowed {
            Ok(true) => {}
            Ok(false) => return Task::ready(Err(anyhow!("this chat doesn't show that image"))),
            Err(error) => return Task::ready(Err(error)),
        }
        cx.background_spawn(async move {
            let bytes = std::fs::read(&params.path)
                .with_context(|| format!("couldn't read {}", params.path.display()))?;
            let mime = match params
                .path
                .extension()
                .and_then(|extension| extension.to_str())
                .map(str::to_ascii_lowercase)
                .as_deref()
            {
                Some("png") => "image/png",
                Some("jpg" | "jpeg") => "image/jpeg",
                Some("gif") => "image/gif",
                Some("webp") => "image/webp",
                Some("svg") => "image/svg+xml",
                Some("bmp") => "image/bmp",
                _ => "application/octet-stream",
            };
            Ok(json!({ "type": mime, "data": BASE64.encode(bytes) }))
        })
    }
}

fn view_state(session: &AgentSession, subagent: Option<&str>) -> Value {
    if let Some(id) = subagent {
        return json!({
            "status": session.subagent(id).and_then(|subagent| subagent.status()),
            "running": session.subagent_running(id),
            "missing": session.subagent(id).is_none(),
        });
    }
    let metadata = session.metadata();
    let editable: Vec<usize> = session
        .entries()
        .iter()
        .enumerate()
        .filter(|(index, entry)| {
            matches!(entry, Entry::User { .. }) && session.can_edit_message(*index)
        })
        .map(|(index, _)| index)
        .collect();
    let mut subagents: Vec<Value> = session
        .subagent_ids()
        .map(|id| {
            json!({
                "id": id,
                "status": session.subagent(id).and_then(|subagent| subagent.status()),
                "running": session.subagent_running(id),
            })
        })
        .collect();
    subagents.sort_by(|left, right| left["id"].as_str().cmp(&right["id"].as_str()));
    json!({
        "title": display_title(&metadata.title),
        "kind": metadata.kind,
        "cwd": metadata.cwd,
        "projectRoot": metadata.project_root(),
        "branch": metadata.branch,
        "pinned": metadata.pinned,
        "archived": metadata.archived,
        "parentId": metadata.parent_id,
        "working": session.is_working(),
        "compacting": session.is_compacting(),
        "runFailed": session.run_failed(),
        "deleted": session.is_deleted(),
        "settings": metadata.settings,
        "context": metadata.context,
        "queue": session
            .queue()
            .iter()
            .map(|queued| json!({
                "id": queued.id,
                "text": queued.prompt.text,
                "attachments": queued.prompt.attachments,
            }))
            .collect::<Vec<_>>(),
        "questions": session
            .pending_questions()
            .iter()
            .map(|pending| json!({
                "id": pending.id(),
                "permission": pending.is_permission(),
                "questions": pending.questions,
            }))
            .collect::<Vec<_>>(),
        "backgroundTasks": session
            .background_tasks()
            .iter()
            .map(|task| json!({
                "taskId": task.task_id,
                "toolUseId": task.tool_use_id,
                "kind": task.kind,
                "description": task.description,
            }))
            .collect::<Vec<_>>(),
        "canStopTasks": session.can_stop_background_tasks(),
        "editable": editable,
        "subagents": subagents,
    })
}

fn host_name() -> String {
    std::fs::read_to_string("/etc/hostname")
        .ok()
        .map(|name| name.trim().to_string())
        .filter(|name| !name.is_empty())
        .or_else(|| std::env::var("HOSTNAME").ok())
        .or_else(|| std::env::var("COMPUTERNAME").ok())
        .unwrap_or_else(|| "Ade".to_string())
}

fn open_project_roots(cx: &App) -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = Vec::new();
    for window in crate::workspace_windows(cx) {
        let Ok(multi) = window.read(cx) else {
            continue;
        };
        for workspace in multi.workspaces() {
            let project = workspace.read(cx).project();
            if project.read(cx).is_via_remote_server() {
                continue;
            }
            for worktree in project.read(cx).visible_worktrees(cx) {
                let root = worktree.read(cx).abs_path().to_path_buf();
                if !roots.contains(&root) {
                    roots.push(root);
                }
            }
        }
    }
    roots
}

const MAX_DIRECTORY_ENTRIES: usize = 2000;

fn list_directory(params: Value, cx: &App) -> Task<Result<Value>> {
    let params: DirectoryParams = match parse(params) {
        Ok(params) => params,
        Err(error) => return Task::ready(Err(error)),
    };
    cx.background_spawn(async move {
        let requested = params.path.unwrap_or_else(|| paths::home_dir().clone());
        let path = std::fs::canonicalize(&requested)
            .with_context(|| format!("couldn't open {}", requested.display()))?;
        let mut entries: Vec<(String, PathBuf)> = Vec::new();
        let mut truncated = false;
        for entry in
            std::fs::read_dir(&path).with_context(|| format!("couldn't list {}", path.display()))?
        {
            let Some(entry) = entry.log_err() else {
                continue;
            };
            let name = entry.file_name().to_string_lossy().into_owned();
            if !params.hidden && name.starts_with('.') {
                continue;
            }
            // `metadata` follows symlinks, so linked folders are listed too.
            if !std::fs::metadata(entry.path()).is_ok_and(|metadata| metadata.is_dir()) {
                continue;
            }
            if entries.len() == MAX_DIRECTORY_ENTRIES {
                truncated = true;
                break;
            }
            entries.push((name, entry.path()));
        }
        entries.sort_by_key(|(name, _)| name.to_lowercase());
        Ok(json!({
            "path": path,
            "parent": path.parent(),
            "truncated": truncated,
            "entries": entries
                .into_iter()
                .map(|(name, path)| json!({ "name": name, "path": path }))
                .collect::<Vec<_>>(),
        }))
    })
}

/// Opens the folder in Ade on the computer, as if it had been opened there.
fn open_project(params: Value, cx: &mut App) -> Task<Result<Value>> {
    let params: PathParams = match parse(params) {
        Ok(params) => params,
        Err(error) => return Task::ready(Err(error)),
    };
    if !params.path.is_dir() {
        return Task::ready(Err(anyhow!("{} is not a folder", params.path.display())));
    }
    let Some(app_state) = workspace::AppState::try_global(cx) else {
        return Task::ready(Err(anyhow!("Ade isn't ready to open projects yet")));
    };
    let opening = workspace::open_paths(
        &[params.path],
        app_state,
        workspace::OpenOptions::default(),
        cx,
    );
    cx.spawn(async move |_| {
        opening.await?;
        ok()
    })
}

async fn run_socket(
    url: String,
    hello: String,
    mut outgoing: mpsc::UnboundedReceiver<String>,
    incoming: mpsc::UnboundedSender<String>,
) -> Result<()> {
    use async_tungstenite::tokio::connect_async_with_tls_connector;

    let connector = tokio_rustls::TlsConnector::from(Arc::new(http_client_tls::tls_config()));
    let (socket, _) = tokio::time::timeout(
        CONNECT_TIMEOUT,
        connect_async_with_tls_connector(url, Some(connector)),
    )
    .await
    .map_err(|_| anyhow!("timed out connecting to the relay"))?
    .context("couldn't connect to the relay")?;
    let (mut sender, mut receiver) = socket.split();
    sender.send(Message::text(hello)).await?;
    loop {
        tokio::select! {
            message = tokio::time::timeout(IDLE_TIMEOUT, receiver.next()) => {
                let message = match message {
                    Err(_) => bail!("the relay stopped responding"),
                    Ok(None) => return Ok(()),
                    Ok(Some(message)) => message?,
                };
                match message {
                    Message::Text(text) => {
                        if incoming.unbounded_send(text.to_string()).is_err() {
                            return Ok(());
                        }
                    }
                    Message::Close(_) => return Ok(()),
                    _ => {}
                }
            }
            text = outgoing.next() => match text {
                Some(text) => sender.send(Message::text(text)).await?,
                None => return Ok(()),
            },
        }
    }
}

pub(crate) fn toggle_modal(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    // Creating the store attaches mobile sync, so it exists from here on.
    crate::agent_panel::store_for(workspace, cx);
    let Some(sync) = global(cx) else {
        return;
    };
    workspace.toggle_modal(window, cx, move |window, cx| {
        MobileSyncModal::new(sync, window, cx)
    });
}

pub(crate) struct MobileSyncModal {
    sync: Entity<MobileSync>,
    relay_editor: Entity<Editor>,
    focus_handle: FocusHandle,
    qr: Option<(String, qrcodegen::QrCode)>,
    _subscriptions: Vec<Subscription>,
}

impl MobileSyncModal {
    fn new(sync: Entity<MobileSync>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let relay_editor = cx.new(|cx| {
            let mut editor = Editor::single_line(window, cx);
            editor.set_text(sync.read(cx).relay_url().to_string(), window, cx);
            editor
        });
        let subscriptions = vec![
            cx.observe(&sync, |_, _, cx| cx.notify()),
            cx.subscribe_in(&relay_editor, window, |this, editor, event, _, cx| {
                if matches!(event, EditorEvent::Blurred) {
                    let url = editor.read(cx).text(cx);
                    this.sync.update(cx, |sync, cx| sync.set_relay_url(url, cx));
                }
            }),
        ];
        Self {
            sync,
            relay_editor,
            focus_handle: cx.focus_handle(),
            qr: None,
            _subscriptions: subscriptions,
        }
    }

    fn qr_code(&mut self, url: &str) -> Option<&qrcodegen::QrCode> {
        if self.qr.as_ref().is_none_or(|(known, _)| known != url) {
            self.qr = qrcodegen::QrCode::encode_text(url, qrcodegen::QrCodeEcc::Medium)
                .log_err()
                .map(|code| (url.to_string(), code));
        }
        self.qr.as_ref().map(|(_, code)| code)
    }
}

fn render_qr(code: &qrcodegen::QrCode) -> gpui::AnyElement {
    let size = code.size();
    let rows = (0..size).map(|y| {
        h_flex().children((0..size).map(move |x| {
            div()
                .size(px(QR_CELL))
                .when(code.get_module(x, y), |cell| cell.bg(gpui::black()))
        }))
    });
    v_flex()
        .p(px(QR_CELL * QR_QUIET_ZONE))
        .bg(gpui::white())
        .rounded(px(6.))
        .children(rows)
        .into_any_element()
}

impl Render for MobileSyncModal {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let sync = self.sync.read(cx);
        let enabled = sync.enabled();
        let url = sync.pairing_url();
        let (status, status_color) = match sync.status() {
            SyncStatus::Off => (t!("Off"), Color::Muted),
            SyncStatus::Connecting => (t!("Connecting to the relay…"), Color::Muted),
            SyncStatus::Online { clients: 0 } => {
                (t!("Connected. No phone is open."), Color::Success)
            }
            SyncStatus::Online { clients } => (
                t!("Connected. {count} phone(s) open.", count = clients),
                Color::Success,
            ),
            SyncStatus::Offline(reason) => {
                (t!("Offline: {reason}", reason = reason), Color::Warning)
            }
        };
        let qr = if enabled {
            self.qr_code(&url).map(render_qr)
        } else {
            None
        };
        v_flex()
            .key_context("MobileSyncModal")
            .track_focus(&self.focus_handle)
            .w(px(420.))
            .p_4()
            .gap_3()
            .elevation_3(cx)
            .child(
                h_flex()
                    .justify_between()
                    .child(Headline::new(t!("Mobile Sync")).size(HeadlineSize::Small))
                    .child(
                        Switch::new("mobile-sync-enabled", ToggleState::from(enabled)).on_click(
                            cx.listener(|this, state: &ToggleState, _, cx| {
                                let enabled = *state == ToggleState::Selected;
                                this.sync
                                    .update(cx, |sync, cx| sync.set_enabled(enabled, cx));
                            }),
                        ),
                    ),
            )
            .child(
                Label::new(t!(
                    "One link for every project on this computer: open it on your phone to follow and control chats and to open projects. Anyone with the link can control your agents."
                ))
                .size(LabelSize::Small)
                .color(Color::Muted),
            )
            .child(Label::new(status).size(LabelSize::Small).color(status_color))
            .when_some(qr, |this, qr| {
                this.child(h_flex().justify_center().child(qr)).child(
                    h_flex()
                        .gap_2()
                        .child(
                            Button::new("mobile-sync-copy", t!("Copy Pairing Link"))
                                .style(ButtonStyle::Filled)
                                .on_click(move |_, _, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(url.clone()))
                                }),
                        )
                        .child(
                            Button::new("mobile-sync-reset", t!("Reset Pairing"))
                                .style(ButtonStyle::Subtle)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.sync.update(cx, |sync, cx| sync.reset_pairing(cx));
                                })),
                        ),
                )
            })
            .child(
                v_flex()
                    .gap_1()
                    .child(
                        Label::new(t!("Relay"))
                            .size(LabelSize::Small)
                            .color(Color::Muted),
                    )
                    .child(
                        div()
                            .px_2()
                            .py_1()
                            .rounded_md()
                            .border_1()
                            .border_color(cx.theme().colors().border)
                            .child(self.relay_editor.clone()),
                    ),
            )
    }
}

impl Focusable for MobileSyncModal {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl EventEmitter<DismissEvent> for MobileSyncModal {}
impl ModalView for MobileSyncModal {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::tests::{feed_events, feed_user, new_store};
    use agent_harness::AgentEvent;
    use gpui::TestAppContext;

    struct Phone {
        frames: mpsc::UnboundedReceiver<String>,
    }

    impl Phone {
        fn received(&mut self) -> Vec<Value> {
            let mut frames = Vec::new();
            while let Ok(text) = self.frames.try_recv() {
                let frame: Value = serde_json::from_str(&text).expect("frames are JSON");
                frames.push(frame);
            }
            frames
        }
    }

    fn events<'a>(frames: &'a [Value], name: &str) -> Vec<&'a Value> {
        frames
            .iter()
            .filter(|frame| frame["msg"]["event"] == name)
            .map(|frame| &frame["msg"])
            .collect()
    }

    fn connect_phone(sync: &Entity<MobileSync>, client: u64, cx: &mut TestAppContext) -> Phone {
        let (sender, frames) = mpsc::unbounded();
        sync.update(cx, |sync, cx| {
            sync.outgoing = Some(sender);
            sync.relay_message(
                &json!({ "relay": "clientJoined", "client": client }).to_string(),
                cx,
            );
        });
        Phone { frames }
    }

    fn from_phone(sync: &Entity<MobileSync>, client: u64, msg: Value, cx: &mut TestAppContext) {
        sync.update(cx, |sync, cx| {
            sync.relay_message(&json!({ "from": client, "msg": msg }).to_string(), cx)
        });
        cx.executor().advance_clock(FLUSH_DELAY * 2);
        cx.run_until_parked();
    }

    #[gpui::test]
    async fn streams_a_chat_to_the_phone_incrementally(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        let sync = cx.new(|cx| {
            MobileSync::new(store.clone(), directory.path().join("mobile_sync.json"), cx)
        });
        cx.run_until_parked();
        let session = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx)
        });
        let id = session.read_with(cx, |session, _| session.metadata().id.clone());

        let mut phone = connect_phone(&sync, 7, cx);
        let frames = phone.received();
        assert_eq!(events(&frames, "host").len(), 1);
        let sessions = events(&frames, "sessions");
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0]["sessions"][0]["id"], json!(id));

        from_phone(
            &sync,
            7,
            json!({ "id": 1, "method": "open", "params": { "session": id } }),
            cx,
        );
        let frames = phone.received();
        assert!(
            frames
                .iter()
                .any(|frame| frame["msg"]["id"] == 1 && frame["msg"]["result"].is_object())
        );
        assert!(frames.iter().all(|frame| frame["to"] == 7));
        let entries = events(&frames, "entries");
        assert_eq!(entries.len(), 1, "an empty chat still gets its first sync");
        assert_eq!(entries[0]["from"], 0);
        assert_eq!(events(&frames, "state").len(), 1);

        feed_user(&session, "hello", cx);
        feed_events(
            &session,
            vec![AgentEvent::TextDelta { text: "Hi".into() }],
            cx,
        );
        cx.executor().advance_clock(FLUSH_DELAY * 2);
        cx.run_until_parked();
        let frames = phone.received();
        let entries = events(&frames, "entries");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0]["from"], 0);
        assert_eq!(entries[0]["entries"][0]["type"], "user");
        assert_eq!(entries[0]["entries"][1]["text"], "Hi");

        feed_events(
            &session,
            vec![AgentEvent::TextDelta {
                text: " there".into(),
            }],
            cx,
        );
        cx.executor().advance_clock(FLUSH_DELAY * 2);
        cx.run_until_parked();
        let frames = phone.received();
        let entries = events(&frames, "entries");
        assert_eq!(entries.len(), 1);
        assert_eq!(
            entries[0]["from"], 1,
            "only the streaming reply is sent again"
        );
        assert_eq!(entries[0]["entries"][0]["text"], "Hi there");

        from_phone(
            &sync,
            7,
            json!({ "id": 2, "method": "close", "params": { "session": id } }),
            cx,
        );
        phone.received();
        feed_events(
            &session,
            vec![AgentEvent::TextDelta { text: "!".into() }],
            cx,
        );
        cx.executor().advance_clock(FLUSH_DELAY * 2);
        cx.run_until_parked();
        assert!(events(&phone.received(), "entries").is_empty());
        sync.read_with(cx, |sync, _| assert!(sync.watched.is_empty()));
    }

    #[gpui::test]
    async fn rejects_requests_for_chats_the_phone_has_not_opened(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        let sync = cx.new(|cx| {
            MobileSync::new(store.clone(), directory.path().join("mobile_sync.json"), cx)
        });
        cx.run_until_parked();
        let session = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx)
        });
        let id = session.read_with(cx, |session, _| session.metadata().id.clone());
        let mut phone = connect_phone(&sync, 3, cx);
        phone.received();

        from_phone(
            &sync,
            3,
            json!({
                "id": 5,
                "method": "image",
                "params": { "session": id, "path": "/etc/passwd" },
            }),
            cx,
        );
        let frames = phone.received();
        assert!(
            frames
                .iter()
                .any(|frame| frame["msg"]["id"] == 5 && frame["msg"]["error"].is_string())
        );

        from_phone(
            &sync,
            3,
            json!({ "id": 6, "method": "open", "params": { "session": id } }),
            cx,
        );
        phone.received();
        from_phone(
            &sync,
            3,
            json!({
                "id": 7,
                "method": "image",
                "params": { "session": id, "path": "/etc/passwd" },
            }),
            cx,
        );
        let frames = phone.received();
        assert!(
            frames
                .iter()
                .any(|frame| frame["msg"]["id"] == 7 && frame["msg"]["error"].is_string()),
            "only images shown in the chat can be read"
        );
    }

    #[gpui::test]
    async fn lists_only_folders_and_refuses_to_open_files(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().expect("temporary directory");
        std::fs::create_dir(directory.path().join("src")).expect("create folder");
        std::fs::create_dir(directory.path().join(".git")).expect("create folder");
        std::fs::write(directory.path().join("README.md"), "readme").expect("create file");
        let store = new_store(directory.path(), cx);
        let sync = cx.new(|cx| {
            MobileSync::new(store.clone(), directory.path().join("mobile_sync.json"), cx)
        });
        cx.run_until_parked();
        let mut phone = connect_phone(&sync, 4, cx);
        phone.received();

        from_phone(
            &sync,
            4,
            json!({
                "id": 1,
                "method": "listDirectory",
                "params": { "path": directory.path() },
            }),
            cx,
        );
        let frames = phone.received();
        let listing = frames
            .iter()
            .find(|frame| frame["msg"]["id"] == 1)
            .map(|frame| &frame["msg"]["result"])
            .expect("a listing");
        let names: Vec<&str> = listing["entries"]
            .as_array()
            .expect("entries")
            .iter()
            .filter_map(|entry| entry["name"].as_str())
            .collect();
        assert_eq!(names, ["src"], "files and hidden folders are left out");

        from_phone(
            &sync,
            4,
            json!({
                "id": 2,
                "method": "openProject",
                "params": { "path": directory.path().join("README.md") },
            }),
            cx,
        );
        let frames = phone.received();
        assert!(
            frames
                .iter()
                .any(|frame| frame["msg"]["id"] == 2 && frame["msg"]["error"].is_string())
        );
    }

    #[test]
    fn pairing_link_points_at_the_relay_website() {
        let config = SyncConfig {
            relay_url: "wss://relay.example.com/ws".into(),
            device_id: "device".into(),
            secret: "secret".into(),
            ..SyncConfig::default()
        };
        assert_eq!(
            config.pairing_url(),
            "https://relay.example.com/#d=device&k=secret"
        );
    }
}
