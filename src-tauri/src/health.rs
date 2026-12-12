//! 体检：用规则检查配置里常见的坑，不调用模型。
//!
//! 每条规则都是纯函数，输入是配置文件原文和用户在卡片上的选择，输出是问题列表。
//! 修复只引用已有的写入动作（重新写入 / 重建配置），这里不写任何文件。

use crate::claude_config::{
    KEY_AUTH_TOKEN, KEY_BASE_URL, KEY_DEFAULT_HAIKU, KEY_DEFAULT_OPUS, KEY_DEFAULT_SONNET,
    KEY_LEGACY_API_KEY, KEY_MODEL,
};
use crate::{codex_auth, codex_config};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    Error,
    Warn,
}

/// 问题行上的按钮。只能是已有的动作。
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Fix {
    /// 用卡片选中的 AI 密钥重新写入（apply_config）
    Rewrite,
    /// 备份后重建 Codex 最小配置（rebuild_minimal_config）
    Rebuild,
    /// 去密钥页
    Keys,
    /// 打开工具页的「更换模型」
    Model,
    /// 去设置页
    Settings,
    None,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Issue {
    pub id: &'static str,
    pub level: Level,
    pub text: String,
    pub fix: Fix,
}

fn issue(id: &'static str, level: Level, text: &str, fix: Fix) -> Issue {
    Issue { id, level, text: text.to_string(), fix }
}

/// 卡片上选的是哪类服务。决定哪些规则有意义：
/// 选了 AI 密钥时，启动流程本来就会重写地址，地址类问题不必提前报。
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Service {
    Current,
    Official,
    Ai,
}

#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Tool {
    Claude,
    Codex,
}

/// A stale launcher selection is not a rejected API key. Validate the local
/// selection before deciding whether a connection check can be skipped.
pub fn check_selected_profile(tool: Tool, profile: Option<&crate::state::Profile>, key: Option<&str>) -> Vec<Issue> {
    let Some(profile) = profile else {
        return vec![issue("S1", Level::Error, "所选密钥记录已不存在，请重新选择服务", Fix::Keys)];
    };
    if key.is_none_or(|k| k.trim().is_empty()) {
        return vec![issue("S2", Level::Error, "所选密钥缺少凭据，请补充密钥或重新选择服务", Fix::Keys)];
    }
    let supported = !profile.is_custom() || match tool {
        Tool::Codex => !profile.codex_base_url.trim().is_empty(),
        Tool::Claude => !profile.claude_base_url.trim().is_empty(),
    };
    if !supported {
        return vec![issue("S3", Level::Error, "所选密钥未配置此工具的服务地址，请重新选择服务", Fix::Keys)];
    }
    Vec::new()
}

/// 连接测试的结果（`/models`，不计费）
pub enum Connection {
    /// 连不上或超时
    Network,
    /// 服务端返回了非 2xx
    Http(u16),
    /// 成功，附带可用模型
    Ok(Vec<String>),
}

pub(crate) fn host(url: &str) -> Option<String> {
    let rest = url
        .trim()
        .strip_prefix("https://")
        .or_else(|| url.trim().strip_prefix("http://"))?;
    let h = rest.split('/').next()?.to_ascii_lowercase();
    (!h.is_empty()).then_some(h)
}

fn same_url(a: &str, b: &str) -> bool {
    a.trim().trim_end_matches('/') == b.trim().trim_end_matches('/')
}

/// 指向了网关的域名，但路径不对（最典型的就是 /v1 多了或少了）
fn wrong_gateway_path(current: &str, expected: &str) -> bool {
    host(current).is_some() && host(current) == host(expected) && !same_url(current, expected)
}

fn non_empty(env: Option<&Value>, key: &str) -> bool {
    env.and_then(|e| e.get(key))
        .is_some_and(|v| v.as_str().is_none_or(|s| !s.trim().is_empty()))
}

