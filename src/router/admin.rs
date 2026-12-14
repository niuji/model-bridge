use axum::{
    extract::{Path, State},
    http::StatusCode,
    response::IntoResponse,
    Json,
};
use serde::Deserialize;
use sha2::Digest;
use std::sync::Arc;

use crate::{admin::provider_svc, admin::stats_svc, middleware::auth::KeyScope, state::AppState};

// ===== Provider handlers =====

pub async fn list_providers(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    match provider_svc::list_providers(&state.db, &state.provider_defs).await {
        Ok(providers) => {
            let mut value = serde_json::to_value(providers).unwrap();
            for item in value.as_array_mut().unwrap() {
                if super::subscription_admin::decorate(&state, item).await.is_err() {
                    return (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({"error":"failed to read authentication status"}))).into_response();
                }
            }
            Json(value).into_response()
        },
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({"error": e.to_string()})),
        )
            .into_response(),
    }
}

// ===== Settings =====

/// 返回代理服务对外的 base URL 与二进制版本号，供管理 UI 展示接入地址与页脚版本。
/// version 取自 CARGO_PKG_VERSION（编译期注入），永远与 `model-bridge --version` 一致。
pub async fn get_settings(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    Json(serde_json::json!({
        "proxy_base_url": state.proxy_base_url,
        "version": env!("CARGO_PKG_VERSION"),
        "request_log_enabled": *state.request_log_enabled.read().await,
        "request_log_dir": state.request_log_dir,
    }))
    .into_response()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateSettingsRequest {
    pub request_log_enabled: bool,
}

pub async fn update_settings(
    State(state): State<Arc<AppState>>,
    Json(req): Json<UpdateSettingsRequest>,
) -> impl IntoResponse {
    *state.request_log_enabled.write().await = req.request_log_enabled;
    Json(serde_json::json!({"request_log_enabled": req.request_log_enabled}))
}

pub async fn get_provider(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    match provider_svc::get_provider(&state.db, &state.provider_defs, &id).await {
        Ok(Some(provider)) => provider_response(&state, provider).await,
        Ok(None) => (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error": "provider not found"})),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({"error": e.to_string()})),
        )
            .into_response(),
    }
}

#[derive(Deserialize)]
pub struct UpdateProviderChannel {
    pub channel_type: String,
    pub is_enabled: bool,
}

#[derive(Deserialize)]
pub struct UpdateProviderModel {
    pub channel_type: String,
    pub model_id: String,
    pub model_name: String,
}

#[derive(Deserialize)]
pub struct UpdateProviderRequest {
    #[serde(flatten)]
    pub settings: crate::db::models::ProviderSettings,
    #[serde(default)]
    pub api_key: String,
    pub is_enabled: bool,
    pub channels: Vec<UpdateProviderChannel>,
    pub models: Vec<UpdateProviderModel>,
}

pub async fn update_provider(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(req): Json<UpdateProviderRequest>,
) -> impl IntoResponse {
    let Some(def) = state.provider_defs.iter().find(|d| d.id == id) else {
        return (StatusCode::NOT_FOUND, Json(serde_json::json!({"error":"provider not found"}))).into_response();
    };
    if def.access_type == crate::config::AccessType::File {
        return (StatusCode::BAD_REQUEST, Json(serde_json::json!({"error":"provider managed in user configuration"}))).into_response();
    }
    if def.access_type == crate::config::AccessType::Subscription &&
        (!req.api_key.is_empty() || req.settings.workspace_id.as_deref().is_some_and(|v| !v.is_empty()) || req.settings.cost_api_key.as_deref().is_some_and(|v| !v.is_empty())) {
        return (StatusCode::BAD_REQUEST, Json(serde_json::json!({"error":"subscription provider does not accept API Key settings"}))).into_response();
    }
    if def.channels.iter().any(|ch| {
        ch.channel_type == "system_one" && ch.base_url.contains("{workspace_id}")
    }) {
        let workspace = match req.settings.workspace_id.as_deref() {
            Some(value) => value.trim().to_owned(),
            None if req.is_enabled => match provider_svc::get_provider(&state.db, &state.provider_defs, &id).await {
                Ok(Some(provider)) => provider.workspace_id,
                Ok(None) => String::new(),
                Err(error) => return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!({"error": error.to_string()})),
                ).into_response(),
            },
            None => String::new(),
        };
        if (req.is_enabled || !workspace.is_empty()) && !provider_svc::valid_workspace_subdomain(&workspace) {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({"error": "请输入有效的 Workspace ID"})),
            ).into_response();
        }
    }
    let channels: Vec<(String, bool)> = req
        .channels
        .into_iter()
        .map(|c| (c.channel_type, c.is_enabled))
        .collect();

    let models: Vec<(String, String, String)> = req
        .models
        .into_iter()
        .map(|m| (m.channel_type, m.model_id, m.model_name))
        .collect();

    let result = if def.access_type == crate::config::AccessType::Subscription {
        provider_svc::update_subscription_provider(&state.db, &id, req.is_enabled, &channels, &models).await
    } else {
        provider_svc::update_provider(&state.db, &id, &req.api_key, req.is_enabled, &channels, &models, &req.settings).await
    };
    match result
    {
        Ok(()) => {
            if let Err(e) = provider_svc::refresh_routes(&state).await {
                tracing::error!("Failed to refresh routes: {}", e);
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!({"error": "配置已保存，但路由刷新失败；请重试保存以应用配置"})),
                ).into_response();
            }
            // 返回更新后的详情
            match provider_svc::get_provider(&state.db, &state.provider_defs, &id).await {
                Ok(Some(provider)) => provider_response(&state, provider).await,
                _ => (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!({"error": "failed to read updated provider"})),
                )
                    .into_response(),
            }
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({"error": e.to_string()})),
        )
            .into_response(),
    }
}

