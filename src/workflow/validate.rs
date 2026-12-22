//! Strict parsing and validation of the main model's JSON decision.
//!
//! The main model is treated as untrusted input: a reply is either a complete,
//! schema-valid `PlanOutput` or it is rejected as a whole. No partially parsed
//! plan may ever be committed by the engine.

use crate::tools::ToolManager;
use crate::types::{
    KnowledgeInput, MaterialRequirement, PlanOutput, StateUpdates, SupersedeInput, TaskKind,
    TaskSpec, WaitingHint,
};
use serde_json::Value;

/// Maximum number of tasks one decision round may contain.
pub(crate) const MAX_TASKS_PER_PLAN: usize = 20;
/// Maximum length (in characters) of a task title.
pub(crate) const MAX_TITLE_CHARS: usize = 200;

/// Fields the model must always emit (`waiting` is optional).
const REQUIRED_FIELDS: [&str; 5] = ["facts", "assumptions", "excluded", "tasks", "conclusion"];

/// Parse and validate the textual content of a chat-completions reply using the
/// built-in tool catalog.
#[allow(dead_code)]
pub(crate) fn parse_plan_output(content: &str) -> Result<PlanOutput, String> {
    let tools = ToolManager::builtin();
    parse_plan_output_with_tools(content, &tools)
}

/// Parse and validate the textual content of a chat-completions reply against
/// the given dynamic ToolsManager catalog.
///
/// A single outer ```json ... ``` fence is tolerated (models like to wrap JSON
/// even when told not to); everything inside it must still be strict JSON.
/// Any missing required field, unknown/disabled tool or malformed task rejects
/// the whole plan with a short Chinese error message that never quotes the
/// reply body.
pub(crate) fn parse_plan_output_with_tools(
    content: &str,
    tools: &ToolManager,
) -> Result<PlanOutput, String> {
    let trimmed = content.trim();
    if trimmed.is_empty() {
        return Err("模型响应内容为空".to_string());
    }
    let json_text = strip_single_code_fence(trimmed).trim();
    if json_text.is_empty() {
        return Err("模型响应内容为空".to_string());
    }
    let value: Value = serde_json::from_str(json_text)
        .map_err(|_| "模型响应格式不符合要求（不是合法 JSON）".to_string())?;
    let Some(obj) = value.as_object() else {
        return Err("模型响应格式不符合要求（必须是 JSON 对象）".to_string());
    };
    for field in REQUIRED_FIELDS {
        if !obj.contains_key(field) {
            return Err(format!("缺少必要字段：{field}"));
        }
    }

    let facts = validate_string_list(obj.get("facts"), "facts")?;
    let assumptions = validate_string_list(obj.get("assumptions"), "assumptions")?;
    let excluded = validate_string_list(obj.get("excluded"), "excluded")?;
    let tasks = validate_tasks(obj.get("tasks"), tools)?;
    let conclusion = validate_conclusion(obj.get("conclusion"))?;
    let waiting = validate_waiting(obj.get("waiting"))?;
    let state_updates = validate_state_updates(obj.get("state_updates"))?;

    Ok(PlanOutput {
        state_updates,
        facts,
        assumptions,
        excluded,
        tasks,
        conclusion,
        waiting,
    })
}

/// Strip one outermost ```json ... ``` fence when it wraps the entire content.
///
/// If the content is not exactly one such fence (no fence, another language
/// tag, missing closing fence, prose around it) it is returned unchanged and
/// will fail JSON parsing. Only one layer is removed: nested fences stay and
/// make the inner payload invalid.
fn strip_single_code_fence(content: &str) -> &str {
    let trimmed = content.trim();
    let Some(after_open) = trimmed.strip_prefix("```") else {
        return trimmed;
    };
    let Some(newline) = after_open.find('\n') else {
        return trimmed;
    };
    let lang = after_open[..newline].trim();
    if !lang.is_empty() && !lang.eq_ignore_ascii_case("json") {
        return trimmed;
    }
    let body = after_open[newline + 1..].trim_end();
    let Some(inner) = body.strip_suffix("```") else {
        return trimmed;
    };
    inner.trim()
}

fn validate_string_list(value: Option<&Value>, field: &str) -> Result<Vec<String>, String> {
    let Some(value) = value else {
        return Err(format!("缺少必要字段：{field}"));
    };
    let Some(items) = value.as_array() else {
        return Err(format!("字段 {field} 必须是字符串数组"));
    };
    let mut out = Vec::with_capacity(items.len());
    for (idx, item) in items.iter().enumerate() {
        let Some(text) = item.as_str() else {
            return Err(format!("{field} 第 {} 项必须是字符串", idx + 1));
        };
        let text = text.trim();
        if text.is_empty() {
            return Err(format!("{field} 第 {} 项不能为空字符串", idx + 1));
        }
        out.push(text.to_string());
    }
    Ok(out)
}

fn validate_tasks(value: Option<&Value>, tools: &ToolManager) -> Result<Vec<TaskSpec>, String> {
    let Some(value) = value else {
        return Err("缺少必要字段：tasks".to_string());
    };
    let Some(items) = value.as_array() else {
        return Err("字段 tasks 必须是数组".to_string());
    };
    if items.len() > MAX_TASKS_PER_PLAN {
        return Err(format!(
            "任务数量过多（最多 {MAX_TASKS_PER_PLAN} 个，收到 {} 个）",
            items.len()
        ));
    }
    let mut out = Vec::with_capacity(items.len());
    for (idx, item) in items.iter().enumerate() {
        out.push(validate_task(item, idx + 1, tools)?);
    }
    Ok(out)
}

