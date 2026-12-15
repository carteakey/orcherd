//! Task board operations: creation with priority, priority/status updates,
//! and per-seat WIP-limited claims and assignments (#3).

use rusqlite::{Connection, params};
use serde_json::json;

use super::OpOutcome;
use super::supervise::{refuse_if_finished, require_supervisor};
use crate::budget::render_task_brief;
use crate::error::{Error, Result};
use crate::store::{
    check_reviewer_blindness, derive_title, list_active_tasks_for_seat, new_id, resolve_task,
    unblock_ready_dag_tasks, write_inbox,
};
use crate::submissions::{
    check_round_submitters_blindness, commit_sha_matches_approved, normalize_commit_sha,
};
use crate::types::{
    Actor, DEFAULT_SEAT_WIP_LIMIT, GateRun, InboxKind, Op, ReceiptData, Task, TaskPriority,
    TaskStatus,
};

/// Returns human-readable descriptions of every prerequisite in `deps` that is not currently
/// `completed` (including missing prerequisite IDs).
pub(super) fn unsatisfied_dependencies(
    conn: &Connection,
    team_id: &str,
    deps: &[String],
) -> Result<Vec<String>> {
    let mut blocking = Vec::new();
    for dep_id in deps {
        let entry = match resolve_task(conn, team_id, dep_id) {
            Ok(dep) if dep.status == TaskStatus::Completed => continue,
            Ok(dep) => format!("{} ({})", dep.task_id, dep.status),
            Err(Error::NotFound { .. }) => format!("{dep_id} (missing)"),
            Err(err) => return Err(err),
        };
        if !blocking.contains(&entry) {
            blocking.push(entry);
        }
    }
    Ok(blocking)
}

/// Unified start-readiness guard shared by `spawn --task`, `retry` (`--retry-of`), and `claim`.
///
/// Runs inside the mutation transaction so refusing a start leaves the task untouched and creates
/// zero dispatch or inbox entries.
pub(super) fn ensure_task_ready_to_start(
    conn: &Connection,
    team_id: &str,
    task: &Task,
    action: &str,
) -> Result<()> {
    refuse_if_finished(task, action)?;
    let blocking = unsatisfied_dependencies(conn, team_id, &task.deps)?;
    if !blocking.is_empty() {
        return Err(Error::validation(format!(
            "cannot `{action}` task '{}': prerequisite(s) not completed: {}",
            task.task_id,
            blocking.join(", ")
        )));
    }
    if task.status == TaskStatus::Pending {
        return Err(Error::validation(format!(
            "cannot `{action}` task '{}': status is pending",
            task.task_id
        )));
    }
    Ok(())
}

/// Validates a direct `task update --status <target>` lifecycle transition.
///
/// Finished tasks cannot change lifecycle status via `task update` (reopening must go through
/// explicit `task reopen`), and dependent tasks cannot be moved into a ready/active status while
/// any prerequisite is incomplete. Priority-only updates (`status: None`) bypass this check.
fn validate_task_update_status(
    conn: &Connection,
    team_id: &str,
    task: &Task,
    target_status: TaskStatus,
) -> Result<()> {
    refuse_if_finished(task, "task update")?;
    if matches!(
        target_status,
        TaskStatus::Ready | TaskStatus::Assigned | TaskStatus::InProgress
    ) {
        let blocking = unsatisfied_dependencies(conn, team_id, &task.deps)?;
        if !blocking.is_empty() {
            return Err(Error::validation(format!(
                "cannot `task update` task '{}' to {target_status}: prerequisite(s) not completed: {}",
                task.task_id,
                blocking.join(", ")
            )));
        }
    }
    Ok(())
}

