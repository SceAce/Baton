//! Shared acceptance-test harness for Baton V1.
//!
//! Everything here is offline and deterministic: an in-process Axum server on
//! an ephemeral loopback port, a scriptable planner with explicit gates, shell
//! tasks that publish readiness/release files, and polling-based wait helpers.
//! No test relies on fixed sleeps for positive assertions.

#![allow(dead_code)]

use async_trait::async_trait;
use baton::config::{AppConfig, Faults};
use baton::engine::AppState;
use baton::types::*;
use baton::workflow::{Planner, PlannerError};
use reqwest::multipart::{Form, Part};
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tempfile::TempDir;
use tokio::sync::{Mutex as AsyncMutex, Notify};
use tokio::task::JoinHandle;
use tokio::time::Instant;

// ---------------------------------------------------------------------------
// Paths and configuration
// ---------------------------------------------------------------------------

/// Path to a file inside the repository (independent of the test's cwd).
pub fn repo_path(rel: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(rel)
}

/// Standard offline config: explicit mock mode, repository KB, 5 workers.
/// Tests that pass a scripted planner override the planner explicitly.
pub fn standard_config(data_dir: &Path) -> AppConfig {
    let mut cfg = AppConfig::for_tests(data_dir.to_path_buf());
    cfg.fingerprint.kb_path = repo_path("data/knowledge.jsonl");
    cfg.max_workers = 5;
    cfg
}

// ---------------------------------------------------------------------------
// Scripted planner
// ---------------------------------------------------------------------------

type PlanOutcome = Result<PlanResult, PlannerError>;

#[derive(Clone)]
enum Step {
    /// Reply as soon as `decide` is called.
    Immediate(PlanOutcome),
    /// Notify the test that the context has been read, then wait for a release
    /// token before replying (simulates a slow model / in-flight decision).
    Gated(PlanOutcome),
}

struct PlannerInner {
    steps: VecDeque<Step>,
    default: Step,
    calls: usize,
    contexts: Vec<DecisionContext>,
    entered_count: usize,
    release_budget: usize,
}

/// A planner whose replies are fully scripted by the test.
///
/// * `push_plan` / `push_plan_result` / `push_error` enqueue an immediate reply.
/// * `push_gated_plan` / `push_gated_result` enqueue a reply that blocks until
///   `release_one()` is called; `wait_entered(n)` waits until n gated calls have
///   read their `DecisionContext`.
/// * Once the queue is empty, the default reply is used (an empty plan by
///   default; change with `set_default_plan`).
pub struct ScriptedPlanner {
    inner: Mutex<PlannerInner>,
    entered_notify: Notify,
    release_notify: Notify,
}

impl ScriptedPlanner {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            inner: Mutex::new(PlannerInner {
                steps: VecDeque::new(),
                default: Step::Immediate(Ok(plan_result(empty_plan()))),
                calls: 0,
                contexts: Vec::new(),
                entered_count: 0,
                release_budget: 0,
            }),
            entered_notify: Notify::new(),
            release_notify: Notify::new(),
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, PlannerInner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn push_plan(&self, plan: PlanOutput) {
        self.push_result(Ok(plan_result(plan)));
    }

    pub fn push_plan_result(&self, result: PlanResult) {
        self.push_result(Ok(result));
    }

    pub fn push_error(&self, error: PlannerError) {
        self.push_result(Err(error));
    }

    pub fn push_result(&self, result: PlanOutcome) {
        self.lock().steps.push_back(Step::Immediate(result));
    }

    pub fn push_gated_plan(&self, plan: PlanOutput) {
        self.push_gated_result(Ok(plan_result(plan)));
    }

    pub fn push_gated_plan_result(&self, result: PlanResult) {
        self.push_gated_result(Ok(result));
    }

    pub fn push_gated_error(&self, error: PlannerError) {
        self.push_gated_result(Err(error));
    }

    /// Enqueue a gated call that will resolve to `result` once released.
    pub fn push_gated_result(&self, result: PlanOutcome) {
        self.lock().steps.push_back(Step::Gated(result));
    }

    pub fn set_default_plan(&self, plan: PlanOutput) {
        self.lock().default = Step::Immediate(Ok(plan_result(plan)));
    }

    pub fn set_default_result(&self, result: PlanOutcome) {
        self.lock().default = Step::Immediate(result);
    }

    /// Number of `decide` calls started so far (including gated and failed).
    pub fn calls(&self) -> usize {
        self.lock().calls
    }

    /// Number of gated calls that have reached the waiting point.
    pub fn entered_count(&self) -> usize {
        self.lock().entered_count
    }

    /// Number of scripted steps still queued.
    pub fn pending_steps(&self) -> usize {
        self.lock().steps.len()
    }

    /// Snapshot of all captured `DecisionContext`s, in call order.
    pub fn contexts(&self) -> Vec<DecisionContext> {
        self.lock().contexts.clone()
    }

    pub fn last_context(&self) -> Option<DecisionContext> {
        self.lock().contexts.last().cloned()
    }

    /// Release exactly one gated call. Tokens are counted, so releasing before
    /// the planner reaches its wait point is safe.
    pub fn release_one(&self) {
        self.lock().release_budget += 1;
        self.release_notify.notify_one();
    }

    pub fn release_times(&self, n: usize) {
        for _ in 0..n {
            self.release_one();
        }
    }

    /// Wait until at least `n` gated calls have captured their context.
    ///
    /// Uses a hard deadline on every await so a lost wakeup or a planner that
    /// is never called fails the test instead of hanging forever.
    pub async fn wait_entered(&self, n: usize) {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            if self.entered_count() >= n {
                return;
            }
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                panic!(
                    "等待 planner 进入门控超时（期望 {}，实际 {}，calls={}）",
                    n,
                    self.entered_count(),
                    self.calls()
                );
            };
            tokio::select! {
                _ = self.entered_notify.notified() => {}
                _ = tokio::time::sleep(remaining) => {
                    panic!(
                        "等待 planner 进入门控超时（期望 {}，实际 {}，calls={}）",
                        n,
                        self.entered_count(),
                        self.calls()
                    );
                }
            }
            // The notification may be for a different count; loop re-checks.
            if self.entered_count() < n {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }
    }

    async fn wait_for_release(&self) {
        loop {
            {
                let mut guard = self.lock();
                if guard.release_budget > 0 {
                    guard.release_budget -= 1;
                    return;
                }
            }
            self.release_notify.notified().await;
        }
    }
}

#[async_trait]
impl Planner for ScriptedPlanner {
    fn mode(&self) -> PlannerMode {
        PlannerMode::Mock
    }

    fn name(&self) -> &str {
        "scripted-test"
    }

