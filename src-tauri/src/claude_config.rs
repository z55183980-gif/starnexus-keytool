//! Claude Code CLI 的配置写入。
//!
//! 参照 cc-switch 的做法写 `~/.claude/settings.json` 的 `env` 块，
//! 但避开了它两个已知 bug：
//!   - issue #1790 / #1104：只写 BASE_URL + AUTH_TOKEN，漏了 ANTHROPIC_MODEL
//!   - issue #2525：把 key 写进 apiKey 字段却留空 env.ANTHROPIC_AUTH_TOKEN，导致 401
//!
//! 我们把三个键一次写齐，且只合并不覆盖。

use crate::error::{AppError, Result};
use serde::Serialize;
use serde_json::{Map, Value};

/// 我们管辖的 env 键，其余一律不碰
pub const KEY_BASE_URL: &str = "ANTHROPIC_BASE_URL";
pub const KEY_AUTH_TOKEN: &str = "ANTHROPIC_AUTH_TOKEN";
pub const KEY_MODEL: &str = "ANTHROPIC_MODEL";
/// 别名解析：用户在 Claude Code 里打 /model opus 时解析到哪个模型。
/// 不设的话会解析成 Anthropic 官方的模型 ID，网关没有就直接 404。
pub const KEY_DEFAULT_OPUS: &str = "ANTHROPIC_DEFAULT_OPUS_MODEL";
pub const KEY_DEFAULT_SONNET: &str = "ANTHROPIC_DEFAULT_SONNET_MODEL";
/// haiku 别名，同时也是后台杂事用的模型
pub const KEY_DEFAULT_HAIKU: &str = "ANTHROPIC_DEFAULT_HAIKU_MODEL";
/// 已废弃，官方文档标了 [DEPRECATED]，由 DEFAULT_HAIKU 取代。只清理不写入。
pub const KEY_DEPRECATED_SMALL_FAST: &str = "ANTHROPIC_SMALL_FAST_MODEL";
/// 走 x-api-key 头，给 Anthropic 官方 API 用。
/// 官方文档：和 AUTH_TOKEN 只能设一个，同时存在时谁生效取决于端点和版本。
pub const KEY_LEGACY_API_KEY: &str = "ANTHROPIC_API_KEY";
/// 让 `/model` 列表按网关的 `/v1/models` 补全（官方默认关）。不开的话列表只有客户端自带的
/// 几行，网关上的 Fable、旧版 Sonnet 等只能手打 `/model <id>`。
/// 官方默认关是怕共用密钥的网关把所有模型露给所有人；我们每人一把密钥，没有这个顾虑。
pub const KEY_GATEWAY_MODEL_DISCOVERY: &str = "CLAUDE_CODE_ENABLE_GATEWAY_MODEL_DISCOVERY";

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub enum SettingsState {
    Missing,
    Ok,
    /// 存在但 JSON 解析不了 —— 绝不写入
    Broken(String),
}

#[derive(Debug, Clone)]
pub struct ClaudeSettings {
    pub base_url: String,
    pub auth_token: String,
    pub model: String,
    /// opus / sonnet / haiku 三个别名各自解析到的网关模型，留空则不写该项
    pub opus_model: String,
    pub sonnet_model: String,
    pub haiku_model: String,
    /// 打开网关模型发现。第三方服务查询到可用目录时开启，查询失败时保留已有设置
    pub gateway_model_discovery: bool,
}

pub fn inspect(text: Option<&str>) -> SettingsState {
    let Some(t) = text else {
        return SettingsState::Missing;
    };
    if t.trim().is_empty() {
        return SettingsState::Missing;
    }
    match serde_json::from_str::<Value>(t) {
        Ok(v) if v.get("env").is_some_and(|env| !env.is_object()) => SettingsState::Broken("settings.json 的 env 必须是对象".into()),
        Ok(v) if v.is_object() => SettingsState::Ok,
        Ok(_) => SettingsState::Broken("settings.json 顶层不是对象".into()),
        Err(e) => SettingsState::Broken(e.to_string()),
    }
}