/// Enforces the per-seat WIP limit (`DEFAULT_SEAT_WIP_LIMIT`).
///
/// Returns `Ok(None)` when the seat is under the limit, `Ok(Some(audit_json))` when
/// a supervisor or human explicitly overrides the limit, and an error otherwise.
fn enforce_wip_limit(
    conn: &Connection,
    team_id: &str,
    actor: &Actor,
    seat_name: &str,
    exclude_task_id: Option<&str>,
    override_wip: bool,
) -> Result<Option<String>> {
    let active = list_active_tasks_for_seat(conn, team_id, seat_name, exclude_task_id)?;
    if active.len() < DEFAULT_SEAT_WIP_LIMIT {
        return Ok(None);
    }
    let active_ids: Vec<&str> = active.iter().map(|t| t.task_id.as_str()).collect();
    if override_wip {
        require_supervisor(conn, team_id, actor, "override the per-seat WIP limit")?;
        return Ok(Some(
            json!({
                "wip_override": true,
                "seat": seat_name,
                "wip_limit": DEFAULT_SEAT_WIP_LIMIT,
                "active_tasks": active_ids,
            })
            .to_string(),
        ));
    }
    Err(Error::validation(format!(
        "seat '{seat_name}' is at its WIP limit ({DEFAULT_SEAT_WIP_LIMIT} active task(s): {}); finish active work first or have the supervisor pass `--override`",
        active_ids.join(", ")
    )))
}

