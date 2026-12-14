use axum::http::{HeaderMap, HeaderName, HeaderValue};
use clap::{Parser, Subcommand};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;

#[derive(Parser)]
#[command(name = "model-bridge", version)]
pub struct Cli {
    /// 配置文件路径
    #[arg(short, long, global = true, default_value = "model-bridge.toml")]
    pub config: PathBuf,
    #[command(subcommand)]
    pub command: Option<Command>,
}

#[derive(Subcommand)]
pub enum Command {
    #[command(hide = true)]
    UpdateWorker,
    #[command(hide = true)]
    RegisterUpdate,
    #[command(hide = true)]
    CheckUpdateInstall,
}

#[derive(Clone, Deserialize)]
pub struct AppConfig {
    pub proxy: ServerConfig,
    pub admin: ServerConfig,
    pub database: DatabaseConfig,
    pub bridge: BridgeConfig,
}

#[derive(Clone, Deserialize)]
pub struct ServerConfig {
    pub host: String,
    pub port: u16,
}

#[derive(Clone, Deserialize)]
pub struct DatabaseConfig {
    pub path: String,
    /// 客户端 mb- API key 的静态加密密钥（base64 编码的 32 字节）。
    /// 未配置时按明文存储（仅适用于 admin 仅暴露在 loopback 的受限场景）。
    #[serde(default)]
    pub encryption_key: Option<String>,
}

#[derive(Clone, Deserialize)]
pub struct BridgeConfig {
    /// 后台自动刷新模型列表间隔（分钟）
    pub refresh_interval_min: u64,
    /// 后台探测上游 /v1/models 的间隔（分钟），与路由刷新解耦。
    /// 默认 1440（1 天）。模型目录变化是天/周级，日频已足够。
    /// serde default 保证旧配置文件（无此字段）仍可解析为 1440。
    #[serde(default = "default_probe_interval_min")]
    pub probe_interval_min: u64,
    /// 日志保留天数。超过此天数的 usage_records 行将被自动清理。
    /// 设为 0 禁用自动清理。默认 730（2 年）。
    #[serde(default = "default_log_retention_days")]
    pub log_retention_days: u64,
    /// 后台探测 provider 余额的间隔（分钟）。默认 10。
    /// serde default 保证旧配置文件（无此字段）仍可解析。
    #[serde(default = "default_balance_interval_min")]
    pub balance_interval_min: u64,
}

/// `probe_interval_min` 的 serde 默认值：缺省时取 1 天，而非 u64::default()=0
/// （否则旧配置会让探测退化为每分钟一次）。
fn default_probe_interval_min() -> u64 {
    1440
}

fn default_log_retention_days() -> u64 {
    730
}

