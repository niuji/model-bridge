pub mod admin;
pub mod update;
pub mod models_list;
pub mod proxy;
pub(crate) mod request_log;
mod subscription_proxy;
mod peta;
mod subscription_admin;

#[cfg(test)]
mod proxy_route_tests;

use axum::{extract::Request, middleware, response::{Html, IntoResponse, Response}, Router};
use std::sync::Arc;

use crate::state::AppState;

/// 嵌入整个管理界面静态资源
static WEB_UI_DIR: include_dir::Dir<'static> =
    include_dir::include_dir!("$CARGO_MANIFEST_DIR/web/dist");

/// 构建代理路由（LLM 与 System One 端点均带 API Key 认证）
pub fn create_proxy_router(state: Arc<AppState>) -> Router {
    let openai_chat_router = Router::new()
        .route("/v1/{*path}", axum::routing::any(proxy::openai_chat_handler))
        .with_state(state.clone())
        .layer(middleware::from_fn_with_state(
            state.clone(),
            crate::middleware::auth::auth_middleware,
        ));

    let openai_responses_router = Router::new()
        .route("/v1/{*path}", axum::routing::any(proxy::openai_responses_handler))
        .with_state(state.clone())
        .layer(middleware::from_fn_with_state(
            state.clone(),
            crate::middleware::auth::auth_middleware,
        ));

    let anthropic_router = Router::new()
        .route("/v1/{*path}", axum::routing::any(proxy::anthropic_handler))
        .with_state(state.clone())
        .layer(middleware::from_fn_with_state(
            state.clone(),
            crate::middleware::auth::auth_middleware,
        ));

    let system_one_router = Router::new()
        .route("/v1/systemone", axum::routing::post(proxy::system_one_handler))
        .route("/v1/models", axum::routing::get(models_list::get_system_one_models))
        .with_state(state.clone())
        .layer(middleware::from_fn_with_state(
            state.clone(),
            crate::middleware::auth::auth_system_one,
        ));

    Router::new()
        .nest("/system-one", system_one_router)
        .nest("/openai-chat", openai_chat_router)
        .nest("/openai-responses", openai_responses_router)
        .nest("/anthropic", anthropic_router)
        .layer(middleware::from_fn_with_state(state, update::maintenance))
}

/// 构建管理路由（Admin API + Web 管理界面）
pub fn create_admin_router(state: Arc<AppState>) -> Router {
    let admin_api = Router::new()
        .route("/providers/{id}/subscription/login", axum::routing::post(subscription_admin::login))
        .route("/providers/{id}/subscription/login/{session}", axum::routing::get(subscription_admin::status).delete(subscription_admin::cancel))
        .route("/providers/{id}/subscription/login/{session}/callback", axum::routing::post(subscription_admin::callback))
        .route("/providers/{id}/subscription/account", axum::routing::delete(subscription_admin::logout))
        .route("/providers/{id}/models/query", axum::routing::post(subscription_admin::models))
        .route("/update", axum::routing::get(update::status))
        .route("/update/proxy", axum::routing::get(update::get_proxy).put(update::set_proxy))
        .route("/update/check", axum::routing::post(update::check))
        .route("/update/apply", axum::routing::post(update::apply))
        .route("/update/readiness", axum::routing::get(update::readiness))
        .route(
            "/providers",
            axum::routing::get(admin::list_providers),
        )
        .route(
            "/providers/{id}",
            axum::routing::get(admin::get_provider)
                .put(admin::update_provider),
        )
        .route(
            "/providers/{id}/fetch-models",
            axum::routing::get(admin::fetch_provider_models),
        )
        .route(
            "/providers/{id}/model-changes",
            axum::routing::get(admin::model_changes),
        )
        .route(
            "/providers/{id}/refresh",
            axum::routing::post(admin::refresh_provider),
        )
        .route(
            "/providers/{id}/balance/refresh",
            axum::routing::post(admin::refresh_balance),
        )
        .route(
            "/api-keys",
            axum::routing::get(admin::list_api_keys).post(admin::create_api_key),
        )
        .route(
            "/api-keys/{id}",
            axum::routing::get(admin::get_api_key)
                .put(admin::update_api_key)
                .delete(admin::delete_api_key),
        )
        .route("/settings", axum::routing::get(admin::get_settings).put(admin::update_settings))
        .route("/logs", axum::routing::get(admin::stats_logs))
        .route("/stats/overview", axum::routing::get(admin::stats_overview))
        .route("/channels/models", axum::routing::get(models_list::get_channel_models))
        .route("/stats/channels", axum::routing::get(admin::stats_channel_usage))
        .route("/stats/models", axum::routing::get(admin::stats_models))
        .route("/stats/daily", axum::routing::get(admin::stats_daily))
        .route("/stats/hourly", axum::routing::get(admin::stats_hourly))
        .with_state(state.clone());

    // 不加 CORS 层：admin API 无应用层鉴权，只靠 loopback 绑定保护。
    // 一旦回到 ACAO:*，任意网页都能跨源读走 /api/admin/api-keys/{id} 的完整 key
    // 与 /api/admin/providers/{id} 的上游 key——loopback 挡不住用户自己的浏览器。
    // SPA 生产同源、dev 走 vite 的 /api 代理，本就不需要跨源。
    Router::new()
        .nest("/api/admin", admin_api)
        .fallback(serve_ui)
        .layer(middleware::from_fn_with_state(state, update::maintenance))
}

async fn serve_ui(request: Request) -> Response {
    // API 路径返回 JSON 404
    if request.uri().path().starts_with("/api/") {
        return (
            axum::http::StatusCode::NOT_FOUND,
            [(axum::http::header::CONTENT_TYPE, "application/json")],
            r#"{"error":"not found"}"#,
        )
            .into_response();
    }

    let path = request.uri().path().trim_start_matches('/');
    let path = if path.is_empty() { "index.html" } else { path };

    // 尝试在嵌入的静态资源目录中查找文件
    if let Some(file) = WEB_UI_DIR.get_file(path) {
        let mime = mime_guess::from_path(path).first_or_octet_stream();
        let content = file.contents();
        return (
            [(axum::http::header::CONTENT_TYPE, mime.as_ref())],
            content.to_vec(),
        )
            .into_response();
    }

    // 其他路径返回 SPA 的 index.html（支持前端路由）
    if let Some(file) = WEB_UI_DIR.get_file("index.html") {
        Html(file.contents_utf8().unwrap_or("")).into_response()
    } else {
        Html("<!DOCTYPE html><html><body>UI not found</body></html>").into_response()
    }
}
