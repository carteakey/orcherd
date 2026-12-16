//! Supervisor-only team controls: freezing the team (#1), standing briefs, and reopening
//! finished tasks for another round.

use rusqlite::{Connection, OptionalExtension, params};

use super::OpOutcome;
use super::tasks::unsatisfied_dependencies;
use crate::budget::render_task_brief;
use crate::error::{Error, Result};
use crate::store::{build_team_projection, list_seats, resolve_seat, resolve_task, write_inbox};
use crate::types::{Actor, Address, InboxKind, Op, ReceiptData, SeatRole, Task, TaskStatus};

/// Supervisor seats and humans may steer the team; other seats may not.
pub(super) fn require_supervisor(conn: &Connection, team_id: &str, actor: &Actor, what: &str) -> Result<()> {
    if let Actor::Seat { seat_name, .. } = actor
        && resolve_seat(conn, team_id, seat_name)?.role != SeatRole::Supervisor
    {
        return Err(Error::PermissionDenied(format!("only the supervisor or a human may {what}")));
    }
    Ok(())
}

/// Returns `true` when `status` is a terminal task state (`completed`, `failed`, or `cancelled`).
pub(super) fn is_finished_status(status: TaskStatus) -> bool {
    matches!(
        status,
        TaskStatus::Completed | TaskStatus::Failed | TaskStatus::Cancelled
    )
}

/// Refuses mutations (`done`, `verdict`, `ask`, `task assign`, `task update`, `spawn`, `retry`,
/// `claim`) on a finished task so it cannot be silently reopened; only a supervisor can with
/// `task reopen`.
pub(super) fn refuse_if_finished(task: &Task, action: &str) -> Result<()> {
    if !is_finished_status(task.status) {
        return Ok(());
    }
    let hint = match action {
        "ask" => format!(
            "omit the task id to `orcherd ask` the supervisor without modifying it, or have the supervisor run `orcherd task reopen {}`",
            task.task_id
        ),
        "spawn" | "retry" | "task assign" | "task update" => format!(
            "run `orcherd task reopen {}` first if another round is needed",
            task.task_id
        ),
        _ => format!(
            "use `orcherd ask` to message the supervisor, or have the supervisor run `orcherd task reopen {}`",
            task.task_id
        ),
    };
    Err(Error::validation(format!(
        "cannot `{action}` task '{}': status is already {}; {hint}",
        task.task_id, task.status
    )))
}