fn default_balance_interval_min() -> u64 {
    10
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AccessType {
    #[default]
    ApiKey,
    Subscription,
    File,
}

#[derive(Clone, Debug, Deserialize)]
pub struct ProviderDef {
    #[serde(default)]
    pub access_type: AccessType,
    #[serde(default)]
    pub adapter: Option<String>,
    pub id: String,
    pub name: String,
    /// 图标（emoji 或图片 URL）
    #[serde(default)]
    pub icon: Option<String>,
    #[serde(default)]
    pub console_url: Option<String>,
    #[serde(default)]
    pub channels: Vec<ChannelDef>,
    /// 余额查询适配声明（可选）：adapter 为内置实现名（见 balance_svc），params 为该 adapter 的自定义参数。
    /// 注意 ~/.mb/providers.json 对同 id provider 是浅合并：只写 usage 即可为内置 provider 增配余额查询
    /// （channels/name 等自动继承），显式 null 才移除字段。
    #[serde(default)]
    pub usage: Option<UsageDef>,
    /// 声明层校验错误（由 load_providers 派生，非 JSON 字段——serde(skip) 确保用户写了也不生效）。
    /// Some 时该 provider 被 refresh_routes 跳过，不建任何路由；DB 的 is_enabled 不受影响。
    #[serde(skip)]
    pub config_error: Option<String>,
}

/// 余额查询适配声明。params 接受哪些 key 由各 adapter 自行定义并严格校验（未知 key 报错）。
/// result/display 为声明式 http adapter（及未来用户扩展）服务，内置 adapter 忽略。
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct UsageDef {
    pub adapter: String,
    #[serde(default)]
    pub params: serde_json::Map<String, serde_json::Value>,
    /// 点路径，指向响应里余额相关 JSON 子对象；None = 整份响应。仅 http adapter 消费。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<String>,
    /// 前端展示模板（如 "¥{balance}"）；{path} 在落库载荷上做点路径取值。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct ChannelDef {
    #[serde(rename = "type")]
    pub channel_type: String,
    /// 转发请求的上游端点
    pub base_url: String,
    /// 拉取该通道模型列表的端点（不配置则该通道不支持「同步」）
    #[serde(default)]
    pub models_endpoint: Option<String>,
    /// 上游推理与模型同步共用，优先于客户端的同名请求头。
    #[serde(default, deserialize_with = "deserialize_channel_headers")]
    pub headers: HeaderMap,
}

fn deserialize_channel_headers<'de, D>(deserializer: D) -> Result<HeaderMap, D::Error>
where
    D: serde::Deserializer<'de>,
{
    use serde::de::Error;

    let values = HashMap::<String, String>::deserialize(deserializer)?;
    let mut headers = HeaderMap::try_with_capacity(values.len()).map_err(Error::custom)?;
    for (name, value) in values {
        let name = HeaderName::try_from(name.as_str()).map_err(Error::custom)?;
        if !crate::router::request_log::is_configurable_upstream_header(name.as_str()) {
            return Err(Error::custom(format!("通道不能配置请求头 {name}")));
        }
        let mut value = HeaderValue::try_from(value.as_str()).map_err(Error::custom)?;
        value.set_sensitive(true);
        if headers.try_insert(name.clone(), value).map_err(Error::custom)?.is_some() {
            return Err(Error::custom(format!("通道请求头重复: {name}")));
        }
    }
    Ok(headers)
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            proxy: ServerConfig {
                host: "127.0.0.1".to_string(),
                port: 10010,
            },
            admin: ServerConfig {
                host: "127.0.0.1".to_string(),
                port: 10020,
            },
            database: DatabaseConfig {
                path: "model-bridge.db".to_string(),
                encryption_key: None,
            },
            bridge: BridgeConfig {
                refresh_interval_min: 10,
                probe_interval_min: 1440,
                log_retention_days: 730,
                balance_interval_min: 10,
            },
        }
    }
}

pub fn load_config(cli: &Cli) -> anyhow::Result<AppConfig> {
    let config: AppConfig = if cli.config.exists() {
        let content = std::fs::read_to_string(&cli.config)?;
        toml::from_str(&content)?
    } else {
        AppConfig::default()
    };
    Ok(config)
}

