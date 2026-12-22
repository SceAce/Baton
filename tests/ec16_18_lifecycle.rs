//! EC-16 / EC-17 / EC-18 acceptance tests.
//!
//! * EC-16: event ordering / SSE replay and catch-up, page refresh never
//!   creates work, and expired event history yields `410 history_expired` plus
//!   an SSE `reset` frame before the page reloads state and resubscribes.
//! * EC-17: two tabs resuming with the same `expected_control_version` have
//!   exactly one winner; an old page resuming/retrying after a stop is rejected
//!   with `stale_control_version` and cannot revive the stopped problem.
//! * EC-18: cost and wall-clock limits stop new planner calls and queued work,
//!   keep already produced content/reports, report which limit tripped, reject
//!   unadjusted resume/retry with `budget_limit_reached`, and resume after one
//!   budget adjustment.
//!
//! The mock scripted planner, HTTP client and SSE helpers come from
//! `tests/common/mod.rs`. Only this file is owned by the EC-16..18 tests.

mod common;

use baton::types::*;
use common::*;
use serde_json::Value;
use std::collections::HashSet;
use std::time::Duration;

// ---------------------------------------------------------------------------
// Small assertion helpers
// ---------------------------------------------------------------------------

fn approx(actual: f64, expected: f64) -> bool {
    (actual - expected).abs() < 1e-9
}

/// Count files named `name` only inside the attempt workspaces of `pid`.
/// Snapshot directories keep a copy of workspace files, so a plain recursive
/// count over the data directory would double-count markers after snapshots.
fn count_attempt_workspace_files(app: &TestApp, pid: &str, name: &str) -> usize {
    count_files_named(
        &app.data_dir().join("problems").join(pid).join("attempts"),
        name,
    )
}

fn seqs_of(events: &[EventView]) -> Vec<i64> {
    events.iter().map(|e| e.seq).collect()
}

/// Assert `events` is exactly the contiguous sequence `start..=end`, in order,
/// with no gaps and unique event ids.
fn assert_event_window(pid: &str, events: &[EventView], start: i64, end: i64, label: &str) {
    let expected: Vec<i64> = (start..=end).collect();
    assert_eq!(
        seqs_of(events),
        expected,
        "{label}: 事件序号必须从 {start} 到 {end} 连续递增且无重复（实际 {:?}）",
        seqs_of(events)
    );
    let mut ids = HashSet::new();
    for ev in events {
        assert!(
            ids.insert(ev.event_id.clone()),
            "{label}: 重复的 event_id {}",
            ev.event_id
        );
        assert_eq!(
            ev.event_id,
            format!("evt_{pid}_{}", ev.seq),
            "{label}: seq {} 的 event_id 格式异常",
            ev.seq
        );
    }
}

fn sse_seq(ev: &SseEvent) -> i64 {
    let id = ev
        .id
        .as_deref()
        .unwrap_or_else(|| panic!("SSE 事件缺少 id: {ev:?}"));
    id.parse::<i64>()
        .unwrap_or_else(|_| panic!("SSE id 不是事件序号: {id}"))
}

fn sse_event_view(ev: &SseEvent) -> EventView {
    serde_json::from_str(&ev.data)
        .unwrap_or_else(|e| panic!("SSE data 不是有效 EventView: {e}: {}", ev.data))
}

fn sse_seqs(events: &[SseEvent]) -> Vec<i64> {
    events.iter().map(sse_seq).collect()
}

/// Assert an SSE replay/catch-up matches the REST `/events` view one-to-one.
fn assert_sse_matches_events(sse: &[SseEvent], rest: &[EventView], label: &str) {
    assert_eq!(
        sse.len(),
        rest.len(),
        "{label}: SSE 与 REST 事件数量不一致（SSE={:?}, REST={:?}）",
        sse_seqs(sse),
        seqs_of(rest)
    );
    let mut seen = HashSet::new();
    for (i, (s, r)) in sse.iter().zip(rest.iter()).enumerate() {
        assert!(s.event.is_none(), "{label}: 普通事件不应带 event 名: {s:?}");
        assert_eq!(sse_seq(s), r.seq, "{label}: 第 {i} 个 SSE 事件序号不匹配");
        assert!(seen.insert(r.seq), "{label}: SSE 出现重复序号 {}", r.seq);
        let parsed = sse_event_view(s);
        assert_eq!(parsed.seq, r.seq, "{label}: seq 不一致");
        assert_eq!(parsed.event_id, r.event_id, "{label}: event_id 不一致");
        assert_eq!(parsed.kind, r.kind, "{label}: seq {} 的 type 不一致", r.seq);
        assert_eq!(
            parsed.payload, r.payload,
            "{label}: seq {} 的 payload 不一致",
            r.seq
        );
        assert_eq!(
            parsed.created_at, r.created_at,
            "{label}: seq {} 的 created_at 不一致",
            r.seq
        );
    }
}

fn control_actions<'a>(events: &'a EventsResponse, action: &str) -> Vec<&'a EventView> {
    events_of_kind(events, "control_changed")
        .into_iter()
        .filter(|e| e.payload.get("action").and_then(|v| v.as_str()) == Some(action))
        .collect()
}

/// `control_changed` events that represent continuing the problem (`resume`
/// from paused, `retry_resume` from waiting_user).
fn resume_control_events(events: &EventsResponse) -> Vec<&EventView> {
    events_of_kind(events, "control_changed")
        .into_iter()
        .filter(|e| {
            matches!(
                e.payload.get("action").and_then(|v| v.as_str()),
                Some("resume") | Some("retry_resume")
            )
        })
        .collect()
}

fn waiting_code(event: &EventView) -> Option<&str> {
    event
        .payload
        .pointer("/waiting_reason/code")
        .and_then(|v| v.as_str())
}

fn waiting_events_of_code<'a>(events: &'a EventsResponse, code: &str) -> Vec<&'a EventView> {
    events_of_kind(events, "waiting")
        .into_iter()
        .filter(|e| waiting_code(e) == Some(code))
        .collect()
}

// ---------------------------------------------------------------------------
// EC-16: SSE replay, catch-up and refresh
// ---------------------------------------------------------------------------

