//! Local HTTP + SSE interface and embedded/static WebUI.

use crate::engine::{AppState, CreateProblemParams, UploadFile};
use crate::error::{AppError, AppResult};
use crate::types::*;
use crate::util::{new_id, parse_boolish, truncate_chars};
use axum::body::{Body, Bytes};
use axum::extract::multipart::{Multipart, MultipartRejection};
use axum::extract::rejection::JsonRejection;
use axum::extract::{DefaultBodyLimit, Path, Query, State};
use axum::http::header::{
    CACHE_CONTROL, CONTENT_SECURITY_POLICY, CONTENT_TYPE, HOST, ORIGIN, REFERRER_POLICY,
    X_CONTENT_TYPE_OPTIONS, X_FRAME_OPTIONS,
};
use axum::http::{HeaderMap, HeaderValue, Request, StatusCode};
use axum::middleware::{self, Next};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, patch, post, put};
use axum::{Json, Router};
use futures_util::stream::poll_fn;
use serde::de::DeserializeOwned;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::convert::Infallible;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::mpsc;

const INDEX_HTML: &str = include_str!("../web/index.html");
const APP_JS: &str = include_str!("../web/app.js");
const STYLE_CSS: &str = include_str!("../web/style.css");
const FAVICON_SVG: &str = include_str!("../web/favicon.svg");
/// Upper bound for non-file multipart text fields (target, title, markers...).
const MAX_FORM_FIELD_BYTES: usize = 4 * 1024 * 1024;

/// Removes a temporary upload file unless ownership is transferred.
struct TmpFileCleanup(Option<PathBuf>);

impl TmpFileCleanup {
    fn new(path: PathBuf) -> Self {
        Self(Some(path))
    }

    fn disarm_and_take(&mut self) -> PathBuf {
        self.0.take().expect("temp file already transferred")
    }
}

impl Drop for TmpFileCleanup {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            let _ = std::fs::remove_file(path);
        }
    }
}