fn validate_task(item: &Value, idx: usize, tools: &ToolManager) -> Result<TaskSpec, String> {
    let Some(obj) = item.as_object() else {
        return Err(format!("tasks 第 {idx} 项必须是对象"));
    };

    let Some(kind_raw) = obj.get("kind") else {
        return Err(format!("tasks 第 {idx} 项缺少 kind 字段"));
    };
    let Some(kind_str) = kind_raw.as_str() else {
        return Err(format!("tasks 第 {idx} 项的 kind 必须是字符串"));
    };
    let kind_str = kind_str.trim();
    let spec = match tools.resolve_tool(kind_str) {
        Ok(spec) => spec,
        Err(message) if message == "未知任务种类" => {
            return Err(format!("tasks 第 {idx} 项包含未知任务种类"));
        }
        Err(message) => {
            return Err(format!("tasks 第 {idx} 项{message}"));
        }
    };
    let kind = spec.kind;

    let Some(title_raw) = obj.get("title") else {
        return Err(format!("tasks 第 {idx} 项缺少 title 字段"));
    };
    let Some(title_str) = title_raw.as_str() else {
        return Err(format!("tasks 第 {idx} 项的 title 必须是字符串"));
    };
    let title = title_str.trim();
    if title.is_empty() {
        return Err(format!("tasks 第 {idx} 项的 title 不能为空"));
    }
    if title.chars().count() > MAX_TITLE_CHARS {
        return Err(format!(
            "tasks 第 {idx} 项的 title 不能超过 {MAX_TITLE_CHARS} 个字符"
        ));
    }

    let Some(input) = obj.get("input") else {
        return Err(format!("tasks 第 {idx} 项缺少 input 字段"));
    };
    if !input.is_object() {
        return Err(format!("tasks 第 {idx} 项的 input 必须是 JSON 对象"));
    }
    let mut normalized_input = input.clone();
    if kind == TaskKind::Custom {
        if let Some(input_obj) = normalized_input.as_object_mut() {
            input_obj.insert("_tool".to_string(), Value::String(spec.name.clone()));
        }
    }
    tools
        .validate_tool_input(&spec, &normalized_input)
        .map_err(|message| format!("tasks 第 {idx} 项 {message}"))?;

    let requirements = validate_requirements(obj.get("requirements"), idx)?;
    if !spec.requires_materials && !requirements.is_empty() {
        return Err(format!(
            "tasks 第 {idx} 项：工具 {} 不读取材料副本，不能声明 requirements",
            spec.name
        ));
    }

    Ok(TaskSpec {
        kind,
        title: title.to_string(),
        input: normalized_input,
        requirements,
    })
}

fn validate_requirements(
    value: Option<&Value>,
    task_idx: usize,
) -> Result<Vec<MaterialRequirement>, String> {
    let Some(value) = value else {
        return Ok(Vec::new());
    };
    let Some(items) = value.as_array() else {
        return Err(format!("tasks 第 {task_idx} 项的 requirements 必须是数组"));
    };
    let mut out = Vec::with_capacity(items.len());
    for (req_idx, item) in items.iter().enumerate() {
        let req_no = req_idx + 1;
        let Some(req) = item.as_object() else {
            return Err(format!(
                "tasks 第 {task_idx} 项的 requirements 第 {req_no} 项必须是对象"
            ));
        };

        let Some(name_raw) = req.get("name") else {
            return Err(format!(
                "tasks 第 {task_idx} 项的 requirements 第 {req_no} 项缺少 name"
            ));
        };
        let Some(name_str) = name_raw.as_str() else {
            return Err(format!(
                "tasks 第 {task_idx} 项的 requirements 第 {req_no} 项 name 必须是字符串"
            ));
        };
        let name = name_str.trim();
        if name.is_empty() {
            return Err(format!(
                "tasks 第 {task_idx} 项的 requirements 第 {req_no} 项 name 不能为空"
            ));
        }

        let sha256 = match req.get("sha256") {
            None | Some(Value::Null) => None,
            Some(Value::String(raw)) => {
                let hash = raw.trim();
                if hash.is_empty() {
                    return Err(format!(
                        "tasks 第 {task_idx} 项的 requirements 第 {req_no} 项 sha256 不能为空字符串"
                    ));
                }
                // The executor pins requirements by exact content hash, and
                // the engine's plan normalizer also requires a full SHA-256
                // digest; reject shortened or malformed values up front.
                if hash.len() != 64 || !hash.chars().all(|c| c.is_ascii_hexdigit()) {
                    return Err(format!(
                        "tasks 第 {task_idx} 项的 requirements 第 {req_no} 项 sha256 必须是 64 位十六进制"
                    ));
                }
                Some(hash.to_string())
            }
            Some(_) => {
                return Err(format!(
                    "tasks 第 {task_idx} 项的 requirements 第 {req_no} 项 sha256 必须是字符串或 null"
                ));
            }
        };

        out.push(MaterialRequirement {
            name: name.to_string(),
            sha256,
        });
    }
    Ok(out)
}

fn validate_conclusion(value: Option<&Value>) -> Result<Option<String>, String> {
    let Some(value) = value else {
        return Err("缺少必要字段：conclusion".to_string());
    };
    match value {
        Value::Null => Ok(None),
        Value::String(text) => {
            let text = text.trim();
            if text.is_empty() {
                Ok(None)
            } else {
                Ok(Some(text.to_string()))
            }
        }
        _ => Err("字段 conclusion 必须是字符串或 null".to_string()),
    }
}

