//! Single-transaction `apply(&mut Store, &Actor, RequestEnvelope) -> Result<Receipt>` engine.

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde_json::json;

use crate::budget::render_task_brief;
use crate::error::{Error, Result};
use crate::store::{
    self, Store, build_team_projection, check_reviewer_blindness, derive_title,
    find_supervisor_seat_name, list_audit, list_findings, list_gates, list_seats,
    list_tasks_filtered, new_id, now_iso, resolve_dispatch, resolve_seat, resolve_send_recipients,
    resolve_task, resolve_team_for_actor, write_audit, write_gate, write_inbox,
    write_inbox_with_id,
};
use crate::submissions::{check_round_submitters_blindness, seats_match};
use crate::templates::seed_template_seats;
use crate::types::{
    Actor, DispatchState, GateKind, GateStatus, InboxKind, Op, Receipt, ReceiptData,
    RequestEnvelope, Seat, SeatRole, Task, TaskStatus, TemplateKind,
};

mod archive;
mod daemon;
mod inbox_next;
mod receipts;
mod supervise;
mod tasks;
mod workflow;
use archive::{exec_bulletin_archive, exec_bulletin_list, exec_task_archive};
use daemon::{exec_daemon_escalate, exec_daemon_record_doorbell};
use receipts::{ReceiptKey, ReceiptLookup, lookup_receipt, store_receipt};
use supervise::{
    clear_seat_address_if_bound, exec_freeze, exec_seat_brief, exec_seat_pause, exec_seat_register,
    exec_seat_resume, exec_task_reopen, refuse_if_frozen,
};
use tasks::{
    ensure_task_ready_to_start, exec_task_assign, exec_task_claim, exec_task_create,
    exec_task_land, exec_task_update,
};
use workflow::{
    exec_approve, exec_ask, exec_bulletin_post, exec_done, exec_inbox_read, exec_reply,
    exec_verdict,
};

struct OpOutcome {
    team_id: String,
    ref_id: Option<String>,
    next: Option<String>,
    audit_detail: Option<String>,
    data: ReceiptData,
}

impl OpOutcome {
    fn simple(team_id: &str, ref_id: Option<String>, data: ReceiptData) -> Self {
        Self { team_id: team_id.to_string(), ref_id, next: None, audit_detail: None, data }
    }
}

/// Apply a `RequestEnvelope` inside a single SQLite transaction.
pub fn apply(store: &mut Store, actor: &Actor, envelope: RequestEnvelope) -> Result<Receipt> {
    apply_with_replay(store, actor, envelope).map(|(receipt, _)| receipt)
}

/// Apply a `RequestEnvelope` inside a single SQLite transaction, also returning whether the
/// receipt was replayed from `mutation_receipts`.
pub fn apply_with_replay(store: &mut Store, actor: &Actor, envelope: RequestEnvelope) -> Result<(Receipt, bool)> {
    let read_only = envelope.op.is_read_only();
    // Mutations take the write lock up front (`BEGIN IMMEDIATE`) so concurrent writers wait on
    // `busy_timeout`. A deferred transaction that reads first and then writes fails at once with
    // `database is locked` when another writer got there in between (#28).
    let behavior = if read_only {
        TransactionBehavior::Deferred
    } else {
        TransactionBehavior::Immediate
    };
    let tx = store.conn.transaction_with_behavior(behavior)?;
    let now = now_iso();
    let caller_id = actor.caller_id();
    let op_name = envelope.op.name();

    // Resolve the target team before looking up `mutation_receipts` so `--request-id`
    // is isolated per team (`Op::Init` is store-wide and uses `""`).
    let resolved_team = if matches!(envelope.op, Op::Init { .. }) {
        None
    } else {
        Some(resolve_team_for_actor(&tx, envelope.team.as_deref(), actor)?)
    };
    let receipt_team_id = resolved_team.as_ref().map_or("", |t| t.team_id.as_str());

    let receipt_key = envelope.request_id.as_deref().map(|request_id| ReceiptKey {
        team_id: receipt_team_id,
        caller_id: &caller_id,
        request_id,
    });
    let payload_hash = if let Some(ref key) = receipt_key {
        match lookup_receipt(&tx, key, &envelope.op)? {
            ReceiptLookup::Replay(cached) => return Ok((*cached, true)),
            ReceiptLookup::Fresh(hash) => Some(hash),
        }
    } else {
        None
    };

    let outcome = match envelope.op {
        Op::Init { name, template, goal, workspace_root, bootstrap_symlinks, bootstrap_copies } => {
            exec_init(&tx, actor, &now, &name, template, goal.as_deref(), &workspace_root, &bootstrap_symlinks, &bootstrap_copies)?
        }
        other_op => {
            let team = resolved_team.as_ref().ok_or_else(|| Error::validation("team not resolved"))?;
            if let Actor::Seat { seat_name, .. } = actor {
                let clean = seat_name.trim().trim_start_matches('@');
                tx.execute(
                    "UPDATE seats SET last_seen_at = ?1, updated_at = ?1 WHERE team_id = ?2 AND (name = ?3 OR seat_id = ?3)",
                    params![now, team.team_id, clean],
                )?;
            }
            exec_team_op(&tx, &team.team_id, actor, &now, other_op)
                .map_err(|err| err.with_team(&team.name))?
        }
    };

    if !read_only {
        let detail = outcome.audit_detail.as_deref().unwrap_or("{}");
        write_audit(&tx, &outcome.team_id, actor, op_name, outcome.ref_id.as_deref(), detail, &now)?;
    }

    let team_name = resolved_team
        .as_ref()
        .map(|t| t.name.clone())
        .or_else(|| match &outcome.data {
            ReceiptData::TeamStatus(proj) => Some(proj.team.name.clone()),
            _ => None,
        });

    let receipt = Receipt {
        request_id: envelope.request_id.clone(),
        team_id: outcome.team_id,
        team_name,
        actor: actor.actor_name().to_string(),
        next: outcome.next,
        failed_stage: None,
        data: outcome.data,
    };

    if let (Some(ref key), Some(hash)) = (receipt_key, payload_hash.as_deref()) {
        store_receipt(&tx, key, op_name, hash, &receipt, &now)?;
    }

    tx.commit()?;
    Ok((receipt, false))
}

