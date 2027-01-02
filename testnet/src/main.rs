use std::time::{Duration, SystemTime, UNIX_EPOCH};

use nanocode_app_host::providers::Service;
use std::{collections::BTreeMap, sync::Arc};

use nanocode_app_payments::{
    ChannelKeeper, Channels, HostedChannelStore, KeepFuture, Network, Payments,
};
use nanocode_sync::Atom;
use nanocode_http::layer::{self, Layer, Next, Sender};
use nanocode_sync::StreamExt;
use nanocode_tempo::{SigningKey, hex};
use serde_json::{Value, json};

const RPC: &str = "https://rpc.moderato.tempo.xyz";
const PATH_USD: &str = "0x20c0000000000000000000000000000000000000";
const CHAIN: u64 = 42431;

#[derive(Default)]
struct Kept(Atom<BTreeMap<String, String>>);

impl ChannelKeeper for Kept {
    fn keep<'a>(&'a self, key: &'a str, entry: Option<&'a str>) -> KeepFuture<'a> {
        println!("keep {key}: {entry:?}");
        self.0.update(|kept| match entry {
            Some(entry) => {
                kept.insert(key.to_owned(), entry.to_owned());
            }
            None => {
                kept.remove(key);
            }
        });
        Box::pin(async { Ok(()) })
    }
}

fn secret() -> [u8; 32] {
    let mut bytes = [0; 32];
    nanocode_platform::fill_random(&mut bytes).expect("randomness");
    bytes
}

async fn rpc(client: &nanocode_http::Client, method: &str, params: Value) -> Value {
    let response = client
        .post(RPC)
        .json(&json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}))
        .send()
        .await
        .map(nanocode_http::decode_flate_response)
        .expect("rpc send");
    let status = response.status();
    let text = response.text().await.expect("rpc text");
    println!("rpc {method}: {status} {text}");
    serde_json::from_str(&text).unwrap_or(Value::Null)
}

async fn balance(client: &nanocode_http::Client, account: &str) -> u128 {
    let data = format!("0x70a08231{:0>64}", account.trim_start_matches("0x"));
    let reply = rpc(
        client,
        "eth_call",
        json!([{"to": PATH_USD, "data": data}, "latest"]),
    )
    .await;
    u128::from_str_radix(
        reply["result"]
            .as_str()
            .unwrap_or("0x0")
            .trim_start_matches("0x")
            .trim_start_matches('0')
            .chars()
            .collect::<String>()
            .as_str()
            .max("0"),
        16,
    )
    .unwrap_or(0)
}

fn credentials() -> (String, Value) {
    let (root_secret, key_secret) = (secret(), secret());
    let root = SigningKey::secp256k1(&root_secret).expect("root key");
    let key = SigningKey::secp256k1(&key_secret).expect("access key");
    let account = hex::encode_prefixed(root.address().as_bytes());
    let expiry = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock")
        .as_secs()
        + 3600;
    let authorization = nanocode_tempo::KeyAuthorization {
        chain_id: CHAIN,
        key_type: nanocode_tempo::SignatureType::Secp256k1,
        key_id: key.address(),
        expiry: Some(expiry),
        limits: None,
        allowed_calls: None,
        witness: None,
        is_admin: false,
        account: None,
    };
    let signature = root
        .sign_prehash(&authorization.signature_hash())
        .expect("sign the key authorization");
    let credentials = json!({
        "account": account,
        "chain_id": CHAIN,
        "key_type": "secp256k1",
        "private_key": hex::encode_prefixed(key_secret),
        "key_authorization": {
            "chainId": format!("{CHAIN:#x}"),
            "keyId": hex::encode_prefixed(key.address().as_bytes()),
            "keyType": "secp256k1",
            "expiry": format!("{expiry:#x}"),
            "signature": {
                "type": "secp256k1",
                "r": hex::encode_prefixed(signature.r),
                "s": hex::encode_prefixed(signature.s),
                "yParity": if signature.y_parity { "0x1" } else { "0x0" },
            },
        },
    });
    (account, credentials)
}

async fn call(layer: &dyn Layer, sender: &dyn Sender, url: &str) -> (u16, String) {
    let mut headers = nanocode_http::header::HeaderMap::new();
    headers.insert(
        nanocode_http::header::CONTENT_TYPE,
        nanocode_http::header::HeaderValue::from_static("application/json"),
    );
    let request = layer::Request {
        method: nanocode_http::Method::POST,
        url: url.to_owned(),
        headers,
        body: json!({"model": "test", "input": "hello"}).to_string().into(),
    };
    match layer.send(request, Next::new(sender)).await {
        Ok(response) => {
            let (status, _, mut body, _) = response.into_parts();
            let mut bytes = Vec::new();
            while let Some(chunk) = body.next().await {
                bytes.extend(chunk.unwrap_or_default());
            }
            (status.as_u16(), String::from_utf8_lossy(&bytes).into_owned())
        }
        Err(error) => (0, error.to_string()),
    }
}

async fn tool(layer: &dyn Layer, sender: &dyn Sender, url: &str, id: u32) -> (u16, String) {
    let mut headers = nanocode_http::header::HeaderMap::new();
    headers.insert(
        nanocode_http::header::CONTENT_TYPE,
        nanocode_http::header::HeaderValue::from_static("application/json"),
    );
    let body = json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "tools/call",
        "params": {"name": "check", "arguments": {}},
    });
    let request = layer::Request {
        method: nanocode_http::Method::POST,
        url: url.to_owned(),
        headers,
        body: body.to_string().into(),
    };
    match layer.send(request, Next::new(sender)).await {
        Ok(response) => {
            let (status, _, mut body, _) = response.into_parts();
            let mut bytes = Vec::new();
            while let Some(chunk) = body.next().await {
                bytes.extend(chunk.unwrap_or_default());
            }
            (status.as_u16(), String::from_utf8_lossy(&bytes).into_owned())
        }
        Err(error) => (0, error.to_string()),
    }
}

