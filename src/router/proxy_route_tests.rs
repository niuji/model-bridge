// 路由级行为测试（finding #2）：覆盖三个入口端点的 HTTP 层行为。
// 目的是在纯函数单测之外，守住最容易线上回归、又最难靠纯函数覆盖的入口行为：
//   - 认证 401（无 key / 非法 key）
//   - 路径不支持 404（chat 端点不服务 /responses、responses 端点不服务 /chat/completions）
//   - 模型未找到 404（路由表里没有该 model）
//   - /v1/models 按端点隔离下发
//   - 413 超限（body 超 64MiB）
//   - 502 上游连接失败（base_url 指向已释放端口 → is_connect）
//   - 200 转发：openai_chat（model 大小写规范化 + stream_options 注入）、
//     openai_responses（model 规范化）、anthropic（SSE 透传 + 上游用 x-api-key 头）
//   - 流式非 2xx 落库为 error（上游 429 带 text/event-stream，须与非流式同口径）
//
// 504（上游超时）未覆盖：超时 720s 硬编码在 proxy.rs:277，等待不可行；
// 该分支为单行 `is_timeout()→504`，回归风险低于路由/鉴权/413，故此处略过。

use std::collections::HashMap;
use std::sync::Arc;

use axum::Router;
use bytes::Bytes;
use sha2::Digest;
use sqlx::SqlitePool;
use tokio::sync::RwLock;

use crate::db::schema::run_migrations;

use crate::router::create_proxy_router;
use crate::state::{AppState, ProviderRoute};
use crate::config::{ChannelDef, ProviderDef};
use crate::admin::provider_svc::{refresh_routes, update_provider};

use wiremock::matchers::{body_partial_json, header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

/// 客户端侧网关 key（auth_middleware 会对它做 SHA-256 后查内存缓存）。
const TEST_KEY: &str = "mb-test-key";
/// 注入到 ProviderRoute.api_key 的上游伪凭证；assert 上游收到的鉴权值即此。
const UPSTREAM_KEY: &str = "sk-upstream";

#[tokio::test]
async fn admin_channel_models_match_public_lists_and_refresh_live_routes() {
    let mut other = route("Shared", "https://other.example");
    other.provider_id = "other".into();
    other.provider_name = "Other".into();
    other.model_name = "Other Shared".into();
    let mut state = build_state(
        HashMap::from([
            ("z-model".into(), route("Z-Model", "https://upstream.example")),
            ("other/shared".into(), other),
        ]),
        HashMap::new(),
        HashMap::from([("claude-prov/shared".into(), route("Shared[1M]", "https://upstream.example"))]),
    ).await;
    Arc::get_mut(&mut state).unwrap().provider_defs = vec![serde_json::from_value(serde_json::json!({
        "id": "other", "name": "Other", "icon": "openai.svg", "channels": []
    })).unwrap()];
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let admin_url = format!("http://{}/api/admin/channels/models", listener.local_addr().unwrap());
    let admin = crate::router::create_admin_router(state.clone());
    tokio::spawn(async move { axum::serve(listener, admin).await.unwrap(); });
    let proxy = spawn_proxy(state.clone()).await;
    let client = http();
    let response = client.get(&admin_url).send().await.unwrap();
    assert_eq!(response.status(), 200);
    let channels: serde_json::Value = response.json().await.unwrap();
    assert_eq!(channels.as_array().unwrap().len(), 4);
    assert_eq!(channels[0]["channel_type"], "openai_chat");
    assert_eq!(channels[1]["channel_type"], "openai_responses");
    assert_eq!(channels[2]["channel_type"], "anthropic");
    assert_eq!(channels[1]["models"], serde_json::json!([]));
    assert_eq!(channels[0]["models"][0], serde_json::json!({
        "id": "other/shared", "name": "Other Shared", "provider_id": "other", "provider_name": "Other", "provider_icon": "openai.svg"
    }));
    assert!(channels[0]["models"][1]["provider_icon"].is_null());
    assert_eq!(channels[2]["models"][0]["id"], "claude-prov/shared[1M]");
    for channel in channels.as_array().unwrap() {
        if channel["channel_type"] == "system_one" { continue; }
        let public: serde_json::Value = client.get(format!("{proxy}{}", channel["models_endpoint"].as_str().unwrap()))
            .bearer_auth(TEST_KEY).send().await.unwrap().json().await.unwrap();
        let public_ids: Vec<_> = public["data"].as_array().unwrap().iter().map(|m| m["id"].clone()).collect();
        let admin_ids: Vec<_> = channel["models"].as_array().unwrap().iter().map(|m| m["id"].clone()).collect();
        assert_eq!(admin_ids, public_ids);
    }
    state.openai_chat_routes.write().await.clear();
    let refreshed: serde_json::Value = client.get(&admin_url).send().await.unwrap().json().await.unwrap();
    assert_eq!(refreshed[0]["models"], serde_json::json!([]));
}

#[tokio::test]
async fn request_logging_settings_are_memory_only_and_control_capture() {
    let upstream = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"ok": true})))
        .mount(&upstream).await;
    let state = build_state(HashMap::from([("test".into(), route("test", &upstream.uri()))]), HashMap::new(), HashMap::new()).await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let settings_url = format!("http://{}/api/admin/settings", listener.local_addr().unwrap());
    let admin = crate::router::create_admin_router(state.clone());
    tokio::spawn(async move { axum::serve(listener, admin).await.unwrap(); });
    let proxy = spawn_proxy(state.clone()).await;
    let client = http();
    let settings: serde_json::Value = client.get(&settings_url).send().await.unwrap().json().await.unwrap();
    assert_eq!(settings["request_log_enabled"], false);
    for enabled in [false, true, false] {
        let response = client.put(&settings_url).json(&serde_json::json!({"request_log_enabled": enabled})).send().await.unwrap();
        assert_eq!(response.status(), 200);
        assert_eq!(*state.request_log_enabled.read().await, enabled);
        let response = client.post(format!("{proxy}/openai-chat/v1/chat/completions"))
            .bearer_auth(TEST_KEY).json(&serde_json::json!({"model":"test","messages":[]})).send().await.unwrap();
        assert_eq!(response.status(), 200);
        if enabled {
            let files: Vec<_> = std::fs::read_dir(&state.request_log_dir).unwrap().collect();
            assert_eq!(files.len(), 1);
            std::fs::remove_dir_all(&state.request_log_dir).unwrap();
        } else {
            assert!(!state.request_log_dir.exists());
        }
    }
    state.db.close().await;
    let response = client.put(&settings_url).json(&serde_json::json!({"request_log_enabled":true})).send().await.unwrap();
    assert_eq!(response.status(), 200);
    assert!(*state.request_log_enabled.read().await);
}

fn hex_sha256(s: &str) -> String {
    format!("{:x}", sha2::Sha256::digest(s.as_bytes()))
}

/// 构造一个 ProviderRoute：model_id/model_name 同名，base_url 指向给定上游。
fn route(model_id: &str, base_url: &str) -> ProviderRoute {
    ProviderRoute { access_type: crate::config::AccessType::ApiKey,
        provider_id: "prov".into(),
        provider_name: "Prov".into(),
        model_id: model_id.into(),
        model_name: model_id.into(),
        context_length: None,
        max_output_tokens: None,
        base_url: base_url.into(),
        api_key: UPSTREAM_KEY.into(),
        headers: Default::default(),
    }
}

/// 构造带 provider_defs 的 AppState（供 refresh_routes 建表）。
async fn build_state_with_defs(defs: Vec<ProviderDef>) -> Arc<AppState> {
    let pool = SqlitePool::connect("sqlite::memory:").await.unwrap();
    run_migrations(&pool).await.unwrap();
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let mut cache = HashMap::new();
    cache.insert(hex_sha256(TEST_KEY), "key-1".to_string());
    Arc::new(AppState {
            subscription: std::sync::Arc::new(crate::providers::openai_subscription::SubscriptionService::new(pool.clone(), reqwest::Client::new(), None)),
            admin_base_url: "http://localhost:10020".into(),
        updates: std::sync::Arc::new(crate::update::Manager::default()),
        usage_tasks: tokio_util::task::TaskTracker::new(),
        openai_chat_routes: Arc::new(RwLock::new(HashMap::new())),
        openai_responses_routes: Arc::new(RwLock::new(HashMap::new())),
        anthropic_routes: Arc::new(RwLock::new(HashMap::new())),
        system_one_routes: Default::default(),
        file_providers: Default::default(),
        provider_defs: defs,
        db: pool,
        client,
        api_key_cache: Arc::new(RwLock::new(cache)),
        encryption_key: None,
        request_log_enabled: tokio::sync::RwLock::new(false),
        request_log_dir: std::env::temp_dir().join(format!("mb-request-log-{}", uuid::Uuid::new_v4())),
        proxy_base_url: "http://test".into(),
    })
}

/// 构建带内存 SQLite（已建表）+ 一个已缓存测试 key 的 AppState。
async fn build_state(
    chat: HashMap<String, ProviderRoute>,
    responses: HashMap<String, ProviderRoute>,
    anthropic: HashMap<String, ProviderRoute>,
) -> Arc<AppState> {
    let pool = SqlitePool::connect("sqlite::memory:").await.unwrap();
    run_migrations(&pool).await.unwrap();
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let mut cache = HashMap::new();
    cache.insert(hex_sha256(TEST_KEY), "key-1".to_string());
    Arc::new(AppState {
            subscription: std::sync::Arc::new(crate::providers::openai_subscription::SubscriptionService::new(pool.clone(), reqwest::Client::new(), None)),
            admin_base_url: "http://localhost:10020".into(),
        updates: std::sync::Arc::new(crate::update::Manager::default()),
        usage_tasks: tokio_util::task::TaskTracker::new(),
        openai_chat_routes: Arc::new(RwLock::new(chat)),
        openai_responses_routes: Arc::new(RwLock::new(responses)),
        anthropic_routes: Arc::new(RwLock::new(anthropic)),
        system_one_routes: Default::default(),
        file_providers: Default::default(),
        provider_defs: vec![],
        db: pool,
        client,
        api_key_cache: Arc::new(RwLock::new(cache)),
        encryption_key: None,
        request_log_enabled: tokio::sync::RwLock::new(false),
        request_log_dir: std::env::temp_dir().join(format!("mb-request-log-{}", uuid::Uuid::new_v4())),
        proxy_base_url: "http://test".into(),
    })
}

/// 在 127.0.0.1 随机端口上 serve 代理路由，返回 base URL。
async fn spawn_proxy(state: Arc<AppState>) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app: Router = create_proxy_router(state);
    tokio::spawn(async move {
        // server 生命周期随测试结束而终止；bind 已完成即开始接受连接（OS backlog）。
        axum::serve(listener, app.into_make_service())
            .await
            .unwrap();
    });
    format!("http://{addr}")
}

fn http() -> reqwest::Client {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap()
}

/// 客户端侧鉴权头（Bearer mb-xxx；与上游头格式无关，三种端点通用）。
fn auth_headers() -> reqwest::header::HeaderMap {
    let mut h = reqwest::header::HeaderMap::new();
    h.insert(
        "authorization",
        reqwest::header::HeaderValue::from_str(&format!("Bearer {TEST_KEY}")).unwrap(),
    );
    h
}

#[tokio::test(flavor = "multi_thread")]
async fn no_api_key_returns_401() {
    let base = spawn_proxy(build_state(HashMap::new(), HashMap::new(), HashMap::new()).await).await;
    let resp = http()
        .get(format!("{base}/openai-chat/v1/models"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 401);
}

#[tokio::test(flavor = "multi_thread")]
async fn invalid_api_key_returns_401() {
    let base = spawn_proxy(build_state(HashMap::new(), HashMap::new(), HashMap::new()).await).await;
    let resp = http()
        .get(format!("{base}/openai-chat/v1/models"))
        .header("authorization", "Bearer mb-wrong")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 401);
}

#[tokio::test(flavor = "multi_thread")]
async fn unsupported_chat_path_returns_404() {
    // chat 端点只服务 /chat/completions：/responses 命中 chat 处理器但路径不匹配 → 404
    let base = spawn_proxy(build_state(HashMap::new(), HashMap::new(), HashMap::new()).await).await;
    let resp = http()
        .post(format!("{base}/openai-chat/v1/responses"))
        .headers(auth_headers())
        .body("{}")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 404);
}

#[tokio::test(flavor = "multi_thread")]
async fn unsupported_responses_path_returns_404() {
    // responses 端点只服务 /responses：/chat/completions 命中 responses 处理器但路径不匹配 → 404
    let base = spawn_proxy(build_state(HashMap::new(), HashMap::new(), HashMap::new()).await).await;
    let resp = http()
        .post(format!("{base}/openai-responses/v1/chat/completions"))
        .headers(auth_headers())
        .body("{}")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 404);
}

