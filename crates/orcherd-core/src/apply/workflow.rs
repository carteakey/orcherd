//! Workflow mutation handlers: approvals, inbox reads, decision gates (`ask`/`reply`),
//! task completion (`done`), blind review (`verdict`), and team bulletin posts.

use rusqlite::{Connection, OptionalExtension, params};
use serde_json::json;

use super::{OpOutcome, supervise::refuse_if_finished};
use crate::error::{Error, Result};
use crate::store::{
    self, check_reviewer_blindness, derive_title, find_active_dispatch_for_seat,
    find_active_task_for_seat, find_supervisor_seat_name, list_inbox, list_seats, map_inbox_item,
    new_id, resolve_dispatch, resolve_gate, resolve_seat, resolve_task, unblock_ready_dag_tasks,
    write_gate, write_inbox,
};
use crate::submissions::{
    canonical_submitter, check_round_submitters_blindness, commit_sha_matches_approved,
    normalize_commit_sha, record_task_submission, resolve_seat_exact, seats_match,
};
use crate::types::{
    Actor, DispatchState, DoneOutcome, Gate, GateKind, GateStatus, InboxItem, InboxKind, PostKind,
    ReceiptData, TaskStatus, VerdictKind,
};

pub(super) fn exec_approve(
    conn: &Connection,
    team_id: &str,
    actor: &Actor,
    now: &str,
    gate_ref: &str,
    resolution: Option<&str>,
) -> Result<OpOutcome> {
    if !actor.is_human() {
        return Err(Error::PermissionDenied(
            "only a human operator may approve pending gates".to_string(),
        ));
    }
    let gate = resolve_gate(conn, team_id, gate_ref)?;
    if gate.status != GateStatus::Pending {
        return Err(Error::validation(format!(
            "gate '{}' is already {}",
            gate.gate_id, gate.status
        )));
    }
    let parsed_payload: serde_json::Value =
        serde_json::from_str(&gate.payload_json).unwrap_or_else(|_| json!({}));

    match gate.kind {
        GateKind::ApprovalRemove => {
            let seat_id = parsed_payload
                .get("seat_id")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("");
            let seat_name = parsed_payload
                .get("seat_name")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("");
            conn.execute(
                "DELETE FROM doorbell WHERE team_id = ?1 AND seat_id = ?2",
                params![team_id, seat_id],
            )?;
            conn.execute(
                "DELETE FROM seats WHERE team_id = ?1 AND (seat_id = ?2 OR name = ?3)",
                params![team_id, seat_id, seat_name],
            )?;
        }
        GateKind::ApprovalRole => {
            let to_seat_id = parsed_payload
                .get("to_seat_id")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("");
            let to_seat_name = parsed_payload
                .get("to_seat_name")
                .and_then(serde_json::Value::as_str)
                .unwrap_or(&gate.to_seat);
            conn.execute(
                "UPDATE seats SET role = 'worker', updated_at = ?1 WHERE team_id = ?2 AND role = 'supervisor'",
                params![now, team_id],
            )?;
            conn.execute(
                "UPDATE seats SET role = 'supervisor', updated_at = ?1 WHERE team_id = ?2 AND (seat_id = ?3 OR name = ?4)",
                params![now, team_id, to_seat_id, to_seat_name],
            )?;
            write_inbox(
                conn,
                team_id,
                to_seat_name,
                "human",
                InboxKind::GateResolved,
                &gate.gate_id,
                "Supervisor role handoff approved",
                &format!("Seat '{to_seat_name}' is now supervisor."),
                now,
            )?;
        }
        GateKind::Question | GateKind::Escalation => {
            if let Some(tid) = gate.task_id.as_deref() {
                conn.execute(
                    "UPDATE tasks SET status = 'in_progress', updated_at = ?1 WHERE task_id = ?2 AND status = 'blocked'",
                    params![now, tid],
                )?;
            }
            write_inbox(
                conn,
                team_id,
                &gate.asked_by_seat,
                "human",
                InboxKind::GateResolved,
                &gate.gate_id,
                &format!("Approved: {}", gate.question),
                resolution.unwrap_or("approved"),
                now,
            )?;
        }
    }

    let res_text = resolution.unwrap_or("approved");
    conn.execute(
        "UPDATE gates SET status = 'resolved', resolution = ?1, resolved_by = 'human', resolved_at = ?2 WHERE gate_id = ?3",
        params![res_text, now, gate.gate_id],
    )?;
    let updated = resolve_gate(conn, team_id, &gate.gate_id)?;
    Ok(OpOutcome::simple(
        team_id,
        Some(updated.gate_id.clone()),
        ReceiptData::Gate(Box::new(updated)),
    ))
}

