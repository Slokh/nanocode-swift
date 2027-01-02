use std::{sync::Arc, time::Duration};

use nanocode::Tool;
use nanocode_app_host::settings::McpServerConfig;
use nanocode_mcp_tools::{Mcp, McpServer};
use serde_json::json;

use crate::bridge::Host;

pub use nanocode_app_payments::{Channels, Network, Payments};

const MCP_TIMEOUT: Duration = Duration::from_secs(20);

pub async fn mcp_tools(
    host: &Arc<Host>,
    servers: &[McpServerConfig],
) -> Result<Vec<Arc<dyn Tool>>, String> {
    if servers.is_empty() {
        return Ok(Vec::new());
    }
    let mut mcp = Mcp::builder().oauth_store(crate::mcp::Credentials::of(host));
    for config in servers {
        if let Some((program, arguments)) = config.command.split_first() {
            if cfg!(target_os = "ios") {
                return Err(format!(
                    "MCP server {}: iOS apps cannot run local commands",
                    config.name
                ));
            }
            let server = config.env.iter().fold(
                McpServer::stdio(program.clone()).args(arguments.iter().cloned()),
                |server, (name, value)| server.env(name.clone(), value.clone()),
            );
            mcp = mcp.server(config.name.clone(), server);
            continue;
        }
        let url = nanocode_http::Url::parse(&config.url)
            .map_err(|error| format!("MCP server {}: {error}", config.name))?;
        let mut server = McpServer::http(url.as_str());
        for (name, value) in &config.headers {
            server = server.header(name.clone(), value.clone());
        }
        if let Some(token) = &config.bearer_token {
            server = server.bearer_token(token.clone());
        }
        if config.paid {
            server = server.payment_provider(host.payments.mcp(url.as_str())?);
        }
        mcp = mcp.server(config.name.clone(), server);
    }
    let mcp = mcp.build().map_err(|error| error.to_string())?;
    let mut tools: Vec<Arc<dyn Tool>> = Vec::new();
    for (name, prepared) in mcp.prepared_servers(MCP_TIMEOUT).await {
        match prepared {
            Ok(prepared) => tools.extend(
                prepared
                    .into_iter()
                    .map(|tool| Arc::new(tool) as Arc<dyn Tool>),
            ),
            Err(error) => host.emit(&json!({"payments": {
                "notice": format!("the {name} MCP server is unavailable: {error}")
            }})),
        }
    }
    Ok(tools)
}