/// 加载 Provider 定义：编译期内嵌的 providers.json + ~/.mb/providers.json 用户自定义合并。
/// 用户自定义中同 id 覆盖内置，新 id 追加。
/// 校验单个 provider 的 channel 声明：channel_type 必须唯一。
///
/// channel_type 是通道的唯一判别键——`provider_models` 行、`refresh_routes` 的通道↔模型配对、
/// `upstream_models` 快照都按它索引。同 type 出现两次时无从分辨模型归属哪一个：外层通道循环
/// 会把同一批模型处理两遍，令冲突计数翻倍（裸名 key 退化为限定名，客户端原请求名 404），
/// 两个 base_url 还会争抢同一个路由 key。故这类声明整体拒绝，不做部分接受。
pub fn validate_channel_types(def: &ProviderDef) -> Option<String> {
    if def.access_type == AccessType::Subscription
        && (def.adapter.as_deref() != Some("openai_chatgpt")
            || def.channels.len() != 1
            || def.channels[0].channel_type != "openai_responses"
            || def.channels[0].base_url != "https://chatgpt.com/backend-api/codex"
            || def.channels[0].models_endpoint.is_some())
    {
        return Some("订阅接入仅支持 openai_chatgpt 的官方 HTTPS Responses 通道".into());
    }
    if def.access_type == AccessType::ApiKey && def.adapter.is_some() {
        return Some("API Key 接入不支持订阅 adapter".into());
    }
    if def.access_type == AccessType::Subscription
        && def.channels.iter().any(|channel| !channel.headers.is_empty())
    {
        return Some("订阅接入不支持自定义请求头".into());
    }
    if def.access_type == AccessType::File
        && (def.adapter.as_deref() != Some("peta")
            || def.channels.len() != 1
            || def.channels[0].channel_type != "system_one"
            || !def.channels[0].base_url.strip_prefix("/v").is_some_and(|version| {
                !version.is_empty() && version.bytes().all(|c| c.is_ascii_digit())
            })
            || def.channels[0].models_endpoint.is_some()
            || !def.channels[0].headers.is_empty())
    {
        return Some("文件接入需要 peta 适配器和单个 System One 通道，版本路径形如 /v1".into());
    }
    let mut seen: Vec<&str> = Vec::new();
    let mut dups: Vec<&str> = Vec::new();
    for ch in &def.channels {
        let ct = ch.channel_type.as_str();
        if seen.contains(&ct) {
            if !dups.contains(&ct) {
                dups.push(ct);
            }
        } else {
            seen.push(ct);
        }
    }
    if dups.is_empty() {
        None
    } else {
        Some(format!("channel_type 重复: {}", dups.join(", ")))
    }
}

/// 加载 Provider 定义：编译期内嵌的 providers.json + ~/.mb/providers.json 用户自定义合并。
/// 用户自定义中同 id 浅合并覆盖（用户写的 key 赢，没写的继承内置；显式 null 才移除），新 id 追加。
/// 内置定义停在 Value 层参与合并——struct 层分不清「没写」和「写了个默认值」。
pub fn load_providers() -> anyhow::Result<(Vec<ProviderDef>, FileProviders)> {
    let builtin: Vec<serde_json::Value> = serde_json::from_str(include_str!("../providers.json"))?;

    // 用户文件可缺省；存在但读不出/JSON 语法坏 → warn 后弃用（内置定义照常生效）
    let user_values = match read_user_values() {
        Some(Ok(v)) => v,
        Some(Err(e)) => {
            tracing::warn!("failed to load user provider file ~/.mb/providers.json: {}", e);
            Vec::new()
        }
        None => Vec::new(),
    };

    parse_providers(&merge_user_defs(&builtin, user_values))
}

#[derive(Deserialize)]
pub struct PetaCredentials {
    pub app_id: String,
    pub kid: String,
    pub auth_url: String,
    pub peta_token: String,
    pub herald_token: String,
    #[serde(skip)]
    pub gateway: tokio::sync::Mutex<Option<std::sync::Arc<crate::state::PetaGateway>>>,
}

pub struct FileProvider {
    pub models: HashMap<String, String>,
    pub credentials: Option<PetaCredentials>,
}

pub type FileProviders = HashMap<String, FileProvider>;

// Keep credentials out of ProviderDef, which is debuggable and feeds admin responses.
pub fn parse_providers(values: &[serde_json::Value]) -> anyhow::Result<(Vec<ProviderDef>, FileProviders)> {
    let mut defs = mark_config_errors(defs_from_values(values)?);
    let mut files = FileProviders::new();
    for (def, entry) in defs.iter_mut().zip(values) {
        if def.access_type != AccessType::File {
            continue;
        }
        let file = FileProvider {
            models: serde_json::from_value(entry["models"].clone()).unwrap_or_default(),
            credentials: PetaCredentials::deserialize(entry).ok().filter(|creds| {
                [&creds.app_id, &creds.kid, &creds.peta_token, &creds.herald_token]
                    .iter()
                    .all(|value| !value.trim().is_empty())
                    && reqwest::Url::parse(creds.auth_url.trim())
                        .is_ok_and(|url| matches!(url.scheme(), "http" | "https"))
            }),
        };
        if file.models.is_empty() || file.models.keys().any(|id| id.trim().is_empty()) {
            def.config_error = Some("请在用户配置中声明模型 ID 和显示名称".into());
        }
        files.insert(def.id.clone(), file);
    }
    Ok((defs, files))
}