/// 合并式写入：只动 env 里我们管的几个键。
///
/// 用户的 permissions、hooks、statusLine、model 等一律原样保留 ——
/// 这些东西丢了比配置失败更糟，用户往往察觉不到。
pub fn merge(text: Option<&str>, s: &ClaudeSettings) -> Result<String> {
    if let SettingsState::Broken(reason) = inspect(text) { return Err(AppError::JsonParse(reason)); }
    let mut root: Map<String, Value> = match text {
        Some(t) if !t.trim().is_empty() => serde_json::from_str::<Value>(t)
            .map_err(|e| AppError::JsonParse(e.to_string()))?
            .as_object()
            .cloned()
            .ok_or_else(|| AppError::JsonParse("settings.json 顶层不是对象".into()))?,
        _ => Map::new(),
    };

    let mut env: Map<String, Value> = root
        .get("env")
        .and_then(|v| v.as_object())
        .cloned()
        .unwrap_or_default();

    env.insert(KEY_BASE_URL.into(), Value::String(s.base_url.clone()));
    env.insert(KEY_AUTH_TOKEN.into(), Value::String(s.auth_token.clone()));
    // 模型留空（其他服务没选模型）就不写，由 Claude Code 用它自己的默认模型
    if s.model.trim().is_empty() {
        env.remove(KEY_MODEL);
    } else {
        env.insert(KEY_MODEL.into(), Value::String(s.model.clone()));
    }

    for (key, val) in [
        (KEY_DEFAULT_OPUS, &s.opus_model),
        (KEY_DEFAULT_SONNET, &s.sonnet_model),
        (KEY_DEFAULT_HAIKU, &s.haiku_model),
    ] {
        if val.trim().is_empty() {
            env.remove(key);
        } else {
            env.insert(key.into(), Value::String(val.clone()));
        }
    }

    if s.gateway_model_discovery {
        env.insert(KEY_GATEWAY_MODEL_DISCOVERY.into(), Value::String("1".into()));
    }

    // 废弃变量：留着不起作用，还会让人以为设置生效了
    env.remove(KEY_DEPRECATED_SMALL_FAST);
    // 和 AUTH_TOKEN 只能存在一个，否则谁生效不确定
    env.remove(KEY_LEGACY_API_KEY);

    root.insert("env".into(), Value::Object(env));

    serde_json::to_string_pretty(&Value::Object(root))
        .map_err(|e| AppError::JsonParse(e.to_string()))
}

/// `env` 不是对象时的显式修复：去掉损坏的 `env`，其余设置原样保留。
/// 只处理「顶层是对象、仅 env 损坏」；整份 JSON 解析不了仍须手动修复。调用方负责先备份。
pub fn without_malformed_env(text: Option<&str>) -> Result<String> {
    let t = text.filter(|t| !t.trim().is_empty())
        .ok_or_else(|| AppError::Other("settings.json 不存在或为空，请使用常规写入".into()))?;
    let mut root = serde_json::from_str::<Value>(t)
        .map_err(|e| AppError::JsonParse(format!("{e}。整份文件无法解析，请手动修复")))?
        .as_object()
        .cloned()
        .ok_or_else(|| AppError::JsonParse("settings.json 顶层不是对象，请手动修复".into()))?;
    if root.get("env").is_none_or(Value::is_object) {
        return Err(AppError::Other("settings.json 的 env 没有损坏，请刷新后使用常规写入".into()));
    }
    root.remove("env");
    serde_json::to_string_pretty(&Value::Object(root)).map_err(|e| AppError::JsonParse(e.to_string()))
}

/// 切回官方：只摘掉我们写的几个 env 键，其余一概不动
pub fn revert(text: Option<&str>) -> Result<Option<String>> {
    if let SettingsState::Broken(reason) = inspect(text) { return Err(AppError::JsonParse(reason)); }
    let Some(t) = text else { return Ok(None) };
    if t.trim().is_empty() {
        return Ok(None);
    }

    let mut root: Map<String, Value> = serde_json::from_str::<Value>(t)
        .map_err(|e| AppError::JsonParse(e.to_string()))?
        .as_object()
        .cloned()
        .ok_or_else(|| AppError::JsonParse("settings.json 顶层不是对象".into()))?;

    if let Some(env) = root.get_mut("env").and_then(|v| v.as_object_mut()) {
        for k in [
            KEY_BASE_URL,
            KEY_AUTH_TOKEN,
            KEY_MODEL,
            KEY_DEFAULT_OPUS,
            KEY_DEFAULT_SONNET,
            KEY_DEFAULT_HAIKU,
            KEY_DEPRECATED_SMALL_FAST,
            KEY_GATEWAY_MODEL_DISCOVERY,
        ] {
            env.remove(k);
        }
        let empty = env.is_empty();
        if empty {
            root.remove("env");
        }
    }

    Ok(Some(
        serde_json::to_string_pretty(&Value::Object(root))
            .map_err(|e| AppError::JsonParse(e.to_string()))?,
    ))
}