fn validate_waiting(value: Option<&Value>) -> Result<Option<WaitingHint>, String> {
    let Some(value) = value else {
        return Ok(None);
    };
    match value {
        Value::Null => Ok(None),
        Value::Object(obj) => {
            let code = obj
                .get("code")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "waiting.code 不能为空".to_string())?;
            let message = obj
                .get("message")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "waiting.message 不能为空".to_string())?;
            Ok(Some(WaitingHint {
                code: code.to_string(),
                message: message.to_string(),
            }))
        }
        _ => Err("字段 waiting 必须是对象或 null".to_string()),
    }
}

fn validate_knowledge_input(
    value: &Value,
    field: &str,
    require_evidence: bool,
) -> Result<KnowledgeInput, String> {
    let Some(obj) = value.as_object() else {
        return Err(format!("{field} 必须是对象"));
    };
    for key in obj.keys() {
        if !matches!(
            key.as_str(),
            "text" | "evidence_refs" | "confidence" | "verify_by"
        ) {
            return Err(format!("{field} 含未知字段：{key}"));
        }
    }
    let text = obj
        .get("text")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .ok_or_else(|| format!("{field}.text 不能为空"))?;
    if text.chars().count() > 2000 {
        return Err(format!("{field}.text 不能超过 2000 个字符"));
    }
    let mut evidence_refs: Vec<String> = Vec::new();
    if let Some(raw_refs) = obj.get("evidence_refs") {
        match raw_refs {
            Value::Null => return Err(format!("{field}.evidence_refs 不能为 null")),
            Value::Array(items) => {
                if items.len() > 8 {
                    return Err(format!("{field}.evidence_refs 最多 8 项"));
                }
                for (idx, item) in items.iter().enumerate() {
                    let Some(text) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) else {
                        return Err(format!(
                            "{field}.evidence_refs 第 {} 项必须是非空字符串",
                            idx + 1
                        ));
                    };
                    if text.chars().count() > 200 {
                        return Err(format!(
                            "{field}.evidence_refs 第 {} 项不能超过 200 个字符",
                            idx + 1
                        ));
                    }
                    if !evidence_refs.iter().any(|existing| existing == text) {
                        evidence_refs.push(text.to_string());
                    }
                }
            }
            _ => return Err(format!("{field}.evidence_refs 必须是字符串数组")),
        }
    }
    if require_evidence && evidence_refs.is_empty() {
        return Err(format!(
            "{field}.evidence_refs 不能为空（事实必须引用证据）"
        ));
    }
    let confidence = match obj.get("confidence") {
        None | Some(Value::Null) => None,
        Some(Value::String(raw)) => {
            let normalized = raw.trim().to_ascii_lowercase();
            if matches!(normalized.as_str(), "high" | "medium" | "low") {
                Some(normalized)
            } else {
                return Err(format!("{field}.confidence 必须是 high/medium/low"));
            }
        }
        Some(_) => return Err(format!("{field}.confidence 必须是字符串")),
    };
    let verify_by = match obj.get("verify_by") {
        None | Some(Value::Null) => None,
        Some(Value::String(raw)) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return Err(format!("{field}.verify_by 不能为空字符串"));
            }
            if trimmed.chars().count() > 500 {
                return Err(format!("{field}.verify_by 不能超过 500 个字符"));
            }
            Some(trimmed.to_string())
        }
        Some(_) => return Err(format!("{field}.verify_by 必须是字符串")),
    };
    Ok(KnowledgeInput {
        text: text.to_string(),
        evidence_refs,
        confidence,
        verify_by,
    })
}

fn validate_knowledge_list(
    value: Option<&Value>,
    field: &str,
    require_evidence: bool,
    max_items: usize,
) -> Result<Vec<KnowledgeInput>, String> {
    let Some(value) = value else {
        return Ok(Vec::new());
    };
    if value.is_null() {
        return Err(format!("state_updates.{field} 不能为 null"));
    }
    let Some(items) = value.as_array() else {
        return Err(format!("state_updates.{field} 必须是数组"));
    };
    if items.len() > max_items {
        return Err(format!("state_updates.{field} 最多 {max_items} 项"));
    }
    items
        .iter()
        .enumerate()
        .map(|(idx, item)| {
            validate_knowledge_input(
                item,
                &format!("state_updates.{field} 第 {} 项", idx + 1),
                require_evidence,
            )
        })
        .collect()
}

