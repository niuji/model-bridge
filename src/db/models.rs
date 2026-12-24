use chrono::NaiveDateTime;
use serde::Serialize;
use sqlx::FromRow;

/// 用户对 Provider 的配置覆盖（DB 存储）
#[derive(Debug, Clone, FromRow)]
#[allow(dead_code)]
pub struct ProviderConfigRow {
    pub provider_id: String,
    pub api_key: String,
    pub is_enabled: bool,
    pub workspace_id: String,
    pub cost_api_key: String,
}

/// 缺省字段保留旧值；空字符串显式清空，兼容只切换启用状态的旧客户端。
#[derive(Default, serde::Deserialize)]
pub struct ProviderSettings {
    pub workspace_id: Option<String>,
    pub cost_api_key: Option<String>,
}

/// 用户对 Channel 的配置覆盖（DB 存储）
#[derive(Debug, Clone, FromRow, Serialize)]
pub struct ProviderChannelConfigRow {
    pub provider_id: String,
    pub channel_type: String,
    pub is_enabled: bool,
}

#[derive(Debug, Clone, FromRow, Serialize)]
pub struct ProviderModel {
    pub id: String,
    pub provider_id: String,
    /// 该模型所属通道（openai_chat / openai_responses / anthropic）
    pub channel_type: String,
    pub model_id: String,
    pub model_name: String,
    pub context_length: Option<i64>,
    pub max_output_tokens: Option<i64>,
}

#[derive(serde::Deserialize)]
pub struct UpdateProviderModel {
    pub channel_type: String,
    pub model_id: String,
    pub model_name: String,
    pub context_length: Option<i64>,
    pub max_output_tokens: Option<i64>,
}

/// 合并后的 Provider 详情（配置定义 + 用户覆盖）
#[derive(Debug, Clone, Serialize)]
pub struct ProviderDetail {
    pub id: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    pub api_key: String,
    pub workspace_id: String,
    pub has_cost_api_key: bool,
    pub is_enabled: bool,
    pub channels: Vec<ChannelDetail>,
    pub models: Vec<ProviderModel>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ChannelDetail {
    pub channel_type: String,
    pub base_url: String,
    /// 该通道拉取模型列表的端点（无则不支持「同步」）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub models_endpoint: Option<String>,
    pub is_enabled: bool,
    /// 该通道已配置的模型数（同一通道内 UNIQUE 去重后的计数）
    pub model_count: i64,
}

/// 合并后的 Provider 摘要（列表用，不含 api_key 和 models）
#[derive(Debug, Clone, Serialize)]
pub struct ProviderSummary {
    pub id: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub console_url: Option<String>,
    pub is_enabled: bool,
    pub has_cost_api_key: bool,
    pub channels: Vec<ChannelDetail>,
    /// 自上次打开"上游变更"弹窗以来的变化计数（baseline 为空/未查看过时为 None）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub drift: Option<DriftSummary>,
    /// 余额查询配置（来自定义层 usage 块；未配置则缺省）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage: Option<crate::config::UsageDef>,
    /// 最新余额快照（未探测过则缺省）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub balance: Option<BalanceSummary>,
    /// 声明层校验错误（channel_type 重复等）。Some 时该 provider 无任何路由，
    /// 前端据此在状态栏出警告图标、禁用卡片点击与启用开关。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub config_error: Option<String>,
}

#[derive(Debug, Clone, FromRow, Serialize)]
#[allow(dead_code)]
pub struct ApiKey {
    pub id: String,
    pub key_hash: String,
    pub name: String,
    pub is_enabled: bool,
    pub created_at: NaiveDateTime,
}

#[derive(Debug, Clone, FromRow, Serialize)]
#[allow(dead_code)]
pub struct UsageRecord {
    pub id: i64,
    pub api_key_id: Option<String>,
    pub model_id: String,
    pub provider_id: String,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cache_read_tokens: i64,
    pub cache_write_tokens: i64,
    pub latency_ms: i64,
    pub status: String,
    pub error_msg: Option<String>,
    pub client: Option<String>,
    pub created_at: NaiveDateTime,
}

#[derive(Debug, Serialize)]
pub struct DiscoveredModel {
    pub model_id: String,
    pub model_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_length: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_output_tokens: Option<i64>,
}

impl DiscoveredModel {
    pub fn new(id: &str, name: &str, model: &serde_json::Value) -> Self {
        let capacity = |values: &[&serde_json::Value]| {
            values.iter().find_map(|value| value.as_i64().filter(|n| *n > 0))
        };
        Self {
            model_id: id.into(),
            model_name: name.into(),
            context_length: capacity(&[
                &model["contextWindow"],
                &model["context_window"],
                &model["context_length"],
                &model["max_input_tokens"],
                &model["limit"]["context"],
                &model["top_provider"]["context_length"],
            ]),
            max_output_tokens: capacity(&[
                &model["maxOutputTokens"],
                &model["max_output_tokens"],
                &model["maxTokens"],
                &model["max_tokens"],
                &model["limit"]["output"],
                &model["top_provider"]["max_completion_tokens"],
            ]),
        }
    }
}

/// 上游快照中的一行（FromRow，仅取 diff 所需列）
#[derive(Debug, Clone, sqlx::FromRow, Serialize)]
pub struct UpstreamModelRow {
    pub provider_id: String,
    pub channel_type: String,
    pub model_id: String,
    pub model_name: String,
}

/// 模型条目（变更弹窗展示用）
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ModelEntry {
    pub model_id: String,
    pub model_name: String,
}

/// 单通道的上游变更（current 相对 baseline 的对称差）
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ChannelDrift {
    pub channel_type: String,
    pub added: Vec<ModelEntry>,
    pub removed: Vec<ModelEntry>,
}

/// 卡片角标用的变更计数
#[derive(Debug, Clone, Copy, Serialize)]
pub struct DriftSummary {
    pub new: i64,
    pub removed: i64,
}

/// provider 余额最新快照（一行一 provider；仅配置了 usage 的 provider 会有行）
#[derive(Debug, Clone, FromRow, Serialize)]
#[allow(dead_code)]
pub struct BalanceRow {
    pub provider_id: String,
    pub adapter: String,
    /// 'ok' | 'error'
    pub status: String,
    /// 最近一次成功探测的 adapter JSON 载荷（文本）；失败时保留旧值
    pub data: Option<String>,
    pub error_msg: Option<String>,
    /// 数据更新时间 RFC3339；失败不刷新。无成功数据时为首次失败时间。
    pub fetched_at: String,
}

/// 列表响应的余额摘要：data 解析为 JSON 对象（前端按 adapter 渲染）
#[derive(Debug, Clone, Serialize)]
pub struct BalanceSummary {
    pub adapter: String,
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_msg: Option<String>,
    pub fetched_at: String,
}

impl From<BalanceRow> for BalanceSummary {
    fn from(r: BalanceRow) -> Self {
        BalanceSummary {
            adapter: r.adapter,
            status: r.status,
            data: r.data.and_then(|s| serde_json::from_str(&s).ok()),
            error_msg: r.error_msg,
            fetched_at: r.fetched_at,
        }
    }
}
