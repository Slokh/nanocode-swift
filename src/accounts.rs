use std::{
    path::{Path, PathBuf},
    sync::{Arc, Weak},
};

use nanocode::{claude::ClaudeAuthProvider, codex::OpenAiAuth, http::Sender};
use nanocode_app_host::{
    approvals::{ApprovalRequest, Approver, BoxFuture, Decision},
    layers::SharedLayer,
    providers::{Accounts, Service},
};
use serde_json::json;

use crate::{bridge::Host, session::text};

pub struct AppAccounts {
    host: Weak<Host>,
    data_dir: PathBuf,
}

impl AppAccounts {
    pub fn of(host: &Arc<Host>) -> Self {
        Self {
            host: Arc::downgrade(host),
            data_dir: host.data_dir.clone(),
        }
    }

    fn host(&self) -> Result<Arc<Host>, String> {
        self.host
            .upgrade()
            .ok_or_else(|| "the app stopped".to_owned())
    }
}

impl Accounts for AppAccounts {
    fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    fn model(&self) -> Arc<dyn Sender> {
        Arc::new(crate::model::HostSender(self.host.clone()))
    }

    fn paid(&self, service: Service, url: &str) -> Result<SharedLayer, String> {
        let layer = self.host()?.payments.layer(service, url)?;
        Ok(SharedLayer(Arc::new(layer)))
    }

    fn claude_plan(&self) -> Result<Arc<dyn ClaudeAuthProvider>, String> {
        crate::plans::claude_provider(&self.host()?)
    }

    fn chatgpt_plan(&self) -> BoxFuture<'_, Result<OpenAiAuth, String>> {
        Box::pin(async move { crate::plans::chatgpt_auth(&self.host()?).await })
    }
}

pub struct AppApprover(pub Weak<Host>);

impl Approver for AppApprover {
    fn ask(&self, request: ApprovalRequest) -> BoxFuture<'_, Result<Decision, String>> {
        Box::pin(async move {
            let host = self
                .0
                .upgrade()
                .ok_or_else(|| "the app stopped".to_owned())?;
            let body = serde_json::to_value(&request).map_err(text)?;
            let reply = host.call("approval", body).await?;
            serde_json::from_value(reply).map_err(text)
        })
    }

    fn will_edit(&self, session_id: String, paths: Vec<String>) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            if let Some(host) = self.0.upgrade() {
                let _ = host
                    .call(
                        "will_edit",
                        json!({"session_id": session_id, "paths": paths}),
                    )
                    .await;
            }
        })
    }
}