#[allow(clippy::too_many_arguments)]
fn exec_init(
    conn: &Connection,
    actor: &Actor,
    now: &str,
    name: &str,
    template: Option<TemplateKind>,
    goal: Option<&str>,
    workspace_root: &str,
    bootstrap_symlinks: &[String],
    bootstrap_copies: &[String],
) -> Result<OpOutcome> {
    let clean_name = name.trim();
    if clean_name.is_empty() {
        return Err(Error::validation("team name must not be empty"));
    }
    let symlinks_json = serde_json::to_string(bootstrap_symlinks)?;
    let copies_json = serde_json::to_string(bootstrap_copies)?;
    let template_str = template.map(TemplateKind::as_str);
    let goal_str = goal.unwrap_or("");

    let existing: Option<String> = conn
        .query_row("SELECT team_id FROM teams WHERE name = ?1", params![clean_name], |row| row.get(0))
        .optional()?;

    let team_id = if let Some(tid) = existing {
        conn.execute(
            "UPDATE teams SET goal = ?1, template = COALESCE(?2, template), workspace_root = ?3, bootstrap_symlinks = ?4, bootstrap_copies = ?5, updated_at = ?6 WHERE team_id = ?7",
            params![goal_str, template_str, workspace_root, symlinks_json, copies_json, now, tid],
        )?;
        tid
    } else {
        let tid = new_id("team");
        conn.execute(
            "INSERT INTO teams (team_id, name, goal, template, workspace_root, bootstrap_symlinks, bootstrap_copies, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?8)",
            params![tid, clean_name, goal_str, template_str, workspace_root, symlinks_json, copies_json, now],
        )?;
        tid
    };

    if let Some(tpl) = template {
        seed_template_seats(conn, &team_id, tpl, now)?;
    }

    if let Actor::Seat { seat_name, .. } = actor {
        let clean = seat_name.trim().trim_start_matches('@');
        conn.execute(
            "UPDATE seats SET last_seen_at = ?1, updated_at = ?1 WHERE team_id = ?2 AND (name = ?3 OR seat_id = ?3)",
            params![now, team_id, clean],
        )?;
    }

    let proj = build_team_projection(conn, &team_id)?;
    Ok(OpOutcome {
        team_id: team_id.clone(),
        ref_id: Some(team_id),
        next: Some("orcherd status".to_string()),
        audit_detail: None,
        data: ReceiptData::TeamStatus(Box::new(proj)),
    })
}