pub fn discovery_enabled(text: &str) -> bool {
    serde_json::from_str::<Value>(text).ok().is_some_and(|root| {
        let value = &root["env"][KEY_GATEWAY_MODEL_DISCOVERY];
        value == "1" || value == "true" || value == true || value == 1
    })
}

/// availableModels 是用户策略，只提示冲突，不重写名单。
pub fn model_restriction(text: &str) -> Option<String> {
    let root: Value = serde_json::from_str(text).ok()?;
    let policy = root.get("availableModels")?;
    let Some(entries) = policy.as_array().filter(|list| list.iter().all(Value::is_string)) else {
        return Some("Claude Code 的 availableModels 应为模型名称数组，请检查 settings.json".into());
    };
    if entries.is_empty() {
        return Some("Claude Code 的 availableModels 为空，限制切换模型，请检查 settings.json".into());
    }
    let env = &root["env"];
    let mut blocked = Vec::new();
    for (key, family) in [(KEY_MODEL, ""), (KEY_DEFAULT_OPUS, "opus"), (KEY_DEFAULT_SONNET, "sonnet"), (KEY_DEFAULT_HAIKU, "haiku")] {
        let Some(model) = env[key].as_str().map(str::trim).filter(|id| !id.is_empty()) else { continue };
        let id = model.to_ascii_lowercase();
        let allowed = entries.iter().filter_map(Value::as_str).any(|entry| {
            let entry = entry.trim().to_ascii_lowercase();
            if entry.is_empty() { return false; }
            if entry == id || entry == family { return true; }
            if matches!(entry.as_str(), "opus" | "sonnet" | "haiku") {
                let alias = match entry.as_str() {
                    "opus" => KEY_DEFAULT_OPUS,
                    "sonnet" => KEY_DEFAULT_SONNET,
                    _ => KEY_DEFAULT_HAIKU,
                };
                return id.split('-').any(|part| part == entry)
                    || env[alias].as_str().is_some_and(|name| name.eq_ignore_ascii_case(model));
            }
            id.strip_prefix(&entry).is_some_and(|suffix| suffix.starts_with('-') || suffix.starts_with('['))
        });
        if !allowed && !blocked.contains(&model) { blocked.push(model); }
    }
    (!blocked.is_empty()).then(|| format!("Claude Code 的 availableModels 可能限制以下模型：{}。请检查 settings.json", blocked.join("、")))
}

/// 读出当前指向，用于界面显示现状
pub fn current_base_url(text: &str) -> Option<String> {
    serde_json::from_str::<Value>(text)
        .ok()?
        .get("env")?
        .get(KEY_BASE_URL)?
        .as_str()
        .map(|s| s.to_string())
}

/// 读出当前生效的密钥，用来判断是哪一把
pub fn current_auth_token(text: &str) -> Option<String> {
    serde_json::from_str::<Value>(text)
        .ok()?
        .get("env")?
        .get(KEY_AUTH_TOKEN)?
        .as_str()
        .map(|s| s.to_string())
}

pub fn current_model(text: &str) -> Option<String> {
    serde_json::from_str::<Value>(text)
        .ok()?
        .get("env")?
        .get(KEY_MODEL)?
        .as_str()
        .map(|s| s.to_string())
}