/// EC-16 basic: REST `/events` and SSE replay deliver the same strictly
/// increasing, duplicate-free sequence. Catch-up after a cursor (both REST
/// `after` and SSE `Last-Event-ID`/`after`) neither skips nor repeats events,
/// and refreshing state/subscribing again never creates tasks or model calls.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ec16_sse_and_events_replay_catchup_and_refresh_do_not_create_tasks() {
    let planner = ScriptedPlanner::new();
    planner.push_plan(plan_with_tasks(vec![
        shell_spec_req(
            "快速任务A",
            "printf 'alpha-output\\n' > a.txt; printf 'alpha-output\\n'",
            vec![req("sample.txt")],
        ),
        shell_spec_req(
            "快速任务B",
            "printf 'beta-output\\n' > b.txt; printf 'beta-output\\n'",
            vec![req("sample.txt")],
        ),
    ]));
    let app = TestApp::with_scripted(planner.clone(), |_| {}).await;
    let created = app
        .create(
            CreateReq::new("事件补取与刷新不重复派发")
                .title("EC-16 SSE 补取")
                .text("sample.txt", "alpha\nbeta\nalpha\n"),
        )
        .await;
    let pid = created.problem_id.clone();

    // Settle the whole initial flow: both tasks created, run, reported, processed.
    let settled = app
        .wait_state(
            &pid,
            "两任务完成、报告处理完并等待用户",
            Duration::from_secs(30),
            |st| {
                st.problem.status == ProblemStatus::WaitingUser
                    && st.tasks.len() == 2
                    && st.tasks.iter().all(|t| t.status == TaskStatus::Completed)
                    && st.reports.len() == 2
                    && st.reports.iter().all(|r| r.processed_round.is_some())
            },
        )
        .await;

    let initial_calls = planner.calls();
    assert!(
        initial_calls >= 2,
        "initial round + at least one report round expected, got {initial_calls}"
    );
    assert_eq!(
        settled.usage.workflow_calls as usize, initial_calls,
        "usage.workflow_calls must equal the real number of planner calls"
    );
    let initial_version = settled.problem.control_version;
    let last_seq = settled.last_event_seq;
    let events = app.all_events(&pid).await;
    assert_eq!(
        events.min_seq, 1,
        "no retention configured: history starts at seq 1"
    );
    assert_eq!(events.last_seq, last_seq);
    assert_eq!(events.events.len() as i64, last_seq);
    assert_event_window(&pid, &events.events, 1, last_seq, "initial events");
    assert_eq!(event_count(&events, "problem_created"), 1);
    assert_eq!(event_count(&events, "material_added"), 1);
    assert_eq!(
        event_count(&events, "round_started") as usize,
        initial_calls
    );
    assert_eq!(
        event_count(&events, "round_committed") as usize,
        initial_calls
    );
    assert_eq!(event_count(&events, "task_created"), 2);
    assert_eq!(event_count(&events, "task_started"), 2);
    assert_eq!(event_count(&events, "task_finished"), 2);
    assert_eq!(event_count(&events, "report_received"), 2);
    assert_eq!(event_count(&events, "waiting"), 1);
    let task_created_before = event_count(&events, "task_created");

    // 1) Full SSE replay from after=0 matches REST exactly.
    let mut replay = SseClient::connect(&app, &pid, 0).await;
    let replayed = replay
        .collect_until(
            "SSE 回放追平 last_event_seq",
            Duration::from_secs(15),
            |ev| ev.id.as_deref().and_then(|s| s.parse::<i64>().ok()) == Some(last_seq),
        )
        .await;
    assert_eq!(
        sse_seqs(&replayed),
        (1..=last_seq).collect::<Vec<_>>(),
        "SSE replay must cover every seq exactly once in order"
    );
    assert_sse_matches_events(&replayed, &events.events, "full SSE replay");
    drop(replay);

    // 2) Page refresh: load state + events + subscribe at the current cursor;
    // nothing may be created, appended or re-dispatched.
    let state_refreshed = app.get_state(&pid).await;
    assert_eq!(state_refreshed.last_event_seq, last_seq);
    assert_eq!(state_refreshed.problem.control_version, initial_version);
    let events_after_last = app.events(&pid, last_seq).await;
    assert!(events_after_last.events.is_empty());
    assert_eq!(events_after_last.last_seq, last_seq);
    assert_eq!(
        app.list_problems()
            .await
            .problems
            .iter()
            .find(|p| p.id == pid)
            .map(|p| p.task_count),
        Some(2),
        "list view must report the two existing tasks"
    );
    let mut idle_sub = SseClient::connect(&app, &pid, last_seq).await;
    assert!(
        idle_sub
            .next_event(Duration::from_millis(400))
            .await
            .is_none(),
        "subscribing at the current cursor must not replay old events"
    );
    let _ = app.get_state(&pid).await;
    let _ = app.all_events(&pid).await;
    quiet_ms(300).await;

    let after_refresh = app.get_state(&pid).await;
    assert_eq!(after_refresh.problem.status, ProblemStatus::WaitingUser);
    assert_eq!(
        after_refresh.problem.control_version, initial_version,
        "refresh must not change control state"
    );
    assert_eq!(
        after_refresh.last_event_seq, last_seq,
        "refresh/re-read must not append events"
    );
    assert_eq!(after_refresh.tasks.len(), 2);
    assert_eq!(
        after_refresh
            .tasks
            .iter()
            .map(|t| t.attempt_count)
            .sum::<i64>(),
        2,
        "refresh must not create attempts or tasks"
    );
    assert_eq!(
        planner.calls(),
        initial_calls,
        "refresh must not call the planner"
    );
    assert_eq!(
        app.list_problems()
            .await
            .problems
            .iter()
            .find(|p| p.id == pid)
            .map(|p| p.task_count),
        Some(2),
        "task_created count (task table) must be unchanged by refresh"
    );
    assert_eq!(
        event_count(&app.all_events(&pid).await, "task_created"),
        task_created_before,
        "task_created events must be unchanged by refresh"
    );
    drop(idle_sub);

    // 3) A follow-up message starts one new round. Subscribe live from the old
    // cursor (SSE `after=`) and verify every new event arrives, in order.
    let cursor1 = after_refresh.last_event_seq;
    let mut live = SseClient::connect(&app, &pid, cursor1).await;
    let msg = "请结合已有报告再确认一次";
    let msg_state = app.message(&pid, msg, false, false).await;
    assert!(
        msg_state.last_event_seq > cursor1,
        "posting a message must append events"
    );
    let live_events = live
        .collect_until(
            "SSE 收到续传后的 waiting 事件",
            Duration::from_secs(20),
            |ev| sse_event_view(ev).kind == "waiting",
        )
        .await;

    let final_state = app
        .wait_state(
            &pid,
            "续传 round 处理消息后回到等待",
            Duration::from_secs(20),
            |st| {
                st.problem.status == ProblemStatus::WaitingUser
                    && st.messages.len() == 1
                    && st.messages.iter().all(|m| m.processed_round.is_some())
            },
        )
        .await;
    let final_last = final_state.last_event_seq;
    assert_eq!(
        planner.calls(),
        initial_calls + 1,
        "the follow-up message must add exactly one model round"
    );
    assert_eq!(final_state.usage.workflow_calls as usize, initial_calls + 1);
    assert_eq!(
        final_state.tasks.len(),
        2,
        "a follow-up message must not create tasks"
    );
    assert_eq!(
        final_state
            .tasks
            .iter()
            .map(|t| t.attempt_count)
            .sum::<i64>(),
        2
    );
    let last_ctx = planner.last_context().expect("follow-up context");
    assert_eq!(last_ctx.planning_reason, "new_messages");
    assert_eq!(
        last_ctx.new_messages.last().map(|m| m.content.as_str()),
        Some(msg)
    );
    assert_eq!(
        final_state.messages[0].processed_round,
        Some(final_state.runs.len() as i64)
    );

    let live_seqs = sse_seqs(&live_events);
    assert_eq!(
        live_seqs,
        (cursor1 + 1..=final_last).collect::<Vec<_>>(),
        "live SSE must deliver all new events exactly once and in order"
    );
    let live_kinds: Vec<String> = live_events
        .iter()
        .map(|ev| sse_event_view(ev).kind)
        .collect();
    assert_eq!(
        live_kinds,
        vec![
            "message_added".to_string(),
            "control_changed".to_string(),
            "round_started".to_string(),
            "round_committed".to_string(),
            "waiting".to_string(),
        ],
        "follow-up message flow should emit exactly these events"
    );
    let auto_resume = live_events
        .iter()
        .map(sse_event_view)
        .find(|ev| ev.kind == "control_changed")
        .expect("auto_resume event");
    assert_eq!(
        auto_resume.payload.get("action").and_then(|v| v.as_str()),
        Some("auto_resume_message")
    );
    drop(live);

    // REST catch-up after the old cursor matches the live SSE stream.
    let rest_from_cursor1 = app.events(&pid, cursor1).await;
    assert_eq!(rest_from_cursor1.last_seq, final_last);
    assert_eq!(rest_from_cursor1.min_seq, 1);
    assert_event_window(
        &pid,
        &rest_from_cursor1.events,
        cursor1 + 1,
        final_last,
        "REST catch-up after cursor1",
    );
    assert_sse_matches_events(
        &live_events,
        &rest_from_cursor1.events,
        "live SSE vs REST catch-up",
    );

    // 4) Last-Event-ID catch-up from a mid-history cursor resumes exactly after it.
    let cursor_mid = events
        .events
        .iter()
        .find(|e| e.kind == "task_created")
        .map(|e| e.seq)
        .expect("an initial task_created event");
    assert!(cursor_mid < cursor1);
    let resumed_rest = app.events(&pid, cursor_mid).await;
    assert_event_window(
        &pid,
        &resumed_rest.events,
        cursor_mid + 1,
        final_last,
        "REST catch-up after mid cursor",
    );
    let mut resume = SseClient::connect_last_event_id(&app, &pid, cursor_mid).await;
    let resumed_sse = resume
        .collect_until("SSE Last-Event-ID 追平", Duration::from_secs(15), |ev| {
            ev.id.as_deref().and_then(|s| s.parse::<i64>().ok()) == Some(final_last)
        })
        .await;
    let resumed_seqs = sse_seqs(&resumed_sse);
    assert!(
        resumed_seqs.iter().all(|seq| *seq > cursor_mid),
        "Last-Event-ID must not replay events at or before the cursor: {resumed_seqs:?}"
    );
    assert_eq!(
        resumed_seqs,
        (cursor_mid + 1..=final_last).collect::<Vec<_>>(),
        "Last-Event-ID catch-up must be gap-free"
    );
    assert_sse_matches_events(&resumed_sse, &resumed_rest.events, "Last-Event-ID catch-up");
    drop(resume);

    // 5) The full history is still contiguous, and another refresh changes nothing.
    let all_final = app.all_events(&pid).await;
    assert_event_window(&pid, &all_final.events, 1, final_last, "final history");
    assert_eq!(event_count(&all_final, "task_created"), 2);
    assert_eq!(event_count(&all_final, "task_started"), 2);

    let calls_before_last_refresh = planner.calls();
    let before_last_refresh = app.get_state(&pid).await;
    let _ = app.get_state(&pid).await;
    let _ = app.all_events(&pid).await;
    quiet_ms(300).await;
    let after_last_refresh = app.get_state(&pid).await;
    assert_eq!(
        after_last_refresh.problem.control_version,
        before_last_refresh.problem.control_version
    );
    assert_eq!(
        after_last_refresh.last_event_seq, final_last,
        "a second refresh must not append events"
    );
    assert_eq!(
        planner.calls(),
        calls_before_last_refresh,
        "a second refresh must not call the planner"
    );
    assert_eq!(after_last_refresh.tasks.len(), 2);
    assert_eq!(
        event_count(&app.all_events(&pid).await, "task_created"),
        2,
        "refresh never creates tasks"
    );

    app.shutdown().await;
}

