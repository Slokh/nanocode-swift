use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use nanocode::{
    FunctionHandler, FunctionTool, Nanocode, Tool, Tools,
    backend::{Prompt, ToolCollection as _},
    durability::SessionRecord,
    pi::{AnthropicEndpoint, PiBuilder as _, PiHarness},
    session_host::{Driven, InboxHost, LoggedEvent, SessionLog, Submission, Submitted, TurnInbox},
    tool_contract::ToolContext,
};
use nanocode_code_mode::embedded::HostFuture;
use nanocode_http::layer::{BoxFuture, Error as HttpError, Request, Response, Sender};
use serde_json::Value;
use tokio::sync::Notify;

use nanocode_sync::Slot;

use nanocode_app_host::session::{Shared, Storage, described, text};

#[derive(Debug, uniffi::Error)]
pub enum AppHostError {
    Failed { message: String },
}

impl std::fmt::Display for AppHostError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Failed { message } => formatter.write_str(message),
        }
    }
}

impl std::error::Error for AppHostError {}

impl From<uniffi::UnexpectedUniFFICallbackError> for AppHostError {
    fn from(error: uniffi::UnexpectedUniFFICallbackError) -> Self {
        Self::Failed {
            message: error.reason,
        }
    }
}

impl From<String> for AppHostError {
    fn from(message: String) -> Self {
        Self::Failed { message }
    }
}

#[derive(Clone, uniffi::Record)]
pub struct AppTool {
    pub name: String,
    pub description: String,
    pub parameters_json: String,
    pub needs_approval: bool,
}

#[derive(uniffi::Record)]
pub struct AppSettings {
    pub data_dir: String,
    pub session_id: String,
    pub model: String,
    pub instructions: Option<String>,
    pub tools: Vec<AppTool>,
}

#[derive(uniffi::Record)]
pub struct ModelRequest {
    pub method: String,
    pub url: String,
    pub headers: HashMap<String, String>,
    pub body: String,
}

#[derive(uniffi::Record)]
pub struct ModelResponse {
    pub status: u16,
    pub headers: HashMap<String, String>,
    pub body: String,
}

#[derive(uniffi::Record)]
pub struct ApprovalRequest {
    pub session_id: String,
    pub call_id: String,
    pub tool: String,
    pub arguments_json: String,
}

#[derive(uniffi::Enum)]
pub enum ApprovalAnswer {
    Allow,
    Deny { feedback: Option<String> },
}

#[derive(uniffi::Record)]
pub struct ToolCall {
    pub session_id: String,
    pub call_id: String,
    pub name: String,
    pub input_json: String,
}

#[derive(uniffi::Enum)]
pub enum SessionEvent {
    Logged {
        seq: u64,
        request_id: Option<String>,
        kind: String,
        json: String,
    },
    Live {
        seq: u64,
        request_id: Option<String>,
        kind: String,
        json: String,
    },
    TurnFinished {
        request_id: String,
        report_json: String,
    },
    Driving {
        busy: bool,
    },
    Failed {
        message: String,
    },
}

#[uniffi::export(with_foreign)]
#[async_trait::async_trait]
pub trait AppHost: Send + Sync {
    fn emit(&self, event: SessionEvent);
    async fn call_model(&self, request: ModelRequest) -> Result<ModelResponse, AppHostError>;
    async fn ask_approval(&self, request: ApprovalRequest) -> ApprovalAnswer;
    async fn run_tool(&self, call: ToolCall) -> Result<String, AppHostError>;
}

fn kind_of(event: &LoggedEvent) -> String {
    serde_json::from_str::<Value>(event.event.get())
        .ok()
        .and_then(|value| {
            let object = value.as_object()?;
            match object.get("type").and_then(Value::as_str) {
                Some(kind) => Some(kind.to_owned()),
                None => object.keys().next().cloned(),
            }
        })
        .unwrap_or_default()
}