/// Claude Code 自己拼 `/v1/messages`，所以 base_url 要的是网关根，
/// 而 Codex 自己拼 `/responses`，要的是带 `/v1` 的。
/// 同一个网关两个工具地址不同 —— 这个由代码推导，绝不让用户手填。
pub fn derive_anthropic_base_url(openai_base_url: &str) -> String {
    let trimmed = openai_base_url.trim_end_matches('/');
    trimmed
        .strip_suffix("/v1")
        .unwrap_or(trimmed)
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s() -> ClaudeSettings {
        ClaudeSettings {
            base_url: "https://gateway.dkby.com".into(),
            auth_token: "sk-test".into(),
            model: "claude-opus-4-8".into(),
            opus_model: "claude-opus-4-8".into(),
            sonnet_model: "claude-sonnet-4-6".into(),
            haiku_model: "claude-haiku-4-5-20251001".into(),
            gateway_model_discovery: true,
        }
    }

    #[test]
    fn malformed_env_is_never_replaced() {
        for env in ["[]", "true", "null", "\"value\""] {
            let text = format!("{{\"env\":{env}}}");
            assert!(matches!(inspect(Some(&text)), SettingsState::Broken(_)));
            assert!(merge(Some(&text), &s()).is_err());
            assert!(revert(Some(&text)).is_err());
        }
    }
    #[test]
    fn malformed_env_repair_keeps_every_other_setting() {
        let text = r#"{"env":[1],"permissions":{"allow":["Bash(ls)"]},"model":"opus"}"#;
        let repaired = without_malformed_env(Some(text)).unwrap();
        let merged: Value = serde_json::from_str(&merge(Some(&repaired), &s()).unwrap()).unwrap();
        assert_eq!(merged["permissions"]["allow"][0], "Bash(ls)");
        assert_eq!(merged["model"], "opus");
        assert!(merged["env"].is_object());
        // 只修 env：整份坏掉、顶层不是对象、env 正常、文件不存在都拒绝
        for bad in [Some("{"), Some("[]"), Some(r#"{"env":{}}"#), Some("{}"), None] {
            assert!(without_malformed_env(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn derives_base_url_without_v1() {
        // （顺带）模型留空时不写 ANTHROPIC_MODEL，旧值也清掉
        let mut empty = s();
        empty.model = String::new();
        let merged = merge(Some(r#"{"env":{"ANTHROPIC_MODEL":"old"}}"#), &empty).unwrap();
        assert!(!merged.contains("ANTHROPIC_MODEL"));
        assert_eq!(
            derive_anthropic_base_url("https://gateway.dkby.com/v1"),
            "https://gateway.dkby.com"
        );
        assert_eq!(
            derive_anthropic_base_url("https://gateway.dkby.com/v1/"),
            "https://gateway.dkby.com"
        );
        // 本来就没有 /v1 的原样返回
        assert_eq!(
            derive_anthropic_base_url("https://gateway.dkby.com"),
            "https://gateway.dkby.com"
        );
        // 不能误伤路径里别处的 v1
        assert_eq!(
            derive_anthropic_base_url("https://gateway.dkby.com/v1/gw/v1"),
            "https://gateway.dkby.com/v1/gw"
        );
    }

    #[test]
    fn writes_all_three_keys() {
        // cc-switch issue #1790/#1104：漏写 ANTHROPIC_MODEL。我们必须三个都写。
        let out = merge(None, &s()).unwrap();
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["env"][KEY_BASE_URL], "https://gateway.dkby.com");
        assert_eq!(v["env"][KEY_AUTH_TOKEN], "sk-test");
        assert_eq!(v["env"][KEY_MODEL], "claude-opus-4-8");
        assert_eq!(v["env"][KEY_DEFAULT_OPUS], "claude-opus-4-8");
        assert_eq!(v["env"][KEY_DEFAULT_SONNET], "claude-sonnet-4-6");
        assert_eq!(v["env"][KEY_DEFAULT_HAIKU], "claude-haiku-4-5-20251001");
    }

    #[test]
    fn preserves_user_settings() {
        let original = r#"{
          "permissions": {"allow": ["Bash(npm run test:*)"]},
          "hooks": {"Stop": [{"matcher": "", "hooks": []}]},
          "statusLine": {"type": "command", "command": "mystatus"},
          "env": {"MY_OWN_VAR": "keepme"}
        }"#;
        let out = merge(Some(original), &s()).unwrap();
        let v: Value = serde_json::from_str(&out).unwrap();

        assert!(v["permissions"]["allow"].is_array(), "permissions 必须保留");
        assert!(v["hooks"]["Stop"].is_array(), "hooks 必须保留");
        assert_eq!(v["statusLine"]["command"], "mystatus");
        assert_eq!(v["env"]["MY_OWN_VAR"], "keepme", "用户自己的环境变量必须保留");
        assert_eq!(v["env"][KEY_BASE_URL], "https://gateway.dkby.com");
    }

    #[test]
    fn clears_legacy_api_key() {
        // cc-switch issue #2525：两个 key 并存导致 401
        let original = r#"{"env":{"ANTHROPIC_API_KEY":"sk-old"}}"#;
        let out = merge(Some(original), &s()).unwrap();
        let v: Value = serde_json::from_str(&out).unwrap();
        assert!(v["env"].get(KEY_LEGACY_API_KEY).is_none());
        assert_eq!(v["env"][KEY_AUTH_TOKEN], "sk-test");
    }

    #[test]
    fn omits_alias_when_empty() {
        let mut cfg = s();
        cfg.haiku_model = String::new();
        let out = merge(None, &cfg).unwrap();
        let v: Value = serde_json::from_str(&out).unwrap();
        assert!(v["env"].get(KEY_DEFAULT_HAIKU).is_none());
    }

    /// 回归：ANTHROPIC_SMALL_FAST_MODEL 已被官方标记废弃，
    /// 写了也不生效，还会让用户误以为设置成功。任何情况下都要清掉。
    #[test]
    fn strips_deprecated_small_fast_model() {
        let original = r#"{"env":{"ANTHROPIC_SMALL_FAST_MODEL":"claude-3-5-haiku-20241022"}}"#;
        let out = merge(Some(original), &s()).unwrap();
        let v: Value = serde_json::from_str(&out).unwrap();
        assert!(v["env"].get(KEY_DEPRECATED_SMALL_FAST).is_none());
        assert_eq!(v["env"][KEY_DEFAULT_HAIKU], "claude-haiku-4-5-20251001");
    }

    /// 别名要指向网关自己的模型，否则用户打 /model opus 会解析到官方 ID 而 404
    #[test]
    fn writes_alias_models() {
        let out = merge(None, &s()).unwrap();
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["env"][KEY_DEFAULT_OPUS], "claude-opus-4-8");
        assert_eq!(v["env"][KEY_DEFAULT_SONNET], "claude-sonnet-4-6");
        assert_eq!(v["env"][KEY_DEFAULT_HAIKU], "claude-haiku-4-5-20251001");
    }

    #[test]
    fn merge_is_idempotent() {
        let once = merge(None, &s()).unwrap();
        let twice = merge(Some(&once), &s()).unwrap();
        assert_eq!(once, twice);
    }

    #[test]
    fn revert_keeps_user_env() {
        let configured = merge(Some(r#"{"env":{"MY_OWN_VAR":"keepme"}}"#), &s()).unwrap();
        let out = revert(Some(&configured)).unwrap().unwrap();
        let v: Value = serde_json::from_str(&out).unwrap();

        assert!(v["env"].get(KEY_BASE_URL).is_none());
        assert!(v["env"].get(KEY_AUTH_TOKEN).is_none());
        assert_eq!(v["env"]["MY_OWN_VAR"], "keepme");
        assert!(v["env"].get(KEY_GATEWAY_MODEL_DISCOVERY).is_none());
    }

    /// StarNexus 网关打开模型发现，/model 列表才会出现 Fable 等客户端不自带的模型；
    /// 未确认支持时保留用户已有设置
    #[test]
    fn gateway_model_discovery_only_when_asked() {
        let v: Value = serde_json::from_str(&merge(None, &s()).unwrap()).unwrap();
        assert_eq!(v["env"][KEY_GATEWAY_MODEL_DISCOVERY], "1");

        let mut other = s();
        other.gateway_model_discovery = false;
        let v: Value = serde_json::from_str(&merge(None, &other).unwrap()).unwrap();
        assert!(v["env"].get(KEY_GATEWAY_MODEL_DISCOVERY).is_none());

        let own = r#"{"env":{"CLAUDE_CODE_ENABLE_GATEWAY_MODEL_DISCOVERY":"1"}}"#;
        let v: Value = serde_json::from_str(&merge(Some(own), &other).unwrap()).unwrap();
        assert_eq!(v["env"][KEY_GATEWAY_MODEL_DISCOVERY], "1");
    }

    #[test]
    fn model_policy_checks_aliases_and_preserves_user_restrictions() {
        let mut settings = s();
        settings.model = "claude-opus-4-8".into();
        settings.opus_model = settings.model.clone();
        settings.sonnet_model = "claude-sonnet-4-6".into();
        settings.haiku_model.clear();
        let allowed = merge(Some(r#"{"availableModels":["opus","claude-sonnet-4"]}"#), &settings).unwrap();
        assert_eq!(model_restriction(&allowed), None);
        let blocked = merge(Some(r#"{"availableModels":["sonnet"]}"#), &settings).unwrap();
        assert!(model_restriction(&blocked).unwrap().contains("claude-opus-4-8"));
        assert_eq!(serde_json::from_str::<Value>(&blocked).unwrap()["availableModels"], serde_json::json!(["sonnet"]));
        assert!(model_restriction(r#"{"availableModels":[]}"#).is_some());
        assert!(!discovery_enabled(r#"{"env":{"CLAUDE_CODE_ENABLE_GATEWAY_MODEL_DISCOVERY":"0"}}"#));
    }

    #[test]
    fn broken_json_detected() {
        assert!(matches!(
            inspect(Some("{not json")),
            SettingsState::Broken(_)
        ));
        assert_eq!(inspect(None), SettingsState::Missing);
        assert_eq!(inspect(Some(r#"{"a":1}"#)), SettingsState::Ok);
        assert!(merge(Some("{not json"), &s()).is_err());
    }
}
