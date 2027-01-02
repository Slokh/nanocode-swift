use std::sync::Arc;

use serde::Deserialize;
use serde_json::Value;

use nanocode_app_host::settings::McpServerConfig;

use nanocode_app_host::session::text;

use crate::{bridge::Host, hand, mcp, runner, wallet};

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Command {
    Models {},
    McpSignIn(McpServerConfig),
    McpSignInWait {
        server: String,
    },
    PlanSignIn {
        provider: nanocode_app_host::settings::Provider,
        #[serde(default)]
        redirect_uri: Option<String>,
    },
    PlanSignInComplete {
        code: String,
    },
    PlanStatus {
        provider: nanocode_app_host::settings::Provider,
    },
    PlanSignOut {
        provider: nanocode_app_host::settings::Provider,
    },
    HandStart(Box<hand::Start>),
    HandStop {
        id: String,
    },
    HandStatus {},
    RunnerStart(Box<runner::Start>),
    RunnerStop {
        id: String,
    },
    RunnerStatus {},
    ShellRun {
        script: String,
        #[serde(default)]
        cwd: Option<std::path::PathBuf>,
        #[serde(default)]
        stdin: Option<String>,
        #[serde(default)]
        timeout_ms: Option<u64>,
    },
    WalletConnect(wallet::Meta),
    WalletUse(Value),
    WalletForget {},
    Payments {},
    FundingUrl {
        account: String,
    },
}

pub async fn execute(host: &Arc<Host>, command: Command) -> Result<Value, String> {
    match command {
        Command::Models {} => Ok(crate::catalog::models()),
        Command::McpSignIn(server) => mcp::sign_in(host, server).await,
        Command::McpSignInWait { server } => mcp::finish(host, &server).await,
        Command::PlanSignIn {
            provider,
            redirect_uri,
        } => crate::plans::sign_in(host, provider, redirect_uri).await,
        Command::PlanSignInComplete { code } => crate::plans::complete(host, &code).await,
        Command::PlanStatus { provider } => crate::plans::status(host, provider).await,
        Command::PlanSignOut { provider } => crate::plans::sign_out(host, provider).await,
        Command::HandStart(start) => hand::start(host, *start).await,
        Command::HandStop { id } => Ok(hand::stop(host, &id)),
        Command::HandStatus {} => Ok(hand::status(host)),
        Command::RunnerStart(start) => runner::start(host, *start).await,
        Command::RunnerStop { id } => runner::stop(host, &id).await,
        Command::RunnerStatus {} => Ok(runner::statuses(host)),
        Command::ShellRun {
            script,
            cwd,
            stdin,
            timeout_ms,
        } => {
            let ran = host
                .shell
                .run(&script, cwd.as_deref(), stdin.as_deref(), timeout_ms)
                .await?;
            serde_json::to_value(ran).map_err(text)
        }
        Command::WalletConnect(meta) => wallet::connect(host, meta).await,
        Command::WalletUse(record) => wallet::install(&host.payments, &record),
        Command::WalletForget {} => {
            host.payments.forget();
            Ok(host.payments.status())
        }
        Command::Payments {} => Ok(host.payments.status()),
        Command::FundingUrl { account } => {
            let account = account.parse().map_err(|error| format!("account: {error}"))?;
            Ok(Value::String(nanocode_app_payments::deposit_url(
                account,
                host.payments.network().chain_id(),
                None,
            )))
        }
    }
}