fn emit_events(host: &dyn AppHost, live: bool, events: Vec<LoggedEvent>) {
    for event in events {
        let kind = kind_of(&event);
        let json = event.event.get().to_owned();
        host.emit(if live {
            SessionEvent::Live {
                seq: event.seq,
                request_id: event.request_id,
                kind,
                json,
            }
        } else {
            SessionEvent::Logged {
                seq: event.seq,
                request_id: event.request_id,
                kind,
                json,
            }
        });
    }
}

struct Inbox(Arc<dyn AppHost>);

impl InboxHost for Inbox {
    fn publish(&self, events: Vec<LoggedEvent>) -> HostFuture<'_, Result<(), String>> {
        emit_events(self.0.as_ref(), false, events);
        Box::pin(async { Ok(()) })
    }

    fn live_deltas(&self) -> bool {
        true
    }

    fn publish_live(&self, events: Vec<LoggedEvent>) -> HostFuture<'_, Result<(), String>> {
        emit_events(self.0.as_ref(), true, events);
        Box::pin(async { Ok(()) })
    }
}

struct Model(Arc<dyn AppHost>);

impl Sender for Model {
    fn send(&self, request: Request) -> BoxFuture<'_, Result<Response, HttpError>> {
        Box::pin(async move {
            let body = match request.body.as_bytes() {
                Some(bytes) => String::from_utf8(bytes.to_vec())
                    .map_err(|error| HttpError::new(format!("request body: {error}")))?,
                None => return Err(HttpError::new("the app takes only buffered request bodies")),
            };
            let headers = request
                .headers
                .iter()
                .filter_map(|(name, value)| {
                    Some((name.as_str().to_owned(), value.to_str().ok()?.to_owned()))
                })
                .collect();
            let answer = self
                .0
                .call_model(ModelRequest {
                    method: request.method.as_str().to_owned(),
                    url: request.url.to_string(),
                    headers,
                    body,
                })
                .await
                .map_err(|error| HttpError::new(error.to_string()))?;
            let status = nanocode_http::StatusCode::try_from(answer.status)
                .map_err(|_| HttpError::new(format!("model answer status {}", answer.status)))?;
            let mut map = nanocode_http::header::HeaderMap::new();
            for (name, value) in &answer.headers {
                let name = nanocode_http::header::HeaderName::from_bytes(name.as_bytes())
                    .map_err(|error| HttpError::new(error.to_string()))?;
                let value = nanocode_http::header::HeaderValue::from_str(value)
                    .map_err(|error| HttpError::new(error.to_string()))?;
                map.insert(name, value);
            }
            let chunk: Result<Vec<u8>, HttpError> = Ok(answer.body.into_bytes());
            Ok(Response::new(
                status,
                map,
                Box::pin(nanocode_sync::stream::iter([chunk])),
            ))
        })
    }
}

struct HostTools {
    host: Arc<dyn AppHost>,
    approval: HashMap<String, bool>,
}

impl FunctionHandler for HostTools {
    fn call<'a>(
        &'a self,
        name: &'a str,
        input: Value,
        context: ToolContext<'a>,
    ) -> HostFuture<'a, Result<Value, String>> {
        let session_id = context.session_id().to_owned();
        let call_id = context.call_id().to_owned();
        Box::pin(async move {
            let input_json = input.to_string();
            if self.approval.get(name).copied().unwrap_or(false) {
                let answer = self
                    .host
                    .ask_approval(ApprovalRequest {
                        session_id: session_id.clone(),
                        call_id: call_id.clone(),
                        tool: name.to_owned(),
                        arguments_json: input_json.clone(),
                    })
                    .await;
                match answer {
                    ApprovalAnswer::Allow => {}
                    ApprovalAnswer::Deny {
                        feedback: Some(feedback),
                    } if !feedback.trim().is_empty() => {
                        return Err(format!("The user denied this call: {feedback}"));
                    }
                    ApprovalAnswer::Deny { .. } => {
                        return Err("The user denied this call.".to_owned());
                    }
                }
            }
            let output = self
                .host
                .run_tool(ToolCall {
                    session_id,
                    call_id,
                    name: name.to_owned(),
                    input_json,
                })
                .await
                .map_err(|error| error.to_string())?;
            Ok(serde_json::from_str(&output).unwrap_or(Value::String(output)))
        })
    }
}

