mod admin;
mod config;
mod crypto;
mod db;
mod middleware;
mod providers;
mod router;
mod state;
mod update;

use clap::Parser;
use std::sync::Arc;

use crate::state::AppState;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // 初始化日志
    tracing_subscriber::fmt::init();

    // 解析命令行参数
    let cli = config::Cli::parse();
    match cli.command {
        Some(config::Command::RegisterUpdate) => return update::register(&cli),
        Some(config::Command::CheckUpdateInstall) => return update::check_install(),
        Some(config::Command::UpdateWorker) => {
            let cfg = config::load_config(&cli)?;
            return update::worker::run(update::installed_paths(&cli, &cfg)?).await;
        }
        None => {}
    }
    let app_config = config::load_config(&cli)?;
    // Read the update transaction before opening or migrating the database.
    let updates = update::Manager::bootstrap(&cli, &app_config)?;
    let stop = tokio_util::sync::CancellationToken::new();
    let background = tokio_util::task::TaskTracker::new();
    let usage_tasks = tokio_util::task::TaskTracker::new();

    // 初始化数据库
    use sqlx::sqlite::SqliteConnectOptions;
    use std::str::FromStr;
    let options = SqliteConnectOptions::from_str(&app_config.database.path)?
        .create_if_missing(true)
        .journal_mode(sqlx::sqlite::SqliteJournalMode::Wal)
        .busy_timeout(std::time::Duration::from_secs(5));
    let pool = sqlx::SqlitePool::connect_with(options).await?;

    // 执行迁移
    db::schema::run_migrations(&pool).await?;

    // 创建共享 HTTP 客户端（复用连接池）。禁用重定向：上游或被篡改的
    // base_url 不得通过 3xx 把请求导向内网地址（SSF 防护）。
    let client = reqwest::Client::builder()
        .pool_max_idle_per_host(20)
        .redirect(reqwest::redirect::Policy::none())
        .build()?;

    // 解析客户端 API key 的静态加密密钥（可选）
    let enc_raw = app_config
        .database
        .encryption_key
        .as_deref()
        .filter(|s| !s.trim().is_empty());
    let encryption_key = match enc_raw {
        Some(raw) => match crypto::parse_key(raw) {
            Some(key) => Some(key),
            None => {
                tracing::warn!(
                    "database.encryption_key is set but invalid (expected base64 of 32 bytes); client API keys will be stored in plaintext"
                );
                None
            }
        },
        None => {
            tracing::warn!(
                "database.encryption_key not set; client API keys are stored in plaintext. Set it to encrypt at rest."
            );
            None
        }
    };

    // admin 服务默认应绑定 loopback（admin API 无应用层鉴权）。若被显式放开则告警。
    if !matches!(app_config.admin.host.as_str(), "127.0.0.1" | "localhost" | "::1") {
        tracing::warn!(
            "admin server bound to '{}' — the admin API is unauthenticated. Bind to 127.0.0.1 unless you accept the risk.",
            app_config.admin.host
        );
    }

    // 构建应用状态
    let (provider_defs, file_providers) = config::load_providers()?;

    // 迁移期回填：schema 迁移把旧 provider_models 行的 channel_type 置空，
    // 这里按启发式（claude/anthropic 前缀或 [1M] → anthropic 通道，否则首个 openai 通道）补上。
    // 正常运行无空值时为 no-op。
    if let Err(e) =
        admin::provider_svc::backfill_model_channels(&pool, &provider_defs).await
    {
        if updates.validating() { return Err(e); }
        tracing::warn!("model channel backfill failed: {}", e);
    }

    // 代理服务对外的 base URL（供管理 UI「接入指南」使用）：host 归一为 localhost，scheme 取 http。
    let proxy_host = match app_config.proxy.host.as_str() {
        "0.0.0.0" | "::" | "" => "localhost",
        h => h,
    };
    let proxy_base_url = format!("http://{}:{}", proxy_host, app_config.proxy.port);

    let subscription = Arc::new(crate::providers::openai_subscription::SubscriptionService::new(pool.clone(), client.clone(), encryption_key));
    let state = Arc::new(AppState {
        subscription,
        admin_base_url: format!("http://localhost:{}", app_config.admin.port),
        updates: updates.clone(),
        usage_tasks: usage_tasks.clone(),
        request_log_enabled: tokio::sync::RwLock::new(false),
        request_log_dir: std::env::current_dir()?.join("request-logs"),
        openai_chat_routes: Arc::new(tokio::sync::RwLock::new(std::collections::HashMap::new())),
        openai_responses_routes: Arc::new(tokio::sync::RwLock::new(std::collections::HashMap::new())),
        anthropic_routes: Arc::new(tokio::sync::RwLock::new(std::collections::HashMap::new())),
        system_one_routes: Default::default(),
        file_providers,
        provider_defs,
        db: pool.clone(),
        client,
        api_key_cache: Arc::new(tokio::sync::RwLock::new(std::collections::HashMap::new())),
        encryption_key,
        proxy_base_url,
    });

    // 首次加载路由表
    if let Err(e) = admin::provider_svc::refresh_routes(&state).await {
        if updates.validating() { return Err(e); }
        tracing::warn!("Initial route refresh failed (no providers configured yet): {}", e);
    }

    // 首次加载 API Key 缓存
    if let Err(e) = middleware::auth::refresh_api_key_cache(&state).await {
        if updates.validating() { return Err(e); }
        tracing::warn!("Initial API key cache refresh failed: {}", e);
    }

    // 启动后台定时刷新
    let refresh_state = state.clone();
    // 至少 1 分钟，避免配置为 0 时退化为忙循环。
    let interval_min = app_config.bridge.refresh_interval_min.max(1);
    update::lifecycle::spawn_background(&background, updates.clone(), stop.clone(), async move {
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(
            interval_min * 60,
        ));
        loop {
            interval.tick().await;
            if let Err(e) = admin::provider_svc::refresh_routes(&refresh_state).await {
                tracing::error!("Scheduled route refresh failed: {}", e);
            }
            if let Err(e) = middleware::auth::refresh_api_key_cache(&refresh_state).await {
                tracing::error!("Scheduled API key cache refresh failed: {}", e);
            }
        }
    });

    // 启动后台上游模型探测（独立节奏，默认 1 天）。tokio::time::interval 首次 tick 立即触发→启动即播种快照。
    let probe_state = state.clone();
    let probe_interval_min = app_config.bridge.probe_interval_min.max(1);
    update::lifecycle::spawn_background(&background, updates.clone(), stop.clone(), async move {
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(probe_interval_min * 60));
        loop {
            interval.tick().await;
            if let Err(e) = admin::provider_svc::probe_upstream_models(&probe_state).await {
                tracing::error!("Scheduled upstream probe failed: {}", e);
            }
        }
    });

    // 启动后台 provider 余额探测（独立节奏，默认 10 分钟）。首次 tick 立即触发→启动即播种快照。
    let balance_state = state.clone();
    let balance_interval_min = app_config.bridge.balance_interval_min.max(1);
    update::lifecycle::spawn_background(&background, updates.clone(), stop.clone(), async move {
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(balance_interval_min * 60));
        loop {
            interval.tick().await;
            if let Err(e) = admin::balance_svc::probe_balances(&balance_state).await {
                tracing::error!("Scheduled balance probe failed: {}", e);
            }
        }
    });

    // 启动后台日志清理任务（每天一次）。
    let cleanup_state = state.clone();
    let retention_days = app_config.bridge.log_retention_days;
    if retention_days > 0 {
        update::lifecycle::spawn_background(&background, updates.clone(), stop.clone(), async move {
            // 首次 tick 延迟 5 分钟，避免与启动时的其他任务争抢。
            let mut interval = tokio::time::interval(std::time::Duration::from_secs(86_400));
            // 跳过首次立即 tick
            interval.tick().await;
            loop {
                interval.tick().await;
                match admin::stats_svc::prune_old_records(&cleanup_state.db, retention_days).await {
                    Ok(0) => {} // 无过期行，不记日志
                    Ok(n) => tracing::info!("pruned {} old usage_records (retention: {} days)", n, retention_days),
                    Err(e) => tracing::error!("failed to prune old usage_records: {}", e),
                }
            }
        });
    }

    // 构建路由
    let proxy_router = router::create_proxy_router(state.clone());
    let admin_router = router::create_admin_router(state);

    // 启动代理服务
    let proxy_addr = format!("{}:{}", app_config.proxy.host, app_config.proxy.port);
    let proxy_listener = tokio::net::TcpListener::bind(&proxy_addr).await?;
    tracing::info!("proxy service starting on {}", proxy_addr);

    // 启动管理服务
    let admin_addr = format!("{}:{}", app_config.admin.host, app_config.admin.port);
    let admin_listener = tokio::net::TcpListener::bind(&admin_addr).await?;
    tracing::info!("admin service starting on http://{}", admin_addr);

    updates.ready.store(true, std::sync::atomic::Ordering::Release);
    updates.watch_commit(stop.clone());
    updates.schedule(stop.clone()).await;
    let proxy_svc = axum::serve(proxy_listener, proxy_router)
        .with_graceful_shutdown(stop.clone().cancelled_owned());
    let admin_svc = axum::serve(admin_listener, admin_router)
        .with_graceful_shutdown(stop.clone().cancelled_owned());
    let drained = update::lifecycle::drain(
        std::future::IntoFuture::into_future(proxy_svc),
        std::future::IntoFuture::into_future(admin_svc),
        shutdown_signal(), stop, usage_tasks,
        std::time::Duration::from_secs(120),
    ).await;
    background.close();
    background.wait().await;
    // Timeout leaves usage tasks alive until runtime teardown; never claim a clean drain.
    drained?;
    pool.close().await;
    updates.record_drained()?;
    tracing::info!("model-bridge shut down gracefully");
    Ok(())
}

async fn shutdown_signal() {
    let ctrl_c = async {
        tokio::signal::ctrl_c()
            .await
            .expect("failed to install Ctrl+C handler");
    };

    #[cfg(unix)]
    let terminate = async {
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("failed to install signal handler")
            .recv()
            .await;
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {
            tracing::info!("Received SIGINT, shutting down...");
        }
        _ = terminate => {
            tracing::info!("Received SIGTERM, shutting down...");
        }
    }
}