/// EC-16 history expiry: with a small `event_retention`, old cursors get
/// `410 history_expired` (with `min_seq`/`last_seq`) and an SSE `reset` frame.
/// After reloading state the page can resubscribe from the fresh cursor and
/// receive new control/message events; none of this creates tasks or calls the
/// planner, and queued work is not duplicated.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ec16_history_expired_returns_410_and_sse_reset_then_resubscribe() {
    let planner = ScriptedPlanner::new();
    planner.push_plan(plan_with_tasks(vec![shell_spec_req(
        "保留窗口内唯一任务",
        "printf 'retention-output\\n' > retention.txt; printf 'retention-output\\n'",
        vec![req("sample.txt")],
    )]));
    let app = TestApp::with_scripted(planner.clone(), |cfg| {
        cfg.event_retention = Some(5);
    })
    .await;
    let created = app
        .create(
            CreateReq::new("事件历史过期后重新读取状态并继续订阅")
                .title("EC-16 事件过期")
                .text("sample.txt", "alpha\n"),
        )
        .await;
    let pid = created.problem_id.clone();

    let waiting = app
        .wait_state(
            &pid,
            "单任务流程结束并等待用户",
            Duration::from_secs(25),
            |st| {
                st.problem.status == ProblemStatus::WaitingUser
                    && st.tasks.len() == 1
                    && st.tasks.iter().all(|t| t.status == TaskStatus::Completed)
                    && st.reports.len() == 1
                    && st.reports.iter().all(|r| r.processed_round.is_some())
            },
        )
        .await;

    let last = waiting.last_event_seq;
    let min = waiting.min_event_seq;
    assert!(last >= 6, "事件数应超过保留窗口（last={last}, min={min}）");
    assert!(min > 1, "保留窗口应已丢弃旧事件（last={last}, min={min}）");
    assert_eq!(
        last - min + 1,
        5,
        "保留窗口应恰好保留 5 条事件（last={last}, min={min}）"
    );
    let initial_calls = planner.calls();
    assert_eq!(initial_calls, 2, "initial round + report round");
    assert_eq!(waiting.usage.workflow_calls as usize, initial_calls);
    let initial_version = waiting.problem.control_version;
    let task_count_before = app
        .list_problems()
        .await
        .problems
        .iter()
        .find(|p| p.id == pid)
        .map(|p| p.task_count);
    assert_eq!(task_count_before, Some(1));
    assert_eq!(
        waiting.tasks.iter().map(|t| t.attempt_count).sum::<i64>(),
        1
    );

    // --- old REST cursors: 410 gone with min_seq / last_seq -----------------
    let (status, body) = app.events_raw(&pid, 0).await;
    assert_eq!(status, 410, "after=0 must be expired: {body}");
    assert_eq!(err_code(&body), "history_expired");
    assert_eq!(
        body.get("min_seq").and_then(|v| v.as_i64()),
        Some(min),
        "410 body must carry min_seq: {body}"
    );
    assert_eq!(
        body.get("last_seq").and_then(|v| v.as_i64()),
        Some(last),
        "410 body must carry last_seq: {body}"
    );
    assert!(
        !err_message(&body).is_empty(),
        "410 body must explain the expiry: {body}"
    );

    let (status, body) = app.events_raw(&pid, min - 2).await;
    assert_eq!(
        status, 410,
        "a cursor just before the retained window must also be expired: {body}"
    );
    assert_eq!(err_code(&body), "history_expired");
    assert_eq!(body.get("min_seq").and_then(|v| v.as_i64()), Some(min));
    assert_eq!(body.get("last_seq").and_then(|v| v.as_i64()), Some(last));

    // The earliest accepted cursor is min_seq - 1; the tail cursor is accepted too.
    let window = app.events(&pid, min - 1).await;
    assert_event_window(&pid, &window.events, min, last, "retained window");
    assert_eq!(window.min_seq, min);
    assert_eq!(window.last_seq, last);
    let tail = app.events(&pid, last).await;
    assert!(tail.events.is_empty());
    assert_eq!(tail.min_seq, min);
    assert_eq!(tail.last_seq, last);

    // --- old SSE cursors: explicit reset frame (after= and Last-Event-ID) ---
    let mut old_after = SseClient::connect(&app, &pid, 0).await;
    let resets = old_after
        .collect_until("SSE reset (after=0)", Duration::from_secs(10), |ev| {
            ev.event.as_deref() == Some("reset")
        })
        .await;
    assert_eq!(
        resets.len(),
        1,
        "reset must be the first (and only) frame for an expired cursor: {resets:?}"
    );
    let reset = &resets[0];
    assert!(
        reset.id.is_none(),
        "reset frame is not a business event: {reset:?}"
    );
    let data = reset.json();
    assert_eq!(
        data.get("reason").and_then(|v| v.as_str()),
        Some("history_expired")
    );
    assert_eq!(data.get("last_seq").and_then(|v| v.as_i64()), Some(last));
    assert_eq!(data.get("min_seq").and_then(|v| v.as_i64()), Some(min));
    assert!(
        old_after.next_event(Duration::from_secs(2)).await.is_none(),
        "stream must end after the reset frame"
    );
    drop(old_after);

    let mut old_header = SseClient::connect_last_event_id(&app, &pid, min - 2).await;
    let header_resets = old_header
        .collect_until("SSE reset (Last-Event-ID)", Duration::from_secs(10), |ev| {
            ev.event.as_deref() == Some("reset")
        })
        .await;
    assert_eq!(header_resets.len(), 1);
    let data = header_resets[0].json();
    assert_eq!(
        data.get("reason").and_then(|v| v.as_str()),
        Some("history_expired")
    );
    assert_eq!(data.get("last_seq").and_then(|v| v.as_i64()), Some(last));
    assert_eq!(data.get("min_seq").and_then(|v| v.as_i64()), Some(min));
    assert!(old_header
        .next_event(Duration::from_secs(2))
        .await
        .is_none());
    drop(old_header);

    // --- reload state, confirm refresh changed nothing ----------------------
    let reloaded = app.get_state(&pid).await;
    assert_eq!(
        reloaded.last_event_seq, last,
        "page reload reads last_event_seq"
    );
    assert_eq!(
        reloaded.min_event_seq, min,
        "page reload reads min_event_seq"
    );
    assert_eq!(reloaded.problem.status, ProblemStatus::WaitingUser);
    assert_eq!(reloaded.problem.control_version, initial_version);
    assert_eq!(
        planner.calls(),
        initial_calls,
        "reloading state must not call the planner"
    );
    assert_eq!(reloaded.tasks.len(), 1);
    assert_eq!(
        reloaded.tasks.iter().map(|t| t.attempt_count).sum::<i64>(),
        1
    );
    assert_eq!(
        app.list_problems()
            .await
            .problems
            .iter()
            .find(|p| p.id == pid)
            .map(|p| p.task_count),
        Some(1),
        "refresh must not create tasks"
    );
    quiet_ms(200).await;
    let reloaded_again = app.get_state(&pid).await;
    assert_eq!(
        reloaded_again.last_event_seq, last,
        "GET state must not append events"
    );

    // --- resubscribe from the fresh cursor and trigger control + message ----
    let cursor1 = reloaded.last_event_seq;
    let mut live = SseClient::connect(&app, &pid, cursor1).await;
    let paused = app.pause(&pid).await;
    assert_eq!(paused.problem.status, ProblemStatus::Paused);
    assert_eq!(
        paused.problem.control_version,
        initial_version + 1,
        "pause bumps the control version once"
    );
    let pause_events = live
        .collect_until("SSE 收到 pause 事件", Duration::from_secs(10), |ev| {
            sse_event_view(ev).kind == "control_changed"
        })
        .await;
    assert_eq!(pause_events.len(), 1);
    assert_eq!(sse_seq(&pause_events[0]), cursor1 + 1);
    let parsed = sse_event_view(&pause_events[0]);
    assert_eq!(parsed.kind, "control_changed");
    assert_eq!(
        parsed.payload.get("action").and_then(|v| v.as_str()),
        Some("pause")
    );
    assert_eq!(
        parsed
            .payload
            .get("control_version")
            .and_then(|v| v.as_i64()),
        Some(paused.problem.control_version)
    );
    assert_eq!(
        planner.calls(),
        initial_calls,
        "pause must not call the planner"
    );
    assert_eq!(paused.tasks.len(), 1);
    assert_eq!(
        paused.tasks.iter().map(|t| t.attempt_count).sum::<i64>(),
        1,
        "control events must not create tasks"
    );
    drop(live);

    let cursor2 = paused.last_event_seq;
    assert_eq!(cursor2, cursor1 + 1);
    let mut live_msg = SseClient::connect(&app, &pid, cursor2).await;
    let msg_state = app
        .message(&pid, "暂停期间补充一条消息", false, false)
        .await;
    assert_eq!(
        msg_state.problem.status,
        ProblemStatus::Paused,
        "a message while paused must not resume the problem"
    );
    let msg_events = live_msg
        .collect_until(
            "SSE 收到 message_added 事件",
            Duration::from_secs(10),
            |ev| sse_event_view(ev).kind == "message_added",
        )
        .await;
    assert_eq!(msg_events.len(), 1);
    assert_eq!(sse_seq(&msg_events[0]), cursor2 + 1);
    let parsed = sse_event_view(&msg_events[0]);
    assert_eq!(parsed.kind, "message_added");
    assert_eq!(msg_state.messages.len(), 1);
    assert_eq!(msg_state.messages[0].processed_round, None);
    assert_eq!(
        planner.calls(),
        initial_calls,
        "a message while paused must not call the planner"
    );
    assert_eq!(msg_state.last_event_seq, cursor2 + 1);
    assert_eq!(msg_state.tasks.len(), 1);
    assert_eq!(
        msg_state.tasks.iter().map(|t| t.attempt_count).sum::<i64>(),
        1,
        "message event must not create tasks"
    );
    assert_eq!(
        app.list_problems()
            .await
            .problems
            .iter()
            .find(|p| p.id == pid)
            .map(|p| p.task_count),
        Some(1)
    );
    drop(live_msg);

    // Catch-up from the original pre-expiry cursor now yields pause+message
    // with no gaps, duplicates or task creation.
    let catchup = app.events(&pid, last).await;
    assert_event_window(
        &pid,
        &catchup.events,
        last + 1,
        last + 2,
        "catch-up after expiry",
    );
    assert_eq!(catchup.last_seq, last + 2);
    assert_eq!(catchup.min_seq, last - 2);
    assert_eq!(event_count(&catchup, "task_created"), 0);
    assert_eq!(
        event_kinds(&catchup),
        vec!["control_changed".to_string(), "message_added".to_string()]
    );

    // --- resume: process the queued message with exactly one new planner call
    let _resumed = app.resume(&pid).await;
    let final_state = app
        .wait_state(
            &pid,
            "恢复后处理暂停期间消息并等待用户",
            Duration::from_secs(25),
            |st| {
                st.problem.status == ProblemStatus::WaitingUser
                    && st.messages.len() == 1
                    && st.messages.iter().all(|m| m.processed_round.is_some())
            },
        )
        .await;
    assert_eq!(
        planner.calls(),
        initial_calls + 1,
        "resume must run exactly one new round for the queued message"
    );
    assert_eq!(final_state.usage.workflow_calls as usize, initial_calls + 1);
    assert_eq!(
        final_state.tasks.len(),
        1,
        "still exactly the original task"
    );
    assert_eq!(
        final_state
            .tasks
            .iter()
            .map(|t| t.attempt_count)
            .sum::<i64>(),
        1,
        "no task was re-created or retried"
    );
    assert_eq!(final_state.reports.len(), 1);
    assert_eq!(
        final_state.reports[0].processed_round,
        Some(2),
        "report processed in round 2"
    );
    assert_eq!(
        final_state.messages[0].processed_round,
        Some(3),
        "message processed in the resume round"
    );
    assert_eq!(
        final_state.problem.control_version,
        paused.problem.control_version + 2,
        "resume + final waiting transition"
    );
    assert_eq!(
        app.list_problems()
            .await
            .problems
            .iter()
            .find(|p| p.id == pid)
            .map(|p| p.task_count),
        Some(1),
        "resume must not create any new task"
    );

    let final_last = final_state.last_event_seq;
    assert_eq!(
        final_last,
        last + 6,
        "resume adds control_changed + round_started + round_committed + waiting"
    );
    assert_eq!(final_state.min_event_seq, last + 2);
    let final_events = app.events(&pid, last + 1).await;
    assert_event_window(
        &pid,
        &final_events.events,
        last + 2,
        final_last,
        "events after resume",
    );
    assert_eq!(
        event_kinds(&final_events),
        vec![
            "message_added".to_string(),
            "control_changed".to_string(),
            "round_started".to_string(),
            "round_committed".to_string(),
            "waiting".to_string(),
        ]
    );
    assert_eq!(event_count(&final_events, "task_created"), 0);
    assert_eq!(event_count(&final_events, "task_started"), 0);
    let resume_events = resume_control_events(&final_events);
    assert_eq!(resume_events.len(), 1);
    assert_eq!(
        resume_events[0]
            .payload
            .get("action")
            .and_then(|v| v.as_str()),
        Some("resume")
    );
    assert_eq!(
        resume_events[0]
            .payload
            .get("budget_adjusted")
            .and_then(|v| v.as_bool()),
        Some(false)
    );
    let final_waits = events_of_kind(&final_events, "waiting");
    assert_eq!(final_waits.len(), 1);
    assert_eq!(waiting_code(final_waits[0]), Some("awaiting_user"));

    app.shutdown().await;
}

// ---------------------------------------------------------------------------
// EC-17: control version single-winner semantics
// ---------------------------------------------------------------------------

