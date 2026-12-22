use crate::{
    AgentEvent, BackgroundTaskKind, Harness, HarnessId, PermissionMode, RunControls, RunRequest,
    Steer, SteerMessage, UserInputAnswer, UserInputQuestion,
};
use futures::StreamExt as _;
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    path::{Path, PathBuf},
    sync::{Arc, Weak},
    time::Duration,
};
use tokio::sync::{mpsc, oneshot, watch};
use tokio_util::sync::CancellationToken;

pub const PROTOCOL_VERSION: u32 = 1;
const CONNECT_RETRY: Duration = Duration::from_millis(100);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const HELLO_TIMEOUT: Duration = Duration::from_secs(5);
const IDLE_JOB_TIMEOUT: Duration = Duration::from_secs(15 * 60);
const QUESTION_POLL_INTERVAL: Duration = Duration::from_millis(100);
const IDLE_CHECK_INTERVAL: Duration = Duration::from_secs(30);
const FORCE_CLOSE_GRACE: Duration = Duration::from_secs(5);

#[derive(Clone, Debug, thiserror::Error)]
#[error("{0}")]
pub struct HostError(pub String);

impl HostError {
    fn disconnected() -> Self {
        Self("the agent host disconnected".to_owned())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostCheckpoint {
    pub run_id: String,
    pub seq: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JobInfo {
    pub chat_id: String,
    pub run_id: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackgroundTaskState {
    pub task_id: String,
    pub tool_use_id: Option<String>,
    pub kind: BackgroundTaskKind,
    pub description: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JobState {
    #[serde(default)]
    pub working: bool,
    #[serde(default)]
    pub compacting: bool,
    #[serde(default)]
    pub background_tasks: Vec<BackgroundTaskState>,
    #[serde(default)]
    pub known_tasks: Vec<BackgroundTaskState>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum HostItem {
    Event { event: AgentEvent },
    Error { message: String },
    WorkingSet { working: bool },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JobEvent {
    pub seq: u64,
    pub item: HostItem,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingQuestionInfo {
    pub request_id: String,
    pub questions: Vec<UserInputQuestion>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StartedRun {
    pub run_id: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AttachedJob {
    pub run_id: String,
    pub state_seq: u64,
    pub state: JobState,
    pub last_seq: u64,
    pub ended: bool,
    pub events: Vec<JobEvent>,
    pub pending_questions: Vec<PendingQuestionInfo>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
enum ClientMessage {
    Hello {
        version: u32,
    },
    List {
        req: u64,
    },
    Start {
        req: u64,
        chat_id: String,
        harness: HarnessId,
        request: RunRequest,
    },
    Attach {
        req: u64,
        chat_id: String,
        checkpoint: Option<HostCheckpoint>,
    },
    Steer {
        chat_id: String,
        message: SteerMessage,
    },
    StopTurn {
        req: u64,
        chat_id: String,
    },
    Interrupt {
        chat_id: String,
    },
    Permission {
        chat_id: String,
        mode: PermissionMode,
    },
    StopTask {
        chat_id: String,
        task_id: String,
    },
    Answer {
        chat_id: String,
        request_id: String,
        answers: Vec<UserInputAnswer>,
    },
    Ack {
        chat_id: String,
        run_id: String,
        seq: u64,
    },
    Close {
        chat_id: String,
    },
    Cancel {
        chat_id: String,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
enum ServerMessage {
    Hello {
        version: u32,
    },
    Started {
        req: u64,
        result: Result<StartedRun, String>,
    },
    Attached {
        req: u64,
        result: Result<Option<AttachedJob>, String>,
    },
    Listed {
        req: u64,
        jobs: Vec<JobInfo>,
    },
    StopTurned {
        req: u64,
        acknowledged: bool,
    },
    Event {
        chat_id: String,
        run_id: String,
        seq: u64,
        item: HostItem,
    },
    Ended {
        chat_id: String,
        run_id: String,
    },
    Question {
        chat_id: String,
        run_id: String,
        request_id: String,
        questions: Vec<UserInputQuestion>,
    },
    QuestionWithdrawn {
        chat_id: String,
        run_id: String,
        request_id: String,
    },
}

#[derive(Clone, Debug)]
pub enum HostNotice {
    Event {
        run_id: String,
        seq: u64,
        item: HostItem,
    },
    Ended {
        run_id: String,
    },
    Question {
        run_id: String,
        request_id: String,
        questions: Vec<UserInputQuestion>,
    },
    QuestionWithdrawn {
        run_id: String,
        request_id: String,
    },
}

pub struct HostRun {
    pub run_id: String,
    pub notices: mpsc::UnboundedReceiver<HostNotice>,
    pub control: HostControl,
}

pub struct HostAttachment {
    pub job: AttachedJob,
    pub notices: mpsc::UnboundedReceiver<HostNotice>,
    pub control: HostControl,
}

#[derive(Clone)]
pub struct HostControl {
    connection: Arc<HostConnection>,
    chat_id: String,
}

impl HostControl {
    pub fn chat_id(&self) -> &str {
        &self.chat_id
    }

    fn send(&self, message: ClientMessage) -> Result<(), HostError> {
        self.connection.send(message)
    }

    pub fn steer(&self, message: SteerMessage) -> Result<(), HostError> {
        self.send(ClientMessage::Steer {
            chat_id: self.chat_id.clone(),
            message,
        })
    }

    pub fn interrupt(&self) -> Result<(), HostError> {
        self.send(ClientMessage::Interrupt {
            chat_id: self.chat_id.clone(),
        })
    }

    pub fn permission(&self, mode: PermissionMode) -> Result<(), HostError> {
        self.send(ClientMessage::Permission {
            chat_id: self.chat_id.clone(),
            mode,
        })
    }

    pub fn stop_task(&self, task_id: String) -> Result<(), HostError> {
        self.send(ClientMessage::StopTask {
            chat_id: self.chat_id.clone(),
            task_id,
        })
    }

    pub fn answer(&self, request_id: &str, answers: Vec<UserInputAnswer>) -> Result<(), HostError> {
        self.send(ClientMessage::Answer {
            chat_id: self.chat_id.clone(),
            request_id: request_id.to_owned(),
            answers,
        })
    }

    pub fn ack(&self, run_id: &str, seq: u64) -> Result<(), HostError> {
        self.send(ClientMessage::Ack {
            chat_id: self.chat_id.clone(),
            run_id: run_id.to_owned(),
            seq,
        })
    }

    pub async fn stop_turn(&self) -> Result<bool, HostError> {
        self.connection.stop_turn(self.chat_id.clone()).await
    }

    pub fn close(&self) -> Result<(), HostError> {
        self.send(ClientMessage::Close {
            chat_id: self.chat_id.clone(),
        })
    }

    pub fn cancel(&self) -> Result<(), HostError> {
        self.send(ClientMessage::Cancel {
            chat_id: self.chat_id.clone(),
        })
    }
}

pub struct HostClient {
    socket: PathBuf,
    spawn: bool,
    connection: tokio::sync::Mutex<Option<Arc<HostConnection>>>,
}

impl HostClient {
    pub fn new(socket: impl Into<PathBuf>) -> Self {
        Self::with_spawn(socket, true)
    }

    pub fn with_spawn(socket: impl Into<PathBuf>, spawn: bool) -> Self {
        Self {
            socket: socket.into(),
            spawn,
            connection: tokio::sync::Mutex::new(None),
        }
    }

    pub fn socket(&self) -> &Path {
        &self.socket
    }

    async fn connected(&self, allow_spawn: bool) -> Result<Arc<HostConnection>, HostError> {
        let mut guard = self.connection.lock().await;
        if let Some(connection) = guard.as_ref() {
            if connection.is_alive() {
                return Ok(Arc::clone(connection));
            }
        }
        let connection = connect_or_spawn(&self.socket, allow_spawn && self.spawn).await?;
        *guard = Some(Arc::clone(&connection));
        Ok(connection)
    }

    pub async fn list_jobs(&self) -> Result<Vec<JobInfo>, HostError> {
        let connection = self.connected(false).await?;
        connection.list_jobs().await
    }

    pub async fn attach(
        &self,
        chat_id: &str,
        checkpoint: Option<HostCheckpoint>,
    ) -> Result<Option<HostAttachment>, HostError> {
        let connection = self.connected(false).await?;
        connection.attach(chat_id.to_owned(), checkpoint).await
    }

    pub async fn start_run(
        &self,
        chat_id: &str,
        harness: HarnessId,
        request: RunRequest,
    ) -> Result<HostRun, HostError> {
        let connection = self.connected(true).await?;
        connection
            .start_run(chat_id.to_owned(), harness, request)
            .await
    }
}

enum ServerReply {
    Started(Result<StartedRun, String>),
    Attached(Result<Option<AttachedJob>, String>),
    Listed(Vec<JobInfo>),
    StopTurned(bool),
}

struct ChatSink {
    id: u64,
    sender: mpsc::UnboundedSender<HostNotice>,
}

struct ConnectionState {
    alive: bool,
    next_request: u64,
    waiters: HashMap<u64, oneshot::Sender<Result<ServerReply, HostError>>>,
    hello: Option<oneshot::Sender<u32>>,
    next_sink: u64,
    chats: HashMap<String, ChatSink>,
}

struct HostConnection {
    outgoing: mpsc::UnboundedSender<ClientMessage>,
    state: std::sync::Mutex<ConnectionState>,
}

impl HostConnection {
    fn lock_state(&self) -> std::sync::MutexGuard<'_, ConnectionState> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn is_alive(&self) -> bool {
        self.lock_state().alive
    }

    fn send(&self, message: ClientMessage) -> Result<(), HostError> {
        if !self.is_alive() {
            return Err(HostError::disconnected());
        }
        self.outgoing
            .send(message)
            .map_err(|_| HostError::disconnected())
    }

    async fn request(
        &self,
        build: impl FnOnce(u64) -> ClientMessage,
    ) -> Result<ServerReply, HostError> {
        let (req, receiver) = {
            let mut state = self.lock_state();
            if !state.alive {
                return Err(HostError::disconnected());
            }
            state.next_request += 1;
            let req = state.next_request;
            let (sender, receiver) = oneshot::channel();
            state.waiters.insert(req, sender);
            (req, receiver)
        };
        if self.outgoing.send(build(req)).is_err() {
            self.lock_state().waiters.remove(&req);
            return Err(HostError::disconnected());
        }
        match receiver.await {
            Ok(result) => result,
            Err(_) => Err(HostError::disconnected()),
        }
    }

    fn register_chat(&self, chat_id: &str) -> (u64, mpsc::UnboundedReceiver<HostNotice>) {
        let (sender, receiver) = mpsc::unbounded_channel();
        let mut state = self.lock_state();
        state.next_sink += 1;
        let id = state.next_sink;
        state
            .chats
            .insert(chat_id.to_owned(), ChatSink { id, sender });
        (id, receiver)
    }

    fn unregister_chat(&self, chat_id: &str, sink_id: u64) {
        let mut state = self.lock_state();
        if state
            .chats
            .get(chat_id)
            .is_some_and(|sink| sink.id == sink_id)
        {
            state.chats.remove(chat_id);
        }
    }

    async fn start_run(
        self: &Arc<Self>,
        chat_id: String,
        harness: HarnessId,
        request: RunRequest,
    ) -> Result<HostRun, HostError> {
        let (sink_id, notices) = self.register_chat(&chat_id);
        let reply = self
            .request(|req| ClientMessage::Start {
                req,
                chat_id: chat_id.clone(),
                harness,
                request,
            })
            .await;
        let result = match reply {
            Ok(ServerReply::Started(result)) => result,
            Ok(_) => Err("unexpected reply from the agent host".to_owned()),
            Err(error) => Err(error.to_string()),
        };
        match result {
            Ok(started) => Ok(HostRun {
                run_id: started.run_id,
                notices,
                control: HostControl {
                    connection: Arc::clone(self),
                    chat_id,
                },
            }),
            Err(message) => {
                self.unregister_chat(&chat_id, sink_id);
                Err(HostError(message))
            }
        }
    }

    async fn attach(
        self: &Arc<Self>,
        chat_id: String,
        checkpoint: Option<HostCheckpoint>,
    ) -> Result<Option<HostAttachment>, HostError> {
        let (sink_id, notices) = self.register_chat(&chat_id);
        let reply = self
            .request(|req| ClientMessage::Attach {
                req,
                chat_id: chat_id.clone(),
                checkpoint,
            })
            .await;
        let result = match reply {
            Ok(ServerReply::Attached(result)) => result,
            Ok(_) => Err("unexpected reply from the agent host".to_owned()),
            Err(error) => Err(error.to_string()),
        };
        match result {
            Ok(Some(job)) => Ok(Some(HostAttachment {
                job,
                notices,
                control: HostControl {
                    connection: Arc::clone(self),
                    chat_id,
                },
            })),
            Ok(None) => {
                self.unregister_chat(&chat_id, sink_id);
                Ok(None)
            }
            Err(message) => {
                self.unregister_chat(&chat_id, sink_id);
                Err(HostError(message))
            }
        }
    }

    async fn list_jobs(&self) -> Result<Vec<JobInfo>, HostError> {
        match self.request(|req| ClientMessage::List { req }).await? {
            ServerReply::Listed(jobs) => Ok(jobs),
            _ => Err(HostError("unexpected reply from the agent host".to_owned())),
        }
    }

    async fn stop_turn(&self, chat_id: String) -> Result<bool, HostError> {
        match self
            .request(|req| ClientMessage::StopTurn { req, chat_id })
            .await?
        {
            ServerReply::StopTurned(acknowledged) => Ok(acknowledged),
            _ => Err(HostError("unexpected reply from the agent host".to_owned())),
        }
    }

    fn resolve(&self, req: u64, reply: ServerReply) {
        let waiter = self.lock_state().waiters.remove(&req);
        if let Some(waiter) = waiter {
            if waiter.send(Ok(reply)).is_err() {
                log::debug!("an agent host reply had no waiter");
            }
        }
    }

    fn deliver(&self, chat_id: &str, notice: HostNotice) {
        let mut state = self.lock_state();
        let failed = match state.chats.get(chat_id) {
            Some(sink) => sink.sender.send(notice).is_err().then_some(sink.id),
            None => None,
        };
        if let Some(sink_id) = failed
            && state
                .chats
                .get(chat_id)
                .is_some_and(|sink| sink.id == sink_id)
        {
            state.chats.remove(chat_id);
        }
    }

    fn disconnect(&self) {
        let (waiters, hello, chats) = {
            let mut state = self.lock_state();
            if !state.alive {
                return;
            }
            state.alive = false;
            (
                std::mem::take(&mut state.waiters),
                state.hello.take(),
                std::mem::take(&mut state.chats),
            )
        };
        for (_, waiter) in waiters {
            if waiter.send(Err(HostError::disconnected())).is_err() {
                log::debug!("an agent host request had already been dropped");
            }
        }
        drop(hello);
        drop(chats);
    }

    fn handle_message(&self, message: ServerMessage) {
        match message {
            ServerMessage::Hello { version } => {
                let hello = self.lock_state().hello.take();
                if let Some(hello) = hello {
                    if hello.send(version).is_err() {
                        log::debug!("nothing waited for the agent host handshake");
                    }
                }
            }
            ServerMessage::Started { req, result } => {
                self.resolve(req, ServerReply::Started(result))
            }
            ServerMessage::Attached { req, result } => {
                self.resolve(req, ServerReply::Attached(result))
            }
            ServerMessage::Listed { req, jobs } => self.resolve(req, ServerReply::Listed(jobs)),
            ServerMessage::StopTurned { req, acknowledged } => {
                self.resolve(req, ServerReply::StopTurned(acknowledged))
            }
            ServerMessage::Event {
                chat_id,
                run_id,
                seq,
                item,
            } => self.deliver(&chat_id, HostNotice::Event { run_id, seq, item }),
            ServerMessage::Ended { chat_id, run_id } => {
                self.deliver(&chat_id, HostNotice::Ended { run_id })
            }
            ServerMessage::Question {
                chat_id,
                run_id,
                request_id,
                questions,
            } => self.deliver(
                &chat_id,
                HostNotice::Question {
                    run_id,
                    request_id,
                    questions,
                },
            ),
            ServerMessage::QuestionWithdrawn {
                chat_id,
                run_id,
                request_id,
            } => self.deliver(
                &chat_id,
                HostNotice::QuestionWithdrawn { run_id, request_id },
            ),
        }
    }
}

#[cfg(unix)]
async fn establish(stream: tokio::net::UnixStream) -> Result<Arc<HostConnection>, HostError> {
    let (read, write) = stream.into_split();
    let (outgoing, outgoing_rx) = mpsc::unbounded_channel();
    let (hello_tx, hello_rx) = oneshot::channel();
    let connection = Arc::new(HostConnection {
        outgoing,
        state: std::sync::Mutex::new(ConnectionState {
            alive: true,
            next_request: 0,
            waiters: HashMap::new(),
            hello: Some(hello_tx),
            next_sink: 0,
            chats: HashMap::new(),
        }),
    });
    tokio::spawn(write_loop(write, outgoing_rx, Arc::downgrade(&connection)));
    tokio::spawn(read_loop(read, Arc::downgrade(&connection)));
    connection.send(ClientMessage::Hello {
        version: PROTOCOL_VERSION,
    })?;
    let version = match tokio::time::timeout(HELLO_TIMEOUT, hello_rx).await {
        Ok(Ok(version)) => version,
        _ => {
            connection.disconnect();
            return Err(HostError(
                "the agent host did not answer the handshake".to_owned(),
            ));
        }
    };
    if version != PROTOCOL_VERSION {
        connection.disconnect();
        return Err(HostError(format!(
            "the agent host speaks protocol {version}, but this app expects {PROTOCOL_VERSION}"
        )));
    }
    Ok(connection)
}

#[cfg(unix)]
async fn read_loop(read: tokio::net::unix::OwnedReadHalf, connection: Weak<HostConnection>) {
    use tokio::io::AsyncBufReadExt as _;
    let mut lines = tokio::io::BufReader::new(read).lines();
    loop {
        match lines.next_line().await {
            Ok(Some(line)) => {
                let message = match serde_json::from_str::<ServerMessage>(&line) {
                    Ok(message) => message,
                    Err(error) => {
                        log::warn!("invalid message from the agent host: {error}");
                        break;
                    }
                };
                let Some(connection) = connection.upgrade() else {
                    break;
                };
                connection.handle_message(message);
            }
            Ok(None) => break,
            Err(error) => {
                log::debug!("agent host read failed: {error}");
                break;
            }
        }
    }
    if let Some(connection) = connection.upgrade() {
        connection.disconnect();
    }
}

#[cfg(unix)]
async fn write_loop(
    mut write: tokio::net::unix::OwnedWriteHalf,
    mut outgoing: mpsc::UnboundedReceiver<ClientMessage>,
    connection: Weak<HostConnection>,
) {
    use tokio::io::AsyncWriteExt as _;
    while let Some(message) = outgoing.recv().await {
        let Ok(mut line) = serde_json::to_string(&message) else {
            log::warn!("couldn't encode a message for the agent host");
            continue;
        };
        line.push('\n');
        if let Err(error) = write.write_all(line.as_bytes()).await {
            log::debug!("agent host write failed: {error}");
            break;
        }
        if let Err(error) = write.flush().await {
            log::debug!("agent host flush failed: {error}");
            break;
        }
    }
    let _ = write.shutdown().await;
    if let Some(connection) = connection.upgrade() {
        connection.disconnect();
    }
}

#[cfg(unix)]
#[allow(
    clippy::disallowed_methods,
    reason = "the detached agent host process must outlive the app"
)]
fn spawn_daemon(socket: &Path) -> Result<(), HostError> {
    use std::os::unix::process::CommandExt as _;
    let exe = std::env::current_exe()
        .map_err(|error| HostError(format!("couldn't find the Ade executable: {error}")))?;
    let log_path = socket.with_file_name("agent_host.log");
    let stderr = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
        .map(std::process::Stdio::from)
        .unwrap_or_else(|_| std::process::Stdio::null());
    let mut command = std::process::Command::new(exe);
    command
        .arg("--agent-host")
        .arg("--agent-host-socket")
        .arg(socket);
    command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(stderr);
    // SAFETY: setsid is async-signal-safe and only changes the child's session.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = command
        .spawn()
        .map_err(|error| HostError(format!("couldn't start the agent host: {error}")))?;
    if let Err(error) = std::thread::Builder::new()
        .name("agent-host-reaper".to_owned())
        .spawn(move || {
            let _ = child.wait();
        })
    {
        log::warn!("couldn't start the agent host reaper: {error}");
    }
    Ok(())
}

async fn connect_or_spawn(socket: &Path, spawn: bool) -> Result<Arc<HostConnection>, HostError> {
    #[cfg(unix)]
    {
        match tokio::net::UnixStream::connect(socket).await {
            Ok(stream) => return establish(stream).await,
            Err(error) if !spawn => {
                return Err(HostError(format!(
                    "the agent host isn't running at {}: {error}",
                    socket.display()
                )));
            }
            Err(_) => {}
        }
        if let Err(error) = spawn_daemon(socket) {
            log::warn!("could not start the agent host: {error}");
        }
        let deadline = tokio::time::Instant::now() + CONNECT_TIMEOUT;
        loop {
            match tokio::net::UnixStream::connect(socket).await {
                Ok(stream) => return establish(stream).await,
                Err(error) => {
                    if tokio::time::Instant::now() >= deadline {
                        return Err(HostError(format!(
                            "couldn't connect to the agent host at {}: {error}",
                            socket.display()
                        )));
                    }
                }
            }
            tokio::time::sleep(CONNECT_RETRY).await;
        }
    }
    #[cfg(not(unix))]
    {
        let _ = (socket, spawn);
        Err(HostError(
            "the agent host is only supported on Unix".to_owned(),
        ))
    }
}

pub fn run_daemon_blocking(socket: PathBuf) -> Result<(), HostError> {
    #[cfg(unix)]
    {
        server::run_blocking(socket)
    }
    #[cfg(not(unix))]
    {
        let _ = socket;
        Err(HostError(
            "the agent host is only supported on Unix".to_owned(),
        ))
    }
}

pub async fn run_daemon_with_harnesses(
    socket: PathBuf,
    harnesses: HashMap<HarnessId, Arc<dyn Harness>>,
    shutdown: CancellationToken,
) -> Result<(), HostError> {
    #[cfg(unix)]
    {
        server::run(socket, harnesses, shutdown).await
    }
    #[cfg(not(unix))]
    {
        let _ = (socket, harnesses, shutdown);
        Err(HostError(
            "the agent host is only supported on Unix".to_owned(),
        ))
    }
}

fn apply_item_to_state(state: &mut JobState, item: &HostItem) {
    match item {
        HostItem::Event { event } => match event {
            AgentEvent::TextDelta { .. }
            | AgentEvent::ReasoningDelta { .. }
            | AgentEvent::Steered { .. }
            | AgentEvent::ToolCall { .. } => state.working = true,
            AgentEvent::Compacting { active } => {
                if *active {
                    state.working = true;
                }
                state.compacting = *active;
            }
            AgentEvent::Done { .. } => {
                state.working = false;
                state.compacting = false;
            }
            AgentEvent::Compacted { .. } => state.compacting = false,
            AgentEvent::TaskStarted {
                task_id,
                tool_use_id,
                kind,
                description,
            } => {
                if let Some(live) = state
                    .background_tasks
                    .iter_mut()
                    .find(|task| task.task_id == *task_id)
                {
                    if live.tool_use_id.is_none() {
                        live.tool_use_id = tool_use_id.clone();
                    }
                    if live.description.trim().is_empty() {
                        live.description = description.clone();
                    }
                }
                let started = BackgroundTaskState {
                    task_id: task_id.clone(),
                    tool_use_id: tool_use_id.clone(),
                    kind: *kind,
                    description: description.clone(),
                };
                if let Some(known) = state
                    .known_tasks
                    .iter_mut()
                    .find(|task| task.task_id == *task_id)
                {
                    *known = started;
                } else {
                    state.known_tasks.push(started);
                }
            }
            AgentEvent::TaskFinished { task_id, .. } => {
                state.known_tasks.retain(|task| task.task_id != *task_id);
                state
                    .background_tasks
                    .retain(|task| task.task_id != *task_id);
            }
            AgentEvent::BackgroundTasksChanged { tasks } => {
                let previous = std::mem::take(&mut state.background_tasks);
                state.background_tasks = tasks
                    .iter()
                    .map(|info| {
                        let known = state
                            .known_tasks
                            .iter()
                            .find(|task| task.task_id == info.task_id)
                            .or_else(|| previous.iter().find(|task| task.task_id == info.task_id));
                        BackgroundTaskState {
                            task_id: info.task_id.clone(),
                            tool_use_id: known.and_then(|task| task.tool_use_id.clone()),
                            kind: info.kind,
                            description: if info.description.trim().is_empty() {
                                known.map_or_else(String::new, |task| task.description.clone())
                            } else {
                                info.description.clone()
                            },
                        }
                    })
                    .collect();
            }
            _ => {}
        },
        HostItem::WorkingSet { working } => state.working = *working,
        HostItem::Error { .. } => {}
    }
}

#[cfg(unix)]
mod server {
    use super::*;
    use std::fs::OpenOptions;
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::io::AsRawFd;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::{UnixListener, UnixStream};

    pub fn run_blocking(socket: PathBuf) -> Result<(), HostError> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .map_err(|error| {
                HostError(format!("couldn't start the agent host runtime: {error}"))
            })?;
        let mut harnesses = HashMap::new();
        for id in [
            HarnessId::ClaudeCode,
            HarnessId::Codex,
            HarnessId::Opencode,
            HarnessId::Antigravity,
            HarnessId::MinimaxCode,
        ] {
            harnesses.insert(id, crate::harness_for(id));
        }
        runtime.block_on(run(socket, harnesses, CancellationToken::new()))
    }

    pub async fn run(
        socket: PathBuf,
        harnesses: HashMap<HarnessId, Arc<dyn Harness>>,
        shutdown: CancellationToken,
    ) -> Result<(), HostError> {
        let lock_path = socket.with_extension("lock");
        if let Some(parent) = socket.parent() {
            std::fs::create_dir_all(parent).map_err(|error| {
                HostError(format!(
                    "couldn't create the agent host directory {}: {error}",
                    parent.display()
                ))
            })?;
        }
        let mut lock_file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(&lock_path)
            .map_err(|error| {
                HostError(format!("couldn't open {}: {error}", lock_path.display()))
            })?;
        // SAFETY: flock operates on the open descriptor owned by lock_file.
        let locked = unsafe { libc::flock(lock_file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if locked != 0 {
            let error = std::io::Error::last_os_error();
            if error.kind() == std::io::ErrorKind::WouldBlock {
                return Ok(());
            }
            return Err(HostError(format!(
                "couldn't lock {}: {error}",
                lock_path.display()
            )));
        }
        {
            use std::io::Write as _;
            let _ = lock_file.set_len(0);
            let _ = write!(lock_file, "{}", std::process::id());
            let _ = lock_file.flush();
        }
        match std::fs::remove_file(&socket) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(HostError(format!(
                    "couldn't remove the old agent host socket: {error}"
                )));
            }
        }
        let listener = UnixListener::bind(&socket)
            .map_err(|error| HostError(format!("couldn't bind {}: {error}", socket.display())))?;
        std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o600)).map_err(
            |error| {
                HostError(format!(
                    "couldn't set permissions on {}: {error}",
                    socket.display()
                ))
            },
        )?;

        let (commands_tx, mut commands_rx) = mpsc::unbounded_channel::<DaemonCommand>();
        let accept = {
            let commands = commands_tx.clone();
            let shutdown = shutdown.clone();
            tokio::spawn(async move {
                loop {
                    tokio::select! {
                        _ = shutdown.cancelled() => break,
                        accepted = listener.accept() => match accepted {
                            Ok((stream, _)) => {
                                if commands.send(DaemonCommand::Connected { stream }).is_err() {
                                    break;
                                }
                            }
                            Err(error) => {
                                log::warn!("agent host accept failed: {error}");
                                tokio::time::sleep(CONNECT_RETRY).await;
                            }
                        }
                    }
                }
            })
        };

        let mut daemon = Daemon {
            clients: HashMap::new(),
            jobs: HashMap::new(),
            harnesses,
            next_client_id: 0,
            had_client: false,
        };
        let mut ticker = tokio::time::interval(QUESTION_POLL_INTERVAL);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut last_reap = tokio::time::Instant::now();
        loop {
            tokio::select! {
                _ = shutdown.cancelled() => break,
                command = commands_rx.recv() => {
                    let Some(command) = command else { break; };
                    daemon.handle_command(command, &commands_tx);
                }
                _ = ticker.tick() => {
                    daemon.check_questions();
                    if last_reap.elapsed() >= IDLE_CHECK_INTERVAL {
                        last_reap = tokio::time::Instant::now();
                        daemon.reap_idle(&commands_tx);
                    }
                }
            }
            if daemon.should_exit() {
                break;
            }
        }
        accept.abort();
        daemon.shutdown();
        let _ = std::fs::remove_file(&socket);
        drop(lock_file);
        Ok(())
    }

    enum DaemonCommand {
        Connected {
            stream: UnixStream,
        },
        Disconnected {
            client_id: u64,
        },
        Client {
            client_id: u64,
            message: ClientMessage,
        },
        JobEvent {
            chat_id: String,
            run_id: String,
            item: HostItem,
        },
        JobEnded {
            chat_id: String,
            run_id: String,
        },
        Question {
            chat_id: String,
            run_id: String,
            request_id: String,
            questions: Vec<UserInputQuestion>,
            answer_tx: oneshot::Sender<Vec<UserInputAnswer>>,
        },
        ForceRemove {
            chat_id: String,
            run_id: String,
        },
    }

    struct ClientRuntime {
        out: mpsc::UnboundedSender<ServerMessage>,
    }

    struct PendingQuestion {
        questions: Vec<UserInputQuestion>,
        answer_tx: oneshot::Sender<Vec<UserInputAnswer>>,
    }

    struct Job {
        chat_id: String,
        run_id: String,
        state: JobState,
        live_state: JobState,
        base_seq: u64,
        last_seq: u64,
        log: VecDeque<JobEvent>,
        ended: bool,
        closing: bool,
        subscribers: HashSet<u64>,
        steering: Option<mpsc::Sender<Steer>>,
        interrupt: CancellationToken,
        permission: watch::Sender<PermissionMode>,
        stop_task: Option<mpsc::UnboundedSender<String>>,
        pending_stops: Vec<(u64, u64, oneshot::Receiver<()>)>,
        questions: HashMap<String, PendingQuestion>,
        last_activity: tokio::time::Instant,
    }

    impl Job {
        fn shutdown(mut self) {
            self.closing = true;
            self.steering = None;
            self.stop_task = None;
            self.questions.clear();
            self.interrupt.cancel();
        }
    }

    struct Daemon {
        clients: HashMap<u64, ClientRuntime>,
        jobs: HashMap<String, Job>,
        harnesses: HashMap<HarnessId, Arc<dyn Harness>>,
        next_client_id: u64,
        had_client: bool,
    }

    impl Daemon {
        fn should_exit(&self) -> bool {
            self.had_client && self.clients.is_empty() && self.jobs.is_empty()
        }

        fn shutdown(&mut self) {
            for (_, job) in self.jobs.drain() {
                job.shutdown();
            }
            for harness in self.harnesses.values() {
                harness.app_quitting();
            }
        }

        fn send_to(&self, client_id: u64, message: ServerMessage) {
            if let Some(client) = self.clients.get(&client_id) {
                if client.out.send(message).is_err() {
                    log::debug!("agent host client {client_id} is gone");
                }
            }
        }

        fn handle_command(
            &mut self,
            command: DaemonCommand,
            commands: &mpsc::UnboundedSender<DaemonCommand>,
        ) {
            match command {
                DaemonCommand::Connected { stream } => self.accept_client(stream, commands),
                DaemonCommand::Disconnected { client_id } => {
                    self.clients.remove(&client_id);
                    for job in self.jobs.values_mut() {
                        job.subscribers.remove(&client_id);
                    }
                }
                DaemonCommand::Client { client_id, message } => {
                    self.handle_client_message(client_id, message, commands);
                }
                DaemonCommand::JobEvent {
                    chat_id,
                    run_id,
                    item,
                } => {
                    let matches = self
                        .jobs
                        .get(&chat_id)
                        .is_some_and(|job| job.run_id == run_id);
                    if !matches {
                        return;
                    }
                    self.resolve_pending_stops(&chat_id);
                    self.append_item(&chat_id, Some(&run_id), item);
                }
                DaemonCommand::JobEnded { chat_id, run_id } => {
                    self.handle_job_ended(&chat_id, &run_id);
                }
                DaemonCommand::Question {
                    chat_id,
                    run_id,
                    request_id,
                    questions,
                    answer_tx,
                } => {
                    self.handle_question(&chat_id, &run_id, request_id, questions, answer_tx);
                }
                DaemonCommand::ForceRemove { chat_id, run_id } => {
                    let closing = self
                        .jobs
                        .get(&chat_id)
                        .is_some_and(|job| job.run_id == run_id && job.closing);
                    if closing {
                        if let Some(job) = self.jobs.remove(&chat_id) {
                            job.shutdown();
                        }
                    }
                }
            }
        }

        fn accept_client(
            &mut self,
            stream: UnixStream,
            commands: &mpsc::UnboundedSender<DaemonCommand>,
        ) {
            let (read, write) = stream.into_split();
            self.next_client_id += 1;
            let client_id = self.next_client_id;
            let (out, out_rx) = mpsc::unbounded_channel::<ServerMessage>();
            self.clients.insert(client_id, ClientRuntime { out });
            self.had_client = true;
            tokio::spawn(async move {
                let mut write = write;
                let mut out_rx = out_rx;
                while let Some(message) = out_rx.recv().await {
                    let Ok(mut line) = serde_json::to_string(&message) else {
                        continue;
                    };
                    line.push('\n');
                    if write.write_all(line.as_bytes()).await.is_err() {
                        break;
                    }
                    if write.flush().await.is_err() {
                        break;
                    }
                }
                let _ = write.shutdown().await;
            });
            let commands = commands.clone();
            tokio::spawn(async move {
                let mut lines = BufReader::new(read).lines();
                loop {
                    match lines.next_line().await {
                        Ok(Some(line)) => {
                            if line.trim().is_empty() {
                                continue;
                            }
                            match serde_json::from_str::<ClientMessage>(&line) {
                                Ok(message) => {
                                    if commands
                                        .send(DaemonCommand::Client { client_id, message })
                                        .is_err()
                                    {
                                        break;
                                    }
                                }
                                Err(error) => {
                                    log::warn!("agent host: invalid client message: {error}");
                                    break;
                                }
                            }
                        }
                        Ok(None) => break,
                        Err(error) => {
                            log::debug!("agent host: client read failed: {error}");
                            break;
                        }
                    }
                }
                let _ = commands.send(DaemonCommand::Disconnected { client_id });
            });
        }

        fn handle_client_message(
            &mut self,
            client_id: u64,
            message: ClientMessage,
            commands: &mpsc::UnboundedSender<DaemonCommand>,
        ) {
            match message {
                ClientMessage::Hello { .. } => {
                    self.send_to(
                        client_id,
                        ServerMessage::Hello {
                            version: PROTOCOL_VERSION,
                        },
                    );
                }
                ClientMessage::List { req } => {
                    let jobs = self
                        .jobs
                        .iter()
                        .filter(|(_, job)| !job.closing)
                        .map(|(chat_id, job)| JobInfo {
                            chat_id: chat_id.clone(),
                            run_id: job.run_id.clone(),
                        })
                        .collect();
                    self.send_to(client_id, ServerMessage::Listed { req, jobs });
                }
                ClientMessage::Start {
                    req,
                    chat_id,
                    harness,
                    request,
                } => {
                    let result = self.start_job(chat_id, harness, request, client_id, commands);
                    self.send_to(client_id, ServerMessage::Started { req, result });
                }
                ClientMessage::Attach {
                    req,
                    chat_id,
                    checkpoint,
                } => {
                    let result = self.attach_job(&chat_id, checkpoint, client_id);
                    self.send_to(client_id, ServerMessage::Attached { req, result });
                }
                ClientMessage::Steer { chat_id, message } => {
                    self.steer(&chat_id, message);
                }
                ClientMessage::StopTurn { req, chat_id } => {
                    self.stop_turn(client_id, req, &chat_id);
                }
                ClientMessage::Interrupt { chat_id } => {
                    if let Some(job) = self.jobs.get_mut(&chat_id) {
                        if !job.closing {
                            job.interrupt.cancel();
                            job.last_activity = tokio::time::Instant::now();
                        }
                    }
                }
                ClientMessage::Permission { chat_id, mode } => {
                    if let Some(job) = self.jobs.get_mut(&chat_id) {
                        if !job.closing && !job.ended {
                            job.permission.send_replace(mode);
                            job.last_activity = tokio::time::Instant::now();
                        }
                    }
                }
                ClientMessage::StopTask { chat_id, task_id } => {
                    if let Some(job) = self.jobs.get(&chat_id) {
                        if let Some(stop_task) = &job.stop_task {
                            let _ = stop_task.send(task_id);
                        }
                    }
                }
                ClientMessage::Answer {
                    chat_id,
                    request_id,
                    answers,
                } => {
                    if let Some(job) = self.jobs.get_mut(&chat_id) {
                        if let Some(pending) = job.questions.remove(&request_id) {
                            job.last_activity = tokio::time::Instant::now();
                            if pending.answer_tx.send(answers).is_err() {
                                log::debug!("the agent stopped waiting for an answer");
                            }
                        }
                    }
                }
                ClientMessage::Ack {
                    chat_id,
                    run_id,
                    seq,
                } => self.ack(&chat_id, &run_id, seq),
                ClientMessage::Close { chat_id } => {
                    self.close_job(&chat_id, false, commands);
                }
                ClientMessage::Cancel { chat_id } => {
                    self.close_job(&chat_id, true, commands);
                }
            }
        }

        fn start_job(
            &mut self,
            chat_id: String,
            harness_id: HarnessId,
            request: RunRequest,
            client_id: u64,
            commands: &mpsc::UnboundedSender<DaemonCommand>,
        ) -> Result<StartedRun, String> {
            let Some(harness) = self.harnesses.get(&harness_id).cloned() else {
                return Err(format!("no agent is available for {harness_id:?}"));
            };
            if let Some(old) = self.jobs.remove(&chat_id) {
                let subscribers = old.subscribers.clone();
                let run_id = old.run_id.clone();
                old.shutdown();
                self.broadcast_ended(&chat_id, &run_id, &subscribers);
            }
            let run_id = uuid::Uuid::new_v4().to_string();
            let (steering_tx, steering_rx) = mpsc::channel(32);
            let interrupt = CancellationToken::new();
            let (permission_tx, permission_rx) = watch::channel(request.permission);
            let (stop_task_tx, stop_task_rx) = mpsc::unbounded_channel();
            let question_commands = commands.clone();
            let question_chat = chat_id.clone();
            let question_run = run_id.clone();
            let request_input = Box::new(move |questions: Vec<UserInputQuestion>| {
                let request_id = uuid::Uuid::new_v4().to_string();
                let (answer_tx, answer_rx) = oneshot::channel();
                let _ = question_commands.send(DaemonCommand::Question {
                    chat_id: question_chat.clone(),
                    run_id: question_run.clone(),
                    request_id,
                    questions,
                    answer_tx,
                });
                answer_rx
            });
            let controls = RunControls {
                request_input,
                steering: steering_rx,
                interrupt: interrupt.clone(),
                permission: permission_rx,
                stop_task: stop_task_rx,
            };
            let initial_state = JobState {
                working: true,
                compacting: false,
                background_tasks: Vec::new(),
                known_tasks: Vec::new(),
            };
            let job = Job {
                chat_id: chat_id.clone(),
                run_id: run_id.clone(),
                state: initial_state.clone(),
                live_state: initial_state,
                base_seq: 0,
                last_seq: 0,
                log: VecDeque::new(),
                ended: false,
                closing: false,
                subscribers: HashSet::from([client_id]),
                steering: Some(steering_tx),
                interrupt,
                permission: permission_tx,
                stop_task: Some(stop_task_tx),
                pending_stops: Vec::new(),
                questions: HashMap::new(),
                last_activity: tokio::time::Instant::now(),
            };
            self.jobs.insert(chat_id.clone(), job);
            let commands = commands.clone();
            let task_run_id = run_id.clone();
            tokio::spawn(async move {
                let stream = match harness.run(request, controls).await {
                    Ok(stream) => stream,
                    Err(error) => {
                        let _ = commands.send(DaemonCommand::JobEvent {
                            chat_id: chat_id.clone(),
                            run_id: task_run_id.clone(),
                            item: HostItem::Error {
                                message: error.to_string(),
                            },
                        });
                        let _ = commands.send(DaemonCommand::JobEnded {
                            chat_id,
                            run_id: task_run_id,
                        });
                        return;
                    }
                };
                let mut stream = stream;
                while let Some(result) = stream.next().await {
                    let item = match result {
                        Ok(event) => HostItem::Event { event },
                        Err(error) => HostItem::Error {
                            message: error.to_string(),
                        },
                    };
                    if commands
                        .send(DaemonCommand::JobEvent {
                            chat_id: chat_id.clone(),
                            run_id: task_run_id.clone(),
                            item,
                        })
                        .is_err()
                    {
                        break;
                    }
                }
                let _ = commands.send(DaemonCommand::JobEnded {
                    chat_id,
                    run_id: task_run_id,
                });
            });
            Ok(StartedRun { run_id })
        }

        fn broadcast_ended(&self, chat_id: &str, run_id: &str, subscribers: &HashSet<u64>) {
            for client_id in subscribers {
                if let Some(client) = self.clients.get(client_id) {
                    let _ = client.out.send(ServerMessage::Ended {
                        chat_id: chat_id.to_owned(),
                        run_id: run_id.to_owned(),
                    });
                }
            }
        }

        fn attach_job(
            &mut self,
            chat_id: &str,
            checkpoint: Option<HostCheckpoint>,
            client_id: u64,
        ) -> Result<Option<AttachedJob>, String> {
            let Some(job) = self.jobs.get_mut(chat_id) else {
                return Ok(None);
            };
            if job.closing {
                return Ok(None);
            }
            let run_id = job.run_id.clone();
            let (start_seq, state) = match checkpoint {
                Some(checkpoint) if checkpoint.run_id == run_id => {
                    let target = checkpoint.seq.min(job.last_seq);
                    if target >= job.base_seq {
                        let mut state = job.state.clone();
                        for entry in &job.log {
                            if entry.seq > target {
                                break;
                            }
                            apply_item_to_state(&mut state, &entry.item);
                        }
                        (target, state)
                    } else {
                        (job.base_seq, job.state.clone())
                    }
                }
                _ => (job.base_seq, job.state.clone()),
            };
            let events: Vec<JobEvent> = job
                .log
                .iter()
                .filter(|entry| entry.seq > start_seq)
                .cloned()
                .collect();
            let pending_questions: Vec<PendingQuestionInfo> = job
                .questions
                .iter()
                .map(|(request_id, pending)| PendingQuestionInfo {
                    request_id: request_id.clone(),
                    questions: pending.questions.clone(),
                })
                .collect();
            job.subscribers.insert(client_id);
            Ok(Some(AttachedJob {
                run_id,
                state_seq: start_seq,
                state,
                last_seq: job.last_seq,
                ended: job.ended,
                events,
                pending_questions,
            }))
        }

        fn steer(&mut self, chat_id: &str, message: SteerMessage) {
            let sent = match self.jobs.get_mut(chat_id) {
                Some(job) if !job.closing && !job.ended => match job.steering.as_ref() {
                    Some(steering) => match steering.try_send(Steer::Message(message)) {
                        Ok(()) => true,
                        Err(error) => {
                            log::warn!("couldn't steer the agent host run: {error}");
                            false
                        }
                    },
                    None => false,
                },
                _ => false,
            };
            if sent {
                self.append_item(chat_id, None, HostItem::WorkingSet { working: true });
            }
        }

        fn append_item(&mut self, chat_id: &str, run_id: Option<&str>, item: HostItem) {
            let Daemon { jobs, clients, .. } = self;
            let Some(job) = jobs.get_mut(chat_id) else {
                return;
            };
            if run_id.is_some_and(|run_id| job.run_id != run_id) || job.closing {
                return;
            }
            job.last_seq += 1;
            let seq = job.last_seq;
            apply_item_to_state(&mut job.live_state, &item);
            job.last_activity = tokio::time::Instant::now();
            job.log.push_back(JobEvent {
                seq,
                item: item.clone(),
            });
            let message = ServerMessage::Event {
                chat_id: chat_id.to_owned(),
                run_id: job.run_id.clone(),
                seq,
                item,
            };
            for client_id in &job.subscribers {
                if let Some(client) = clients.get(client_id) {
                    let _ = client.out.send(message.clone());
                }
            }
        }

        fn resolve_pending_stops(&mut self, chat_id: &str) {
            let Daemon { jobs, clients, .. } = self;
            let Some(job) = jobs.get_mut(chat_id) else {
                return;
            };
            let pending = std::mem::take(&mut job.pending_stops);
            if pending.is_empty() {
                return;
            }
            for (client_id, req, mut ack_rx) in pending {
                match ack_rx.try_recv() {
                    Ok(()) => {
                        if let Some(client) = clients.get(&client_id) {
                            let _ = client.out.send(ServerMessage::StopTurned {
                                req,
                                acknowledged: true,
                            });
                        }
                    }
                    Err(oneshot::error::TryRecvError::Closed) => {
                        if let Some(client) = clients.get(&client_id) {
                            let _ = client.out.send(ServerMessage::StopTurned {
                                req,
                                acknowledged: false,
                            });
                        }
                    }
                    Err(oneshot::error::TryRecvError::Empty) => {
                        job.pending_stops.push((client_id, req, ack_rx));
                    }
                }
            }
        }

        fn stop_turn(&mut self, client_id: u64, req: u64, chat_id: &str) {
            let queued = match self.jobs.get_mut(chat_id) {
                Some(job) if !job.closing && !job.ended => {
                    let Some(steering) = job.steering.as_ref() else {
                        self.send_to(
                            client_id,
                            ServerMessage::StopTurned {
                                req,
                                acknowledged: false,
                            },
                        );
                        return;
                    };
                    let (ack_tx, ack_rx) = oneshot::channel();
                    match steering.try_send(Steer::StopTurn(ack_tx)) {
                        Ok(()) => Some(ack_rx),
                        Err(_) => None,
                    }
                }
                _ => None,
            };
            match queued {
                Some(ack_rx) => {
                    if let Some(job) = self.jobs.get_mut(chat_id) {
                        job.pending_stops.push((client_id, req, ack_rx));
                    }
                }
                None => self.send_to(
                    client_id,
                    ServerMessage::StopTurned {
                        req,
                        acknowledged: false,
                    },
                ),
            }
        }

        fn handle_question(
            &mut self,
            chat_id: &str,
            run_id: &str,
            request_id: String,
            questions: Vec<UserInputQuestion>,
            answer_tx: oneshot::Sender<Vec<UserInputAnswer>>,
        ) {
            let Daemon { jobs, clients, .. } = self;
            let Some(job) = jobs.get_mut(chat_id) else {
                return;
            };
            if job.run_id != run_id || job.closing || job.ended {
                return;
            }
            job.last_activity = tokio::time::Instant::now();
            job.questions.insert(
                request_id.clone(),
                PendingQuestion {
                    questions: questions.clone(),
                    answer_tx,
                },
            );
            let message = ServerMessage::Question {
                chat_id: chat_id.to_owned(),
                run_id: job.run_id.clone(),
                request_id,
                questions,
            };
            for client_id in &job.subscribers {
                if let Some(client) = clients.get(client_id) {
                    let _ = client.out.send(message.clone());
                }
            }
        }

        fn check_questions(&mut self) {
            let Daemon { jobs, clients, .. } = self;
            for job in jobs.values_mut() {
                if job.closing {
                    continue;
                }
                let withdrawn: Vec<String> = job
                    .questions
                    .iter()
                    .filter(|(_, pending)| pending.answer_tx.is_closed())
                    .map(|(request_id, _)| request_id.clone())
                    .collect();
                if withdrawn.is_empty() {
                    continue;
                }
                for request_id in withdrawn {
                    job.questions.remove(&request_id);
                    job.last_activity = tokio::time::Instant::now();
                    let message = ServerMessage::QuestionWithdrawn {
                        chat_id: job.chat_id.clone(),
                        run_id: job.run_id.clone(),
                        request_id,
                    };
                    for client_id in &job.subscribers {
                        if let Some(client) = clients.get(client_id) {
                            let _ = client.out.send(message.clone());
                        }
                    }
                }
            }
        }

        fn ack(&mut self, chat_id: &str, run_id: &str, seq: u64) {
            let remove = {
                let Some(job) = self.jobs.get_mut(chat_id) else {
                    return;
                };
                if job.run_id != run_id {
                    return;
                }
                let target = seq.min(job.last_seq);
                while let Some(front) = job.log.front() {
                    if front.seq > target {
                        break;
                    }
                    let Some(entry) = job.log.pop_front() else {
                        break;
                    };
                    apply_item_to_state(&mut job.state, &entry.item);
                    job.base_seq = entry.seq;
                }
                job.ended && job.base_seq >= job.last_seq
            };
            if remove {
                self.jobs.remove(chat_id);
            }
        }

        fn handle_job_ended(&mut self, chat_id: &str, run_id: &str) {
            let matches = self
                .jobs
                .get(chat_id)
                .is_some_and(|job| job.run_id == run_id);
            if !matches {
                return;
            }
            self.resolve_pending_stops(chat_id);
            let closing = self.jobs.get(chat_id).is_some_and(|job| job.closing);
            if closing {
                self.jobs.remove(chat_id);
                return;
            }
            let (subscribers, remove) = {
                let Some(job) = self.jobs.get_mut(chat_id) else {
                    return;
                };
                job.ended = true;
                job.live_state.working = false;
                job.live_state.compacting = false;
                job.live_state.background_tasks.clear();
                job.live_state.known_tasks.clear();
                job.questions.clear();
                job.steering = None;
                job.stop_task = None;
                (job.subscribers.clone(), job.base_seq >= job.last_seq)
            };
            self.broadcast_ended(chat_id, run_id, &subscribers);
            if remove {
                self.jobs.remove(chat_id);
            }
        }

        fn close_job(
            &mut self,
            chat_id: &str,
            cancel: bool,
            commands: &mpsc::UnboundedSender<DaemonCommand>,
        ) {
            let Some(job) = self.jobs.get_mut(chat_id) else {
                return;
            };
            if job.closing {
                return;
            }
            job.closing = true;
            job.subscribers.clear();
            job.steering = None;
            job.stop_task = None;
            job.questions.clear();
            if cancel {
                job.interrupt.cancel();
            }
            let run_id = job.run_id.clone();
            let chat_id = chat_id.to_owned();
            let commands = commands.clone();
            tokio::spawn(async move {
                tokio::time::sleep(FORCE_CLOSE_GRACE).await;
                let _ = commands.send(DaemonCommand::ForceRemove { chat_id, run_id });
            });
        }

        fn reap_idle(&mut self, commands: &mpsc::UnboundedSender<DaemonCommand>) {
            let now = tokio::time::Instant::now();
            let idle: Vec<String> = self
                .jobs
                .values()
                .filter(|job| {
                    !job.closing
                        && job.subscribers.is_empty()
                        && job.questions.is_empty()
                        && !job.live_state.working
                        && now.duration_since(job.last_activity) >= IDLE_JOB_TIMEOUT
                })
                .map(|job| job.chat_id.clone())
                .collect();
            for chat_id in idle {
                self.close_job(&chat_id, false, commands);
            }
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::{
        AgentEvent, DoneStatus, HarnessError, Model, ReasoningLevel, RunRequest, SteeringMode,
    };
    use futures::stream::{self, BoxStream};
    use tempfile::tempdir;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    struct EchoHarness;

    #[async_trait::async_trait]
    impl Harness for EchoHarness {
        fn id(&self) -> HarnessId {
            HarnessId::ClaudeCode
        }
        fn display_name(&self) -> &str {
            "Echo"
        }
        fn supports_steering(&self) -> bool {
            true
        }
        fn steering_mode(&self) -> SteeringMode {
            SteeringMode::StepBoundary
        }
        fn reasoning_levels(&self) -> &[ReasoningLevel] {
            &[]
        }
        async fn models(&self) -> Result<Vec<Model>, HarnessError> {
            Ok(Vec::new())
        }
        async fn run(
            &self,
            request: RunRequest,
            mut controls: RunControls,
        ) -> Result<BoxStream<'static, Result<AgentEvent, HarnessError>>, HarnessError> {
            let (tx, rx) = mpsc::channel(64);
            tokio::spawn(async move {
                let mut question_answer = String::new();
                if request.prompt.contains("ask") {
                    let questions = vec![UserInputQuestion {
                        id: "q1".into(),
                        header: "Q".into(),
                        question: "Pick".into(),
                        options: vec!["A".into(), "B".into()],
                        multi_select: false,
                        prefill: None,
                        multiline: false,
                        accepts_typed_answer: false,
                    }];
                    let answer_rx = (controls.request_input)(questions);
                    if let Ok(answers) = answer_rx.await {
                        question_answer = answers
                            .iter()
                            .flat_map(|answer| answer.labels.clone())
                            .collect::<Vec<_>>()
                            .join(",");
                    }
                }
                let _ = tx
                    .send(Ok(AgentEvent::TextDelta {
                        text: format!("hello {}", request.prompt),
                    }))
                    .await;
                if !question_answer.is_empty() {
                    let _ = tx
                        .send(Ok(AgentEvent::TextDelta {
                            text: question_answer.clone(),
                        }))
                        .await;
                }
                let _ = tx
                    .send(Ok(AgentEvent::Done {
                        status: DoneStatus::Completed,
                        result: None,
                        error: None,
                        session_id: Some("session".into()),
                    }))
                    .await;
                while let Some(steer) = controls.steering.recv().await {
                    match steer {
                        Steer::Message(message) => {
                            let _ = tx
                                .send(Ok(AgentEvent::Steered {
                                    assistant_message_id: None,
                                    next_assistant_message_id: None,
                                }))
                                .await;
                            let _ = tx
                                .send(Ok(AgentEvent::TextDelta {
                                    text: format!("steer {}", message.prompt),
                                }))
                                .await;
                            let _ = tx
                                .send(Ok(AgentEvent::Done {
                                    status: DoneStatus::Completed,
                                    result: None,
                                    error: None,
                                    session_id: Some("session".into()),
                                }))
                                .await;
                        }
                        Steer::StopTurn(ack) => {
                            let _ = ack.send(());
                        }
                    }
                }
            });
            let stream = stream::unfold(rx, |mut rx| async move {
                rx.recv().await.map(|item| (item, rx))
            })
            .boxed();
            Ok(stream)
        }
    }

    fn request(prompt: &str) -> RunRequest {
        RunRequest {
            prompt: prompt.into(),
            model: None,
            reasoning: None,
            model_options: serde_json::Map::new(),
            cwd: "/tmp".into(),
            permission: PermissionMode::Auto,
            resume: None,
            fork: None,
            fork_before: None,
            attachments: Vec::new(),
            skills: Vec::new(),
            auto_compact_tokens: None,
            chrome: false,
            drop_prompt: None,
            ephemeral: true,
            instructions: None,
            extra_dirs: Vec::new(),
        }
    }

    async fn start_server(
        dir: &tempfile::TempDir,
    ) -> (
        PathBuf,
        CancellationToken,
        tokio::task::JoinHandle<Result<(), HostError>>,
    ) {
        let socket = dir.path().join("agent_host.sock");
        let shutdown = CancellationToken::new();
        let mut harnesses: HashMap<HarnessId, Arc<dyn Harness>> = HashMap::new();
        harnesses.insert(HarnessId::ClaudeCode, Arc::new(EchoHarness));
        let task = tokio::spawn(run_daemon_with_harnesses(
            socket.clone(),
            harnesses,
            shutdown.clone(),
        ));
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            if tokio::net::UnixStream::connect(&socket).await.is_ok() {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "the test agent host never listened"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        (socket, shutdown, task)
    }

    async fn next_notice(run: &mut HostRun) -> HostNotice {
        tokio::time::timeout(Duration::from_secs(5), run.notices.recv())
            .await
            .expect("a notice arrived")
            .expect("the notice channel stayed open")
    }

    #[tokio::test]
    async fn attach_replays_only_unacknowledged_events() {
        let dir = tempdir().expect("tempdir");
        let (socket, shutdown, server) = start_server(&dir).await;
        let client = HostClient::with_spawn(&socket, false);
        let mut run = client
            .start_run("chat-1", HarnessId::ClaudeCode, request("hi"))
            .await
            .expect("started");
        let first = next_notice(&mut run).await;
        let HostNotice::Event { seq: 1, .. } = first else {
            panic!("expected the first event, got {first:?}");
        };
        run.control.ack(&run.run_id, 1).expect("ack");
        let second = next_notice(&mut run).await;
        let HostNotice::Event { seq: 2, .. } = second else {
            panic!("expected the second event, got {second:?}");
        };

        let other = HostClient::with_spawn(&socket, false);
        let attachment = other
            .attach(
                "chat-1",
                Some(HostCheckpoint {
                    run_id: run.run_id.clone(),
                    seq: 1,
                }),
            )
            .await
            .expect("attach")
            .expect("job exists");
        assert_eq!(attachment.job.state_seq, 1);
        assert_eq!(attachment.job.events.len(), 1);
        assert_eq!(attachment.job.events[0].seq, 2);
        assert!(attachment.job.state.working);

        run.control.ack(&run.run_id, 2).expect("ack");
        tokio::time::sleep(Duration::from_millis(100)).await;
        let jobs = other.list_jobs().await.expect("list");
        assert_eq!(jobs.len(), 1);

        run.control.close().expect("close");
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            let jobs = other.list_jobs().await.expect("list");
            if jobs.is_empty() {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "the closed job never ended"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        shutdown.cancel();
        let _ = tokio::time::timeout(Duration::from_secs(5), server).await;
    }

    #[tokio::test]
    async fn questions_survive_reattach_and_answers_reach_the_agent() {
        let dir = tempdir().expect("tempdir");
        let (socket, shutdown, server) = start_server(&dir).await;
        let client = HostClient::with_spawn(&socket, false);
        let mut run = client
            .start_run("chat-2", HarnessId::ClaudeCode, request("ask"))
            .await
            .expect("started");
        let notice = next_notice(&mut run).await;
        let HostNotice::Question {
            request_id,
            questions,
            ..
        } = notice
        else {
            panic!("expected a question, got {notice:?}");
        };
        assert_eq!(questions.len(), 1);

        let other = HostClient::with_spawn(&socket, false);
        let attachment = other
            .attach(
                "chat-2",
                Some(HostCheckpoint {
                    run_id: run.run_id.clone(),
                    seq: 0,
                }),
            )
            .await
            .expect("attach")
            .expect("job exists");
        assert_eq!(attachment.job.pending_questions.len(), 1);
        assert_eq!(attachment.job.pending_questions[0].request_id, request_id);

        run.control
            .answer(
                &request_id,
                vec![UserInputAnswer {
                    question_id: "q1".into(),
                    labels: vec!["B".into()],
                }],
            )
            .expect("answer");
        let mut saw_answer = false;
        loop {
            let notice = next_notice(&mut run).await;
            match notice {
                HostNotice::Event {
                    item:
                        HostItem::Event {
                            event: AgentEvent::TextDelta { text },
                        },
                    ..
                } if text == "B" => {
                    saw_answer = true;
                }
                HostNotice::Event {
                    item:
                        HostItem::Event {
                            event: AgentEvent::Done { .. },
                        },
                    ..
                } if saw_answer => break,
                _ => {}
            }
        }
        run.control.close().expect("close");
        shutdown.cancel();
        let _ = tokio::time::timeout(Duration::from_secs(5), server).await;
    }

    #[tokio::test]
    async fn an_incompatible_protocol_version_is_reported() {
        let dir = tempdir().expect("tempdir");
        let socket = dir.path().join("mismatch.sock");
        let listener = tokio::net::UnixListener::bind(&socket).expect("bind");
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.expect("accept");
            let (read, mut write) = stream.into_split();
            let mut lines = BufReader::new(read).lines();
            let _ = lines.next_line().await;
            write
                .write_all(b"{\"type\":\"hello\",\"version\":99}\n")
                .await
                .expect("write");
            tokio::time::sleep(Duration::from_millis(200)).await;
        });
        let client = HostClient::with_spawn(&socket, false);
        let error = match client.list_jobs().await {
            Ok(_) => panic!("the handshake should fail"),
            Err(error) => error,
        };
        assert!(error.to_string().contains("protocol 99"));
        let _ = server.await;
    }
}