pub fn router(state: Arc<AppState>) -> Router {
    let router = Router::new()
        .route("/", get(index))
        .route("/app.js", get(serve_app_js))
        .route("/style.css", get(serve_style_css))
        .route("/favicon.svg", get(serve_favicon))
        .route("/favicon.ico", get(serve_favicon))
        .route("/api/health", get(health))
        .route("/api/capabilities", get(capabilities))
        .route("/api/knowledge-base/status", get(knowledge_base_status))
        .route(
            "/api/tools",
            get(crate::tools_api::list_tools).post(crate::tools_api::create_tool),
        )
        .route(
            "/api/tools/{name}",
            put(crate::tools_api::update_tool).delete(crate::tools_api::delete_tool),
        )
        .route("/api/tools/refresh", post(crate::tools_api::refresh_tools))
        .route("/api/tools/export", get(crate::tools_api::export_tools))
        .route("/api/tools/import", post(crate::tools_api::import_tools))
        .route(
            "/api/tools/import-prompt",
            get(crate::tools_api::import_prompt),
        )
        .route("/api/tools/agent-guide", get(crate::tools_api::agent_guide))
        .route(
            "/api/ssh-hosts",
            get(crate::tools_api::list_ssh_hosts).post(crate::tools_api::create_ssh_host),
        )
        .route(
            "/api/ssh-hosts/local",
            put(crate::tools_api::update_local_sudo),
        )
        .route(
            "/api/ssh-hosts/{id}",
            put(crate::tools_api::update_ssh_host).delete(crate::tools_api::delete_ssh_host),
        )
        .route(
            "/api/ssh-hosts/{id}/test",
            post(crate::tools_api::test_ssh_host),
        )
        .route(
            "/api/mcp-servers",
            get(crate::tools_api::list_mcp_servers).post(crate::tools_api::create_mcp_server),
        )
        .route(
            "/api/mcp-servers/{id}",
            put(crate::tools_api::update_mcp_server).delete(crate::tools_api::delete_mcp_server),
        )
        .route(
            "/api/mcp-servers/{id}/test",
            post(crate::tools_api::test_mcp_server),
        )
        .route(
            "/api/mcp-servers/{id}/refresh",
            post(crate::tools_api::test_mcp_server),
        )
        .route(
            "/api/config",
            get(crate::config_api::get_config).put(crate::config_api::put_config),
        )
        .route("/api/config/test", post(crate::config_api::test_config))
        .route(
            "/api/config/provider-models",
            post(crate::config_api::provider_models),
        )
        .route(
            "/api/config/profiles",
            get(crate::config_profiles::list_profiles).post(crate::config_profiles::create_profile),
        )
        .route(
            "/api/config/profiles/{name}",
            put(crate::config_profiles::update_profile)
                .delete(crate::config_profiles::delete_profile),
        )
        .route(
            "/api/config/profiles/{name}/apply",
            post(crate::config_profiles::apply_profile),
        )
        .route("/api/problems", get(list_problems).post(create_problem))
        .route("/api/problems/{id}", get(get_problem))
        .route("/api/problems/{id}/messages", post(post_message))
        .route(
            "/api/problems/{id}/target",
            patch(update_target).post(update_target),
        )
        .route("/api/problems/{id}/materials", post(upload_materials))
        .route("/api/problems/{id}/control", post(control))
        .route("/api/problems/{id}/tasks/{task_id}/retry", post(retry_task))
        .route(
            "/api/problems/{id}/snapshots/{snapshot_id}",
            get(get_snapshot),
        )
        .route(
            "/api/problems/{id}/snapshots/{snapshot_id}/restore",
            post(restore_snapshot),
        )
        .route(
            "/api/problems/{id}/candidates/{candidate_id}/decision",
            post(candidate_decision),
        )
        .route(
            "/api/problems/{id}/knowledge/{knowledge_id}/verification",
            post(verify_knowledge),
        )
        .route("/api/problems/{id}/events", get(get_events))
        .route("/api/problems/{id}/stream", get(stream_events))
        .route("/api/problems/{id}/history", get(get_history))
        .route("/api/problems/{id}/overview", get(get_overview))
        .route(
            "/api/problems/{id}/project-revisions",
            get(get_project_revisions),
        )
        .route(
            "/api/problems/{id}/kb-references",
            get(list_kb_references).post(create_kb_reference),
        )
        .route(
            "/api/problems/{id}/kb-references/audit",
            get(kb_reference_audit),
        )
        .route(
            "/api/problems/{id}/kb-references/import-legacy",
            post(import_legacy_kb_excerpts),
        )
        .route(
            "/api/problems/{id}/kb-references/{ref_id}/resolve",
            get(resolve_kb_reference),
        )
        .fallback(fallback);
    let router = if state.config.max_upload_bytes == 0 {
        // 0 means unlimited uploads: do not install an 8 MiB fallback limit.
        router.layer(DefaultBodyLimit::disable())
    } else {
        let max_body = state
            .config
            .max_upload_bytes
            .saturating_mul(state.config.max_files_per_upload)
            .saturating_add(4 * 1024 * 1024)
            .max(8 * 1024 * 1024);
        router.layer(DefaultBodyLimit::max(max_body))
    };
    router
        .layer(middleware::from_fn(local_request_guard))
        .layer(middleware::from_fn(security_headers))
        .with_state(state)
}

/// Whether a Host header value denotes the local loopback interface.
fn valid_http_port(value: &str) -> bool {
    !value.is_empty() && value.chars().all(|ch| ch.is_ascii_digit()) && value.parse::<u16>().is_ok()
}

fn host_is_loopback(host: &str) -> bool {
    let trimmed = host.trim();
    if trimmed.is_empty() {
        return false;
    }
    let host_part = if let Some(rest) = trimmed.strip_prefix('[') {
        let Some((value, after)) = rest.split_once(']') else {
            return false;
        };
        if !after.is_empty() {
            let Some(port) = after.strip_prefix(':') else {
                return false;
            };
            if !valid_http_port(port) {
                return false;
            }
        }
        value
    } else if trimmed.matches(':').count() > 1 {
        // Bare IPv6 literal without brackets or port.
        trimmed
    } else if let Some((value, port)) = trimmed.split_once(':') {
        if !valid_http_port(port) {
            return false;
        }
        value
    } else {
        trimmed
    };
    matches!(
        host_part.to_ascii_lowercase().as_str(),
        "localhost" | "127.0.0.1" | "::1"
    )
}

