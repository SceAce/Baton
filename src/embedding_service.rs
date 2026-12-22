//! Lifecycle helpers for the local fingerprint embedding service.
//!
//! When `fingerprint.mode = "local_model"`, Baton normally talks to an
//! OpenAI-compatible `/v1/embeddings` service on loopback. To avoid a manual
//! second terminal, Baton can start `scripts/fingerprint/serve_embeddings.py`
//! automatically when the endpoint is not already reachable, wait for
//! `/health`, and terminate the child on shutdown. Remote endpoints are never
//! auto-started.

use crate::config::{AppConfig, FingerprintMode};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::process::{Child, Command};

fn loopback_host(host: &str) -> bool {
    matches!(host, "127.0.0.1" | "localhost" | "::1" | "[::1]") || host.starts_with("127.")
}

fn parsed_base_url(config: &AppConfig) -> Option<url::Url> {
    let raw = config.fingerprint.base_url.as_deref()?.trim();
    if raw.is_empty() {
        return None;
    }
    url::Url::parse(raw).ok()
}

/// Whether the configured fingerprint backend should have a local service
/// automatically started.
pub fn should_auto_start(config: &AppConfig) -> bool {
    if config.fingerprint.mode != FingerprintMode::LocalModel
        || !config.embedding_service.auto_start
    {
        return false;
    }
    let Some(url) = parsed_base_url(config) else {
        return false;
    };
    matches!(url.scheme(), "http" | "https") && url.host_str().is_some_and(loopback_host)
}

fn health_url(base: &url::Url) -> url::Url {
    let mut url = base.clone();
    url.set_path("/health");
    url.set_query(None);
    url.set_fragment(None);
    url
}

async fn health_ok(base: &url::Url) -> bool {
    let Ok(client) = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_millis(800))
        .build()
    else {
        return false;
    };
    match client.get(health_url(base)).send().await {
        Ok(response) => response.status().is_success(),
        Err(_) => false,
    }
}

fn candidate_pythons(config: &AppConfig) -> Vec<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(python) = &config.embedding_service.python {
        candidates.push(python.clone());
    }
    if let Some(home) = std::env::var_os("HOME") {
        let home = PathBuf::from(home);
        candidates.push(home.join(".cache/baton/fp-venv/bin/python"));
        candidates.push(home.join(".config/baton/fp-venv/bin/python"));
    }
    candidates.push(PathBuf::from("/tmp/baton-fp-venv/bin/python"));
    candidates.push(PathBuf::from(".venv/bin/python"));
    candidates.push(PathBuf::from("venv/bin/python"));
    candidates.push(PathBuf::from("python3"));
    candidates
}

async fn python_has_ml_deps(python: &Path) -> bool {
    let mut cmd = Command::new(python);
    cmd.args(["-c", "import torch, transformers, peft, numpy"]);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    match tokio::time::timeout(Duration::from_secs(20), cmd.status()).await {
        Ok(Ok(status)) => status.success(),
        _ => false,
    }
}

async fn resolve_python(config: &AppConfig) -> Result<PathBuf, String> {
    for candidate in candidate_pythons(config) {
        if candidate.components().count() > 1 && !candidate.exists() {
            continue;
        }
        if python_has_ml_deps(&candidate).await {
            return Ok(candidate);
        }
    }
    Err("未找到安装 torch/transformers/peft/numpy 的可用 Python（可通过 [embedding_service] python 或 BATON_EMBEDDING_PYTHON 指定）".to_string())
}

fn resolve_script(config: &AppConfig) -> Result<PathBuf, String> {
    let path = &config.embedding_service.script;
    if path.is_file() {
        Ok(path.clone())
    } else {
        Err(format!(
            "嵌入服务脚本不存在：{}（可通过 [embedding_service] script 指定）",
            path.display()
        ))
    }
}

fn resolve_model(config: &AppConfig) -> Option<PathBuf> {
    if let Some(model) = &config.embedding_service.model {
        return Some(model.clone());
    }
    let default = PathBuf::from("models/fingerprint/qwen3-embedding-0.6b-ctf");
    if default.join("config.json").is_file() {
        Some(default)
    } else {
        None
    }
}

fn log_path(config: &AppConfig, data_dir: &Path) -> PathBuf {
    config
        .embedding_service
        .log_path
        .clone()
        .unwrap_or_else(|| data_dir.join("embedding-service.log"))
}