fn validate_state_updates(value: Option<&Value>) -> Result<Option<StateUpdates>, String> {
    // Missing key: legacy compatibility path (add-only proposals).
    let Some(value) = value else {
        return Ok(None);
    };
    // Explicit null or malformed shapes are rejected instead of silently
    // falling back to legacy arrays.
    if value.is_null() {
        return Err(
            "字段 state_updates 不能为 null；零项变更请省略该字段或使用空对象 {}".to_string(),
        );
    }
    let Some(obj) = value.as_object() else {
        return Err("字段 state_updates 必须是对象".to_string());
    };
    for key in obj.keys() {
        if !matches!(
            key.as_str(),
            "add_facts" | "add_assumptions" | "add_excluded" | "retract" | "supersede"
        ) {
            return Err(format!("state_updates 含未知操作：{key}"));
        }
    }
    let add_facts = validate_knowledge_list(obj.get("add_facts"), "add_facts", true, 30)?;
    let add_assumptions =
        validate_knowledge_list(obj.get("add_assumptions"), "add_assumptions", false, 20)?;
    let add_excluded = validate_knowledge_list(obj.get("add_excluded"), "add_excluded", false, 20)?;
    let mut retract: Vec<String> = Vec::new();
    if let Some(raw) = obj.get("retract") {
        match raw {
            Value::Null => return Err("state_updates.retract 不能为 null".to_string()),
            Value::Array(items) => {
                if items.len() > 50 {
                    return Err("state_updates.retract 最多 50 项".to_string());
                }
                for (idx, item) in items.iter().enumerate() {
                    let Some(id) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) else {
                        return Err(format!(
                            "state_updates.retract 第 {} 项必须是非空字符串",
                            idx + 1
                        ));
                    };
                    retract.push(id.to_string());
                }
            }
            _ => return Err("state_updates.retract 必须是字符串数组".to_string()),
        }
    }
    let mut supersede: Vec<SupersedeInput> = Vec::new();
    if let Some(raw) = obj.get("supersede") {
        match raw {
            Value::Null => return Err("state_updates.supersede 不能为 null".to_string()),
            Value::Array(items) => {
                if items.len() > 20 {
                    return Err("state_updates.supersede 最多 20 项".to_string());
                }
                for (idx, item) in items.iter().enumerate() {
                    let Some(item_obj) = item.as_object() else {
                        return Err(format!(
                            "state_updates.supersede 第 {} 项必须是对象",
                            idx + 1
                        ));
                    };
                    let old = item_obj
                        .get("old")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .ok_or_else(|| {
                            format!("state_updates.supersede 第 {} 项缺少 old", idx + 1)
                        })?;
                    let new_value = item_obj.get("new").ok_or_else(|| {
                        format!("state_updates.supersede 第 {} 项缺少 new", idx + 1)
                    })?;
                    let new = validate_knowledge_input(
                        new_value,
                        &format!("state_updates.supersede 第 {} 项 new", idx + 1),
                        false,
                    )?;
                    supersede.push(SupersedeInput {
                        old: old.to_string(),
                        new,
                    });
                }
            }
            _ => return Err("state_updates.supersede 必须是数组".to_string()),
        }
    }
    Ok(Some(StateUpdates {
        add_facts,
        add_assumptions,
        add_excluded,
        retract,
        supersede,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::store::{
        CliToolConfig, SshHostsConfig, ToolLayerConfig, ToolScope, ToolSettings,
    };
    use crate::types::TaskKind;
    use serde_json::json;

    fn base_obj() -> Value {
        json!({
            "facts": ["行数：3"],
            "assumptions": ["假设为 UTF-8"],
            "excluded": [],
            "tasks": [],
            "conclusion": null
        })
    }

    fn parse(value: Value) -> Result<PlanOutput, String> {
        parse_plan_output(&value.to_string())
    }

    #[test]
    fn accepts_minimal_plan() {
        let out = parse(base_obj()).unwrap();
        assert_eq!(out.facts, vec!["行数：3".to_string()]);
        assert_eq!(out.assumptions, vec!["假设为 UTF-8".to_string()]);
        assert!(out.excluded.is_empty());
        assert!(out.tasks.is_empty());
        assert!(out.conclusion.is_none());
        assert!(out.waiting.is_none());
    }

    #[test]
    fn accepts_null_and_omitted_waiting() {
        let mut obj = base_obj();
        obj["waiting"] = json!(null);
        assert!(parse(obj.clone()).unwrap().waiting.is_none());
        obj.as_object_mut().unwrap().remove("waiting");
        assert!(parse(obj).unwrap().waiting.is_none());
    }

    #[test]
    fn accepts_fence_and_strips_it() {
        let body = base_obj().to_string();
        let fenced = format!("```json\n{body}\n```");
        let out = parse_plan_output(&fenced).unwrap();
        assert_eq!(out.facts.len(), 1);
        let upper = format!("```JSON\n{body}\n```");
        assert!(parse_plan_output(&upper).is_ok());
    }

    #[test]
    fn rejects_nested_or_surrounded_fences() {
        let body = base_obj().to_string();
        let nested = format!("```json\n```json\n{body}\n```\n```");
        assert!(parse_plan_output(&nested).is_err());
        let trailing = format!("```json\n{body}\n```\n说明文字");
        assert!(parse_plan_output(&trailing).is_err());
        let other_lang = format!("```yaml\n{body}\n```");
        assert!(parse_plan_output(&other_lang).is_err());
        let unterminated = format!("```json\n{body}");
        assert!(parse_plan_output(&unterminated).is_err());
    }

    #[test]
    fn rejects_missing_required_fields() {
        for field in ["facts", "assumptions", "excluded", "tasks", "conclusion"] {
            let mut obj = base_obj();
            obj.as_object_mut().unwrap().remove(field);
            let err = parse(obj).unwrap_err();
            assert!(err.contains(field), "missing {field}: {err}");
        }
    }

    #[test]
    fn rejects_missing_conclusion_even_when_null_allowed() {
        let mut obj = base_obj();
        obj.as_object_mut().unwrap().remove("conclusion");
        assert!(parse(obj).unwrap_err().contains("conclusion"));
    }

    #[test]
    fn rejects_non_object_and_bad_json() {
        assert!(parse_plan_output("[]").is_err());
        assert!(parse_plan_output("not json").is_err());
        assert!(parse_plan_output("   ").is_err());
        assert!(parse_plan_output("{} trailing").is_err());
        // Error must not echo the body.
        let secret = "sk-verysecretvalue12345";
        let err = parse_plan_output(&format!("not json {secret}")).unwrap_err();
        assert!(!err.contains(secret));
    }

    #[test]
    fn rejects_bad_string_lists() {
        let mut obj = base_obj();
        obj["facts"] = json!(["ok", ""]);
        assert!(parse(obj).unwrap_err().contains("facts"));
        let mut obj = base_obj();
        obj["assumptions"] = json!([1]);
        assert!(parse(obj).unwrap_err().contains("assumptions"));
        let mut obj = base_obj();
        obj["excluded"] = json!("nope");
        assert!(parse(obj).unwrap_err().contains("excluded"));
        let mut obj = base_obj();
        obj["facts"] = json!(["   "]);
        assert!(parse(obj).unwrap_err().contains("facts"));
    }

    #[test]
    fn accepts_all_task_kinds_with_requirements() {
        let mut obj = base_obj();
        obj["tasks"] = json!([
            {
                "kind": "text_analysis",
                "title": "统计行数",
                "input": {"mode": "lines", "material_id": "m1", "filename": "a.txt"},
                "requirements": [
                    {"name": "a.txt", "sha256": "a".repeat(64)},
                    {"name": "b.txt"}
                ]
            },
            {"kind": "inspect", "title": "检查附件", "input": {}},
            {"kind": "shell", "title": "运行分析", "input": {"command": "wc -l a.txt", "timeout_secs": 10}},
            {"kind": "search", "title": "公开搜索", "input": {"query": "demo ctf"}},
            {"kind": "fingerprint", "title": "指纹匹配", "input": {"material_id": "m1"}},
            {"kind": "dialogue", "title": "咨询建议", "input": {"question": "下一步？"}}
        ]);
        let out = parse(obj).unwrap();
        assert_eq!(out.tasks.len(), 6);
        assert_eq!(out.tasks[0].kind, TaskKind::TextAnalysis);
        assert_eq!(out.tasks[0].title, "统计行数");
        assert_eq!(out.tasks[0].requirements.len(), 2);
        assert!(out.tasks[0].requirements[1].sha256.is_none());
        assert_eq!(out.tasks[1].kind, TaskKind::Inspect);
        assert_eq!(out.tasks[1].input, json!({}));
        assert_eq!(out.tasks[2].kind, TaskKind::Shell);
        assert_eq!(out.tasks[3].kind, TaskKind::Search);
        assert_eq!(out.tasks[4].kind, TaskKind::Fingerprint);
        assert_eq!(out.tasks[5].kind, TaskKind::Dialogue);
    }

    #[test]
    fn rejects_unknown_kind() {
        let mut obj = base_obj();
        obj["tasks"] = json!([{"kind": "rm_rf", "title": "bad", "input": {}}]);
        let err = parse(obj).unwrap_err();
        assert!(err.contains("未知任务种类"), "{err}");
        assert!(!err.contains("rm_rf"));
    }

    #[test]
    fn rejects_bad_task_fields() {
        let cases = [
            json!([{"kind": "inspect"}]),
            json!([{"kind": "inspect", "title": "  ", "input": {}}]),
            json!([{"kind": "inspect", "title": "x".repeat(201), "input": {}}]),
            json!([{"kind": "inspect", "title": "ok", "input": null}]),
            json!([{"kind": "inspect", "title": "ok", "input": ["not", "object"]}]),
            json!([{"kind": "inspect", "title": "ok"}]),
            json!([{"kind": 1, "title": "ok", "input": {}}]),
            json!([{"title": "ok", "input": {}}]),
            json!(["not an object"]),
        ];
        for tasks in cases {
            let mut obj = base_obj();
            obj["tasks"] = tasks.clone();
            assert!(parse(obj).is_err(), "should reject {tasks}");
        }
    }

    #[test]
    fn rejects_too_many_tasks() {
        let task = json!({"kind": "inspect", "title": "检查", "input": {}});
        let mut obj = base_obj();
        obj["tasks"] = Value::Array(vec![task; 21]);
        let err = parse(obj).unwrap_err();
        assert!(err.contains("任务数量过多"), "{err}");
    }

    #[test]
    fn rejects_bad_requirements() {
        let cases = [
            json!([{"kind": "inspect", "title": "x", "input": {}, "requirements": [{"name": ""}]}]),
            json!([{"kind": "inspect", "title": "x", "input": {}, "requirements": [{"name": 3}]}]),
            json!([{"kind": "inspect", "title": "x", "input": {}, "requirements": [{"name": "a", "sha256": ""}]}]),
            json!([{"kind": "inspect", "title": "x", "input": {}, "requirements": [{"name": "a", "sha256": 5}]}]),
            json!([{"kind": "inspect", "title": "x", "input": {}, "requirements": [{"name": "a", "sha256": "abc123"}]}]),
            json!([{"kind": "inspect", "title": "x", "input": {}, "requirements": [{"name": "a", "sha256": "z".repeat(64)}]}]),
            json!([{"kind": "inspect", "title": "x", "input": {}, "requirements": "nope"}]),
            json!([{"kind": "inspect", "title": "x", "input": {}, "requirements": null}]),
            json!([{"kind": "inspect", "title": "x", "input": {}, "requirements": ["nope"]}]),
        ];
        for tasks in cases {
            let mut obj = base_obj();
            obj["tasks"] = tasks.clone();
            assert!(parse(obj).is_err(), "should reject {tasks}");
        }
    }

    #[test]
    fn rejects_bad_waiting_and_conclusion() {
        let mut obj = base_obj();
        obj["waiting"] = json!({"code": "", "message": "x"});
        assert!(parse(obj).unwrap_err().contains("waiting.code"));
        let mut obj = base_obj();
        obj["waiting"] = json!({"code": "awaiting_user", "message": "  "});
        assert!(parse(obj).unwrap_err().contains("waiting.message"));
        let mut obj = base_obj();
        obj["waiting"] = json!({"code": "awaiting_user"});
        assert!(parse(obj).unwrap_err().contains("waiting.message"));
        let mut obj = base_obj();
        obj["waiting"] = json!("wait");
        assert!(parse(obj).unwrap_err().contains("waiting"));
        let mut obj = base_obj();
        obj["conclusion"] = json!(42);
        assert!(parse(obj).unwrap_err().contains("conclusion"));
    }

    #[test]
    fn accepts_waiting_object() {
        let mut obj = base_obj();
        obj["waiting"] = json!({"code": "awaiting_user", "message": "等待补充"});
        let out = parse(obj).unwrap();
        let waiting = out.waiting.unwrap();
        assert_eq!(waiting.code, "awaiting_user");
        assert_eq!(waiting.message, "等待补充");
    }

    #[test]
    fn trims_strings_and_normalizes_empty_conclusion() {
        let mut obj = base_obj();
        obj["facts"] = json!(["  行数：3  "]);
        obj["conclusion"] = json!("   ");
        obj["tasks"] = json!([{"kind": " inspect ", "title": "  检查附件  ", "input": {}}]);
        let out = parse(obj).unwrap();
        assert_eq!(out.facts, vec!["行数：3".to_string()]);
        assert!(out.conclusion.is_none());
        assert_eq!(out.tasks[0].kind, TaskKind::Inspect);
        assert_eq!(out.tasks[0].title, "检查附件");
    }

    #[test]
    fn accepts_null_conclusion_and_empty_task_list() {
        let out = parse(base_obj()).unwrap();
        assert!(out.conclusion.is_none());
        assert!(out.tasks.is_empty());
    }

    #[test]
    fn rejects_invalid_tool_inputs_via_tools_manager() {
        let cases: Vec<(serde_json::Value, &str)> = vec![
            (
                json!([{"kind": "text_analysis", "title": "缺模式", "input": {}}]),
                "缺少分析模式",
            ),
            (
                json!([{"kind": "text_analysis", "title": "坏模式", "input": {"mode": "bogus"}}]),
                "不支持的文本分析模式",
            ),
            (
                json!([{"kind": "text_analysis", "title": "类型错", "input": {"mode": 1}}]),
                "input.mode 必须是字符串",
            ),
            (
                json!([{"kind": "shell", "title": "缺命令", "input": {}}]),
                "缺少命令",
            ),
            (
                json!([{"kind": "shell", "title": "超时错", "input": {"command": "echo hi", "timeout_secs": "x"}}]),
                "timeout_secs",
            ),
            (
                json!([{"kind": "inspect", "title": "检查", "input": {"material_ids": "m1"}}]),
                "material_ids",
            ),
            (
                json!([{"kind": "search", "title": "搜索", "input": {"query": 3}}]),
                "input.query 必须是字符串",
            ),
            (
                json!([{"kind": "fingerprint", "title": "指纹", "input": {"filename": ""}}]),
                "input.filename",
            ),
            (
                json!([{"kind": "dialogue", "title": "对话", "input": {"question": 1}}]),
                "input.question 必须是字符串",
            ),
        ];
        for (tasks, needle) in cases {
            let mut obj = base_obj();
            obj["tasks"] = tasks;
            let error = parse(obj).unwrap_err();
            assert!(
                error.contains(needle),
                "expected error containing {needle:?}, got: {error}"
            );
            assert!(error.contains("tasks 第 1 项"), "error: {error}");
        }
    }

    fn tools_for_plan_tests() -> ToolManager {
        let mut layer = ToolLayerConfig {
            settings: ToolSettings {
                disabled_builtins: vec!["dialogue".to_string()],
                disabled_mcp_tools: Vec::new(),
            },
            ..ToolLayerConfig::default()
        };
        layer.cli_tools.insert(
            "checksec".to_string(),
            CliToolConfig {
                title: "Checksec 检查".to_string(),
                description: "检查 ELF 二进制保护机制".to_string(),
                scope: ToolScope::Local,
                path: "/usr/bin/checksec".to_string(),
                args_template: "--file={filename} --output={format}".to_string(),
                prompt_usage: None,
                timeout_secs: 30,
                requires_materials: true,
                use_sudo: false,
                ssh_host: None,
                enabled: true,
                tags: Vec::new(),
            },
        );
        ToolManager::from_layer(layer, SshHostsConfig::default())
    }

    #[test]
    fn custom_tool_plan_gets_custom_kind_and_reserved_tool_field() {
        let tools = tools_for_plan_tests();
        let mut obj = base_obj();
        obj["tasks"] = json!([{
            "kind": "checksec",
            "title": "检查 ELF 保护",
            "input": {"filename": "chall.bin", "format": "json"}
        }]);
        let out = parse_plan_output_with_tools(&obj.to_string(), &tools).unwrap();
        assert_eq!(out.tasks.len(), 1);
        assert_eq!(out.tasks[0].kind, TaskKind::Custom);
        assert_eq!(
            out.tasks[0].input,
            json!({"filename": "chall.bin", "format": "json", "_tool": "checksec"})
        );

        // A model-provided `_tool` is overwritten with the real tool name.
        let mut obj = base_obj();
        obj["tasks"] = json!([{
            "kind": "checksec",
            "title": "检查 ELF 保护",
            "input": {"filename": "chall.bin", "format": "json", "_tool": "spoofed"}
        }]);
        let out = parse_plan_output_with_tools(&obj.to_string(), &tools).unwrap();
        assert_eq!(out.tasks[0].input["_tool"], "checksec");
    }

    #[test]
    fn custom_tool_plan_validation_rejects_bad_inputs_and_disabled_tools() {
        let tools = tools_for_plan_tests();
        let cases: Vec<(serde_json::Value, &str)> = vec![
            (
                json!([{"kind": "checksec", "title": "缺字段", "input": {"filename": "a"}}]),
                "缺少必填字段",
            ),
            (
                json!([{"kind": "checksec", "title": "空字段", "input": {"filename": " ", "format": "json"}}]),
                "不能为空",
            ),
            (
                json!([{"kind": "checksec", "title": "类型错", "input": {"filename": "a", "format": 1}}]),
                "非空字符串",
            ),
            (
                json!([{"kind": "checksec", "title": "未知字段", "input": {"filename": "a", "format": "json", "extra": "x"}}]),
                "未知字段",
            ),
            (
                json!([{"kind": "dialogue", "title": "禁用工具", "input": {"question": "x"}}]),
                "工具已禁用",
            ),
            (
                json!([{"kind": "nonexistent", "title": "未知工具", "input": {}}]),
                "未知任务种类",
            ),
        ];
        for (tasks, needle) in cases {
            let mut obj = base_obj();
            obj["tasks"] = tasks;
            let error = parse_plan_output_with_tools(&obj.to_string(), &tools).unwrap_err();
            assert!(
                error.contains(needle),
                "expected error containing {needle:?}, got: {error}"
            );
            assert!(!error.contains("nonexistent"), "error: {error}");
        }
    }

    #[test]
    fn cli_and_mcp_tools_are_in_catalog_validated_and_disabled_tools_rejected() {
        use crate::tools::mcp::McpToolInfo;
        use crate::tools::store::{McpServerConfig, McpTransport};
        let mut layer = ToolLayerConfig {
            settings: ToolSettings {
                disabled_builtins: vec!["dialogue".to_string()],
                disabled_mcp_tools: vec!["mcp__fake__off".to_string()],
            },
            ..ToolLayerConfig::default()
        };
        layer.cli_tools.insert(
            "checksec".to_string(),
            CliToolConfig {
                title: "Checksec".to_string(),
                description: "check elf".to_string(),
                scope: ToolScope::Local,
                path: "/usr/bin/checksec".to_string(),
                args_template: "--file={filename}".to_string(),
                prompt_usage: None,
                timeout_secs: 30,
                requires_materials: true,
                use_sudo: false,
                ssh_host: None,
                enabled: true,
                tags: Vec::new(),
            },
        );
        layer.cli_tools.insert(
            "disabledcli".to_string(),
            CliToolConfig {
                title: "Disabled CLI".to_string(),
                description: "disabled".to_string(),
                scope: ToolScope::Local,
                path: "/bin/true".to_string(),
                args_template: String::new(),
                prompt_usage: None,
                timeout_secs: 30,
                requires_materials: true,
                use_sudo: false,
                ssh_host: None,
                enabled: false,
                tags: Vec::new(),
            },
        );
        layer.mcp_servers.insert(
            "fake".to_string(),
            McpServerConfig {
                title: "Fake MCP".to_string(),
                description: "fake".to_string(),
                transport: McpTransport::Stdio,
                path: Some("/usr/bin/python3".to_string()),
                ..McpServerConfig::default()
            },
        );
        let tools = ToolManager::from_layer(layer, SshHostsConfig::default());
        tools
            .apply_mcp_discovery(
                "fake",
                Ok(vec![
                    McpToolInfo {
                        name: "echo".to_string(),
                        title: None,
                        description: "echo".to_string(),
                        input_schema: json!({
                            "type": "object",
                            "required": ["text"],
                            "properties": {"text": {"type": "string", "minLength": 1}}
                        }),
                    },
                    McpToolInfo {
                        name: "off".to_string(),
                        title: None,
                        description: "disabled".to_string(),
                        input_schema: json!({"type": "object"}),
                    },
                ]),
            )
            .unwrap();
        assert!(tools.prompt_catalog().contains("- mcp__fake__echo: "));
        assert!(!tools.prompt_catalog().contains("disabledcli"));

        let mut obj = base_obj();
        obj["tasks"] = json!([{
            "kind": "mcp__fake__echo",
            "title": "调用 MCP echo",
            "input": {"text": "hello"}
        }]);
        let out = parse_plan_output_with_tools(&obj.to_string(), &tools).unwrap();
        assert_eq!(out.tasks.len(), 1);
        assert_eq!(out.tasks[0].kind, TaskKind::Custom);
        assert_eq!(out.tasks[0].input["_tool"], "mcp__fake__echo");
        assert_eq!(out.tasks[0].input["text"], "hello");

        let cases: Vec<(serde_json::Value, &str)> = vec![
            (
                json!([{"kind": "mcp__fake__echo", "title": "缺字段", "input": {}}]),
                "缺少必填字段",
            ),
            (
                json!([{"kind": "mcp__fake__echo", "title": "空字符串", "input": {"text": ""}}]),
                "长度不足",
            ),
            (
                json!([{"kind": "mcp__fake__echo", "title": "类型错", "input": {"text": 3}}]),
                "类型错误",
            ),
            (
                json!([{"kind": "mcp__fake__off", "title": "禁用 MCP", "input": {}}]),
                "工具已禁用",
            ),
            (
                json!([{"kind": "mcp__fake__missing", "title": "未知 MCP", "input": {}}]),
                "未知任务种类",
            ),
            (
                json!([{"kind": "disabledcli", "title": "禁用 CLI", "input": {}}]),
                "工具已禁用",
            ),
        ];
        for (tasks, needle) in cases {
            let mut obj = base_obj();
            obj["tasks"] = tasks;
            let error = parse_plan_output_with_tools(&obj.to_string(), &tools).unwrap_err();
            assert!(
                error.contains(needle),
                "expected error containing {needle:?}, got: {error}"
            );
        }
    }

    #[test]
    fn rejects_requirements_for_tools_that_do_not_use_materials() {
        let mut obj = base_obj();
        obj["tasks"] = json!([{
            "kind": "search",
            "title": "公开搜索",
            "input": {"query": "CTF writeup"},
            "requirements": [{"name": "a.txt"}]
        }]);
        let error = parse_plan_output(&obj.to_string()).unwrap_err();
        assert!(
            error.contains("不能声明 requirements"),
            "unexpected error: {error}"
        );

        // Shell reads materials, so the same requirements remain valid.
        let mut ok = base_obj();
        ok["tasks"] = json!([{
            "kind": "shell",
            "title": "检查文本",
            "input": {"command": "cat a.txt"},
            "requirements": [{"name": "a.txt"}]
        }]);
        assert!(parse_plan_output(&ok.to_string()).is_ok());
    }

    #[test]
    fn fingerprint_task_accepts_free_text_query() {
        let mut obj = base_obj();
        obj["tasks"] = json!([{
            "kind": "fingerprint",
            "title": "按描述检索知识库",
            "input": {"query": "RSA broadcast attack"}
        }]);
        let out = parse_plan_output(&obj.to_string()).unwrap();
        assert_eq!(out.tasks.len(), 1);
        assert_eq!(out.tasks[0].kind, TaskKind::Fingerprint);
        assert_eq!(out.tasks[0].input["query"], "RSA broadcast attack");
    }

    #[test]
    fn state_updates_validate_evidence_and_lifecycle_fields() {
        let mut obj = base_obj();
        obj["facts"] = json!([]);
        obj["assumptions"] = json!([]);
        obj["state_updates"] = json!({
            "add_facts": [{
                "text": "notes.txt 是文本",
                "evidence_refs": ["material:mat_1"],
                "confidence": "high"
            }],
            "add_assumptions": [{
                "text": "可能是 UTF-8",
                "verify_by": "检查编码"
            }],
            "add_excluded": [{"text": "不是压缩包"}],
            "retract": ["kn_old"],
            "supersede": [{
                "old": "kn_assume",
                "new": {"text": "已确认 UTF-8", "evidence_refs": ["material:mat_1"]}
            }]
        });
        let out = parse(obj).expect("valid state_updates");
        let updates = out.state_updates.expect("state_updates parsed");
        assert_eq!(updates.add_facts.len(), 1);
        assert_eq!(updates.add_facts[0].evidence_refs, vec!["material:mat_1"]);
        assert_eq!(
            updates.add_assumptions[0].verify_by.as_deref(),
            Some("检查编码")
        );
        assert_eq!(updates.retract, vec!["kn_old"]);
        assert_eq!(updates.supersede[0].old, "kn_assume");

        let mut missing_evidence = base_obj();
        missing_evidence["state_updates"] = json!({
            "add_facts": [{"text": "无证据事实"}]
        });
        let err = parse(missing_evidence).unwrap_err();
        assert!(err.contains("evidence_refs"), "{err}");

        let mut bad_confidence = base_obj();
        bad_confidence["state_updates"] = json!({
            "add_assumptions": [{"text": "假设", "confidence": "certain"}]
        });
        assert!(parse(bad_confidence).unwrap_err().contains("confidence"));

        let mut bad_shape = base_obj();
        bad_shape["state_updates"] = json!(["not", "object"]);
        assert!(parse(bad_shape).unwrap_err().contains("state_updates"));
    }

    #[test]
    fn state_updates_distinguishes_missing_empty_null_and_unknown() {
        // Missing key: legacy compatibility path.
        let missing = base_obj();
        let out = parse(missing).expect("missing state_updates is legacy path");
        assert!(out.state_updates.is_none());

        // Empty object: explicit zero operations, legacy arrays are ignored by
        // the commit path because state_updates is present.
        let mut empty = base_obj();
        empty["state_updates"] = json!({});
        let out = parse(empty).expect("empty object valid");
        let updates = out.state_updates.expect("present empty updates");
        assert!(updates.add_facts.is_empty());
        assert!(updates.retract.is_empty());
        assert!(updates.supersede.is_empty());

        // Explicit null is rejected, never downgraded to legacy write.
        let mut null = base_obj();
        null["state_updates"] = Value::Null;
        let err = parse(null).unwrap_err();
        assert!(err.contains("state_updates"), "{err}");

        // Unknown operation is rejected with the field path.
        let mut unknown = base_obj();
        unknown["state_updates"] = json!({"delete_everything": []});
        let err = parse(unknown).unwrap_err();
        assert!(err.contains("delete_everything"), "{err}");

        // Null list field / unknown knowledge field / null evidence refs.
        let mut null_list = base_obj();
        null_list["state_updates"] = json!({"add_facts": null});
        assert!(parse(null_list).is_err());

        let mut bad_field = base_obj();
        bad_field["state_updates"] = json!({
            "add_assumptions": [{"text": "假设", "priority": "high"}]
        });
        let err = parse(bad_field).unwrap_err();
        assert!(err.contains("priority"), "{err}");

        let mut null_refs = base_obj();
        null_refs["state_updates"] = json!({
            "add_assumptions": [{"text": "假设", "evidence_refs": null}]
        });
        let err = parse(null_refs).unwrap_err();
        assert!(err.contains("evidence_refs"), "{err}");
    }
}