pub fn check_claude(text: Option<&str>, anthropic_base: &str, service: Service) -> Vec<Issue> {
    let mut out = Vec::new();
    let Some(text) = text.filter(|t| !t.trim().is_empty()) else {
        return out;
    };
    let value = match serde_json::from_str::<Value>(text) {
        Ok(v) if v.is_object() && v.get("env").is_none_or(|e| e.is_object()) => v,
        // 只有 env 坏了：可以备份后显式修复，其余设置原样保留
        Ok(v) if v.is_object() => {
            out.push(issue("C6", Level::Error, "Claude 配置的 env 不是对象，可备份后修复", Fix::Rebuild));
            return out;
        }
        _ => {
            out.push(issue("C1", Level::Error, "Claude 配置文件格式损坏，需手动修复", Fix::None));
            return out;
        }
    };
    if service == Service::Official {
        // 启动时会切回官方，AI 相关的配置问题都不再相关
        return out;
    }
    let env = value.get("env");
    let base = env.and_then(|e| e.get(KEY_BASE_URL)).and_then(|v| v.as_str());
    let on_gateway = base.is_some_and(|b| host(b).is_some() && host(b) == host(anthropic_base));

    if on_gateway
        && ![KEY_DEFAULT_OPUS, KEY_DEFAULT_SONNET, KEY_DEFAULT_HAIKU]
            .iter()
            .all(|k| non_empty(env, k))
    {
        out.push(issue("C2", Level::Error, "模型别名不全，切换模型会报 404", Fix::Rewrite));
    }
    if service == Service::Current {
        if base.is_some_and(|b| wrong_gateway_path(b, anthropic_base)) {
            out.push(issue("C3", Level::Error, "Claude 服务地址不对", Fix::Rewrite));
        }
        if on_gateway && non_empty(env, KEY_LEGACY_API_KEY) {
            out.push(issue("C4", Level::Warn, "同时设置了两种密钥，可能冲突", Fix::Rewrite));
        }
        // v0.2.11 之前写的配置没有这一项；「沿用当前配置」启动不会重写，只能靠这里提示修复
        if on_gateway && !crate::claude_config::discovery_enabled(text) {
            out.push(issue("C7", Level::Warn, "Claude Code 没有打开网关模型发现，/model 列表缺少网关上的其他模型", Fix::Rewrite));
        }
    }
    if let Some(message) = crate::claude_config::model_restriction(text) {
        out.push(issue("C8", Level::Warn, &message, Fix::None));
    }
    if value.get("apiKeyHelper").is_some()
        || [
            "CLAUDE_CODE_USE_BEDROCK",
            "CLAUDE_CODE_USE_VERTEX",
            "CLAUDE_CODE_USE_FOUNDRY",
        ]
        .iter()
        .any(|k| non_empty(env, k))
    {
        out.push(issue("C5", Level::Warn, "有其他认证方式，可能不生效", Fix::None));
    }
    out
}

/// D6：桌面版写了模型列表就不再自动发现，列表要和网关上这把密钥能用的 Claude 模型对得上。
/// `gateway`：网关目录里的 Claude 模型；读不到目录时由调用方传远程配置里的列表，`verified` 为 false。
/// 缺了网关上的模型 → 菜单里看不到；`verified` 时还查列表里网关已不提供的 Claude 模型 → 选了会 404。
/// 列表为空（交给桌面版自动发现）时不报。
pub fn check_desktop_menu(written: &[String], gateway: &[String], verified: bool) -> Option<Issue> {
    if written.is_empty() {
        return None;
    }
    let has = |list: &[String], m: &str| list.iter().any(|x| x.trim() == m);
    let missing = gateway.iter().map(|m| m.trim()).any(|m| !m.is_empty() && !has(written, m));
    let stale = verified
        && written.iter().map(|m| m.trim()).any(|m| m.starts_with("claude-") && !has(gateway, m));
    match (missing, stale) {
        (false, false) => None,
        (true, false) => Some(issue("D6", Level::Warn, "Claude 桌面版的模型菜单缺少网关上的其他 Claude 模型", Fix::Rewrite)),
        _ => Some(issue("D6", Level::Warn, "Claude 桌面版的模型菜单和网关上的 Claude 模型不一致", Fix::Rewrite)),
    }
}

/// Claude 桌面版的第三方推理配置（它不读 settings.json，规则单独一套）。
/// `restart_pending` 表示改写此配置前的桌面主进程仍在运行。
/// `official_chosen`：用户在桌面版里选了 Claude.ai 官方登录。这是用户的选择、不算故障：
/// 不报问题，用 API 启动时由启动流程弹窗确认切换。
pub fn check_claude_desktop(
    text: Option<&str>,
    anthropic_base: &str,
    service: Service,
    restart_pending: bool,
    official_chosen: bool,
    extra_models: &[String],
) -> Vec<Issue> {
    let mut out = Vec::new();
    let Some(text) = text.filter(|t| !t.trim().is_empty()) else {
        return out;
    };
    let Some(c) = crate::claude_desktop::current(text) else {
        out.push(issue("D1", Level::Error, "Claude 桌面版配置文件格式损坏，需手动修复", Fix::None));
        return out;
    };
    if service == Service::Official {
        return out;
    }
    let on_gateway = c.provider.as_deref() == Some("gateway")
        && c.base_url.as_deref().is_some_and(|b| host(b).is_some() && host(b) == host(anthropic_base));
    if service == Service::Current && on_gateway {
        if c.base_url.as_deref().is_some_and(|b| wrong_gateway_path(b, anthropic_base)) {
            out.push(issue("D2", Level::Error, "Claude 桌面版服务地址不对", Fix::Rewrite));
        }
        if c.other_credentials || c.credential_kind.as_deref().is_some_and(|k| k != "static") {
            out.push(issue("D3", Level::Warn, "Claude 桌面版用了其他认证方式，可能不生效", Fix::Rewrite));
        }
        // 写了模型列表桌面版就不再自动发现：列表里缺的网关模型菜单里看不到。
        // 老版本写的配置只有默认和别名模型，「沿用当前配置」启动不会重写，只能靠这里提示修复
        out.extend(check_desktop_menu(&c.models, extra_models, false));
    }
    // 选了官方登录时重开也不会用这份配置，D4 的「重新打开」提示没有意义
    if restart_pending && !official_chosen {
        out.push(issue(
            "D4",
            Level::Warn,
            "Claude 桌面版还没重新打开，新配置尚未生效：请完全退出（包括托盘图标）后再打开",
            Fix::None,
        ));
    }
    out
}

