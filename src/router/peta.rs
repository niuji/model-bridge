use crate::{
    config::PetaCredentials,
    state::{AppState, PetaGateway},
};
use axum::{
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use serde_json::{json, Value};
use std::{sync::Arc, time::Duration};
use tokio::net::UdpSocket;

fn field<'a>(block: &'a Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter()
        .filter_map(|k| block[*k].as_str())
        .map(str::trim)
        .find(|s| !s.is_empty())
}

const CACHE_TTL: Duration = Duration::from_secs(30 * 60);

async fn exchange(
    client: &reqwest::Client,
    credentials: &PetaCredentials,
    version: &str,
) -> anyhow::Result<PetaGateway> {
    let url = reqwest::Url::parse(credentials.auth_url.trim())?;
    // UDP connect selects the local address for this network without sending a packet.
    let host = url
        .host_str()
        .ok_or_else(|| anyhow::anyhow!("missing auth host"))?;
    let socket = UdpSocket::bind("0.0.0.0:0").await?;
    socket
        .connect((host, url.port_or_known_default().unwrap_or(80)))
        .await?;
    let kid = credentials.kid.trim();
    let key_name = if kid.starts_with("peta-") {
        kid.to_owned()
    } else {
        format!("peta-{kid}")
    };
    let auth: Value = client
        .post(url)
        .timeout(Duration::from_secs(30))
        .json(&json!({
            "ip": socket.local_addr()?.ip(),
            "appId": credentials.app_id.trim(),
            "keyName": key_name,
            "token": credentials.peta_token.trim(),
            "heraldToken": credentials.herald_token.trim(),
        }))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let mut block = &auth;
    for _ in 0..=2 {
        let code = &block["code"];
        anyhow::ensure!(
            code.is_null() || code == 0 || code == "0",
            "authentication rejected"
        );
        if !block["data"].is_object() {
            break;
        }
        block = &block["data"];
    }
    let base = field(
        block,
        &[
            "endpoint",
            "base_url",
            "llm_base_url",
            "llm_endpoint",
            "baseUrl",
            "llmEndpoint",
        ],
    )
    .ok_or_else(|| anyhow::anyhow!("missing gateway"))?;
    let key = field(block, &["apikey", "api_key", "apiKey", "openai_api_key"])
        .ok_or_else(|| anyhow::anyhow!("missing gateway key"))?;
    let app = field(block, &["appid", "appId", "app_id"]).unwrap_or(credentials.app_id.trim());
    let mut request = client
        .post(format!("{}{version}/systemone", base.trim_end_matches('/')))
        .bearer_auth(key)
        .header("X-App-Id", app)
        .header("X-Peta-Key-Id", key_name)
        .header("X-AIClient-Base-Url", base)
        .header("X-AIClient-Client-Type", "rust");
    // Only forward known metadata. Auth responses cannot override transport or credential headers.
    for name in [
        "modelSceneType",
        "riskLevel",
        "sceneRegion",
        "userType",
        "user",
        "region",
        "scene",
        "biz",
        "sub_biz",
    ] {
        let tag = &block["tags"][name];
        if let Some(value) = tag.as_str().filter(|s| s.is_ascii() && !s.is_empty()) {
            request = request.header(name, value);
        } else if tag.is_number() || tag.is_boolean() {
            request = request.header(name, tag.to_string());
        }
    }
    let request = request.build()?;
    let mut headers = request.headers().clone();
    for value in headers.values_mut() {
        value.set_sensitive(true);
    }
    Ok(PetaGateway {
        endpoint: request.url().clone(),
        headers,
        issued: std::time::Instant::now(),
    })
}

async fn gateway(
    client: &reqwest::Client,
    credentials: &PetaCredentials,
    version: &str,
) -> anyhow::Result<Arc<PetaGateway>> {
    let mut slot = credentials.gateway.lock().await;
    if let Some(current) = slot.as_ref().filter(|g| g.issued.elapsed() < CACHE_TTL) {
        return Ok(current.clone());
    }
    *slot = None;
    let fresh = Arc::new(exchange(client, credentials, version).await?);
    *slot = Some(fresh.clone());
    Ok(fresh)
}

async fn invoke(
    client: &reqwest::Client,
    credentials: &PetaCredentials,
    version: &str,
    body: &[u8],
) -> anyhow::Result<(StatusCode, Value)> {
    let body: Value = serde_json::from_slice(body)?;
    let mut retried = false;
    let response = loop {
        let current = gateway(client, credentials, version).await?;
        let mut request = client
            .post(current.endpoint.clone())
            .headers(current.headers.clone())
            .timeout(Duration::from_secs(120));
        if body.get("assets").is_some() {
            request = request.header("TypeSafe-Danger-Zone-Images", "true");
        }
        let response = request.json(&body).send().await?;
        if !matches!(
            response.status(),
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN
        ) {
            break response;
        }
        // A late rejection for an older key must not evict a concurrent refresh.
        let mut slot = credentials.gateway.lock().await;
        if slot
            .as_ref()
            .is_some_and(|cached| Arc::ptr_eq(cached, &current))
        {
            *slot = None;
        }
        if retried {
            break response;
        }
        retried = true;
    };
    let status = response.status();
    if !status.is_success() {
        return Ok((status, json!({"error":"Peta upstream rejected request"})));
    }
    let mut result: Value = response.json().await?;
    anyhow::ensure!(result["answers"].is_object(), "invalid gateway response");
    result
        .as_object_mut()
        .unwrap()
        .retain(|k, _| matches!(k.as_str(), "model" | "answers" | "usage"));
    Ok((status, result))
}

