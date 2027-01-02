use std::time::{SystemTime, UNIX_EPOCH};

use nanocode_app_payments::Payments;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::bridge::Host;

#[derive(Deserialize)]
pub struct Meta {
    #[serde(default)]
    pub name: Option<String>,
}

pub async fn connect(host: &Host, meta: Meta) -> Result<Value, String> {
    let login = host
        .payments
        .sign_in(meta.name.as_deref())
        .await
        .map_err(|error| error.to_string())?;
    host.emit(&json!({"wallet": {"prompt": {
        "user_code": login.user_code(),
        "verification_uri": login.verification_url(),
        "verification_uri_complete": login.verification_url(),
        "expires_in": login.expires_at().saturating_sub(now()),
    }}}));
    let credentials = login.complete().await.map_err(|error| error.to_string())?;
    host.payments.install(&credentials)?;
    Ok(credentials)
}

pub fn install(payments: &Payments, credentials: &Value) -> Result<Value, String> {
    payments.install(credentials)
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}