/// Claude 桌面版当前在用的密钥与模型（只在指向网关时）。
/// 密钥被桌面版加密后读不出原文，`resolve_sealed` 按本工具的写入记录核对是哪一把。
pub fn current_claude_desktop(
    text: Option<&str>,
    anthropic_base: &str,
    resolve_sealed: impl Fn(&str, &crate::claude_desktop::Current) -> Option<String>,
) -> Option<CurrentSetup> {
    let c = crate::claude_desktop::current(text?)?;
    if c.provider.as_deref() != Some("gateway") {
        return None;
    }
    let base = c.base_url.as_deref()?;
    if host(base).is_none() || host(base) != host(anthropic_base) {
        return None;
    }
    let raw = c.api_key.clone()?;
    let key = if crate::claude_desktop::is_sealed(&raw) { resolve_sealed(&raw, &c)? } else { raw };
    Some(CurrentSetup {
        key,
        model: c.models.first().cloned().unwrap_or_default(),
        aliases: Vec::new(),
        desktop_menu: c.models,
    })
}

pub fn check_codex(text: Option<&str>, openai_base: &str, service: Service) -> Vec<Issue> {
    let mut out = Vec::new();
    let Some(text) = text.filter(|t| !t.trim().is_empty()) else {
        return out;
    };
    let doc = match codex_config::parse(text) {
        Ok(d) => d,
        Err(_) => {
            out.push(issue("X1", Level::Error, "Codex 配置文件格式损坏", Fix::Rebuild));
            return out;
        }
    };
    if service == Service::Official {
        return out;
    }
    if service == Service::Current
        && codex_config::current_pointing(text).is_some_and(|u| wrong_gateway_path(&u, openai_base))
    {
        out.push(issue("X2", Level::Error, "Codex 服务地址不对", Fix::Rewrite));
    }
    if doc.get("profile").is_some() {
        out.push(issue("X3", Level::Warn, "启用了 Codex profile，可能不生效", Fix::None));
    }
    out
}

pub const CLAUDE_ENV_VARS: &[&str] = &[
    "ANTHROPIC_BASE_URL",
    "ANTHROPIC_AUTH_TOKEN",
    "ANTHROPIC_API_KEY",
    "CLAUDE_CODE_USE_BEDROCK",
    "CLAUDE_CODE_USE_VERTEX",
    "CLAUDE_CODE_USE_FOUNDRY",
];

pub const CODEX_ENV_VARS: &[&str] = &[
    "OPENAI_API_KEY",
    "OPENAI_BASE_URL",
    "CODEX_API_KEY",
    "CODEX_ACCESS_TOKEN",
    "CODEX_ID_TOKEN",
    "CODEX_ID_TOKEN_FILE",
    "OPENAI_IDENTITY_TOKEN_FILE",
    "OPENAI_IDENTITY_TOKEN",
];

pub fn check_env(tool: Tool, is_set: impl Fn(&str) -> bool) -> Vec<Issue> {
    let vars = match tool {
        Tool::Claude => CLAUDE_ENV_VARS,
        Tool::Codex => CODEX_ENV_VARS,
    };
    if vars.iter().any(|v| is_set(v)) {
        vec![issue("E1", Level::Warn, "系统环境变量会覆盖这里的配置", Fix::None)]
    } else {
        Vec::new()
    }
}

pub fn check_connection(conn: &Connection, model: &str) -> Vec<Issue> {
    match conn {
        Connection::Network => vec![issue("K2", Level::Error, "连不上服务器", Fix::Settings)],
        Connection::Http(401 | 403) => {
            vec![issue("K1", Level::Error, "密钥无效或已停用", Fix::Keys)]
        }
        Connection::Http(_) => vec![issue("K4", Level::Warn, "服务暂时不可用，稍后再试", Fix::None)],
        Connection::Ok(models) => {
            let model = model.trim();
            if !model.is_empty() && !models.is_empty() && !models.iter().any(|m| m == model) {
                vec![issue("K3", Level::Error, "所选模型不可用，换一个", Fix::Model)]
            } else {
                Vec::new()
            }
        }
    }
}

/// 这个工具调用网关用的接口：Codex 走 Responses，Claude Code 走 Messages
pub fn required_endpoint(tool: Tool) -> &'static str {
    match tool {
        Tool::Codex => "responses",
        Tool::Claude => "messages",
    }
}