struct Live {
    id: String,
    inbox: TurnInbox<SessionLog<Shared>>,
    wake: Notify,
    closed: AtomicBool,
}

#[derive(uniffi::Object)]
pub struct AppSession {
    live: Arc<Live>,
    handle: tokio::runtime::Handle,
    runtime: Slot<tokio::runtime::Runtime>,
}

impl Drop for AppSession {
    fn drop(&mut self) {
        if let Some(runtime) = self.runtime.take() {
            runtime.shutdown_background();
        }
    }
}

const IDLE_POLL: Duration = Duration::from_millis(50);
const FIRST_RETRY: Duration = Duration::from_millis(500);
const LAST_RETRY: Duration = Duration::from_secs(30);

async fn drive(host: Arc<dyn AppHost>, live: Arc<Live>) {
    let mut retry = FIRST_RETRY;
    loop {
        if live.closed.load(Ordering::Acquire) {
            return;
        }
        host.emit(SessionEvent::Driving { busy: true });
        match live.inbox.drive(None).await {
            Ok(Driven::Idle) => {
                retry = FIRST_RETRY;
                host.emit(SessionEvent::Driving { busy: false });
                live.wake.notified().await;
            }
            Ok(Driven::Busy) => tokio::time::sleep(IDLE_POLL).await,
            Ok(Driven::Finished(record)) => {
                retry = FIRST_RETRY;
                let report_json = described(&record)
                    .map(|value| value.to_string())
                    .unwrap_or_else(|error| error);
                host.emit(SessionEvent::TurnFinished {
                    request_id: record.request_id.clone(),
                    report_json,
                });
            }
            Ok(Driven::Resumed(_)) => {}
            Ok(Driven::Waiting(_) | Driven::Interrupted(_)) => {
                let _ = tokio::time::timeout(retry, live.wake.notified()).await;
                retry = (retry * 2).min(LAST_RETRY);
            }
            Err(error) => {
                host.emit(SessionEvent::Failed {
                    message: error.to_string(),
                });
                let _ = tokio::time::timeout(retry, live.wake.notified()).await;
                retry = (retry * 2).min(LAST_RETRY);
            }
        }
    }
}

