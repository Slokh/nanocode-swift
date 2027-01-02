use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

use nanocode_mcp_tools::McpLogin;
use nanocode_sync::{Atom, Slot};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::{OnceCell, oneshot};

use crate::{
    command::{self, Command},
    hand::Hands,
    payments::Payments,
    runner::Runners,
    session::{Sessions, Storage},
    shell::Shell,
};

#[uniffi::export(with_foreign)]
pub trait BridgeOutlet: Send + Sync {
    fn receive(&self, message: Vec<u8>);
}

#[derive(Clone)]
struct Outlet(Arc<dyn BridgeOutlet>);

impl Outlet {
    fn send(&self, bytes: &[u8]) {
        self.0.receive(bytes.to_vec());
    }
}

type Pending = oneshot::Sender<Result<Value, String>>;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Start {
    pub data_dir: PathBuf,
    pub shell: PathBuf,
}

pub struct Host {
    outlet: Outlet,
    calls: Atom<BTreeMap<u64, Arc<Slot<Pending>>>>,
    next: AtomicU64,
    pub data_dir: PathBuf,
    pub storage: OnceCell<Arc<Storage>>,
    pub sessions: Sessions,
    pub hands: Hands,
    pub runners: Runners,
    pub payments: Payments,
    pub rules: nanocode_app_host::approvals::Rules,
    pub logins: Atom<BTreeMap<String, Arc<Slot<McpLogin>>>>,
    pub shell: Arc<Shell>,
}

struct Forget<'a>(&'a Host, u64);

impl Drop for Forget<'_> {
    fn drop(&mut self) {
        let id = self.1;
        self.0.calls.update(|calls| {
            calls.remove(&id);
        });
    }
}

impl Host {
    pub fn emit(&self, message: &impl Serialize) {
        match serde_json::to_vec(message) {
            Ok(bytes) => self.outlet.send(&bytes),
            Err(error) => {
                let fallback =
                    json!({"log": format!("could not encode a message for the host: {error}")});
                if let Ok(bytes) = serde_json::to_vec(&fallback) {
                    self.outlet.send(&bytes);
                }
            }
        }
    }

    pub async fn call(&self, kind: &str, body: Value) -> Result<Value, String> {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let (sender, receiver) = oneshot::channel();
        let slot = Arc::new(Slot::new(Some(sender)));
        self.calls.update(|calls| {
            calls.insert(id, Arc::clone(&slot));
        });
        let _forget = Forget(self, id);
        self.emit(&json!({"call": {"id": id, "kind": kind, "body": body}}));
        receiver
            .await
            .map_err(|_| format!("the app did not answer its {kind} call"))?
    }

    pub fn resolve(&self, id: u64, result: Result<Value, String>) -> bool {
        let Some(slot) = self.calls.read(|calls| calls.get(&id).cloned()) else {
            return false;
        };
        slot.take()
            .is_some_and(|sender| sender.send(result).is_ok())
    }

    pub async fn storage(&self) -> Result<Arc<Storage>, String> {
        self.storage
            .get_or_try_init(|| async {
                tokio::fs::create_dir_all(&self.data_dir)
                    .await
                    .map_err(|error| format!("create {}: {error}", self.data_dir.display()))?;
                Storage::open(&self.data_dir).await.map(Arc::new)
            })
            .await
            .cloned()
    }
}

pub struct Handle {
    host: Arc<Host>,
    runtime: tokio::runtime::Runtime,
}

#[derive(Deserialize)]
struct Envelope {
    #[serde(default)]
    id: Option<u64>,
    command: Command,
}

#[derive(Serialize)]
struct Reply<'a> {
    reply: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    ok: Option<&'a Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<&'a str>,
}

struct Platform {
    fallback: std::sync::OnceLock<tokio::runtime::Runtime>,
}

impl Platform {
    fn runtime(&self) -> tokio::runtime::Handle {
        tokio::runtime::Handle::try_current().unwrap_or_else(|_| {
            self.fallback
                .get_or_init(|| {
                    tokio::runtime::Builder::new_multi_thread()
                        .worker_threads(2)
                        .enable_all()
                        .thread_name("nanocode-platform")
                        .build()
                        .expect("the platform runtime starts")
                })
                .handle()
                .clone()
        })
    }
}

impl nanocode::platform::Host for Platform {
    fn now(&self) -> std::time::Instant {
        std::time::Instant::now()
    }

    fn system_time(&self) -> std::time::SystemTime {
        std::time::SystemTime::now()
    }

    fn sleep(&self, duration: std::time::Duration) -> nanocode::platform::HostFuture {
        let runtime = self.runtime();
        let _entered = runtime.enter();
        Box::pin(tokio::time::sleep(duration))
    }

    fn fill_random(&self, bytes: &mut [u8]) -> std::io::Result<()> {
        rand::RngCore::fill_bytes(&mut rand::rng(), bytes);
        Ok(())
    }

    fn spawn(&self, future: nanocode::platform::HostFuture) {
        drop(self.runtime().spawn(future));
    }
}

static PLATFORM: Platform = Platform {
    fallback: std::sync::OnceLock::new(),
};