pub(super) fn exec_inbox_read(
    conn: &Connection,
    team_id: &str,
    actor: &Actor,
    now: &str,
    peek: bool,
    seat: Option<&str>,
    limit: Option<usize>,
) -> Result<OpOutcome> {
    let target_seat = if let Some(s) = seat {
        s.trim().trim_start_matches('@').to_string()
    } else if let Actor::Seat { seat_name, .. } = actor {
        seat_name.trim().trim_start_matches('@').to_string()
    } else {
        find_supervisor_seat_name(conn, team_id)?
    };
    let mut items = list_inbox(conn, team_id, &target_seat, true, limit)?;
    if !peek && !items.is_empty() {
        for item in &mut items {
            conn.execute(
                "UPDATE inbox SET read_at = ?1, delivered_at = COALESCE(delivered_at, ?1) WHERE item_id = ?2",
                params![now, item.item_id],
            )?;
            item.read_at = Some(now.to_string());
            if item.delivered_at.is_none() {
                item.delivered_at = Some(now.to_string());
            }
        }
    }
    let mut outcome = OpOutcome::simple(team_id, Some(target_seat), ReceiptData::Inbox(Vec::new()));
    outcome.next = super::inbox_next::inbox_next(&items);
    outcome.data = ReceiptData::Inbox(items);
    Ok(outcome)
}

pub(super) fn exec_ask(
    conn: &Connection,
    team_id: &str,
    actor: &Actor,
    now: &str,
    task_ref: Option<&str>,
    question: &str,
    body: Option<&str>,
) -> Result<OpOutcome> {
    let task = if let Some(tref) = task_ref {
        Some(resolve_task(conn, team_id, tref)?)
    } else {
        find_active_task_for_seat(conn, team_id, actor.actor_name())?
    };
    if let Some(t) = &task {
        refuse_if_finished(t, "ask")?;
    }
    let active_dispatch = if let Ok(seat) = resolve_seat(conn, team_id, actor.actor_name()) {
        find_active_dispatch_for_seat(
            conn,
            team_id,
            &seat.seat_id,
            task.as_ref().map(|t| t.task_id.as_str()),
        )?
    } else {
        None
    };
    let supervisor = find_supervisor_seat_name(conn, team_id)?;
    let full_body = body.unwrap_or(question);
    let payload = json!({ "body": full_body }).to_string();
    let gate = write_gate(
        conn,
        team_id,
        task.as_ref().map(|t| t.task_id.as_str()),
        active_dispatch.as_ref().map(|d| d.dispatch_id.as_str()),
        GateKind::Question,
        actor.actor_name(),
        &supervisor,
        question,
        &payload,
        now,
    )?;
    if let Some(t) = &task {
        conn.execute(
            "UPDATE tasks SET status = 'blocked', updated_at = ?1 WHERE task_id = ?2",
            params![now, t.task_id],
        )?;
    }
    write_inbox(
        conn,
        team_id,
        &supervisor,
        actor.actor_name(),
        InboxKind::Question,
        &gate.gate_id,
        question,
        full_body,
        now,
    )?;
    Ok(OpOutcome {
        team_id: team_id.to_string(),
        ref_id: Some(gate.gate_id.clone()),
        next: Some("End your turn and wait for reply doorbell.".to_string()),
        audit_detail: None,
        data: ReceiptData::Gate(Box::new(gate)),
    })
}