#[derive(Deserialize, Default)]
pub struct FetchModelsQuery {
    pub api_key: Option<String>,
    pub channel: Option<String>,
}

pub async fn fetch_provider_models(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    axum::extract::Query(query): axum::extract::Query<FetchModelsQuery>,
) -> impl IntoResponse {
    let api_key = match &query.api_key {
        Some(k) if !k.is_empty() => k.as_str(),
        _ => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({"error": "api_key is required"})),
            )
                .into_response();
        }
    };
    let channel = match &query.channel {
        Some(c) if !c.is_empty() => c.as_str(),
        _ => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({"error": "channel is required"})),
            )
                .into_response();
        }
    };
    match provider_svc::fetch_models_from_api(
        &state.client,
        &state.provider_defs,
        &id,
        channel,
        api_key,
    )
    .await
    {
        Ok(models) => {
            let result: Vec<serde_json::Value> = models
                .into_iter()
                .map(|(model_id, model_name)| {
                    serde_json::json!({ "model_id": model_id, "model_name": model_name })
                })
                .collect();
            Json(serde_json::json!({ "models": result })).into_response()
        }
        Err(e) => (
            StatusCode::BAD_GATEWAY,
            Json(serde_json::json!({"error": e.to_string()})),
        )
            .into_response(),
    }
}

pub async fn refresh_provider(
    State(state): State<Arc<AppState>>,
    Path(_id): Path<String>,
) -> impl IntoResponse {
    match provider_svc::refresh_routes(&state).await {
        Ok(_) => Json(serde_json::json!({"status": "ok"})).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({"error": e.to_string()})),
        )
            .into_response(),
    }
}

/// 返回该 provider 自上次查看以来的上游变更明细，并落地 baseline（打开即清零角标）。
pub async fn model_changes(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    match provider_svc::get_model_changes(&state.db, &id).await {
        Ok(channels) => Json(serde_json::json!({ "channels": channels })).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({"error": e.to_string()})),
        )
            .into_response(),
    }
}

/// 实时重探单个 provider 余额并返回最新快照。未配置 usage 或 provider 停用时 400；
/// fetch 失败不是 HTTP 错误——快照行以 status='error' 返回，前端据此展示错误态。
pub async fn refresh_balance(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    let Some(def) = state.provider_defs.iter().find(|d| d.id == id) else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error": "provider not found"})),
        )
            .into_response();
    };
    if def.usage.is_none() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "usage adapter not configured"})),
        )
            .into_response();
    }
    let config = match provider_svc::get_provider_config(&state.db, &id).await {
        Ok(config) => config,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": e.to_string()})),
            ).into_response();
        }
    };
    let is_enabled = config.as_ref().map(|c| c.is_enabled).unwrap_or(false);
    if !is_enabled {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "provider is disabled"})),
        )
            .into_response();
    }
    let api_key = config.as_ref().map(|c| c.api_key.clone()).unwrap_or_default();
    match crate::admin::balance_svc::probe_one(&state, def, &api_key).await {
        Ok(row) => Json(crate::db::models::BalanceSummary::from(row)).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({"error": e.to_string()})),
        )
            .into_response(),
    }
}

// ===== API Key handlers =====

#[derive(Deserialize)]
pub struct ApiKeyQuery {
    #[serde(default)]
    scope: KeyScope,
}