pub(super) fn exec_task_create(
    conn: &Connection,
    team_id: &str,
    actor: &Actor,
    now: &str,
    op: Op,
) -> Result<OpOutcome> {
    let Op::TaskCreate {
        title,
        spec,
        priority,
        deps,
        assign,
        reviewer,
        issue_ref,
        parent_id,
        placement,
        budget_minutes,
        budget_tokens,
        gates,
    } = op
    else {
        return Err(Error::validation("expected TaskCreate"));
    };
    if spec.trim().is_empty() {
        return Err(Error::validation("task spec must not be empty"));
    }
    if budget_minutes == Some(0) {
        return Err(Error::validation("`--budget-minutes` must be greater than 0"));
    }
    if budget_tokens == Some(0) {
        return Err(Error::validation("`--budget-tokens` must be greater than 0"));
    }
    let clean_assign = assign
        .as_deref()
        .map(|s| s.trim().trim_start_matches('@'))
        .filter(|s| !s.is_empty());
    let clean_reviewer = reviewer
        .as_deref()
        .map(|s| s.trim().trim_start_matches('@'))
        .filter(|s| !s.is_empty());

    if let (Some(a), Some(r)) = (clean_assign, clean_reviewer) {
        check_reviewer_blindness(conn, team_id, a, r)?;
    }

    let mut canonical_deps = Vec::with_capacity(deps.len());
    let mut all_deps_completed = true;
    for dep_ref in &deps {
        let dep_task = resolve_task(conn, team_id, dep_ref)?;
        if dep_task.status != TaskStatus::Completed {
            all_deps_completed = false;
        }
        canonical_deps.push(dep_task.task_id);
    }

    let initial_status = if !canonical_deps.is_empty() && !all_deps_completed {
        TaskStatus::Pending
    } else if clean_assign.is_some() {
        TaskStatus::Assigned
    } else {
        TaskStatus::Ready
    };

    let task_id = new_id("task");
    let final_title = title
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map_or_else(|| derive_title(&spec), str::to_string);
    let deps_json = serde_json::to_string(&canonical_deps)?;
    let clean_gates: Vec<String> = gates
        .into_iter()
        .map(|g| g.trim().to_string())
        .filter(|g| !g.is_empty())
        .collect();
    let gates_json = serde_json::to_string(&clean_gates)?;

    conn.execute(
        "INSERT INTO tasks (task_id, team_id, parent_id, title, spec, placement, priority, status, deps, assignee_seat, reviewer_seat, review_round, issue_ref, budget_minutes, budget_tokens, gates, created_by, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, 0, ?12, ?13, ?14, ?15, ?16, ?17, ?17)",
        params![
            task_id,
            team_id,
            parent_id,
            final_title,
            spec,
            placement,
            priority.as_str(),
            initial_status.as_str(),
            deps_json,
            clean_assign,
            clean_reviewer,
            issue_ref,
            budget_minutes.map(i64::from),
            budget_tokens.and_then(|v| i64::try_from(v).ok()),
            gates_json,
            actor.actor_name(),
            now
        ],
    )?;

    if let Some(assignee) = clean_assign
        && initial_status != TaskStatus::Pending
    {
        let brief = render_task_brief(&spec, budget_minutes, budget_tokens);
        write_inbox(
            conn,
            team_id,
            assignee,
            actor.actor_name(),
            InboxKind::Assigned,
            &task_id,
            &final_title,
            &brief,
            now,
        )?;
    }

    let created = resolve_task(conn, team_id, &task_id)?;
    Ok(OpOutcome::simple(
        team_id,
        Some(created.task_id.clone()),
        ReceiptData::Task(Box::new(created)),
    ))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn exec_task_assign(
    conn: &Connection,
    team_id: &str,
    actor: &Actor,
    now: &str,
    task_ref: &str,
    to_seat: &str,
    reviewer: Option<&str>,
    spec: Option<&str>,
    override_wip: bool,
) -> Result<OpOutcome> {
    let task = resolve_task(conn, team_id, task_ref)?;
    refuse_if_finished(&task, "task assign")?;
    let clean_to = to_seat.trim().trim_start_matches('@');
    if clean_to.is_empty() {
        return Err(Error::validation("assignee seat must not be empty"));
    }
    let effective_reviewer = reviewer
        .map(|r| r.trim().trim_start_matches('@').to_string())
        .or_else(|| task.reviewer_seat.clone());
    if let Some(rev) = effective_reviewer.as_deref() {
        check_reviewer_blindness(conn, team_id, clean_to, rev)?;
        if task.status == TaskStatus::Review {
            check_round_submitters_blindness(conn, team_id, &task, rev)?;
        }
    }
    let new_spec = spec.unwrap_or(&task.spec);
    let new_status = match task.status {
        TaskStatus::Ready => TaskStatus::Assigned,
        other => other,
    };
    let audit_detail = if new_status != TaskStatus::Pending {
        enforce_wip_limit(
            conn,
            team_id,
            actor,
            clean_to,
            Some(&task.task_id),
            override_wip,
        )?
    } else {
        None
    };
    conn.execute(
        "UPDATE tasks SET assignee_seat = ?1, reviewer_seat = ?2, spec = ?3, status = ?4, updated_at = ?5 WHERE task_id = ?6",
        params![
            clean_to,
            effective_reviewer,
            new_spec,
            new_status.as_str(),
            now,
            task.task_id
        ],
    )?;
    // Pending tasks wait on unfinished deps; `unblock_ready_dag_tasks` will notify
    // the assignee once prerequisites complete (matching `exec_task_create`).
    if new_status != TaskStatus::Pending {
        let brief = render_task_brief(new_spec, task.budget_minutes, task.budget_tokens);
        write_inbox(
            conn,
            team_id,
            clean_to,
            actor.actor_name(),
            InboxKind::Assigned,
            &task.task_id,
            &task.title,
            &brief,
            now,
        )?;
    }
    let updated = resolve_task(conn, team_id, &task.task_id)?;
    let mut outcome = OpOutcome::simple(
        team_id,
        Some(updated.task_id.clone()),
        ReceiptData::Task(Box::new(updated)),
    );
    outcome.audit_detail = audit_detail;
    Ok(outcome)
}

pub(super) fn exec_task_claim(
    conn: &Connection,
    team_id: &str,
    actor: &Actor,
    now: &str,
    task_ref: &str,
    override_wip: bool,
) -> Result<OpOutcome> {
    let Actor::Seat { seat_name, .. } = actor else {
        return Err(Error::validation("only an agent seat may claim a task"));
    };
    let clean_seat = seat_name.trim().trim_start_matches('@');
    let task = resolve_task(conn, team_id, task_ref)?;
    if let Some(rev) = task.reviewer_seat.as_deref() {
        check_reviewer_blindness(conn, team_id, clean_seat, rev)?;
    }
    ensure_task_ready_to_start(conn, team_id, &task, "claim")?;
    let can_claim = task.status == TaskStatus::Ready
        || (task.status == TaskStatus::Assigned && task.assignee_seat.as_deref() == Some(clean_seat));
    if !can_claim {
        return Err(Error::validation(format!(
            "task '{}' is not claimable (status: {})",
            task.task_id, task.status
        )));
    }
    let audit_detail = enforce_wip_limit(
        conn,
        team_id,
        actor,
        clean_seat,
        Some(&task.task_id),
        override_wip,
    )?;
    let changed = conn.execute(
        "UPDATE tasks SET status = 'in_progress', assignee_seat = ?1, started_at = COALESCE(started_at, ?2), updated_at = ?2 WHERE task_id = ?3 AND status IN ('ready', 'assigned')",
        params![clean_seat, now, task.task_id],
    )?;
    if changed == 0 {
        return Err(Error::validation(format!(
            "task '{}' was already claimed",
            task.task_id
        )));
    }
    let updated = resolve_task(conn, team_id, &task.task_id)?;
    let mut outcome = OpOutcome::simple(
        team_id,
        Some(updated.task_id.clone()),
        ReceiptData::Task(Box::new(updated)),
    );
    outcome.audit_detail = audit_detail;
    Ok(outcome)
}

/// Moves a task's status and/or priority directly. Supervisor or human only: workers settle
/// tasks through `done` (so blind review runs) rather than setting status directly.
pub(super) fn exec_task_update(
    conn: &Connection,
    team_id: &str,
    actor: &Actor,
    now: &str,
    task_id: &str,
    status: Option<TaskStatus>,
    priority: Option<TaskPriority>,
) -> Result<OpOutcome> {
    require_supervisor(conn, team_id, actor, "update a task")?;
    if status.is_none() && priority.is_none() {
        return Err(Error::validation(
            "`task update` requires `--status <status>` and/or `--priority <P0..P3>`",
        ));
    }
    let task = resolve_task(conn, team_id, task_id)?;
    if let Some(target_status) = status {
        validate_task_update_status(conn, team_id, &task, target_status)?;
    }
    let new_status = status.unwrap_or(task.status);
    let new_priority = priority.unwrap_or(task.priority);
    let completed_at = if status == Some(TaskStatus::Completed) {
        Some(now)
    } else {
        task.completed_at.as_deref()
    };
    let started_at = if status == Some(TaskStatus::InProgress) && task.started_at.is_none() {
        Some(now)
    } else {
        task.started_at.as_deref()
    };
    conn.execute(
        "UPDATE tasks SET status = ?1, priority = ?2, started_at = ?3, completed_at = ?4, updated_at = ?5 WHERE task_id = ?6",
        params![
            new_status.as_str(),
            new_priority.as_str(),
            started_at,
            completed_at,
            now,
            task.task_id
        ],
    )?;
    if status == Some(TaskStatus::Completed) {
        let _ = unblock_ready_dag_tasks(conn, team_id, actor, now)?;
    }
    let updated = resolve_task(conn, team_id, &task.task_id)?;
    Ok(OpOutcome::simple(
        team_id,
        Some(updated.task_id.clone()),
        ReceiptData::Task(Box::new(updated)),
    ))
}

/// Completes a landed task, records gate results and commit SHA, unblocks dependent DAG tasks,
/// and posts one bulletin entry (`orcherd land`, #5). Supervisor or human only.
#[allow(clippy::too_many_arguments)]
pub(super) fn exec_task_land(
    conn: &Connection,
    team_id: &str,
    actor: &Actor,
    now: &str,
    task_ref: &str,
    commit_sha: &str,
    source_commit_sha: Option<&str>,
    base_branch: &str,
    pushed: bool,
    gates: Vec<GateRun>,
) -> Result<OpOutcome> {
    require_supervisor(conn, team_id, actor, "land a task")?;
    let task = resolve_task(conn, team_id, task_ref)?;
    if matches!(task.status, TaskStatus::Failed | TaskStatus::Cancelled) {
        return Err(Error::validation(format!(
            "cannot land task '{}': status is {}",
            task.task_id, task.status
        )));
    }
    let landed_sha = normalize_commit_sha(commit_sha)?;
    let source_sha = match source_commit_sha {
        Some(raw) => normalize_commit_sha(raw)?,
        None => landed_sha.clone(),
    };
    if let Some(reviewer) = task.reviewer_seat.as_deref() {
        if !task.passed_verdict {
            return Err(Error::validation(format!(
                "task '{}' requires a passing verdict from reviewer '{}' before landing",
                task.task_id, reviewer
            )));
        }
        let Some(approved) = task
            .approved_commit_sha
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_lowercase)
        else {
            return Err(Error::validation(format!(
                "task '{}' has a passing verdict from reviewer '{}' without a recorded approved commit SHA; reopen and record the reviewed commit SHA before landing",
                task.task_id, reviewer
            )));
        };
        if !commit_sha_matches_approved(&source_sha, &approved) {
            return Err(Error::validation(format!(
                "cannot land task '{}': source commit `{source_sha}` does not match approved commit `{approved}` from reviewer '{reviewer}'",
                task.task_id
            )));
        }
    }
    if let Some(failed_gate) = gates.iter().find(|g| !g.passed) {
        return Err(Error::validation(format!(
            "cannot land task '{}': gate `{}` failed (exit {})",
            task.task_id, failed_gate.command, failed_gate.exit_code
        )));
    }

    let reviewed_commit_sha = task
        .approved_commit_sha
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|approved| {
            if commit_sha_matches_approved(&source_sha, approved) && source_sha.len() > approved.len() {
                source_sha.clone()
            } else {
                approved.to_ascii_lowercase()
            }
        })
        .or_else(|| (source_sha != landed_sha).then(|| source_sha.clone()));

    let short_sha: String = landed_sha.chars().take(12).collect();
    let gate_summary = if gates.is_empty() {
        "gates: none configured".to_string()
    } else {
        gates
            .iter()
            .map(|g| format!("- PASS `{}` ({}ms)", g.command, g.duration_ms))
            .collect::<Vec<_>>()
            .join("\n")
    };
    let land_note = match reviewed_commit_sha.as_deref() {
        Some(rev) if rev != landed_sha => {
            let short_rev: String = rev.chars().take(12).collect();
            format!(
                "Landed `{short_sha}` (rebased from reviewed `{short_rev}`) onto `{base_branch}` (pushed={pushed}).\n{gate_summary}"
            )
        }
        _ => format!("Landed `{short_sha}` onto `{base_branch}` (pushed={pushed}).\n{gate_summary}"),
    };
    let merged_result = match task.result.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(prev) => format!("{prev}\n\n{land_note}"),
        None => land_note.clone(),
    };

    conn.execute(
        "UPDATE tasks SET status = 'completed', commit_sha = ?1, branch = ?2, result = ?3, completed_at = COALESCE(completed_at, ?4), updated_at = ?4 WHERE task_id = ?5",
        params![landed_sha, base_branch, merged_result, now, task.task_id],
    )?;
    conn.execute(
        "UPDATE dispatches SET state = 'settled_succeeded', stage = 'landed', settled_at = COALESCE(settled_at, ?1), updated_at = ?1 WHERE team_id = ?2 AND task_id = ?3 AND state IN ('starting', 'ready', 'working')",
        params![now, team_id, task.task_id],
    )?;

    let unblocked_task_ids = unblock_ready_dag_tasks(conn, team_id, actor, now)?;

    let post_id = new_id("post");
    let subject = format!("Landed {}: {} ({short_sha})", task.task_id, task.title);
    let reviewed_line = match reviewed_commit_sha.as_deref() {
        Some(rev) => format!("\nReviewed Commit: `{rev}`"),
        None => String::new(),
    };
    let body = format!(
        "Task: {} ({})\nCommit: `{landed_sha}`{reviewed_line}\nBranch: `{base_branch}` (pushed={pushed})\n\nGates:\n{gate_summary}",
        task.task_id, task.title
    );
    conn.execute(
        "INSERT INTO bulletin (post_id, team_id, author_seat, kind, subject, body, mentions_json, created_at) VALUES (?1, ?2, ?3, 'authorized', ?4, ?5, '[]', ?6)",
        params![post_id, team_id, actor.actor_name(), subject, body, now],
    )?;

    let updated = resolve_task(conn, team_id, &task.task_id)?;
    let mut outcome = OpOutcome::simple(
        team_id,
        Some(updated.task_id.clone()),
        ReceiptData::LandResult {
            task: Box::new(updated),
            commit_sha: landed_sha.clone(),
            reviewed_commit_sha: reviewed_commit_sha.clone(),
            base_branch: base_branch.to_string(),
            pushed,
            gates,
            post_id,
            unblocked_task_ids,
        },
    );
    outcome.audit_detail = Some(
        json!({
            "commit_sha": landed_sha,
            "reviewed_commit_sha": reviewed_commit_sha,
            "base_branch": base_branch,
            "pushed": pushed,
        })
        .to_string(),
    );
    Ok(outcome)
}