async fn open(settings: AppSettings, host: Arc<dyn AppHost>) -> Result<Arc<Live>, String> {
    let data_dir = PathBuf::from(&settings.data_dir);
    let workspace = data_dir.join("workspace");
    tokio::fs::create_dir_all(&workspace)
        .await
        .map_err(|error| format!("create {}: {error}", workspace.display()))?;
    let sql = crate::sqlite::SqliteSql::open_async(data_dir.join("nanocode.sqlite"))
        .await
        .map_err(text)?;
    let storage = Storage::open(Arc::new(sql)).await?;
    let handler = Arc::new(HostTools {
        host: Arc::clone(&host),
        approval: settings
            .tools
            .iter()
            .map(|tool| (tool.name.clone(), tool.needs_approval))
            .collect(),
    }) as Arc<dyn FunctionHandler>;
    let mut tools = Tools::builder().without_defaults().build().map_err(text)?;
    for tool in &settings.tools {
        let parameters: Value = serde_json::from_str(&tool.parameters_json)
            .map_err(|error| format!("tool {} parameters: {error}", tool.name))?;
        let function = FunctionTool::new(
            tool.name.clone(),
            tool.description.clone(),
            parameters,
            Arc::clone(&handler),
        );
        tools = tools
            .add_shared_tool(Arc::new(function) as Arc<dyn Tool>)
            .map_err(text)?;
    }
    let mut harness = PiHarness::new()
        .anthropic(AnthropicEndpoint {
            base_url: nanocode::pi::DEFAULT_ANTHROPIC_BASE_URL.to_owned(),
            api_key: None,
            subscription: false,
        })
        .sender(Arc::new(Model(Arc::clone(&host))))
        .headless(true)
        .tools(tools);
    if let Some(instructions) = &settings.instructions {
        harness = harness.instructions(instructions.clone());
    }
    let model = PiHarness::selection(&settings.model);
    let runtime = Nanocode::builder()
        .pi(harness)
        .without_subagents()
        .without_runners()
        .workspace(workspace)
        .durability(storage.store.clone())
        .build_async()
        .await
        .map_err(|error| format!("build runtime: {error}"))?;
    let record = SessionRecord::root(&settings.session_id, model, None);
    let log = storage.log(&settings.session_id).await?;
    let inbox_host = Arc::new(Inbox(Arc::clone(&host)));
    let (inbox, pump) = TurnInbox::open(
        (*runtime).clone(),
        &storage.store,
        record,
        log,
        inbox_host,
        Duration::from_millis(0),
    )
    .await
    .map_err(text)?;
    tokio::spawn(pump);
    let live = Arc::new(Live {
        id: settings.session_id,
        inbox,
        wake: Notify::new(),
        closed: AtomicBool::new(false),
    });
    let completions = Arc::clone(&live);
    tokio::spawn(async move { completions.inbox.deliver_completions().await });
    tokio::spawn(drive(host, Arc::clone(&live)));
    Ok(live)
}

#[uniffi::export]
pub async fn start_session(
    settings: AppSettings,
    host: Arc<dyn AppHost>,
) -> Result<Arc<AppSession>, AppHostError> {
    crate::bridge::prepare()?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_name("nanocode-app")
        .build()
        .map_err(|error| error.to_string())?;
    let live = runtime
        .spawn(open(settings, host))
        .await
        .map_err(|error| error.to_string())??;
    Ok(Arc::new(AppSession {
        live,
        handle: runtime.handle().clone(),
        runtime: Slot::new(Some(runtime)),
    }))
}

#[uniffi::export]
impl AppSession {
    pub fn session_id(&self) -> String {
        self.live.id.clone()
    }

    pub async fn send(&self, request_id: String, text: String) -> Result<String, AppHostError> {
        let live = Arc::clone(&self.live);
        if self.runtime.is_empty() {
            return Err(AppHostError::from("the session stopped".to_owned()));
        }
        self.handle
            .spawn(async move {
                let submission = Submission {
                    request_id,
                    prompt: Prompt::from(text),
                    hand: None,
                    metadata: serde_json::value::to_raw_value(&Value::Null)
                        .map_err(|error| error.to_string())?,
                };
                let status = match live
                    .inbox
                    .log()
                    .submit(&submission)
                    .await
                    .map_err(|error| error.to_string())?
                {
                    Submitted::Accepted { .. } => "accepted".to_owned(),
                    Submitted::Existing(_) => "existing".to_owned(),
                    Submitted::Conflict(_) => "conflict".to_owned(),
                    Submitted::TooLarge { bytes, limit } => format!("too large: {bytes} > {limit}"),
                };
                live.wake.notify_one();
                Ok::<_, String>(status)
            })
            .await
            .map_err(|error| error.to_string())?
            .map_err(AppHostError::from)
    }

    pub async fn stop(&self) {
        if self.live.closed.swap(true, Ordering::AcqRel) {
            return;
        }
        self.live.wake.notify_one();
        let live = Arc::clone(&self.live);
        let _ = self
            .handle
            .spawn(async move {
                let _ = live.inbox.shutdown().await;
            })
            .await;
        if let Some(runtime) = self.runtime.take() {
            runtime.shutdown_background();
        }
    }
}