pub async fn proxy(
    state: Arc<AppState>,
    route: crate::state::ProviderRoute,
    api_key_id: Option<String>,
    client: Option<String>,
    body: &[u8],
) -> Response {
    let Some(credentials) = state
        .file_providers
        .get(&route.provider_id)
        .and_then(|file| file.credentials.as_ref())
    else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({"error": "Provider credentials are missing"})),
        )
            .into_response();
    };
    let body = super::proxy::replace_model_in_body(body, &route.model_id);
    let start = std::time::Instant::now();
    let (status, result) = match tokio::time::timeout(
        Duration::from_secs(135),
        invoke(&state.client, credentials, &route.base_url, &body),
    )
    .await
    {
        Ok(Ok(response)) => response,
        Ok(Err(_)) => (
            StatusCode::BAD_GATEWAY,
            json!({"error": "Peta request failed"}),
        ),
        Err(_) => (
            StatusCode::GATEWAY_TIMEOUT,
            json!({"error": "Peta request timed out"}),
        ),
    };
    let usage = super::proxy::extract_usage(&result["usage"], "system_one");
    state.usage_tasks.spawn(super::proxy::write_usage(
        state.clone(),
        route.model_id,
        route.provider_id,
        usage.0,
        usage.1,
        usage.2,
        usage.3,
        start.elapsed().as_millis() as i64,
        if status.is_success() {
            "success"
        } else {
            "error"
        },
        (!status.is_success()).then(|| format!("HTTP {}", status.as_u16())),
        api_key_id,
        client,
        "system_one".into(),
        "system_one".into(),
    ));
    (status, Json(result)).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::{
        matchers::{header, path},
        Mock, MockServer, ResponseTemplate,
    };

    fn credentials(server: &MockServer) -> PetaCredentials {
        serde_json::from_value(json!({
            "app_id":"app","kid":"test","herald_token":"example","peta_token":"example",
            "auth_url":format!("{}/querykey",server.uri())
        }))
        .unwrap()
    }

    async fn auth(server: &MockServer, key: &str, count: u64) {
        Mock::given(path("/querykey"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "endpoint":server.uri(),"apikey":key
            })))
            .expect(count)
            .mount(server)
            .await;
    }

    #[tokio::test]
    async fn peta_cache_is_per_provider_and_expires_after_thirty_minutes() {
        let server = MockServer::start().await;
        let client = reqwest::Client::new();
        let a = credentials(&server);
        let b = credentials(&server);
        auth(&server, "first", 2).await;
        let first = gateway(&client, &a, "/v1").await.unwrap();
        assert!(Arc::ptr_eq(
            &first,
            &gateway(&client, &a, "/v1").await.unwrap()
        ));
        assert!(!Arc::ptr_eq(
            &first,
            &gateway(&client, &b, "/v1").await.unwrap()
        ));
        drop(first);
        server.verify().await;
        server.reset().await;
        auth(&server, "second", 1).await;
        {
            let mut slot = a.gateway.lock().await;
            Arc::get_mut(slot.as_mut().unwrap()).unwrap().issued -= Duration::from_secs(1800);
        }
        let fresh = gateway(&client, &a, "/v1").await.unwrap();
        assert_eq!(fresh.headers["authorization"], "Bearer second");
    }

    #[tokio::test]
    async fn peta_concurrent_rejections_share_one_refresh_and_retry_only_once() {
        let server = MockServer::start().await;
        let client = reqwest::Client::new();
        let creds = credentials(&server);
        auth(&server, "old", 1).await;
        gateway(&client, &creds, "/v1").await.unwrap();
        server.verify().await;
        server.reset().await;
        auth(&server, "new", 1).await;
        Mock::given(path("/v1/systemone"))
            .and(header("Authorization", "Bearer old"))
            .respond_with(ResponseTemplate::new(401).set_delay(Duration::from_millis(40)))
            .expect(2)
            .mount(&server)
            .await;
        Mock::given(path("/v1/systemone"))
            .and(header("Authorization", "Bearer new"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"answers":{}})))
            .expect(2)
            .mount(&server)
            .await;
        let call = || invoke(&client, &creds, "/v1", b"{}");
        let (a, b) = tokio::join!(call(), call());
        assert_eq!(a.unwrap().0, 200);
        assert_eq!(b.unwrap().0, 200);
        server.verify().await;
        server.reset().await;
        auth(&server, "denied", 1).await;
        Mock::given(path("/v1/systemone"))
            .respond_with(ResponseTemplate::new(403))
            .expect(2)
            .mount(&server)
            .await;
        assert_eq!(call().await.unwrap().0, 403);
        assert!(creds.gateway.lock().await.is_none());
    }
}