/// EC-17: after pause, two tabs send `resume` with the same
/// `expected_control_version`. Exactly one wins (200 running); the other gets
/// 409 `stale_control_version`. The in-flight task is not restarted and the
/// queued task starts exactly once after release.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ec17_two_concurrent_resumes_same_version_exactly_one_wins() {
    let gate = Gate::new();
    let planner = ScriptedPlanner::new();
    planner.push_plan(plan_with_tasks(vec![
        gate.gated_spec_req(
            "暂停时在途任务",
            "inflight",
            "printf 'inflight-output\\n' > inflight.txt; printf 'inflight-output\\n'",
            vec![req("sample.txt")],
        ),
        shell_spec_req(
            "暂停时排队任务",
            "printf 'queued-ran\\n' > queued.txt; printf 'queued-output\\n'",
            vec![req("sample.txt")],
        ),
    ]));
    let app = TestApp::with_scripted(planner.clone(), |cfg| {
        cfg.max_workers = 1;
        cfg.shell_timeout_secs = 60;
    })
    .await;
    let created = app
        .create(
            CreateReq::new("两个标签页同时继续只生效一次")
                .title("EC-17 并发继续")
                .text("sample.txt", "alpha\n"),
        )
        .await;
    let pid = created.problem_id.clone();
    gate.wait_ready("inflight", Duration::from_secs(20)).await;
    let running = app
        .wait_state(
            &pid,
            "一个运行、一个排队",
            Duration::from_secs(15),
            |st| {
                st.tasks.len() == 2
                    && st
                        .tasks
                        .iter()
                        .filter(|t| t.status == TaskStatus::Running)
                        .count()
                        == 1
                    && st
                        .tasks
                        .iter()
                        .filter(|t| t.status == TaskStatus::Queued)
                        .count()
                        == 1
            },
        )
        .await;
    assert_eq!(running.problem.status, ProblemStatus::Running);
    assert_eq!(planner.calls(), 1);
    let queued_task = running
        .tasks
        .iter()
        .find(|t| t.status == TaskStatus::Queued)
        .expect("queued task")
        .clone();

    // Pause: one version bump, the in-flight task keeps running, the queue is held.
    let paused = app.pause(&pid).await;
    assert_eq!(paused.problem.status, ProblemStatus::Paused);
    let paused_version = paused.problem.control_version;
    assert_eq!(paused_version, running.problem.control_version + 1);
    assert_eq!(
        paused
            .tasks
            .iter()
            .filter(|t| t.status == TaskStatus::Running)
            .count(),
        1
    );
    assert_eq!(
        paused
            .tasks
            .iter()
            .filter(|t| t.status == TaskStatus::Queued)
            .count(),
        1
    );

    // Two tabs click resume at the same time, both holding the paused version.
    let resume_req = ctl("resume", Some(paused_version));
    let (r1, r2) = tokio::join!(
        app.control_raw(&pid, &resume_req),
        app.control_raw(&pid, &resume_req),
    );
    let mut successes: Vec<Value> = Vec::new();
    let mut rejections: Vec<Value> = Vec::new();
    for (status, body) in [r1, r2] {
        match status {
            200 => successes.push(body),
            409 => rejections.push(body),
            other => panic!("unexpected resume status {other}: {body}"),
        }
    }
    assert_eq!(
        successes.len(),
        1,
        "exactly one concurrent resume may win; successes={successes:?}, rejections={rejections:?}"
    );
    assert_eq!(
        rejections.len(),
        1,
        "the other concurrent resume must be rejected; rejections={rejections:?}"
    );

    let winner: SimpleResponse =
        serde_json::from_value(successes.pop().unwrap()).expect("winner body SimpleResponse");
    assert!(winner.ok);
    assert_eq!(
        winner.state.problem.status,
        ProblemStatus::Running,
        "the winner must put the problem back to running"
    );
    assert_eq!(
        winner.state.problem.control_version,
        paused_version + 1,
        "the winning resume bumps the control version once"
    );
    assert!(winner.state.problem.waiting_reason.is_none());
    assert_eq!(winner.state.tasks.len(), 2);
    assert_eq!(
        winner
            .state
            .tasks
            .iter()
            .filter(|t| t.status == TaskStatus::Running)
            .count(),
        1,
        "the in-flight task must still be running (not restarted)"
    );
    assert_eq!(
        winner
            .state
            .tasks
            .iter()
            .filter(|t| t.status == TaskStatus::Queued)
            .count(),
        1
    );

    let loser = rejections.pop().unwrap();
    assert_eq!(
        err_code(&loser),
        "stale_control_version",
        "loser body: {loser}"
    );
    assert_eq!(
        loser
            .pointer("/error/details/control_version")
            .and_then(|v| v.as_i64()),
        Some(paused_version + 1),
        "the stale error must tell the old page the current version: {loser}"
    );
    assert_eq!(
        loser
            .pointer("/error/details/status")
            .and_then(|v| v.as_str()),
        Some("running"),
        "the stale error must report the current status: {loser}"
    );
    assert!(!err_message(&loser).is_empty());

    // State/events reflect exactly one resume; no duplicate rounds were started.
    let after = app.get_state(&pid).await;
    assert_eq!(after.problem.status, ProblemStatus::Running);
    assert_eq!(after.problem.control_version, paused_version + 1);
    assert_eq!(
        planner.calls(),
        1,
        "concurrent resumes must not start duplicate rounds"
    );
    assert_eq!(after.tasks.len(), 2);
    assert_eq!(after.tasks.iter().map(|t| t.attempt_count).sum::<i64>(), 2);
    assert_eq!(
        after
            .tasks
            .iter()
            .find(|t| t.id == queued_task.id)
            .map(|t| t.status),
        Some(TaskStatus::Queued),
        "the queued task stays queued while max_workers=1 is occupied"
    );
    let events = app.all_events(&pid).await;
    assert_eq!(control_actions(&events, "pause").len(), 1);
    assert_eq!(
        control_actions(&events, "resume").len(),
        1,
        "only the winning resume may be recorded"
    );
    assert_eq!(event_count(&events, "task_started"), 1);
    assert_eq!(event_count(&events, "round_started"), 1);

    // Release the in-flight task: both tasks complete once and reports are processed.
    gate.release("inflight");
    let settled = app
        .wait_state(
            &pid,
            "继续后两任务各完成一次",
            Duration::from_secs(30),
            |st| {
                st.problem.status == ProblemStatus::WaitingUser
                    && st.tasks.len() == 2
                    && st.tasks.iter().all(|t| t.status == TaskStatus::Completed)
                    && st.reports.len() == 2
                    && st.reports.iter().all(|r| r.processed_round.is_some())
            },
        )
        .await;
    for task in &settled.tasks {
        assert_eq!(
            task.attempt_count,
            1,
            "task {} must run exactly once: {}",
            task.title,
            describe_state(&settled)
        );
        assert_eq!(task.attempts.len(), 1);
        assert_eq!(task.attempts[0].status, AttemptStatus::Completed);
    }
    assert_eq!(settled.reports.len(), 2);
    assert_eq!(
        settled
            .reports
            .iter()
            .map(|r| r.attempt_id.clone())
            .collect::<HashSet<_>>()
            .len(),
        2,
        "the two reports must come from two distinct attempts"
    );
    let calls_after = planner.calls();
    assert!(
        calls_after >= 2,
        "reports must drive new rounds: calls={calls_after}"
    );
    assert_eq!(settled.usage.workflow_calls as usize, calls_after);
    assert_eq!(settled.runs.len() as usize, calls_after);

    let events = app.all_events(&pid).await;
    assert_eq!(
        control_actions(&events, "resume").len(),
        1,
        "settling must not record a duplicate resume"
    );
    assert_eq!(event_count(&events, "task_created"), 2);
    assert_eq!(
        event_count(&events, "task_started"),
        2,
        "each task must start exactly once"
    );
    assert_eq!(event_count(&events, "task_finished"), 2);
    assert_eq!(event_count(&events, "report_received"), 2);
    assert_eq!(event_count(&events, "task_cancelled"), 0);

    let inflight_task = task_by_title(&settled, "暂停时在途任务");
    let queued_after = task_by_title(&settled, "暂停时排队任务");
    assert!(
        app.data_dir()
            .join(&inflight_task.attempts[0].workspace_path)
            .join("inflight.txt")
            .exists(),
        "in-flight task must have finished after resume"
    );
    assert!(
        app.data_dir()
            .join(&queued_after.attempts[0].workspace_path)
            .join("queued.txt")
            .exists(),
        "queued task must run exactly once after resume"
    );
    assert_eq!(
        count_attempt_workspace_files(&app, &pid, "queued.txt"),
        1,
        "queued task must run exactly once after resume"
    );
    assert_eq!(
        count_attempt_workspace_files(&app, &pid, "inflight.txt"),
        1,
        "in-flight task must run exactly once"
    );

    app.shutdown().await;
}

/// EC-17 old page: a page holding the pre-stop control version clicks
/// resume/retry after the problem has settled to `stopped`. Every stale call is
/// rejected with `stale_control_version`; with the newest version only
/// restart is allowed. The problem stays stopped and no events are appended.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ec17_old_page_after_stop_is_rejected_and_stays_stopped() {
    let gate = Gate::new();
    let planner = ScriptedPlanner::new();
    planner.push_plan(plan_with_tasks(vec![
        gate.gated_spec_req(
            "停止时在途任务",
            "stop-inflight",
            "printf 'inflight-output\\n' > inflight.txt; printf 'inflight-output\\n'",
            vec![req("sample.txt")],
        ),
        shell_spec_req(
            "停止时排队任务",
            "printf 'queued-ran\\n' > queued.txt; printf 'queued-output\\n'",
            vec![req("sample.txt")],
        ),
    ]));
    let app = TestApp::with_scripted(planner.clone(), |cfg| {
        cfg.max_workers = 1;
        cfg.shell_timeout_secs = 60;
    })
    .await;
    let created = app
        .create(
            CreateReq::new("停止后旧页面点继续")
                .title("EC-17 停止后旧页面")
                .text("sample.txt", "alpha\n"),
        )
        .await;
    let pid = created.problem_id.clone();
    gate.wait_ready("stop-inflight", Duration::from_secs(20))
        .await;
    let running = app
        .wait_state(
            &pid,
            "一个运行、一个排队",
            Duration::from_secs(15),
            |st| {
                st.tasks.len() == 2
                    && st
                        .tasks
                        .iter()
                        .filter(|t| t.status == TaskStatus::Running)
                        .count()
                        == 1
                    && st
                        .tasks
                        .iter()
                        .filter(|t| t.status == TaskStatus::Queued)
                        .count()
                        == 1
            },
        )
        .await;
    // The old page still holds this pre-stop version.
    let old_version = running.problem.control_version;
    let run_task_id = running
        .tasks
        .iter()
        .find(|t| t.status == TaskStatus::Running)
        .expect("running task")
        .id
        .clone();
    let queued_task_id = running
        .tasks
        .iter()
        .find(|t| t.status == TaskStatus::Queued)
        .expect("queued task")
        .id
        .clone();

    // User stops the problem: queued task is cancelled, in-flight task signalled.
    let stopping = app.control(&pid, ctl("stop", Some(old_version))).await;
    assert!(
        matches!(
            stopping.problem.status,
            ProblemStatus::Stopping | ProblemStatus::Stopped
        ),
        "stop response should be stopping or already stopped: {}",
        describe_state(&stopping)
    );
    assert!(
        stopping.problem.control_version > old_version,
        "stop must bump the control version: {}",
        describe_state(&stopping)
    );

    // Release the gated task so the stop settles.
    gate.release("stop-inflight");
    let stopped = app
        .wait_state(
            &pid,
            "停止收敛为 stopped",
            Duration::from_secs(25),
            |st| {
                st.problem.status == ProblemStatus::Stopped
                    && st.tasks.len() == 2
                    && st.tasks.iter().all(|t| t.status == TaskStatus::Cancelled)
                    && st.reports.len() == 2
            },
        )
        .await;
    let current_version = stopped.problem.control_version;
    assert_eq!(
        current_version,
        old_version + 2,
        "stop (stopping) + stopped transition must bump the version twice"
    );
    assert_eq!(stopped.problem.waiting_reason, None);
    let last_seq_before = stopped.last_event_seq;
    let calls_before = planner.calls();
    assert_eq!(calls_before, 1);
    assert_eq!(
        stopped.tasks.iter().map(|t| t.attempt_count).sum::<i64>(),
        2
    );

    // --- old page actions: stale_control_version ---------------------------
    let (status, body) = app
        .control_raw(&pid, &ctl("resume", Some(old_version)))
        .await;
    assert_eq!(status, 409, "old-page resume must be rejected: {body}");
    assert_eq!(err_code(&body), "stale_control_version");
    assert_eq!(
        body.pointer("/error/details/control_version")
            .and_then(|v| v.as_i64()),
        Some(current_version),
        "stale resume must report the current version: {body}"
    );
    assert_eq!(
        body.pointer("/error/details/status")
            .and_then(|v| v.as_str()),
        Some("stopped")
    );

    let (status, body) = app
        .control_raw(&pid, &ctl("retry", Some(old_version)))
        .await;
    assert_eq!(
        status, 409,
        "old-page control retry must be rejected: {body}"
    );
    assert_eq!(err_code(&body), "stale_control_version");
    assert_eq!(
        body.pointer("/error/details/control_version")
            .and_then(|v| v.as_i64()),
        Some(current_version)
    );
    assert_eq!(
        body.pointer("/error/details/status")
            .and_then(|v| v.as_str()),
        Some("stopped")
    );

    let (status, body) = app
        .retry_task_raw(&pid, &run_task_id, Some(old_version))
        .await;
    assert_eq!(status, 409, "old-page task retry must be rejected: {body}");
    assert_eq!(err_code(&body), "stale_control_version");
    assert_eq!(
        body.pointer("/error/details/control_version")
            .and_then(|v| v.as_i64()),
        Some(current_version)
    );
    assert_eq!(
        body.pointer("/error/details/status")
            .and_then(|v| v.as_str()),
        Some("stopped")
    );

    // --- even the newest version cannot resume/retry a stopped problem -----
    let (status, body) = app
        .control_raw(&pid, &ctl("resume", Some(current_version)))
        .await;
    assert_eq!(
        status, 409,
        "resume on stopped must be invalid_state: {body}"
    );
    assert_eq!(err_code(&body), "invalid_state");

    let (status, body) = app
        .control_raw(&pid, &ctl("retry", Some(current_version)))
        .await;
    assert_eq!(
        status, 409,
        "control retry on stopped must be invalid_state: {body}"
    );
    assert_eq!(err_code(&body), "invalid_state");

    let (status, body) = app
        .retry_task_raw(&pid, &queued_task_id, Some(current_version))
        .await;
    assert_eq!(
        status, 409,
        "task retry on stopped must be rejected: {body}"
    );
    assert_eq!(err_code(&body), "problem_stopped");

    // --- nothing above revived the problem or appended events --------------
    quiet_ms(300).await;
    let after = app.get_state(&pid).await;
    assert_eq!(
        after.problem.status,
        ProblemStatus::Stopped,
        "old-page actions must not revive a stopped problem"
    );
    assert_eq!(
        after.problem.control_version, current_version,
        "rejected controls must not bump the version"
    );
    assert_eq!(after.problem.waiting_reason, None);
    assert_eq!(
        after.last_event_seq, last_seq_before,
        "rejected controls must not append events"
    );
    assert_eq!(after.tasks.len(), 2);
    assert_eq!(after.tasks.iter().map(|t| t.attempt_count).sum::<i64>(), 2);
    assert!(after
        .tasks
        .iter()
        .all(|t| t.status == TaskStatus::Cancelled));
    assert_eq!(after.reports.len(), 2);
    assert_eq!(
        planner.calls(),
        calls_before,
        "a stopped problem must not call the planner"
    );
    assert_eq!(after.usage.workflow_calls as usize, calls_before);

    let tail = app.events(&pid, last_seq_before).await;
    assert!(
        tail.events.is_empty(),
        "unexpected events after stopped: {:?}",
        event_kinds(&tail)
    );
    assert_eq!(tail.last_seq, last_seq_before);

    let events = app.all_events(&pid).await;
    let actions: Vec<String> = events_of_kind(&events, "control_changed")
        .iter()
        .filter_map(|e| {
            e.payload
                .get("action")
                .and_then(|v| v.as_str())
                .map(str::to_string)
        })
        .collect();
    assert_eq!(
        actions,
        vec!["stop".to_string(), "stopped".to_string()],
        "only stop/stopped control transitions may be recorded"
    );
    assert_eq!(event_count(&events, "task_created"), 2);
    assert_eq!(event_count(&events, "task_started"), 1);
    assert_eq!(event_count(&events, "round_started"), 1);
    assert_eq!(event_count(&events, "round_committed"), 1);
    assert_eq!(
        count_files_named(app.data_dir(), "queued.txt"),
        0,
        "queued task must never run"
    );
    assert_eq!(
        count_files_named(app.data_dir(), "inflight.txt"),
        0,
        "in-flight task was cancelled before finishing"
    );

    app.shutdown().await;
}

