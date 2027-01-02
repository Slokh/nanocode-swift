use std::{collections::BTreeMap, path::PathBuf, sync::Arc};

use nanocode_mcp_tools::McpLogin;
use nanocode_sync::{Atom, Slot};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use nanocode_app_host::host::AppCore;

use crate::{
    hand::Hands,
    payments::{Channels, Network, Payments},
    runner::Runners,
    shell::Shell,
};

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

impl From<String> for AppHostError {
    fn from(message: String) -> Self {
        Self::Failed { message }
    }
}

#[uniffi::export(with_foreign)]
pub trait BridgeOutlet: Send + Sync {
    fn receive(&self, message: Vec<u8>);
}

#[derive(Clone)]
pub struct Outlet(Arc<dyn BridgeOutlet>);

impl Outlet {
    pub fn send(&self, bytes: Vec<u8>) {
        self.0.receive(bytes);
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Start {
    pub data_dir: PathBuf,
}

pub struct Host {
    me: std::sync::Weak<Host>,
    pub outlet: Outlet,
    pub data_dir: PathBuf,
    pub core: Arc<AppCore>,
    pub hands: Hands,
    pub runners: Runners,
    pub payments: Payments,
    pub logins: Atom<BTreeMap<String, Arc<Slot<McpLogin>>>>,
    pub shell: Arc<Shell>,
}

impl Host {
    pub fn me(&self) -> Result<Arc<Self>, String> {
        self.me
            .upgrade()
            .ok_or_else(|| "the app stopped".to_owned())
    }

    pub fn emit(&self, message: &impl Serialize) {
        self.core.emit(message);
    }

    pub async fn call(&self, kind: &str, body: Value) -> Result<Value, String> {
        self.core.call(kind, body).await
    }
}

pub struct Handle {
    host: Arc<Host>,
    runtime: tokio::runtime::Runtime,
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
    let payments = Payments::new(
        Network::Mainnet,
        Channels::File(start.data_dir.join("payments").join("channels.db")),
    );
    let host = Arc::new_cyclic(|host: &std::sync::Weak<Host>| Host {
        me: host.clone(),
        core: AppCore::new(
            host.clone() as std::sync::Weak<dyn nanocode_app_host::host::Host>,
            start.data_dir.clone(),
            vec![
                Arc::new(nanocode_app_host::claude::Claude::new()),
                Arc::new(nanocode_app_codex::Codex::new(
                    host.clone() as std::sync::Weak<dyn nanocode_app_codex::ChatGptPlan>
                )),
                Arc::new(nanocode_app_pi::Pi),
                Arc::new(nanocode_app_antigravity::Antigravity),
            ],
        ),
        outlet,
        shell: Arc::new(Shell::new(
            start.data_dir.join("workspace"),
            start.data_dir.join("shell"),
        )),
        data_dir: start.data_dir,
        hands: Hands::default(),
        runners: Runners::default(),
        payments,
        logins: Atom::default(),
    });
    let weak = Arc::downgrade(&host);
    host.payments.on_change(move |message| {
        if let Some(host) = weak.upgrade() {
            host.emit(&message);
        }
    });
    Ok(Handle { host, runtime })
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
) -> Result<Arc<Bridge>, AppHostError> {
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
            let _entered = self.runtime.enter();
            self.host.core.receive(&message);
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
        host.core.stop().await;
    });
    handle.host.shell.stop();
    handle
        .runtime
        .shutdown_timeout(std::time::Duration::from_secs(2));
}