#[tokio::test(flavor = "multi_thread")]
async fn model_not_in_route_table_returns_404() {
    // 有效 key、路径正确，但 model 不在路由表 → 模型未找到 404（命中处理器、不触达上游）
    let base = spawn_proxy(build_state(HashMap::new(), HashMap::new(), HashMap::new()).await).await;
    let resp = http()
        .post(format!("{base}/openai-chat/v1/chat/completions"))
        .headers(auth_headers())
        .json(&serde_json::json!({"model":"gpt-4o","messages":[]}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 404);
    let body: serde_json::Value = resp.json().await.unwrap();
    assert!(body["error"].as_str().unwrap().contains("gpt-4o"));
}

#[tokio::test(flavor = "multi_thread")]
async fn models_list_isolated_per_endpoint() {
    let mut chat = HashMap::new();
    chat.insert("gpt-4o".to_string(), route("GPT-4o", "http://unused"));
    let base = spawn_proxy(build_state(chat, HashMap::new(), HashMap::new()).await).await;

    // chat 端点下发自己的模型
    let r = http()
        .get(format!("{base}/openai-chat/v1/models"))
        .headers(auth_headers())
        .send()
        .await
        .unwrap();
    let b: serde_json::Value = r.json().await.unwrap();
    let ids: Vec<&str> = b["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, vec!["gpt-4o"]);

    // responses 端点路由表为空 → 不应看到 chat 的模型
    let r2 = http()
        .get(format!("{base}/openai-responses/v1/models"))
        .headers(auth_headers())
        .send()
        .await
        .unwrap();
    let b2: serde_json::Value = r2.json().await.unwrap();
    assert!(b2["data"].as_array().unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn oversized_body_returns_413() {
    // body 刚好超过 64MiB 上限：to_bytes 在上限处失败 → 413（发生在模型查找之前）。
    let big: Bytes = Bytes::from(vec![0u8; 64 * 1024 * 1024 + 1]);
    let base = spawn_proxy(build_state(HashMap::new(), HashMap::new(), HashMap::new()).await).await;
    let resp = http()
        .post(format!("{base}/openai-chat/v1/chat/completions"))
        .headers(auth_headers())
        .body(big)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 413);
}

#[tokio::test(flavor = "multi_thread")]
async fn upstream_connect_failure_returns_502() {
    // base_url 指向一个刚释放的端口 → reqwest 连接被拒 → is_connect → 502（立即返回，不等待 720s）
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dead_url = format!("http://{}", listener.local_addr().unwrap());
    drop(listener);

    let mut chat = HashMap::new();
    chat.insert("gpt-4o".to_string(), route("GPT-4o", &dead_url));
    let base = spawn_proxy(build_state(chat, HashMap::new(), HashMap::new()).await).await;

    let resp = http()
        .post(format!("{base}/openai-chat/v1/chat/completions"))
        .headers(auth_headers())
        .json(&serde_json::json!({"model":"gpt-4o","stream":true,"messages":[]}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 502);
}

#[tokio::test(flavor = "multi_thread")]
async fn openai_chat_forwards_canonical_model_and_injects_stream_options() {
    let server = MockServer::start().await;
    // 上游收到的请求体应含：规范大小写的 model（client 发小写）+ 注入的 stream_options（client 未传）
    // body_partial_json 既验证又决定响应：匹配失败时 wiremock 默认 404，proxy 透传 404 → 断言失败。
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .and(body_partial_json(serde_json::json!({
            "model": "GPT-4o",
            "stream_options": {"include_usage": true}
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "choices": [{"message": {"content": "ok"}}],
            "usage": {"prompt_tokens": 3, "completion_tokens": 1}
        })))
        .mount(&server)
        .await;

    let mut chat = HashMap::new();
    chat.insert("gpt-4o".to_string(), route("GPT-4o", &server.uri()));
    let base = spawn_proxy(build_state(chat, HashMap::new(), HashMap::new()).await).await;

    let resp = http()
        .post(format!("{base}/openai-chat/v1/chat/completions"))
        .headers(auth_headers())
        .json(&serde_json::json!({
            "model": "gpt-4o",
            "stream": true,
            "messages": [{"role": "user", "content": "hi"}]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["choices"][0]["message"]["content"].as_str(), Some("ok"));
}

#[tokio::test(flavor = "multi_thread")]
async fn openai_responses_forwards_canonical_model() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/responses"))
        .and(body_partial_json(serde_json::json!({"model": "GPT-4o"})))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(serde_json::json!({"id":"resp_1","output":[]})),
        )
        .mount(&server)
        .await;

    let mut responses = HashMap::new();
    responses.insert("gpt-4o".to_string(), route("GPT-4o", &server.uri()));
    let base = spawn_proxy(build_state(HashMap::new(), responses, HashMap::new()).await).await;

    let resp = http()
        .post(format!("{base}/openai-responses/v1/responses"))
        .headers(auth_headers())
        .json(&serde_json::json!({"model":"gpt-4o","input":"hi"}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["id"].as_str(), Some("resp_1"));
}

#[tokio::test(flavor = "multi_thread")]
async fn anthropic_forwards_sse_and_uses_x_api_key_header() {
    let server = MockServer::start().await;
    let sse = "data: {\"type\":\"message_start\"}\n\n\
               data: {\"type\":\"message_delta\",\"usage\":{\"input_tokens\":10,\"output_tokens\":5}}\n\n\
               data: [DONE]\n\n";
    // 上游应收到 x-api-key（anthropic 鉴权头格式）+ 规范 model（无 [1m] 后缀，无需剥离）
    Mock::given(method("POST"))
        .and(path("/messages"))
        .and(header("x-api-key", UPSTREAM_KEY))
        .and(body_partial_json(serde_json::json!({"model": "claude-sonnet-4"})))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_raw(sse.as_bytes(), "text/event-stream"),
        )
        .mount(&server)
        .await;

    let mut anthropic = HashMap::new();
    anthropic.insert(
        "claude-sonnet-4".to_string(),
        route("claude-sonnet-4", &server.uri()),
    );
    let base = spawn_proxy(build_state(HashMap::new(), HashMap::new(), anthropic).await).await;

    let resp = http()
        .post(format!("{base}/anthropic/v1/messages"))
        .headers(auth_headers()) // 客户端侧 Bearer；上游头由 proxy 改写为 x-api-key
        .header("anthropic-version", "2023-06-01")
        .json(&serde_json::json!({
            "model": "claude-sonnet-4",
            "messages": [{"role": "user", "content": "hi"}],
            "max_tokens": 10
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    assert!(resp
        .headers()
        .get("content-type")
        .unwrap()
        .to_str()
        .unwrap()
        .contains("text/event-stream"));
    let body = resp.bytes().await.unwrap();
    let text = std::str::from_utf8(&body).unwrap();
    assert!(text.contains("message_start"));
    assert!(text.contains("message_delta"));
    assert!(text.contains("[DONE]"));
}

/// 验证 anthropic 建表的冲突场景：多个 provider 声明同名模型时，只创建限定名 key
/// `claude-{provider}/{model}`，不创建裸名 key。客户端必须用限定名请求才能命中对应 provider，
/// 裸名请求返回 404。
#[tokio::test(flavor = "multi_thread")]
async fn anthropic_qualified_name_routes_to_correct_provider() {
    // 两个上游，各自只认识自己的 model
    let server_a = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/messages"))
        .and(body_partial_json(serde_json::json!({"model": "claude-sonnet-4"})))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_raw("data: {\"type\":\"message_start\"}\n\ndata: [DONE]\n\n".as_bytes(), "text/event-stream"),
        )
        .mount(&server_a)
        .await;
    let server_b = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/messages"))
        .and(body_partial_json(serde_json::json!({"model": "claude-sonnet-4"})))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_raw("data: {\"type\":\"message_start\"}\n\ndata: [DONE]\n\n".as_bytes(), "text/event-stream"),
        )
        .mount(&server_b)
        .await;

    // 两个 provider 声明同名模型 claude-sonnet-4，channel 均启用、base_url 各自指向自己的 mock
    let defs = vec![
        ProviderDef { access_type: crate::config::AccessType::ApiKey, adapter: None,
            id: "alpha".into(),
            name: "Alpha".into(),
            icon: None,
            console_url: None,
            channels: vec![ChannelDef {
                channel_type: "anthropic".into(),
                base_url: server_a.uri(),
                models_endpoint: None,
                headers: Default::default(),
            }],
            usage: None,
            config_error: None,
        },
        ProviderDef { access_type: crate::config::AccessType::ApiKey, adapter: None,
            id: "beta".into(),
            name: "Beta".into(),
            icon: None,
            console_url: None,
            channels: vec![ChannelDef {
                channel_type: "anthropic".into(),
                base_url: server_b.uri(),
                models_endpoint: None,
                headers: Default::default(),
            }],
            usage: None,
            config_error: None,
        },
    ];
    let state = build_state_with_defs(defs).await;
    // 写入两个 provider 的启用配置 + anthropic 模型
    update_provider(
        &state.db,
        "alpha",
        UPSTREAM_KEY,
        true,
        &[("anthropic".into(), true)],
        &[("anthropic".into(), "claude-sonnet-4".into(), "Claude Sonnet 4".into())],
        &Default::default(),
    )
    .await
    .unwrap();
    update_provider(
        &state.db,
        "beta",
        UPSTREAM_KEY,
        true,
        &[("anthropic".into(), true)],
        &[("anthropic".into(), "claude-sonnet-4".into(), "Claude Sonnet 4".into())],
        &Default::default(),
    )
    .await
    .unwrap();
    // 触发建表
    refresh_routes(&state).await.unwrap();

    // 路由表应含两条限定名 key、不含裸名 key（冲突模型只用限定名）
    {
        let routes = state.anthropic_routes.read().await;
        assert!(
            !routes.contains_key("claude-sonnet-4"),
            "bare key must NOT exist for conflicting model: {:?}",
            routes.keys().collect::<Vec<_>>()
        );
        assert!(
            routes.contains_key("claude-alpha/sonnet-4"),
            "qualified alpha key present: {:?}",
            routes.keys().collect::<Vec<_>>()
        );
        assert!(routes.contains_key("claude-beta/sonnet-4"), "qualified beta key present");
    }

    let base = spawn_proxy(state).await;

    // 模型列表的 display_name 应带 [{provider_id}] 前缀（仅展示用，区分同名模型来源）
    let r = http()
        .get(format!("{base}/anthropic/v1/models"))
        .headers(auth_headers())
        .send()
        .await
        .unwrap();
    let b: serde_json::Value = r.json().await.unwrap();
    let display_names: Vec<&str> = b["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["display_name"].as_str().unwrap())
        .collect();
    assert!(
        display_names.contains(&"[alpha]Claude Sonnet 4"),
        "display_name has [alpha] prefix: {:?}",
        display_names
    );
    assert!(
        display_names.contains(&"[beta]Claude Sonnet 4"),
        "display_name has [beta] prefix: {:?}",
        display_names
    );

    // 限定名请求 → 精确命中 beta（server_b）
    let resp = http()
        .post(format!("{base}/anthropic/v1/messages"))
        .headers(auth_headers())
        .json(&serde_json::json!({
            "model": "claude-beta/sonnet-4",
            "messages": [{"role": "user", "content": "hi"}],
            "max_tokens": 10
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    assert_eq!(server_b.received_requests().await.unwrap().len(), 1);
    assert_eq!(server_a.received_requests().await.unwrap().len(), 0);

    // 限定名请求 → alpha（server_a）
    let resp = http()
        .post(format!("{base}/anthropic/v1/messages"))
        .headers(auth_headers())
        .json(&serde_json::json!({
            "model": "claude-alpha/sonnet-4",
            "messages": [{"role": "user", "content": "hi"}],
            "max_tokens": 10
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    assert_eq!(server_a.received_requests().await.unwrap().len(), 1);
    assert_eq!(server_b.received_requests().await.unwrap().len(), 1);

    // 裸名请求 → 404（冲突模型无裸名 key）
    let resp = http()
        .post(format!("{base}/anthropic/v1/messages"))
        .headers(auth_headers())
        .json(&serde_json::json!({
            "model": "claude-sonnet-4",
            "messages": [{"role": "user", "content": "hi"}],
            "max_tokens": 10
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 404);
    assert_eq!(server_a.received_requests().await.unwrap().len(), 1);
    assert_eq!(server_b.received_requests().await.unwrap().len(), 1);
}

/// 验证冲突场景下限定名请求上游 body 中 model 被回写为干净 model_id（剥 [1M] 后缀、无 provider 前缀、保留 claude- 前缀）。
#[tokio::test(flavor = "multi_thread")]
async fn anthropic_qualified_name_upstream_body_is_clean_model_id() {
    let server = MockServer::start().await;
    // 上游应收到干净 model_id：claude-kimi-k3（剥 [1M] 后缀后的 model_id，保留 claude- 前缀，无 provider 前缀）
    Mock::given(method("POST"))
        .and(path("/messages"))
        .and(body_partial_json(serde_json::json!({"model": "claude-kimi-k3"})))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_raw("data: {\"type\":\"message_start\"}\n\ndata: [DONE]\n\n".as_bytes(), "text/event-stream"),
        )
        .mount(&server)
        .await;

    // 两个 provider 声明相同的「自带 claude- 前缀 + [1M] 后缀」模型 → 冲突 → 只走限定名
    let defs = vec![
        ProviderDef { access_type: crate::config::AccessType::ApiKey, adapter: None,
            id: "kimi".into(),
            name: "Kimi".into(),
            icon: None,
            console_url: None,
            channels: vec![ChannelDef {
                channel_type: "anthropic".into(),
                base_url: server.uri(),
                models_endpoint: None,
                headers: Default::default(),
            }],
            usage: None,
            config_error: None,
        },
        ProviderDef { access_type: crate::config::AccessType::ApiKey, adapter: None,
            id: "kimi2".into(),
            name: "Kimi2".into(),
            icon: None,
            console_url: None,
            channels: vec![ChannelDef {
                channel_type: "anthropic".into(),
                base_url: server.uri(),
                models_endpoint: None,
                headers: Default::default(),
            }],
            usage: None,
            config_error: None,
        },
    ];
    let state = build_state_with_defs(defs).await;
    update_provider(
        &state.db,
        "kimi",
        UPSTREAM_KEY,
        true,
        &[("anthropic".into(), true)],
        &[("anthropic".into(), "claude-kimi-k3[1M]".into(), "Kimi K3".into())],
        &Default::default(),
    )
    .await
    .unwrap();
    update_provider(
        &state.db,
        "kimi2",
        UPSTREAM_KEY,
        true,
        &[("anthropic".into(), true)],
        &[("anthropic".into(), "claude-kimi-k3[1M]".into(), "Kimi K3".into())],
        &Default::default(),
    )
    .await
    .unwrap();
    refresh_routes(&state).await.unwrap();
    let base = spawn_proxy(state).await;

    // 限定名 key：claude-kimi/kimi-k3（claude- 前缀已从 model_id 剥除、[1M] 已剥除、最前补 claude-）
    let resp = http()
        .post(format!("{base}/anthropic/v1/messages"))
        .headers(auth_headers())
        .json(&serde_json::json!({
            "model": "claude-kimi/kimi-k3",
            "messages": [{"role": "user", "content": "hi"}],
            "max_tokens": 10
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    // 上游收到干净 model_id：claude-kimi-k3（[1M] 后缀被剥除，保留 claude- 前缀，无 provider 前缀）
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
}

/// 验证非冲突场景：单 provider 单模型只建裸名 key（无限定名 key），display_name 无前缀。
#[tokio::test(flavor = "multi_thread")]
async fn anthropic_non_conflicting_uses_only_bare_key() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/messages"))
        .and(body_partial_json(serde_json::json!({"model": "claude-sonnet-4"})))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_raw("data: {\"type\":\"message_start\"}\n\ndata: [DONE]\n\n".as_bytes(), "text/event-stream"),
        )
        .mount(&server)
        .await;

    let defs = vec![ProviderDef { access_type: crate::config::AccessType::ApiKey, adapter: None,
        id: "alpha".into(),
        name: "Alpha".into(),
        icon: None,
        console_url: None,
        channels: vec![ChannelDef {
            channel_type: "anthropic".into(),
            base_url: server.uri(),
            models_endpoint: None,
            headers: Default::default(),
        }],
        usage: None,
        config_error: None,
    }];
    let state = build_state_with_defs(defs).await;
    update_provider(
        &state.db,
        "alpha",
        UPSTREAM_KEY,
        true,
        &[("anthropic".into(), true)],
        &[("anthropic".into(), "claude-sonnet-4".into(), "Claude Sonnet 4".into())],
        &Default::default(),
    )
    .await
    .unwrap();
    refresh_routes(&state).await.unwrap();

    // 路由表只含裸名 key，不含限定名 key
    {
        let routes = state.anthropic_routes.read().await;
        assert!(routes.contains_key("claude-sonnet-4"), "bare key present: {:?}", routes.keys().collect::<Vec<_>>());
        assert!(
            !routes.contains_key("claude-alpha/sonnet-4"),
            "qualified key must NOT exist for non-conflicting model: {:?}",
            routes.keys().collect::<Vec<_>>()
        );
        assert_eq!(routes.len(), 1);
    }

    // display_name 无 [provider_id] 前缀
    let base = spawn_proxy(state).await;
    let r = http()
        .get(format!("{base}/anthropic/v1/models"))
        .headers(auth_headers())
        .send()
        .await
        .unwrap();
    let b: serde_json::Value = r.json().await.unwrap();
    let names: Vec<&str> = b["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["display_name"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"Claude Sonnet 4"), "display_name unprefixed: {:?}", names);

    // 裸名请求 200
    let resp = http()
        .post(format!("{base}/anthropic/v1/messages"))
        .headers(auth_headers())
        .json(&serde_json::json!({
            "model": "claude-sonnet-4",
            "messages": [{"role": "user", "content": "hi"}],
            "max_tokens": 10
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
}

/// 验证同 provider 声明 claude-sonnet-4 与 claude-sonnet-4[1M] 时，[1M] 变体优先保留：
/// 路由表只含一条限定名 key，其 model_id 为 [1M] 后缀变体；/v1/models 只暴露一个带 [1M] 后缀的 id；
/// 限定名请求转发上游时收到剥后缀的 claude-sonnet-4。无论 DB 返回行的顺序如何都应一致。
#[tokio::test(flavor = "multi_thread")]
async fn anthropic_same_provider_1m_variant_preferred() {
    let server = MockServer::start().await;
    // 上游应收到干净 model_id：claude-sonnet-4（[1M] 后缀被 proxy 剥除）
    Mock::given(method("POST"))
        .and(path("/messages"))
        .and(body_partial_json(serde_json::json!({"model": "claude-sonnet-4"})))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_raw("data: {\"type\":\"message_start\"}\n\ndata: [DONE]\n\n".as_bytes(), "text/event-stream"),
        )
        .mount(&server)
        .await;

    let defs = vec![ProviderDef { access_type: crate::config::AccessType::ApiKey, adapter: None,
        id: "alpha".into(),
        name: "Alpha".into(),
        icon: None,
        console_url: None,
        channels: vec![ChannelDef {
            channel_type: "anthropic".into(),
            base_url: server.uri(),
            models_endpoint: None,
            headers: Default::default(),
        }],
        usage: None,
        config_error: None,
    }];
    let state = build_state_with_defs(defs).await;
    // 同一 provider 声明两个归一化同名模型：claude-sonnet-4 与 claude-sonnet-4[1M]
    // 两者 bare 均为 claude-sonnet-4 → count==2 → 冲突 → 走限定名 key
    update_provider(
        &state.db,
        "alpha",
        UPSTREAM_KEY,
        true,
        &[("anthropic".into(), true)],
        &[
            ("anthropic".into(), "claude-sonnet-4".into(), "Claude Sonnet 4".into()),
            ("anthropic".into(), "claude-sonnet-4[1M]".into(), "Claude Sonnet 4".into()),
        ],
        &Default::default(),
    )
    .await
    .unwrap();
    refresh_routes(&state).await.unwrap();

    // 路由表应只含一条限定名 key：claude-alpha/sonnet-4，且 model_id 为 [1M] 变体
    // （无论 DB 返回行的顺序，[1M] 变体都应胜出）
    {
        let routes = state.anthropic_routes.read().await;
        assert_eq!(
            routes.len(), 1,
            "only one qualified-name key: {:?}",
            routes.keys().collect::<Vec<_>>()
        );
        let route = routes.get("claude-alpha/sonnet-4").expect("qualified key present");
        assert!(
            route.model_id.to_lowercase().ends_with("[1m]"),
            "route.model_id should be the [1M] variant, got: {}",
            route.model_id
        );
    }

    let base = spawn_proxy(state).await;

    // /v1/models 只暴露一个 id，且以 [1M] 后缀结尾（让 Claude Code 开启 1M 上下文）
    let r = http()
        .get(format!("{base}/anthropic/v1/models"))
        .headers(auth_headers())
        .send()
        .await
        .unwrap();
    let b: serde_json::Value = r.json().await.unwrap();
    let ids: Vec<&str> = b["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids.len(), 1, "exactly one model listed: {:?}", ids);
    assert!(
        ids[0].to_lowercase().ends_with("[1m]"),
        "model id should end with [1M] suffix, got: {}",
        ids[0]
    );

    // 限定名请求 → 上游收到干净 claude-sonnet-4（[1M] 后缀被 proxy 剥除）
    let resp = http()
        .post(format!("{base}/anthropic/v1/messages"))
        .headers(auth_headers())
        .json(&serde_json::json!({
            "model": "claude-alpha/sonnet-4",
            "messages": [{"role": "user", "content": "hi"}],
            "max_tokens": 10
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
}

/// 回归：限定名 key 嵌入 provider id 时必须转小写，否则 /v1/models 下发的 id 与
/// 代理查找侧 to_lowercase 后的 key 对不上，冲突模型彻底不可达（任何拼写都 404）。
#[tokio::test(flavor = "multi_thread")]
async fn anthropic_qualified_name_lowercases_provider_id_in_key() {
    let server_a = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/messages"))
        .and(body_partial_json(serde_json::json!({"model": "claude-sonnet-4"})))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_raw("data: {\"type\":\"message_start\"}\n\ndata: [DONE]\n\n".as_bytes(), "text/event-stream"),
        )
        .mount(&server_a)
        .await;
    let server_b = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/messages"))
        .and(body_partial_json(serde_json::json!({"model": "claude-sonnet-4"})))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_raw("data: {\"type\":\"message_start\"}\n\ndata: [DONE]\n\n".as_bytes(), "text/event-stream"),
        )
        .mount(&server_b)
        .await;

    // 大写 provider id（用户自定义 provider 合法形态）声明同名模型 → 冲突 → 走限定名 key
    let defs = vec![
        ProviderDef { access_type: crate::config::AccessType::ApiKey, adapter: None,
            id: "alpha".into(),
            name: "Alpha".into(),
            icon: None,
            console_url: None,
            channels: vec![ChannelDef {
                channel_type: "anthropic".into(),
                base_url: server_a.uri(),
                models_endpoint: None,
                headers: Default::default(),
            }],
            usage: None,
            config_error: None,
        },
        ProviderDef { access_type: crate::config::AccessType::ApiKey, adapter: None,
            id: "MyClaude".into(),
            name: "MyClaude".into(),
            icon: None,
            console_url: None,
            channels: vec![ChannelDef {
                channel_type: "anthropic".into(),
                base_url: server_b.uri(),
                models_endpoint: None,
                headers: Default::default(),
            }],
            usage: None,
            config_error: None,
        },
    ];
    let state = build_state_with_defs(defs).await;
    update_provider(
        &state.db,
        "alpha",
        UPSTREAM_KEY,
        true,
        &[("anthropic".into(), true)],
        &[("anthropic".into(), "claude-sonnet-4".into(), "Claude Sonnet 4".into())],
        &Default::default(),
    )
    .await
    .unwrap();
    update_provider(
        &state.db,
        "MyClaude",
        UPSTREAM_KEY,
        true,
        &[("anthropic".into(), true)],
        &[("anthropic".into(), "claude-sonnet-4".into(), "Claude Sonnet 4".into())],
        &Default::default(),
    )
    .await
    .unwrap();
    refresh_routes(&state).await.unwrap();

    // 限定名 key 必须是小写 provider id（代理查找侧总是 to_lowercase）
    {
        let routes = state.anthropic_routes.read().await;
        assert!(
            routes.contains_key("claude-myclaude/sonnet-4"),
            "lowercased qualified key present: {:?}",
            routes.keys().collect::<Vec<_>>()
        );
        assert!(
            !routes.contains_key("claude-MyClaude/sonnet-4"),
            "uppercase-id key must not exist: {:?}",
            routes.keys().collect::<Vec<_>>()
        );
    }

    let base = spawn_proxy(state).await;

    // 按 /v1/models 下发的 id 原样回发 → 必须命中（回归前 404）
    let resp = http()
        .post(format!("{base}/anthropic/v1/messages"))
        .headers(auth_headers())
        .json(&serde_json::json!({
            "model": "claude-myclaude/sonnet-4",
            "messages": [{"role": "user", "content": "hi"}],
            "max_tokens": 10
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    assert_eq!(server_b.received_requests().await.unwrap().len(), 1);
    assert_eq!(server_a.received_requests().await.unwrap().len(), 0);
}

/// openai_chat 跨 provider 同名冲突模型用限定名 key：路由表只含 `{provider}/{model}` 两个限定名 key、
/// 不含裸名；/v1/models 下发限定名 id；限定名请求精确命中；裸名请求 404。
#[tokio::test(flavor = "multi_thread")]
async fn openai_chat_conflicting_models_use_qualified_key() {
    let server_a = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .and(body_partial_json(serde_json::json!({"model": "gpt-4o"})))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_raw("data: {\"type\":\"message_start\"}\n\ndata: [DONE]\n\n".as_bytes(), "text/event-stream"),
        )
        .mount(&server_a)
        .await;
    let server_b = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .and(body_partial_json(serde_json::json!({"model": "gpt-4o"})))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_raw("data: {\"type\":\"message_start\"}\n\ndata: [DONE]\n\n".as_bytes(), "text/event-stream"),
        )
        .mount(&server_b)
        .await;

    // 两个 provider 在 chat 通道声明同名 gpt-4o → 冲突 → 走限定名 key
    let defs = vec![
        ProviderDef { access_type: crate::config::AccessType::ApiKey, adapter: None,
            id: "alpha".into(),
            name: "Alpha".into(),
            icon: None,
            console_url: None,
            channels: vec![ChannelDef {
                channel_type: "openai_chat".into(),
                base_url: server_a.uri(),
                models_endpoint: None,
                headers: Default::default(),
            }],
            usage: None,
            config_error: None,
        },
        ProviderDef { access_type: crate::config::AccessType::ApiKey, adapter: None,
            id: "beta".into(),
            name: "Beta".into(),
            icon: None,
            console_url: None,
            channels: vec![ChannelDef {
                channel_type: "openai_chat".into(),
                base_url: server_b.uri(),
                models_endpoint: None,
                headers: Default::default(),
            }],
            usage: None,
            config_error: None,
        },
    ];
    let state = build_state_with_defs(defs).await;
    update_provider(
        &state.db,
        "alpha",
        UPSTREAM_KEY,
        true,
        &[("openai_chat".into(), true)],
        &[("openai_chat".into(), "gpt-4o".into(), "GPT-4o".into())],
        &Default::default(),
    )
    .await
    .unwrap();
    update_provider(
        &state.db,
        "beta",
        UPSTREAM_KEY,
        true,
        &[("openai_chat".into(), true)],
        &[("openai_chat".into(), "gpt-4o".into(), "GPT-4o".into())],
        &Default::default(),
    )
    .await
    .unwrap();
    refresh_routes(&state).await.unwrap();

    // 路由表应含两条限定名 key、不含裸名 key（冲突模型只用限定名）
    {
        let routes = state.openai_chat_routes.read().await;
        assert!(
            !routes.contains_key("gpt-4o"),
            "bare key must NOT exist for conflicting model: {:?}",
            routes.keys().collect::<Vec<_>>()
        );
        assert!(
            routes.contains_key("alpha/gpt-4o"),
            "qualified alpha key present: {:?}",
            routes.keys().collect::<Vec<_>>()
        );
        assert!(routes.contains_key("beta/gpt-4o"), "qualified beta key present");
    }

    let base = spawn_proxy(state).await;

    // /v1/models 下发两个限定名 id
    let r = http()
        .get(format!("{base}/openai-chat/v1/models"))
        .headers(auth_headers())
        .send()
        .await
        .unwrap();
    let b: serde_json::Value = r.json().await.unwrap();
    let ids: Vec<&str> = b["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["id"].as_str().unwrap())
        .collect();
    assert!(ids.contains(&"alpha/gpt-4o"), "models list has alpha/gpt-4o: {:?}", ids);
    assert!(ids.contains(&"beta/gpt-4o"), "models list has beta/gpt-4o: {:?}", ids);
    assert!(!ids.contains(&"gpt-4o"), "bare gpt-4o not listed: {:?}", ids);

    // 限定名请求 alpha → 命中 server_a
    let resp = http()
        .post(format!("{base}/openai-chat/v1/chat/completions"))
        .headers(auth_headers())
        .json(&serde_json::json!({
            "model": "alpha/gpt-4o",
            "messages": [{"role": "user", "content": "hi"}],
            "max_tokens": 10
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    assert_eq!(server_a.received_requests().await.unwrap().len(), 1);
    assert_eq!(server_b.received_requests().await.unwrap().len(), 0);

    // 裸名请求 → 404（冲突模型无裸名 key）
    let resp = http()
        .post(format!("{base}/openai-chat/v1/chat/completions"))
        .headers(auth_headers())
        .json(&serde_json::json!({
            "model": "gpt-4o",
            "messages": [{"role": "user", "content": "hi"}],
            "max_tokens": 10
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 404);
    assert_eq!(server_a.received_requests().await.unwrap().len(), 1);
}

/// openai_chat 非冲突模型只用裸名 key：路由表只含裸名、不含限定名；/v1/models 下发裸名 id；
/// 裸名请求 200。
#[tokio::test(flavor = "multi_thread")]
async fn openai_chat_non_conflicting_uses_only_bare_key() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .and(body_partial_json(serde_json::json!({"model": "gpt-4o"})))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_raw("data: {\"type\":\"message_start\"}\n\ndata: [DONE]\n\n".as_bytes(), "text/event-stream"),
        )
        .mount(&server)
        .await;

    let defs = vec![ProviderDef { access_type: crate::config::AccessType::ApiKey, adapter: None,
        id: "alpha".into(),
        name: "Alpha".into(),
        icon: None,
        console_url: None,
        channels: vec![ChannelDef {
            channel_type: "openai_chat".into(),
            base_url: server.uri(),
            models_endpoint: None,
            headers: Default::default(),
        }],
        usage: None,
        config_error: None,
    }];
    let state = build_state_with_defs(defs).await;
    update_provider(
        &state.db,
        "alpha",
        UPSTREAM_KEY,
        true,
        &[("openai_chat".into(), true)],
        &[("openai_chat".into(), "gpt-4o".into(), "GPT-4o".into())],
        &Default::default(),
    )
    .await
    .unwrap();
    refresh_routes(&state).await.unwrap();

    // 路由表只含裸名 key，不含限定名 key
    {
        let routes = state.openai_chat_routes.read().await;
        assert!(routes.contains_key("gpt-4o"), "bare key present: {:?}", routes.keys().collect::<Vec<_>>());
        assert!(
            !routes.contains_key("alpha/gpt-4o"),
            "qualified key must NOT exist for non-conflicting model: {:?}",
            routes.keys().collect::<Vec<_>>()
        );
        assert_eq!(routes.len(), 1);
    }

    let base = spawn_proxy(state).await;

    // 裸名请求 200
    let resp = http()
        .post(format!("{base}/openai-chat/v1/chat/completions"))
        .headers(auth_headers())
        .json(&serde_json::json!({
            "model": "gpt-4o",
            "messages": [{"role": "user", "content": "hi"}],
            "max_tokens": 10
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
}

/// openai_chat 与 openai_responses 冲突检测各自独立：单 provider 在两个通道各声明同名 gpt-4o，
/// 两表互不干扰——各只有一个裸名 key，跨表同名不算冲突。
#[tokio::test(flavor = "multi_thread")]
async fn openai_chat_responses_conflict_independent() {
    let server_chat = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .and(body_partial_json(serde_json::json!({"model": "gpt-4o"})))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_raw("data: {\"type\":\"message_start\"}\n\ndata: [DONE]\n\n".as_bytes(), "text/event-stream"),
        )
        .mount(&server_chat)
        .await;
    let server_resp = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/responses"))
        .and(body_partial_json(serde_json::json!({"model": "gpt-4o"})))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_raw("data: {\"type\":\"message_start\"}\n\ndata: [DONE]\n\n".as_bytes(), "text/event-stream"),
        )
        .mount(&server_resp)
        .await;

    // 单 provider，chat 与 responses 两通道各声明 gpt-4o → 跨表同名不冲突，各用裸名 key
    let defs = vec![ProviderDef { access_type: crate::config::AccessType::ApiKey, adapter: None,
        id: "alpha".into(),
        name: "Alpha".into(),
        icon: None,
        console_url: None,
        channels: vec![
            ChannelDef {
                channel_type: "openai_chat".into(),
                base_url: server_chat.uri(),
                models_endpoint: None,
                headers: Default::default(),
            },
            ChannelDef {
                channel_type: "openai_responses".into(),
                base_url: server_resp.uri(),
                models_endpoint: None,
                headers: Default::default(),
            },
        ],
        usage: None,
        config_error: None,
    }];
    let state = build_state_with_defs(defs).await;
    update_provider(
        &state.db,
        "alpha",
        UPSTREAM_KEY,
        true,
        &[("openai_chat".into(), true), ("openai_responses".into(), true)],
        &[
            ("openai_chat".into(), "gpt-4o".into(), "GPT-4o".into()),
            ("openai_responses".into(), "gpt-4o".into(), "GPT-4o".into()),
        ],
        &Default::default(),
    )
    .await
    .unwrap();
    refresh_routes(&state).await.unwrap();

    // 两表各只有一个裸名 key（跨表同名不算冲突）
    {
        let chat = state.openai_chat_routes.read().await;
        assert!(chat.contains_key("gpt-4o"), "chat bare key: {:?}", chat.keys().collect::<Vec<_>>());
        assert_eq!(chat.len(), 1, "chat table only bare key");
        let resp = state.openai_responses_routes.read().await;
        assert!(resp.contains_key("gpt-4o"), "responses bare key: {:?}", resp.keys().collect::<Vec<_>>());
        assert_eq!(resp.len(), 1, "responses table only bare key");
    }

    let base = spawn_proxy(state).await;

    // chat 裸名请求 → 命中 server_chat
    let resp = http()
        .post(format!("{base}/openai-chat/v1/chat/completions"))
        .headers(auth_headers())
        .json(&serde_json::json!({
            "model": "gpt-4o",
            "messages": [{"role": "user", "content": "hi"}],
            "max_tokens": 10
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    assert_eq!(server_chat.received_requests().await.unwrap().len(), 1);

    // responses 裸名请求 → 命中 server_resp
    let resp = http()
        .post(format!("{base}/openai-responses/v1/responses"))
        .headers(auth_headers())
        .json(&serde_json::json!({
            "model": "gpt-4o",
            "messages": [{"role": "user", "content": "hi"}],
            "max_tokens": 10
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    assert_eq!(server_resp.received_requests().await.unwrap().len(), 1);
}

/// 上游非 2xx 且带 text/event-stream 时，usage 必须落库为 error。
/// 回归点：曾经流式路径无条件写 "success"（status 只用于构造响应、不参与落库判定），
/// 导致 429/5xx 的流式请求在 Dashboard 错误计数与 Logs 页面里彻底不可见。
#[tokio::test]
async fn streamed_non_success_recorded_as_error() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(ResponseTemplate::new(429).set_body_raw(
            b"data: {\"error\":\"rate limited\"}\n\n".as_slice(),
            "text/event-stream",
        ))
        .mount(&server)
        .await;

    let mut chat = HashMap::new();
    chat.insert("gpt-4o".to_string(), route("gpt-4o", &server.uri()));
    let state = build_state(chat, HashMap::new(), HashMap::new()).await;
    // clone：spawn_proxy 会 move state，测试还要回读 state.db
    let base = spawn_proxy(state.clone()).await;

    let resp = http()
        .post(format!("{base}/openai-chat/v1/chat/completions"))
        .headers(auth_headers())
        .json(&serde_json::json!({"model": "gpt-4o", "stream": true, "messages": []}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 429);
    // 必须读完流：落库发生在流末，不读完则 usage 永不写入
    let _ = resp.bytes().await.unwrap();

    // write_usage 走 tokio::spawn，请求返回时行还没落库，须轮询等待
    let mut row: Option<(String, Option<String>)> = None;
    for _ in 0..50 {
        row = sqlx::query_as("SELECT status, error_msg FROM usage_records LIMIT 1")
            .fetch_optional(&state.db)
            .await
            .unwrap();
        if row.is_some() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    let (status, err) = row.expect("usage record should be written at stream end");
    assert_eq!(status, "error");
    assert!(err.unwrap().contains("429"));
}

/// anthropic 入口透传任意 path，故必须拒绝 `..` 段。
/// 回归点：未加守卫时 POST /anthropic/v1/%2e%2e%2fescaped 会被 URL 规范化吃掉 /v1，
/// 带着 provider 的 key 打到上游主机的 /escaped（已实测）。
/// 必须用裸 TCP 发请求：reqwest/url 会在客户端先把 %2e%2e 规范化掉，走不到服务端。
#[tokio::test]
async fn anthropic_path_traversal_rejected() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_string("{}"))
        .mount(&server)
        .await;

    let mut anthropic = HashMap::new();
    anthropic.insert(
        "claude-sonnet-4".to_string(),
        route("claude-sonnet-4", &server.uri()),
    );
    let base = spawn_proxy(build_state(HashMap::new(), HashMap::new(), anthropic).await).await;
    let addr = base.trim_start_matches("http://").to_string();

    let body = r#"{"model":"claude-sonnet-4","messages":[]}"#;
    let req = format!(
        "POST /anthropic/v1/%2e%2e%2fescaped HTTP/1.1\r\n\
         Host: {addr}\r\n\
         Authorization: Bearer {TEST_KEY}\r\n\
         Content-Type: application/json\r\n\
         Content-Length: {}\r\n\
         Connection: close\r\n\r\n{body}",
        body.len()
    );
    let mut sock = tokio::net::TcpStream::connect(&addr).await.unwrap();
    sock.write_all(req.as_bytes()).await.unwrap();
    let mut resp = String::new();
    sock.read_to_string(&mut resp).await.unwrap();

    assert!(
        resp.starts_with("HTTP/1.1 400"),
        "expected 400, got: {}",
        resp.lines().next().unwrap_or("")
    );
    // 关键断言：请求绝不能到达上游
    assert_eq!(server.received_requests().await.unwrap().len(), 0);
}

/// 上游请求头按「排除名单」转发（proxy.rs 第 5 步）：客户端头默认全部外发，
/// 只剔除网关自管或会破坏链路的头。三条断言是承重的，改排除名单前先看它们为什么在：
///   - accept-encoding 必须丢：reqwest 未启用 gzip feature，上游压缩后 SSE 解析会静默失败。
///   - authorization / x-api-key 必须丢：reqwest 的 .header() 是 append，透传会与上游 key 并存为两个头。
///   - cookie 必须丢：客户端 cookie 是发给网关的，转给 LLM 上游既无用又泄漏凭据。
/// 反向断言（未列入排除名单的头必须外发）同样承重：Claude Code 每个版本会新增 capability
/// 头，白名单写法会在版本升级时静默剥掉它们。
#[tokio::test(flavor = "multi_thread")]
async fn upstream_receives_client_headers_except_gateway_owned_ones() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/messages"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"id": "msg_1"})))
        .mount(&server)
        .await;

    let mut anthropic = HashMap::new();
    anthropic.insert(
        "claude-sonnet-4".to_string(),
        route("claude-sonnet-4", &server.uri()),
    );
    let base = spawn_proxy(build_state(HashMap::new(), HashMap::new(), anthropic).await).await;

    let resp = http()
        .post(format!("{base}/anthropic/v1/messages"))
        .headers(auth_headers())
        .header("anthropic-version", "2023-06-01")
        .header("anthropic-beta", "context-1m-2025-08-07")
        .header("user-agent", "claude-cli/1.2.3")
        // 大小写混写：HeaderMap 查找不区分大小写，客户端按 OpenAI 文档写法发也应命中
        .header("Idempotency-Key", "idem-42")
        .header("accept-encoding", "gzip")
        .header("cookie", "session=secret")
        .header("x-custom-thing", "kept")
        .header("x-claude-code-session-id", "sess-42")
        .json(&serde_json::json!({"model": "claude-sonnet-4", "messages": []}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);

    let reqs = server.received_requests().await.unwrap();
    assert_eq!(reqs.len(), 1);
    let h = &reqs[0].headers;

    let got = |name: &str| h.get(name).map(|v| v.to_str().unwrap().to_string());
    assert_eq!(got("anthropic-version").as_deref(), Some("2023-06-01"));
    assert_eq!(
        got("anthropic-beta").as_deref(),
        Some("context-1m-2025-08-07")
    );
    assert_eq!(got("user-agent").as_deref(), Some("claude-cli/1.2.3"));
    assert_eq!(got("idempotency-key").as_deref(), Some("idem-42"));
    assert_eq!(got("content-type").as_deref(), Some("application/json"));

    // 鉴权头被替换为上游 key，且只有一个
    assert_eq!(got("x-api-key").as_deref(), Some(UPSTREAM_KEY));
    assert_eq!(h.get_all("x-api-key").iter().count(), 1);
    assert!(h.get("authorization").is_none(), "client mb- key leaked upstream");

    assert!(h.get("accept-encoding").is_none(), "accept-encoding must not be forwarded");
    assert!(h.get("cookie").is_none(), "client cookie must not be forwarded");
    // 未列入排除名单的客户端头必须原样外发（Claude Code 每版本新增的 capability 头走这条路）
    assert_eq!(got("x-custom-thing").as_deref(), Some("kept"));
    assert_eq!(got("x-claude-code-session-id").as_deref(), Some("sess-42"));
}

/// query string 原样透传给上游（Claude Code 实际发的是 POST /v1/messages?beta=true）。
/// 同时守住：无 query 时 target_url 不能多出一个尾随 `?`。
#[tokio::test(flavor = "multi_thread")]
async fn query_string_forwarded_verbatim_to_upstream() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/messages"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"id": "msg_1"})))
        .mount(&server)
        .await;

    let mut anthropic = HashMap::new();
    anthropic.insert(
        "claude-sonnet-4".to_string(),
        route("claude-sonnet-4", &server.uri()),
    );
    let base = spawn_proxy(build_state(HashMap::new(), HashMap::new(), anthropic).await).await;
    let body = serde_json::json!({"model": "claude-sonnet-4", "messages": []});

    // 带 query：含百分号编码，必须逐字节原样到达，不得被重新编码
    let resp = http()
        .post(format!("{base}/anthropic/v1/messages?beta=true&x=a%20b"))
        .headers(auth_headers())
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);

    // 不带 query
    let resp = http()
        .post(format!("{base}/anthropic/v1/messages"))
        .headers(auth_headers())
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);

    let reqs = server.received_requests().await.unwrap();
    assert_eq!(reqs.len(), 2);
    assert_eq!(reqs[0].url.query(), Some("beta=true&x=a%20b"));
    assert_eq!(reqs[1].url.query(), None);
}

/// query 不参与端点 path 匹配：/chat/completions?x=1 仍须命中，不能 404。
#[tokio::test(flavor = "multi_thread")]
async fn query_does_not_break_endpoint_path_match() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"id": "c1"})))
        .mount(&server)
        .await;

    let mut chat = HashMap::new();
    chat.insert("gpt-4o".to_string(), route("GPT-4o", &server.uri()));
    let base = spawn_proxy(build_state(chat, HashMap::new(), HashMap::new()).await).await;

    let resp = http()
        .post(format!("{base}/openai-chat/v1/chat/completions?stream=1"))
        .headers(auth_headers())
        .json(&serde_json::json!({"model": "gpt-4o", "messages": []}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let reqs = server.received_requests().await.unwrap();
    assert_eq!(reqs[0].url.query(), Some("stream=1"));
}

/// openai-responses 端点与另外两个端点共用 proxy_to_provider 的头转发与 URL 构造，
/// 此处直测一遍以免「结构上共用」的论证被后续改动悄悄推翻。
/// 与 anthropic 端点的唯一差异是鉴权头格式：openai 协议用 Authorization: Bearer。
#[tokio::test(flavor = "multi_thread")]
async fn openai_responses_forwards_headers_and_query() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/responses"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"id": "resp_1"})))
        .mount(&server)
        .await;

    let mut responses = HashMap::new();
    responses.insert("gpt-4o".to_string(), route("GPT-4o", &server.uri()));
    let base = spawn_proxy(build_state(HashMap::new(), responses, HashMap::new()).await).await;

    let resp = http()
        .post(format!("{base}/openai-responses/v1/responses?beta=true&x=a%20b"))
        .headers(auth_headers())
        .header("user-agent", "claude-cli/1.2.3")
        .header("Idempotency-Key", "idem-42")
        .header("accept-encoding", "gzip")
        .header("x-custom-thing", "kept")
        .json(&serde_json::json!({"model": "gpt-4o", "input": "hi"}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);

    let reqs = server.received_requests().await.unwrap();
    assert_eq!(reqs.len(), 1);
    let h = &reqs[0].headers;
    let got = |name: &str| h.get(name).map(|v| v.to_str().unwrap().to_string());

    assert_eq!(reqs[0].url.query(), Some("beta=true&x=a%20b"));
    assert_eq!(got("user-agent").as_deref(), Some("claude-cli/1.2.3"));
    assert_eq!(got("idempotency-key").as_deref(), Some("idem-42"));
    assert_eq!(got("content-type").as_deref(), Some("application/json"));

    // openai 协议：上游鉴权是 Bearer 上游 key，且只有一个 authorization 头
    assert_eq!(
        got("authorization").as_deref(),
        Some(format!("Bearer {UPSTREAM_KEY}").as_str())
    );
    assert_eq!(h.get_all("authorization").iter().count(), 1);

    assert!(h.get("accept-encoding").is_none(), "accept-encoding must not be forwarded");
    assert_eq!(got("x-custom-thing").as_deref(), Some("kept"));
}

async fn provider_refresh_test_state() -> Arc<AppState> {
    let defs = ["p", "other"]
        .into_iter()
        .map(|id| ProviderDef { access_type: crate::config::AccessType::ApiKey, adapter: None,
            id: id.into(),
            name: id.into(),
            icon: None,
            console_url: None,
            channels: vec![ChannelDef {
                channel_type: "openai_chat".into(),
                base_url: "https://example.com/v1".into(),
                models_endpoint: None,
                headers: Default::default(),
            }],
            usage: None,
            config_error: None,
        })
        .collect();
    let state = build_state_with_defs(defs).await;
    for id in ["p", "other"] {
        update_provider(
            &state.db,
            id,
            "old-key",
            true,
            &[("openai_chat".into(), true)],
            &[("openai_chat".into(), id.into(), id.into())],
            &Default::default(),
        )
        .await
        .unwrap();
    }
    refresh_routes(&state).await.unwrap();
    state
}

#[tokio::test]
async fn refresh_read_failure_preserves_existing_routes() {
    for table in ["provider_config", "provider_channel_config"] {
        let state = provider_refresh_test_state().await;
        sqlx::query(&format!("DROP TABLE {table}"))
            .execute(&state.db)
            .await
            .unwrap();
        assert!(
            refresh_routes(&state).await.is_err(),
            "read failure in {table} must propagate"
        );
        assert_eq!(state.openai_chat_routes.read().await.len(), 2);
    }
}

#[tokio::test]
async fn provider_save_reports_route_refresh_failure() {
    use crate::router::admin::{UpdateProviderChannel, UpdateProviderModel, UpdateProviderRequest};
    use axum::{
        extract::{Path, State},
        response::IntoResponse,
        Json,
    };
    let state = provider_refresh_test_state().await;
    // Another provider's corrupt row makes route rebuilding fail after this save commits.
    sqlx::query("UPDATE provider_models SET model_name = x'ff' WHERE provider_id = 'other'")
        .execute(&state.db)
        .await
        .unwrap();
    let response = crate::router::admin::update_provider(
        State(state.clone()),
        Path("p".into()),
        Json(UpdateProviderRequest {
            settings: Default::default(),
            api_key: "new-key".into(),
            is_enabled: true,
            channels: vec![UpdateProviderChannel {
                channel_type: "openai_chat".into(),
                is_enabled: true,
            }],
            models: vec![UpdateProviderModel {
                channel_type: "openai_chat".into(),
                model_id: "p".into(),
                model_name: "p".into(),
                context_length: None,
                max_output_tokens: None,
            }],
        }),
    )
    .await
    .into_response();
    assert_eq!(response.status(), 500);
    let body = axum::body::to_bytes(response.into_body(), 4096)
        .await
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert!(json["error"]
        .as_str()
        .unwrap()
        .contains("配置已保存，但路由刷新失败"));
    let key: String =
        sqlx::query_scalar("SELECT api_key FROM provider_api_key_credentials WHERE provider_id = 'p'")
            .fetch_one(&state.db)
            .await
            .unwrap();
    assert_eq!(key, "new-key");
    assert_eq!(
        state.openai_chat_routes.read().await["p"].api_key,
        "old-key"
    );
}

#[tokio::test]
async fn anthropic_uses_channel_workspace_header_and_keeps_cost_key_private() {
    use axum::{
        extract::{Path, State},
        response::IntoResponse,
        Json,
    };
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/messages"))
        .and(header("x-api-key", "inference-key"))
        .and(header("anthropic-workspace-id", "wrkspc_test"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(serde_json::json!({"id": "message-ok"})),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/models"))
        .and(header("x-api-key", "inference-key"))
        .and(header("anthropic-workspace-id", "wrkspc_test"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "data": [{"id": "claude-discovered", "display_name": "Discovered"}], "has_more": false
        })))
        .mount(&server)
        .await;
    let defs: Vec<ProviderDef> = serde_json::from_value(serde_json::json!([{
        "id": "anthropic", "name": "Anthropic", "channels": [{
            "type": "anthropic", "base_url": server.uri(), "models_endpoint": format!("{}/models", server.uri()),
            "headers": {"Anthropic-Workspace-Id": "wrkspc_test"}
        }]
    }])).unwrap();
    let state = build_state_with_defs(defs).await;
    let request = serde_json::from_value(serde_json::json!({
        "api_key": "inference-key", "workspace_id": "wrkspc_cost", "cost_api_key": "secret-admin-key",
        "is_enabled": true, "channels": [{"channel_type": "anthropic", "is_enabled": true}],
        "models": [{"channel_type": "anthropic", "model_id": "claude-test", "model_name": "Test"}]
    })).unwrap();
    let response = crate::router::admin::update_provider(
        State(state.clone()),
        Path("anthropic".into()),
        Json(request),
    )
    .await
    .into_response();
    assert_eq!(response.status(), 200);
    let bytes = axum::body::to_bytes(response.into_body(), 16384)
        .await
        .unwrap();
    let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(body["workspace_id"], "wrkspc_cost");
    assert_eq!(body["has_cost_api_key"], true);
    assert!(!String::from_utf8_lossy(&bytes).contains("secret-admin-key"));

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let admin_addr = listener.local_addr().unwrap();
    let admin = crate::router::create_admin_router(state.clone());
    let admin_task = tokio::spawn(async move { axum::serve(listener, admin).await.unwrap() });
    let result: serde_json::Value = http()
        .post(format!("http://{admin_addr}/api/admin/providers/anthropic/models/query"))
        .json(&serde_json::json!({"channel": "anthropic"}))
        .send().await.unwrap().error_for_status().unwrap().json().await.unwrap();
    assert_eq!(result["models"][0]["model_id"], "claude-discovered");
    admin_task.abort();

    crate::admin::provider_svc::probe_upstream_models(&state)
        .await
        .unwrap();
    let discovered: String =
        sqlx::query_scalar("SELECT model_id FROM upstream_models WHERE provider_id = 'anthropic'")
            .fetch_one(&state.db)
            .await
            .unwrap();
    assert_eq!(discovered, "claude-discovered");
    let base = spawn_proxy(state).await;
    let response = reqwest::Client::new()
        .post(format!("{base}/anthropic/v1/messages"))
        .bearer_auth(TEST_KEY)
        .header("anthropic-workspace-id", "client-must-not-override")
        .json(&serde_json::json!({"model": "claude-test", "max_tokens": 10, "messages": []}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(
        response.json::<serde_json::Value>().await.unwrap()["id"],
        "message-ok"
    );
}

#[tokio::test]
async fn update_validation_blocks_proxy_and_admin_mutation_but_keeps_status() {
    let state = build_state(HashMap::new(), HashMap::new(), HashMap::new()).await;
    state.updates.active.store(false, std::sync::atomic::Ordering::Release);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let admin = crate::router::create_admin_router(state.clone());
    let server = tokio::spawn(async move { axum::serve(listener, admin).await.unwrap(); });
    let proxy = spawn_proxy(state.clone()).await;
    let client = http();
    assert_eq!(client.get(format!("{proxy}/openai-chat/v1/models")).bearer_auth(TEST_KEY).send().await.unwrap().status(), 503);
    assert_eq!(client.put(format!("{base}/api/admin/settings")).json(&serde_json::json!({"request_log_enabled": true})).send().await.unwrap().status(), 503);
    assert!(!*state.request_log_enabled.read().await);
    let body:serde_json::Value = client.get(format!("{base}/api/admin/update/readiness")).send().await.unwrap().json().await.unwrap();
    assert_eq!(body["active"], false);
    state.updates.active.store(true, std::sync::atomic::Ordering::Release);
    assert_eq!(client.get(format!("{proxy}/openai-chat/v1/models")).bearer_auth(TEST_KEY).send().await.unwrap().status(), 200);
    server.abort();
}

#[tokio::test]
async fn update_http_rejects_cross_origin_unknown_fields_and_unsupported_install() {
    let state = build_state(HashMap::new(), HashMap::new(), HashMap::new()).await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let admin = crate::router::create_admin_router(state);
    let server = tokio::spawn(async move { axum::serve(listener, admin).await.unwrap(); });
    let client = http();
    let body:serde_json::Value=client.get(format!("{base}/api/admin/update")).send().await.unwrap().json().await.unwrap();
    assert_eq!(body["supported"],false);
    let url=format!("{base}/api/admin/update/apply");
    assert_eq!(client.post(&url).json(&serde_json::json!({"version":"1.0.0"})).send().await.unwrap().status(),403);
    assert_eq!(client.post(&url).header("x-model-bridge-update","1").header("Origin","https://evil.example").json(&serde_json::json!({"version":"1.0.0"})).send().await.unwrap().status(),403);
    assert_eq!(client.post(&url).header("x-model-bridge-update","1").json(&serde_json::json!({"version":"1.0.0","url":"https://evil.example"})).send().await.unwrap().status(),422);
    assert_eq!(client.post(&url).header("x-model-bridge-update","1").json(&serde_json::json!({"version":"1.0.0"})).send().await.unwrap().status(),409);
    server.abort();
}

#[tokio::test]
async fn graceful_shutdown_waits_for_live_sse_and_its_usage_record_after_admin_exits() {
    use axum::{body::Body, extract::State, response::IntoResponse};
    use tokio_util::{sync::CancellationToken, task::TaskTracker};
    type Receiver = tokio::sync::mpsc::Receiver<Result<Bytes, std::io::Error>>;
    async fn upstream(State(rx): State<Arc<tokio::sync::Mutex<Option<Receiver>>>>) -> impl IntoResponse {
        let rx = rx.lock().await.take().unwrap();
        ([("content-type", "text/event-stream")], Body::from_stream(tokio_stream::wrappers::ReceiverStream::new(rx)))
    }
    let (send, receive) = tokio::sync::mpsc::channel(8);
    let upstream_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream_url = format!("http://{}", upstream_listener.local_addr().unwrap());
    let upstream_router = Router::new().route("/chat/completions", axum::routing::post(upstream))
        .with_state(Arc::new(tokio::sync::Mutex::new(Some(receive))));
    let upstream_task = tokio::spawn(async move { axum::serve(upstream_listener, upstream_router).await.unwrap(); });
    let state = build_state(HashMap::from([("test".into(), route("test", &upstream_url))]), HashMap::new(), HashMap::new()).await;
    let proxy_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_url = format!("http://{}", proxy_listener.local_addr().unwrap());
    let admin_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let stop = CancellationToken::new();
    let proxy = axum::serve(proxy_listener, crate::router::create_proxy_router(state.clone())).with_graceful_shutdown(stop.clone().cancelled_owned());
    let admin = axum::serve(admin_listener, crate::router::create_admin_router(state.clone())).with_graceful_shutdown(stop.clone().cancelled_owned());
    let (shutdown, shutdown_signal) = tokio::sync::oneshot::channel();
    let tasks:TaskTracker = state.usage_tasks.clone();
    let serving = tokio::spawn(crate::update::lifecycle::drain(
        std::future::IntoFuture::into_future(proxy), std::future::IntoFuture::into_future(admin),
        async {let _ = shutdown_signal.await;}, stop, tasks, std::time::Duration::from_secs(5),
    ));
    send.send(Ok(Bytes::from_static(b"data: {\"choices\":[{\"delta\":{\"content\":\"hello\"}}]}\n\n"))).await.unwrap();
    let mut response = http().post(format!("{proxy_url}/openai-chat/v1/chat/completions")).bearer_auth(TEST_KEY)
        .json(&serde_json::json!({"model":"test","messages":[],"stream":true})).send().await.unwrap();
    assert_eq!(response.status(),200);
    assert!(!response.chunk().await.unwrap().unwrap().is_empty());
    shutdown.send(()).unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(30)).await;
    assert!(!serving.is_finished(), "empty admin listener must not end the proxy SSE");
    send.send(Ok(Bytes::from_static(b"data: {\"choices\":[],\"usage\":{\"prompt_tokens\":7,\"completion_tokens\":3}}\n\ndata: [DONE]\n\n"))).await.unwrap();
    drop(send);
    response.bytes().await.unwrap();
    serving.await.unwrap().unwrap();
    let usage:(i64,i64)=sqlx::query_as("SELECT input_tokens, output_tokens FROM usage_records").fetch_one(&state.db).await.unwrap();
    assert_eq!(usage,(7,3));
    upstream_task.abort();
}


async fn subscription_state(upstream: &str) -> Arc<AppState> {
    let mut r=route("subscription-model", upstream);
    r.access_type=crate::config::AccessType::Subscription;
    r.provider_id="openai_subscription".into();
    let state=build_state(HashMap::new(), HashMap::from([("subscription-model".into(),r)]),HashMap::new()).await;
    let mut state=Arc::try_unwrap(state).ok().unwrap();
    let key=[7u8;32];
    state.encryption_key=Some(key);
    state.subscription=Arc::new(crate::providers::openai_subscription::SubscriptionService::new(state.db.clone(),http(),Some(key)));
    sqlx::query("INSERT INTO provider_subscription_accounts(provider_id,account_id,account_label,access_token_encrypted,refresh_token_encrypted,expires_at,credential_version,auth_status,updated_at) VALUES ('openai_subscription','acct-personal','test',?,?,?,'v1','authorized',0)")
        .bind(crate::crypto::seal_required(Some(&key),"oauth-access").unwrap())
        .bind(crate::crypto::seal_required(Some(&key),"oauth-refresh").unwrap())
        .bind(chrono::Utc::now().timestamp()+3600).execute(&state.db).await.unwrap();
    sqlx::query("INSERT INTO provider_config(provider_id,is_enabled) VALUES ('openai_subscription',1)").execute(&state.db).await.unwrap();
    sqlx::query("INSERT INTO provider_models(id,provider_id,channel_type,model_id,model_name) VALUES ('subscription-selection','openai_subscription','openai_responses','subscription-model','model')").execute(&state.db).await.unwrap();
    Arc::new(state)
}

#[tokio::test]
async fn subscription_debug_captures_correlated_redacted_upstream_error_only_when_enabled() {
    let upstream = MockServer::start().await;
    Mock::given(method("POST")).and(path("/responses"))
        .respond_with(ResponseTemplate::new(400)
            .insert_header("x-request-id", "upstream-400")
            .insert_header("set-cookie", "session=secret-cookie")
            .set_body_json(serde_json::json!({"error": {
                "message": format!("Unsupported parameter: temperature; oauth-access {TEST_KEY}"),
                "param": "temperature", "access_token": "secret-token"
            }})))
        .mount(&upstream).await;
    for enabled in [false, true] {
        let state = subscription_state(&upstream.uri()).await;
        *state.request_log_enabled.write().await = enabled;
        let base = spawn_proxy(state.clone()).await;
        let response = http().post(format!("{base}/openai-responses/v1/responses"))
            .bearer_auth(TEST_KEY)
            .json(&serde_json::json!({"model":"subscription-model","input":"hello"}))
            .send().await.unwrap();
        assert_eq!(response.status(), 400);
        let client_body = response.text().await.unwrap();
        assert!(!client_body.contains("Unsupported parameter"));
        if !enabled {
            assert!(!state.request_log_dir.exists());
            continue;
        }
        let paths: Vec<_> = std::fs::read_dir(&state.request_log_dir).unwrap()
            .map(|entry| entry.unwrap().path()).collect();
        assert_eq!(paths.len(), 2, "debug must retain both request and upstream error");
        let response_path = paths.iter().find(|p| p.to_string_lossy().ends_with(".response.json")).unwrap();
        let raw = std::fs::read_to_string(response_path).unwrap();
        let log: serde_json::Value = serde_json::from_str(&raw).unwrap();
        let request_path = state.request_log_dir.join(format!("{}.json", log["request_id"].as_str().unwrap()));
        assert!(request_path.exists());
        assert_eq!(log["status"], 400);
        assert_eq!(log["headers"]["x-request-id"], "upstream-400");
        assert!(log["body"].as_str().unwrap().contains("Unsupported parameter: temperature"));
        for secret in ["oauth-access", TEST_KEY, "secret-token", "secret-cookie"] {
            assert!(!raw.contains(secret), "response log leaked a credential");
        }
        assert_eq!(log["truncated"], false);
        std::fs::remove_dir_all(&state.request_log_dir).unwrap();
    }
}

#[tokio::test]
async fn subscription_debug_bounds_text_error_and_preserves_retry_after() {
    let upstream = MockServer::start().await;
    Mock::given(method("POST")).and(path("/responses"))
        .respond_with(ResponseTemplate::new(429).insert_header("retry-after", "30")
            .set_body_string(format!("oauth-access {}", "x".repeat(70 * 1024))))
        .mount(&upstream).await;
    let state = subscription_state(&upstream.uri()).await;
    *state.request_log_enabled.write().await = true;
    let base = spawn_proxy(state.clone()).await;
    let response = http().post(format!("{base}/openai-responses/v1/responses"))
        .bearer_auth(TEST_KEY)
        .json(&serde_json::json!({"model":"subscription-model","input":"hello"}))
        .send().await.unwrap();
    assert_eq!(response.status(), 429);
    assert_eq!(response.headers()["retry-after"], "30");
    let path = std::fs::read_dir(&state.request_log_dir).unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|p| p.to_string_lossy().ends_with(".response.json")).unwrap();
    let raw = std::fs::read_to_string(&path).unwrap();
    let log: serde_json::Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(log["truncated"], true);
    assert_eq!(log["read_error"], serde_json::Value::Null);
    assert!(log["body"].as_str().unwrap().len() <= 64 * 1024);
    assert!(!raw.contains("oauth-access"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(path).unwrap().permissions().mode() & 0o777, 0o600);
    }
    std::fs::remove_dir_all(&state.request_log_dir).unwrap();
}

#[tokio::test]
async fn subscription_debug_omits_incomplete_bodies_that_cannot_be_safely_redacted() {
    let bodies = [
        serde_json::json!({"access_token":"secret-token", "message":"x".repeat(70 * 1024)}).to_string(),
        format!("{}oauth-access", "x".repeat(64 * 1024 - 6)),
        "{\"access_token\":\"secret-token\",\"error\":".to_owned(),
    ];
    for body in bodies {
        let upstream = MockServer::start().await;
        Mock::given(method("POST")).and(path("/responses"))
            .respond_with(ResponseTemplate::new(400).set_body_string(body))
            .mount(&upstream).await;
        let state = subscription_state(&upstream.uri()).await;
        *state.request_log_enabled.write().await = true;
        let base = spawn_proxy(state.clone()).await;
        let response = http().post(format!("{base}/openai-responses/v1/responses"))
            .bearer_auth(TEST_KEY)
            .json(&serde_json::json!({"model":"subscription-model","input":"hello"}))
            .send().await.unwrap();
        assert_eq!(response.status(), 400);
        let path = std::fs::read_dir(&state.request_log_dir).unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|p| p.to_string_lossy().ends_with(".response.json")).unwrap();
        let raw = std::fs::read_to_string(path).unwrap();
        assert!(!raw.contains("secret-token"), "partial JSON bypassed field redaction");
        assert!(!raw.contains("oauth-"), "partial credential bypassed literal redaction");
        let log: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(log["body_omitted"], true);
        std::fs::remove_dir_all(&state.request_log_dir).unwrap();
    }
}

#[tokio::test]
async fn subscription_debug_unwritable_directory_preserves_upstream_error() {
    let upstream = MockServer::start().await;
    Mock::given(method("POST")).and(path("/responses"))
        .respond_with(ResponseTemplate::new(400).set_body_string("bad request"))
        .mount(&upstream).await;
    let state = subscription_state(&upstream.uri()).await;
    *state.request_log_enabled.write().await = true;
    std::fs::write(&state.request_log_dir, "not a directory").unwrap();
    let base = spawn_proxy(state.clone()).await;
    let response = http().post(format!("{base}/openai-responses/v1/responses"))
        .bearer_auth(TEST_KEY)
        .json(&serde_json::json!({"model":"subscription-model","input":"hello"}))
        .send().await.unwrap();
    assert_eq!(response.status(), 400);
    assert!(response.text().await.unwrap().contains("subscription upstream HTTP 400"));
    std::fs::remove_file(&state.request_log_dir).unwrap();
}

#[tokio::test]
async fn subscription_responses_uses_server_credentials_and_buffers_nonstream() {
    let upstream=MockServer::start().await;
    Mock::given(method("POST")).and(path("/responses"))
        .and(header("authorization","Bearer oauth-access"))
        .and(header("chatgpt-account-id","acct-personal"))
        .and(body_partial_json(serde_json::json!({"model":"subscription-model","stream":true,"store":false})))
        .respond_with(ResponseTemplate::new(200).insert_header("content-type","text/event-stream").set_body_raw(
            "data: {\"type\":\"response.output_item.done\",\"output_index\":0,\"item\":{\"type\":\"message\",\"role\":\"assistant\",\"content\":[{\"type\":\"output_text\",\"text\":\"OK\"}]}}\n\nevent: response.completed\ndata: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_1\",\"status\":\"completed\",\"output\":[],\"usage\":{\"input_tokens\":12,\"output_tokens\":3}}}\n\n", "text/event-stream"))
        .expect(1).mount(&upstream).await;
    let state=subscription_state(&upstream.uri()).await;
    let base=spawn_proxy(state.clone()).await;
    let response=http().post(format!("{base}/openai-responses/v1/responses")).bearer_auth(TEST_KEY)
        .header("chatgpt-account-id","attacker-account")
        .json(&serde_json::json!({"model":"subscription-model","input":"hello"})).send().await.unwrap();
    assert_eq!(response.status(),200);
    assert!(response.headers()["content-type"].to_str().unwrap().contains("application/json"));
    let body = response.json::<serde_json::Value>().await.unwrap();
    assert_eq!(body["id"], "resp_1");
    assert_eq!(body["output"][0]["content"][0]["text"], "OK");
    let usage:(String,i64,i64)=sqlx::query_as("SELECT status,input_tokens,output_tokens FROM usage_records").fetch_one(&state.db).await.unwrap();
    assert_eq!(usage,("success".into(),12,3));
    let requests=upstream.received_requests().await.unwrap();
    assert_eq!(requests[0].headers.get_all("authorization").iter().count(),1);
    assert_eq!(requests[0].headers.get_all("chatgpt-account-id").iter().count(),1);
}

#[tokio::test]
async fn subscription_missing_terminal_is_error_and_logout_revokes_cached_route() {
    let upstream=MockServer::start().await;
    Mock::given(method("POST")).respond_with(ResponseTemplate::new(200).insert_header("content-type","text/event-stream")
        .set_body_raw("data: {\"type\":\"response.output_text.delta\",\"delta\":\"partial\"}\n\n", "text/event-stream"))
        .expect(1).mount(&upstream).await;
    let state=subscription_state(&upstream.uri()).await;
    let base=spawn_proxy(state.clone()).await;
    let request=||http().post(format!("{base}/openai-responses/v1/responses")).bearer_auth(TEST_KEY).json(&serde_json::json!({"model":"subscription-model","input":[]}));
    assert_eq!(request().send().await.unwrap().status(),502);
    let status:String=sqlx::query_scalar("SELECT status FROM usage_records").fetch_one(&state.db).await.unwrap();
    assert_eq!(status,"error");
    state.subscription.logout("openai_subscription").await.unwrap();
    assert_eq!(request().send().await.unwrap().status(),502);
}

#[tokio::test]
async fn subscription_stream_preserves_events_and_limit_is_not_retried() {
    let upstream=MockServer::start().await;
    let body="data: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\",\"usage\":{\"input_tokens\":2}}}\n\n";
    Mock::given(method("POST")).respond_with(ResponseTemplate::new(200).insert_header("content-type","text/event-stream").set_body_raw(body,"text/event-stream")).expect(1).mount(&upstream).await;
    let state=subscription_state(&upstream.uri()).await;
    let base=spawn_proxy(state.clone()).await;
    let response=http().post(format!("{base}/openai-responses/v1/responses")).bearer_auth(TEST_KEY)
        .json(&serde_json::json!({"model":"subscription-model","input":[],"stream":true})).send().await.unwrap();
    assert_eq!(response.status(),200);
    assert_eq!(response.text().await.unwrap(),body);
    state.usage_tasks.close();state.usage_tasks.wait().await;
    let status:String=sqlx::query_scalar("SELECT status FROM usage_records").fetch_one(&state.db).await.unwrap();
    assert_eq!(status,"success");
    upstream.reset().await;
    Mock::given(method("POST")).respond_with(ResponseTemplate::new(429).insert_header("retry-after","60")).expect(1).mount(&upstream).await;
    let response=http().post(format!("{base}/openai-responses/v1/responses")).bearer_auth(TEST_KEY)
        .json(&serde_json::json!({"model":"subscription-model","input":[]})).send().await.unwrap();
    assert_eq!(response.status(),429);
    assert_eq!(response.headers()["retry-after"],"60");
}

#[tokio::test]
async fn subscription_stale_route_cannot_use_account_after_selection_cleared() {
    let upstream=MockServer::start().await;
    Mock::given(method("POST")).respond_with(ResponseTemplate::new(429)).expect(0).mount(&upstream).await;
    let state=subscription_state(&upstream.uri()).await;
    sqlx::query("DELETE FROM provider_models WHERE provider_id='openai_subscription'").execute(&state.db).await.unwrap();
    let base=spawn_proxy(state).await;
    let response=http().post(format!("{base}/openai-responses/v1/responses")).bearer_auth(TEST_KEY)
        .json(&serde_json::json!({"model":"subscription-model","input":[]})).send().await.unwrap();
    assert_eq!(response.status(),404);
}

#[tokio::test]
async fn subscription_nonstream_preserves_incomplete_response_and_usage() {
    let upstream=MockServer::start().await;
    Mock::given(method("POST")).respond_with(ResponseTemplate::new(200).set_body_raw(
        "data: {\"type\":\"response.incomplete\",\"response\":{\"id\":\"resp_partial\",\"status\":\"incomplete\",\"output\":[{\"type\":\"message\",\"content\":[{\"type\":\"output_text\",\"text\":\"partial\"}]}],\"incomplete_details\":{\"reason\":\"max_output_tokens\"},\"usage\":{\"output_tokens\":4}}}\n\n", "text/event-stream")).expect(1).mount(&upstream).await;
    let state=subscription_state(&upstream.uri()).await;
    let base=spawn_proxy(state.clone()).await;
    let response=http().post(format!("{base}/openai-responses/v1/responses")).bearer_auth(TEST_KEY).json(&serde_json::json!({"model":"subscription-model","input":[]})).send().await.unwrap();
    assert_eq!(response.status(),200);
    let result:serde_json::Value=response.json().await.unwrap();
    assert_eq!(result["status"],"incomplete");
    assert_eq!(result["output"][0]["content"][0]["text"],"partial");
    assert_eq!(result["incomplete_details"]["reason"],"max_output_tokens");
    let usage:(String,i64)=sqlx::query_as("SELECT status,output_tokens FROM usage_records").fetch_one(&state.db).await.unwrap();
    assert_eq!(usage,("error".into(),4));
}

#[tokio::test]
async fn subscription_wrong_local_key_reports_decryption_not_upstream_auth() {
    let state=subscription_state("http://127.0.0.1:1").await;
    let mut state=Arc::try_unwrap(state).ok().unwrap();
    state.subscription=Arc::new(crate::providers::openai_subscription::SubscriptionService::new(state.db.clone(),http(),Some([8;32])));
    let base=spawn_proxy(Arc::new(state)).await;
    let response=http().post(format!("{base}/openai-responses/v1/responses")).bearer_auth(TEST_KEY).json(&serde_json::json!({"model":"subscription-model","input":[]})).send().await.unwrap();
    assert_eq!(response.status(),502);
    let error:serde_json::Value=response.json().await.unwrap();
    assert_eq!(error["error"]["message"],"local subscription credentials cannot be decrypted; restore database.encryption_key");
}

#[tokio::test]
async fn subscription_malformed_frame_after_terminal_propagates_stream_error() {
    use futures::StreamExt;
    let (release, wait)=tokio::sync::oneshot::channel::<()>();
    let wait=Arc::new(tokio::sync::Mutex::new(Some(wait)));
    let app=Router::new().route("/responses",axum::routing::post(move || {
        let wait=wait.clone();
        async move {
            let wait=wait.lock().await.take().unwrap();
            let chunks=futures::stream::once(async { Ok::<_,std::io::Error>(Bytes::from_static(b"data: {\"type\":\"response.created\"}\n\n")) })
                .chain(futures::stream::once(async move {
                    let _=wait.await;
                    Ok(Bytes::from_static(b"data: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\"}}\n\ndata: invalid-json\n\n"))
                }));
            axum::response::Response::builder().header("content-type","text/event-stream").body(axum::body::Body::from_stream(chunks)).unwrap()
        }
    }));
    let listener=tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream=format!("http://{}",listener.local_addr().unwrap());
    let server=tokio::spawn(async {axum::serve(listener,app).await.unwrap()});
    let state=subscription_state(&upstream).await;
    let base=spawn_proxy(state.clone()).await;
    let response=http().post(format!("{base}/openai-responses/v1/responses")).bearer_auth(TEST_KEY).json(&serde_json::json!({"model":"subscription-model","input":[],"stream":true})).send().await.unwrap();
    assert_eq!(response.status(),200);
    let mut body=response.bytes_stream();
    assert!(body.next().await.unwrap().is_ok());
    release.send(()).unwrap();
    assert!(body.next().await.is_some_and(|part|part.is_err()), "malformed terminal chunk must not become clean EOF");
    state.usage_tasks.close();state.usage_tasks.wait().await;
    let status:String=sqlx::query_scalar("SELECT status FROM usage_records").fetch_one(&state.db).await.unwrap();
    assert_eq!(status,"error");
    server.abort();
}


#[tokio::test]
async fn update_proxy_settings_persist_validate_and_clear() {
    let mut state = build_state(HashMap::new(), HashMap::new(), HashMap::new()).await;
    let root = std::env::temp_dir().join(format!("mb-proxy-{}", uuid::Uuid::new_v4()));
    let paths = crate::update::Paths {
        root: root.clone(),
        install: crate::update::Installation {
            binary: root.join("binary"),
            config: root.join("config"),
            working_directory: root.clone(),
        },
        database: root.join("db"),
        admin_url: String::new(),
    };
    Arc::get_mut(&mut state).unwrap().updates = Arc::new(crate::update::Manager {
        paths: Some(paths),
        ..Default::default()
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!(
        "http://{}/api/admin/update/proxy",
        listener.local_addr().unwrap()
    );
    let router = crate::router::create_admin_router(state);
    let server = tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    let client = http();
    let response = client.get(&url).send().await.unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(
        response.json::<serde_json::Value>().await.unwrap()["proxy_url"],
        ""
    );
    // Existing configuration must survive a candidate proxy failing authentication.
    crate::update::network::Settings {
        proxy_url: "http://127.0.0.1:7890".into(),
    }
    .save(&root)
    .unwrap();
    let proxy = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let candidate = format!("http://{}", proxy.local_addr().unwrap());
    let probe = tokio::spawn(async move {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let (mut stream, _) = proxy.accept().await.unwrap();
        let mut bytes = [0; 4096];
        let size = stream.read(&mut bytes).await.unwrap();
        stream
            .write_all(b"HTTP/1.1 407 Proxy Authentication Required\r\nContent-Length: 0\r\n\r\n")
            .await
            .unwrap();
        String::from_utf8(bytes[..size].to_vec()).unwrap()
    });
    let body = serde_json::json!({"proxy_url":format!("  {candidate}  ")});
    assert_eq!(
        client.put(&url).json(&body).send().await.unwrap().status(),
        403
    );
    assert_eq!(
        client
            .put(&url)
            .header("x-model-bridge-update", "1")
            .header("Origin", "https://evil.example")
            .json(&body)
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    let response = client
        .put(&url)
        .header("x-model-bridge-update", "1")
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 502);
    let failure = response.json::<serde_json::Value>().await.unwrap();
    assert!(failure["error"].as_str().unwrap().contains("代理验证失败"));
    let request = tokio::time::timeout(std::time::Duration::from_secs(2), probe)
        .await
        .unwrap()
        .unwrap();
    assert!(
        request.starts_with("CONNECT github.com:443 HTTP/1.1"),
        "{request}"
    );
    // A fresh disk reader models the independent worker, without in-process cached settings.
    let stored: serde_json::Value =
        serde_json::from_slice(&std::fs::read(root.join("proxy.json")).unwrap()).unwrap();
    assert_eq!(stored["proxy_url"], "http://127.0.0.1:7890");
    for invalid in [
        "127.0.0.1:7890",
        "socks5://localhost:1080",
        "file:///tmp/proxy",
        "http://",
        "http://localhost:7890/path",
        "http://localhost:7890?query=1",
    ] {
        let response = client
            .put(&url)
            .header("x-model-bridge-update", "1")
            .json(&serde_json::json!({"proxy_url":invalid}))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 400, "{invalid}");
    }
    let saved = client
        .get(&url)
        .send()
        .await
        .unwrap()
        .json::<serde_json::Value>()
        .await
        .unwrap();
    assert_eq!(saved["proxy_url"], "http://127.0.0.1:7890");
    let response = client
        .put(&url)
        .header("x-model-bridge-update", "1")
        .json(&serde_json::json!({"proxy_url":"  "}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let saved = client
        .get(&url)
        .send()
        .await
        .unwrap()
        .json::<serde_json::Value>()
        .await
        .unwrap();
    assert_eq!(saved["proxy_url"], "");
    server.abort();
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn system_one_routes_decisions_and_records_usage() {
    let upstream = MockServer::start().await;
    let request = serde_json::json!({
        "model": "decision",
        "state": {"message": "Please refund my order"},
        "questions": {"refund": {"type": "noul", "instructions": "Is this a refund request?"}}
    });
    let answer = serde_json::json!({
        "answers": {"refund": {"type": "noul", "noul": 0.9}},
        "usage": {"input_tokens": 18, "output_tokens": 0}
    });
    Mock::given(method("POST"))
        .and(path("/api/v1/systemone"))
        .and(header("authorization", format!("Bearer {UPSTREAM_KEY}").as_str()))
        .and(header("ark-beta-systemone-api", "true"))
        .and(header("x-custom-upstream", "from-config"))
        .and(body_partial_json(request.clone()))
        .respond_with(ResponseTemplate::new(200).set_body_json(answer.clone()))
        .expect(1)
        .mount(&upstream).await;

    Mock::given(method("GET"))
        .and(path("/api/v1/models"))
        .and(header("x-custom-upstream", "from-config"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "models": [{"name": "decision", "displayName": "Decision"}]
        })))
        .mount(&upstream).await;

    let mut state = build_state(HashMap::new(), HashMap::new(), HashMap::new()).await;
    Arc::get_mut(&mut state).unwrap().provider_defs = vec![serde_json::from_value(serde_json::json!({
        "id": "ark-test", "name": "Ark", "channels": [{
            "type": "system_one", "base_url": format!("{}/api/v1", upstream.uri()),
            "headers": {"Ark-Beta-SystemOne-API": "true", "X-Custom-Upstream": "from-config"},
            "models_endpoint": format!("{}/api/v1/models", upstream.uri())
        }]
    })).unwrap()];
    let models = crate::admin::provider_svc::fetch_models_from_api(
        &state.client, &state.provider_defs, "ark-test", "system_one", UPSTREAM_KEY,
    ).await.unwrap();
    assert_eq!(serde_json::to_value(models).unwrap(), serde_json::json!([{"model_id":"decision","model_name":"Decision"}]));
    update_provider(&state.db, "ark-test", UPSTREAM_KEY, true,
        &[("system_one".into(), true)],
        &[("system_one".into(), "decision".into(), "Decision".into())],
        &Default::default()).await.unwrap();
    refresh_routes(&state).await.unwrap();

    let system_one_key = "mb-system-one-test";
    for (id, key, scope) in [("key-1", TEST_KEY, "llm"), ("key-2", system_one_key, "system_one")] {
        sqlx::query("INSERT INTO api_keys (id, key_hash, proxy_scope) VALUES (?, ?, ?)")
            .bind(id).bind(hex_sha256(key)).bind(scope).execute(&state.db).await.unwrap();
    }
    crate::middleware::auth::refresh_api_key_cache(&state).await.unwrap();
    let proxy = spawn_proxy(state.clone()).await;
    let endpoint = format!("{proxy}/system-one/v1/systemone");
    let client = http();
    assert_eq!(client.post(&endpoint).json(&request).send().await.unwrap().status(), 401);
    let response = client.post(&endpoint).bearer_auth(system_one_key)
        .header("ark-beta-systemone-api", "false")
        .header("x-custom-upstream", "from-client")
        .json(&request).send().await.unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(response.json::<serde_json::Value>().await.unwrap(), answer);

    let models: serde_json::Value = client.get(format!("{proxy}/system-one/v1/models"))
        .bearer_auth(system_one_key).send().await.unwrap().json().await.unwrap();
    assert_eq!(models["models"][0]["name"], "decision");
    assert_eq!(client.post(format!("{proxy}/openai-chat/v1/chat/completions"))
        .bearer_auth(TEST_KEY).json(&request).send().await.unwrap().status(), 404);
    let row = tokio::time::timeout(std::time::Duration::from_secs(2), async {
        loop {
            if let Some(row) = sqlx::query_as::<_, (String, i64)>(
                "SELECT channel, input_tokens FROM usage_records WHERE model_id = 'decision'"
            ).fetch_optional(&state.db).await.unwrap() {
                break row;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    }).await.unwrap();
    assert_eq!(row, ("system_one".into(), 18));
}

#[tokio::test]
async fn api_keys_are_scoped_to_their_proxy() {
    let state = build_state(HashMap::new(), HashMap::new(), HashMap::new()).await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let admin_url = format!("http://{}/api/admin/api-keys", listener.local_addr().unwrap());
    let admin = crate::router::create_admin_router(state.clone());
    tokio::spawn(async move { axum::serve(listener, admin).await.unwrap(); });
    let client = http();
    let proxy = spawn_proxy(state).await;
    let mut keys = Vec::new();
    for body in [
        serde_json::json!({"name": "LLM key"}),
        serde_json::json!({"name": "System One key", "scope": "system_one"}),
    ] {
        let response = client.post(&admin_url).json(&body).send().await.unwrap();
        assert_eq!(response.status(), 201);
        let data: serde_json::Value = response.json().await.unwrap();
        keys.push(data["key"].as_str().unwrap().to_owned());
    }
    for (scope, endpoint, authorized) in [
        ("llm", "/openai-chat/v1/models", 0),
        ("system_one", "/system-one/v1/models", 1),
    ] {
        let listed: Vec<serde_json::Value> = client.get(&admin_url).query(&[("scope", scope)])
            .send().await.unwrap().json().await.unwrap();
        assert_eq!(listed.len(), 1);
        for (index, key) in keys.iter().enumerate() {
            let response = client.get(format!("{proxy}{endpoint}")).bearer_auth(key)
                .send().await.unwrap();
            assert_eq!(response.status(), if index == authorized { 200 } else { 401 });
        }
    }
}

#[tokio::test]
async fn file_provider_skips_missing_or_blank_credentials() {
    use serde_json::json;
    for field in ["app_id", "kid", "auth_url", "peta_token", "herald_token"] {
        for value in [None, Some(" ")] {
            let mut entry = json!({
                "id":"example","name":"Example","access_type":"file","adapter":"peta",
                "channels":[{"type":"system_one","base_url":"/v1"}],
                "models":{"Example-4":"Example model"},
                "app_id":"app","kid":"example","auth_url":"https://example.org/querykey",
                "peta_token":"private","herald_token":"herald"
            });
            if let Some(value) = value {
                entry[field] = json!(value);
            } else {
                entry.as_object_mut().unwrap().remove(field);
            }
            let (defs, files) = crate::config::parse_providers(&[entry]).unwrap();
            let mut state = build_state_with_defs(defs).await;
            Arc::get_mut(&mut state).unwrap().file_providers = files;
            refresh_routes(&state).await.unwrap();
            assert!(state.system_one_routes.read().await.is_empty());
        }
    }
}

#[tokio::test]
async fn file_provider_shares_private_credentials_across_system_one_keys() {
    use serde_json::json;
    let (defs, files) = crate::config::parse_providers(&[json!({
        "id":"example","name":"Example SDK","icon":"data:image/png;base64,example",
        "access_type":"file","adapter":"peta",
        "channels":[{"type":"system_one","base_url":"/v1"}],
        "models":{"Example-4":"Example model"},
        "app_id":"app-example","kid":"kid-example","auth_url":"https://example.org/querykey",
        "peta_token":"private-token","herald_token":"private-herald"
    })])
    .unwrap();
    let mut state = build_state_with_defs(defs).await;
    Arc::get_mut(&mut state).unwrap().file_providers = files;
    refresh_routes(&state).await.unwrap();
    let route = state.system_one_routes.read().await["example-4"].clone();
    assert_eq!(route.model_id, "Example-4");
    assert_eq!(route.provider_id, "example");
    for id in ["a", "b"] {
        state.api_key_cache.write().await.insert(
            format!("system_one:{}", hex_sha256(&format!("mb-{id}"))),
            id.into(),
        );
    }
    use axum::response::IntoResponse;
    let response = super::admin::list_providers(axum::extract::State(state.clone()))
        .await
        .into_response();
    let bytes = axum::body::to_bytes(response.into_body(), 65536)
        .await
        .unwrap();
    let list: Vec<serde_json::Value> = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(list[0]["name"], "Example SDK");
    assert_eq!(list[0]["icon"], "data:image/png;base64,example");
    assert_eq!(list[0]["is_enabled"], true);
    assert!(!list[0].to_string().contains("kid-"));
    assert!(!list[0].to_string().contains("app-"));
    assert!(!list[0].to_string().contains("private-"));
    let proxy = spawn_proxy(state).await;
    let client = http();
    for id in ["a", "b"] {
        let token = format!("mb-{id}");
        let list = client
            .get(format!("{proxy}/system-one/v1/models"))
            .bearer_auth(&token)
            .send()
            .await
            .unwrap()
            .json::<serde_json::Value>()
            .await
            .unwrap();
        assert_eq!(list["models"][0]["name"], "example-4");
    }
    let response = client
        .post(format!("{proxy}/system-one/v1/systemone"))
        .json(&json!({"model":"example-4"}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 401);
}

#[tokio::test]
#[ignore = "requires isolated HOME with one configured file model and Peta access"]
async fn peta_native_system_one() {
    let (defs, files) = crate::config::load_providers().unwrap();
    let model = files
        .values()
        .next()
        .unwrap()
        .models
        .keys()
        .next()
        .unwrap()
        .clone();
    let mut state = build_state_with_defs(defs).await;
    Arc::get_mut(&mut state).unwrap().file_providers = files;
    refresh_routes(&state).await.unwrap();
    for id in ["first", "second"] {
        state.api_key_cache.write().await.insert(
            format!("system_one:{}", hex_sha256(&format!("mb-{id}"))),
            id.into(),
        );
    }
    let proxy = spawn_proxy(state.clone()).await;
    let credentials = state.file_providers.values().next().unwrap().credentials.as_ref().unwrap();
    let mut previous = None;
    for id in ["first", "second"] {
        let response = http().post(format!("{proxy}/system-one/v1/systemone"))
        .bearer_auth(format!("mb-{id}")).json(&serde_json::json!({
            "model":model, "state":"I have two cats.",
            "questions":{
                "pet":{"type":"choice","instructions":"Which pet do I have?","criteria":{"cat":"cats","dog":"dogs"}},
                "cats":{"type":"noul","instructions":"I have cats."},
                "count":{"type":"score","instructions":"How many cats do I have?","criteria":["zero","one","two","three"]}
            }
        })).send().await.unwrap();
        assert_eq!(response.status(), 200);
        let data = response.json::<serde_json::Value>().await.unwrap();
        assert!(data["model"].is_string());
        assert_eq!(data["answers"]["pet"]["choice"], "cat");
        assert!(data["answers"]["cats"]["noul"].as_f64().unwrap() > 0.5);
        assert!((data["answers"]["count"]["score"].as_f64().unwrap() - 2.0).abs() < 0.5);
        let current = credentials.gateway.lock().await.clone().unwrap();
        if let Some(first) = previous.replace(current.clone()) {
            assert!(Arc::ptr_eq(&first, &current));
        }
    }
}

#[tokio::test]
async fn peta_native_exchange_and_errors() {
    use serde_json::{json, Value};
    let server = MockServer::start().await;
    let (defs, files) = crate::config::parse_providers(&[json!({
        "id":"example","name":"Example","access_type":"file","adapter":"peta",
        "channels":[{"type":"system_one","base_url":"/v1"}],
        "models":{"Example-4":"Example model"},
        "app_id":"app","kid":"abc","peta_token":"private","herald_token":"herald",
        "auth_url":format!("{}/api-key/querykey",server.uri())
    })])
    .unwrap();
    let mut state = build_state_with_defs(defs).await;
    Arc::get_mut(&mut state).unwrap().file_providers = files;
    refresh_routes(&state).await.unwrap();
    state.api_key_cache.write().await.insert(
        format!("system_one:{}", hex_sha256(TEST_KEY)),
        "example".into(),
    );
    let proxy = spawn_proxy(state).await;
    let call = || {
        http()
            .post(format!("{proxy}/system-one/v1/systemone"))
            .bearer_auth(TEST_KEY)
            .json(&json!({"model":"example-4","assets":[],"questions":{},"state":"hello"}))
            .send()
    };
    Mock::given(method("POST")).and(path("/api-key/querykey"))
        .and(body_partial_json(json!({"keyName":"peta-abc","appId":"app","ip":"127.0.0.1",
            "token":"private","heraldToken":"herald"})))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"code":0,"data":{
            "endpoint":format!("{}/gateway/",server.uri()),"apikey":"secret","tags":{"riskLevel":"low"}
        }}))).expect(1).mount(&server).await;
    Mock::given(method("POST"))
        .and(path("/gateway/v1/systemone"))
        .and(header("Authorization", "Bearer secret"))
        .and(header("X-App-Id", "app"))
        .and(header("X-Peta-Key-Id", "peta-abc"))
        .and(header("riskLevel", "low"))
        .and(header("TypeSafe-Danger-Zone-Images", "true"))
        .and(body_partial_json(
            json!({"model":"Example-4","state":"hello"}),
        ))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"answers":{},"extra":"secret"})),
        )
        .expect(3)
        .mount(&server)
        .await;
    let (first, second) = tokio::join!(call(), call());
    assert_eq!(first.unwrap().status(), 200);
    assert_eq!(second.unwrap().status(), 200);
    let response = call().await.unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(
        response.json::<Value>().await.unwrap(),
        json!({"answers":{}})
    );
    server.verify().await;
    server.reset().await;
    Mock::given(path("/gateway/v1/systemone"))
        .respond_with(ResponseTemplate::new(401))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(path("/api-key/querykey"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"code":1,"message":"secret"})),
        )
        .expect(1)
        .mount(&server)
        .await;
    let response = call().await.unwrap();
    assert_eq!(response.status(), 502);
    assert!(!response.text().await.unwrap().contains("secret"));
}

#[tokio::test]
async fn model_lists_publish_saved_limits_after_upstream_changes() {
    use serde_json::json;
    let server = MockServer::start().await;
    let mut defs = vec![];
    let mut channels = vec![];
    use axum::response::IntoResponse;
    for (channel, entry) in [
        (
            "openai_chat",
            json!({"id":"shared","name":"Chat","context_length":128000,"top_provider":{"max_completion_tokens":4096}}),
        ),
        (
            "openai_responses",
            json!({"id":"shared","context_window":32000,"max_output_tokens":0}),
        ),
        (
            "anthropic",
            json!({"id":"shared","max_input_tokens":200000,"max_tokens":8192}),
        ),
    ] {
        Mock::given(method("GET"))
            .and(path(format!("/{channel}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"data":[entry]})))
            .mount(&server)
            .await;
        defs.push(json!({"type":channel,"base_url":server.uri(),"models_endpoint":format!("{}/{channel}",server.uri())}));
        channels.push(json!({"channel_type":channel,"is_enabled":true}));
    }
    let state = build_state_with_defs(
        serde_json::from_value(json!([{
            "id":"prov","name":"Prov","channels":defs
        }]))
        .unwrap(),
    )
    .await;
    let mut models = vec![];
    for ch in &channels {
        let channel = ch["channel_type"].as_str().unwrap();
        let found = crate::admin::provider_svc::fetch_models_from_api(
            &state.client,
            &state.provider_defs,
            "prov",
            channel,
            UPSTREAM_KEY,
        )
        .await
        .unwrap();
        let mut model = serde_json::to_value(&found[0]).unwrap();
        model["channel_type"] = json!(channel);
        model["model_name"] = json!("My model");
        if channel == "openai_chat" {
            assert_eq!(model["context_length"], 128000);
            model["context_length"] = json!(64000);
        }
        models.push(model);
    }
    let request = serde_json::from_value(json!({
        "api_key":UPSTREAM_KEY,"is_enabled":true,"channels":channels,"models":models
    }))
    .unwrap();
    let response = crate::router::admin::update_provider(
        axum::extract::State(state.clone()),
        axum::extract::Path("prov".into()),
        axum::Json(request),
    )
    .await
    .into_response();
    assert_eq!(response.status(), 200);
    let body: serde_json::Value = serde_json::from_slice(
        &axum::body::to_bytes(response.into_body(), 16384)
            .await
            .unwrap(),
    )
    .unwrap();
    let chat = body["models"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["channel_type"] == "openai_chat")
        .unwrap();
    assert_eq!(chat["context_length"], 64000);
    refresh_routes(&state).await.unwrap();
    crate::admin::provider_svc::probe_upstream_models(&state)
        .await
        .unwrap();
    refresh_routes(&state).await.unwrap();
    let base = spawn_proxy(state).await;
    for (endpoint, context) in [
        ("openai-chat", 64000),
        ("openai-responses", 32000),
        ("anthropic", 200000),
    ] {
        let body: serde_json::Value = http()
            .get(format!("{base}/{endpoint}/v1/models"))
            .bearer_auth(TEST_KEY)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let model = &body["data"][0];
        assert_eq!(
            model["id"],
            if endpoint == "anthropic" {
                "claude-shared"
            } else {
                "shared"
            }
        );
        if endpoint == "anthropic" {
            assert_eq!(model["max_input_tokens"], context);
            assert_eq!(model["max_tokens"], 8192);
            assert!(model.get("context_length").is_none());
        } else {
            assert_eq!(model["name"], "My model");
            assert_eq!(model["context_length"], context);
            if endpoint == "openai-chat" {
                assert_eq!(model["top_provider"]["max_completion_tokens"], 4096);
            } else {
                assert!(model.get("top_provider").is_none());
            }
        }
    }
}