/// While a team is frozen, nothing may start new work: no spawns, claims, or assignments.
/// Reads, `ask`, `reply`, `done`, and `verdict` still work so seats can report and wind down.
pub(super) fn refuse_if_frozen(conn: &Connection, team_id: &str, op: &Op) -> Result<()> {
    let starts_work = matches!(
        op,
        Op::SpawnPrepare { .. }
            | Op::TaskClaim { .. }
            | Op::TaskAssign { .. }
            | Op::TaskReopen { .. }
            | Op::TaskLand { .. }
            | Op::TaskCreate { assign: Some(_), .. }
            | Op::TaskUpdate {
                status: Some(TaskStatus::Assigned | TaskStatus::InProgress | TaskStatus::Completed),
                ..
            }
    );
    if !starts_work {
        return Ok(());
    }
    let frozen: Option<(String, Option<String>)> = conn
        .query_row(
            "SELECT paused_at, paused_reason FROM teams WHERE team_id = ?1 AND paused_at IS NOT NULL",
            params![team_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    match frozen {
        Some((at, reason)) => Err(Error::validation(format!(
            "team is frozen since {at}: {}. No new work starts until the supervisor runs `orcherd unfreeze`",
            reason.as_deref().unwrap_or("no reason given")
        ))),
        None => Ok(()),
    }
}

/// `Freeze` (with a reason) or `Unfreeze` (`reason: None`). Supervisor or human only.
/// Every other seat gets a notice; the daemon holds doorbells while the team is frozen.
pub(super) fn exec_freeze(conn: &Connection, team_id: &str, actor: &Actor, now: &str, reason: Option<&str>) -> Result<OpOutcome> {
    let verb = if reason.is_some() { "freeze" } else { "unfreeze" };
    require_supervisor(conn, team_id, actor, &format!("{verb} the team"))?;
    let reason = match reason {
        Some(r) if r.trim().is_empty() => return Err(Error::validation("`freeze` needs a reason")),
        Some(r) => Some(r.trim()),
        None => None,
    };
    let paused_at = reason.map(|_| now);
    conn.execute(
        "UPDATE teams SET paused_at = ?1, paused_reason = ?2, updated_at = ?3 WHERE team_id = ?4",
        params![paused_at, reason, now, team_id],
    )?;
    let (subject, body) = match reason {
        Some(r) => ("Team frozen: stop and start nothing new".to_string(), format!("{r}\n\nFinish or abandon the current step, then end your turn. New spawns, claims, and assignments are refused until the supervisor runs `orcherd unfreeze`.")),
        None => ("Team unfrozen: work can resume".to_string(), "The freeze is lifted. Check `orcherd inbox` and continue your task.".to_string()),
    };
    for seat in list_seats(conn, team_id, true)? {
        if seat.name != actor.actor_name() {
            write_inbox(conn, team_id, &seat.name, actor.actor_name(), InboxKind::Notice, team_id, &subject, &body, now)?;
        }
    }
    Ok(OpOutcome {
        team_id: team_id.to_string(),
        ref_id: Some(team_id.to_string()),
        next: Some(if reason.is_some() { "orcherd unfreeze" } else { "orcherd status" }.to_string()),
        audit_detail: None,
        data: ReceiptData::TeamStatus(Box::new(build_team_projection(conn, team_id)?)),
    })
}

/// Sets a seat's standing brief: the role instructions it keeps across tasks (a reviewer's
/// rubric, a builder's house rules). The seat gets it now, and again whenever it starts in a
/// fresh terminal.
pub(super) fn exec_seat_brief(conn: &Connection, team_id: &str, actor: &Actor, now: &str, seat: &str, brief: &str) -> Result<OpOutcome> {
    require_supervisor(conn, team_id, actor, "set a standing brief")?;
    let brief = brief.trim();
    if brief.is_empty() {
        return Err(Error::validation("a standing brief must not be empty"));
    }
    let s = resolve_seat(conn, team_id, seat)?;
    conn.execute(
        "UPDATE seats SET standing_brief = ?1, updated_at = ?2 WHERE team_id = ?3 AND seat_id = ?4",
        params![brief, now, team_id, s.seat_id],
    )?;
    write_inbox(conn, team_id, &s.name, actor.actor_name(), InboxKind::Notice, &s.seat_id, "Your standing brief (updated)", brief, now)?;
    let updated = resolve_seat(conn, team_id, &s.seat_id)?;
    Ok(OpOutcome::simple(team_id, Some(updated.seat_id.clone()), ReceiptData::Seat(Box::new(updated))))
}

/// Pauses a single seat (`seats.paused_at = now`) without freezing the team (#19).
/// Supervisor or human only. The daemon stops ringing this seat until resumed.
pub(super) fn exec_seat_pause(
    conn: &Connection,
    team_id: &str,
    actor: &Actor,
    now: &str,
    seat: &str,
    reason: Option<&str>,
) -> Result<OpOutcome> {
    require_supervisor(conn, team_id, actor, "pause a seat")?;
    let s = resolve_seat(conn, team_id, seat)?;
    conn.execute(
        "UPDATE seats SET paused_at = ?1, updated_at = ?1 WHERE team_id = ?2 AND seat_id = ?3",
        params![now, team_id, s.seat_id],
    )?;
    let detail = reason
        .map(str::trim)
        .filter(|r| !r.is_empty())
        .unwrap_or("Paused by supervisor. Hold off until resumed.");
    write_inbox(
        conn,
        team_id,
        &s.name,
        actor.actor_name(),
        InboxKind::Notice,
        &s.seat_id,
        "Seat paused",
        detail,
        now,
    )?;
    let updated = resolve_seat(conn, team_id, &s.seat_id)?;
    Ok(OpOutcome {
        team_id: team_id.to_string(),
        ref_id: Some(updated.seat_id.clone()),
        next: Some(format!("Resume with: orcherd seat resume {}", updated.name)),
        audit_detail: None,
        data: ReceiptData::Seat(Box::new(updated)),
    })
}

/// Resumes a single paused seat (`seats.paused_at = NULL`) so queued doorbells deliver (#19).
/// Supervisor or human only.
pub(super) fn exec_seat_resume(
    conn: &Connection,
    team_id: &str,
    actor: &Actor,
    now: &str,
    seat: &str,
) -> Result<OpOutcome> {
    require_supervisor(conn, team_id, actor, "resume a seat")?;
    let s = resolve_seat(conn, team_id, seat)?;
    conn.execute(
        "UPDATE seats SET paused_at = NULL, updated_at = ?1 WHERE team_id = ?2 AND seat_id = ?3",
        params![now, team_id, s.seat_id],
    )?;
    let updated = resolve_seat(conn, team_id, &s.seat_id)?;
    Ok(OpOutcome::simple(
        team_id,
        Some(updated.seat_id.clone()),
        ReceiptData::Seat(Box::new(updated)),
    ))
}

/// Registers or rebinds a lightweight addressable participant (such as a remote
/// peer director connecting over `orcherd tunnel`) to a live terminal address so
/// `orcherd send --to <name>` rings them back via `orcherd daemon` (#21).
pub(super) fn exec_seat_register(
    conn: &Connection,
    team_id: &str,
    now: &str,
    seat: &str,
    role: Option<SeatRole>,
    agent: Option<&str>,
    address: &Address,
) -> Result<OpOutcome> {
    let clean = seat.trim().trim_start_matches('@');
    if clean.is_empty() || clean.chars().any(char::is_whitespace) {
        return Err(Error::validation(
            "`seat register` requires a non-empty seat name without whitespace",
        ));
    }
    if !address.is_bound() {
        return Err(Error::validation(
            "`seat register` requires a bound terminal address (`--terminal <id>`)",
        ));
    }
    let (addr_kind, addr_machine, addr_term) = address.to_db_columns();
    let existing = resolve_seat(conn, team_id, clean).ok();

    if role == Some(SeatRole::Supervisor) {
        let current_sup = crate::store::find_supervisor_seat_name(conn, team_id).ok();
        if let Some(sup_name) = current_sup
            && existing.as_ref().is_none_or(|s| s.name != sup_name)
        {
            return Err(Error::PermissionDenied(format!(
                "team already has supervisor '{sup_name}'; use `orcherd seat handoff` and `orcherd approve` to transfer supervisor role"
            )));
        }
    }

    let seat_id = if let Some(existing) = existing {
        let next_role = role.unwrap_or(existing.role).as_str();
        let next_agent = agent
            .map(str::trim)
            .filter(|a| !a.is_empty())
            .unwrap_or(existing.agent.as_str());
        conn.execute(
            "UPDATE seats SET role = ?1, agent = ?2, address_kind = ?3, address_machine = ?4, address_terminal = ?5, updated_at = ?6 WHERE team_id = ?7 AND seat_id = ?8",
            params![next_role, next_agent, addr_kind, addr_machine, addr_term, now, team_id, existing.seat_id],
        )?;
        existing.seat_id
    } else {
        let seat_id = crate::store::new_id("seat");
        let role_str = role.unwrap_or(SeatRole::Peer).as_str();
        let agent_str = agent
            .map(str::trim)
            .filter(|a| !a.is_empty())
            .unwrap_or("peer");
        conn.execute(
            "INSERT INTO seats (seat_id, team_id, name, role, agent, address_kind, address_machine, address_terminal, keep_open, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 1, ?9, ?9)",
            params![seat_id, team_id, clean, role_str, agent_str, addr_kind, addr_machine, addr_term, now],
        )?;
        seat_id
    };

    let updated = resolve_seat(conn, team_id, &seat_id)?;
    Ok(OpOutcome {
        team_id: team_id.to_string(),
        ref_id: Some(updated.seat_id.clone()),
        next: Some(format!("Send messages with: orcherd send --to {}", updated.name)),
        audit_detail: None,
        data: ReceiptData::Seat(Box::new(updated)),
    })
}

/// Reopens a finished task for another round with a follow-up brief, back to the same
/// assignee and reviewer. The task keeps its review round, so the third FIX escalates across
/// owner-directed rounds too instead of resetting with each new task.
pub(super) fn exec_task_reopen(conn: &Connection, team_id: &str, actor: &Actor, now: &str, task_ref: &str, spec: &str) -> Result<OpOutcome> {
    require_supervisor(conn, team_id, actor, "reopen a task")?;
    let spec = spec.trim();
    if spec.is_empty() {
        return Err(Error::validation("`task reopen` needs a follow-up brief"));
    }
    let task = resolve_task(conn, team_id, task_ref)?;
    if !is_finished_status(task.status) {
        return Err(Error::validation(format!(
            "task '{}' is {}; only a completed, failed or cancelled task can be reopened (use `task assign` to redirect live work)",
            task.task_id, task.status
        )));
    }
    let deps_ready = unsatisfied_dependencies(conn, team_id, &task.deps)?.is_empty();
    let next_status = if !deps_ready {
        TaskStatus::Pending
    } else if task.assignee_seat.is_some() {
        TaskStatus::Assigned
    } else {
        TaskStatus::Ready
    };
    conn.execute(
        "UPDATE tasks \
         SET status = ?1, spec = ?2, result = NULL, started_at = NULL, completed_at = NULL, \
             archived_at = NULL, passed_verdict = 0, approved_commit_sha = NULL, \
             commit_sha = NULL, submitted_by = NULL, updated_at = ?3 \
         WHERE task_id = ?4",
        params![next_status.as_str(), spec, now, task.task_id],
    )?;
    if let Some(assignee) = task.assignee_seat.as_deref()
        && next_status != TaskStatus::Pending
    {
        let subject = format!("Reopened (review round {}): {}", task.review_round, task.title);
        let brief = render_task_brief(spec, task.budget_minutes, task.budget_tokens);
        write_inbox(conn, team_id, assignee, actor.actor_name(), InboxKind::Assigned, &task.task_id, &subject, &brief, now)?;
    }
    let updated = resolve_task(conn, team_id, &task.task_id)?;
    Ok(OpOutcome::simple(team_id, Some(updated.task_id.clone()), ReceiptData::Task(Box::new(updated))))
}

/// Clears `seats.address` when a stopped/released dispatch owned the seat's
/// currently bound terminal so the daemon and UI mod stop targeting a dead terminal.
pub(super) fn clear_seat_address_if_bound(
    conn: &Connection,
    team_id: &str,
    seat_id: &str,
    dispatch_terminal: Option<&str>,
    now: &str,
) -> Result<()> {
    let seat = resolve_seat(conn, team_id, seat_id)?;
    let matches_bound = match (&seat.address, dispatch_terminal) {
        (Address::Core { terminal: bound, .. }, Some(dt)) => bound == dt,
        (Address::Core { .. }, None) => true,
        _ => false,
    };
    if matches_bound {
        conn.execute(
            "UPDATE seats SET address_kind = 'none', address_machine = NULL, address_terminal = NULL, updated_at = ?1 WHERE team_id = ?2 AND seat_id = ?3",
            params![now, team_id, seat.seat_id],
        )?;
    }
    Ok(())
}