/// 读 ~/.mb/providers.json（文件可缺省）。存在但读不出/JSON 语法坏 → Err。
fn read_user_values() -> Option<anyhow::Result<Vec<serde_json::Value>>> {
    let path = dirs::home_dir()
        .map(|h| h.join(".mb").join("providers.json"))
        .filter(|p| p.exists())?;
    Some((|| -> anyhow::Result<Vec<serde_json::Value>> {
        let raw = std::fs::read_to_string(&path)?;
        Ok(serde_json::from_str(&raw)?)
    })())
}

fn defs_from_values(values: &[serde_json::Value]) -> anyhow::Result<Vec<ProviderDef>> {
    values
        .iter()
        .cloned()
        .map(|v| serde_json::from_value::<ProviderDef>(v).map_err(Into::into))
        .collect()
}

/// 先浅合并再校验，避免部分覆盖因缺少继承字段被误拒。校验失败时保留同 ID 的上一份有效定义。
fn merge_user_defs(
    builtin: &[serde_json::Value],
    user: Vec<serde_json::Value>,
) -> Vec<serde_json::Value> {
    let mut merged = builtin.to_vec();
    for (index, entry) in user.into_iter().enumerate() {
        let Some(id) = entry.get("id").and_then(|v| v.as_str()).filter(|id| !id.trim().is_empty()) else {
            tracing::warn!(index, "skipping ~/.mb/providers.json entry: expected a non-empty string id");
            continue;
        };
        let existing = merged.iter_mut().find(|p| p["id"] == id);
        let candidate = match existing.as_deref().and_then(|p| p.as_object()) {
            Some(base) => {
                let mut combined = base.clone();
                combined.extend(entry.as_object().unwrap().clone());
                serde_json::Value::Object(combined)
            }
            None => entry,
        };

        // Serde 的错误文本可能包含请求头或凭据原值，只记录条目位置和供应商 ID。
        if ProviderDef::deserialize(&candidate).is_err() {
            tracing::warn!(index, provider_id = %candidate["id"], "skipping invalid ~/.mb/providers.json entry");
            continue;
        }
        if let Some(previous) = existing {
            tracing::info!("user provider {} overrides existing definition", candidate["id"]);
            *previous = candidate;
        } else {
            tracing::info!("user provider {} added from ~/.mb/providers.json", candidate["id"]);
            merged.push(candidate);
        }
    }
    merged
}

