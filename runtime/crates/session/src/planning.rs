use super::*;

#[cfg(test)]
pub(super) fn render_plan_document(plan: &TaskPlan) -> Result<(String, String), SessionError> {
    render_plan_document_with_keys(plan, &[])
}

/// Extracts an explicitly marked JSON plan from a model's final answer. Ordinary
/// JSON or prose is intentionally ignored so a normal Plan answer cannot create
/// a durable artifact accidentally.
pub(super) fn extract_plan_draft(text: &str, turn_id: &str) -> Option<TaskPlan> {
    let mut candidates = Vec::new();
    let trimmed = text.trim();
    if !trimmed.is_empty() {
        candidates.push(trimmed);
    }
    let fenced = text.split("```").collect::<Vec<_>>();
    for (index, block) in fenced.iter().enumerate() {
        if index % 2 == 1 {
            candidates.push(block.strip_prefix("json").unwrap_or(block).trim());
        }
    }
    for candidate in candidates {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(candidate) else {
            continue;
        };
        let Some(draft_value) = value.get("rivo_plan") else {
            continue;
        };
        let Ok(draft) = serde_json::from_value::<PlanDraft>(draft_value.clone()) else {
            continue;
        };
        let plan_id = draft
            .plan_id
            .as_ref()
            .filter(|value| !value.trim().is_empty())
            .cloned()
            .unwrap_or_else(|| format!("plan-{turn_id}"));
        if !valid_plan_id(&plan_id)
            || draft.objective.trim().is_empty()
            || draft.steps.len() > 100
            || !plan_text_fields_within_bounds(&draft)
        {
            continue;
        }
        let steps = draft
            .steps
            .into_iter()
            .enumerate()
            .map(|(index, step)| TaskPlanStep {
                step_id: step
                    .step_id
                    .filter(|value| !value.trim().is_empty())
                    .unwrap_or_else(|| format!("step-{}", index + 1)),
                title: step.title,
                description: step.description,
                depends_on: step.depends_on,
                acceptance_criteria: step.acceptance_criteria,
                status: TaskPlanStatus::AwaitingApproval,
                evidence_refs: step.evidence_refs,
                failure_reason: None,
            })
            .collect();
        return Some(TaskPlan {
            plan_id,
            session_id: String::new(),
            objective: draft.objective,
            revision: 0,
            status: TaskPlanStatus::Draft,
            steps,
            dependencies: draft.dependencies,
            acceptance_criteria: draft.acceptance_criteria,
            risks: draft.risks,
            evidence_refs: draft.evidence_refs,
            created_at: String::new(),
            updated_at: String::new(),
        });
    }
    None
}

pub(super) fn plan_text_fields_within_bounds(draft: &PlanDraft) -> bool {
    const MAX_FIELD_BYTES: usize = 16 * 1024;
    let bounded = |value: &str| value.len() <= MAX_FIELD_BYTES;
    bounded(&draft.objective)
        && draft.dependencies.iter().all(|value| bounded(value))
        && draft.acceptance_criteria.iter().all(|value| bounded(value))
        && draft.risks.iter().all(|value| bounded(value))
        && draft.evidence_refs.iter().all(|value| bounded(value))
        && draft.steps.iter().all(|step| {
            step.step_id.as_deref().is_none_or(bounded)
                && bounded(&step.title)
                && bounded(&step.description)
                && step.depends_on.iter().all(|value| bounded(value))
                && step.acceptance_criteria.iter().all(|value| bounded(value))
                && step.evidence_refs.iter().all(|value| bounded(value))
        })
}

pub(super) fn format_plan_execution_request(plan: &TaskPlan) -> String {
    let mut request = format!(
        "请按照已批准的 Rivo 计划开始 coding turn。plan_id={}，revision={}。\n目标：{}\n",
        plan.plan_id, plan.revision, plan.objective
    );
    for (index, step) in plan.steps.iter().enumerate() {
        request.push_str(&format!(
            "\n{}. {}\n说明：{}\n验收：{}\n",
            index + 1,
            step.title,
            step.description,
            if step.acceptance_criteria.is_empty() {
                "按计划验证".to_owned()
            } else {
                step.acceptance_criteria.join("；")
            }
        ));
    }
    request.push_str(
        "\n请先复核计划范围，再逐步实现并运行必要测试；任何超出计划的高风险动作仍需独立确认。",
    );
    request
}

pub(super) fn valid_plan_id(plan_id: &str) -> bool {
    !plan_id.is_empty()
        && plan_id.len() <= 128
        && plan_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
        && plan_id != "."
        && plan_id != ".."
}