fn exec_team_op(conn: &Connection, team_id: &str, actor: &Actor, now: &str, op: Op) -> Result<OpOutcome> {
    refuse_if_frozen(conn, team_id, &op)?;
    match op {
        Op::Init { .. } => Err(Error::validation("Init handled at top level")),
        Op::Status => {
            let proj = build_team_projection(conn, team_id)?;
            let next = daemon::supervisor_warning(&proj);
            let mut result = OpOutcome::simple(team_id, Some(team_id.to_string()), ReceiptData::TeamStatus(Box::new(proj)));
            result.next = next;
            Ok(result)
        }
        op @ Op::SpawnPrepare { .. } => exec_spawn_prepare(conn, team_id, actor, now, op),
        Op::SpawnBindAddress { seat, dispatch_id, address, worktree_path, branch, resume_session } => {
            let s = resolve_seat(conn, team_id, &seat)?;
            let (addr_kind, addr_machine, addr_term) = address.to_db_columns();
            conn.execute(
                "UPDATE seats SET address_kind = ?1, address_machine = ?2, address_terminal = ?3, worktree_path = COALESCE(?4, worktree_path), branch = COALESCE(?5, branch), resume_session = COALESCE(?6, resume_session), updated_at = ?7 WHERE team_id = ?8 AND seat_id = ?9",
                params![addr_kind, addr_machine, addr_term, worktree_path, branch, resume_session, now, team_id, s.seat_id],
            )?;
            if let Some(did) = dispatch_id.as_deref() {
                let disp = resolve_dispatch(conn, team_id, did)?;
                conn.execute(
                    "UPDATE dispatches SET state = 'working', stage = 'running', machine = COALESCE(?1, machine), terminal_address = COALESCE(?2, terminal_address), worktree_path = COALESCE(?3, worktree_path), updated_at = ?4 WHERE dispatch_id = ?5",
                    params![addr_machine, addr_term, worktree_path, now, disp.dispatch_id],
                )?;
            }
            let updated = resolve_seat(conn, team_id, &s.seat_id)?;
            Ok(OpOutcome::simple(team_id, Some(updated.seat_id.clone()), ReceiptData::Seat(Box::new(updated))))
        }
        Op::SeatList { include_remote } => Ok(OpOutcome::simple(team_id, None, ReceiptData::Seats(list_seats(conn, team_id, include_remote)?))),
        Op::SeatShow { seat } => {
            let s = resolve_seat(conn, team_id, &seat)?;
            Ok(OpOutcome::simple(team_id, Some(s.seat_id.clone()), ReceiptData::Seat(Box::new(s))))
        }
        Op::SeatStop { target, reason } => {
            let stop_reason = reason.as_deref().unwrap_or("user_stopped");
            match resolve_dispatch(conn, team_id, &target) {
                Ok(disp) => {
                    conn.execute("UPDATE dispatches SET state = 'stopped', stage = 'stopped', stop_reason = ?1, settled_at = ?2, updated_at = ?2 WHERE dispatch_id = ?3", params![stop_reason, now, disp.dispatch_id])?;
                    clear_seat_address_if_bound(conn, team_id, &disp.seat_id, disp.terminal_address.as_deref(), now)?;
                    let updated = resolve_dispatch(conn, team_id, &disp.dispatch_id)?;
                    return Ok(OpOutcome::simple(team_id, Some(updated.dispatch_id.clone()), ReceiptData::Dispatch(Box::new(updated))));
                }
                Err(Error::NotFound { .. }) => {}
                Err(err) => return Err(err),
            }
            let seat = resolve_seat(conn, team_id, &target)?;
            conn.execute("UPDATE dispatches SET state = 'stopped', stage = 'stopped', stop_reason = ?1, settled_at = ?2, updated_at = ?2 WHERE team_id = ?3 AND seat_id = ?4 AND state IN ('starting', 'ready', 'working')", params![stop_reason, now, team_id, seat.seat_id])?;
            conn.execute("UPDATE seats SET address_kind = 'none', address_machine = NULL, address_terminal = NULL, updated_at = ?1 WHERE team_id = ?2 AND seat_id = ?3", params![now, team_id, seat.seat_id])?;
            let updated = resolve_seat(conn, team_id, &seat.seat_id)?;
            Ok(OpOutcome::simple(team_id, Some(updated.seat_id.clone()), ReceiptData::Seat(Box::new(updated))))
        }
        Op::SeatAbandon { dispatch_id } => {
            let disp = resolve_dispatch(conn, team_id, &dispatch_id)?;
            conn.execute("UPDATE dispatches SET state = 'abandoned', stage = 'abandoned', stop_reason = COALESCE(stop_reason, 'abandoned'), settled_at = ?1, updated_at = ?1 WHERE dispatch_id = ?2", params![now, disp.dispatch_id])?;
            conn.execute("UPDATE tasks SET status = 'ready', assignee_seat = NULL, updated_at = ?1 WHERE task_id = ?2 AND status IN ('assigned', 'in_progress')", params![now, disp.task_id])?;
            conn.execute("UPDATE inbox SET delivered_at = COALESCE(delivered_at, ?1), read_at = COALESCE(read_at, ?1) WHERE team_id = ?2 AND kind = 'dispatch' AND ref_id = ?3", params![now, team_id, disp.dispatch_id])?;
            let updated = resolve_dispatch(conn, team_id, &disp.dispatch_id)?;
            Ok(OpOutcome::simple(team_id, Some(updated.dispatch_id.clone()), ReceiptData::Dispatch(Box::new(updated))))
        }
        Op::SeatRelease { dispatch_id } => {
            let disp = resolve_dispatch(conn, team_id, &dispatch_id)?;
            conn.execute("UPDATE dispatches SET state = 'stopped', stage = 'released', stop_reason = 'released', settled_at = ?1, updated_at = ?1 WHERE dispatch_id = ?2", params![now, disp.dispatch_id])?;
            clear_seat_address_if_bound(conn, team_id, &disp.seat_id, disp.terminal_address.as_deref(), now)?;
            let updated = resolve_dispatch(conn, team_id, &disp.dispatch_id)?;
            Ok(OpOutcome::simple(team_id, Some(updated.dispatch_id.clone()), ReceiptData::Dispatch(Box::new(updated))))
        }
        Op::SeatRebind { seat, address, agent } => {
            let s = resolve_seat(conn, team_id, &seat)?;
            let (addr_kind, addr_machine, addr_term) = address.to_db_columns();
            conn.execute("UPDATE seats SET address_kind = ?1, address_machine = ?2, address_terminal = ?3, updated_at = ?4 WHERE team_id = ?5 AND seat_id = ?6", params![addr_kind, addr_machine, addr_term, now, team_id, s.seat_id])?;
            if let Some(agent) = agent.as_deref().map(str::trim).filter(|a| !a.is_empty()) {
                conn.execute("UPDATE seats SET agent = ?1 WHERE team_id = ?2 AND seat_id = ?3", params![agent, team_id, s.seat_id])?;
            }
            conn.execute("UPDATE dispatches SET machine = ?1, terminal_address = ?2, updated_at = ?3 WHERE team_id = ?4 AND seat_id = ?5 AND state IN ('starting', 'ready', 'working')", params![addr_machine, addr_term, now, team_id, s.seat_id])?;
            let updated = resolve_seat(conn, team_id, &s.seat_id)?;
            if updated.address != s.address || updated.agent != s.agent {
                conn.execute(
                    "UPDATE doorbell SET outcome = NULL, attempts = 0 WHERE team_id = ?1 AND seat_id = ?2 AND outcome = 'stale_target'",
                    params![team_id, s.seat_id],
                )?;
            }
            Ok(OpOutcome::simple(team_id, Some(updated.seat_id.clone()), ReceiptData::Seat(Box::new(updated))))
        }
        Op::SeatRemove { seat } => {
            let target = resolve_seat(conn, team_id, &seat)?;
            let supervisor = find_supervisor_seat_name(conn, team_id)?;
            let payload = json!({ "seat_id": target.seat_id, "seat_name": target.name }).to_string();
            let question = format!("Approve removal of seat '{}'", target.name);
            let gate = write_gate(conn, team_id, None, None, GateKind::ApprovalRemove, actor.actor_name(), &supervisor, &question, &payload, now)?;
            write_inbox(conn, team_id, &supervisor, actor.actor_name(), InboxKind::Question, &gate.gate_id, &question, &question, now)?;
            Ok(OpOutcome { team_id: team_id.to_string(), ref_id: Some(gate.gate_id.clone()), next: Some(format!("Human operator must run: orcherd approve {}", gate.gate_id)), audit_detail: None, data: ReceiptData::Gate(Box::new(gate)) })
        }
        Op::SeatHandoff { to_seat } => {
            let target = resolve_seat(conn, team_id, &to_seat)?;
            let payload = json!({ "to_seat_id": target.seat_id, "to_seat_name": target.name, "from_seat": actor.actor_name() }).to_string();
            let question = format!("Approve supervisor role handoff to '{}'", target.name);
            let gate = write_gate(conn, team_id, None, None, GateKind::ApprovalRole, actor.actor_name(), &target.name, &question, &payload, now)?;
            write_inbox(conn, team_id, &target.name, actor.actor_name(), InboxKind::Question, &gate.gate_id, &question, &question, now)?;
            Ok(OpOutcome { team_id: team_id.to_string(), ref_id: Some(gate.gate_id.clone()), next: Some(format!("Human operator must run: orcherd approve {}", gate.gate_id)), audit_detail: None, data: ReceiptData::Gate(Box::new(gate)) })
        }
        op @ Op::TaskCreate { .. } => exec_task_create(conn, team_id, actor, now, op),
        Op::TaskList { status, ready_only, include_all, include_archived } => Ok(OpOutcome::simple(team_id, None, ReceiptData::Tasks(list_tasks_filtered(conn, team_id, status, ready_only, include_all, include_archived)?))),
        Op::TaskArchive { done_before, limit } => exec_task_archive(conn, team_id, actor, now, done_before.as_deref(), limit),
        Op::TaskShow { task_id } => {
            let task = resolve_task(conn, team_id, &task_id)?;
            Ok(OpOutcome::simple(team_id, Some(task.task_id.clone()), ReceiptData::Task(Box::new(task))))
        }
        Op::TaskAssign { task_id, to_seat, reviewer, spec, override_wip } => exec_task_assign(conn, team_id, actor, now, &task_id, &to_seat, reviewer.as_deref(), spec.as_deref(), override_wip),
        Op::TaskClaim { task_id, override_wip } => exec_task_claim(conn, team_id, actor, now, &task_id, override_wip),
        Op::TaskUpdate { task_id, status, priority } => exec_task_update(conn, team_id, actor, now, &task_id, status, priority),
        Op::InboxRead { peek, seat, limit } => exec_inbox_read(conn, team_id, actor, now, peek, seat.as_deref(), limit),
        Op::Send { to, subject, body } => {
            let recipients = resolve_send_recipients(conn, team_id, actor.actor_name(), &to)?;
            if recipients.is_empty() {
                return Err(Error::validation(format!("no recipient seats matched '{to}'")));
            }
            let mut item_ids = Vec::with_capacity(recipients.len());
            for recipient in &recipients {
                let item_id = new_id("msg");
                let item = write_inbox_with_id(conn, &item_id, team_id, recipient, actor.actor_name(), InboxKind::FollowUp, &item_id, &subject, &body, now)?;
                item_ids.push(item.item_id);
            }
            Ok(OpOutcome::simple(team_id, item_ids.first().cloned(), ReceiptData::Sent { recipients, item_ids }))
        }
        Op::Ask { task_id, question, body } => exec_ask(conn, team_id, actor, now, task_id.as_deref(), &question, body.as_deref()),
        Op::Reply { target_id, body } => exec_reply(conn, team_id, actor, now, &target_id, &body),
        Op::Done { task_id, result, branch, commit_sha, outcome, force } => exec_done(conn, team_id, actor, now, task_id.as_deref(), &result, branch.as_deref(), commit_sha.as_deref(), outcome, force),
        Op::Verdict { task_id, verdict, body, commit_sha } => exec_verdict(conn, team_id, actor, now, &task_id, verdict, &body, commit_sha.as_deref()),
        Op::GateList { status } => Ok(OpOutcome::simple(team_id, None, ReceiptData::Gates(list_gates(conn, team_id, status)?))),
        Op::BulletinPost { subject, body, mentions, reply_to, kind } => exec_bulletin_post(conn, team_id, actor, now, subject.as_deref(), &body, &mentions, reply_to.as_deref(), kind.unwrap_or_default()),
        Op::BulletinList { after_seq, limit, include_all, include_archived, peek } => exec_bulletin_list(conn, team_id, actor, after_seq, limit, include_all, include_archived, peek),
        Op::BulletinArchive { before, limit } => exec_bulletin_archive(conn, team_id, actor, now, before.as_deref(), limit),
        Op::FindingAdd { title, evidence, task_id, confidence } => {
            let resolved_task_id = if let Some(tref) = task_id.as_deref() { Some(resolve_task(conn, team_id, tref)?.task_id) } else { None };
            let finding_id = new_id("find");
            let conf = confidence.unwrap_or_default();
            conn.execute("INSERT INTO findings (finding_id, team_id, author_seat, task_id, title, evidence, confidence, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)", params![finding_id, team_id, actor.actor_name(), resolved_task_id, title, evidence, conf.as_str(), now])?;
            let finding = conn.query_row("SELECT * FROM findings WHERE finding_id = ?1", params![finding_id], store::map_finding)?;
            Ok(OpOutcome::simple(team_id, Some(finding.finding_id.clone()), ReceiptData::Finding(Box::new(finding))))
        }
        Op::FindingList => Ok(OpOutcome::simple(team_id, None, ReceiptData::Findings(list_findings(conn, team_id)?))),
        Op::PendingList => Ok(OpOutcome::simple(team_id, None, ReceiptData::Gates(list_gates(conn, team_id, Some(GateStatus::Pending))?))),
        Op::Approve { gate_id, resolution } => exec_approve(conn, team_id, actor, now, &gate_id, resolution.as_deref()),
        Op::AuditLog { limit } => Ok(OpOutcome::simple(team_id, None, ReceiptData::Audit(list_audit(conn, team_id, limit)?))),
        Op::Freeze { reason } => exec_freeze(conn, team_id, actor, now, Some(&reason)),
        Op::Unfreeze => exec_freeze(conn, team_id, actor, now, None),
        Op::SeatBrief { seat, brief } => exec_seat_brief(conn, team_id, actor, now, &seat, &brief),
        Op::SeatPause { seat, reason } => exec_seat_pause(conn, team_id, actor, now, &seat, reason.as_deref()),
        Op::SeatResume { seat } => exec_seat_resume(conn, team_id, actor, now, &seat),
        Op::SeatRegister { seat, role, agent, address } => exec_seat_register(conn, team_id, now, &seat, role, agent.as_deref(), &address),
        Op::TaskReopen { task, spec } => exec_task_reopen(conn, team_id, actor, now, &task, &spec),
        Op::TaskLand { task_id, commit_sha, source_commit_sha, base_branch, pushed, gates } => exec_task_land(conn, team_id, actor, now, &task_id, &commit_sha, source_commit_sha.as_deref(), &base_branch, pushed, gates),
        Op::DaemonRecordDoorbell { seat, expected_binding, rung_through_seq, outcome } => {
            let target = resolve_seat(conn, team_id, &seat)?;
            if let Some((address, agent)) = expected_binding
                && (address != target.address || agent != target.agent)
            {
                return Err(Error::Validation(format!("doorbell target changed for seat '{seat}'")));
            }
            exec_daemon_record_doorbell(conn, team_id, now, &target, rung_through_seq, outcome)
        }
        Op::DaemonEscalate { seat, dispatch_id, stop_reason, detail } => exec_daemon_escalate(conn, team_id, now, &seat, dispatch_id.as_deref(), &stop_reason, &detail),
    }
}

