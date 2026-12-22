//! Decision context compression: bounded reports, compact historical/task
//! report summaries and bounded global knowledge lists.

mod common;

use baton::types::*;
use common::*;
use std::time::Duration;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn decision_context_bounds_reports_facts_conclusions_and_inputs() {
    let planner = ScriptedPlanner::new();
    let long_command = format!(
        "head -c 1500 /dev/zero | tr '\\0' 'A'; # {}",
        "x".repeat(3_000)
    );
    let big_facts: Vec<String> = (0..60)
        .map(|i| format!("历史事实 {i:02} {}", "F".repeat(900)))
        .collect();
    let mut initial_plan = plan_with_tasks(vec![shell_spec("大输出探测", &long_command)]);
    initial_plan.facts = big_facts;
    planner.push_plan(initial_plan);
    planner.push_plan(PlanOutput {
        state_updates: None,
        facts: (0..5)
            .map(|i| format!("报告事实 {i:02} {}", "G".repeat(900)))
            .collect(),
        assumptions: vec!["假设".to_string()],
        excluded: vec!["排除".to_string()],
        tasks: Vec::new(),
        conclusion: Some(format!("阶段结论 {}", "C".repeat(3_000))),
        waiting: None,
    });
    planner.push_plan(plan_conclusion("最终结论", &[]));

    let app = TestApp::with_scripted(planner.clone(), |_| {}).await;
    let created = app
        .create(CreateReq::new("上下文压缩：大报告与大事实列表").title("上下文压缩"))
        .await;
    let pid = created.problem_id.clone();

    let after_report = app
        .wait_state(
            &pid,
            "报告处理完成且结论写入",
            Duration::from_secs(25),
            |st| {
                st.tasks.len() == 1
                    && st.tasks[0].status == TaskStatus::Completed
                    && st.reports.len() == 1
                    && st.reports[0].processed_round.is_some()
                    && st.conclusions.len() == 1
                    && st.problem.status == ProblemStatus::WaitingUser
            },
        )
        .await;
    // Full report content remains available in persisted state for the UI.
    assert!(
        after_report.reports[0]
            .known
            .iter()
            .any(|entry| entry.chars().count() > 1_000),
        "persisted report keeps the full bounded stdout"
    );
    assert!(
        after_report.tasks[0].input["command"]
            .as_str()
            .map(|cmd| cmd.chars().count() > 3_000)
            .unwrap_or(false),
        "persisted task input keeps the full command"
    );

    // Follow-up message triggers a third round that sees historical reports
    // and conclusions in compact form.
    let _ = app.message(&pid, "请总结当前进度", false, false).await;
    let settled = app
        .wait_state(&pid, "追问处理完成", Duration::from_secs(25), |st| {
            st.messages.iter().all(|m| m.processed_round.is_some())
                && st.conclusions.len() == 2
                && st.problem.status == ProblemStatus::WaitingUser
        })
        .await;
    assert_eq!(planner.calls(), 3, "initial + report + follow-up rounds");
    let contexts = planner.contexts();
    assert_eq!(contexts.len(), 3);

    // --- Report round: new report + tasks.latest_report + task input + state ---
    let report_ctx = &contexts[1];
    assert_eq!(report_ctx.new_reports.len(), 1);
    let new_report = &report_ctx.new_reports[0];
    assert!(new_report.summary.chars().count() <= 1_000);
    assert!(new_report
        .known
        .iter()
        .chain(new_report.unknown.iter())
        .all(|entry| entry.chars().count() <= 3_000));
    assert!(new_report.known.iter().any(|entry| entry.contains("AAAA")));
    let report_chars: usize = new_report.summary.chars().count()
        + new_report
            .error
            .as_ref()
            .map(|e| e.chars().count())
            .unwrap_or(0)
        + new_report
            .known
            .iter()
            .map(|e| e.chars().count())
            .sum::<usize>()
        + new_report
            .unknown
            .iter()
            .map(|e| e.chars().count())
            .sum::<usize>()
        + new_report
            .blockers
            .iter()
            .map(|b| b.message.chars().count())
            .sum::<usize>();
    assert!(
        report_chars <= 8_000,
        "new report content {report_chars} exceeded the context budget"
    );

    assert_eq!(report_ctx.tasks.len(), 1);
    let task_ctx = &report_ctx.tasks[0];
    let command = task_ctx.input["command"].as_str().unwrap_or("");
    assert!(
        command.chars().count() <= 2_000,
        "task input command not truncated: {}",
        command.chars().count()
    );
    assert!(command.starts_with("head -c 1500"));
    let task_latest = task_ctx.latest_report.as_ref().expect("task latest report");
    assert!(task_latest.summary.chars().count() <= 300);
    assert!(task_latest.known.len() <= 1);
    assert!(task_latest
        .known
        .iter()
        .all(|entry| entry.chars().count() <= 200));
    assert!(task_latest.unknown.is_empty());
    assert!(task_latest.blockers.is_empty());

    let facts = &report_ctx.state.claims;
    assert!(facts.len() <= 40, "facts len {}", facts.len());
    assert!(facts.iter().all(|fact| fact.chars().count() <= 600));
    let total_fact_chars: usize = facts.iter().map(|f| f.chars().count()).sum();
    assert!(total_fact_chars <= 10_000, "facts chars {total_fact_chars}");
    assert!(
        facts.iter().any(|f| f.starts_with("历史事实 59 ")),
        "newest fact must be retained"
    );
    assert!(
        !facts.iter().any(|f| f.starts_with("历史事实 00 ")),
        "oldest facts must be dropped"
    );

    // --- Follow-up round: recent_reports / recent_conclusions / latest report ---
    let followup_ctx = &contexts[2];
    assert!(followup_ctx.new_reports.is_empty());
    assert!(!followup_ctx.recent_reports.is_empty());
    assert!(
        followup_ctx.recent_reports.len() <= 8,
        "recent reports capped: {}",
        followup_ctx.recent_reports.len()
    );
    for report in &followup_ctx.recent_reports {
        assert!(report.summary.chars().count() <= 240);
        assert!(report.known.len() <= 1);
        assert!(report
            .known
            .iter()
            .all(|entry| entry.chars().count() <= 200));
        assert!(report.unknown.is_empty());
        assert!(report.blockers.is_empty());
        assert!(report.candidates.is_empty());
    }
    let follow_task_latest = followup_ctx.tasks[0]
        .latest_report
        .as_ref()
        .expect("task latest report in follow-up");
    assert!(follow_task_latest.summary.chars().count() <= 300);
    assert!(follow_task_latest.known.len() <= 1);
    assert!(follow_task_latest
        .known
        .iter()
        .all(|entry| entry.chars().count() <= 200));

    assert!(!followup_ctx.recent_conclusions.is_empty());
    assert!(followup_ctx.recent_conclusions.len() <= 2);
    for conclusion in &followup_ctx.recent_conclusions {
        assert!(conclusion.content.chars().count() <= 1_000);
        assert!(conclusion.facts.len() <= 3);
        assert!(conclusion
            .facts
            .iter()
            .all(|fact| fact.chars().count() <= 300));
        assert!(conclusion.evidence.len() <= 5);
        assert!(conclusion
            .evidence
            .iter()
            .all(|evidence| evidence.chars().count() <= 300));
    }
    let latest_conclusion = followup_ctx.recent_conclusions.last().unwrap();
    assert!(
        latest_conclusion.content.starts_with("阶段结论"),
        "latest conclusion present: {}",
        latest_conclusion.content
    );

    // Follow-up state reflects the merged facts but stays bounded as well.
    let follow_facts = &followup_ctx.state.claims;
    assert!(follow_facts.len() <= 40);
    assert!(follow_facts.iter().all(|fact| fact.chars().count() <= 600));
    assert!(follow_facts.iter().any(|f| f.starts_with("报告事实 04 ")));
    assert_eq!(settled.reports.len(), 1);
    assert!(followup_ctx.tasks[0].input["command"]
        .as_str()
        .map(|cmd| cmd.chars().count() <= 2_000)
        .unwrap_or(false));
    app.shutdown().await;
}