pub(super) fn exec_reply(
    conn: &Connection,
    team_id: &str,
    actor: &Actor,
    now: &str,
    target_id: &str,
    body: &str,
) -> Result<OpOutcome> {
    let gate = match resolve_gate(conn, team_id, target_id) {
        Ok(g) => g,
        Err(Error::NotFound { .. }) => {
            let inbox_item: Option<InboxItem> = conn
                .query_row(
                    "SELECT * FROM inbox WHERE team_id = ?1 AND item_id = ?2",
                    params![team_id, target_id.trim()],
                    map_inbox_item,
                )
                .optional()?;
            if let Some(item) = inbox_item {
                resolve_gate(conn, team_id, &item.ref_id)?
            } else {
                return Err(Error::not_found("gate", target_id));
            }
        }
        Err(other) => return Err(other),
    };
    conn.execute(
        "UPDATE gates SET status = 'resolved', resolution = ?1, resolved_by = ?2, resolved_at = ?3 WHERE gate_id = ?4",
        params![body, actor.actor_name(), now, gate.gate_id],
    )?;
    if let Some(tid) = gate.task_id.as_deref() {
        conn.execute(
            "UPDATE tasks SET status = 'in_progress', updated_at = ?1 WHERE task_id = ?2 AND status = 'blocked'",
            params![now, tid],
        )?;
    }
    write_inbox(
        conn,
        team_id,
        &gate.asked_by_seat,
        actor.actor_name(),
        InboxKind::GateResolved,
        &gate.gate_id,
        &format!("Reply: {}", gate.question),
        body,
        now,
    )?;
    let updated = resolve_gate(conn, team_id, &gate.gate_id)?;
    Ok(OpOutcome::simple(
        team_id,
        Some(updated.gate_id.clone()),
        ReceiptData::Gate(Box::new(updated)),
    ))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn exec_done(
    conn: &Connection,
    team_id: &str,
    actor: &Actor,
    now: &str,
    task_ref: Option<&str>,
    result: &str,
    branch: Option<&str>,
    commit_sha: Option<&str>,
    outcome: DoneOutcome,
    force: bool,
) -> Result<OpOutcome> {
    let task = if let Some(tref) = task_ref {
        resolve_task(conn, team_id, tref)?
    } else {
        find_active_task_for_seat(conn, team_id, actor.actor_name())?
            .ok_or_else(|| Error::not_found("task", actor.actor_name()))?
    };
    refuse_if_finished(&task, "done")?;
    if let Some(rev) = task.reviewer_seat.as_deref() {
        check_reviewer_blindness(conn, team_id, actor.actor_name(), rev)?;
    }
    if let Some(assignee) = task.assignee_seat.as_deref()
        && !seats_match(conn, team_id, actor.actor_name(), assignee)?
    {
        return Err(Error::PermissionDenied(format!(
            "task '{}' is assigned to seat '{}'; '{}' cannot submit `done`",
            task.task_id,
            assignee,
            actor.actor_name()
        )));
    }

    let caller_seat = resolve_seat_exact(conn, team_id, actor.actor_name())?;
    let (submitter_seat, submitter_agent) = canonical_submitter(actor, caller_seat.as_ref());
    let active_dispatch = if let Some(ref seat) = caller_seat {
        find_active_dispatch_for_seat(conn, team_id, &seat.seat_id, Some(&task.task_id))?
    } else {
        None
    };

    // Refuse `done` when the calling seat has unread supervisor/human messages unless `--force` (#17).
    if !force && let Actor::Seat { ref seat_name, .. } = *actor {
        let clean_caller = seat_name.trim().trim_start_matches('@');
        let active_disp_id = active_dispatch.as_ref().map(|d| d.dispatch_id.as_str());
        let mut stmt = conn.prepare(
            "SELECT i.from_seat FROM inbox i \
             WHERE i.team_id = ?1 \
               AND i.to_seat = ?2 \
               AND i.read_at IS NULL \
               AND i.from_seat != ?2 \
               AND (i.from_seat = 'human' OR EXISTS (\
                   SELECT 1 FROM seats s WHERE s.team_id = i.team_id AND s.name = i.from_seat AND s.role = 'supervisor'\
               )) \
               AND NOT (i.kind = 'assigned' AND i.ref_id = ?3) \
               AND NOT (i.kind = 'dispatch' AND ?4 IS NOT NULL AND i.ref_id = ?4) \
             ORDER BY i.seq ASC",
        )?;
        let senders: Vec<String> = stmt
            .query_map(
                params![team_id, clean_caller, task.task_id, active_disp_id],
                |row| row.get(0),
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        if !senders.is_empty() {
            let mut uniq: Vec<String> = Vec::new();
            for s in &senders {
                if !uniq.contains(s) {
                    uniq.push(s.clone());
                }
            }
            return Err(Error::validation(format!(
                "cannot complete task '{}': {} unread message(s) from {} — run `orcherd inbox` first, or pass `--force`",
                task.task_id,
                senders.len(),
                uniq.join(", ")
            )));
        }
    }

    let settled_dispatch = if let Some(disp) = active_dispatch {
        let (new_state, new_stage) = match outcome {
            DoneOutcome::Succeeded => (DispatchState::SettledSucceeded, "completed"),
            DoneOutcome::Partial => (DispatchState::SettledSucceeded, "partial"),
            DoneOutcome::Failed => (DispatchState::SettledFailed, "failed"),
        };
        conn.execute(
            "UPDATE dispatches SET state = ?1, stage = ?2, settled_at = ?3, updated_at = ?3 WHERE dispatch_id = ?4",
            params![new_state.as_str(), new_stage, now, disp.dispatch_id],
        )?;
        Some(resolve_dispatch(conn, team_id, &disp.dispatch_id)?)
    } else {
        None
    };

    let normalized_branch = branch.map(str::trim).filter(|s| !s.is_empty());
    let normalized_sha = match commit_sha {
        Some(raw) => Some(normalize_commit_sha(raw)?),
        None => None,
    };

    let supervisor = find_supervisor_seat_name(conn, team_id)?;
    let mut unblocked_task_ids = Vec::new();
    record_task_submission(
        conn,
        team_id,
        &task.task_id,
        task.review_round,
        &submitter_seat,
        submitter_agent.as_deref(),
        outcome,
        normalized_branch,
        normalized_sha.as_deref(),
        now,
    )?;

    match outcome {
        DoneOutcome::Partial => {
            conn.execute(
                "UPDATE tasks SET status = 'blocked', assignee_seat = COALESCE(assignee_seat, ?1), submitted_by = ?1, result = ?2, branch = COALESCE(?3, branch), commit_sha = ?4, passed_verdict = 0, approved_commit_sha = NULL, updated_at = ?5 WHERE task_id = ?6",
                params![submitter_seat, result, normalized_branch, normalized_sha, now, task.task_id],
            )?;
            write_inbox(
                conn,
                team_id,
                &supervisor,
                &submitter_seat,
                InboxKind::WorkerDone,
                &task.task_id,
                &format!("Task partial (stopped at budget): {}", task.title),
                result,
                now,
            )?;
        }
        DoneOutcome::Failed => {
            conn.execute(
                "UPDATE tasks SET status = 'failed', assignee_seat = COALESCE(assignee_seat, ?1), submitted_by = ?1, result = ?2, branch = COALESCE(?3, branch), commit_sha = ?4, passed_verdict = 0, approved_commit_sha = NULL, updated_at = ?5 WHERE task_id = ?6",
                params![submitter_seat, result, normalized_branch, normalized_sha, now, task.task_id],
            )?;
            write_inbox(
                conn,
                team_id,
                &supervisor,
                &submitter_seat,
                InboxKind::WorkerDone,
                &task.task_id,
                &format!("Task failed: {}", task.title),
                result,
                now,
            )?;
        }
        DoneOutcome::Succeeded => {
            if let Some(reviewer) = task.reviewer_seat.as_deref() {
                conn.execute(
                    "UPDATE tasks SET status = 'review', assignee_seat = COALESCE(assignee_seat, ?1), submitted_by = ?1, result = ?2, branch = COALESCE(?3, branch), commit_sha = ?4, passed_verdict = 0, approved_commit_sha = NULL, updated_at = ?5 WHERE task_id = ?6",
                    params![submitter_seat, result, normalized_branch, normalized_sha, now, task.task_id],
                )?;
                write_inbox(
                    conn,
                    team_id,
                    reviewer,
                    &submitter_seat,
                    InboxKind::ReviewRequested,
                    &task.task_id,
                    &format!("Review requested: {}", task.title),
                    result,
                    now,
                )?;
                if reviewer != supervisor {
                    write_inbox(
                        conn,
                        team_id,
                        &supervisor,
                        &submitter_seat,
                        InboxKind::Notice,
                        &task.task_id,
                        &format!("Task in review ({reviewer}): {}", task.title),
                        result,
                        now,
                    )?;
                }
            } else {
                conn.execute(
                    "UPDATE tasks SET status = 'completed', assignee_seat = COALESCE(assignee_seat, ?1), submitted_by = ?1, result = ?2, branch = COALESCE(?3, branch), commit_sha = ?4, passed_verdict = 0, approved_commit_sha = NULL, completed_at = ?5, updated_at = ?5 WHERE task_id = ?6",
                    params![submitter_seat, result, normalized_branch, normalized_sha, now, task.task_id],
                )?;
                write_inbox(
                    conn,
                    team_id,
                    &supervisor,
                    &submitter_seat,
                    InboxKind::WorkerDone,
                    &task.task_id,
                    &format!("Task completed: {}", task.title),
                    result,
                    now,
                )?;
                unblocked_task_ids = unblock_ready_dag_tasks(conn, team_id, actor, now)?;
            }
        }
    }

    let updated_task = resolve_task(conn, team_id, &task.task_id)?;
    let audit_detail = Some(
        json!({
            "submitted_by": submitter_seat,
            "submitter_agent": submitter_agent,
            "review_round": task.review_round,
            "outcome": outcome.as_str(),
            "commit_sha": normalized_sha,
        })
        .to_string(),
    );
    Ok(OpOutcome {
        team_id: team_id.to_string(),
        ref_id: Some(updated_task.task_id.clone()),
        next: Some("End your turn.".to_string()),
        audit_detail,
        data: ReceiptData::DoneResult {
            task: Box::new(updated_task),
            dispatch: settled_dispatch.map(Box::new),
            unblocked_task_ids,
        },
    })
}

#[allow(clippy::too_many_arguments)]
pub(super) fn exec_verdict(
    conn: &Connection,
    team_id: &str,
    actor: &Actor,
    now: &str,
    task_ref: &str,
    verdict: VerdictKind,
    body: &str,
    commit_sha: Option<&str>,
) -> Result<OpOutcome> {
    let task = resolve_task(conn, team_id, task_ref)?;
    refuse_if_finished(&task, "verdict")?;
    let explicit_sha = match commit_sha {
        Some(raw) => Some(normalize_commit_sha(raw)?),
        None => None,
    };
    if matches!(verdict, VerdictKind::Pass | VerdictKind::Fix) && task.status != TaskStatus::Review {
        return Err(Error::validation(format!(
            "cannot record `{verdict}` verdict on task '{}': status is {} (expected `review`); wait for the assignee to submit a fresh `orcherd done` first",
            task.task_id, task.status
        )));
    }
    // Anti-self-review: reject if the caller is the current assignee OR submitted the current round
    // (even after task ownership/assignee changed). Checked before designated-reviewer authorization
    // so self-review always reports `ReviewerBlindness`.
    if let Some(assignee) = task.assignee_seat.as_deref() {
        check_reviewer_blindness(conn, team_id, assignee, actor.actor_name())?;
        if let Some(rev) = task.reviewer_seat.as_deref() {
            check_reviewer_blindness(conn, team_id, assignee, rev)?;
        }
    }
    check_round_submitters_blindness(conn, team_id, &task, actor.actor_name())?;
    if let Some(designated) = task.reviewer_seat.as_deref()
        && !seats_match(conn, team_id, actor.actor_name(), designated)?
    {
        return Err(Error::PermissionDenied(format!(
            "task '{}' designates reviewer '{}'; '{}' cannot record a verdict",
            task.task_id,
            designated,
            actor.actor_name()
        )));
    }

    let approved_commit_sha = if verdict == VerdictKind::Pass {
        let submitted_sha = task
            .commit_sha
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_lowercase);
        match (submitted_sha, explicit_sha.clone()) {
            (Some(sub), Some(exp)) => {
                if sub == exp || commit_sha_matches_approved(&exp, &sub) {
                    Some(exp)
                } else if commit_sha_matches_approved(&sub, &exp) {
                    Some(sub)
                } else {
                    return Err(Error::validation(format!(
                        "verdict commit `{exp}` does not match submitted commit `{sub}` for task '{}'; have the assignee submit a fresh `orcherd done --commit {exp}` before passing",
                        task.task_id
                    )));
                }
            }
            (Some(sub), None) => Some(sub),
            (None, Some(exp)) => Some(exp),
            (None, None) => None,
        }
    } else {
        None
    };

    let supervisor = find_supervisor_seat_name(conn, team_id)?;
    let post_id = new_id("post");
    conn.execute(
        "INSERT INTO bulletin (post_id, team_id, author_seat, kind, subject, body, mentions_json, created_at) VALUES (?1, ?2, ?3, 'verdict', ?4, ?5, '[]', ?6)",
        params![post_id, team_id, actor.actor_name(), format!("Verdict {} on {}", verdict, task.task_id), body, now],
    )?;

    let mut unblocked_task_ids = Vec::new();
    let mut created_gate: Option<Gate> = None;
    let mut escalated = false;

    match verdict {
        VerdictKind::Pass => {
            conn.execute(
                "UPDATE tasks SET status = 'completed', passed_verdict = 1, approved_commit_sha = ?1, commit_sha = COALESCE(?1, commit_sha), completed_at = ?2, updated_at = ?2 WHERE task_id = ?3",
                params![approved_commit_sha, now, task.task_id],
            )?;
            unblocked_task_ids = unblock_ready_dag_tasks(conn, team_id, actor, now)?;
            write_inbox(
                conn,
                team_id,
                &supervisor,
                actor.actor_name(),
                InboxKind::Verdict,
                &task.task_id,
                &format!("Verdict PASS: {}", task.title),
                body,
                now,
            )?;
        }
        VerdictKind::Fix => {
            let new_round = task.review_round + 1;
            if new_round >= 3 {
                escalated = true;
                conn.execute(
                    "UPDATE tasks SET status = 'blocked', passed_verdict = 0, approved_commit_sha = NULL, commit_sha = NULL, review_round = ?1, updated_at = ?2 WHERE task_id = ?3",
                    params![new_round, now, task.task_id],
                )?;
                let question = format!(
                    "Task '{}' reached {} review fix rounds; auto-escalated to supervisor",
                    task.title, new_round
                );
                let payload = json!({ "review_round": new_round, "body": body }).to_string();
                let gate = write_gate(
                    conn,
                    team_id,
                    Some(&task.task_id),
                    None,
                    GateKind::Escalation,
                    actor.actor_name(),
                    &supervisor,
                    &question,
                    &payload,
                    now,
                )?;
                write_inbox(
                    conn,
                    team_id,
                    &supervisor,
                    actor.actor_name(),
                    InboxKind::Escalation,
                    &task.task_id,
                    &format!("Auto-escalation (fix round {new_round}): {}", task.title),
                    body,
                    now,
                )?;
                created_gate = Some(gate);
            } else {
                conn.execute(
                    "UPDATE tasks SET status = 'in_progress', passed_verdict = 0, approved_commit_sha = NULL, commit_sha = NULL, review_round = ?1, submitted_by = NULL, updated_at = ?2 WHERE task_id = ?3",
                    params![new_round, now, task.task_id],
                )?;
                let recipient = task.assignee_seat.as_deref().unwrap_or(supervisor.as_str());
                let subject = format!("Verdict FIX (round {new_round}): {}", task.title);
                write_inbox(
                    conn,
                    team_id,
                    recipient,
                    actor.actor_name(),
                    InboxKind::Verdict,
                    &task.task_id,
                    &subject,
                    body,
                    now,
                )?;
                // The supervisor hears every verdict, not only PASS, so a FIX can be recorded
                // before the assignee comes back with the fixes.
                if recipient != supervisor && actor.actor_name() != supervisor {
                    write_inbox(
                        conn,
                        team_id,
                        &supervisor,
                        actor.actor_name(),
                        InboxKind::Verdict,
                        &task.task_id,
                        &format!("{subject} (sent to {recipient})"),
                        body,
                        now,
                    )?;
                }
            }
        }
        VerdictKind::Escalate => {
            escalated = true;
            conn.execute(
                "UPDATE tasks SET status = 'blocked', passed_verdict = 0, approved_commit_sha = NULL, updated_at = ?1 WHERE task_id = ?2",
                params![now, task.task_id],
            )?;
            let question = format!("Reviewer escalated task '{}'", task.title);
            let payload = json!({ "body": body }).to_string();
            let gate = write_gate(
                conn,
                team_id,
                Some(&task.task_id),
                None,
                GateKind::Escalation,
                actor.actor_name(),
                &supervisor,
                &question,
                &payload,
                now,
            )?;
            write_inbox(
                conn,
                team_id,
                &supervisor,
                actor.actor_name(),
                InboxKind::Escalation,
                &task.task_id,
                &format!("Reviewer escalation: {}", task.title),
                body,
                now,
            )?;
            created_gate = Some(gate);
        }
    }

    let updated_task = resolve_task(conn, team_id, &task.task_id)?;
    let mut outcome = OpOutcome::simple(
        team_id,
        Some(updated_task.task_id.clone()),
        ReceiptData::VerdictResult {
            task: Box::new(updated_task),
            gate: created_gate.map(Box::new),
            unblocked_task_ids,
            escalated,
        },
    );
    outcome.audit_detail = Some(
        json!({
            "verdict": verdict.as_str(),
            "approved_commit_sha": approved_commit_sha,
            "commit_sha": explicit_sha,
        })
        .to_string(),
    );
    Ok(outcome)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn exec_bulletin_post(
    conn: &Connection,
    team_id: &str,
    actor: &Actor,
    now: &str,
    subject: Option<&str>,
    body: &str,
    mentions: &[String],
    reply_to: Option<&str>,
    kind: PostKind,
) -> Result<OpOutcome> {
    let mut normalized_mentions = Vec::new();
    for m in mentions {
        let clean = m.trim().trim_start_matches('@');
        if !clean.is_empty() && !normalized_mentions.iter().any(|x| x == clean) {
            normalized_mentions.push(clean.to_string());
        }
    }
    let known_seats = list_seats(conn, team_id, true)?;
    for token in body.split_whitespace() {
        if let Some(rest) = token.strip_prefix('@') {
            let clean = rest.trim_matches(|c: char| !c.is_alphanumeric() && c != '-' && c != '_');
            if known_seats.iter().any(|s| s.name == clean)
                && !normalized_mentions.iter().any(|x| x == clean)
            {
                normalized_mentions.push(clean.to_string());
            }
        }
    }

    let post_id = new_id("post");
    let derived_subj = derive_title(body);
    let subj = subject.unwrap_or(&derived_subj);
    let mentions_json = serde_json::to_string(&normalized_mentions)?;
    conn.execute(
        "INSERT INTO bulletin (post_id, team_id, author_seat, reply_to_post_id, kind, subject, body, mentions_json, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        params![post_id, team_id, actor.actor_name(), reply_to, kind.as_str(), subj, body, mentions_json, now],
    )?;

    for mentioned in &normalized_mentions {
        write_inbox(
            conn,
            team_id,
            mentioned,
            actor.actor_name(),
            InboxKind::Mention,
            &post_id,
            subj,
            body,
            now,
        )?;
    }

    let post = conn.query_row(
        "SELECT * FROM bulletin WHERE post_id = ?1",
        params![post_id],
        store::map_post,
    )?;
    Ok(OpOutcome::simple(
        team_id,
        Some(post.post_id.clone()),
        ReceiptData::Post(Box::new(post)),
    ))
}
