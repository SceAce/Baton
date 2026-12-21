//! Automatic retry behavior for retryable model failures.
//!
//! The engine retries `model_invalid`, `model_timeout` and `model_error` up to
//! five times automatically, keeping the problem `running` and preserving the
//! pending reports/messages. Only after the budget is exhausted does it wait
//! for an explicit human retry. Unconfigured models, pauses/stops and discarded
//! control rounds never consume or trigger automatic retries.

mod common;

use baton::types::*;
use baton::workflow::PlannerError;
use common::*;
use std::time::Duration;

async fn retry_count(app: &TestApp, problem_id: &str) -> i64 {
    app.state
        .store
        .model_retry_count(problem_id)
        .await
        .expect("load model retry count")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn auto_retry_exhaustion_preserves_pending_input_and_records() {
    let planner = ScriptedPlanner::new();
    planner.push_plan(plan_with_tasks(vec![shell_spec_req(
        "生成报告",
        "printf 'phase-output\\n'",
        vec![req("sample.txt")],
    )]));
    planner.push_gated_error(PlannerError::timeout("模拟超时：第一次失败"));
    planner.push_error(PlannerError::invalid("响应不是合法计划 JSON"));
    planner.push_error(PlannerError::unavailable("上游模型 HTTP 503"));
    planner.push_error(PlannerError::timeout("模拟超时：第四次失败"));
    planner.push_error(PlannerError::invalid("响应缺少字段"));
    planner.push_error(PlannerError::unavailable("上游模型连接被拒绝"));

    let app = TestApp::with_scripted(planner.clone(), |cfg| {
        cfg.report_batch_wait_ms = 0;
    })
    .await;
    let created = app
        .create(
            CreateReq::new("自动重试耗尽保持待处理输入")
                .title("自动重试耗尽")
                .text("sample.txt", "alpha\nbeta\n"),
        )
        .await;
    let pid = created.problem_id.clone();

    // The task report starts the first failing report round. While that model
    // call is in flight, the human adds a follow-up message that must also
    // survive every retry and the final waiting transition.
    planner.wait_entered(1).await;
    let with_message = app
        .message(&pid, "请同时检查第二个线索", false, false)
        .await;
    assert_eq!(with_message.messages.len(), 1);
    assert!(with_message.messages[0].processed_round.is_none());
    planner.release_one();

    let exhausted = app
        .wait_state(
            &pid,
            "自动重试五次耗尽后等待人工",
            Duration::from_secs(25),
            |st| {
                st.problem.status == ProblemStatus::WaitingUser
                    && st.runs.len() == 7
                    && st.runs[1..7].iter().all(|r| r.status == "failed")
                    && st.tasks.len() == 1
                    && st.tasks[0].status == TaskStatus::Completed
                    && st.reports.len() == 1
                    && st.reports[0].processed_round.is_none()
                    && st.messages.len() == 1
                    && st.messages[0].processed_round.is_none()
            },
        )
        .await;
    assert_eq!(planner.calls(), 7);

    let expected_codes = [
        "model_timeout",
        "model_invalid",
        "model_error",
        "model_timeout",
        "model_invalid",
        "model_error",
    ];
    for (index, run) in exhausted.runs[1..7].iter().enumerate() {
        assert_eq!(
            run.error_code.as_deref(),
            Some(expected_codes[index]),
            "failed run {}",
            index + 1
        );
        assert_eq!(run.status, "failed");
    }
    // Initial round committed once; every failure kept its own run row.
    assert_eq!(exhausted.runs[0].status, "committed");
    assert_eq!(exhausted.runs.len(), 7);
    assert_eq!(exhausted.usage.workflow_calls, 7);
    assert_eq!(retry_count(&app, &pid).await, 5);

    let waiting = exhausted
        .problem
        .waiting_reason
        .as_ref()
        .expect("waiting reason");
    assert_eq!(waiting.code, WaitingCode::ModelError);
    assert!(
        waiting.message.contains("已自动重试 5 次仍失败"),
        "waiting message: {}",
        waiting.message
    );
    assert!(
        waiting.message.contains("连接被拒绝"),
        "{}",
        waiting.message
    );
    assert!(waiting.message.contains("没有提交新状态或新任务"));
    assert!(waiting.message.contains("待处理报告已保留"));
    assert!(waiting.message.contains("请明确重试"));
    let details = waiting.details.as_ref().expect("retry details");
    assert_eq!(details["auto_retry_attempts"], 5);
    assert_eq!(details["max_auto_retries"], 5);

    // Pending input and prior task records are untouched; no new tasks exist.
    let task_id = exhausted.tasks[0].id.clone();
    let report = &exhausted.reports[0];
    assert_eq!(report.status, ReportStatus::Completed);
    assert_eq!(report.processed_round, None);
    assert_eq!(exhausted.messages[0].content, "请同时检查第二个线索");
    assert_eq!(exhausted.messages[0].processed_round, None);
    assert_eq!(exhausted.tasks.len(), 1);
    assert_eq!(exhausted.tasks[0].id, task_id);
    assert!(exhausted.conclusions.is_empty());
    assert_eq!(exhausted.problem.outcome, None);

    let events = app.all_events(&pid).await;
    assert_eq!(event_count(&events, "round_committed"), 1);
    assert_eq!(event_count(&events, "round_failed"), 6);
    assert_eq!(event_count(&events, "round_started"), 7);
    assert_eq!(event_count(&events, "task_created"), 1);
    assert_eq!(event_count(&events, "problem_finished"), 0);
    let retry_events = events_of_kind(&events, "model_retry");
    assert_eq!(retry_events.len(), 5);
    assert_eq!(
        retry_events
            .iter()
            .map(|e| e.payload.get("attempt").and_then(|v| v.as_i64()))
            .collect::<Vec<_>>(),
        vec![Some(1), Some(2), Some(3), Some(4), Some(5)]
    );
    assert_eq!(
        retry_events
            .iter()
            .map(|e| e.payload.get("error_code").and_then(|v| v.as_str()))
            .collect::<Vec<_>>(),
        vec![
            Some("model_timeout"),
            Some("model_invalid"),
            Some("model_error"),
            Some("model_timeout"),
            Some("model_invalid"),
        ]
    );
    for event in &retry_events {
        assert_eq!(
            event.payload.get("max_retries").and_then(|v| v.as_i64()),
            Some(5)
        );
        assert!(event
            .payload
            .get("message")
            .and_then(|v| v.as_str())
            .is_some_and(|m| !m.is_empty()));
        let pos = events
            .events
            .iter()
            .position(|e| e.seq == event.seq)
            .expect("event index");
        assert!(pos > 0);
        assert_eq!(
            events.events[pos - 1].kind,
            "round_failed",
            "model_retry must follow round_failed"
        );
        assert_eq!(
            events.events[pos - 1].payload.get("run_id"),
            event.payload.get("run_id")
        );
        assert_eq!(
            events.events[pos - 1].payload.get("round_no"),
            event.payload.get("round_no")
        );
    }
    let waiting_model_events: Vec<_> = events_of_kind(&events, "waiting")
        .into_iter()
        .filter(|e| e.payload.get("error_code").is_some())
        .collect();
    assert_eq!(
        waiting_model_events.len(),
        1,
        "waiting is entered once after exhaustion"
    );
    assert_eq!(
        waiting_model_events[0]
            .payload
            .get("error_code")
            .and_then(|v| v.as_str()),
        Some("model_error")
    );
    assert_eq!(
        waiting_model_events[0]
            .payload
            .pointer("/waiting_reason/details/auto_retry_attempts")
            .and_then(|v| v.as_i64()),
        Some(5)
    );

    app.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn successful_commit_and_manual_retry_reset_the_retry_budget() {
    let planner = ScriptedPlanner::new();
    // First round: 3 failures then a successful commit that creates a task.
    planner.push_error(PlannerError::timeout("阶段一失败1"));
    planner.push_error(PlannerError::invalid("阶段一失败2"));
    planner.push_error(PlannerError::unavailable("阶段一失败3"));
    planner.push_plan(plan_with_tasks(vec![shell_spec(
        "阶段一任务",
        "printf 'phase-one\\n'",
    )]));
    // The task report triggers the next round: 6 failures (5 retries) before
    // waiting. If the successful commit did not reset the counter, this would
    // wait immediately after the first failure instead of after six.
    for index in 0..6 {
        let error = if index % 2 == 0 {
            PlannerError::timeout(format!("阶段二失败{}", index + 1))
        } else {
            PlannerError::unavailable(format!("阶段二失败{}", index + 1))
        };
        planner.push_error(error);
    }
    // After the explicit human retry the budget must be fresh: one auto retry
    // is allowed before the final successful reply.
    planner.push_error(PlannerError::invalid("人工重试后第一次失败"));
    planner.push_plan(plan_conclusion("人工重试后恢复", &["恢复事实"]));

    let app = TestApp::with_scripted(planner.clone(), |cfg| {
        cfg.report_batch_wait_ms = 0;
    })
    .await;
    let created = app
        .create(CreateReq::new("提交成功重置自动重试预算").title("自动重试预算重置"))
        .await;
    let pid = created.problem_id.clone();

    let exhausted = app
        .wait_state(
            &pid,
            "提交后下一轮重新获得五次自动重试",
            Duration::from_secs(25),
            |st| {
                st.problem.status == ProblemStatus::WaitingUser
                    && st.runs.len() == 10
                    && st.runs[0..3].iter().all(|r| r.status == "failed")
                    && st.runs[3].status == "committed"
                    && st.runs[4..10].iter().all(|r| r.status == "failed")
                    && st.tasks.len() == 1
                    && st.tasks[0].status == TaskStatus::Completed
                    && st.reports.len() == 1
                    && st.reports[0].processed_round.is_none()
            },
        )
        .await;
    assert_eq!(planner.calls(), 10);
    assert_eq!(exhausted.runs.len(), 10);
    assert_eq!(
        retry_count(&app, &pid).await,
        5,
        "second phase exhausted a fresh budget of five"
    );
    assert!(exhausted
        .problem
        .waiting_reason
        .as_ref()
        .is_some_and(|w| w.message.contains("已自动重试 5 次仍失败")));
    let events = app.all_events(&pid).await;
    assert_eq!(event_count(&events, "model_retry"), 8);
    assert_eq!(event_count(&events, "round_failed"), 9);
    assert_eq!(event_count(&events, "round_committed"), 1);
    let attempts: Vec<i64> = events_of_kind(&events, "model_retry")
        .iter()
        .filter_map(|e| e.payload.get("attempt").and_then(|v| v.as_i64()))
        .collect();
    assert_eq!(attempts, vec![1, 2, 3, 1, 2, 3, 4, 5]);

    // Explicit retry resets the counter; the first reply fails, is auto-retried
    // once, and the second reply commits successfully.
    let before_retry = app.get_state(&pid).await;
    app.control(
        &pid,
        ctl("retry", Some(before_retry.problem.control_version)),
    )
    .await;
    let recovered = app
        .wait_state(
            &pid,
            "人工重试后重新获得自动重试并成功",
            Duration::from_secs(20),
            |st| {
                st.runs.len() == 12
                    && st.runs[10].status == "failed"
                    && st.runs[11].status == "committed"
                    && st.problem.status == ProblemStatus::WaitingUser
                    && st.conclusions.len() == 1
                    && st.reports[0].processed_round == Some(12)
            },
        )
        .await;
    assert_eq!(planner.calls(), 12);
    assert_eq!(
        recovered.conclusions[0].content, "人工重试后恢复",
        "explicit retry restored a usable model round"
    );
    assert_eq!(
        retry_count(&app, &pid).await,
        0,
        "successful commit resets the automatic retry counter"
    );
    let events = app.all_events(&pid).await;
    assert_eq!(event_count(&events, "model_retry"), 9);
    let last_retry = events_of_kind(&events, "model_retry")
        .into_iter()
        .last()
        .expect("last retry event");
    assert_eq!(
        last_retry.payload.get("attempt").and_then(|v| v.as_i64()),
        Some(1),
        "manual retry starts a fresh attempt sequence"
    );

    app.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unconfigured_model_failure_waits_immediately_without_auto_retry() {
    let app = TestApp::configured(|cfg| {
        cfg.workflow.mode = PlannerMode::Real;
        cfg.workflow.base_url = None;
        cfg.workflow.model = None;
        cfg.workflow.api_key = Some("sk-test-unconfigured-placeholder".into());
    })
    .await;
    assert_eq!(app.state.planner.name(), "unconfigured");
    let created = app
        .create(CreateReq::new("模型未配置不自动重试").title("未配置不重试"))
        .await;
    let pid = created.problem_id.clone();
    let state = app
        .wait_state(
            &pid,
            "未配置立即等待人工",
            Duration::from_secs(20),
            |st| {
                st.problem.status == ProblemStatus::WaitingUser
                    && st.runs.len() == 1
                    && st.runs[0].status == "failed"
            },
        )
        .await;
    assert_eq!(state.usage.workflow_calls, 1);
    assert_eq!(retry_count(&app, &pid).await, 0);
    assert_eq!(
        state.problem.waiting_reason.as_ref().map(|w| w.code),
        Some(WaitingCode::Unconfigured)
    );
    assert!(state.tasks.is_empty());
    let events = app.all_events(&pid).await;
    assert_eq!(event_count(&events, "round_failed"), 1);
    assert_eq!(event_count(&events, "model_retry"), 0);
    assert_eq!(
        events_of_kind(&events, "waiting")
            .iter()
            .filter(|e| e.payload.get("error_code").is_some())
            .count(),
        1
    );

    app.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn exhausted_truncation_waits_immediately_without_engine_auto_retry() {
    let truncated_body = serde_json::json!({
        "id": "chatcmpl-truncated",
        "object": "chat.completion",
        "model": "mock-model",
        "choices": [{
            "index": 0,
            "message": {"role": "assistant", "content": ""},
            "finish_reason": "length"
        }],
        "usage": {
            "prompt_tokens": 100,
            "completion_tokens": 8192,
            "completion_tokens_details": {"reasoning_tokens": 8000}
        }
    })
    .to_string();
    let mock =
        MockHttp::start(move |_request: &CapturedHttp| MockReply::ok_json(truncated_body.clone()))
            .await;
    let base = mock.base.clone();
    let app = TestApp::configured(move |cfg| {
        cfg.workflow.mode = PlannerMode::Real;
        cfg.workflow.base_url = Some(base);
        cfg.workflow.model = Some("mock-model".to_string());
        cfg.workflow.api_key = Some("sk-test-truncated-placeholder".to_string());
        cfg.workflow.timeout_secs = 5;
        cfg.report_batch_wait_ms = 0;
    })
    .await;
    assert_eq!(app.state.planner.mode(), PlannerMode::Real);

    let created = app
        .create(CreateReq::new("截断耗尽立即等待人工").title("截断不自动重试"))
        .await;
    let pid = created.problem_id.clone();
    let state = app
        .wait_state(
            &pid,
            "截断耗尽后立即等待人工",
            Duration::from_secs(20),
            |st| {
                st.problem.status == ProblemStatus::WaitingUser
                    && st.runs.len() == 1
                    && st.runs[0].status == "failed"
            },
        )
        .await;

    assert_eq!(
        mock.requests().len(),
        3,
        "the router escalates max_tokens within one round, then stops"
    );
    assert_eq!(state.usage.workflow_calls, 1);
    assert_eq!(retry_count(&app, &pid).await, 0);
    let run = &state.runs[0];
    assert_eq!(run.error_code.as_deref(), Some("model_invalid"));
    let run_message = run.error_message.as_deref().unwrap_or("");
    for needle in [
        "finish_reason=length",
        "max_tokens=65536",
        "被 max_tokens 截断",
    ] {
        assert!(run_message.contains(needle), "run message: {run_message}");
    }

    let waiting = state
        .problem
        .waiting_reason
        .as_ref()
        .expect("waiting reason");
    assert_eq!(waiting.code, WaitingCode::ModelInvalid);
    assert!(
        waiting.message.contains("已自动提升 max_tokens 仍被截断"),
        "waiting message: {}",
        waiting.message
    );
    assert!(
        waiting.message.contains("请提高 max_tokens"),
        "waiting message: {}",
        waiting.message
    );
    assert!(
        waiting.message.contains("降低思考强度"),
        "waiting message: {}",
        waiting.message
    );
    assert!(
        !waiting.message.contains("已自动重试 5 次仍失败"),
        "truncation must not be reported as five auto retries: {}",
        waiting.message
    );
    assert!(state.tasks.is_empty());
    assert!(state.conclusions.is_empty());
    assert!(state.reports.is_empty());
    assert_eq!(state.problem.outcome, None);

    let events = app.all_events(&pid).await;
    assert_eq!(event_count(&events, "round_started"), 1);
    assert_eq!(event_count(&events, "round_failed"), 1);
    assert_eq!(event_count(&events, "round_committed"), 0);
    assert_eq!(event_count(&events, "model_retry"), 0);
    app.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pause_and_stop_do_not_auto_retry_in_flight_failures() {
    // Pause while the first automatic retry is in flight: the failure is
    // recorded, but neither another retry nor a retry-count increment occurs.
    let pause_planner = ScriptedPlanner::new();
    pause_planner.push_gated_error(PlannerError::timeout("暂停前第一次失败"));
    pause_planner.push_gated_error(PlannerError::timeout("暂停中第二次失败"));
    let pause_app = TestApp::with_scripted(pause_planner.clone(), |cfg| {
        cfg.report_batch_wait_ms = 0;
    })
    .await;
    let created = pause_app
        .create(CreateReq::new("暂停后不再自动重试").title("暂停不重试"))
        .await;
    let pause_pid = created.problem_id.clone();
    pause_planner.wait_entered(1).await;
    pause_planner.release_one();
    pause_planner.wait_entered(2).await;
    assert_eq!(retry_count(&pause_app, &pause_pid).await, 1);
    let paused = pause_app.pause(&pause_pid).await;
    assert_eq!(paused.problem.status, ProblemStatus::Paused);
    pause_planner.release_one();
    let paused_after_failure = pause_app
        .wait_state(
            &pause_pid,
            "暂停中在途失败不再自动重试",
            Duration::from_secs(20),
            |st| {
                st.problem.status == ProblemStatus::Paused
                    && st.runs.len() == 2
                    && st.runs.iter().all(|r| r.status == "failed")
            },
        )
        .await;
    assert_eq!(paused_after_failure.problem.waiting_reason, None);
    assert_eq!(retry_count(&pause_app, &pause_pid).await, 1);
    let events = pause_app.all_events(&pause_pid).await;
    assert_eq!(event_count(&events, "model_retry"), 1);
    assert_eq!(event_count(&events, "round_failed"), 2);
    // Give the coordinator time to (incorrectly) start a third round.
    quiet_ms(250).await;
    assert_eq!(
        pause_planner.calls(),
        2,
        "paused problem must not start another automatic retry"
    );
    pause_app.shutdown().await;

    // Stop while the first model call is in flight: the run is discarded as
    // aborted and consumes no retry budget.
    let stop_planner = ScriptedPlanner::new();
    stop_planner.push_gated_error(PlannerError::unavailable("停止中在途失败"));
    let stop_app = TestApp::with_scripted(stop_planner.clone(), |cfg| {
        cfg.report_batch_wait_ms = 0;
    })
    .await;
    let created = stop_app
        .create(CreateReq::new("停止后不再自动重试").title("停止不重试"))
        .await;
    let stop_pid = created.problem_id.clone();
    stop_planner.wait_entered(1).await;
    let stopped = stop_app.stop(&stop_pid).await;
    assert_eq!(stopped.problem.status, ProblemStatus::Stopped);
    stop_planner.release_one();
    let stopped_state = stop_app
        .wait_state(
            &stop_pid,
            "停止丢弃在途失败",
            Duration::from_secs(20),
            |st| {
                st.problem.status == ProblemStatus::Stopped
                    && st.runs.len() == 1
                    && st.runs[0].status == "aborted"
            },
        )
        .await;
    assert_eq!(retry_count(&stop_app, &stop_pid).await, 0);
    assert_eq!(stop_planner.calls(), 1);
    let events = stop_app.all_events(&stop_pid).await;
    assert_eq!(event_count(&events, "round_discarded"), 1);
    assert_eq!(event_count(&events, "round_failed"), 0);
    assert_eq!(event_count(&events, "model_retry"), 0);
    assert_eq!(stopped_state.problem.waiting_reason, None);
    quiet_ms(200).await;
    assert_eq!(stop_planner.calls(), 1);
    stop_app.shutdown().await;
}

async fn drive_to_retry_exhaustion() -> (TestApp, std::sync::Arc<ScriptedPlanner>, String) {
    let planner = ScriptedPlanner::new();
    planner.push_plan(plan_with_tasks(vec![shell_spec_req(
        "触发报告任务",
        "printf 'report-for-retry-reset\\n'",
        vec![req("sample.txt")],
    )]));
    for _ in 0..6 {
        planner.push_error(PlannerError::unavailable("模拟模型不可用"));
    }
    let app = TestApp::with_scripted(planner.clone(), |cfg| {
        cfg.report_batch_wait_ms = 0;
    })
    .await;
    let created = app
        .create(
            CreateReq::new("用户操作重置重试预算")
                .title("重置重试预算")
                .text("sample.txt", "alpha\nbeta\n"),
        )
        .await;
    let pid = created.problem_id.clone();
    app.wait_state(&pid, "自动重试耗尽", Duration::from_secs(25), |st| {
        st.problem.status == ProblemStatus::WaitingUser
            && st.runs.len() == 7
            && st.runs[1..7].iter().all(|r| r.status == "failed")
            && st.tasks.len() == 1
            && st.tasks[0].status == TaskStatus::Completed
            && st.reports.len() == 1
            && st.reports[0].processed_round.is_none()
    })
    .await;
    assert_eq!(retry_count(&app, &pid).await, 5);
    (app, planner, pid)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn human_actions_reset_the_automatic_retry_budget() {
    for variant in [
        "retry", "restart", "resume", "message", "target", "material",
    ] {
        let (app, planner, pid) = drive_to_retry_exhaustion().await;
        // The next model round is gated so we can observe the reset counter
        // before any successful commit could also reset it.
        planner.push_gated_plan(empty_plan());
        let state = app.get_state(&pid).await;
        match variant {
            "retry" => {
                app.control(&pid, ctl("retry", Some(state.problem.control_version)))
                    .await;
            }
            "restart" => {
                let stopped = app.stop(&pid).await;
                assert_eq!(stopped.problem.status, ProblemStatus::Stopped);
                app.control(&pid, ctl("restart", Some(stopped.problem.control_version)))
                    .await;
            }
            "resume" => {
                app.control(&pid, ctl("resume", Some(state.problem.control_version)))
                    .await;
            }
            "message" => {
                app.message(&pid, "人工补充线索", false, false).await;
            }
            "target" => {
                app.set_target(&pid, "人工更正后的目标").await;
            }
            "material" => {
                app.upload(
                    &pid,
                    UploadReq::new().file("sample.txt", b"updated material version\n".to_vec()),
                )
                .await;
            }
            _ => unreachable!(),
        }
        planner.wait_entered(1).await;
        assert_eq!(
            retry_count(&app, &pid).await,
            0,
            "{variant} must reset the automatic retry counter"
        );
        planner.release_one();
        app.shutdown().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn retry_count_persists_across_restart_and_continues_retrying() {
    let planner1 = ScriptedPlanner::new();
    planner1.push_gated_error(PlannerError::timeout("重启前失败1"));
    planner1.push_gated_error(PlannerError::timeout("重启前失败2"));
    planner1.push_gated_error(PlannerError::timeout("重启前失败3"));
    let app1 = TestApp::with_scripted(planner1.clone(), |cfg| {
        cfg.report_batch_wait_ms = 0;
    })
    .await;
    let created = app1
        .create(CreateReq::new("重启保留自动重试计数").title("重启保留计数"))
        .await;
    let pid = created.problem_id.clone();

    planner1.wait_entered(1).await;
    planner1.release_one();
    planner1.wait_entered(2).await;
    assert_eq!(retry_count(&app1, &pid).await, 1);
    planner1.release_one();
    planner1.wait_entered(3).await;
    assert_eq!(
        retry_count(&app1, &pid).await,
        2,
        "two failures consumed two automatic retries"
    );
    let before_crash = app1.get_state(&pid).await;
    assert_eq!(before_crash.runs.len(), 3);
    assert_eq!(before_crash.runs[0].status, "failed");
    assert_eq!(before_crash.runs[1].status, "failed");
    assert_eq!(before_crash.runs[2].status, "running");

    let dir = app1.data_dir().to_path_buf();
    app1.crash().await;

    // Restart: the interrupted run does not count as a failure, but the two
    // persisted retries do. Four more failures reach the five-retry ceiling
    // (attempts 3..=5) and then wait for the human.
    let planner2 = ScriptedPlanner::new();
    for _ in 0..4 {
        planner2.push_error(PlannerError::unavailable("重启后服务不可用"));
    }
    let app2 = TestApp::start_in(
        &dir,
        |cfg| {
            cfg.report_batch_wait_ms = 0;
        },
        planner2.clone(),
    )
    .await;
    let settled = app2
        .wait_state(
            &pid,
            "重启后从已用次数继续自动重试直至耗尽",
            Duration::from_secs(25),
            |st| {
                st.problem.status == ProblemStatus::WaitingUser
                    && st.runs.len() == 7
                    && st.runs.iter().filter(|r| r.status == "failed").count() == 6
                    && st.runs.iter().filter(|r| r.status == "interrupted").count() == 1
                    && st.runs.last().is_some_and(|r| r.status == "failed")
            },
        )
        .await;
    assert_eq!(
        planner2.calls(),
        4,
        "two persisted retries leave budget for attempts 3..5 and one final failure"
    );
    assert_eq!(retry_count(&app2, &pid).await, 5);
    let waiting = settled
        .problem
        .waiting_reason
        .as_ref()
        .expect("waiting reason");
    assert!(waiting.message.contains("已自动重试 5 次仍失败"));
    assert!(waiting.message.contains("重启后服务不可用"));
    let events = app2.all_events(&pid).await;
    assert_eq!(event_count(&events, "model_retry"), 5);
    let attempts: Vec<i64> = events_of_kind(&events, "model_retry")
        .iter()
        .filter_map(|e| e.payload.get("attempt").and_then(|v| v.as_i64()))
        .collect();
    assert_eq!(
        attempts,
        vec![1, 2, 3, 4, 5],
        "attempt numbering continues across restart"
    );
    assert_eq!(event_count(&events, "round_failed"), 6);
    assert_eq!(event_count(&events, "run_interrupted"), 1);
    assert!(settled.tasks.is_empty());

    app2.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn restart_at_retry_limit_waits_on_the_next_failure() {
    let planner1 = ScriptedPlanner::new();
    for index in 0..6 {
        planner1.push_gated_error(PlannerError::timeout(format!("上限前失败{}", index + 1)));
    }
    let app1 = TestApp::with_scripted(planner1.clone(), |cfg| {
        cfg.report_batch_wait_ms = 0;
    })
    .await;
    let created = app1
        .create(CreateReq::new("达到上限后重启仍受上限约束").title("重启处于上限"))
        .await;
    let pid = created.problem_id.clone();

    for entered in 1..=5 {
        planner1.wait_entered(entered).await;
        planner1.release_one();
    }
    // The sixth call is the automatic retry allowed by the fifth failure;
    // crash while it is in flight with `model_retry_count` already at 5.
    planner1.wait_entered(6).await;
    assert_eq!(retry_count(&app1, &pid).await, 5);
    let before_crash = app1.get_state(&pid).await;
    assert_eq!(before_crash.runs.len(), 6);
    assert_eq!(
        before_crash
            .runs
            .iter()
            .filter(|run| run.status == "failed")
            .count(),
        5
    );
    assert_eq!(before_crash.runs[5].status, "running");

    let dir = app1.data_dir().to_path_buf();
    app1.crash().await;
    let planner2 = ScriptedPlanner::new();
    planner2.push_error(PlannerError::unavailable("达到上限后的失败"));
    let app2 = TestApp::start_in(
        &dir,
        |cfg| {
            cfg.report_batch_wait_ms = 0;
        },
        planner2.clone(),
    )
    .await;
    let settled = app2
        .wait_state(
            &pid,
            "重启后达到上限的失败直接等待人工",
            Duration::from_secs(20),
            |st| {
                st.problem.status == ProblemStatus::WaitingUser
                    && st.runs.len() == 7
                    && st.runs[5].status == "interrupted"
                    && st.runs[6].status == "failed"
                    && st.runs.iter().filter(|r| r.status == "failed").count() == 6
            },
        )
        .await;
    assert_eq!(
        planner2.calls(),
        1,
        "no automatic retry remains after the persisted limit"
    );
    assert_eq!(retry_count(&app2, &pid).await, 5);
    let waiting = settled
        .problem
        .waiting_reason
        .as_ref()
        .expect("waiting reason");
    assert!(waiting.message.contains("已自动重试 5 次仍失败"));
    let events = app2.all_events(&pid).await;
    assert_eq!(event_count(&events, "model_retry"), 5);
    let attempts: Vec<i64> = events_of_kind(&events, "model_retry")
        .iter()
        .filter_map(|e| e.payload.get("attempt").and_then(|v| v.as_i64()))
        .collect();
    assert_eq!(attempts, vec![1, 2, 3, 4, 5]);
    assert_eq!(event_count(&events, "round_failed"), 6);
    assert_eq!(event_count(&events, "run_interrupted"), 1);

    app2.shutdown().await;
}