/// Whether a browser Origin value targets the local loopback interface.
fn origin_is_allowed(origin: &str) -> bool {
    let trimmed = origin.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("null") {
        return false;
    }
    let Ok(url) = url::Url::parse(trimmed) else {
        return false;
    };
    if !matches!(url.scheme(), "http" | "https") {
        return false;
    }
    match url.host() {
        Some(url::Host::Domain(domain)) => domain.eq_ignore_ascii_case("localhost"),
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    }
}

/// Local-only boundary: reject non-loopback Host (DNS rebinding), and reject
/// cross-site browser writes using Origin / Sec-Fetch-Site. Non-browser local
/// clients (curl, tests) without Origin remain allowed.
async fn local_request_guard(req: Request<Body>, next: Next) -> Response {
    let method = req.method().clone();
    let host_header = req
        .headers()
        .get(HOST)
        .and_then(|value| value.to_str().ok())
        .map(str::to_string);
    let uri_host = req.uri().host().map(str::to_string);
    let host = host_header.or(uri_host);
    match host {
        Some(value) if host_is_loopback(&value) => {}
        Some(_) => {
            return AppError::forbidden(
                "forbidden_host",
                "仅允许通过本机回环地址（localhost / 127.0.0.1 / ::1）访问 Baton",
            )
            .into_response();
        }
        None => {
            return AppError::forbidden("missing_host", "请求缺少 Host 头，已拒绝").into_response();
        }
    }
    let is_write = !matches!(
        method,
        axum::http::Method::GET | axum::http::Method::HEAD | axum::http::Method::OPTIONS
    );
    if is_write {
        if let Some(origin) = req
            .headers()
            .get(ORIGIN)
            .and_then(|value| value.to_str().ok())
        {
            if !origin_is_allowed(origin) {
                return AppError::forbidden("forbidden_origin", "跨站来源的写请求已被拒绝")
                    .into_response();
            }
        }
        if let Some(site) = req
            .headers()
            .get("sec-fetch-site")
            .and_then(|value| value.to_str().ok())
        {
            let site = site.to_ascii_lowercase();
            if !matches!(site.as_str(), "same-origin" | "none") {
                return AppError::forbidden("forbidden_fetch_site", "跨站浏览器写请求已被拒绝")
                    .into_response();
            }
        }
    }
    next.run(req).await
}

