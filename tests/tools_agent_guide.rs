//! Tests for `GET /api/tools/agent-guide`: embedded guide content, base URL
//! substitution from `Host`, safe fallback and headers.

mod common;

use common::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn agent_guide_serves_markdown_with_substituted_base_url() {
    let app = TestApp::new().await;
    let response = app
        .client
        .get(format!("{}/api/tools/agent-guide", app.base))
        .send()
        .await
        .expect("GET agent-guide");
    assert_eq!(response.status().as_u16(), 200);
    let content_type = response
        .headers()
        .get("content-type")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_string();
    assert_eq!(content_type, "text/markdown; charset=utf-8");
    let cache_control = response
        .headers()
        .get("cache-control")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_string();
    assert_eq!(cache_control, "no-store");
    let body = response.text().await.unwrap_or_default();

    assert!(
        !body.contains("{{BATON_BASE_URL}}"),
        "placeholder must be replaced"
    );
    assert!(
        body.contains(&format!("{}/api/tools", app.base)),
        "base URL missing from guide"
    );
    for needle in [
        "/api/health",
        "/api/tools",
        "/api/mcp-servers",
        "/api/ssh-hosts",
        "/api/tools/import",
        "/api/tools/export",
        "command -v",
        "--help",
        "mcpServers",
        "mcp__<server>__<tool>",
        "密码不回显",
        "不回显",
        "密码",
    ] {
        assert!(body.contains(needle), "guide missing {needle:?}");
    }
    assert!(
        body.contains("阅读 ") && body.contains("/api/tools/agent-guide"),
        "guide should start with a copyable agent instruction"
    );
    app.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn agent_guide_uses_valid_host_header_and_forwarded_proto() {
    let app = TestApp::new().await;

    let response = app
        .client
        .get(format!("{}/api/tools/agent-guide", app.base))
        .header("Host", "127.0.0.1:9999")
        .send()
        .await
        .expect("GET agent-guide custom host");
    assert_eq!(response.status().as_u16(), 200);
    let body = response.text().await.unwrap_or_default();
    assert!(
        body.contains("http://127.0.0.1:9999/api/tools"),
        "custom Host not used"
    );
    assert!(!body.contains(&format!("{}/api/tools", app.base)));

    // Non-loopback Hosts are rejected by the local-only boundary, even with
    // a forwarded proto header (prevents DNS rebinding and host spoofing).
    let response = app
        .client
        .get(format!("{}/api/tools/agent-guide", app.base))
        .header("Host", "baton.local:8787")
        .header("X-Forwarded-Proto", "https")
        .send()
        .await
        .expect("GET agent-guide forwarded proto");
    assert_eq!(response.status().as_u16(), 403);

    // Loopback Host with forwarded proto still renders the guide consistently.
    let response = app
        .client
        .get(format!("{}/api/tools/agent-guide", app.base))
        .header("Host", "127.0.0.1:8787")
        .header("X-Forwarded-Proto", "https")
        .send()
        .await
        .expect("GET agent-guide loopback forwarded proto");
    assert_eq!(response.status().as_u16(), 200);
    let body = response.text().await.unwrap_or_default();
    assert!(body.contains("https://127.0.0.1:8787/api/tools"));
    assert!(!body.contains("{{BATON_BASE_URL}}"));
    app.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn agent_guide_rejects_non_loopback_host_header() {
    let app = TestApp::new().await;
    let response = app
        .client
        .get(format!("{}/api/tools/agent-guide", app.base))
        .header("Host", "evil.example.com/path")
        .send()
        .await
        .expect("GET agent-guide invalid host");
    assert_eq!(response.status().as_u16(), 403);
    let body: serde_json::Value = response.json().await.unwrap_or_default();
    assert_eq!(err_code(&body), "forbidden_host");
    assert!(!body.to_string().contains("{{BATON_BASE_URL}}"));
    app.shutdown().await;
}