async fn run(base: String, rounds: u32) -> Result<(), String> {
    let client = nanocode_http::client();
    let (account, credentials) = credentials();
    println!("test account {account}");
    rpc(&client, "tempo_fundAddress", json!([account])).await;
    let mut funded = 0;
    for _ in 0..30 {
        funded = balance(&client, &account).await;
        if funded > 0 {
            break;
        }
        nanocode_platform::sleep(Duration::from_secs(2)).await;
    }
    println!("pathUSD before: {funded}");
    if funded == 0 {
        return Err("the faucet did not fund the test account".into());
    }
    let kept = Arc::new(Kept::default());
    let store = HostedChannelStore::open([], kept.clone()).map_err(|error| error.to_string())?;
    let payments = Payments::new(Network::Testnet, Channels::Hosted(Arc::new(store)));
    payments.on_change(|message| println!("payments: {message}"));
    let status = payments.install(&credentials)?;
    println!("installed: {status}");
    let layer = payments.layer(Service::OpenAi, &base);
    let sender = nanocode_http::ClientSender::new(&client);
    for path in ["responses", "session"] {
        let url = format!("{base}/{path}");
        for round in 0..rounds {
            let (status, body) = call(&layer, &sender, &url).await;
            println!("{path} round {round}: {status} {body}");
            if status != 200 {
                return Err(format!("{path} round {round} was not paid: {status} {body}"));
            }
        }
    }
    let saved = kept.0.read(|kept| kept.values().cloned().collect::<Vec<_>>());
    println!("reopening {} kept channels", saved.len());
    if saved.is_empty() {
        return Err("the session kept no channel".into());
    }
    let store = HostedChannelStore::open(saved, kept.clone()).map_err(|error| error.to_string())?;
    let reopened = Payments::new(Network::Testnet, Channels::Hosted(Arc::new(store)));
    let opened = Arc::new(Atom::new(false));
    let seen = opened.clone();
    reopened.on_change(move |message| {
        println!("reopened: {message}");
        if message.to_string().contains("opened a") {
            seen.set(true);
        }
    });
    reopened.install(&credentials)?;
    let layer = reopened.layer(Service::OpenAi, &base);
    for round in 0..2 {
        let (status, body) = call(&layer, &sender, &format!("{base}/session")).await;
        println!("reopened session round {round}: {status} {body}");
        if status != 200 {
            return Err(format!("reopened round {round} was not paid: {status} {body}"));
        }
    }
    if opened.read(|opened| *opened) {
        return Err("the reopened wallet opened a new channel instead of reusing the kept one".into());
    }
    let any = Payments::new(Network::Testnet, Channels::Memory);
    any.on_change(|message| println!("any: {message}"));
    any.install(&credentials)?;
    let layer = any.paying(50_000);
    for path in ["responses", "session", "session"] {
        let (status, body) = call(&layer, &sender, &format!("{base}/{path}")).await;
        println!("any {path}: {status} {body}");
        if status != 200 {
            return Err(format!("any {path} was not paid: {status} {body}"));
        }
    }
    for round in 0..2 {
        let (status, body) = call(&layer, &sender, &format!("{base}/stream")).await;
        println!("rust stream round {round}: {status} {body:?}");
    }
    for round in 0..2 {
        let (status, body) = tool(&layer, &sender, &format!("{base}/mcp"), round).await;
        println!("tool round {round}: {status} {body}");
        if status != 200 || !body.contains("tool ok") || !body.contains("org.paymentauth/receipt") {
            return Err(format!("tool round {round} was not paid: {status} {body}"));
        }
    }
    let closed = any.close().await;
    println!("closed: {closed:?}");
    if !closed.iter().any(|closing| closing["state"] == "closed") {
        return Err("closing the session channel failed".into());
    }
    let after = balance(&client, &account).await;
    println!("pathUSD after: {after} (spent {})", funded.saturating_sub(after));
    println!("status: {}", payments.status());
    Ok(())
}

fn main() {
    if std::env::args().nth(1).as_deref() == Some("credentials") {
        let (account, credentials) = credentials();
        nanocode_platform::block_on(async {
            let client = nanocode_http::client();
            rpc(&client, "tempo_fundAddress", json!([account])).await;
            for _ in 0..30 {
                if balance(&client, &account).await > 0 {
                    break;
                }
                nanocode_platform::sleep(Duration::from_secs(2)).await;
            }
        });
        std::fs::write("credentials.json", credentials.to_string()).expect("write credentials");
        return;
    }
    if std::env::args().nth(1).as_deref() == Some("install") {
        let (_, credentials) = credentials();
        let payments = Payments::new(Network::Testnet, Channels::Memory);
        println!("{:?}", payments.install(&credentials));
        return;
    }
    let mut args = std::env::args().skip(1);
    let base = args.next().unwrap_or_else(|| "http://127.0.0.1:8402/v1".into());
    let rounds = args.next().and_then(|rounds| rounds.parse().ok()).unwrap_or(3);
    if let Err(error) = nanocode_platform::block_on(run(base, rounds)) {
        println!("FAILED: {error}");
        std::process::exit(1);
    }
    println!("PASSED");
}