/// 模型在 /models 列表里，不代表这个工具用的接口上有渠道提供它。按网关目录核对；
/// 目录里没有这个模型、或不知道它支持哪些接口时不报（K3 已经管「不在列表里」）。
pub fn check_endpoint(tool: Tool, model: &str, catalog: &[crate::api::ModelInfo]) -> Vec<Issue> {
    let model = model.trim();
    let Some(info) = catalog.iter().find(|m| m.id == model) else {
        return Vec::new();
    };
    if info.endpoints.is_empty() || info.endpoints.iter().any(|e| e == required_endpoint(tool)) {
        return Vec::new();
    }
    let text = match tool {
        Tool::Codex => "所选模型不支持 Codex 使用的接口，换一个模型",
        Tool::Claude => "所选模型不支持 Claude Code 使用的接口，换一个模型",
    };
    vec![issue("K6", Level::Error, text, Fix::Model)]
}

/// 当前配置里实际在用的密钥和模型（只在指向网关时取）。
/// 「沿用当前配置」时用它测连接，才能发现配置里的模型这把密钥用不了。
pub struct CurrentSetup {
    pub key: String,
    pub model: String,
    /// (别名, 模型)，只有 Claude 有
    pub aliases: Vec<(&'static str, String)>,
    /// Claude 桌面版写入的整份模型列表（体检 D6 按网关目录核对）；其他工具为空
    pub desktop_menu: Vec<String>,
}

pub fn current_claude(text: Option<&str>, anthropic_base: &str) -> Option<CurrentSetup> {
    let v: Value = serde_json::from_str(text?).ok()?;
    let env = v.get("env")?;
    let s = |k: &str| env.get(k).and_then(|x| x.as_str()).map(str::trim).unwrap_or("").to_string();
    let base = s(KEY_BASE_URL);
    if host(&base).is_none() || host(&base) != host(anthropic_base) {
        return None;
    }
    let key = s(KEY_AUTH_TOKEN);
    (!key.is_empty()).then(|| CurrentSetup {
        key,
        model: s(KEY_MODEL),
        aliases: vec![
            ("opus", s(KEY_DEFAULT_OPUS)),
            ("sonnet", s(KEY_DEFAULT_SONNET)),
            ("haiku", s(KEY_DEFAULT_HAIKU)),
        ],
        desktop_menu: Vec::new(),
    })
}

pub fn current_codex(
    config: Option<&str>,
    auth: Option<&str>,
    openai_base: &str,
    provider_id: &str,
) -> Option<CurrentSetup> {
    let config = config?;
    let url = codex_config::current_pointing(config)?;
    if host(&url).is_none() || host(&url) != host(openai_base) {
        return None;
    }
    let key = codex_config::current_bearer_token(config, provider_id)
        .or_else(|| codex_auth::current_api_key(auth))
        .filter(|k| !k.trim().is_empty())?;
    Some(CurrentSetup {
        key,
        model: codex_config::current_model(config).unwrap_or_default(),
        aliases: Vec::new(),
        desktop_menu: Vec::new(),
    })
}

/// 别名指向的模型这把密钥用不了：/model opus 之类的切换会失败
pub fn check_aliases(conn: &Connection, aliases: &[(&str, &str)]) -> Vec<Issue> {
    let Connection::Ok(models) = conn else {
        return Vec::new();
    };
    if models.is_empty() {
        return Vec::new();
    }
    let missing: Vec<&str> = aliases
        .iter()
        .filter(|(_, m)| !m.trim().is_empty() && !models.iter().any(|a| a == m.trim()))
        .map(|(label, _)| *label)
        .collect();
    if missing.is_empty() {
        return Vec::new();
    }
    vec![issue(
        "K5",
        Level::Error,
        &format!("别名 {} 对应的模型不可用", missing.join("、")),
        Fix::Settings,
    )]
}

#[cfg(test)]
mod tests {
    use super::*;

    const CLAUDE_BASE: &str = "https://gateway.dkby.com";
    const CODEX_BASE: &str = "https://gateway.dkby.com/v1";

    fn ids(v: &[Issue]) -> Vec<&'static str> {
        v.iter().map(|i| i.id).collect()
    }

    #[test]
    fn unavailable_selection_is_not_a_successful_key_check() {
        let profile = crate::state::Profile::default();
        for tool in [Tool::Codex, Tool::Claude] {
            for key in [None, Some("fixture-key")] {
                let issues = check_selected_profile(tool, None, key);
                assert_eq!(ids(&issues), ["S1"]);
                assert_eq!(issues[0].level, Level::Error);
                assert_eq!(issues[0].fix, Fix::Keys);
            }
            for key in [None, Some(""), Some("  ")] {
                assert_eq!(ids(&check_selected_profile(tool, Some(&profile), key)), ["S2"]);
            }
            assert!(check_selected_profile(tool, Some(&profile), Some("fixture-key")).is_empty());
        }
    }