    async fn decide(&self, ctx: &DecisionContext) -> Result<PlanResult, PlannerError> {
        let step = {
            let mut guard = self.lock();
            guard.calls += 1;
            guard.contexts.push(ctx.clone());
            guard
                .steps
                .pop_front()
                .unwrap_or_else(|| guard.default.clone())
        };
        match step {
            Step::Immediate(result) => result,
            Step::Gated(result) => {
                {
                    let mut guard = self.lock();
                    guard.entered_count += 1;
                }
                self.entered_notify.notify_waiters();
                self.wait_for_release().await;
                result
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Plan / task builders
// ---------------------------------------------------------------------------

pub fn empty_plan() -> PlanOutput {
    PlanOutput {
        state_updates: None,
        facts: Vec::new(),
        assumptions: Vec::new(),
        excluded: Vec::new(),
        tasks: Vec::new(),
        conclusion: None,
        waiting: None,
    }
}

pub fn plan_result(output: PlanOutput) -> PlanResult {
    PlanResult {
        output,
        usage: ModelUsage {
            provider: Some("scripted".to_string()),
            model: Some("scripted-test".to_string()),
            prompt_tokens: Some(10),
            completion_tokens: Some(5),
            cost_usd: 0.0,
            calls: 1,
            ..ModelUsage::default()
        },
    }
}

pub fn plan_result_with_cost(output: PlanOutput, cost_usd: f64) -> PlanResult {
    let mut result = plan_result(output);
    result.usage.cost_usd = cost_usd;
    result
}

pub fn plan_with_tasks(tasks: Vec<TaskSpec>) -> PlanOutput {
    PlanOutput {
        state_updates: None,
        tasks,
        ..empty_plan()
    }
}

pub fn plan_tasks_conclusion(tasks: Vec<TaskSpec>, conclusion: &str, facts: &[&str]) -> PlanOutput {
    PlanOutput {
        state_updates: None,
        facts: facts.iter().map(|s| s.to_string()).collect(),
        assumptions: Vec::new(),
        excluded: Vec::new(),
        tasks,
        conclusion: Some(conclusion.to_string()),
        waiting: None,
    }
}

pub fn plan_conclusion(conclusion: &str, facts: &[&str]) -> PlanOutput {
    plan_tasks_conclusion(Vec::new(), conclusion, facts)
}

pub fn plan_waiting(code: &str, message: &str) -> PlanOutput {
    PlanOutput {
        state_updates: None,
        waiting: Some(WaitingHint {
            code: code.to_string(),
            message: message.to_string(),
        }),
        ..empty_plan()
    }
}

pub fn req(name: &str) -> MaterialRequirement {
    MaterialRequirement {
        name: name.to_string(),
        sha256: None,
    }
}

pub fn req_sha(name: &str, sha256: &str) -> MaterialRequirement {
    MaterialRequirement {
        name: name.to_string(),
        sha256: Some(sha256.to_string()),
    }
}

pub fn shell_spec(title: &str, command: &str) -> TaskSpec {
    TaskSpec {
        kind: TaskKind::Shell,
        title: title.to_string(),
        input: json!({ "command": command }),
        requirements: Vec::new(),
    }
}

pub fn shell_spec_req(
    title: &str,
    command: &str,
    requirements: Vec<MaterialRequirement>,
) -> TaskSpec {
    TaskSpec {
        kind: TaskKind::Shell,
        title: title.to_string(),
        input: json!({ "command": command }),
        requirements,
    }
}

pub fn text_spec(
    title: &str,
    mode: &str,
    filename: &str,
    requirements: Vec<MaterialRequirement>,
) -> TaskSpec {
    TaskSpec {
        kind: TaskKind::TextAnalysis,
        title: title.to_string(),
        input: json!({ "mode": mode, "filename": filename }),
        requirements,
    }
}

pub fn inspect_spec(title: &str, requirements: Vec<MaterialRequirement>) -> TaskSpec {
    TaskSpec {
        kind: TaskKind::Inspect,
        title: title.to_string(),
        input: json!({}),
        requirements,
    }
}

pub fn search_spec(title: &str, query: &str) -> TaskSpec {
    TaskSpec {
        kind: TaskKind::Search,
        title: title.to_string(),
        input: json!({ "query": query }),
        requirements: Vec::new(),
    }
}

pub fn fingerprint_spec(title: &str) -> TaskSpec {
    TaskSpec {
        kind: TaskKind::Fingerprint,
        title: title.to_string(),
        input: json!({}),
        requirements: Vec::new(),
    }
}

pub fn dialogue_spec(title: &str, question: &str) -> TaskSpec {
    TaskSpec {
        kind: TaskKind::Dialogue,
        title: title.to_string(),
        input: json!({ "question": question }),
        requirements: Vec::new(),
    }
}

/// A shell command that prints a flag-like candidate to stdout and also writes
/// it to a workspace file so both the report and attempt log contain it.
pub fn flag_shell_command(flag: &str) -> String {
    format!("printf '%s\\n' '{flag}'; printf '%s\\n' '{flag}' > found.txt")
}

// ---------------------------------------------------------------------------
// Shell gates (absolute ready/release files outside the workspace)
// ---------------------------------------------------------------------------

pub struct Gate {
    dir: TempDir,
}

impl Gate {
    pub fn new() -> Self {
        Self {
            dir: TempDir::new().expect("gate tempdir"),
        }
    }

    pub fn root(&self) -> &Path {
        self.dir.path()
    }

    fn safe_name(name: &str) -> String {
        name.chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                    c
                } else {
                    '_'
                }
            })
            .collect()
    }

    pub fn ready_path(&self, name: &str) -> PathBuf {
        self.dir
            .path()
            .join(format!("ready-{}", Self::safe_name(name)))
    }

    pub fn release_path(&self, name: &str) -> PathBuf {
        self.dir
            .path()
            .join(format!("release-{}", Self::safe_name(name)))
    }

    /// Command prefix: publish readiness, then block until the release file
    /// exists, then run `body` inside the workspace.
    pub fn gated_command(&self, name: &str, body: &str) -> String {
        let ready = shell_quote(&self.ready_path(name).to_string_lossy());
        let release = shell_quote(&self.release_path(name).to_string_lossy());
        format!("printf ready > {ready}; while [ ! -f {release} ]; do sleep 0.02; done; {body}")
    }

    pub fn gated_spec(&self, title: &str, name: &str, body: &str) -> TaskSpec {
        self.gated_spec_req(title, name, body, Vec::new())
    }

    pub fn gated_spec_req(
        &self,
        title: &str,
        name: &str,
        body: &str,
        requirements: Vec<MaterialRequirement>,
    ) -> TaskSpec {
        shell_spec_req(title, &self.gated_command(name, body), requirements)
    }

    pub async fn wait_ready(&self, name: &str, timeout: Duration) {
        let path = self.ready_path(name);
        wait_for_file(&path, timeout)
            .await
            .unwrap_or_else(|e| panic!("等待门控 {name} ready 失败：{e}"));
    }

    /// Wait until at least `count` of `names` have published their ready file.
    /// Returns the ready names in the order they appear in `names`.
    pub async fn wait_ready_count(
        &self,
        names: &[String],
        count: usize,
        timeout: Duration,
    ) -> Vec<String> {
        let deadline = Instant::now() + timeout;
        loop {
            let ready: Vec<String> = names
                .iter()
                .filter(|n| self.ready_path(n).exists())
                .cloned()
                .collect();
            if ready.len() >= count {
                return ready;
            }
            if Instant::now() >= deadline {
                panic!(
                    "等待门控 ready 数量超时（期望 {count}，实际 {}：{ready:?}）",
                    ready.len()
                );
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// Release one gate by writing its release file.
    pub fn release(&self, name: &str) {
        let path = self.release_path(name);
        std::fs::write(&path, b"go")
            .unwrap_or_else(|e| panic!("写入 release {} 失败：{e}", path.display()));
    }

    pub fn release_all(&self, names: &[String]) {
        for name in names {
            self.release(name);
        }
    }
}

pub fn shell_quote(raw: &str) -> String {
    format!("'{}'", raw.replace('\'', "'\\''"))
}

// ---------------------------------------------------------------------------
// Local mock HTTP server for external services (EC-07 / EC-08)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct CapturedHttp {
    pub method: String,
    pub path: String,
    pub query: String,
    pub headers: HashMap<String, String>,
    pub body: String,
}

impl CapturedHttp {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .get(&name.to_ascii_lowercase())
            .map(String::as_str)
    }

    pub fn body_json(&self) -> Value {
        serde_json::from_str(&self.body).unwrap_or(Value::Null)
    }

    /// All text a mock server saw (method/path/query/headers/body).
    pub fn flattened(&self) -> String {
        format!(
            "{} {}?{} {:?} {}",
            self.method, self.path, self.query, self.headers, self.body
        )
    }

    /// Request body + query only (no headers): what left the machine as content.
    pub fn content_blob(&self) -> String {
        format!("{} {}?{} {}", self.method, self.path, self.query, self.body)
    }
}

#[derive(Clone, Debug)]
pub struct MockReply {
    pub status: u16,
    pub content_type: String,
    pub body: String,
}

impl MockReply {
    pub fn json(status: u16, body: impl Into<String>) -> Self {
        Self {
            status,
            content_type: "application/json".to_string(),
            body: body.into(),
        }
    }

    pub fn ok_json(body: impl Into<String>) -> Self {
        Self::json(200, body)
    }

    pub fn text(status: u16, body: impl Into<String>) -> Self {
        Self {
            status,
            content_type: "text/plain; charset=utf-8".to_string(),
            body: body.into(),
        }
    }

    /// OpenAI-style chat completion envelope carrying `content` as text.
    pub fn chat_completion(content: &str) -> Self {
        Self::ok_json(
            json!({
                "id": "chatcmpl-mock",
                "object": "chat.completion",
                "model": "mock",
                "choices": [{
                    "index": 0,
                    "message": {"role": "assistant", "content": content},
                    "finish_reason": "stop"
                }],
                "usage": {"prompt_tokens": 20, "completion_tokens": 10, "total_tokens": 30}
            })
            .to_string(),
        )
    }
}

type MockHandler = dyn Fn(&CapturedHttp) -> MockReply + Send + Sync + 'static;

pub struct MockHttp {
    pub base: String,
    pub captured: Arc<Mutex<Vec<CapturedHttp>>>,
    handle: JoinHandle<()>,
}

impl MockHttp {
    /// Start a loopback mock server. `handler` receives each captured request
    /// and returns the reply. All tests pass handlers that inspect the path.
    pub async fn start<F>(handler: F) -> Self
    where
        F: Fn(&CapturedHttp) -> MockReply + Send + Sync + 'static,
    {
        use axum::body::Body;
        use axum::extract::{Request, State};
        use axum::http::StatusCode;
        use axum::response::Response;
        use axum::Router;

        #[derive(Clone)]
        struct Ctx {
            captured: Arc<Mutex<Vec<CapturedHttp>>>,
            handler: Arc<MockHandler>,
        }

        async fn handle(State(ctx): State<Ctx>, request: Request) -> Response {
            let method = request.method().as_str().to_string();
            let path = request.uri().path().to_string();
            let query = request.uri().query().unwrap_or("").to_string();
            let mut headers = HashMap::new();
            for (name, value) in request.headers() {
                headers.insert(
                    name.as_str().to_ascii_lowercase(),
                    value.to_str().unwrap_or("").to_string(),
                );
            }
            let body = axum::body::to_bytes(request.into_body(), 8 * 1024 * 1024)
                .await
                .unwrap_or_default();
            let captured = CapturedHttp {
                method,
                path,
                query,
                headers,
                body: String::from_utf8_lossy(&body).into_owned(),
            };
            let reply = (ctx.handler)(&captured);
            ctx.captured
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(captured);
            Response::builder()
                .status(
                    StatusCode::from_u16(reply.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
                )
                .header("content-type", reply.content_type)
                .body(Body::from(reply.body))
                .expect("mock response")
        }

        let captured = Arc::new(Mutex::new(Vec::new()));
        let ctx = Ctx {
            captured: captured.clone(),
            handler: Arc::new(handler),
        };
        let router = Router::new().fallback(handle).with_state(ctx);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mock http");
        let addr = listener.local_addr().expect("mock addr");
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        Self {
            base: format!("http://{addr}"),
            captured,
            handle,
        }
    }

    pub fn requests(&self) -> Vec<CapturedHttp> {
        self.captured
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn request_count(&self) -> usize {
        self.captured
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .len()
    }

    pub fn shutdown(&self) {
        self.handle.abort();
    }
}

impl Drop for MockHttp {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

// ---------------------------------------------------------------------------
// SSE client helper
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct SseEvent {
    pub event: Option<String>,
    pub id: Option<String>,
    pub data: String,
}

impl SseEvent {
    pub fn json(&self) -> Value {
        serde_json::from_str(&self.data).unwrap_or(Value::Null)
    }
}

pub struct SseClient {
    response: reqwest::Response,
    buf: String,
    eof: bool,
}

impl SseClient {
    pub async fn connect(app: &TestApp, problem_id: &str, after: i64) -> Self {
        let url = format!(
            "{}/api/problems/{}/stream?after={}",
            app.base, problem_id, after
        );
        Self::open(app, url, None).await
    }

    pub async fn connect_last_event_id(
        app: &TestApp,
        problem_id: &str,
        last_event_id: i64,
    ) -> Self {
        let url = format!("{}/api/problems/{}/stream", app.base, problem_id);
        Self::open(app, url, Some(last_event_id.to_string())).await
    }

    async fn open(app: &TestApp, url: String, last_event_id: Option<String>) -> Self {
        let mut request = app.client.get(url);
        if let Some(id) = last_event_id {
            request = request.header("Last-Event-ID", id);
        }
        let response = request.send().await.expect("SSE connect");
        assert!(
            response.status().is_success(),
            "SSE connect failed: HTTP {}",
            response.status()
        );
        Self {
            response,
            buf: String::new(),
            eof: false,
        }
    }

    /// Read the next real SSE event (comment/keep-alive frames are skipped).
    /// Returns `None` on timeout or stream end.
    pub async fn next_event(&mut self, timeout: Duration) -> Option<SseEvent> {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(event) = self.take_event() {
                return Some(event);
            }
            if self.eof {
                return None;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return None;
            }
            match tokio::time::timeout(remaining, self.response.chunk()).await {
                Ok(Ok(Some(bytes))) => {
                    let text = String::from_utf8_lossy(&bytes);
                    self.buf.push_str(&text);
                    // Normalize CRLF even when split across chunks.
                    if self.buf.contains("\r\n") {
                        self.buf = self.buf.replace("\r\n", "\n");
                    }
                }
                Ok(Ok(None)) => {
                    self.eof = true;
                    return self.take_event();
                }
                Ok(Err(_)) => {
                    self.eof = true;
                    return None;
                }
                Err(_) => return None,
            }
        }
    }

    fn take_event(&mut self) -> Option<SseEvent> {
        loop {
            let pos = self.buf.find("\n\n")?;
            let frame = self.buf[..pos].to_string();
            self.buf.drain(..pos + 2);
            let mut event = None;
            let mut id = None;
            let mut data_lines: Vec<String> = Vec::new();
            let mut is_comment = true;
            for line in frame.lines() {
                if line.is_empty() || line.starts_with(':') {
                    continue;
                }
                is_comment = false;
                if let Some(rest) = line.strip_prefix("event:") {
                    event = Some(rest.trim().to_string());
                } else if let Some(rest) = line.strip_prefix("id:") {
                    id = Some(rest.trim().to_string());
                } else if let Some(rest) = line.strip_prefix("data:") {
                    data_lines.push(rest.strip_prefix(' ').unwrap_or(rest).to_string());
                }
            }
            if is_comment {
                continue;
            }
            return Some(SseEvent {
                event,
                id,
                data: data_lines.join("\n"),
            });
        }
    }

    /// Collect events until `pred` matches, or panic after `timeout`.
    pub async fn collect_until<F>(
        &mut self,
        label: &str,
        timeout: Duration,
        mut pred: F,
    ) -> Vec<SseEvent>
    where
        F: FnMut(&SseEvent) -> bool,
    {
        let deadline = Instant::now() + timeout;
        let mut seen = Vec::new();
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                panic!("SSE 等待“{label}”超时，已收到 {} 个事件", seen.len());
            }
            match self.next_event(remaining).await {
                Some(event) => {
                    let matched = pred(&event);
                    seen.push(event);
                    if matched {
                        return seen;
                    }
                }
                None => panic!(
                    "SSE 流已结束或等待“{label}”超时，已收到 {} 个事件",
                    seen.len()
                ),
            }
        }
    }
}

// ---------------------------------------------------------------------------
// HTTP request builders
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct CreateReq {
    pub target: String,
    pub title: Option<String>,
    pub request_id: Option<String>,
    pub files: Vec<(String, Vec<u8>)>,
    pub allow_external: bool,
    pub private_markers: Vec<String>,
    pub max_cost_usd: Option<f64>,
    pub max_wall_seconds: Option<u64>,
}

impl CreateReq {
    pub fn new(target: &str) -> Self {
        Self {
            target: target.to_string(),
            title: None,
            request_id: None,
            files: Vec::new(),
            allow_external: false,
            private_markers: Vec::new(),
            max_cost_usd: None,
            max_wall_seconds: None,
        }
    }

    pub fn title(mut self, title: &str) -> Self {
        self.title = Some(title.to_string());
        self
    }

    pub fn request_id(mut self, id: &str) -> Self {
        self.request_id = Some(id.to_string());
        self
    }

    pub fn file(mut self, name: &str, bytes: impl Into<Vec<u8>>) -> Self {
        self.files.push((name.to_string(), bytes.into()));
        self
    }

    pub fn text(self, name: &str, content: &str) -> Self {
        self.file(name, content.as_bytes().to_vec())
    }

    pub fn allow_external(mut self, allow: bool) -> Self {
        self.allow_external = allow;
        self
    }

    pub fn markers(mut self, markers: &[&str]) -> Self {
        self.private_markers = markers.iter().map(|s| s.to_string()).collect();
        self
    }

    pub fn budget(mut self, max_cost_usd: Option<f64>, max_wall_seconds: Option<u64>) -> Self {
        self.max_cost_usd = max_cost_usd;
        self.max_wall_seconds = max_wall_seconds;
        self
    }
}

#[derive(Clone, Debug)]
pub struct UploadReq {
    pub files: Vec<(String, Vec<u8>)>,
    pub allow_external: bool,
    pub request_id: Option<String>,
}

impl UploadReq {
    pub fn new() -> Self {
        Self {
            files: Vec::new(),
            allow_external: false,
            request_id: None,
        }
    }

    pub fn file(mut self, name: &str, bytes: impl Into<Vec<u8>>) -> Self {
        self.files.push((name.to_string(), bytes.into()));
        self
    }

    pub fn text(self, name: &str, content: &str) -> Self {
        self.file(name, content.as_bytes().to_vec())
    }

    pub fn allow_external(mut self, allow: bool) -> Self {
        self.allow_external = allow;
        self
    }

    pub fn request_id(mut self, id: &str) -> Self {
        self.request_id = Some(id.to_string());
        self
    }
}

/// Build a `ControlRequest` with sensible defaults.
pub fn ctl(action: &str, expected_control_version: Option<i64>) -> ControlRequest {
    ControlRequest {
        request_id: None,
        action: action.to_string(),
        expected_control_version,
        budget_adjustment: None,
        solved: None,
        note: None,
        evidence: None,
        candidate_ids: Vec::new(),
    }
}

pub fn ctl_with_budget(
    action: &str,
    expected_control_version: Option<i64>,
    max_cost_usd: Option<f64>,
    max_wall_seconds: Option<u64>,
) -> ControlRequest {
    let mut req = ctl(action, expected_control_version);
    req.budget_adjustment = Some(BudgetAdjustment {
        max_cost_usd,
        max_wall_seconds,
    });
    req
}

// ---------------------------------------------------------------------------
// TestApp: in-process server + HTTP helpers
// ---------------------------------------------------------------------------

pub struct TestApp {
    pub state: Arc<AppState>,
    pub base: String,
    pub client: reqwest::Client,
    pub data_dir: PathBuf,
    server: JoinHandle<()>,
    tmp: Option<TempDir>,
}

impl TestApp {
    /// Fresh tempdir, default scripted planner (empty plan), default config.
    pub async fn new() -> Self {
        Self::with_scripted(ScriptedPlanner::new(), |_| {}).await
    }

    /// Fresh tempdir, default scripted planner, custom config.
    pub async fn with_scripted(
        planner: Arc<ScriptedPlanner>,
        configure: impl FnOnce(&mut AppConfig),
    ) -> Self {
        let tmp = TempDir::new().expect("tempdir");
        let dir = tmp.path().to_path_buf();
        Self::launch(dir, Some(tmp), configure, Some(planner)).await
    }

    /// Fresh tempdir, planner selected from config (Mock/Real/Unconfigured).
    pub async fn configured(configure: impl FnOnce(&mut AppConfig)) -> Self {
        let tmp = TempDir::new().expect("tempdir");
        let dir = tmp.path().to_path_buf();
        Self::launch(dir, Some(tmp), configure, None).await
    }

    /// Restart/attach to an existing data directory with a scripted planner.
    pub async fn start_in(
        dir: &Path,
        configure: impl FnOnce(&mut AppConfig),
        planner: Arc<dyn Planner>,
    ) -> Self {
        Self::launch(dir.to_path_buf(), None, configure, Some(planner)).await
    }

    /// Restart/attach to an existing data directory with config-selected planner.
    pub async fn start_configured_in(dir: &Path, configure: impl FnOnce(&mut AppConfig)) -> Self {
        Self::launch(dir.to_path_buf(), None, configure, None).await
    }

    async fn launch(
        mut data_dir: PathBuf,
        tmp: Option<TempDir>,
        configure: impl FnOnce(&mut AppConfig),
        planner: Option<Arc<dyn Planner>>,
    ) -> Self {
        let mut cfg = standard_config(&data_dir);
        configure(&mut cfg);
        data_dir = cfg.data_dir.clone();
        let state = AppState::start(cfg, planner)
            .await
            .expect("AppState::start failed");
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind ephemeral port");
        let addr = listener.local_addr().expect("local addr");
        let router = baton::http::router(state.clone());
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .build()
            .expect("http client");
        Self {
            state,
            base: format!("http://{addr}"),
            client,
            data_dir,
            server,
            tmp,
        }
    }

    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    /// Abrupt shutdown used both for test cleanup and crash simulation: server
    /// is dropped and background workers are aborted without draining.
    pub async fn shutdown(self) {
        self.server.abort();
        self.state.shutdown().await;
        tokio::task::yield_now().await;
    }

    /// Simulate an abrupt crash: abort the server and all background workers
    /// without draining. The data directory is deliberately kept alive so the
    /// test can restart against it with `TestApp::start_in`; normal `shutdown`
    /// remains the cleanup path that removes the tempdir.
    pub async fn crash(mut self) {
        self.server.abort();
        self.state.shutdown().await;
        tokio::task::yield_now().await;
        if let Some(tmp) = self.tmp.take() {
            // Keep baton.db/blobs on disk for the restart; leak the TempDir so
            // its Drop does not delete the data directory we are about to reuse.
            std::mem::forget(tmp);
        }
    }

    // -- raw HTTP ---------------------------------------------------------

    pub async fn get_raw(&self, path: &str) -> (u16, Value) {
        let resp = self
            .client
            .get(format!("{}{}", self.base, path))
            .send()
            .await
            .unwrap_or_else(|e| panic!("GET {path} failed: {e}"));
        let status = resp.status().as_u16();
        let text = resp.text().await.unwrap_or_default();
        let value = serde_json::from_str(&text).unwrap_or(Value::Null);
        (status, value)
    }

    pub async fn post_json_raw<T: Serialize>(&self, path: &str, body: &T) -> (u16, Value) {
        let resp = self
            .client
            .post(format!("{}{}", self.base, path))
            .json(body)
            .send()
            .await
            .unwrap_or_else(|e| panic!("POST {path} failed: {e}"));
        let status = resp.status().as_u16();
        let text = resp.text().await.unwrap_or_default();
        let value = serde_json::from_str(&text).unwrap_or(Value::Null);
        (status, value)
    }

    pub async fn post_multipart_raw(&self, path: &str, form: Form) -> (u16, Value) {
        let resp = self
            .client
            .post(format!("{}{}", self.base, path))
            .multipart(form)
            .send()
            .await
            .unwrap_or_else(|e| panic!("POST multipart {path} failed: {e}"));
        let status = resp.status().as_u16();
        let text = resp.text().await.unwrap_or_default();
        let value = serde_json::from_str(&text).unwrap_or(Value::Null);
        (status, value)
    }

    // -- state / events ---------------------------------------------------

    pub async fn get_state(&self, problem_id: &str) -> ProblemState {
        let (status, value) = self.get_raw(&format!("/api/problems/{problem_id}")).await;
        assert_eq!(
            status, 200,
            "GET state for {problem_id} failed: HTTP {status}: {value}"
        );
        serde_json::from_value(value).unwrap_or_else(|e| panic!("parse ProblemState: {e}"))
    }

    pub async fn list_problems(&self) -> ProblemListResponse {
        let (status, value) = self.get_raw("/api/problems").await;
        assert_eq!(status, 200, "list problems failed: {value}");
        serde_json::from_value(value).expect("parse ProblemListResponse")
    }

    pub async fn events_raw(&self, problem_id: &str, after: i64) -> (u16, Value) {
        self.get_raw(&format!("/api/problems/{problem_id}/events?after={after}"))
            .await
    }

    pub async fn events(&self, problem_id: &str, after: i64) -> EventsResponse {
        let (status, value) = self.events_raw(problem_id, after).await;
        assert_eq!(
            status, 200,
            "events after={after} failed: HTTP {status}: {value}"
        );
        serde_json::from_value(value).expect("parse EventsResponse")
    }

    pub async fn all_events(&self, problem_id: &str) -> EventsResponse {
        self.events(problem_id, 0).await
    }

    // -- create / upload --------------------------------------------------

    fn create_form(req: &CreateReq) -> Form {
        let mut form = Form::new().text("target", req.target.clone()).text(
            "allow_external",
            if req.allow_external { "true" } else { "false" },
        );
        if let Some(title) = &req.title {
            form = form.text("title", title.clone());
        }
        if let Some(request_id) = &req.request_id {
            form = form.text("request_id", request_id.clone());
        }
        if !req.private_markers.is_empty() {
            form = form.text(
                "private_markers",
                serde_json::to_string(&req.private_markers).unwrap_or_else(|_| "[]".into()),
            );
        }
        if let Some(cost) = req.max_cost_usd {
            form = form.text("max_cost_usd", format!("{cost}"));
        }
        if let Some(wall) = req.max_wall_seconds {
            form = form.text("max_wall_seconds", wall.to_string());
        }
        for (name, bytes) in &req.files {
            form = form.part("files", Part::bytes(bytes.clone()).file_name(name.clone()));
        }
        form
    }

    pub async fn create_raw(&self, req: CreateReq) -> (u16, Value) {
        let form = Self::create_form(&req);
        self.post_multipart_raw("/api/problems", form).await
    }

    /// Create a problem; panics unless the server returns 200/201.
    pub async fn create(&self, req: CreateReq) -> CreateProblemResponse {
        let (status, value) = self.create_raw(req).await;
        assert!(
            status == 200 || status == 201,
            "create problem failed: HTTP {status}: {value}"
        );
        serde_json::from_value(value).unwrap_or_else(|e| panic!("parse CreateProblemResponse: {e}"))
    }

    fn upload_form(req: &UploadReq) -> Form {
        let mut form = Form::new().text(
            "allow_external",
            if req.allow_external { "true" } else { "false" },
        );
        if let Some(request_id) = &req.request_id {
            form = form.text("request_id", request_id.clone());
        }
        for (name, bytes) in &req.files {
            form = form.part("files", Part::bytes(bytes.clone()).file_name(name.clone()));
        }
        form
    }

    pub async fn upload_raw(&self, problem_id: &str, req: UploadReq) -> (u16, Value) {
        let form = Self::upload_form(&req);
        self.post_multipart_raw(&format!("/api/problems/{problem_id}/materials"), form)
            .await
    }

    pub async fn upload(&self, problem_id: &str, req: UploadReq) -> ProblemState {
        let (status, value) = self.upload_raw(problem_id, req).await;
        assert!(
            status == 200,
            "upload materials failed: HTTP {status}: {value}"
        );
        let parsed: SimpleResponse =
            serde_json::from_value(value).unwrap_or_else(|e| panic!("parse upload response: {e}"));
        parsed.state
    }

    // -- actions ----------------------------------------------------------

    pub async fn control_raw(&self, problem_id: &str, req: &ControlRequest) -> (u16, Value) {
        self.post_json_raw(&format!("/api/problems/{problem_id}/control"), req)
            .await
    }

    pub async fn control(&self, problem_id: &str, req: ControlRequest) -> ProblemState {
        let (status, value) = self.control_raw(problem_id, &req).await;
        assert!(
            status == 200,
            "control {:?} failed: HTTP {status}: {value}",
            req.action
        );
        let parsed: SimpleResponse =
            serde_json::from_value(value).unwrap_or_else(|e| panic!("parse control response: {e}"));
        parsed.state
    }

    pub async fn pause(&self, problem_id: &str) -> ProblemState {
        let st = self.get_state(problem_id).await;
        self.control(problem_id, ctl("pause", Some(st.problem.control_version)))
            .await
    }

    pub async fn resume(&self, problem_id: &str) -> ProblemState {
        let st = self.get_state(problem_id).await;
        self.control(problem_id, ctl("resume", Some(st.problem.control_version)))
            .await
    }

    pub async fn stop(&self, problem_id: &str) -> ProblemState {
        let st = self.get_state(problem_id).await;
        self.control(problem_id, ctl("stop", Some(st.problem.control_version)))
            .await
    }

    pub async fn retry_task_raw(
        &self,
        problem_id: &str,
        task_id: &str,
        expected_control_version: Option<i64>,
    ) -> (u16, Value) {
        let body = RetryTaskRequest {
            request_id: None,
            expected_control_version,
        };
        self.post_json_raw(
            &format!("/api/problems/{problem_id}/tasks/{task_id}/retry"),
            &body,
        )
        .await
    }

    pub async fn retry_task(&self, problem_id: &str, task_id: &str) -> ProblemState {
        let st = self.get_state(problem_id).await;
        let (status, value) = self
            .retry_task_raw(problem_id, task_id, Some(st.problem.control_version))
            .await;
        assert!(status == 200, "retry task failed: HTTP {status}: {value}");
        let parsed: SimpleResponse =
            serde_json::from_value(value).unwrap_or_else(|e| panic!("parse retry response: {e}"));
        parsed.state
    }

    pub async fn restore_raw(
        &self,
        problem_id: &str,
        snapshot_id: &str,
        expected_control_version: Option<i64>,
    ) -> (u16, Value) {
        let body = RestoreRequest {
            request_id: None,
            expected_control_version,
        };
        self.post_json_raw(
            &format!("/api/problems/{problem_id}/snapshots/{snapshot_id}/restore"),
            &body,
        )
        .await
    }

    pub async fn restore(&self, problem_id: &str, snapshot_id: &str) -> ProblemState {
        let st = self.get_state(problem_id).await;
        let (status, value) = self
            .restore_raw(problem_id, snapshot_id, Some(st.problem.control_version))
            .await;
        assert!(
            status == 200,
            "restore snapshot failed: HTTP {status}: {value}"
        );
        let parsed: SimpleResponse =
            serde_json::from_value(value).unwrap_or_else(|e| panic!("parse restore response: {e}"));
        parsed.state
    }

    pub async fn snapshot_raw(&self, problem_id: &str, snapshot_id: &str) -> (u16, Value) {
        self.get_raw(&format!(
            "/api/problems/{problem_id}/snapshots/{snapshot_id}"
        ))
        .await
    }

    pub async fn snapshot_detail(
        &self,
        problem_id: &str,
        snapshot_id: &str,
    ) -> SnapshotDetailResponse {
        let (status, value) = self.snapshot_raw(problem_id, snapshot_id).await;
        assert_eq!(status, 200, "GET snapshot failed: HTTP {status}: {value}");
        serde_json::from_value(value).expect("parse SnapshotDetailResponse")
    }

    pub async fn post_message_raw(&self, problem_id: &str, req: &MessageRequest) -> (u16, Value) {
        self.post_json_raw(&format!("/api/problems/{problem_id}/messages"), req)
            .await
    }

    pub async fn message(
        &self,
        problem_id: &str,
        content: &str,
        force_redo: bool,
        grant_retry: bool,
    ) -> ProblemState {
        let req = MessageRequest {
            request_id: None,
            content: content.to_string(),
            force_redo,
            grant_retry,
        };
        let (status, value) = self.post_message_raw(problem_id, &req).await;
        assert!(status == 200, "post message failed: HTTP {status}: {value}");
        let parsed: SimpleResponse =
            serde_json::from_value(value).unwrap_or_else(|e| panic!("parse message response: {e}"));
        parsed.state
    }

    pub async fn set_target(&self, problem_id: &str, target: &str) -> ProblemState {
        let current = self.get_state(problem_id).await;
        let req = TargetUpdateRequest {
            request_id: None,
            target: target.to_string(),
            force_redo: false,
            expected_project_revision: Some(current.problem.target_revision),
        };
        let (status, value) = self
            .post_json_raw(&format!("/api/problems/{problem_id}/target"), &req)
            .await;
        assert!(
            status == 200,
            "update target failed: HTTP {status}: {value}"
        );
        let parsed: SimpleResponse =
            serde_json::from_value(value).unwrap_or_else(|e| panic!("parse target response: {e}"));
        parsed.state
    }

    pub async fn candidate_decision_raw(
        &self,
        problem_id: &str,
        candidate_id: &str,
        action: &str,
        note: Option<&str>,
    ) -> (u16, Value) {
        let req = CandidateDecisionRequest {
            request_id: None,
            action: action.to_string(),
            note: note.map(|s| s.to_string()),
            expected_status: None,
        };
        self.post_json_raw(
            &format!("/api/problems/{problem_id}/candidates/{candidate_id}/decision"),
            &req,
        )
        .await
    }

    pub async fn candidate_decision(
        &self,
        problem_id: &str,
        candidate_id: &str,
        action: &str,
        note: Option<&str>,
    ) -> ProblemState {
        let (status, value) = self
            .candidate_decision_raw(problem_id, candidate_id, action, note)
            .await;
        assert!(
            status == 200,
            "candidate decision failed: HTTP {status}: {value}"
        );
        let parsed: SimpleResponse = serde_json::from_value(value)
            .unwrap_or_else(|e| panic!("parse candidate decision response: {e}"));
        parsed.state
    }

    // -- polling waiters --------------------------------------------------

    /// Poll `GET state` until `pred` holds; panics with a rich diagnostic on
    /// timeout.
    pub async fn wait_state<F>(
        &self,
        problem_id: &str,
        label: &str,
        timeout: Duration,
        mut pred: F,
    ) -> ProblemState
    where
        F: FnMut(&ProblemState) -> bool,
    {
        let deadline = Instant::now() + timeout;
        loop {
            let st = self.get_state(problem_id).await;
            if pred(&st) {
                return st;
            }
            if Instant::now() >= deadline {
                let events = self
                    .events_raw(problem_id, 0)
                    .await
                    .1
                    .get("events")
                    .and_then(|v| v.as_array())
                    .map(|items| {
                        items
                            .iter()
                            .map(|e| {
                                format!(
                                    "{}:{}",
                                    e.get("seq").and_then(|s| s.as_i64()).unwrap_or(-1),
                                    e.get("type").and_then(|t| t.as_str()).unwrap_or("?")
                                )
                            })
                            .collect::<Vec<_>>()
                            .join(", ")
                    })
                    .unwrap_or_default();
                panic!(
                    "等待“{label}”超时（{:?}）\n状态诊断：\n{}\n最近事件：{}",
                    timeout,
                    describe_state(&st),
                    events
                );
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }

    /// Poll `/events` until `pred` holds.
    pub async fn wait_events<F>(
        &self,
        problem_id: &str,
        label: &str,
        timeout: Duration,
        mut pred: F,
    ) -> EventsResponse
    where
        F: FnMut(&EventsResponse) -> bool,
    {
        let deadline = Instant::now() + timeout;
        loop {
            let (status, value) = self.events_raw(problem_id, 0).await;
            if status == 200 {
                let events: EventsResponse =
                    serde_json::from_value(value).unwrap_or_else(|e| panic!("parse events: {e}"));
                if pred(&events) {
                    return events;
                }
            }
            if Instant::now() >= deadline {
                panic!("等待事件“{label}”超时（{:?}）", timeout);
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }
}

impl Drop for TestApp {
    fn drop(&mut self) {
        // Best-effort cleanup when a test panics before calling shutdown().
        self.server.abort();
        self.state.runtime.shutdown.cancel();
    }
}

// ---------------------------------------------------------------------------
// Free-standing wait helpers
// ---------------------------------------------------------------------------

/// Poll until `check` returns true, or return an error after `timeout`.
pub async fn wait_until<F, Fut>(label: &str, timeout: Duration, mut check: F) -> Result<(), String>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let deadline = Instant::now() + timeout;
    loop {
        if check().await {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(format!("等待“{label}”超时（{timeout:?}）"));
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

pub async fn wait_until_ok<F, Fut>(label: &str, timeout: Duration, check: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    wait_until(label, timeout, check)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
}

pub async fn wait_for_file(path: &Path, timeout: Duration) -> Result<(), String> {
    let deadline = Instant::now() + timeout;
    loop {
        if path.exists() {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(format!("文件未出现：{}", path.display()));
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Read a file as UTF-8, with a clear message on failure.
pub fn read_to_string(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_else(|e| panic!("读取 {} 失败：{e}", path.display()))
}

pub fn read_bytes(path: &Path) -> Vec<u8> {
    std::fs::read(path).unwrap_or_else(|e| panic!("读取 {} 失败：{e}", path.display()))
}

/// Sleep briefly only for negative assertions ("nothing should happen").
pub async fn quiet_ms(ms: u64) {
    tokio::time::sleep(Duration::from_millis(ms)).await;
}

pub async fn quiet(duration: Duration) {
    tokio::time::sleep(duration).await;
}

// ---------------------------------------------------------------------------
// State inspection helpers
// ---------------------------------------------------------------------------

pub fn describe_state(st: &ProblemState) -> String {
    let tasks: Vec<String> = st
        .tasks
        .iter()
        .map(|t| {
            format!(
                "{}[{:?} attempt_count={} ids={:?}]",
                t.title,
                t.status,
                t.attempt_count,
                t.attempts
                    .iter()
                    .map(|a| format!("{}#{}({:?})", a.id, a.attempt_no, a.status))
                    .collect::<Vec<_>>()
            )
        })
        .collect();
    let reports: Vec<String> = st
        .reports
        .iter()
        .map(|r| {
            format!(
                "{}[{:?} late={} processed={:?} snap={:?} err={:?}]",
                r.id, r.status, r.late, r.processed_round, r.snapshot_id, r.error
            )
        })
        .collect();
    let runs: Vec<String> = st
        .runs
        .iter()
        .map(|r| {
            format!(
                "#{} {} [{}] err={:?}/{:?}",
                r.round_no, r.id, r.status, r.error_code, r.error_message
            )
        })
        .collect();
    format!(
        "problem status={:?} control_version={} waiting={:?} workflow_calls={} cost={:.4}\n\
         tasks({}): {:?}\nreports({}): {:?}\nruns({}): {:?}\n\
         conclusions={:?}\nsnapshots={:?}\nmissing_materials={:?}\ncandidates={:?}\n\
         events last={} min={}",
        st.problem.status,
        st.problem.control_version,
        st.problem.waiting_reason,
        st.usage.workflow_calls,
        st.usage.cost_spent_usd,
        st.tasks.len(),
        tasks,
        st.reports.len(),
        reports,
        st.runs.len(),
        runs,
        st.conclusions
            .iter()
            .map(|c| format!("{} (reused_from={:?})", c.content, c.reused_from))
            .collect::<Vec<_>>(),
        st.snapshots
            .iter()
            .map(|s| format!("{}({:?}, recoverable={})", s.id, s.status, s.recoverable))
            .collect::<Vec<_>>(),
        st.missing_materials
            .iter()
            .map(|g| format!("{} tasks={:?}", g.key, g.task_ids))
            .collect::<Vec<_>>(),
        st.candidates
            .iter()
            .map(|c| format!("{}[{:?} stale={}]", c.value, c.status, c.stale_material))
            .collect::<Vec<_>>(),
        st.last_event_seq,
        st.min_event_seq,
    )
}

pub fn task_by_title<'a>(st: &'a ProblemState, needle: &str) -> &'a TaskView {
    st.tasks
        .iter()
        .find(|t| t.title == needle || t.title.contains(needle))
        .unwrap_or_else(|| panic!("题目中找不到任务“{needle}”\n{}", describe_state(st)))
}

pub fn report_by_attempt<'a>(st: &'a ProblemState, attempt_id: &str) -> Option<&'a ReportView> {
    st.reports.iter().find(|r| r.attempt_id == attempt_id)
}

pub fn reports_for_task<'a>(st: &'a ProblemState, task_id: &str) -> Vec<&'a ReportView> {
    st.reports.iter().filter(|r| r.task_id == task_id).collect()
}

pub fn event_count(events: &EventsResponse, kind: &str) -> usize {
    events.events.iter().filter(|e| e.kind == kind).count()
}

pub fn event_kinds(events: &EventsResponse) -> Vec<String> {
    events.events.iter().map(|e| e.kind.clone()).collect()
}

pub fn events_of_kind<'a>(events: &'a EventsResponse, kind: &str) -> Vec<&'a EventView> {
    events.events.iter().filter(|e| e.kind == kind).collect()
}

pub fn candidate_by_value<'a>(st: &'a ProblemState, value: &str) -> Option<&'a CandidateView> {
    st.candidates.iter().find(|c| c.value == value)
}

pub fn err_code(value: &Value) -> &str {
    value
        .get("error")
        .and_then(|e| e.get("code"))
        .and_then(|c| c.as_str())
        .unwrap_or("")
}

pub fn err_message(value: &Value) -> &str {
    value
        .get("error")
        .and_then(|e| e.get("message"))
        .and_then(|m| m.as_str())
        .unwrap_or("")
}

/// Recursively scan files under `dir` and return `(path, needle)` matches.
/// Used to prove configured keys never land in persisted state/logs.
pub fn scan_dir_for_text(dir: &Path, needle: &str) -> Vec<PathBuf> {
    let mut hits = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(current) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&current) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(meta) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            if meta.is_dir() {
                stack.push(path);
            } else if meta.is_file() && meta.len() <= 32 * 1024 * 1024 {
                if let Ok(bytes) = std::fs::read(&path) {
                    if String::from_utf8_lossy(&bytes).contains(needle) {
                        hits.push(path);
                    }
                }
            }
        }
    }
    hits
}