// ---------------------------------------------------------------------------
// EC-18: cost and wall-clock limits
// ---------------------------------------------------------------------------

/// EC-18 cost: round 1 costs $0.03 with one gated task running and one queued.
/// A message triggers round 2 while the task is still in-flight; that reply
/// costs another $0.03, pushing spend ($0.06) past the $0.05 limit. From then
/// on: no planner call, queued tasks (including the one created at the limit)
/// never start, the in-flight report is retained, and existing conclusions/
/// facts stay readable. An unadjusted resume/retry is rejected with
/// `budget_limit_reached`; one adjustment to $0.12 resumes, runs the queue and
/// restores new planner calls.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ec18_cost_limit_blocks_new_calls_and_queue_then_adjust_resumes() {
    let gate = Gate::new();
    let planner = ScriptedPlanner::new();
    let first_plan = plan_tasks_conclusion(
        vec![
            gate.gated_spec_req(
                "在途任务",
                "cost-inflight",
                "printf 'inflight-output\\n' > inflight.txt; printf 'inflight-output\\n'",
                vec![req("sample.txt")],
            ),
            shell_spec_req(
                "费用上限前排队任务",
                "printf 'queued-b-ran\\n' > queued_b.txt; printf 'queued-b-output\\n'",
                vec![req("sample.txt")],
            ),
        ],
        "首轮结论：已有结论可查",
        &["已有事实A"],
    );
    planner.push_plan_result(plan_result_with_cost(first_plan, 0.03));
    let second_plan = plan_tasks_conclusion(
        vec![shell_spec_req(
            "上限后的新任务C",
            "printf 'limit-c-ran\\n' > limit_c.txt; printf 'limit-c-output\\n'",
            vec![req("sample.txt")],
        )],
        "费用上限前的结论",
        &["费用触发前的事实B"],
    );
    planner.push_gated_plan_result(plan_result_with_cost(second_plan, 0.03));
    // Any later round (after the budget adjustment) is free and empty.
    planner.set_default_plan(empty_plan());

    let app = TestApp::with_scripted(planner.clone(), |cfg| {
        cfg.max_workers = 1;
        cfg.shell_timeout_secs = 60;
    })
    .await;
    let created = app
        .create(
            CreateReq::new("费用达到上限后停止新调用和排队任务")
                .title("EC-18 费用上限")
                .text("sample.txt", "alpha\n")
                .budget(Some(0.05), None),
        )
        .await;
    let pid = created.problem_id.clone();
    gate.wait_ready("cost-inflight", Duration::from_secs(20))
        .await;
    let started = app
        .wait_state(
            &pid,
            "首轮任务开始且费用未达上限",
            Duration::from_secs(20),
            |st| {
                st.tasks.len() == 2
                    && st
                        .tasks
                        .iter()
                        .filter(|t| t.status == TaskStatus::Running)
                        .count()
                        == 1
                    && st
                        .tasks
                        .iter()
                        .filter(|t| t.status == TaskStatus::Queued)
                        .count()
                        == 1
                    && approx(st.usage.cost_spent_usd, 0.03)
            },
        )
        .await;
    assert_eq!(started.problem.status, ProblemStatus::Running);
    assert!(started.problem.waiting_reason.is_none());
    assert_eq!(started.budget.max_cost_usd, Some(0.05));
    assert_eq!(started.budget.cost_limit_reached, Some(false));
    assert_eq!(planner.calls(), 1);

    // A user message triggers round 2 while the gated task is still running.
    let msg = "请先给出阶段性结论";
    let msg_state = app.message(&pid, msg, false, false).await;
    assert_eq!(msg_state.problem.status, ProblemStatus::Running);
    planner.wait_entered(1).await; // the second planner call is gated
    assert_eq!(planner.calls(), 2);

    // While the costly reply is pending the limit is not reached yet.
    let before_commit = app.get_state(&pid).await;
    assert_eq!(before_commit.problem.status, ProblemStatus::Running);
    assert!(before_commit.problem.waiting_reason.is_none());
    assert!(approx(before_commit.usage.cost_spent_usd, 0.03));

    planner.release_one();

    // The costly plan commits: total $0.06 >= $0.05 -> waiting_user / budget_limit.
    let limited = app
        .wait_state(
            &pid,
            "费用达到上限后进入预算等待",
            Duration::from_secs(20),
            |st| {
                st.problem.status == ProblemStatus::WaitingUser
                    && st
                        .problem
                        .waiting_reason
                        .as_ref()
                        .map(|w| w.code == WaitingCode::BudgetLimit)
                        .unwrap_or(false)
            },
        )
        .await;
    let reason = limited
        .problem
        .waiting_reason
        .clone()
        .expect("waiting reason");
    assert_eq!(reason.code, WaitingCode::BudgetLimit);
    assert!(
        reason.message.contains("费用"),
        "waiting message: {}",
        reason.message
    );
    assert_eq!(
        reason
            .details
            .as_ref()
            .and_then(|d| d.get("cost_limit_reached"))
            .and_then(|v| v.as_bool()),
        Some(true)
    );
    assert_eq!(
        reason
            .details
            .as_ref()
            .and_then(|d| d.get("time_limit_reached"))
            .and_then(|v| v.as_bool()),
        Some(false)
    );
    assert_eq!(
        limited.budget.cost_limit_reached,
        Some(true),
        "budget: {:?}",
        limited.budget
    );
    assert_ne!(
        limited.budget.time_limit_reached,
        Some(true),
        "no cost limit means no time flag"
    );
    assert_eq!(limited.budget.max_cost_usd, Some(0.05));
    assert!(
        approx(limited.budget.cost_spent_usd, 0.06),
        "budget: {:?}",
        limited.budget
    );
    assert!(approx(limited.usage.cost_spent_usd, 0.06));
    assert_eq!(limited.usage.workflow_calls, 2);
    assert_eq!(
        planner.calls(),
        2,
        "no planner call once the budget is reached"
    );
    assert_eq!(limited.runs.len(), 2);
    assert!(limited.runs.iter().all(|r| r.status == "committed"));

    // Tasks created at/before the limit: the gated task runs, the rest stay queued.
    let running_task = task_by_title(&limited, "在途任务");
    let queued_b = task_by_title(&limited, "费用上限前排队任务");
    let queued_c = task_by_title(&limited, "上限后的新任务C");
    assert_eq!(running_task.status, TaskStatus::Running);
    assert_eq!(queued_b.status, TaskStatus::Queued);
    assert_eq!(queued_c.status, TaskStatus::Queued);
    assert_eq!(queued_b.attempts[0].started_at, None);
    assert_eq!(queued_c.attempts[0].started_at, None);
    assert_eq!(
        count_files_named(app.data_dir(), "queued_b.txt"),
        0,
        "queued task B must not start after the limit"
    );
    assert_eq!(
        count_files_named(app.data_dir(), "limit_c.txt"),
        0,
        "task C created at the limit must not start"
    );

    // Content produced before the limit stays readable.
    let conclusions: Vec<&str> = limited
        .conclusions
        .iter()
        .map(|c| c.content.as_str())
        .collect();
    assert!(
        conclusions.iter().any(|c| c.contains("费用上限前的结论")),
        "conclusions: {conclusions:?}"
    );
    assert!(
        conclusions.iter().any(|c| c.contains("首轮结论")),
        "conclusions: {conclusions:?}"
    );
    assert!(limited
        .state
        .claims
        .iter()
        .any(|f| f == "费用触发前的事实B"));
    assert!(limited.state.claims.iter().any(|f| f == "已有事实A"));

    let events = app.all_events(&pid).await;
    assert_eq!(
        event_count(&events, "task_started"),
        1,
        "only the pre-limit in-flight task may start"
    );
    assert_eq!(event_count(&events, "task_created"), 3);
    let waits = events_of_kind(&events, "waiting");
    assert_eq!(waits.len(), 1);
    assert_eq!(waiting_code(waits[0]), Some("budget_limit"));
    assert_eq!(
        waits[0]
            .payload
            .pointer("/waiting_reason/details/cost_limit_reached")
            .and_then(|v| v.as_bool()),
        Some(true)
    );
    let limit_seq = limited.last_event_seq;

    // No new calls, starts or events while the limit holds.
    quiet_ms(500).await;
    let still_limited = app.get_state(&pid).await;
    assert_eq!(still_limited.problem.status, ProblemStatus::WaitingUser);
    assert_eq!(
        still_limited.last_event_seq, limit_seq,
        "no new events while limited"
    );
    assert_eq!(
        planner.calls(),
        2,
        "planner must not be called again while the limit holds"
    );
    assert_eq!(event_count(&app.all_events(&pid).await, "task_started"), 1);

    // Let the in-flight task finish: the report must be retained, not processed.
    gate.release("cost-inflight");
    let with_report = app
        .wait_state(
            &pid,
            "在途任务完成且报告保留",
            Duration::from_secs(20),
            |st| {
                st.reports.len() == 1
                    && st
                        .tasks
                        .iter()
                        .any(|t| t.title == "在途任务" && t.status == TaskStatus::Completed)
            },
        )
        .await;
    assert_eq!(with_report.problem.status, ProblemStatus::WaitingUser);
    assert_eq!(
        with_report.problem.waiting_reason.as_ref().map(|w| w.code),
        Some(WaitingCode::BudgetLimit),
        "the budget limit must still be the active reason"
    );
    let inflight_report = with_report.reports[0].clone();
    assert_eq!(inflight_report.status, ReportStatus::Completed);
    assert_eq!(
        inflight_report.processed_round, None,
        "report must wait for an adjusted resume"
    );
    assert!(
        inflight_report
            .known
            .iter()
            .any(|k| k.contains("inflight-output")),
        "report known: {:?}",
        inflight_report.known
    );
    assert!(inflight_report.snapshot_id.is_some());
    assert_eq!(
        planner.calls(),
        2,
        "the retained report must not trigger a round while limited"
    );
    quiet_ms(400).await;
    let stable = app.get_state(&pid).await;
    assert_eq!(
        stable.last_event_seq, with_report.last_event_seq,
        "the retained report must not start a new round"
    );
    assert_eq!(planner.calls(), 2);
    assert_eq!(
        event_count(&app.all_events(&pid).await, "round_started"),
        2,
        "no decision round may start after the budget was reached"
    );

    // --- unadjusted resume/retry: 409 budget_limit_reached -----------------
    let version = stable.problem.control_version;
    let last_seq_before_reject = stable.last_event_seq;

    let (status, body) = app.control_raw(&pid, &ctl("resume", Some(version))).await;
    assert_eq!(status, 409, "unadjusted resume must be rejected: {body}");
    assert_eq!(err_code(&body), "budget_limit_reached");
    assert_eq!(
        body.pointer("/error/details/budget/cost_limit_reached")
            .and_then(|v| v.as_bool()),
        Some(true)
    );
    assert!(approx(
        body.pointer("/error/details/budget/cost_spent_usd")
            .and_then(|v| v.as_f64())
            .unwrap_or(f64::NAN),
        0.06
    ));
    assert_eq!(
        body.pointer("/error/details/budget/max_cost_usd")
            .and_then(|v| v.as_f64()),
        Some(0.05)
    );
    assert_eq!(
        body.pointer("/error/details/waiting_reason/code")
            .and_then(|v| v.as_str()),
        Some("budget_limit")
    );

    let (status, body) = app.control_raw(&pid, &ctl("retry", Some(version))).await;
    assert_eq!(status, 409, "unadjusted retry must be rejected: {body}");
    assert_eq!(err_code(&body), "budget_limit_reached");
    assert_eq!(
        body.pointer("/error/details/budget/cost_limit_reached")
            .and_then(|v| v.as_bool()),
        Some(true)
    );

    quiet_ms(200).await;
    let unchanged = app.get_state(&pid).await;
    assert_eq!(unchanged.problem.status, ProblemStatus::WaitingUser);
    assert_eq!(unchanged.problem.control_version, version);
    assert_eq!(
        unchanged.last_event_seq, last_seq_before_reject,
        "rejected budget controls must not append events"
    );
    assert_eq!(planner.calls(), 2);
    assert_eq!(count_files_named(app.data_dir(), "queued_b.txt"), 0);
    assert_eq!(count_files_named(app.data_dir(), "limit_c.txt"), 0);

    // --- one adjustment (cost budget -> $0.12) lets resume proceed ---------
    let (status, body) = app
        .control_raw(
            &pid,
            &ctl_with_budget("resume", Some(version), Some(0.12), None),
        )
        .await;
    assert_eq!(status, 200, "adjusted resume must succeed: {body}");
    let resumed: SimpleResponse = serde_json::from_value(body).expect("resume SimpleResponse");
    assert!(resumed.ok);
    assert_eq!(resumed.state.budget.max_cost_usd, Some(0.12));
    assert_eq!(resumed.state.budget.cost_limit_reached, Some(false));

    let final_state = app
        .wait_state(
            &pid,
            "调整额度后恢复调用并跑完排队任务",
            Duration::from_secs(35),
            |st| {
                st.problem.status == ProblemStatus::WaitingUser
                    && st.tasks.len() == 3
                    && st.tasks.iter().all(|t| t.status == TaskStatus::Completed)
                    && st.reports.len() == 3
                    && st.reports.iter().all(|r| r.processed_round.is_some())
                    && st.messages.iter().all(|m| m.processed_round.is_some())
            },
        )
        .await;
    let calls_after_adjust = planner.calls();
    assert!(
        calls_after_adjust >= 4,
        "resume must restore new planner calls (resume round + report rounds), got {calls_after_adjust}"
    );
    assert_eq!(
        final_state.usage.workflow_calls as usize,
        calls_after_adjust
    );
    assert_eq!(final_state.runs.len() as usize, calls_after_adjust);
    assert!(final_state.runs.iter().all(|r| r.status == "committed"));
    assert_eq!(final_state.budget.max_cost_usd, Some(0.12));
    assert_eq!(final_state.budget.cost_limit_reached, Some(false));
    assert!(
        approx(final_state.budget.cost_spent_usd, 0.06),
        "later scripted rounds are free; cost must stay $0.06: {:?}",
        final_state.budget
    );
    assert_eq!(
        final_state.problem.waiting_reason.as_ref().map(|w| w.code),
        Some(WaitingCode::AwaitingUser),
        "after the queue drains the problem waits for the user, not the budget: {}",
        describe_state(&final_state)
    );
    assert_eq!(final_state.tasks.len(), 3);
    assert_eq!(
        final_state
            .tasks
            .iter()
            .map(|t| t.attempt_count)
            .sum::<i64>(),
        3
    );
    for task in &final_state.tasks {
        assert_eq!(task.attempts.len(), 1);
        assert_eq!(task.attempts[0].status, AttemptStatus::Completed);
    }
    assert_eq!(final_state.reports.len(), 3);
    let inflight_after = report_by_attempt(&final_state, &inflight_report.attempt_id)
        .expect("in-flight report retained");
    assert_eq!(
        inflight_after.id, inflight_report.id,
        "the retained report is not replaced"
    );
    assert_eq!(inflight_after.status, ReportStatus::Completed);
    assert_eq!(
        inflight_after.processed_round,
        Some(3),
        "the retained report is processed in the resume round"
    );
    for task in &final_state.tasks {
        let marker = match task.title.as_str() {
            "在途任务" => "inflight.txt",
            "费用上限前排队任务" => "queued_b.txt",
            "上限后的新任务C" => "limit_c.txt",
            other => panic!("unexpected task {other}"),
        };
        assert!(
            app.data_dir()
                .join(&task.attempts[0].workspace_path)
                .join(marker)
                .exists(),
            "task {} must have run after the adjustment",
            task.title
        );
        assert_eq!(
            count_attempt_workspace_files(&app, &pid, marker),
            1,
            "marker {marker} must be produced exactly once"
        );
    }

    let final_conclusions: Vec<&str> = final_state
        .conclusions
        .iter()
        .map(|c| c.content.as_str())
        .collect();
    assert!(final_conclusions
        .iter()
        .any(|c| c.contains("费用上限前的结论")));
    assert!(final_conclusions.iter().any(|c| c.contains("首轮结论")));
    assert!(final_state
        .state
        .claims
        .iter()
        .any(|f| f == "费用触发前的事实B"));

    let events = app.all_events(&pid).await;
    let resume_actions = resume_control_events(&events);
    assert_eq!(
        resume_actions.len(),
        1,
        "only one adjusted resume may be recorded: {:?}",
        resume_actions
            .iter()
            .map(|e| e.payload.get("action").cloned())
            .collect::<Vec<_>>()
    );
    assert_eq!(
        resume_actions[0]
            .payload
            .get("action")
            .and_then(|v| v.as_str()),
        Some("retry_resume"),
        "resuming from waiting_user must be recorded as retry_resume"
    );
    assert_eq!(
        resume_actions[0]
            .payload
            .get("budget_adjusted")
            .and_then(|v| v.as_bool()),
        Some(true)
    );
    assert_eq!(
        resume_actions[0]
            .payload
            .get("control_version")
            .and_then(|v| v.as_i64()),
        Some(version + 1)
    );
    assert_eq!(event_count(&events, "task_started"), 3);
    assert_eq!(event_count(&events, "task_created"), 3);
    assert_eq!(
        event_count(&events, "round_started") as usize,
        calls_after_adjust,
        "every planner call is one round"
    );
    assert_eq!(
        event_count(&events, "round_committed") as usize,
        calls_after_adjust
    );
    let waits = events_of_kind(&events, "waiting");
    assert_eq!(
        waits.len(),
        2,
        "one budget-limit wait and one final awaiting_user wait"
    );
    assert_eq!(waiting_code(waits[0]), Some("budget_limit"));
    assert_eq!(waiting_code(waits[1]), Some("awaiting_user"));
    assert_eq!(
        waiting_events_of_code(&events, "budget_limit").len(),
        1,
        "the single adjustment must prevent a second budget_limit wait"
    );

    // Settled: no further calls, tasks or events.
    let calls_settled = planner.calls();
    quiet_ms(300).await;
    let last = app.get_state(&pid).await;
    assert_eq!(last.problem.status, ProblemStatus::WaitingUser);
    assert_eq!(
        last.last_event_seq, final_state.last_event_seq,
        "no events after the queue settled"
    );
    assert_eq!(planner.calls(), calls_settled);
    assert_eq!(
        count_attempt_workspace_files(&app, &pid, "queued_b.txt"),
        1,
        "queued task B must have run exactly once after the adjustment"
    );
    assert_eq!(
        count_attempt_workspace_files(&app, &pid, "limit_c.txt"),
        1,
        "task C created at the limit must have run exactly once after the adjustment"
    );

    app.shutdown().await;
}