pub async fn list_api_keys(
    State(state): State<Arc<AppState>>,
    axum::extract::Query(query): axum::extract::Query<ApiKeyQuery>,
) -> impl IntoResponse {
    #[derive(sqlx::FromRow)]
    struct ApiKeyRow {
        id: String,
        api_key: String,
        name: Option<String>,
        is_enabled: bool,
        created_at: chrono::NaiveDateTime,
    }

    let rows = sqlx::query_as::<_, ApiKeyRow>(
        "SELECT id, api_key, name, is_enabled, created_at FROM api_keys WHERE proxy_scope = ? ORDER BY created_at DESC",
    )
    .bind(query.scope.as_str())
    .fetch_all(&state.db)
    .await;

    match rows {
        Ok(rows) => {
            let result: Vec<serde_json::Value> = rows
                .into_iter()
                .map(|k| {
                    let key_preview = mask_key(&crate::crypto::reveal(state.encryption_key.as_ref(), &k.api_key));
                    serde_json::json!({
                        "id": k.id,
                        "name": k.name,
                        "is_enabled": k.is_enabled,
                        "created_at": k.created_at.format("%Y-%m-%dT%H:%M:%SZ").to_string(),
                        "key_preview": key_preview,
                    })
                })
                .collect();
            Json(result).into_response()
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({"error": e.to_string()})),
        )
            .into_response(),
    }
}

pub(crate) fn mask_key(key: &str) -> String {
    if key.len() <= 10 {
        return key.to_string();
    }
    let body = key.strip_prefix("mb-").unwrap_or(key);
    if body.len() <= 7 {
        return key.to_string();
    }
    format!("mb-{}...{}", &body[..3], &body[body.len() - 4..])
}

#[derive(Deserialize)]
pub struct CreateApiKeyRequest {
    pub name: String,
    #[serde(default)]
    scope: KeyScope,
}

pub async fn create_api_key(
    State(state): State<Arc<AppState>>,
    Json(req): Json<CreateApiKeyRequest>,
) -> impl IntoResponse {
    let id = uuid::Uuid::new_v4().to_string();
    let raw_key = format!("mb-{}", uuid::Uuid::new_v4());
    let key_hash = sha2::Sha256::digest(raw_key.as_bytes());
    let key_hash_hex = format!("{:x}", key_hash);

    // 明文仅在创建时返回一次；落库的是加密后的密文（无 key 时退化为明文）。
    let sealed = crate::crypto::seal(state.encryption_key.as_ref(), &raw_key);

    let result = sqlx::query("INSERT INTO api_keys (id, key_hash, api_key, name, proxy_scope) VALUES (?, ?, ?, ?, ?)")
        .bind(&id)
        .bind(&key_hash_hex)
        .bind(&sealed)
        .bind(&req.name)
        .bind(req.scope.as_str())
        .execute(&state.db)
        .await;

    match result {
        Ok(_) => {
            crate::middleware::auth::refresh_api_key_cache(&state).await.ok();
            (
                StatusCode::CREATED,
                Json(serde_json::json!({
                    "id": id,
                    "name": req.name,
                    "key": raw_key,
                    "is_enabled": true,
                })),
            )
                .into_response()
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({"error": e.to_string()})),
        )
            .into_response(),
    }
}

pub async fn delete_api_key(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    match sqlx::query("DELETE FROM api_keys WHERE id = ?")
        .bind(&id)
        .execute(&state.db)
        .await
    {
        Ok(result) if result.rows_affected() > 0 => {
            crate::middleware::auth::refresh_api_key_cache(&state).await.ok();
            StatusCode::NO_CONTENT.into_response()
        },
        Ok(_) => (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error": "api key not found"})),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({"error": e.to_string()})),
        )
            .into_response(),
    }
}

pub async fn get_api_key(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    let result = sqlx::query_scalar::<_, String>("SELECT api_key FROM api_keys WHERE id = ?")
        .bind(&id)
        .fetch_optional(&state.db)
        .await;

    match result {
        Ok(Some(key)) => Json(serde_json::json!({ "key": crate::crypto::reveal(state.encryption_key.as_ref(), &key) })).into_response(),
        Ok(None) => (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error": "api key not found"})),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({"error": e.to_string()})),
        )
            .into_response(),
    }
}

#[derive(Deserialize)]
pub struct UpdateApiKeyRequest {
    pub name: Option<String>,
    pub is_enabled: Option<bool>,
}