/// 给每个 provider 打上声明层校验结果。必须在用户覆盖合并「之后」跑：
/// 同 id 的用户条目可能引入/替换 channels，只校验内建层会漏掉用户引入的重复。
fn mark_config_errors(mut providers: Vec<ProviderDef>) -> Vec<ProviderDef> {
    for def in &mut providers {
        def.config_error = validate_channel_types(def);
        if let Some(err) = &def.config_error {
            tracing::warn!(
                "provider '{}' has an invalid channel declaration ({}); it will be skipped from routing",
                def.id, err
            );
        }
    }
    providers
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn channel_headers_reject_invalid_and_gateway_managed_headers() {
        for headers in [
            serde_json::json!({"invalid name": "value"}),
            serde_json::json!({"x-test": "invalid\nvalue"}),
            serde_json::json!({"x-test": true}),
            serde_json::json!({"X-Test": "first", "x-test": "second"}),
            serde_json::json!({"Authorization": "secret"}),
        ] {
            let channel = serde_json::json!({
                "type": "openai_chat",
                "base_url": "https://example.com/v1",
                "headers": headers,
            });
            assert!(serde_json::from_value::<ChannelDef>(channel).is_err());
        }
    }

    #[test]
    fn access_type_defaults_and_subscription_constraints() {
        let default: ProviderDef = serde_json::from_str(r#"{"id":"x","name":"X"}"#).unwrap();
        assert_eq!(default.access_type, AccessType::ApiKey);
        assert!(serde_json::from_str::<ProviderDef>(r#"{"id":"x","name":"X","access_type":"unknown"}"#).is_err());
        let valid = serde_json::json!({"id":"s", "name":"S", "access_type":"subscription", "adapter":"openai_chatgpt",
            "channels":[{"type":"openai_responses", "base_url":"https://chatgpt.com/backend-api/codex"}]});
        let def: ProviderDef = serde_json::from_value(valid.clone()).unwrap();
        assert!(validate_channel_types(&def).is_none());
        for (path, value) in [
            ("/adapter", "other"),
            ("/channels/0/type", "openai_chat"),
            ("/channels/0/base_url", "http://chatgpt.com/backend-api/codex"),
            ("/channels/0/base_url", "https://chatgpt.com/backend-api/codex?redirect=evil"),
            ("/channels/0/base_url", "https://chatgpt.com.evil.example/backend-api/codex"),
        ] {
            let mut invalid = valid.clone();
            *invalid.pointer_mut(path).unwrap() = value.into();
            let def: ProviderDef = serde_json::from_value(invalid).unwrap();
            assert!(validate_channel_types(&def).is_some(), "{path}: {value}");
        }
    }

    #[test]
    fn subscription_rejects_untrusted_target() {
        let def: ProviderDef = serde_json::from_value(serde_json::json!({
            "id":"s", "name":"S", "access_type":"subscription", "adapter":"openai_chatgpt",
            "channels":[{"type":"openai_responses", "base_url":"https://evil.example/backend-api/codex"}]
        })).unwrap();
        assert!(mark_config_errors(vec![def])[0].config_error.is_some());
    }

    #[test]
    fn bridge_defaults_probe_interval_when_absent() {
        // 旧配置（无 probe_interval_min / balance_interval_min）应解析成功并取默认
        let cfg: BridgeConfig = toml::from_str("refresh_interval_min = 5\n").unwrap();
        assert_eq!(cfg.refresh_interval_min, 5);
        assert_eq!(cfg.probe_interval_min, 1440);
        assert_eq!(cfg.log_retention_days, 730);
        assert_eq!(cfg.balance_interval_min, 10);
    }

    fn def_with_channels(types: &[&str]) -> ProviderDef {
        ProviderDef {
            access_type: AccessType::ApiKey,
            adapter: None,
            id: "p".into(),
            name: "P".into(),
            icon: None,
            console_url: None,
            channels: types
                .iter()
                .map(|t| ChannelDef {
                    channel_type: (*t).into(),
                    base_url: "https://example.com/v1".into(),
                    models_endpoint: None,
                    headers: Default::default(),
                })
                .collect(),
            usage: None,
            config_error: None,
        }
    }

    #[test]
    fn distinct_channel_types_are_valid() {
        let d = def_with_channels(&["openai_chat", "openai_responses", "anthropic"]);
        assert_eq!(validate_channel_types(&d), None);
    }

    #[test]
    fn duplicate_channel_type_is_reported() {
        let d = def_with_channels(&["openai_chat", "openai_chat"]);
        assert_eq!(
            validate_channel_types(&d).as_deref(),
            Some("channel_type 重复: openai_chat")
        );
    }

    #[test]
    fn multiple_duplicate_channel_types_are_all_reported() {
        // 每个重复 type 只报一次（三个 openai_chat 不该报两遍），且顺序稳定
        let d = def_with_channels(&[
            "openai_chat",
            "anthropic",
            "openai_chat",
            "anthropic",
            "openai_chat",
        ]);
        assert_eq!(
            validate_channel_types(&d).as_deref(),
            Some("channel_type 重复: openai_chat, anthropic")
        );
    }

    #[test]
    fn no_channels_is_valid() {
        assert_eq!(validate_channel_types(&def_with_channels(&[])), None);
    }

    #[test]
    fn bridge_respects_explicit_probe_interval() {
        let cfg: BridgeConfig = toml::from_str("refresh_interval_min = 5\nprobe_interval_min = 30\n").unwrap();
        assert_eq!(cfg.probe_interval_min, 30);
    }

    #[test]
    fn bridge_respects_explicit_balance_interval() {
        let cfg: BridgeConfig =
            toml::from_str("refresh_interval_min = 5\nbalance_interval_min = 3\n").unwrap();
        assert_eq!(cfg.balance_interval_min, 3);
    }

    #[test]
    fn usage_def_parses_adapter_and_params() {
        let def: ProviderDef = serde_json::from_str(
            r#"{"id":"x","name":"X","usage":{"adapter":"deepseek","params":{"endpoint":"https://gw.example.com/user/balance"}}}"#,
        ).unwrap();
        let usage = def.usage.unwrap();
        assert_eq!(usage.adapter, "deepseek");
        assert_eq!(usage.params["endpoint"], "https://gw.example.com/user/balance");
    }

    #[test]
    fn usage_absent_is_none_and_params_default_empty() {
        let def: ProviderDef = serde_json::from_str(r#"{"id":"x","name":"X"}"#).unwrap();
        assert!(def.usage.is_none());
        let def: ProviderDef =
            serde_json::from_str(r#"{"id":"x","name":"X","usage":{"adapter":"openrouter"}}"#).unwrap();
        assert!(def.usage.unwrap().params.is_empty());
    }

    #[test]
    fn builtin_providers_json_parses_with_usage() {
        // providers.json 编译期内嵌；四家余额均以声明式 http adapter 预置 usage 块
        let defs: Vec<ProviderDef> = serde_json::from_str(include_str!("../providers.json")).unwrap();
        for id in ["deepseek", "kimi", "siliconflow", "openrouter"] {
            let usage = defs.iter().find(|d| d.id == id).unwrap().usage.as_ref().unwrap();
            assert_eq!(usage.adapter, "http", "{}", id);
            assert!(usage.result.is_some() && usage.display.is_some(), "{}", id);
        }
    }

    #[test]
    fn usage_def_parses_result_and_display() {
        let def: ProviderDef = serde_json::from_str(
            r#"{"id":"trip","name":"Trip","usage":{"adapter":"http","params":{"url":"https://gw.example.com/balance"},"result":"data","display":"¥{balance}"}}"#,
        ).unwrap();
        let usage = def.usage.unwrap();
        assert_eq!(usage.adapter, "http");
        assert_eq!(usage.result.as_deref(), Some("data"));
        assert_eq!(usage.display.as_deref(), Some("¥{balance}"));

        // 缺省时两者为 None，旧配置不受影响
        let def: ProviderDef =
            serde_json::from_str(r#"{"id":"x","name":"X","usage":{"adapter":"openrouter"}}"#).unwrap();
        let usage = def.usage.unwrap();
        assert!(usage.result.is_none());
        assert!(usage.display.is_none());
    }

    // ---- ~/.mb/providers.json 同 id 浅合并 ----

    fn builtin_values() -> Vec<serde_json::Value> {
        serde_json::from_str(
            r#"[
              {"id":"volcark","name":"火山方舟","icon":"volcark.svg",
               "channels":[{"type":"openai_chat","base_url":"https://ark.cn-beijing.volces.com/api/v3"}]},
              {"id":"deepseek","name":"DeepSeek","channels":[],
               "usage":{"adapter":"http","params":{"url":"https://api.deepseek.com/user/balance"}}}
            ]"#,
        )
        .unwrap()
    }

    #[test]
    fn override_inherits_missing_keys_and_overrides_present_ones() {
        // 只写 id + usage：name/icon/channels 继承内置，usage 采用用户值
        let user: Vec<serde_json::Value> = serde_json::from_str(
            r#"[{"id":"volcark","usage":{"adapter":"volcengine","params":{"access_key":"AKLT1"}}}]"#,
        )
        .unwrap();
        let merged = merge_user_defs(&builtin_values(), user);
        let volc = merged.iter().find(|v| v["id"] == "volcark").unwrap();
        assert_eq!(volc["name"], "火山方舟");
        assert_eq!(volc["channels"].as_array().unwrap().len(), 1);
        assert_eq!(volc["usage"]["adapter"], "volcengine");
        assert_eq!(volc["usage"]["params"]["access_key"], "AKLT1");
        // 合并结果须能反序列化成完整 ProviderDef（用户条目没写 name 也不缺字段）
        let def: ProviderDef = serde_json::from_value(volc.clone()).unwrap();
        assert_eq!(def.name, "火山方舟");
        assert_eq!(def.usage.unwrap().adapter, "volcengine");
    }

    #[test]
    fn override_replaces_channels_wholesale_and_removes_usage_via_null() {
        // channels 出现即整体替换（不做元素级合并）；usage 显式 null 才移除
        let user: Vec<serde_json::Value> = serde_json::from_str(
            r#"[{"id":"deepseek","channels":[{"type":"anthropic","base_url":"https://x.example.com"}],"usage":null}]"#,
        )
        .unwrap();
        let merged = merge_user_defs(&builtin_values(), user);
        let ds = merged.iter().find(|v| v["id"] == "deepseek").unwrap();
        assert_eq!(ds["channels"].as_array().unwrap().len(), 1);
        assert_eq!(ds["channels"][0]["type"], "anthropic");
        let def: ProviderDef = serde_json::from_value(ds.clone()).unwrap();
        assert!(def.usage.is_none());
    }

    #[test]
    fn new_id_entry_appended_intact() {
        let user: Vec<serde_json::Value> =
            serde_json::from_str(r#"[{"id":"trip","name":"Trip","channels":[]}]"#).unwrap();
        let merged = merge_user_defs(&builtin_values(), user);
        assert_eq!(merged.len(), 3);
        assert_eq!(merged[2]["id"], "trip");
    }

    #[test]
    fn invalid_user_entries_do_not_hide_other_providers() {
        use serde_json::json;
        let user = vec![
            json!({"id":"trip","name":"Trip"}),
            json!({"id":"broken","name":"Broken","access_type":"unknown"}),
            json!({"name":"Missing ID"}),
            json!({"id":42,"name":"Numeric ID"}),
            json!({"id":" ","name":"Blank ID"}),
            json!("not an object"),
            json!({"id":"volcark","name":"Override"}),
            json!({"id":"sdk","name":"SDK","access_type":"file","adapter":"peta",
                "channels":[{"type":"system_one","base_url":"/v1"}],
                "models":{"test":"Test"},"app_id":"example","kid":"example",
                "auth_url":"https://example.org/querykey","peta_token":"test","herald_token":"test"}),
        ];
        let merged = merge_user_defs(&builtin_values(), user);
        let (defs, files) = parse_providers(&merged).unwrap();
        let ids: Vec<_> = defs.iter().map(|def| def.id.as_str()).collect();
        assert_eq!(ids, ["volcark", "deepseek", "trip", "sdk"]);
        assert_eq!(defs[0].name, "Override");
        assert!(files["sdk"].credentials.is_some());
    }

    #[test]
    fn invalid_user_overrides_preserve_last_valid_definition() {
        use serde_json::json;
        let user = vec![
            json!({"id":"volcark","name":"Invalid override","channels":false}),
            json!({"id":"deepseek","name":"Valid override"}),
            json!({"id":"deepseek","name":"Invalid override","channels":[
                {"type":"openai_chat","base_url":"https://example.com","headers":{"Authorization":"secret"}}
            ]}),
            json!({"id":"added","name":"Added"}),
            json!({"id":"added","name":null}),
        ];
        let merged = merge_user_defs(&builtin_values(), user);
        let (defs, _) = parse_providers(&merged).unwrap();
        assert_eq!(defs[0].name, "火山方舟");
        assert_eq!(defs[0].channels.len(), 1);
        assert_eq!(defs[1].name, "Valid override");
        assert_eq!(defs[2].name, "Added");
    }
}
