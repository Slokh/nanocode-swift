use std::{path::Path, sync::Arc};

use nanocode::{Tool, claude::ClaudeAuthProvider, codex::OpenAiAuth, http::Sender};
use nanocode_app_host::{
    approvals::BoxFuture,
    host::ModelSender,
    layers::SharedLayer,
    providers::{Accounts, Service},
    session::{SharedSql, text},
    settings::{HostShell, McpServerConfig},
};
use nanocode_process_contracts::FileHost;
use serde_json::Value;

use crate::{bridge::Host, sqlite::SqliteSql};

impl Accounts for Host {
    fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    fn model(&self) -> Arc<dyn Sender> {
        Arc::new(ModelSender(Arc::downgrade(&self.core)))
    }

    fn paid(&self, service: Service, url: &str) -> Result<SharedLayer, String> {
        let layer = self.payments.layer(service, url)?;
        Ok(SharedLayer(Arc::new(layer)))
    }

    fn claude_plan(&self) -> Result<Arc<dyn ClaudeAuthProvider>, String> {
        crate::plans::claude_provider(&self.me()?)
    }
}

impl nanocode_app_codex::ChatGptPlan for Host {
    fn chatgpt_plan(&self) -> BoxFuture<'_, Result<OpenAiAuth, String>> {
        Box::pin(async move { crate::plans::chatgpt_auth(&self.me()?).await })
    }
}

impl nanocode_app_host::host::Host for Host {
    fn send(&self, message: Vec<u8>) {
        self.outlet.send(message);
    }

    fn platform(&self, command: Value) -> BoxFuture<'_, Result<Value, String>> {
        Box::pin(async move {
            let command =
                serde_json::from_value(command).map_err(|error| format!("command: {error}"))?;
            crate::command::execute(&self.me()?, command).await
        })
    }

    fn files(&self) -> Arc<dyn FileHost> {
        Arc::new(crate::files::NativeFiles)
    }

    fn shell(&self) -> Arc<dyn HostShell> {
        Arc::new(crate::shell::Simulated(Arc::clone(&self.shell)))
    }

    fn today(&self) -> fn() -> String {
        crate::files::today
    }

    fn create_dir<'a>(&'a self, path: &'a Path) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            tokio::fs::create_dir_all(path)
                .await
                .map_err(|error| format!("create {}: {error}", path.display()))
        })
    }

    fn sql(&self) -> BoxFuture<'_, Result<Arc<dyn SharedSql>, String>> {
        Box::pin(async move {
            let sql = SqliteSql::open_async(self.data_dir.join("nanocode.sqlite"))
                .await
                .map_err(text)?;
            Ok(Arc::new(sql) as Arc<dyn SharedSql>)
        })
    }

    fn mcp_tools(
        &self,
        mut servers: Vec<McpServerConfig>,
        paid: bool,
    ) -> BoxFuture<'_, Result<Vec<Arc<dyn Tool>>, String>> {
        Box::pin(async move {
            if paid {
                servers.extend(crate::payments::Payments::paid_servers());
            }
            let me = self.me()?;
            self.payments
                .mcp_tools(&servers, crate::mcp::Credentials::of(&me))
                .await
        })
    }
}