/// EC-18 time: `max_wall_seconds = 1` with an in-flight gated task. The
/// coordinator tick trips `time_limit` while the task is still running: queued
/// task does not start, no new planner call happens, the in-flight report is
/// retained. Unadjusted resume gets 409 `budget_limit_reached`; one wall-clock
/// adjustment resumes, runs the queue and restores new planner calls.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ec18_time_limit_blocks_new_calls_retains_report_and_adjust_resumes() {
    let gate = Gate::new();
    let planner = ScriptedPlanner::new();
    planner.push_plan(plan_with_tasks(vec![
        gate.gated_spec_req(
            "时间上限时在途任务",
            "time-inflight",
            "printf 'time-inflight-output\\n' > time_inflight.txt; printf 'time-inflight-output\\n'",
            vec![req("sample.txt")],
        ),
        shell_spec_req(
            "时间上限时排队任务",
            "printf 'time-queued-ran\\n' > time_queued.txt; printf 'time-queued-output\\n'",
            vec![req("sample.txt")],
        ),
    ]));
    let app = TestApp::with_scripted(planner.clone(), |cfg| {
        cfg.max_workers = 1;
        cfg.shell_timeout_secs = 60;
    })
    .await;
    let created = app
        .create(
            CreateReq::new("时间达到上限后停止新调用和排队任务")
                .title("EC-18 时间上限")
                .text("sample.txt", "alpha\n")
                .budget(None, Some(1)),
        )
        .await;
    let pid = created.problem_id.clone();
    gate.wait_ready("time-inflight", Duration::from_secs(20))
        .await;
    let started = app
        .wait_state(&pid, "首轮任务开始", Duration::from_secs(15), |st| {
            st.tasks.len() == 2
                && st
                    .tasks
                    .iter()
                    .filter(|t| t.status == TaskStatus::Running)
                    .count()
                    == 1
                && st
                    .tasks
                    .iter()
                    .filter(|t| t.status == TaskStatus::Queued)
                    .count()
                    == 1
        })
        .await;
    assert!(
        matches!(
            started.problem.status,
            ProblemStatus::Running | ProblemStatus::WaitingUser
        ),
        "problem should be running or already time-limited: {}",
        describe_state(&started)
    );
    assert_eq!(started.budget.max_wall_seconds, Some(1));
    assert_eq!(planner.calls(), 1);

    // The coordinator tick notices the 1s wall-clock limit while the task is gated.
    let limited = app
        .wait_state(
            &pid,
            "达到 1 秒时间上限进入等待",
            Duration::from_secs(10),
            |st| {
                st.problem.status == ProblemStatus::WaitingUser
                    && st
                        .problem
                        .waiting_reason
                        .as_ref()
                        .map(|w| w.code == WaitingCode::TimeLimit)
                        .unwrap_or(false)
            },
        )
        .await;
    let reason = limited
        .problem
        .waiting_reason
        .clone()
        .expect("waiting reason");
    assert_eq!(reason.code, WaitingCode::TimeLimit);
    assert!(
        reason.message.contains("时间"),
        "waiting message: {}",
        reason.message
    );
    assert_eq!(
        reason
            .details
            .as_ref()
            .and_then(|d| d.get("time_limit_reached"))
            .and_then(|v| v.as_bool()),
        Some(true)
    );
    assert_eq!(
        reason
            .details
            .as_ref()
            .and_then(|d| d.get("cost_limit_reached"))
            .and_then(|v| v.as_bool()),
        Some(false)
    );
    assert_eq!(
        limited.budget.time_limit_reached,
        Some(true),
        "budget: {:?}",
        limited.budget
    );
    assert_ne!(
        limited.budget.cost_limit_reached,
        Some(true),
        "no cost limit configured"
    );
    assert_eq!(limited.budget.max_wall_seconds, Some(1));
    assert!(limited.budget.elapsed_wall_seconds >= 1);
    assert_eq!(limited.usage.workflow_calls, 1);
    assert_eq!(
        planner.calls(),
        1,
        "the time limit must stop new model calls"
    );
    assert_eq!(limited.runs.len(), 1);
    assert_eq!(limited.runs[0].status, "committed");

    let running_task = task_by_title(&limited, "时间上限时在途任务");
    let queued_task = task_by_title(&limited, "时间上限时排队任务");
    assert_eq!(
        running_task.status,
        TaskStatus::Running,
        "the in-flight task may finish; the limit only stops new work"
    );
    assert_eq!(queued_task.status, TaskStatus::Queued);
    assert_eq!(queued_task.attempts[0].started_at, None);
    assert_eq!(count_files_named(app.data_dir(), "time_queued.txt"), 0);

    let events = app.all_events(&pid).await;
    assert_eq!(event_count(&events, "task_started"), 1);
    assert_eq!(event_count(&events, "round_started"), 1);
    let waits = events_of_kind(&events, "waiting");
    assert_eq!(waits.len(), 1);
    assert_eq!(waiting_code(waits[0]), Some("time_limit"));
    assert_eq!(
        waits[0]
            .payload
            .pointer("/waiting_reason/details/time_limit_reached")
            .and_then(|v| v.as_bool()),
        Some(true)
    );

    // Release the in-flight task: report is retained, no round while limited.
    gate.release("time-inflight");
    let with_report = app
        .wait_state(
            &pid,
            "时间上限时在途任务完成并保留报告",
            Duration::from_secs(20),
            |st| {
                st.reports.len() == 1
                    && st.tasks.iter().any(|t| {
                        t.title == "时间上限时在途任务" && t.status == TaskStatus::Completed
                    })
            },
        )
        .await;
    assert_eq!(with_report.problem.status, ProblemStatus::WaitingUser);
    assert_eq!(
        with_report.problem.waiting_reason.as_ref().map(|w| w.code),
        Some(WaitingCode::TimeLimit),
        "the time limit must still be the active reason"
    );
    let report = with_report.reports[0].clone();
    assert_eq!(report.status, ReportStatus::Completed);
    assert_eq!(
        report.processed_round, None,
        "report retained while waiting at the time limit"
    );
    assert!(
        report
            .known
            .iter()
            .any(|k| k.contains("time-inflight-output")),
        "report known: {:?}",
        report.known
    );
    let last_seq_while_limited = with_report.last_event_seq;
    assert_eq!(
        planner.calls(),
        1,
        "the retained report must not call the planner while limited"
    );
    quiet_ms(600).await;
    let still = app.get_state(&pid).await;
    assert_eq!(still.problem.status, ProblemStatus::WaitingUser);
    assert_eq!(
        still.problem.control_version, with_report.problem.control_version,
        "time-limit waiting must stay stable"
    );
    assert_eq!(
        still.last_event_seq, last_seq_while_limited,
        "no new events while waiting at the time limit"
    );
    assert_eq!(planner.calls(), 1);
    assert_eq!(count_files_named(app.data_dir(), "time_queued.txt"), 0);

    // --- unadjusted resume: 409 budget_limit_reached ------------------------
    let version = still.problem.control_version;
    let (status, body) = app.control_raw(&pid, &ctl("resume", Some(version))).await;
    assert_eq!(
        status, 409,
        "unadjusted resume must be rejected at the time limit: {body}"
    );
    assert_eq!(err_code(&body), "budget_limit_reached");
    assert_eq!(
        body.pointer("/error/details/budget/time_limit_reached")
            .and_then(|v| v.as_bool()),
        Some(true)
    );
    assert_eq!(
        body.pointer("/error/details/budget/cost_limit_reached")
            .and_then(|v| v.as_bool()),
        Some(false)
    );
    assert_eq!(
        body.pointer("/error/details/waiting_reason/code")
            .and_then(|v| v.as_str()),
        Some("time_limit")
    );
    quiet_ms(200).await;
    let unchanged = app.get_state(&pid).await;
    assert_eq!(unchanged.problem.status, ProblemStatus::WaitingUser);
    assert_eq!(unchanged.problem.control_version, version);
    assert_eq!(
        unchanged.last_event_seq, last_seq_while_limited,
        "rejected time-limit resume must not append events"
    );
    assert_eq!(planner.calls(), 1);

    // --- one wall-clock adjustment (window restarts) lets resume proceed ----
    let (status, body) = app
        .control_raw(
            &pid,
            &ctl_with_budget("resume", Some(version), None, Some(30)),
        )
        .await;
    assert_eq!(status, 200, "adjusted resume must succeed: {body}");
    let resumed: SimpleResponse = serde_json::from_value(body).expect("resume SimpleResponse");
    assert!(resumed.ok);
    assert_eq!(resumed.state.budget.max_wall_seconds, Some(30));
    assert_eq!(resumed.state.budget.time_limit_reached, Some(false));

    let final_state = app
        .wait_state(
            &pid,
            "调整时间额度后恢复并完成排队任务",
            Duration::from_secs(35),
            |st| {
                st.problem.status == ProblemStatus::WaitingUser
                    && st.tasks.len() == 2
                    && st.tasks.iter().all(|t| t.status == TaskStatus::Completed)
                    && st.reports.len() == 2
                    && st.reports.iter().all(|r| r.processed_round.is_some())
            },
        )
        .await;
    assert_eq!(final_state.budget.max_wall_seconds, Some(30));
    assert_eq!(final_state.budget.time_limit_reached, Some(false));
    assert_eq!(
        final_state.problem.waiting_reason.as_ref().map(|w| w.code),
        Some(WaitingCode::AwaitingUser),
        "after the queue drains the problem waits for the user, not the time limit: {}",
        describe_state(&final_state)
    );
    assert_eq!(
        final_state.problem.control_version,
        version + 2,
        "resume + final waiting transition"
    );
    let calls_after = planner.calls();
    assert!(
        calls_after >= 2,
        "resume must restore new planner calls, got {calls_after}"
    );
    assert_eq!(final_state.usage.workflow_calls as usize, calls_after);
    assert_eq!(final_state.runs.len() as usize, calls_after);
    for task in &final_state.tasks {
        assert_eq!(task.attempt_count, 1);
        assert_eq!(task.attempts[0].status, AttemptStatus::Completed);
    }
    let retained =
        report_by_attempt(&final_state, &report.attempt_id).expect("in-flight report retained");
    assert_eq!(retained.id, report.id);
    assert_eq!(
        retained.processed_round,
        Some(2),
        "the retained report is processed in the resume round"
    );
    let queued_after = task_by_title(&final_state, "时间上限时排队任务");
    assert!(
        app.data_dir()
            .join(&queued_after.attempts[0].workspace_path)
            .join("time_queued.txt")
            .exists(),
        "the queued task must run after the adjustment"
    );
    assert_eq!(
        count_attempt_workspace_files(&app, &pid, "time_queued.txt"),
        1,
        "the queued task must run exactly once after the adjustment"
    );
    let inflight_after = task_by_title(&final_state, "时间上限时在途任务");
    assert!(app
        .data_dir()
        .join(&inflight_after.attempts[0].workspace_path)
        .join("time_inflight.txt")
        .exists());

    let events = app.all_events(&pid).await;
    let resume_actions = resume_control_events(&events);
    assert_eq!(
        resume_actions.len(),
        1,
        "only one adjusted resume may be recorded"
    );
    assert_eq!(
        resume_actions[0]
            .payload
            .get("action")
            .and_then(|v| v.as_str()),
        Some("retry_resume")
    );
    assert_eq!(
        resume_actions[0]
            .payload
            .get("budget_adjusted")
            .and_then(|v| v.as_bool()),
        Some(true)
    );
    assert_eq!(event_count(&events, "task_started"), 2);
    assert_eq!(event_count(&events, "task_created"), 2);
    assert_eq!(
        waiting_events_of_code(&events, "time_limit").len(),
        1,
        "the time limit is recorded once; the adjustment must not re-trigger it"
    );
    assert_eq!(event_count(&events, "waiting"), 2);

    // Settled: no further calls or events.
    let calls_settled = planner.calls();
    quiet_ms(300).await;
    let last = app.get_state(&pid).await;
    assert_eq!(last.problem.status, ProblemStatus::WaitingUser);
    assert_eq!(
        last.last_event_seq, final_state.last_event_seq,
        "no events after the queue settled"
    );
    assert_eq!(planner.calls(), calls_settled);

    app.shutdown().await;
}