fn exec_spawn_prepare(conn: &Connection, team_id: &str, actor: &Actor, now: &str, op: Op) -> Result<OpOutcome> {
    let Op::SpawnPrepare { seat, role, agent, model, account, effort, worktree_path, branch, machine, task_id, spec, title, keep_open, resume_session, retry_of } = op else {
        return Err(Error::validation("expected SpawnPrepare"));
    };
    let clean_name = seat.trim().trim_start_matches('@');
    if clean_name.is_empty() {
        return Err(Error::validation("seat name must not be empty"));
    }

    let existing_seat = resolve_seat(conn, team_id, clean_name).ok();
    let warm_reuse = existing_seat.as_ref().is_some_and(|s| s.address.is_bound() && resume_session.is_none());
    let default_wt: Option<String> = conn
        .query_row(
            "SELECT workspace_root FROM teams WHERE team_id = ?1",
            params![team_id],
            |row| row.get::<_, String>(0),
        )
        .optional()?
        .filter(|root| !root.trim().is_empty());

    let seat_record = if let Some(existing) = existing_seat {
        let new_role = role.unwrap_or(existing.role);
        let new_agent = agent.unwrap_or(existing.agent);
        let new_model = model.or(existing.model);
        let new_account = account.or(existing.account);
        let new_effort = effort.or(existing.effort);
        let new_wt = worktree_path.clone().or(existing.worktree_path).or(default_wt);
        let new_branch = branch.clone().or(existing.branch);
        let new_keep_open = keep_open.unwrap_or(existing.keep_open);
        let new_resume = resume_session.or(existing.resume_session);

        conn.execute(
            "UPDATE seats SET role = ?1, agent = ?2, model = ?3, account = ?4, effort = ?5, worktree_path = ?6, branch = ?7, keep_open = ?8, resume_session = ?9, updated_at = ?10 WHERE team_id = ?11 AND seat_id = ?12",
            params![new_role.as_str(), new_agent, new_model, new_account, new_effort, new_wt, new_branch, i64::from(new_keep_open), new_resume, now, team_id, existing.seat_id],
        )?;
        resolve_seat(conn, team_id, &existing.seat_id)?
    } else {
        let seat_id = new_id("seat");
        let r = role.unwrap_or(SeatRole::Worker);
        let ag = agent.unwrap_or_else(|| "antigravity".to_string());
        let ko = keep_open.unwrap_or(true);
        let new_wt = worktree_path.clone().or(default_wt);
        conn.execute(
            "INSERT INTO seats (team_id, seat_id, name, role, agent, model, account, effort, address_kind, worktree_path, branch, keep_open, resume_session, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 'none', ?9, ?10, ?11, ?12, ?13, ?13)",
            params![team_id, seat_id, clean_name, r.as_str(), ag, model, account, effort, new_wt, branch, i64::from(ko), resume_session, now],
        )?;
        conn.execute("INSERT OR IGNORE INTO doorbell (team_id, seat_id, rung_through_seq, attempts) VALUES (?1, ?2, 0, 0)", params![team_id, seat_id])?;
        resolve_seat(conn, team_id, &seat_id)?
    };

    let prev_dispatch = if let Some(retry_id) = retry_of.as_deref() { Some(resolve_dispatch(conn, team_id, retry_id)?) } else { None };
    if let Some(prev) = &prev_dispatch
        && (prev.failure_count >= 3 || prev.state == DispatchState::CircuitBroken)
    {
        return Err(Error::CircuitBroken { task_id: prev.task_id.clone(), dispatch_id: prev.dispatch_id.clone(), failures: prev.failure_count });
    }

    // `spawn --seat <reviewer> --task <task>` (re)starts the task's reviewer: it gets the review
    // request again and nothing about the task changes, so restarts never mint review tasks (#43).
    if let Some(tid) = task_id.as_deref() {
        let task = resolve_task(conn, team_id, tid)?;
        if let Some(rev) = task.reviewer_seat.as_deref()
            && seats_match(conn, team_id, rev, &seat_record.name)?
        {
            return spawn_reviewer_for_task(conn, team_id, actor, now, seat_record, task, spec.as_deref(), warm_reuse);
        }
    }

    let task_record = if let Some(tid) = task_id.as_deref() {
        let task = resolve_task(conn, team_id, tid)?;
        let action = if prev_dispatch.is_some() { "retry" } else { "spawn" };
        ensure_task_ready_to_start(conn, team_id, &task, action)?;
        if let Some(rev) = task.reviewer_seat.as_deref() {
            check_reviewer_blindness(conn, team_id, &seat_record.name, rev)?;
        }
        let new_spec = spec.as_deref().unwrap_or(&task.spec);
        let new_title = title.as_deref().unwrap_or(&task.title);
        conn.execute("UPDATE tasks SET title = ?1, spec = ?2, assignee_seat = ?3, status = 'in_progress', started_at = COALESCE(started_at, ?4), updated_at = ?4 WHERE task_id = ?5", params![new_title, new_spec, seat_record.name, now, task.task_id])?;
        Some(resolve_task(conn, team_id, &task.task_id)?)
    } else if let Some(prev) = &prev_dispatch {
        let task = resolve_task(conn, team_id, &prev.task_id)?;
        ensure_task_ready_to_start(conn, team_id, &task, "retry")?;
        if let Some(rev) = task.reviewer_seat.as_deref() {
            check_reviewer_blindness(conn, team_id, &seat_record.name, rev)?;
        }
        conn.execute("UPDATE tasks SET assignee_seat = ?1, status = 'in_progress', started_at = COALESCE(started_at, ?2), updated_at = ?2 WHERE task_id = ?3", params![seat_record.name, now, task.task_id])?;
        Some(resolve_task(conn, team_id, &task.task_id)?)
    } else if let Some(spec_text) = spec.as_deref() {
        let derived_title = title.unwrap_or_else(|| derive_title(spec_text));
        let tid = new_id("task");
        conn.execute(
            "INSERT INTO tasks (task_id, team_id, title, spec, status, deps, assignee_seat, started_at, created_by, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, 'in_progress', '[]', ?5, ?7, ?6, ?7, ?7)",
            params![tid, team_id, derived_title, spec_text, seat_record.name, actor.actor_name(), now],
        )?;
        Some(resolve_task(conn, team_id, &tid)?)
    } else {
        None
    };

    // A fresh terminal starts with no memory, so it gets its standing brief again first.
    if !warm_reuse && let Some(brief) = seat_record.standing_brief.as_deref().filter(|b| !b.trim().is_empty()) {
        write_inbox(conn, team_id, &seat_record.name, actor.actor_name(), InboxKind::Notice, &seat_record.seat_id, "Your standing brief", brief, now)?;
    }

    let dispatch_record = if let Some(task) = &task_record {
        let inherited_failures = prev_dispatch.as_ref().map_or(0, |d| d.failure_count);
        let dispatch_id = new_id("disp");
        let state = if warm_reuse { DispatchState::Working } else { DispatchState::Starting };
        let stage = if warm_reuse { "dispatched" } else { "accepted" };
        let mach = machine.or_else(|| seat_record.address.machine().map(str::to_string));
        let term = seat_record.address.terminal_str().map(str::to_string);
        let wt = worktree_path.or_else(|| seat_record.worktree_path.clone());

        conn.execute(
            "INSERT INTO dispatches (dispatch_id, team_id, task_id, seat_id, retry_of_dispatch_id, state, stage, failure_count, machine, terminal_address, worktree_path, consumer_generation, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, 0, ?12, ?12)",
            params![dispatch_id, team_id, task.task_id, seat_record.seat_id, prev_dispatch.as_ref().map(|d| d.dispatch_id.as_str()), state.as_str(), stage, inherited_failures, mach, term, wt, now],
        )?;
        let brief = render_task_brief(&task.spec, task.budget_minutes, task.budget_tokens);
        write_inbox(conn, team_id, &seat_record.name, actor.actor_name(), InboxKind::Dispatch, &dispatch_id, &task.title, &brief, now)?;
        Some(resolve_dispatch(conn, team_id, &dispatch_id)?)
    } else {
        None
    };

    let ref_id = dispatch_record.as_ref().map(|d| d.dispatch_id.clone()).or_else(|| Some(seat_record.seat_id.clone()));
    Ok(OpOutcome {
        team_id: team_id.to_string(),
        ref_id,
        next: Some("orcherd inbox".to_string()),
        audit_detail: None,
        data: ReceiptData::SpawnPrepared { seat: Box::new(seat_record), task: task_record.map(Box::new), dispatch: dispatch_record.map(Box::new), warm_reuse, model_check: None },
    })
}