    #[test]
    fn selected_custom_profile_requires_the_requested_tools_endpoint() {
        let mut profile = crate::state::Profile { claude_base_url: "https://example.test".into(), ..Default::default() };
        assert_eq!(ids(&check_selected_profile(Tool::Codex, Some(&profile), Some("fixture-key"))), ["S3"]);
        assert!(check_selected_profile(Tool::Claude, Some(&profile), Some("fixture-key")).is_empty());
        profile.claude_base_url.clear();
        profile.codex_base_url = "https://example.test/v1".into();
        assert_eq!(ids(&check_selected_profile(Tool::Claude, Some(&profile), Some("fixture-key"))), ["S3"]);
        assert!(check_selected_profile(Tool::Codex, Some(&profile), Some("fixture-key")).is_empty());
    }

    fn claude(env: &str) -> String {
        format!(r#"{{"env":{env}}}"#)
    }

    const FULL: &str = r#"{"ANTHROPIC_BASE_URL":"https://gateway.dkby.com","ANTHROPIC_AUTH_TOKEN":"sk-x","ANTHROPIC_DEFAULT_OPUS_MODEL":"o","ANTHROPIC_DEFAULT_SONNET_MODEL":"s","ANTHROPIC_DEFAULT_HAIKU_MODEL":"h","CLAUDE_CODE_ENABLE_GATEWAY_MODEL_DISCOVERY":"1"}"#;

    fn desktop(provider: &str, url: &str, extra: &str) -> String {
        format!(r#"{{"inferenceProvider":"{provider}","inferenceGatewayBaseUrl":"{url}","inferenceGatewayApiKey":"sk-1"{extra}}}"#)
    }

    #[test]
    fn desktop_rules() {
        let ok = desktop("gateway", CLAUDE_BASE, r#","inferenceCredentialKind":"static""#);
        assert!(check_claude_desktop(Some(&ok), CLAUDE_BASE, Service::Current, false, false, &[]).is_empty());
        assert!(check_claude_desktop(None, CLAUDE_BASE, Service::Current, false, false, &[]).is_empty());
        assert_eq!(ids(&check_claude_desktop(Some("{x"), CLAUDE_BASE, Service::Ai, false, false, &[])), ["D1"]);
        let v1 = desktop("gateway", "https://gateway.dkby.com/v1", "");
        assert_eq!(ids(&check_claude_desktop(Some(&v1), CLAUDE_BASE, Service::Current, false, false, &[])), ["D2"]);
        // 选了 AI 密钥时启动会重写，地址问题不提前报
        assert!(check_claude_desktop(Some(&v1), CLAUDE_BASE, Service::Ai, false, false, &[]).is_empty());
        let helper = desktop("gateway", CLAUDE_BASE, r#","inferenceCredentialHelper":"x""#);
        assert_eq!(ids(&check_claude_desktop(Some(&helper), CLAUDE_BASE, Service::Current, false, false, &[])), ["D3"]);
        assert_eq!(ids(&check_claude_desktop(Some(&ok), CLAUDE_BASE, Service::Ai, true, false, &[])), ["D4"]);
        assert!(check_claude_desktop(Some(&ok), CLAUDE_BASE, Service::Official, true, false, &[]).is_empty());
        assert!(check_claude_desktop(Some(&ok), CLAUDE_BASE, Service::Current, true, true, &[]).is_empty());
        assert!(check_claude_desktop(Some(&ok), CLAUDE_BASE, Service::Ai, false, true, &[]).is_empty());
        assert!(check_claude_desktop(Some(&ok), CLAUDE_BASE, Service::Official, false, true, &[]).is_empty());
        let bedrock = desktop("bedrock", CLAUDE_BASE, "");
        assert!(check_claude_desktop(Some(&bedrock), CLAUDE_BASE, Service::Ai, false, true, &[]).is_empty());
    }

    /// v0.2.11 之前写的 CLI 配置没有打开网关模型发现：沿用当前配置时提示（C7），其他情况不报
    #[test]
    fn c7_gateway_model_discovery_missing() {
        let old = format!(r#"{{"env":{}}}"#, FULL.replace(r#","CLAUDE_CODE_ENABLE_GATEWAY_MODEL_DISCOVERY":"1""#, ""));
        assert_eq!(ids(&check_claude(Some(&old), CLAUDE_BASE, Service::Current)), ["C7"]);
        assert!(check_claude(Some(&old), CLAUDE_BASE, Service::Ai).is_empty());
        assert!(check_claude(Some(&old), CLAUDE_BASE, Service::Official).is_empty());
        let other = r#"{"env":{"ANTHROPIC_BASE_URL":"https://relay.example","ANTHROPIC_AUTH_TOKEN":"sk-x"}}"#;
        assert!(check_claude(Some(other), CLAUDE_BASE, Service::Current).is_empty());
    }

    /// 老版本只写了默认和别名模型：沿用当前配置时提示补上网关上的其他模型（D6）
    #[test]
    fn desktop_model_list_missing_gateway_models() {
        let extra = ["claude-fable-5-2".to_string(), "claude-sonnet-4-6".to_string()];
        let old = desktop("gateway", CLAUDE_BASE, r#","inferenceModels":["claude-opus-5-5","claude-sonnet-5-5"]"#);
        assert_eq!(ids(&check_claude_desktop(Some(&old), CLAUDE_BASE, Service::Current, false, false, &extra)), ["D6"]);
        let full = desktop("gateway", CLAUDE_BASE, r#","inferenceModels":["claude-fable-5-2","claude-opus-5-5","claude-sonnet-4-6"]"#);
        assert!(check_claude_desktop(Some(&full), CLAUDE_BASE, Service::Current, false, false, &extra).is_empty());
        // 没写列表 = 桌面版自己去网关发现，不缺；其他网关、切换到别的服务时不报
        let discover = desktop("gateway", CLAUDE_BASE, "");
        assert!(check_claude_desktop(Some(&discover), CLAUDE_BASE, Service::Current, false, false, &extra).is_empty());
        let other = desktop("gateway", "https://relay.example", r#","inferenceModels":["m"]"#);
        assert!(check_claude_desktop(Some(&other), CLAUDE_BASE, Service::Current, false, false, &extra).is_empty());
        assert!(check_claude_desktop(Some(&old), CLAUDE_BASE, Service::Official, false, false, &extra).is_empty());
    }

    /// 读到网关目录时按它核对：缺了要补，列着网关已关掉的 Claude 模型也要重写；非 Claude 的自定义名不管
    #[test]
    fn desktop_menu_follows_gateway_catalog() {
        let v = |xs: &[&str]| xs.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        let gateway = v(&["claude-fable-5-2", "claude-opus-5-5", "claude-sonnet-5", "claude-sonnet-5-5"]);
        let same = v(&["claude-opus-5-5", "claude-sonnet-5-5", "claude-fable-5-2", "claude-sonnet-5"]);
        assert!(check_desktop_menu(&same, &gateway, true).is_none());
        let missing = v(&["claude-opus-5-5", "claude-sonnet-5-5", "claude-fable-5-2"]);
        let issue = check_desktop_menu(&missing, &gateway, true).unwrap();
        assert_eq!((issue.id, issue.text.as_str()), ("D6", "Claude 桌面版的模型菜单缺少网关上的其他 Claude 模型"));
        let stale = v(&["claude-opus-5-5", "claude-sonnet-5-5", "claude-fable-5-2", "claude-sonnet-5", "claude-sonnet-4-6"]);
        let issue = check_desktop_menu(&stale, &gateway, true).unwrap();
        assert_eq!(issue.text, "Claude 桌面版的模型菜单和网关上的 Claude 模型不一致");
        // 只拿到远程配置列表（未核实）时不判「多余」；没写列表时交给桌面版自动发现
        assert!(check_desktop_menu(&stale, &v(&["claude-sonnet-5"]), false).is_none());
        assert!(check_desktop_menu(&[], &gateway, true).is_none());
        let custom = v(&["my-model", "claude-opus-5-5", "claude-sonnet-5-5", "claude-fable-5-2", "claude-sonnet-5"]);
        assert!(check_desktop_menu(&custom, &gateway, true).is_none());
    }

    #[test]
    fn reads_current_desktop_setup() {
        let plain = desktop("gateway", CLAUDE_BASE, r#","inferenceModels":["m1","m2"]"#);
        let c = current_claude_desktop(Some(&plain), CLAUDE_BASE, |_, _| None).unwrap();
        assert_eq!((c.key.as_str(), c.model.as_str()), ("sk-1", "m1"));
        let sealed = r#"{"inferenceProvider":"gateway","inferenceGatewayBaseUrl":"https://gateway.dkby.com","inferenceGatewayApiKey":"__sealed__:v1:AA"}"#;
        assert!(current_claude_desktop(Some(sealed), CLAUDE_BASE, |_, _| None).is_none());
        assert_eq!(current_claude_desktop(Some(sealed), CLAUDE_BASE, |_, _| Some("sk-w".into())).unwrap().key, "sk-w");
        // 未来的密文版本同样只能靠写入记录认出，不当作明文
        let v2 = sealed.replace("v1:", "v2:");
        assert!(current_claude_desktop(Some(&v2), CLAUDE_BASE, |_, _| None).is_none());
        assert_eq!(current_claude_desktop(Some(&v2), CLAUDE_BASE, |raw, _| raw.starts_with("__sealed__:v2:").then(|| "sk-w".into())).unwrap().key, "sk-w");
        let other = desktop("gateway", "https://relay.example", "");
        assert!(current_claude_desktop(Some(&other), CLAUDE_BASE, |_, _| Some("x".into())).is_none());
        let bedrock = desktop("bedrock", CLAUDE_BASE, "");
        assert!(current_claude_desktop(Some(&bedrock), CLAUDE_BASE, |_, _| None).is_none());
    }

    #[test]
    fn healthy_claude_has_no_issues() {
        assert!(check_claude(Some(&claude(FULL)), CLAUDE_BASE, Service::Current).is_empty());
        assert!(check_claude(None, CLAUDE_BASE, Service::Current).is_empty());
    }

    #[test]
    fn c1_broken_json() {
        let v = check_claude(Some("{ not json"), CLAUDE_BASE, Service::Ai);
        assert_eq!(ids(&v), ["C1"]);
        assert_eq!(v[0].fix, Fix::None);
        assert_eq!(ids(&check_claude(Some("[]"), CLAUDE_BASE, Service::Current)), ["C1"]);
    }

    #[test]
    fn c6_malformed_env_offers_backup_repair() {
        for text in [r#"{"env":1}"#, r#"{"env":null}"#, r#"{"env":[]}"#] {
            let v = check_claude(Some(text), CLAUDE_BASE, Service::Current);
            assert_eq!(ids(&v), ["C6"]);
            assert_eq!(v[0].fix, Fix::Rebuild);
        }
    }

    #[test]
    fn c2_missing_alias() {
        let t = claude(r#"{"ANTHROPIC_BASE_URL":"https://gateway.dkby.com","ANTHROPIC_DEFAULT_OPUS_MODEL":"o"}"#);
        assert_eq!(ids(&check_claude(Some(&t), CLAUDE_BASE, Service::Ai)), ["C2"]);
        // 老配置同时也没打开网关模型发现
        assert_eq!(ids(&check_claude(Some(&t), CLAUDE_BASE, Service::Current)), ["C2", "C7"]);
        // 切回官方时不提示
        assert!(check_claude(Some(&t), CLAUDE_BASE, Service::Official).is_empty());
        // 没指向网关时别名无所谓
        let other = claude(r#"{"ANTHROPIC_BASE_URL":"https://example.com"}"#);
        assert!(check_claude(Some(&other), CLAUDE_BASE, Service::Current).is_empty());
    }

    #[test]
    fn c3_extra_v1_only_when_keeping_current() {
        let t = claude(&FULL.replace("https://gateway.dkby.com\"", "https://gateway.dkby.com/v1\""));
        assert_eq!(ids(&check_claude(Some(&t), CLAUDE_BASE, Service::Current)), ["C3"]);
        // 选了 AI 密钥，启动时会重写地址
        assert!(check_claude(Some(&t), CLAUDE_BASE, Service::Ai).is_empty());
    }

    #[test]
    fn c4_legacy_api_key() {
        let t = claude(&FULL.replace('}', r#","ANTHROPIC_API_KEY":"sk-y"}"#));
        assert_eq!(ids(&check_claude(Some(&t), CLAUDE_BASE, Service::Current)), ["C4"]);
        assert!(check_claude(Some(&t), CLAUDE_BASE, Service::Ai).is_empty());
    }

    #[test]
    fn c5_other_auth() {
        let t = r#"{"apiKeyHelper":"x","env":{}}"#;
        assert_eq!(ids(&check_claude(Some(t), CLAUDE_BASE, Service::Ai)), ["C5"]);
        let t = claude(r#"{"CLAUDE_CODE_USE_BEDROCK":"1"}"#);
        assert_eq!(ids(&check_claude(Some(&t), CLAUDE_BASE, Service::Current)), ["C5"]);
    }

    #[test]
    fn x1_broken_toml() {
        let v = check_codex(Some("model = "), CODEX_BASE, Service::Official);
        assert_eq!(ids(&v), ["X1"]);
        assert_eq!(v[0].fix, Fix::Rebuild);
    }

    #[test]
    fn x2_missing_v1() {
        let t = "openai_base_url = \"https://gateway.dkby.com\"\n";
        assert_eq!(ids(&check_codex(Some(t), CODEX_BASE, Service::Current)), ["X2"]);
        assert!(check_codex(Some(t), CODEX_BASE, Service::Ai).is_empty());
        let ok = "openai_base_url = \"https://gateway.dkby.com/v1/\"\n";
        assert!(check_codex(Some(ok), CODEX_BASE, Service::Current).is_empty());
        // 指向别的服务不是我们的问题
        let other = "openai_base_url = \"https://example.com\"\n";
        assert!(check_codex(Some(other), CODEX_BASE, Service::Current).is_empty());
    }

    #[test]
    fn x3_profile() {
        let t = "profile = \"work\"\n";
        assert_eq!(ids(&check_codex(Some(t), CODEX_BASE, Service::Ai)), ["X3"]);
        assert!(check_codex(Some(t), CODEX_BASE, Service::Official).is_empty());
    }

    #[test]
    fn e1_env_override() {
        assert_eq!(ids(&check_env(Tool::Claude, |v| v == "ANTHROPIC_API_KEY")), ["E1"]);
        assert!(check_env(Tool::Codex, |v| v == "ANTHROPIC_API_KEY").is_empty());
        assert_eq!(ids(&check_env(Tool::Codex, |v| v == "OPENAI_BASE_URL")), ["E1"]);
    }

    #[test]
    fn k5_aliases_not_available() {
        let conn = Connection::Ok(vec!["claude-opus-5-5".into(), "claude-sonnet-5-5".into()]);
        let v = check_aliases(&conn, &[("opus", "claude-opus-4-8"), ("sonnet", "claude-sonnet-5-5"), ("haiku", "claude-haiku-4-5")]);
        assert_eq!(ids(&v), ["K5"]);
        assert_eq!(v[0].text, "别名 opus、haiku 对应的模型不可用");
        // 留空的别名不算；全都可用就不报
        assert!(check_aliases(&conn, &[("opus", "claude-opus-5-5"), ("haiku", "")]).is_empty());
        // 连接失败时由 K1/K2 报，这里不重复
        assert!(check_aliases(&Connection::Network, &[("opus", "x")]).is_empty());
        assert!(check_aliases(&Connection::Ok(vec![]), &[("opus", "x")]).is_empty());
    }

    #[test]
    fn reads_current_claude_setup() {
        let t = claude(r#"{"ANTHROPIC_BASE_URL":"https://gateway.dkby.com","ANTHROPIC_AUTH_TOKEN":"sk-x","ANTHROPIC_MODEL":"m","ANTHROPIC_DEFAULT_OPUS_MODEL":"o"}"#);
        let c = current_claude(Some(&t), CLAUDE_BASE).unwrap();
        assert_eq!((c.key.as_str(), c.model.as_str()), ("sk-x", "m"));
        assert_eq!(c.aliases[0], ("opus", "o".to_string()));
        assert_eq!(c.aliases[2], ("haiku", String::new()));
        // 不指向网关、没有密钥、文件损坏都不取
        assert!(current_claude(Some(&claude(r#"{"ANTHROPIC_BASE_URL":"https://x.com","ANTHROPIC_AUTH_TOKEN":"sk-x"}"#)), CLAUDE_BASE).is_none());
        assert!(current_claude(Some(&claude(r#"{"ANTHROPIC_BASE_URL":"https://gateway.dkby.com"}"#)), CLAUDE_BASE).is_none());
        assert!(current_claude(Some("{"), CLAUDE_BASE).is_none());
    }

    #[test]
    fn reads_current_codex_setup() {
        let cfg = "model = \"gpt-6-sol\"\nopenai_base_url = \"https://gateway.dkby.com/v1\"\n";
        let c = current_codex(Some(cfg), Some(r#"{"OPENAI_API_KEY":"sk-a"}"#), CODEX_BASE, "starnexus_keytool").unwrap();
        assert_eq!((c.key.as_str(), c.model.as_str()), ("sk-a", "gpt-6-sol"));
        assert!(current_codex(Some(cfg), None, CODEX_BASE, "starnexus_keytool").is_none());
        let other = "openai_base_url = \"https://api.openai.com/v1\"\n";
        assert!(current_codex(Some(other), Some(r#"{"OPENAI_API_KEY":"sk-a"}"#), CODEX_BASE, "starnexus_keytool").is_none());
    }

    #[test]
    fn connection_rules() {
        assert_eq!(ids(&check_connection(&Connection::Network, "m")), ["K2"]);
        assert_eq!(ids(&check_connection(&Connection::Http(401), "m")), ["K1"]);
        assert_eq!(ids(&check_connection(&Connection::Http(403), "m")), ["K1"]);
        assert_eq!(ids(&check_connection(&Connection::Http(503), "m")), ["K4"]);
        let models = Connection::Ok(vec!["a".into(), "b".into()]);
        assert_eq!(ids(&check_connection(&models, "c")), ["K3"]);
        assert!(check_connection(&models, "a").is_empty());
        assert!(check_connection(&models, "").is_empty());
        assert!(check_connection(&Connection::Ok(vec![]), "c").is_empty());
    }

    #[test]
    fn endpoint_mismatch_is_k6() {
        use crate::api::ModelInfo;
        let cat = vec![
            ModelInfo { id: "gpt-5.6-sol".into(), endpoints: vec!["chat.completions".into()] },
            ModelInfo { id: "gpt-6-sol".into(), endpoints: vec!["chat.completions".into(), "responses".into()] },
            ModelInfo { id: "claude-opus-5-5".into(), endpoints: vec!["messages".into()] },
            ModelInfo { id: "unknown".into(), endpoints: vec![] },
        ];
        assert_eq!(ids(&check_endpoint(Tool::Codex, "gpt-5.6-sol", &cat)), ["K6"]);
        assert!(check_endpoint(Tool::Codex, "gpt-6-sol", &cat).is_empty());
        assert_eq!(ids(&check_endpoint(Tool::Claude, "gpt-6-sol", &cat)), ["K6"]);
        assert!(check_endpoint(Tool::Claude, "claude-opus-5-5", &cat).is_empty());
        assert!(check_endpoint(Tool::Codex, "unknown", &cat).is_empty());
        assert!(check_endpoint(Tool::Codex, "not-listed", &cat).is_empty());
    }

}