/// EC-18 config wire: the built-in mock planner charges
/// `workflow.mock_cost_per_call_usd` for every call. With `max_cost_usd = 0.05`
/// and `mock_cost_per_call_usd = 0.05`, the first round immediately exhausts
/// the budget: `workflow_calls` stops at 1 and the waiting reason is
/// `budget_limit`. No queued task may start while the problem waits at the
/// limit and every report that was already produced must be retained
/// unprocessed. Raising the budget once resumes, runs the remaining queue and
/// processes the reports, which drive another mock call whose cost is charged
/// again. No further budget wait occurs.
///
/// Note on timing: the two mock tasks are created by the same decision round
/// that reaches the budget limit. If a coordinator tick read the problem right
/// before that round committed, that tick may claim the freshly created
/// attempts as "in-flight" before the next tick records the budget wait (the
/// task already started when the limit became visible). Such tasks are treated
/// as in-flight here: their reports must be retained unprocessed and no new
/// planner call may happen. A strictly pre-existing queue is covered
/// deterministically by the scripted cost test above (`max_workers = 1` with a
/// gated in-flight task).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ec18_configured_mock_cost_per_call_is_charged_and_adjust_resumes() {
    let app = TestApp::configured(|cfg| {
        cfg.workflow.mode = PlannerMode::Mock;
        cfg.workflow.mock_cost_per_call_usd = 0.05;
    })
    .await;
    let created = app
        .create(
            CreateReq::new("配置每次模拟调用费用并在达到预算后停止")
                .title("EC-18 配置费用上限")
                .text("sample.txt", "alpha\nbeta\nalpha\n")
                .budget(Some(0.05), None),
        )
        .await;
    let pid = created.problem_id.clone();

    let limited = app
        .wait_state(
            &pid,
            "首轮模拟调用后用尽预算并等待",
            Duration::from_secs(25),
            |st| {
                st.problem.status == ProblemStatus::WaitingUser
                    && st
                        .problem
                        .waiting_reason
                        .as_ref()
                        .map(|w| w.code == WaitingCode::BudgetLimit)
                        .unwrap_or(false)
                    && st.tasks.len() == 2
                    && st
                        .tasks
                        .iter()
                        .all(|t| matches!(t.status, TaskStatus::Queued | TaskStatus::Completed))
                    && st.reports.len()
                        == st
                            .tasks
                            .iter()
                            .filter(|t| t.status == TaskStatus::Completed)
                            .count()
            },
        )
        .await;
    let reason = limited
        .problem
        .waiting_reason
        .clone()
        .expect("waiting reason");
    assert_eq!(reason.code, WaitingCode::BudgetLimit);
    assert_eq!(
        reason
            .details
            .as_ref()
            .and_then(|d| d.get("cost_limit_reached"))
            .and_then(|v| v.as_bool()),
        Some(true)
    );
    assert_eq!(limited.budget.cost_limit_reached, Some(true));
    assert_eq!(limited.budget.max_cost_usd, Some(0.05));
    assert!(
        approx(limited.budget.cost_spent_usd, 0.05),
        "configured mock_cost_per_call_usd must be charged: {:?}",
        limited.budget
    );
    assert_eq!(
        limited.usage.workflow_calls, 1,
        "exactly one mock call before the limit"
    );
    assert_eq!(limited.runs.len(), 1);

    // Tasks created by the limit-reaching round: either still queued or
    // already finished as in-flight; never retried, never doubled.
    assert_eq!(limited.tasks.len(), 2);
    let pre_started = limited
        .tasks
        .iter()
        .filter(|t| t.status == TaskStatus::Completed)
        .count();
    let pre_queued = limited
        .tasks
        .iter()
        .filter(|t| t.status == TaskStatus::Queued)
        .count();
    assert_eq!(pre_started + pre_queued, 2);
    assert_eq!(
        limited.reports.len(),
        pre_started,
        "every completed task must have exactly one retained report: {}",
        describe_state(&limited)
    );
    for report in &limited.reports {
        assert_eq!(report.status, ReportStatus::Completed);
        assert_eq!(
            report.processed_round, None,
            "a report returned at the budget limit must be retained, not processed"
        );
        assert!(report.snapshot_id.is_some());
    }
    for task in &limited.tasks {
        assert_eq!(
            task.attempt_count, 1,
            "task {} must have exactly one attempt",
            task.title
        );
        assert_eq!(task.attempts.len(), 1);
        match task.status {
            TaskStatus::Queued => {
                assert_eq!(task.attempts[0].status, AttemptStatus::Queued);
                assert_eq!(
                    task.attempts[0].started_at, None,
                    "queued task {} must not have started",
                    task.title
                );
            }
            TaskStatus::Completed => {
                assert_eq!(task.attempts[0].status, AttemptStatus::Completed);
            }
            other => panic!(
                "unexpected task status {other:?} for {}: {}",
                task.title,
                describe_state(&limited)
            ),
        }
    }
    let events = app.all_events(&pid).await;
    assert_eq!(event_count(&events, "task_created"), 2);
    assert_eq!(event_count(&events, "task_started"), pre_started);
    assert_eq!(
        event_count(&events, "round_started"),
        1,
        "no new decision round may start after the budget limit"
    );
    assert_eq!(event_count(&events, "round_committed"), 1);
    let waits = events_of_kind(&events, "waiting");
    assert_eq!(waits.len(), 1);
    assert_eq!(waiting_code(waits[0]), Some("budget_limit"));
    let last_seq = limited.last_event_seq;

    // While the problem waits at the budget limit, queued tasks must not start
    // and no new planner call / report processing may happen.
    quiet_ms(600).await;
    let still = app.get_state(&pid).await;
    assert_eq!(still.problem.status, ProblemStatus::WaitingUser);
    assert_eq!(
        still.last_event_seq, last_seq,
        "no calls/events while limited"
    );
    assert_eq!(
        still.usage.workflow_calls, 1,
        "workflow_calls must not grow while limited"
    );
    assert_eq!(
        event_count(&app.all_events(&pid).await, "task_started"),
        pre_started,
        "no queued task may start while the problem waits at the budget limit"
    );
    for task in &still.tasks {
        let before = limited
            .tasks
            .iter()
            .find(|t| t.id == task.id)
            .expect("same task set");
        if before.status == TaskStatus::Queued {
            assert_eq!(
                task.status,
                TaskStatus::Queued,
                "queued task {} must not start while limited",
                task.title
            );
        }
    }
    assert_eq!(still.reports.len(), pre_started);

    // Unadjusted resume is rejected.
    let version = still.problem.control_version;
    let (status, body) = app.control_raw(&pid, &ctl("resume", Some(version))).await;
    assert_eq!(status, 409, "unadjusted resume must be rejected: {body}");
    assert_eq!(err_code(&body), "budget_limit_reached");

    // Raise the cost budget; the remaining mock tasks run and the reports drive
    // another mock call, which is charged again.
    let (status, body) = app
        .control_raw(
            &pid,
            &ctl_with_budget("resume", Some(version), Some(1.0), None),
        )
        .await;
    assert_eq!(status, 200, "adjusted resume must succeed: {body}");
    let resumed: SimpleResponse = serde_json::from_value(body).expect("resume SimpleResponse");
    assert!(resumed.ok);
    assert_eq!(resumed.state.budget.max_cost_usd, Some(1.0));

    let final_state = app
        .wait_state(
            &pid,
            "调整费用额度后任务运行、报告与结论可查",
            Duration::from_secs(35),
            |st| {
                st.problem.status == ProblemStatus::WaitingUser
                    && st.tasks.len() == 2
                    && st.tasks.iter().all(|t| t.status == TaskStatus::Completed)
                    && st.reports.len() == 2
                    && st.reports.iter().all(|r| r.processed_round.is_some())
            },
        )
        .await;
    assert_eq!(final_state.budget.max_cost_usd, Some(1.0));
    assert_eq!(final_state.budget.cost_limit_reached, Some(false));
    assert_ne!(
        final_state.problem.waiting_reason.as_ref().map(|w| w.code),
        Some(WaitingCode::BudgetLimit),
        "the raised budget must not trip again: {}",
        describe_state(&final_state)
    );
    let calls = final_state.usage.workflow_calls;
    assert!(
        calls >= 2,
        "reports must have triggered at least a second mock planner call, got {calls}"
    );
    assert_eq!(final_state.runs.len() as u64, calls);
    assert!(
        approx(final_state.budget.cost_spent_usd, 0.05 * calls as f64),
        "each configured mock call costs $0.05: calls={calls}, budget={:?}",
        final_state.budget
    );
    assert_eq!(
        final_state
            .tasks
            .iter()
            .map(|t| t.attempt_count)
            .sum::<i64>(),
        2
    );
    assert_eq!(final_state.reports.len(), 2);
    for task in &final_state.tasks {
        assert_eq!(task.attempts.len(), 1);
        assert_eq!(task.attempts[0].status, AttemptStatus::Completed);
    }
    assert!(
        !final_state.conclusions.is_empty(),
        "mock report round must produce a conclusion: {}",
        describe_state(&final_state)
    );

    let events = app.all_events(&pid).await;
    assert_eq!(event_count(&events, "task_started"), 2);
    assert_eq!(
        resume_control_events(&events).len(),
        1,
        "only one adjusted resume"
    );
    assert_eq!(
        waiting_events_of_code(&events, "budget_limit").len(),
        1,
        "the raised budget must not produce a second budget_limit wait"
    );

    app.shutdown().await;
}