/// Count the files below `dir` whose name matches `name`.
pub fn count_files_named(dir: &Path, name: &str) -> usize {
    let mut count = 0;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(current) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&current) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(meta) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            if meta.is_dir() {
                stack.push(path);
            } else if path.file_name().and_then(|n| n.to_str()) == Some(name) {
                count += 1;
            }
        }
    }
    count
}

// ---------------------------------------------------------------------------
// Misc helpers
// ---------------------------------------------------------------------------

pub fn sha256_hex(bytes: &[u8]) -> String {
    baton::util::sha256_hex(bytes)
}

/// Unique-but-deterministic names for parallel shell tasks (e.g. "task-1").
pub fn numbered_names(prefix: &str, count: usize) -> Vec<String> {
    (1..=count).map(|i| format!("{prefix}-{i}")).collect()
}

/// A process-wide counter mostly useful to keep per-test request ids unique.
pub fn unique_suffix() -> u64 {
    static COUNTER: AtomicUsize = AtomicUsize::new(0);
    COUNTER.fetch_add(1, Ordering::SeqCst) as u64
}

/// Await an `Arc<Notify>` gate with a timeout, panicking with a label.
pub async fn expect_notified(notify: &Notify, label: &str, timeout: Duration) {
    match tokio::time::timeout(timeout, notify.notified()).await {
        Ok(()) => {}
        Err(_) => panic!("等待通知“{label}”超时"),
    }
}