async fn security_headers(req: Request<Body>, next: Next) -> Response {
    let mut response = next.run(req).await;
    let headers = response.headers_mut();
    headers.insert(
        CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(
            "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; font-src 'self' data:; connect-src 'self'; base-uri 'none'; form-action 'self'; frame-ancestors 'none'",
        ),
    );
    headers.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    headers.insert(X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    headers.insert(REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
    response
}

fn asset_response(name: &str, embedded: &'static str, mime: &'static str) -> Response {
    // Serve the live files from web/ when running from the repository so UI
    // edits are visible immediately; fall back to embedded copies otherwise.
    let disk = std::fs::read(std::path::Path::new("web").join(name)).ok();
    let body = disk.unwrap_or_else(|| embedded.as_bytes().to_vec());
    let mut response = Response::builder()
        .status(StatusCode::OK)
        .header(CONTENT_TYPE, mime)
        .header(CACHE_CONTROL, "no-store")
        .body(Body::from(body))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response());
    response
        .headers_mut()
        .insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    response
}

async fn index() -> Response {
    asset_response("index.html", INDEX_HTML, "text/html; charset=utf-8")
}

async fn serve_app_js() -> Response {
    asset_response("app.js", APP_JS, "application/javascript; charset=utf-8")
}

async fn serve_style_css() -> Response {
    asset_response("style.css", STYLE_CSS, "text/css; charset=utf-8")
}

async fn serve_favicon() -> Response {
    asset_response("favicon.svg", FAVICON_SVG, "image/svg+xml")
}

async fn fallback(method: axum::http::Method, uri: axum::http::Uri) -> Response {
    if uri.path().starts_with("/api/") {
        AppError::not_found("not_found", format!("未找到接口：{method} {}", uri.path()))
            .into_response()
    } else {
        AppError::not_found("not_found", "页面不存在").into_response()
    }
}

fn json_body<T: DeserializeOwned>(payload: Result<Json<T>, JsonRejection>) -> AppResult<T> {
    match payload {
        Ok(Json(value)) => Ok(value),
        Err(rejection) => Err(AppError::bad_request(
            "invalid_json",
            format!("请求 JSON 无效：{}", rejection.body_text()),
        )),
    }
}

/// Parse an optional JSON request body. Only a genuinely empty body uses the
/// caller's default request; non-empty malformed bodies (invalid JSON, wrong
/// field types, trailing data) are rejected with `invalid_json`.
fn optional_json_body<T: DeserializeOwned>(body: &[u8]) -> AppResult<Option<T>> {
    if body.is_empty() {
        return Ok(None);
    }
    serde_json::from_slice::<T>(body)
        .map(Some)
        .map_err(|error| AppError::bad_request("invalid_json", format!("请求 JSON 无效：{error}")))
}

// ---------------------------------------------------------------------------
// Health, capabilities and problems
// ---------------------------------------------------------------------------

async fn health() -> Json<HealthResponse> {
    Json(HealthResponse {
        ok: true,
        version: API_VERSION.to_string(),
        time: crate::util::now_rfc3339(),
    })
}

async fn capabilities(State(state): State<Arc<AppState>>) -> Json<CapabilitiesView> {
    Json(state.current_capabilities())
}

async fn knowledge_base_status(
    State(state): State<Arc<AppState>>,
) -> Json<crate::fingerprint::KbLoadStatus> {
    Json(state.fingerprint.kb_load_status())
}

async fn list_problems(State(state): State<Arc<AppState>>) -> AppResult<Json<ProblemListResponse>> {
    Ok(Json(state.list_problems().await?))
}

async fn get_problem(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> AppResult<Json<ProblemState>> {
    Ok(Json(state.load_state(&id).await?))
}

struct ParsedMultipart {
    fields: HashMap<String, String>,
    files: Vec<UploadFile>,
    allow_external: bool,
}

fn map_file_stream_error(err: impl std::fmt::Display) -> AppError {
    let msg = err.to_string();
    if msg.to_ascii_lowercase().contains("limit") || msg.to_ascii_lowercase().contains("length") {
        AppError::payload_too_large("上传内容超过服务端限制")
    } else {
        AppError::bad_request("invalid_multipart", "读取上传文件失败")
    }
}

async fn read_text_field_bounded(
    field: &mut axum::extract::multipart::Field<'_>,
) -> AppResult<String> {
    let mut bytes = Vec::new();
    loop {
        let chunk = field
            .chunk()
            .await
            .map_err(|_| AppError::bad_request("invalid_multipart", "读取表单字段失败"))?;
        let Some(chunk) = chunk else {
            break;
        };
        if chunk.is_empty() {
            continue;
        }
        if bytes.len().saturating_add(chunk.len()) > MAX_FORM_FIELD_BYTES {
            return Err(AppError::payload_too_large("上传内容超过服务端限制"));
        }
        bytes.extend_from_slice(&chunk);
    }
    String::from_utf8(bytes)
        .map_err(|_| AppError::bad_request("invalid_multipart", "读取表单字段失败"))
}

async fn parse_multipart(
    state: &Arc<AppState>,
    multipart: Result<Multipart, MultipartRejection>,
) -> AppResult<ParsedMultipart> {
    let mut multipart = multipart.map_err(|rejection| {
        let msg = rejection.to_string();
        if msg.to_ascii_lowercase().contains("limit") || msg.to_ascii_lowercase().contains("length")
        {
            AppError::payload_too_large("上传内容超过服务端限制")
        } else {
            AppError::bad_request(
                "invalid_multipart",
                format!("multipart 请求无效：{rejection}"),
            )
        }
    })?;
    let tmp_dir = state.data_dir().join("upload-tmp");
    tokio::fs::create_dir_all(&tmp_dir)
        .await
        .map_err(|err| AppError::internal(format!("创建上传临时目录失败：{err}")))?;
    let max_upload_bytes = state.config.max_upload_bytes;
    let mut request_file_bytes: u64 = 0;
    let mut fields = HashMap::new();
    let mut files = Vec::new();
    let mut allow_external = false;
    loop {
        let mut field = match multipart.next_field().await {
            Ok(Some(field)) => field,
            Ok(None) => break,
            Err(err) => {
                let msg = err.to_string();
                if msg.to_ascii_lowercase().contains("limit")
                    || msg.to_ascii_lowercase().contains("length")
                {
                    return Err(AppError::payload_too_large("上传内容超过服务端限制"));
                }
                return Err(AppError::bad_request(
                    "invalid_multipart",
                    "解析上传内容失败",
                ));
            }
        };
        let name = field.name().unwrap_or("").to_string();
        let file_name = field.file_name().map(|s| s.to_string());
        let is_file_field =
            matches!(name.as_str(), "files" | "file" | "attachments") || file_name.is_some();
        if is_file_field {
            let filename = file_name.unwrap_or_default();
            if filename.trim().is_empty() && name.is_empty() {
                continue;
            }
            let temp_path = tmp_dir.join(new_id("upload"));
            let mut cleanup = TmpFileCleanup::new(temp_path.clone());
            let mut file = tokio::fs::File::create(&temp_path)
                .await
                .map_err(|err| AppError::internal(format!("创建上传临时文件失败：{err}")))?;
            let mut file_size: u64 = 0;
            loop {
                let chunk = field.chunk().await.map_err(map_file_stream_error)?;
                let Some(chunk) = chunk else {
                    break;
                };
                if chunk.is_empty() {
                    continue;
                }
                let next_total = request_file_bytes.saturating_add(chunk.len() as u64);
                if max_upload_bytes > 0 && next_total > max_upload_bytes as u64 {
                    return Err(AppError::payload_too_large(format!(
                        "本次上传的附件总大小为 {} 字节，超过单次上传上限 {} 字节",
                        next_total, max_upload_bytes
                    )));
                }
                file.write_all(&chunk)
                    .await
                    .map_err(|err| AppError::internal(format!("写入上传临时文件失败：{err}")))?;
                request_file_bytes = next_total;
                file_size = file_size.saturating_add(chunk.len() as u64);
            }
            file.flush()
                .await
                .map_err(|err| AppError::internal(format!("写入上传临时文件失败：{err}")))?;
            drop(file);
            if filename.trim().is_empty() {
                // An empty file input in a browser form: ignore if there are no bytes.
                if file_size == 0 {
                    continue;
                }
                return Err(AppError::bad_request("invalid_filename", "文件名不能为空"));
            }
            let path = cleanup.disarm_and_take();
            files.push(UploadFile::from_temp_file(filename, path, file_size));
        } else {
            let text = read_text_field_bounded(&mut field).await?;
            if name == "allow_external" {
                allow_external = parse_boolish(&text);
            }
            fields.insert(name, text);
        }
    }
    Ok(ParsedMultipart {
        fields,
        files,
        allow_external,
    })
}

fn parse_markers_field(fields: &HashMap<String, String>) -> AppResult<Vec<String>> {
    let Some(raw) = fields.get("private_markers") else {
        return Ok(Vec::new());
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    if trimmed.starts_with('[') {
        let parsed: Vec<String> = serde_json::from_str(trimmed).map_err(|_| {
            AppError::bad_request(
                "invalid_private_markers",
                "private_markers 必须是 JSON 字符串数组或逗号/换行分隔文本",
            )
        })?;
        Ok(parsed)
    } else {
        Ok(trimmed
            .split([',', '\n', '，'])
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect())
    }
}

fn parse_opt_f64(fields: &HashMap<String, String>, key: &str) -> AppResult<Option<f64>> {
    match fields.get(key).map(|s| s.trim()).filter(|s| !s.is_empty()) {
        None => Ok(None),
        Some(raw) => raw
            .parse::<f64>()
            .map(Some)
            .map_err(|_| AppError::bad_request("invalid_budget", format!("{key} 必须是数字"))),
    }
}

fn parse_opt_u64(fields: &HashMap<String, String>, key: &str) -> AppResult<Option<u64>> {
    match fields.get(key).map(|s| s.trim()).filter(|s| !s.is_empty()) {
        None => Ok(None),
        Some(raw) => raw
            .parse::<u64>()
            .map(Some)
            .map_err(|_| AppError::bad_request("invalid_budget", format!("{key} 必须是非负整数"))),
    }
}

async fn create_problem(
    State(state): State<Arc<AppState>>,
    multipart: Result<Multipart, MultipartRejection>,
) -> AppResult<Response> {
    let parsed = parse_multipart(&state, multipart).await?;
    let target = parsed.fields.get("target").cloned().unwrap_or_default();
    let title = parsed
        .fields
        .get("title")
        .cloned()
        .filter(|s| !s.trim().is_empty());
    let private_markers = parse_markers_field(&parsed.fields)?;
    let max_cost_usd = parse_opt_f64(&parsed.fields, "max_cost_usd")?;
    let max_wall_seconds = parse_opt_u64(&parsed.fields, "max_wall_seconds")?;
    let request_id = parsed
        .fields
        .get("request_id")
        .cloned()
        .filter(|s| !s.trim().is_empty());
    let params = CreateProblemParams {
        request_id,
        target,
        title,
        private_markers,
        allow_external: parsed.allow_external,
        files: parsed.files,
        max_cost_usd,
        max_wall_seconds,
    };
    let response = state.create_problem(params).await?;
    let status = if response.replayed {
        StatusCode::OK
    } else {
        StatusCode::CREATED
    };
    Ok((status, Json(response)).into_response())
}

async fn upload_materials(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    multipart: Result<Multipart, MultipartRejection>,
) -> AppResult<Json<SimpleResponse>> {
    let parsed = parse_multipart(&state, multipart).await?;
    let request_id = parsed
        .fields
        .get("request_id")
        .cloned()
        .filter(|s| !s.trim().is_empty());
    let state_view = state
        .upload_materials(&id, request_id, parsed.allow_external, parsed.files)
        .await?;
    Ok(Json(SimpleResponse {
        ok: true,
        state: state_view,
    }))
}

// ---------------------------------------------------------------------------
// Mutations
// ---------------------------------------------------------------------------

async fn post_message(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    payload: Result<Json<MessageRequest>, JsonRejection>,
) -> AppResult<Json<SimpleResponse>> {
    let req = json_body(payload)?;
    let state_view = state.post_message(&id, req).await?;
    Ok(Json(SimpleResponse {
        ok: true,
        state: state_view,
    }))
}

async fn update_target(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    payload: Result<Json<TargetUpdateRequest>, JsonRejection>,
) -> AppResult<Json<SimpleResponse>> {
    let req = json_body(payload)?;
    let state_view = state.update_target(&id, req).await?;
    Ok(Json(SimpleResponse {
        ok: true,
        state: state_view,
    }))
}

async fn control(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    payload: Result<Json<ControlRequest>, JsonRejection>,
) -> AppResult<Json<SimpleResponse>> {
    let req = json_body(payload)?;
    let state_view = state.control(&id, req).await?;
    Ok(Json(SimpleResponse {
        ok: true,
        state: state_view,
    }))
}

async fn retry_task(
    State(state): State<Arc<AppState>>,
    Path((id, task_id)): Path<(String, String)>,
    body: Bytes,
) -> AppResult<Json<SimpleResponse>> {
    let req = optional_json_body::<RetryTaskRequest>(&body)?.unwrap_or(RetryTaskRequest {
        request_id: None,
        expected_control_version: None,
    });
    let state_view = state.retry_task(&id, &task_id, req).await?;
    Ok(Json(SimpleResponse {
        ok: true,
        state: state_view,
    }))
}

async fn restore_snapshot(
    State(state): State<Arc<AppState>>,
    Path((id, snapshot_id)): Path<(String, String)>,
    body: Bytes,
) -> AppResult<Json<SimpleResponse>> {
    let req = optional_json_body::<RestoreRequest>(&body)?.unwrap_or(RestoreRequest {
        request_id: None,
        expected_control_version: None,
    });
    let state_view = state.restore_snapshot(&id, &snapshot_id, req).await?;
    Ok(Json(SimpleResponse {
        ok: true,
        state: state_view,
    }))
}

async fn get_snapshot(
    State(state): State<Arc<AppState>>,
    Path((id, snapshot_id)): Path<(String, String)>,
) -> AppResult<Json<SnapshotDetailResponse>> {
    Ok(Json(state.snapshot_detail(&id, &snapshot_id).await?))
}

async fn candidate_decision(
    State(state): State<Arc<AppState>>,
    Path((id, candidate_id)): Path<(String, String)>,
    payload: Result<Json<CandidateDecisionRequest>, JsonRejection>,
) -> AppResult<Json<SimpleResponse>> {
    let req = json_body(payload)?;
    let state_view = state.decide_candidate(&id, &candidate_id, req).await?;
    Ok(Json(SimpleResponse {
        ok: true,
        state: state_view,
    }))
}

async fn verify_knowledge(
    State(state): State<Arc<AppState>>,
    Path((id, knowledge_id)): Path<(String, String)>,
    payload: Result<Json<KnowledgeVerificationRequest>, JsonRejection>,
) -> AppResult<Json<SimpleResponse>> {
    let req = json_body(payload)?;
    let state_view = state.verify_knowledge(&id, &knowledge_id, req).await?;
    Ok(Json(SimpleResponse {
        ok: true,
        state: state_view,
    }))
}

// ---------------------------------------------------------------------------
// Durable history and five-question read views
// ---------------------------------------------------------------------------

async fn get_history(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Query(params): Query<HashMap<String, String>>,
) -> AppResult<Json<StateChangesResponse>> {
    let after_raw = params
        .get("after_change_seq")
        .or_else(|| params.get("after"));
    let after_seq = match after_raw {
        None => None,
        Some(text) => Some(text.trim().parse::<i64>().map_err(|_| {
            AppError::bad_request("invalid_after", "after_change_seq 必须是非负整数")
        })?),
    };
    if after_seq.is_some_and(|v| v < 0) {
        return Err(AppError::bad_request(
            "invalid_after",
            "after_change_seq 必须是非负整数",
        ));
    }
    let limit = params
        .get("limit")
        .and_then(|v| v.trim().parse::<usize>().ok())
        .unwrap_or(100);
    Ok(Json(
        state
            .store
            .list_state_changes(&id, after_seq, limit)
            .await?,
    ))
}

async fn get_overview(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> AppResult<Json<ProblemOverview>> {
    Ok(Json(state.store.problem_overview(&id).await?))
}

async fn kb_reference_audit(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> AppResult<Json<Value>> {
    Ok(Json(state.store.kb_reference_audit(&id).await?))
}

async fn import_legacy_kb_excerpts(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> AppResult<Json<Value>> {
    let imported = state.store.import_legacy_kb_excerpts(&id).await?;
    Ok(Json(json!({"imported": imported})))
}

async fn resolve_kb_reference(
    State(state): State<Arc<AppState>>,
    Path((id, ref_id)): Path<(String, String)>,
) -> AppResult<Json<KbReferenceResolution>> {
    let references = state.store.list_kb_references(&id).await?;
    let Some(reference) = references.into_iter().find(|r| r.ref_id == ref_id) else {
        return Err(AppError::not_found(
            "kb_reference_not_found",
            "KB 引用不存在",
        ));
    };
    let cfg = state.config_runtime.effective_snapshot();
    Ok(Json(crate::fingerprint::resolve_reference(
        &cfg.fingerprint,
        &reference,
        true,
    )))
}

async fn list_kb_references(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> AppResult<Json<Vec<KbReferenceView>>> {
    Ok(Json(state.store.list_kb_references(&id).await?))
}

async fn create_kb_reference(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    payload: Result<Json<KbReferenceInput>, JsonRejection>,
) -> AppResult<Json<KbReferenceView>> {
    let input = json_body(payload)?;
    Ok(Json(state.store.record_kb_reference(&id, input).await?))
}

async fn get_project_revisions(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> AppResult<Json<ProjectRevisionsResponse>> {
    let Some(record) = state.store.get_problem_record(&id).await? else {
        return Err(AppError::not_found("problem_not_found", "题目不存在"));
    };
    let revisions = state.store.list_project_revisions(&id).await?;
    Ok(Json(ProjectRevisionsResponse {
        problem_id: id,
        project_revision: record.target_revision,
        revisions,
    }))
}

// ---------------------------------------------------------------------------
// Events and SSE
// ---------------------------------------------------------------------------

fn parse_after(headers: &HeaderMap, params: &HashMap<String, String>) -> AppResult<i64> {
    let raw = headers
        .get("last-event-id")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| params.get("after").cloned());
    match raw {
        None => Ok(0),
        Some(text) => text.trim().parse::<i64>().map_err(|_| {
            AppError::bad_request("invalid_after", "after 必须是事件序号（非负整数）")
        }),
    }
}

async fn get_events(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Query(params): Query<HashMap<String, String>>,
    headers: HeaderMap,
) -> Response {
    let after = match parse_after(&headers, &params) {
        Ok(a) => a,
        Err(err) => return err.into_response(),
    };
    match state.store.list_events(&id, after).await {
        Ok(resp) => Json(resp).into_response(),
        Err(err) if err.code == "history_expired" => {
            let details = err.details.clone().unwrap_or_else(|| json!({}));
            let mut body = err.body();
            body["last_seq"] = details.get("last_seq").cloned().unwrap_or(Value::Null);
            body["min_seq"] = details.get("min_seq").cloned().unwrap_or(Value::Null);
            (StatusCode::GONE, Json(body)).into_response()
        }
        Err(err) => err.into_response(),
    }
}

async fn stream_events(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Query(params): Query<HashMap<String, String>>,
    headers: HeaderMap,
) -> Response {
    let after = match parse_after(&headers, &params) {
        Ok(a) => a,
        Err(err) => return err.into_response(),
    };
    match state.store.get_problem_record(&id).await {
        Ok(Some(_)) => {}
        Ok(None) => return AppError::not_found("problem_not_found", "题目不存在").into_response(),
        Err(err) => return err.into_response(),
    }
    let (tx, mut rx) = mpsc::channel::<Result<Event, Infallible>>(128);
    let st = state.clone();
    let pid = id.clone();
    tokio::spawn(async move {
        let mut broadcast_rx = st.store.subscribe();
        let mut cursor = after;
        loop {
            if tx.is_closed() {
                return;
            }
            match st.store.list_events(&pid, cursor).await {
                Ok(resp) => {
                    for ev in resp.events {
                        cursor = ev.seq;
                        let sse = Event::default()
                            .id(ev.seq.to_string())
                            .data(serde_json::to_string(&ev).unwrap_or_else(|_| "{}".into()));
                        if tx.send(Ok(sse)).await.is_err() {
                            return;
                        }
                    }
                }
                Err(err) if err.code == "history_expired" => {
                    let details = err.details.clone().unwrap_or_else(|| json!({}));
                    let reset = Event::default().event("reset").data(
                        json!({
                            "reason": "history_expired",
                            "last_seq": details.get("last_seq").cloned().unwrap_or(Value::Null),
                            "min_seq": details.get("min_seq").cloned().unwrap_or(Value::Null),
                        })
                        .to_string(),
                    );
                    let _ = tx.send(Ok(reset)).await;
                    return;
                }
                Err(_) => return,
            }
            tokio::select! {
                // The response stream was dropped (client disconnected): stop
                // polling SQLite and release the broadcast subscription even
                // when no new events arrive.
                _ = tx.closed() => return,
                _ = st.runtime.shutdown.cancelled() => return,
                res = broadcast_rx.recv() => {
                    if matches!(res, Err(RecvError::Closed)) { return; }
                }
                _ = tokio::time::sleep(Duration::from_millis(500)) => {}
            }
        }
    });
    let stream = poll_fn(move |cx| rx.poll_recv(cx));
    Sse::new(stream)
        .keep_alive(
            KeepAlive::new()
                .interval(Duration::from_secs(15))
                .text("keep-alive"),
        )
        .into_response()
}

#[allow(dead_code)]
fn _preview(text: &str) -> String {
    truncate_chars(text, 80)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_loopback_validation() {
        assert!(host_is_loopback("localhost"));
        assert!(host_is_loopback("localhost:8080"));
        assert!(host_is_loopback("127.0.0.1:3000"));
        assert!(host_is_loopback("[::1]:8080"));
        assert!(host_is_loopback("::1"));
        assert!(!host_is_loopback("example.com"));
        assert!(!host_is_loopback("localhost.example.com"));
        assert!(!host_is_loopback("10.0.0.1:8080"));
        assert!(!host_is_loopback(""));
        assert!(!host_is_loopback("localhost:notaport"));
        assert!(!host_is_loopback("localhost:"));
        assert!(!host_is_loopback("[::1]evil"));
        assert!(!host_is_loopback("[::1]8080"));
        assert!(!host_is_loopback("[::1]:"));
        assert!(!host_is_loopback("[::1]:notaport"));
    }

    #[test]
    fn origin_loopback_validation() {
        assert!(origin_is_allowed("http://localhost:3000"));
        assert!(origin_is_allowed("http://127.0.0.1:3000"));
        assert!(origin_is_allowed("http://[::1]:3000"));
        assert!(!origin_is_allowed("https://example.com"));
        assert!(!origin_is_allowed("null"));
        assert!(!origin_is_allowed("file:///tmp/x"));
        assert!(!origin_is_allowed(""));
    }
}