/// Bind a (re)spawned reviewer seat to the task it reviews: re-send the review request (with any
/// extra brief first) and leave the task's assignee, status and dispatches untouched.
#[allow(clippy::too_many_arguments)]
fn spawn_reviewer_for_task(
    conn: &Connection,
    team_id: &str,
    actor: &Actor,
    now: &str,
    seat_record: Seat,
    task: Task,
    extra_brief: Option<&str>,
    warm_reuse: bool,
) -> Result<OpOutcome> {
    if task.status != TaskStatus::Review {
        return Err(Error::validation(format!(
            "seat '{}' is the reviewer of {}, which is {} and not in review yet; the reviewer is woken \
             when the worker runs `orcherd done`. To start the seat now, spawn it without --task",
            seat_record.name,
            task.task_id,
            task.status.as_str()
        )));
    }
    if let Some(assignee) = task.assignee_seat.as_deref() {
        check_reviewer_blindness(conn, team_id, assignee, &seat_record.name)?;
    }
    check_round_submitters_blindness(conn, team_id, &task, &seat_record.name)?;
    if !warm_reuse && let Some(brief) = seat_record.standing_brief.as_deref().filter(|b| !b.trim().is_empty()) {
        write_inbox(conn, team_id, &seat_record.name, actor.actor_name(), InboxKind::Notice, &seat_record.seat_id, "Your standing brief", brief, now)?;
    }
    let report = task.result.as_deref().filter(|r| !r.trim().is_empty()).unwrap_or("(the worker left no report)");
    let body = match extra_brief.filter(|b| !b.trim().is_empty()) {
        Some(brief) => format!("{brief}\n\n---\n\nWorker report:\n\n{report}"),
        None => report.to_string(),
    };
    write_inbox(conn, team_id, &seat_record.name, actor.actor_name(), InboxKind::ReviewRequested, &task.task_id, &format!("Review requested: {}", task.title), &body, now)?;
    Ok(OpOutcome {
        team_id: team_id.to_string(),
        ref_id: Some(task.task_id.clone()),
        next: Some("orcherd inbox".to_string()),
        audit_detail: Some(json!({ "reviewer_for": task.task_id }).to_string()),
        data: ReceiptData::SpawnPrepared { seat: Box::new(seat_record), task: Some(Box::new(task)), dispatch: None, warm_reuse, model_check: None },
    })
}