/// Wait until `path` exists, then read its bytes.
pub async fn wait_and_read(path: &Path, timeout: Duration) -> Vec<u8> {
    wait_for_file(path, timeout)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    read_bytes(path)
}

/// Wrapper so tests can hold a fault configuration before starting the app.
pub fn faults_with_commit_pause(entered: Arc<Notify>, release: Arc<Notify>) -> Arc<Faults> {
    let mut faults = Faults::new();
    faults.pause_after_round_commit = Some(entered);
    faults.release_after_round_commit = release;
    Arc::new(faults)
}

/// Build the default config used by restarts; kept as a named function so
/// restart tests pass the identical policy on both boots.
pub fn restart_config(data_dir: &Path) -> AppConfig {
    standard_config(data_dir)
}

/// Wait until the problem's state satisfies a predicate on the tuple
/// `(status, workflow_calls, tasks.len())`, returning the matching state.
pub async fn wait_waiting_user(app: &TestApp, problem_id: &str, label: &str) -> ProblemState {
    app.wait_state(problem_id, label, Duration::from_secs(20), |st| {
        st.problem.status == ProblemStatus::WaitingUser
    })
    .await
}

/// Await a future while polling `events` for a kind; handy for gated flows.
pub async fn expect_event_kind(
    app: &TestApp,
    problem_id: &str,
    kind: &str,
    timeout: Duration,
) -> EventsResponse {
    app.wait_events(problem_id, &format!("event {kind}"), timeout, |ev| {
        event_count(ev, kind) > 0
    })
    .await
}

