use std::{collections::BTreeMap, sync::Weak};

use nanocode_http::layer::{BoxFuture, Error, Request, Response, Sender};
use serde::Deserialize;
use serde_json::json;

use crate::bridge::Host;

pub struct HostSender(pub Weak<Host>);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Answer {
    status: u16,
    #[serde(default)]
    headers: BTreeMap<String, String>,
    body: String,
}

impl Sender for HostSender {
    fn send(&self, request: Request) -> BoxFuture<'_, Result<Response, Error>> {
        Box::pin(async move {
            let host = self
                .0
                .upgrade()
                .ok_or_else(|| Error::new("the app stopped"))?;
            let body = match request.body.as_bytes() {
                Some(bytes) => String::from_utf8(bytes.to_vec())
                    .map_err(|error| Error::new(format!("request body: {error}")))?,
                None => return Err(Error::new("the app takes only buffered request bodies")),
            };
            let headers: BTreeMap<&str, &str> = request
                .headers
                .iter()
                .filter_map(|(name, value)| Some((name.as_str(), value.to_str().ok()?)))
                .collect();
            let value = host
                .call(
                    "model",
                    json!({
                        "method": request.method.as_str(),
                        "url": request.url,
                        "headers": headers,
                        "body": body,
                    }),
                )
                .await
                .map_err(Error::new)?;
            let answer: Answer = serde_json::from_value(value)
                .map_err(|error| Error::new(format!("model answer: {error}")))?;
            let status = nanocode_http::StatusCode::try_from(answer.status)
                .map_err(|_| Error::new(format!("model answer status {}", answer.status)))?;
            let mut map = nanocode_http::header::HeaderMap::new();
            for (name, value) in &answer.headers {
                let name = nanocode_http::header::HeaderName::from_bytes(name.as_bytes())
                    .map_err(|error| Error::new(error.to_string()))?;
                let value = nanocode_http::header::HeaderValue::from_str(value)
                    .map_err(|error| Error::new(error.to_string()))?;
                map.insert(name, value);
            }
            let chunk: Result<Vec<u8>, Error> = Ok(answer.body.into_bytes());
            Ok(Response::new(
                status,
                map,
                Box::pin(nanocode_sync::stream::iter([chunk])),
            ))
        })
    }
}
