use crate::{
    atomic::{self, TwoFileTxn},
    codex_config,
    codex_ownership::Ownership,
    commands::ApplyResult,
    error::{AppError, Result},
    launcher, paths,
};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

pub fn reference(text: &str) -> Option<String> {
    codex_config::parse(text)
        .ok()?
        .get("model_catalog_json")?
        .as_str()
        .map(str::to_owned)
}

fn read_models(bytes: &[u8]) -> Result<Vec<Value>> {
    let doc: Value = serde_json::from_slice(bytes)
        .map_err(|_| AppError::Other("Codex 模型目录不是有效的 JSON".into()))?;
    doc.get("models")
        .and_then(|v| v.as_array())
        .filter(|m| !m.is_empty())
        .cloned()
        .ok_or_else(|| AppError::Other("Codex 模型目录缺少 models 数组".into()))
}

fn visible(model: &Value) -> bool {
    model["visibility"] == "list" && model["supported_in_api"] != false
}

fn levels(model: &Value) -> Vec<String> {
    model["supported_reasoning_levels"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|e| e["effort"].as_str().map(str::to_owned))
        .collect()
}

fn probe(runtime: &Path, home: &Path, bundled: bool) -> Result<Vec<Value>> {
    let mut args = vec!["debug", "models"];
    if bundled {
        args.push("--bundled");
    }
    let mut cmd = launcher::cli_command(runtime, &args);
    cmd.env("CODEX_HOME", home).current_dir(home);
    let out = crate::process::output_limited(&mut cmd, Duration::from_secs(15), 16 * 1024 * 1024)?;
    if !out.status.success() {
        return Err(AppError::Other(
            "Codex 无法加载模型目录，请检查客户端版本".into(),
        ));
    }
    read_models(&out.stdout)
}