/// Simple map of event kind -> count for compact assertions.
pub fn kind_counts(events: &EventsResponse) -> HashMap<String, usize> {
    let mut out = HashMap::new();
    for event in &events.events {
        *out.entry(event.kind.clone()).or_insert(0) += 1;
    }
    out
}

/// A tiny async mutex wrapper used by tests that coordinate two HTTP requests
/// and want to record which one wins first.
pub struct SerialGate {
    inner: AsyncMutex<()>,
    pub order: Mutex<Vec<String>>,
}

impl SerialGate {
    pub fn new() -> Self {
        Self {
            inner: AsyncMutex::new(()),
            order: Mutex::new(Vec::new()),
        }
    }

    pub async fn run(&self, label: &str) {
        let _guard = self.inner.lock().await;
        self.order
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(label.to_string());
    }
}

/// Build a multipart restore/retry request body when a test needs a custom
/// `request_id` to test idempotency.
pub fn restore_req(request_id: &str, expected_control_version: Option<i64>) -> RestoreRequest {
    RestoreRequest {
        request_id: Some(request_id.to_string()),
        expected_control_version,
    }
}

pub fn retry_req(request_id: &str, expected_control_version: Option<i64>) -> RetryTaskRequest {
    RetryTaskRequest {
        request_id: Some(request_id.to_string()),
        expected_control_version,
    }
}

/// Helper to assert a file's SHA-256 without reading the whole file twice.
pub fn file_sha256(path: &Path) -> String {
    sha256_hex(&read_bytes(path))
}