// ---------------------------------------------------------------------------
// SSE disconnect cleanup
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sse_disconnect_releases_background_stream_task() {
    let app = TestApp::new().await;
    let created = app.create(CreateReq::new("SSE 断线释放订阅")).await;
    let pid = created.problem_id.clone();
    let state = app
        .wait_state(&pid, "初始轮次收敛", Duration::from_secs(10), |st| {
            st.problem.status == ProblemStatus::WaitingUser
        })
        .await;

    let sender = app.state.store.event_bus_sender();
    let baseline = sender.receiver_count();
    let url = format!(
        "{}/api/problems/{}/stream?after={}",
        app.base, pid, state.last_event_seq
    );
    let response = app.client.get(url).send().await.expect("SSE connect");
    assert_eq!(response.status().as_u16(), 200);
    wait_until_ok(
        "SSE 后台任务订阅事件总线",
        Duration::from_secs(2),
        || async { sender.receiver_count() > baseline },
    )
    .await;

    // Client disconnects while no new events are produced; the background
    // task must notice the closed channel and release its broadcast receiver
    // instead of polling SQLite forever.
    drop(response);
    let released = wait_until(
        "SSE 断线后释放后台订阅",
        Duration::from_secs(3),
        || async { sender.receiver_count() <= baseline },
    )
    .await;
    assert!(
        released.is_ok(),
        "SSE background task kept its broadcast subscription after disconnect: receivers={} baseline={}",
        sender.receiver_count(),
        baseline
    );

    app.shutdown().await;
}