async fn start_child(config: &AppConfig, data_dir: &Path) -> Result<(Child, PathBuf), String> {
    let base = parsed_base_url(config).ok_or_else(|| "fingerprint.base_url 未配置".to_string())?;
    let host = base
        .host_str()
        .ok_or_else(|| "fingerprint.base_url 缺少主机名".to_string())?
        .to_string();
    let port = base
        .port()
        .or_else(|| match base.scheme() {
            "http" => Some(80),
            "https" => Some(443),
            _ => None,
        })
        .ok_or_else(|| "fingerprint.base_url 缺少端口".to_string())?;
    let python = resolve_python(config).await?;
    let script = resolve_script(config)?;
    let model = resolve_model(config);
    let log = log_path(config, data_dir);
    if let Some(parent) = log.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|err| format!("创建嵌入服务日志目录失败：{err}"))?;
    }
    let log_file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log)
        .map_err(|err| format!("打开嵌入服务日志失败（{}）：{err}", log.display()))?;
    let log_err = log_file
        .try_clone()
        .map_err(|err| format!("复制嵌入服务日志句柄失败：{err}"))?;

    let mut cmd = Command::new(&python);
    cmd.arg(&script)
        .arg("--host")
        .arg(&host)
        .arg("--port")
        .arg(port.to_string())
        .arg("--threads")
        .arg("0");
    if let Some(model) = &model {
        cmd.arg("--model").arg(model);
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::from(log_file))
        .stderr(Stdio::from(log_err))
        .kill_on_drop(true);
    let child = cmd
        .spawn()
        .map_err(|err| format!("启动嵌入服务失败（{}）：{err}", python.display()))?;
    tracing::info!(
        python = %python.display(),
        script = %script.display(),
        host = %host,
        port,
        log = %log.display(),
        "started local embedding service"
    );
    Ok((child, log))
}

async fn wait_ready(
    base: &url::Url,
    child: &mut Child,
    timeout_secs: u64,
    log: &Path,
) -> Result<(), String> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(timeout_secs.max(1));
    loop {
        if health_ok(base).await {
            return Ok(());
        }
        if let Ok(Some(status)) = child.try_wait() {
            return Err(format!(
                "嵌入服务进程提前退出（{status}）；日志：{}",
                log.display()
            ));
        }
        if tokio::time::Instant::now() >= deadline {
            let _ = child.start_kill();
            return Err(format!(
                "等待嵌入服务就绪超时（{} 秒）；日志：{}",
                timeout_secs,
                log.display()
            ));
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

/// Start the local embedding service when needed. Returns `Ok(Some(child))`
/// only when this process actually spawned it (the caller owns its lifecycle).
pub async fn start_if_needed(config: &AppConfig, data_dir: &Path) -> Result<Option<Child>, String> {
    if !should_auto_start(config) {
        return Ok(None);
    }
    let base = parsed_base_url(config).ok_or_else(|| "fingerprint.base_url 未配置".to_string())?;
    if health_ok(&base).await {
        tracing::info!(
            endpoint = %base,
            "local embedding service already reachable; not starting another instance"
        );
        return Ok(None);
    }
    let (mut child, log) = start_child(config, data_dir).await?;
    let timeout = config.embedding_service.startup_timeout_secs;
    wait_ready(&base, &mut child, timeout, &log).await?;
    Ok(Some(child))
}

pub async fn stop_child(child: Child) {
    let mut child = child;
    let _ = child.start_kill();
    let _ = tokio::time::timeout(Duration::from_secs(5), child.wait()).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loopback_detection_covers_localhost_and_ipv4() {
        assert!(loopback_host("127.0.0.1"));
        assert!(loopback_host("127.0.0.2"));
        assert!(loopback_host("localhost"));
        assert!(loopback_host("::1"));
        assert!(loopback_host("[::1]"));
        assert!(!loopback_host("example.com"));
        assert!(!loopback_host("10.0.0.1"));
    }

    #[test]
    fn auto_start_requires_local_model_loopback_and_enabled() {
        let mut cfg = AppConfig::default();
        cfg.fingerprint.mode = FingerprintMode::LocalModel;
        cfg.fingerprint.base_url = Some("http://127.0.0.1:8090/v1".to_string());
        assert!(should_auto_start(&cfg));
        cfg.fingerprint.base_url = Some("https://remote.example/v1".to_string());
        assert!(!should_auto_start(&cfg));
        cfg.fingerprint.base_url = Some("http://127.0.0.1:8090/v1".to_string());
        cfg.embedding_service.auto_start = false;
        assert!(!should_auto_start(&cfg));
        cfg.embedding_service.auto_start = true;
        cfg.fingerprint.mode = FingerprintMode::Local;
        assert!(!should_auto_start(&cfg));
    }

    #[test]
    fn health_url_uses_root_health_endpoint() {
        let base = url::Url::parse("http://127.0.0.1:8090/v1").unwrap();
        assert_eq!(health_url(&base).as_str(), "http://127.0.0.1:8090/health");
    }
}