#[cfg(target_os = "macos")]
#[used]
#[unsafe(link_section = "__DATA,__mod_init_func")]
static SERVE_PSH: extern "C" fn() = serve_psh;

#[cfg(target_os = "macos")]
extern "C" fn serve_psh() {
    if let Some(code) = nanocode_psh::serve_if_requested(psh::run) {
        let status = (0..=u8::MAX)
            .find(|status| std::process::ExitCode::from(*status) == code)
            .unwrap_or(1);
        std::process::exit(status.into());
    }
}

#[cfg(target_os = "macos")]
fn choose_psh() -> Result<(), String> {
    std::hint::black_box(SERVE_PSH);
    let shell = nanocode_psh::shell().map_err(|error| format!("psh: {error}"))?;
    if let Err(psh) = nanocode_home::shell::choose(shell) {
        return match nanocode_home::shell::chosen() {
            Some(chosen) if chosen != psh => Err(format!(
                "this process chose {} as its shell instead of psh",
                chosen.path().display()
            )),
            _ => Ok(()),
        };
    }
    let _ = nanocode_psh_embedded::embed();
    Ok(())
}

#[cfg(not(target_os = "macos"))]
const fn choose_psh() -> Result<(), String> {
    Ok(())
}

pub(crate) fn prepare() -> Result<(), String> {
    choose_psh()?;
    nanocode::codex::transport::install_default_rustls_crypto_provider();
    if nanocode::platform::host().is_none() {
        let _ = nanocode::platform::install(&PLATFORM);
    }
    Ok(())
}

fn start(start: Start, outlet: Outlet) -> Result<Handle, String> {
    prepare()?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_name("nanocode")
        .build()
        .map_err(|error| error.to_string())?;
    let payments = Payments::new(start.data_dir.join("payments"));
    let host = Arc::new(Host {
        outlet,
        calls: Atom::default(),
        next: AtomicU64::new(1),
        shell: Arc::new(Shell::new(
            start.data_dir.join("workspace"),
            start.data_dir.join("shell"),
            start.shell,
        )),
        data_dir: start.data_dir,
        storage: OnceCell::new(),
        sessions: Sessions::default(),
        hands: Hands::default(),
        runners: Runners::default(),
        payments,
        rules: Arc::default(),
        logins: Atom::default(),
    });
    host.payments.attach(&host);
    Ok(Handle { host, runtime })
}

fn receive(host: &Arc<Host>, runtime: &tokio::runtime::Handle, bytes: &[u8]) {
    let host = Arc::clone(host);
    let envelope = match serde_json::from_slice::<Envelope>(bytes) {
        Ok(envelope) => envelope,
        Err(error) => {
            let id = serde_json::from_slice::<Value>(bytes)
                .ok()
                .and_then(|value| value.get("id").and_then(Value::as_u64));
            match id {
                Some(id) => host.emit(&Reply {
                    reply: id,
                    ok: None,
                    error: Some(&format!("command: {error}")),
                }),
                None => host.emit(&json!({"log": format!("unreadable command: {error}")})),
            }
            return;
        }
    };
    runtime.spawn(async move {
        let result = command::execute(&host, envelope.command).await;
        if let Some(id) = envelope.id {
            match &result {
                Ok(value) => host.emit(&Reply {
                    reply: id,
                    ok: Some(value),
                    error: None,
                }),
                Err(error) => host.emit(&Reply {
                    reply: id,
                    ok: None,
                    error: Some(error),
                }),
            }
        }
    });
}

#[derive(uniffi::Object)]
pub struct Bridge {
    host: Arc<Host>,
    runtime: tokio::runtime::Handle,
    handle: Slot<Handle>,
}

#[uniffi::export]
pub fn start_bridge(
    start: Vec<u8>,
    outlet: Arc<dyn BridgeOutlet>,
) -> Result<Arc<Bridge>, crate::app::AppHostError> {
    let started = serde_json::from_slice::<Start>(&start)
        .map_err(|error| format!("start configuration: {error}"))
        .and_then(|config| self::start(config, Outlet(outlet)))?;
    Ok(Arc::new(Bridge {
        host: Arc::clone(&started.host),
        runtime: started.runtime.handle().clone(),
        handle: Slot::new(Some(started)),
    }))
}

#[uniffi::export]
impl Bridge {
    pub fn send(&self, message: Vec<u8>) {
        if !self.handle.is_empty() {
            receive(&self.host, &self.runtime, &message);
        }
    }

    pub fn stop(&self) {
        if let Some(handle) = self.handle.take() {
            stop(handle);
        }
    }
}

impl Drop for Bridge {
    fn drop(&mut self) {
        if let Some(handle) = self.handle.take() {
            stop(handle);
        }
    }
}

fn stop(handle: Handle) {
    let host = Arc::clone(&handle.host);
    handle.runtime.block_on(async move {
        host.hands.stop_all().await;
        host.runners.stop_all().await;
        host.sessions.close_all().await;
    });
    handle.host.shell.stop();
    handle
        .runtime
        .shutdown_timeout(std::time::Duration::from_secs(2));
}