pub(super) fn render_plan_document_with_keys(
    plan: &TaskPlan,
    redaction_keys: &[String],
) -> Result<(String, String), SessionError> {
    let mut document = String::new();
    writeln!(
        document,
        "---\nschema: rivo-plan-v1\nplan_id: {}\nsession_id: {}\nrevision: {}\nstatus: {:?}\n---",
        plan.plan_id, plan.session_id, plan.revision, plan.status
    )
    .map_err(|error| SessionError::InvalidConfig(format!("计划文档生成失败: {error}")))?;
    writeln!(document, "\n# {}\n", plan.objective)
        .map_err(|error| SessionError::InvalidConfig(format!("计划文档生成失败: {error}")))?;
    document.push_str("## Steps\n");
    for (index, step) in plan.steps.iter().enumerate() {
        writeln!(
            document,
            "{}. **{}**\n   - {}\n   - status: {:?}",
            index + 1,
            step.title,
            step.description,
            step.status
        )
        .map_err(|error| SessionError::InvalidConfig(format!("计划文档生成失败: {error}")))?;
        if !step.depends_on.is_empty() {
            writeln!(document, "   - depends_on: {}", step.depends_on.join(", ")).map_err(
                |error| SessionError::InvalidConfig(format!("计划文档生成失败: {error}")),
            )?;
        }
        if !step.acceptance_criteria.is_empty() {
            writeln!(
                document,
                "   - acceptance: {}",
                step.acceptance_criteria.join("；")
            )
            .map_err(|error| SessionError::InvalidConfig(format!("计划文档生成失败: {error}")))?;
        }
        if !step.evidence_refs.is_empty() {
            writeln!(document, "   - evidence: {}", step.evidence_refs.join(", ")).map_err(
                |error| SessionError::InvalidConfig(format!("计划文档生成失败: {error}")),
            )?;
        }
    }
    if !plan.acceptance_criteria.is_empty() {
        writeln!(
            document,
            "\n## Acceptance\n{}",
            plan.acceptance_criteria
                .iter()
                .map(|item| format!("- {item}"))
                .collect::<Vec<_>>()
                .join("\n")
        )
        .map_err(|error| SessionError::InvalidConfig(format!("计划文档生成失败: {error}")))?;
    }
    if !plan.risks.is_empty() {
        writeln!(
            document,
            "\n## Risks\n{}",
            plan.risks
                .iter()
                .map(|item| format!("- {item}"))
                .collect::<Vec<_>>()
                .join("\n")
        )
        .map_err(|error| SessionError::InvalidConfig(format!("计划文档生成失败: {error}")))?;
    }
    if !plan.dependencies.is_empty() {
        writeln!(
            document,
            "\n## Dependencies\n{}",
            plan.dependencies
                .iter()
                .map(|item| format!("- {item}"))
                .collect::<Vec<_>>()
                .join("\n")
        )
        .map_err(|error| SessionError::InvalidConfig(format!("计划文档生成失败: {error}")))?;
    }
    if !plan.evidence_refs.is_empty() {
        writeln!(
            document,
            "\n## Evidence\n{}",
            plan.evidence_refs
                .iter()
                .map(|item| format!("- {item}"))
                .collect::<Vec<_>>()
                .join("\n")
        )
        .map_err(|error| SessionError::InvalidConfig(format!("计划文档生成失败: {error}")))?;
    }
    let document = redaction_keys.iter().fold(document, |document, key| {
        if key.is_empty() {
            document
        } else {
            document.replace(key, "[REDACTED]")
        }
    });
    let document_sha256 = hex::encode(Sha256::digest(document.as_bytes()));
    Ok((document, document_sha256))
}

#[cfg(test)]
pub(super) fn plan_document_sha256(plan: &TaskPlan) -> Result<String, SessionError> {
    Ok(render_plan_document(plan)?.1)
}

pub(super) fn plan_document_sha256_with_keys(
    plan: &TaskPlan,
    redaction_keys: &[String],
) -> Result<String, SessionError> {
    Ok(render_plan_document_with_keys(plan, redaction_keys)?.1)
}

pub(super) fn persist_plan_temporary(
    temporary: tempfile::NamedTempFile,
    path: &Path,
) -> Result<(), SessionError> {
    #[cfg(not(windows))]
    {
        temporary.persist(path).map_err(|error| {
            SessionError::InvalidConfig(format!("提交计划文档失败: {}", error.error))
        })?;
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        let temporary_path = temporary.into_temp_path();
        let source = temporary_path
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect::<Vec<_>>();
        let destination = path
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect::<Vec<_>>();
        unsafe {
            if windows_sys::Win32::Storage::FileSystem::MoveFileExW(
                source.as_ptr(),
                destination.as_ptr(),
                windows_sys::Win32::Storage::FileSystem::MOVEFILE_REPLACE_EXISTING
                    | windows_sys::Win32::Storage::FileSystem::MOVEFILE_WRITE_THROUGH,
            ) == 0
            {
                return Err(SessionError::InvalidConfig(format!(
                    "提交计划文档失败: {}",
                    std::io::Error::last_os_error()
                )));
            }
        }
    }
    Ok(())
}