// Never run a probe against a broken live config or persist credentials in the probe.
struct ProbeHome(PathBuf);
impl ProbeHome {
    fn new() -> Result<Self> {
        let path = std::env::temp_dir().join(format!("starnexus-keytool-models-{}", atomic::unique_id()));
        fs::create_dir(&path)?;
        Ok(Self(path))
    }
}
impl Drop for ProbeHome {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[tauri::command]
pub async fn codex_efforts(desktop: bool) -> Result<BTreeMap<String, Vec<String>>> {
    crate::commands::blocking(move || {
        let home = ProbeHome::new()?;
        let models = probe(&launcher::codex_runtime(desktop)?, &home.0, true)?;
        Ok(models
            .iter()
            .filter(|m| visible(m))
            .filter_map(|m| Some((m["slug"].as_str()?.to_owned(), levels(m))))
            .collect())
    })
    .await
}

fn merge(models: &mut Vec<Value>, selected: &str, extras: &[String]) -> Result<Vec<String>> {
    let mut added = vec![];
    for id in std::iter::once(selected).chain(extras.iter().map(String::as_str)) {
        let id = id.trim();
        if id.is_empty() || models.iter().any(|m| m["slug"] == id) {
            continue;
        }
        let family = id.rsplit('-').next().unwrap_or(id);
        let candidates = || models.iter().filter(|m| visible(m));
        let template = candidates()
            .find(|m| {
                m["slug"]
                    .as_str()
                    .is_some_and(|s| s.rsplit('-').next() == Some(family))
            })
            .or_else(|| candidates().next())
            .ok_or_else(|| AppError::Other("缺少可用的 Codex 模型模板".into()))?;
        let mut model = template.clone();
        model["slug"] = id.into();
        let name = id
            .strip_prefix("gpt-")
            .map(|rest| {
                let words = rest.split('-').map(|word| {
                    let mut chars = word.chars();
                    chars
                        .next()
                        .map(|c| c.to_uppercase().collect::<String>() + chars.as_str())
                        .unwrap_or_default()
                });
                format!("GPT-{}", words.collect::<Vec<_>>().join("-"))
            })
            .unwrap_or_else(|| id.into());
        model["display_name"] = name.into();
        model["description"] = id.into();
        model["upgrade"] = Value::Null;
        model["availability_nux"] = Value::Null;
        if id == selected {
            model["priority"] = 0.into();
        }
        added.push(id.to_owned());
        models.push(model);
    }
    Ok(added)
}

fn path_for(name: &str) -> Result<PathBuf> {
    Ok(paths::codex_home()?.join(name))
}

pub fn ready(text: &str) -> bool {
    let Ok(doc) = codex_config::parse(text) else {
        return false;
    };
    if let Some(provider) = doc.get("model_provider").and_then(|v| v.as_str()) {
        if doc
            .get("model_providers")
            .and_then(|v| v.get(provider))
            .and_then(|v| v.get("wire_api"))
            .is_some_and(|v| v.as_str() != Some("responses"))
        {
            return false;
        }
    }
    let Some(id) = codex_config::current_model(text) else {
        return true;
    };
    reference(text)
        .and_then(|name| path_for(&name).ok())
        .and_then(|path| fs::read(path).ok())
        .and_then(|bytes| read_models(&bytes).ok())
        .is_some_and(|models| models.iter().any(|m| visible(m) && m["slug"] == id))
}

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

pub fn remove_owned(txn: &mut TwoFileTxn, ownership: &Ownership) -> Result<()> {
    if let Some(hash) = &ownership.catalog_hash {
        let path = paths::catalog_path()?;
        if let Some(bytes) = atomic::read_optional(&path)? {
            if digest(&bytes) == *hash {
                txn.stage(&path, Some(bytes), None);
            }
        }
    }
    Ok(())
}

pub fn stage(
    txn: &mut TwoFileTxn,
    ownership: &mut Ownership,
    config: &mut String,
    extras: Option<&[String]>,
    out: &mut ApplyResult,
) -> Result<()> {
    let selected = codex_config::current_model(config).unwrap_or_default();
    if selected.is_empty()
        && extras.is_none_or(|items| items.is_empty())
        && ownership.catalog_hash.is_none()
    {
        return Ok(());
    }
    let home = ProbeHome::new()?;
    let installed = launcher::codex_runtime(true).and_then(|runtime| {
        let models = probe(&runtime, &home.0, true)?;
        Ok((runtime, models))
    });
    let (runtime, mut models) = match installed {
        Ok(result) => result,
        Err(error) => {
            out.warnings.push(format!(
                "{error}。仅保存服务配置，安装或更新 Codex 后请重新同步模型目录"
            ));
            out.catalog_pending = true;
            return Ok(());
        }
    };
    let path = paths::catalog_path()?;
    let before = atomic::read_optional(&path)?;
    if before
        .as_ref()
        .is_some_and(|bytes| ownership.catalog_hash.as_ref() != Some(&digest(bytes)))
    {
        return Err(AppError::Other(
            "工具的模型目录已被手动修改，请先另存或移走 .starnexus-keytool-models.json".into(),
        ));
    }
    if let Some(name) = ownership.original_catalog(reference(config)) {
        let source = path_for(&name)?;
        if source != path {
            let bytes = fs::read(&source).map_err(|_| {
                AppError::Other("无法读取原有 model_catalog_json，请检查目录路径".into())
            })?;
            for custom in read_models(&bytes)? {
                if let Some(original) = models.iter_mut().find(|m| m["slug"] == custom["slug"]) {
                    *original = custom;
                } else {
                    models.push(custom);
                }
            }
        }
    }
    let previous = if extras.is_none() {
        out.warnings
            .push("网关模型列表暂时不可用，保留已有菜单并补充所选模型".into());
        before
            .as_deref()
            .map(read_models)
            .transpose()?
            .unwrap_or_default()
            .iter()
            .filter(|m| visible(m))
            .filter_map(|m| m["slug"].as_str().map(str::to_owned))
            .collect::<Vec<_>>()
    } else {
        vec![]
    };
    let added = merge(&mut models, &selected, extras.unwrap_or(&previous))?;
    if !added.is_empty() {
        out.warnings.push(format!(
            "{} 个新增模型沿用本机 Codex 兼容模板，实际能力由网关决定",
            added.len()
        ));
    }
    let bytes = serde_json::to_vec(&serde_json::json!({"models":models}))?;
    let sample = home.0.join("models.json");
    fs::write(&sample, &bytes)?;
    let mut check = toml_edit::DocumentMut::new();
    if !selected.is_empty() {
        check["model"] = toml_edit::value(&selected);
    }
    if let Some(effort) = codex_config::current_reasoning_effort(config) {
        check["model_reasoning_effort"] = toml_edit::value(effort);
    }
    check["model_catalog_json"] = toml_edit::value(sample.to_string_lossy().as_ref());
    fs::write(home.0.join("config.toml"), check.to_string())?;
    let effective = probe(&runtime, &home.0, false)?;
    if added.iter().any(|id| {
        !effective
            .iter()
            .any(|m| visible(m) && m["slug"] == id.as_str())
    }) {
        return Err(AppError::Other("Codex 未能加载新增模型，已取消写入".into()));
    }
    if !selected.is_empty() {
        let model = effective
            .iter()
            .find(|m| m["slug"] == selected && visible(m))
            .ok_or_else(|| AppError::Other(format!("Codex 未能加载模型 {selected}，已取消写入")))?;
        let supported = levels(model);
        if let Some(effort) = codex_config::current_reasoning_effort(config) {
            if !supported.is_empty() && !supported.contains(&effort) {
                return Err(AppError::Other(format!(
                    "{selected} 不支持 {effort}，请选择 {}",
                    supported.join(", ")
                )));
            }
        }
    }
    let mut doc = codex_config::parse(config)?;
    doc["model_catalog_json"] = toml_edit::value(path.to_string_lossy().as_ref());
    *config = doc.to_string();
    ownership.catalog_hash = Some(digest(&bytes));
    txn.stage(&path, before, Some(bytes));
    out.paths.push(path.to_string_lossy().into_owned());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn merge_preserves_native_models_and_deduplicates() {
        let native = json!({"slug":"gpt-6.2-astra","visibility":"list","supported_in_api":true,"context_window":1234});
        let mut models = vec![
            json!({"slug":"gpt-6-sol","visibility":"list"}),
            native.clone(),
        ];
        let id = "gpt-6.3-astra";
        assert_eq!(
            merge(&mut models, id, &[id.into(), " ".into()]).unwrap(),
            vec![id]
        );
        assert_eq!(models[1], native);
        assert_eq!(models[2]["display_name"], "GPT-6.3-Astra");
        assert_eq!(models[2]["context_window"], 1234);
        assert!(read_models(b"[]").is_err());
    }

    #[test]
    fn catalog_ownership_preserves_manual_edits() {
        let mut record = Ownership::default();
        let original = "model_catalog_json='user.json'";
        let managed = "model_catalog_json='managed.json'";
        record.record(true, original, managed);
        record.record(false, managed, managed);
        assert_eq!(
            reference(&record.restore_fields(managed).unwrap()).unwrap(),
            "user.json"
        );
        let edited = "model_catalog_json='edited.json'";
        assert_eq!(
            reference(&record.restore_fields(edited).unwrap()).unwrap(),
            "edited.json"
        );
    }

    #[test]
    #[ignore = "Requires an installed Codex runtime"]
    fn installed_runtime_loads_generated_catalog() {
        let home = paths::codex_home().unwrap();
        if std::env::var_os("STARNEXUS_CATALOG_TEST_HOME").as_deref() != Some(home.as_os_str()) {
            let sandbox = ProbeHome::new().unwrap();
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "codex_catalog::tests::installed_runtime_loads_generated_catalog",
                    "--ignored",
                    "--nocapture",
                ])
                .env("CODEX_HOME", &sandbox.0)
                .env("STARNEXUS_CATALOG_TEST_HOME", &sandbox.0)
                .status()
                .unwrap();
            assert!(status.success());
            return;
        }
        assert!(home.starts_with(std::env::temp_dir()));
        assert!(!paths::config_path().unwrap().exists());
        let original = "model='gpt-6.2-astra'";
        let mut config = "model='gpt-6.3-astra'\nmodel_reasoning_effort='low'".to_owned();
        let mut record = Ownership::default();
        let mut result = ApplyResult::default();
        let mut txn = TwoFileTxn::new();
        stage(
            &mut txn,
            &mut record,
            &mut config,
            Some(&["gpt-test-sol".into()]),
            &mut result,
        )
        .unwrap();
        assert!(!result.catalog_pending, "{:?}", result.warnings);
        record.record(true, original, &config);
        txn.stage_text(&paths::config_path().unwrap(), None, Some(&config));
        let backup = crate::backup::create_for_paths(&txn.paths()).unwrap();
        txn.commit().unwrap();
        assert!(ready(&config));
        assert_eq!(reference(&record.restore_fields(&config).unwrap()), None);
        let mut revert = TwoFileTxn::new();
        remove_owned(&mut revert, &record).unwrap();
        revert.commit().unwrap();
        assert!(!paths::catalog_path().unwrap().exists());
        crate::backup::restore(&backup).unwrap();
        assert!(!paths::config_path().unwrap().exists());
    }
}