/// 更新 API 密钥：可改名、可切换启用状态，两者亦可同时提交。
/// 仅在启用状态变更时刷新认证缓存（改名不影响鉴权）。
pub async fn update_api_key(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(req): Json<UpdateApiKeyRequest>,
) -> impl IntoResponse {
    let result = match (req.name, req.is_enabled) {
        (Some(name), Some(is_enabled)) => {
            sqlx::query("UPDATE api_keys SET name = ?, is_enabled = ? WHERE id = ?")
                .bind(name)
                .bind(is_enabled)
                .bind(&id)
                .execute(&state.db)
                .await
        }
        (Some(name), None) => sqlx::query("UPDATE api_keys SET name = ? WHERE id = ?")
            .bind(name)
            .bind(&id)
            .execute(&state.db)
            .await,
        (None, Some(is_enabled)) => {
            sqlx::query("UPDATE api_keys SET is_enabled = ? WHERE id = ?")
                .bind(is_enabled)
                .bind(&id)
                .execute(&state.db)
                .await
        }
        (None, None) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({"error": "no fields to update"})),
            )
                .into_response();
        }
    };

    match result {
        Ok(res) if res.rows_affected() > 0 => {
            if req.is_enabled.is_some() {
                crate::middleware::auth::refresh_api_key_cache(&state).await.ok();
            }
            Json(serde_json::json!({ "status": "ok" })).into_response()
        }
        Ok(_) => (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error": "api key not found"})),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({"error": e.to_string()})),
        )
            .into_response(),
    }
}

// ===== Logs handlers =====

#[derive(Deserialize, Default)]
pub struct LogsQuery {
    #[serde(default)]
    pub scope: stats_svc::ProxyScope,
    #[serde(default = "default_page")]
    pub page: i64,
    #[serde(default = "default_page_size")]
    pub page_size: i64,
}

fn default_page() -> i64 { 1 }
fn default_page_size() -> i64 { 50 }

pub async fn stats_logs(
    State(state): State<Arc<AppState>>,
    axum::extract::Query(params): axum::extract::Query<LogsQuery>,
) -> impl IntoResponse {
    match stats_svc::get_logs(&state.db, params.page, params.page_size, state.encryption_key.as_ref(), params.scope).await {
        Ok(data) => Json(data).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({"error": e.to_string()})),
        )
            .into_response(),
    }
}

// ===== Stats handlers =====

pub async fn stats_overview(
    State(state): State<Arc<AppState>>,
    axum::extract::Query(params): axum::extract::Query<StatsQuery>,
) -> impl IntoResponse {
    match stats_svc::get_overview(&state.db, params.scope).await {
        Ok(stats) => Json(stats).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({"error": e.to_string()})),
        )
            .into_response(),
    }
}

pub async fn stats_models(
    State(state): State<Arc<AppState>>,
    axum::extract::Query(params): axum::extract::Query<StatsQuery>,
) -> impl IntoResponse {
    match stats_svc::get_model_stats(&state.db, params.scope).await {
        Ok(stats) => Json(stats).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({"error": e.to_string()})),
        )
            .into_response(),
    }
}

pub async fn stats_channel_usage(
    State(state): State<Arc<AppState>>,
    axum::extract::Query(params): axum::extract::Query<StatsQuery>,
) -> impl IntoResponse {
    match stats_svc::get_channel_usage(&state.db, params.scope).await {
        Ok(stats) => Json(stats).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({"error": e.to_string()})),
        ).into_response(),
    }
}

#[derive(Deserialize, Default)]
pub struct StatsQuery {
    #[serde(default)]
    pub scope: stats_svc::ProxyScope,
    #[serde(default = "default_days")]
    pub days: i64,
}

fn default_days() -> i64 {
    7
}

pub async fn stats_daily(
    State(state): State<Arc<AppState>>,
    axum::extract::Query(params): axum::extract::Query<StatsQuery>,
) -> impl IntoResponse {
    match stats_svc::get_daily_stats(&state.db, params.days, params.scope).await {
        Ok(stats) => Json(stats).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({"error": e.to_string()})),
        )
            .into_response(),
    }
}

pub async fn stats_hourly(
    State(state): State<Arc<AppState>>,
    axum::extract::Query(params): axum::extract::Query<StatsQuery>,
) -> impl IntoResponse {
    match stats_svc::get_hourly_stats(&state.db, params.scope).await {
        Ok(stats) => Json(stats).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({"error": e.to_string()})),
        )
            .into_response(),
    }
}

async fn provider_response(state: &AppState, provider: crate::db::models::ProviderDetail) -> axum::response::Response {
    let mut value = serde_json::to_value(provider).unwrap();
    match super::subscription_admin::decorate(state, &mut value).await {
        Ok(()) => Json(value).into_response(),
        Err(_) => (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({"error":"failed to read authentication status"}))).into_response(),
    }
}
