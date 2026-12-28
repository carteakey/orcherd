//! Human-readable and `--json` formatting for `Receipt` and CLI commands.

use orcherd_core::{ModelCheckStatus, Receipt, ReceiptData, SeatRole, Task, TaskStatus};
use serde::Serialize;
use std::io::{self, Write as _};

/// Writes `text` to stdout. A reader that went away (`| head`) ends the process with
/// status 0, as `cat` and `git` do; other write errors exit 1 with the reason.
pub fn emit(text: &str, newline: bool) {
    let mut stdout = io::stdout().lock();
    let written = stdout
        .write_all(text.as_bytes())
        .and_then(|()| if newline { stdout.write_all(b"\n") } else { Ok(()) })
        .and_then(|()| stdout.flush());
    match written {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::BrokenPipe => std::process::exit(0),
        Err(e) => {
            eprintln!("orcherd error: failed writing to stdout: {e}");
            std::process::exit(1);
        }
    }
}

pub fn print_value<T: Serialize>(value: &T, json: bool, human: impl FnOnce(&T) -> String) {
    if json {
        if let Ok(s) = serde_json::to_string_pretty(value) {
            outln!("{s}");
        }
    } else {
        outln!("{}", human(value));
    }
}

pub fn format_receipt(receipt: &Receipt, json: bool) -> String {
    format_receipt_with_full(receipt, json, false)
}

pub fn format_receipt_with_full(receipt: &Receipt, json: bool, full: bool) -> String {
    if json {
        let val = receipt_json_value(receipt, full);
        return serde_json::to_string_pretty(&val).unwrap_or_else(|_| "{}".to_owned());
    }

    let mut out = String::new();
    match &receipt.data {
        ReceiptData::TeamStatus(proj) => {
            out.push_str(&format!(
                "Team: {} ({})\nGoal: {}\nWorkspace: {}\n",
                proj.team.name, proj.team.team_id, proj.team.goal, proj.team.workspace_root
            ));
            out.push_str(&format!("Seats ({}):\n", proj.seats.len()));
            for seat in &proj.seats {
                let unread = proj.unread_counts.get(&seat.name).copied().unwrap_or(0);
                // `max_warm_turns` is a warm-reuse ceiling for seats that get recycled between
                // dispatches. A supervisor seat is long-lived (often the human-facing terminal) and
                // is never recycled, so no ceiling and no `[RECYCLE]` warning applies to it (#57).
                let ceiling = if seat.role == SeatRole::Supervisor {
                    None
                } else {
                    proj.max_warm_turns
                };
                let turn_tag = match (proj.seat_turns.get(&seat.name).copied(), ceiling) {
                    (Some(turns), Some(limit)) if turns >= limit => {
                        format!(" turns={turns}/{limit} [RECYCLE]")
                    }
                    (Some(turns), Some(limit)) => format!(" turns={turns}/{limit}"),
                    (Some(turns), None) => format!(" turns={turns}"),
                    (None, _) => String::new(),
                };
                let paused_tag = if seat.paused_at.is_some() { " [PAUSED]" } else { "" };
                out.push_str(&format!(
                    "  - {} [{}] agent={} address={} unread={}{turn_tag}{paused_tag}\n",
                    seat.name, seat.role, seat.agent, seat.address, unread
                ));
            }
            out.push_str(&format!(
                "Tasks ({}) | Active Dispatches ({}) | Pending Gates ({})\n",
                proj.tasks.len(),
                proj.active_dispatches.len(),
                proj.pending_gates.len()
            ));
            if let Some(next_id) = proj.next_ready_task.as_deref()
                && let Some(next_task) = proj.tasks.iter().find(|t| t.task_id == next_id)
            {
                out.push_str(&format!(
                    "Next ready: {} [{}] {}\n",
                    next_task.task_id, next_task.priority, next_task.title
                ));
            }
            if !proj.budget_overruns.is_empty() {
                out.push_str(&format!("Budget overruns ({}):\n", proj.budget_overruns.len()));
                for ov in &proj.budget_overruns {
                    out.push_str(&format!(
                        "  ! {} ({}) {}m/{}m — {}\n",
                        ov.task_id,
                        ov.seat.as_deref().unwrap_or("-"),
                        ov.elapsed_minutes,
                        ov.budget_minutes,
                        ov.title
                    ));
                }
            }
            let now_utc = chrono::Utc::now();
            for task in &proj.tasks {
                let budget_note = format_task_budget(task, now_utc);
                out.push_str(&format!(
                    "  - {} [{}] [{}] {} (assignee: {}, reviewer: {}){budget_note}\n",
                    task.task_id,
                    task.priority,
                    task.status,
                    task.title,
                    task.assignee_seat.as_deref().unwrap_or("-"),
                    task.reviewer_seat.as_deref().unwrap_or("-")
                ));
            }
        }
        ReceiptData::SpawnPrepared {
            seat,
            task,
            dispatch,
            warm_reuse,
            model_check,
        } => {
            out.push_str(&format!(
                "Seat `{}` ({}) [warm_reuse={warm_reuse}] address={}\n",
                seat.name, seat.role, seat.address
            ));
            if let Some(check) = model_check {
                match check.status {
                    ModelCheckStatus::Verified => out.push_str(&format!(
                        "Model: {} (verified: {})\n",
                        check.requested,
                        check.observed.as_deref().unwrap_or("-")
                    )),
                    ModelCheckStatus::Mismatch => out.push_str(&format!(
                        "Model: {} (MISMATCH: {})\n",
                        check.requested,
                        check.observed.as_deref().unwrap_or("-")
                    )),
                    ModelCheckStatus::Unverified => out.push_str(&format!(
                        "Model: {} (unverified)\n",
                        check.requested
                    )),
                }
            }
            if let Some(t) = task {
                out.push_str(&format!("Task: {} [{}] {}\n", t.task_id, t.status, t.title));
            }
            if let Some(d) = dispatch {
                out.push_str(&format!("Dispatch: {} [{}]\n", d.dispatch_id, d.state));
            }
        }
        ReceiptData::Seat(seat) => {
            out.push_str(&format!(
                "Seat `{}` ({}) agent={} address={} worktree={}\n",
                seat.name,
                seat.role,
                seat.agent,
                seat.address,
                seat.worktree_path.as_deref().unwrap_or("-")
            ));
            if let Some(brief) = seat.standing_brief.as_deref() {
                out.push_str(&format!("Standing brief:\n{brief}\n"));
            }
        }
        ReceiptData::Seats(seats) => {
            out.push_str(&format!("Seats ({}):\n", seats.len()));
            for s in seats {
                out.push_str(&format!(
                    "  - {} [{}] agent={} address={} worktree={}\n",
                    s.name,
                    s.role,
                    s.agent,
                    s.address,
                    s.worktree_path.as_deref().unwrap_or("-")
                ));
            }
        }
        ReceiptData::Dispatch(d) => {
            out.push_str(&format!(
                "Dispatch {} [{}] seat={} task={}\n",
                d.dispatch_id, d.state, d.seat_id, d.task_id
            ));
        }
        ReceiptData::Task(t) => {
            out.push_str(&format!(
                "Task {} [{}] [{}] {}\nAssignee: {} | Reviewer: {} | Deps: {:?}\n",
                t.task_id,
                t.priority,
                t.status,
                t.title,
                t.assignee_seat.as_deref().unwrap_or("-"),
                t.reviewer_seat.as_deref().unwrap_or("-"),
                t.deps
            ));
            if let Some(submitted_by) = t.submitted_by.as_deref() {
                out.push_str(&format!("Submitted by: {submitted_by}\n"));
            }
            if let Some(commit_sha) = t.commit_sha.as_deref() {
                out.push_str(&format!("Commit: {commit_sha}\n"));
            }
            if let Some(approved) = t.approved_commit_sha.as_deref() {
                out.push_str(&format!("Approved commit: {approved}\n"));
            }
        }
        ReceiptData::Tasks(tasks) => {
            out.push_str(&format!("Tasks ({}):\n", tasks.len()));
            for t in tasks {
                out.push_str(&format!(
                    "  - {} [{}] [{}] {} (assignee: {}, reviewer: {})\n",
                    t.task_id,
                    t.priority,
                    t.status,
                    t.title,
                    t.assignee_seat.as_deref().unwrap_or("-"),
                    t.reviewer_seat.as_deref().unwrap_or("-")
                ));
            }
        }
        ReceiptData::Inbox(items) => {
            if items.is_empty() {
                out.push_str("Inbox: 0 unread items.\n");
            } else {
                out.push_str(&format!("Inbox ({} item(s)):\n", items.len()));
                for item in items {
                    out.push_str(&format!(
                        "--- [seq {}] {} ({}) from {} ref={} ---\nSubject: {}\n{}\n",
                        item.seq, item.item_id, item.kind, item.from_seat, item.ref_id, item.subject, item.body
                    ));
                }
            }
        }
        ReceiptData::Sent {
            recipients,
            item_ids,
        } => {
            let team_tag = receipt
                .team_name
                .as_deref()
                .map(|t| format!("team: {t}, "))
                .unwrap_or_default();
            out.push_str(&format!(
                "Sent to {recipients:?} ({team_tag}inbox items: {item_ids:?})\n"
            ));
        }
        ReceiptData::Gate(g) => {
            out.push_str(&format!(
                "Gate {} [{}] ({}) from {} -> {}: {}\n",
                g.gate_id, g.status, g.kind, g.asked_by_seat, g.to_seat, g.question
            ));
        }
        ReceiptData::Gates(gates) => {
            out.push_str(&format!("Gates ({}):\n", gates.len()));
            for g in gates {
                out.push_str(&format!(
                    "  - {} [{}] ({}) {} -> {}: {}\n",
                    g.gate_id, g.status, g.kind, g.asked_by_seat, g.to_seat, g.question
                ));
            }
        }
        ReceiptData::Post(p) => {
            let team_tag = receipt
                .team_name
                .as_deref()
                .map(|t| format!(" [team: {t}]"))
                .unwrap_or_default();
            out.push_str(&format!(
                "Bulletin [seq {}] {} ({}){team_tag} by {}: {}\n{}\n",
                p.seq, p.post_id, p.kind, p.author_seat, p.subject, p.body
            ));
        }
        ReceiptData::Posts(posts) => {
            out.push_str(&format!("Bulletin ({} post(s)):\n", posts.len()));
            for p in posts {
                out.push_str(&format!(
                    "  [seq {}] {} ({}) @{}: {}\n    {}\n",
                    p.seq, p.post_id, p.kind, p.author_seat, p.subject, p.body
                ));
            }
        }
        ReceiptData::Finding(f) => {
            out.push_str(&format!(
                "Finding {} [{}] by {}: {}\n",
                f.finding_id, f.confidence, f.author_seat, f.title
            ));
        }
        ReceiptData::Findings(findings) => {
            out.push_str(&format!("Findings ({}):\n", findings.len()));
            for f in findings {
                out.push_str(&format!(
                    "  - {} [{}] by {}: {}\n",
                    f.finding_id, f.confidence, f.author_seat, f.title
                ));
            }
        }
        ReceiptData::Audit(rows) => {
            out.push_str(&format!("Audit Log ({} row(s)):\n", rows.len()));
            for r in rows {
                out.push_str(&format!(
                    "  [seq {}] {} actor={} term={} op={} ref={}\n",
                    r.seq,
                    r.at,
                    r.actor,
                    r.terminal.as_deref().unwrap_or("-"),
                    r.op,
                    r.ref_id.as_deref().unwrap_or("-")
                ));
            }
        }
        ReceiptData::Doorbell(d) => {
            out.push_str(&format!(
                "Doorbell seat={} seq={} attempts={} outcome={:?}\n",
                d.seat_id, d.rung_through_seq, d.attempts, d.outcome
            ));
        }
        ReceiptData::DoneResult {
            task,
            unblocked_task_ids,
            ..
        } => {
            out.push_str(&format!(
                "Task {} settled -> [{}] (unblocked: {:?})\n",
                task.task_id, task.status, unblocked_task_ids
            ));
        }
        ReceiptData::VerdictResult {
            task,
            unblocked_task_ids,
            escalated,
            ..
        } => {
            out.push_str(&format!(
                "Verdict recorded for {} -> [{}] (escalated={escalated}, unblocked={:?})\n",
                task.task_id, task.status, unblocked_task_ids
            ));
        }
        ReceiptData::ArchiveResult { archived_count, .. } => {
            out.push_str(&format!("Archived {archived_count} record(s).\n"));
        }
        ReceiptData::LandResult {
            task,
            commit_sha,
            reviewed_commit_sha,
            base_branch,
            pushed,
            gates,
            post_id,
            unblocked_task_ids,
        } => {
            if commit_sha.is_empty() {
                out.push_str(&format!("Land failed for {} ({})\n", task.task_id, task.title));
            } else {
                let reviewed_tag = match reviewed_commit_sha.as_deref() {
                    Some(rev) if rev != commit_sha => format!(" (reviewed `{rev}`)"),
                    _ => String::new(),
                };
                out.push_str(&format!(
                    "Landed {} -> {} `{}`{reviewed_tag} (pushed={pushed}, bulletin={post_id}, unblocked={unblocked_task_ids:?})\n",
                    task.task_id, base_branch, commit_sha
                ));
            }
            for g in gates {
                let tag = if g.passed { "PASS" } else { "FAIL" };
                out.push_str(&format!("  [{tag}] `{}` ({}ms)\n", g.command, g.duration_ms));
                if !g.passed && !g.output.is_empty() {
                    out.push_str(&format!("    {}\n", g.output.replace('\n', "\n    ")));
                }
            }
        }
    }

    if let Some(ref stage) = receipt.failed_stage {
        out.push_str(&format!("Failed stage: {stage}\n"));
    }
    if let Some(ref next) = receipt.next {
        out.push_str(&format!("Next: {next}\n"));
    }
    out.trim_end().to_owned()
}

/// Serializes `receipt` to a JSON `Value`, dropping task `spec`/`result` bodies by
/// default (replacing them with `spec_bytes`/`result_bytes`) unless `full` is true.
pub fn receipt_json_value(receipt: &Receipt, full: bool) -> serde_json::Value {
    let Ok(mut val) = serde_json::to_value(receipt) else {
        return serde_json::json!({});
    };
    if !full {
        compact_receipt_value(&mut val);
    }
    val
}

fn compact_receipt_value(receipt_val: &mut serde_json::Value) {
    let Some(data_obj) = receipt_val.get_mut("data").and_then(|d| d.as_object_mut()) else {
        return;
    };
    let kind = data_obj
        .get("kind")
        .and_then(|k| k.as_str())
        .map(str::to_owned);
    let Some(val) = data_obj.get_mut("value") else {
        return;
    };
    match kind.as_deref() {
        Some("task") => compact_task_object(val),
        Some("tasks") => {
            if let Some(items) = val.as_array_mut() {
                for item in items {
                    compact_task_object(item);
                }
            }
        }
        Some("team_status") => {
            if let Some(tasks) = val.get_mut("tasks").and_then(|t| t.as_array_mut()) {
                for item in tasks {
                    compact_task_object(item);
                }
            }
        }
        Some("spawn_prepared" | "done_result" | "verdict_result" | "land_result") => {
            if let Some(task) = val.get_mut("task") {
                compact_task_object(task);
            }
        }
        _ => {}
    }
}

fn compact_task_object(task_val: &mut serde_json::Value) {
    let Some(map) = task_val.as_object_mut() else {
        return;
    };
    if let Some(spec) = map.remove("spec")
        && let Some(s) = spec.as_str()
    {
        map.insert("spec_bytes".to_owned(), serde_json::json!(s.len()));
    }
    if let Some(result) = map.remove("result")
        && let Some(s) = result.as_str()
    {
        map.insert("result_bytes".to_owned(), serde_json::json!(s.len()));
    }
}

fn format_task_budget(task: &Task, now_utc: chrono::DateTime<chrono::Utc>) -> String {
    let mut parts = Vec::new();
    if let Some(limit) = task.budget_minutes {
        let is_active = matches!(
            task.status,
            TaskStatus::InProgress | TaskStatus::Assigned | TaskStatus::Blocked
        );
        if is_active
            && let Some(raw) = task.started_at.as_deref()
            && let Ok(ts) = chrono::DateTime::parse_from_rfc3339(raw)
        {
            let elapsed_secs = now_utc
                .signed_duration_since(ts.with_timezone(&chrono::Utc))
                .num_seconds()
                .max(0);
            let elapsed_mins = elapsed_secs / 60;
            if elapsed_secs > i64::from(limit) * 60 {
                parts.push(format!("{elapsed_mins}m/{limit}m OVER"));
            } else {
                parts.push(format!("{elapsed_mins}m/{limit}m"));
            }
        } else {
            parts.push(format!("{limit}m"));
        }
    }
    if let Some(tokens) = task.budget_tokens {
        parts.push(format!("{tokens} tok"));
    }
    if parts.is_empty() {
        String::new()
    } else {
        format!(" [budget: {}]", parts.join(", "))
    }
}

pub fn subcommand_help(cmd: &str) -> &'static str {
    match cmd {
        "init" => "\
orcherd init — Initialize a team in the current repository

Usage: orcherd init [--name <name>] [--template <review-crew|studio-crew|small>] [--goal <text>] [--workspace-root <dir>] [--json]
",
        "status" => "\
orcherd status — Show team roster, tasks, dispatches, and pending gates

Usage: orcherd status [--full] [--json]
",
        "spawn" | "worker-start" => "\
orcherd spawn — Start or reuse a persistent seat on a task

Usage: orcherd spawn --seat <name> [--role <supervisor|reviewer|planner|worker>]
                     [--agent <id>] [--model <id>] [--account <id>] [--effort <low|medium|high|xhigh>]
                     [--worktree <current|new-child|new-top-level|path:DIR>] [--base-branch <ref>]
                     [--on <hc_machine>] [--task <task_id>] [--spec-file <path>] [--title <text>]
                     [--keep-open] [--resume [<session_id>]] [--retry-of <dispatch_id>] [--no-launch] [--no-ui] [--no-parent] [--full] [--json]

Without --task/--spec-file, starts a seat that already has a standing brief or unread inbox items,
points it at its inbox, and creates no task. Refused, with a clear next, when it has neither.
",
        "seat" => "\
orcherd seat — Manage persistent seats and their herdr-core terminals

Inspect:
  orcherd seat list [--include-remote] [--json]
  orcherd seat show <seat> [--json]
  orcherd seat read <seat> [--lines <n>] [--json]

Bind & Configure:
  orcherd seat register <name> [--terminal <hc_terminal>] [--on <machine>] [--role <peer|worker|reviewer|planner>] [--agent <id>] [--json]
  orcherd seat rebind <seat> [--terminal <hc_terminal>] [--on <machine>] [--agent <id>] [--json]   (update terminal address of an existing seat; records the agent found running there)
  orcherd seat brief <seat> --brief-file <path> [--json]   (standing role brief; re-sent on every fresh launch)

Pause & Stop:
  orcherd seat pause <seat> [--reason <text>|--reason-file <path>] [--json]   (interrupt & hold one seat without freezing the team)
  orcherd seat resume <seat> [--json]   (unpause one seat and deliver queued doorbells)
  orcherd seat stop <seat|dispatch_id> [--json]   (stop dispatch and kill terminal; task stays assigned)
  orcherd seat release <dispatch_id> [--json]     (detach & kill one dispatch terminal; task stays assigned)
  orcherd seat abandon <dispatch_id> [--json]     (abandon dispatch and revert its task back to `ready`)

Roster (human-approval gated):
  orcherd seat remove <seat> [--json]
  orcherd seat handoff --to <seat> [--json]
",
        "task" => "\
orcherd task — Manage the Task Board and DAG dependencies

Usage:
  orcherd task create --spec-file <path> [--title <text>] [--priority <P0|P1|P2|P3>] [--budget-minutes <n>] [--budget-tokens <n>] [--gate <cmd>...] [--deps <id,id>] [--assign <seat>] [--reviewer <seat>] [--issue <ref>] [--full] [--json]
  orcherd task list [--status <pending|ready|assigned|in_progress|blocked|review|completed|failed|cancelled|all>] [--ready] [--all] [--archived] [--full] [--json]
  orcherd task show <task_id> [--json]
  orcherd task assign <task_id> --to <seat> [--reviewer <seat>] [--spec-file <path>] [--override] [--full] [--json]
  orcherd task claim <task_id> [--override] [--full] [--json]
  orcherd task update <task_id> [--status <status>] [--priority <P0|P1|P2|P3>] [--full] [--json]
  orcherd task reopen <task_id> --spec-file <path> [--full] [--json]   (another round for the same assignee; keeps the review round)
  orcherd task archive [--done-before <24h|7d|RFC3339>] [--json]   (archive finished tasks without deleting)
",
        "land" => "\
orcherd land — Gate, rebase, fast-forward main & push, complete task, and post bulletin

Usage:
  orcherd land <task_id> --sha <commit> [--base <branch>] [--remote <origin>]
               [--rebase] [--no-push] [--gate <cmd>...] [--request-id <id>] [--full] [--json]

Runs verification gates in a detached throwaway worktree at the exact SHA without
touching the shared checkout, refuses without a passing verdict when a reviewer is set,
never force-pushes, and is idempotent via --request-id.
With --no-push, local landing permits unrelated untracked files. Tracked edits
and file collisions block the fast-forward. After a push, local sync is optional.
",
        "inbox" | "check" => "\
orcherd inbox — Read and mark-read unread assignments, mentions, gate answers, and review requests

Usage: orcherd inbox [--peek] [--seat <seat>] [--limit <n>] [--json]
",
        "send" => "\
orcherd send — Send a direct or @group message to seats

Usage: orcherd send --to <seat|dispatch:id|@all|@idle|@workers|@reviewers> [--subject <text>] --body-file <path> [--json]
",
        "ask" => "\
orcherd ask — Create a blocking decision gate for the supervisor and pause the task

Usage: orcherd ask [<task_id>] --question <text> [--body-file <path>] [--json]
",
        "reply" => "\
orcherd reply — Answer a pending decision gate or inbox item and wake the worker

Usage: orcherd reply <gate_id|item_id> --body-file <path> [--json]
",
        "done" | "worker-done" => "\
orcherd done — Settle an active task and trigger blind review or DAG unblocking

Usage: orcherd done [<task_id>] --result-file <path> [--branch <name>] [--commit <sha>] [--outcome <succeeded|partial|failed>] [--force] [--json]
",
        "verdict" => "\
orcherd verdict — Record a blind reviewer verdict (pass, fix, or escalate)

Usage: orcherd verdict <task_id> --verdict <pass|fix|escalate> --body-file <path> [--commit <sha>] [--json]
",
        "bulletin" => "\
orcherd bulletin — Shared threaded team board

Usage:
  orcherd bulletin post --body-file <path> [--subject <text>] [--to <@seat,@seat>] [--reply-to <post_id>] [--kind <post|handoff|authorized>] [--json]
  orcherd bulletin list [--after <seq>] [--limit <n>] [--all] [--archived] [--peek] [--json]
  orcherd bulletin archive [--before <24h|7d|RFC3339>] [--json]   (archive old posts without deleting)
",
        "finding" => "\
orcherd finding — Record or list durable evidence-backed findings

Usage:
  orcherd finding add --title <text> --evidence-file <path> [--task <task_id>] [--confidence <low|medium|high|verified>] [--json]
  orcherd finding list [--json]
",
        "skills" | "skill" => "\
orcherd skills — Load version-matched skill guides or install the discovery stub

Usage:
  orcherd skills list [--json]
  orcherd skills get [orcherd] [--reference references/<file>.md] [--full] [--json]
  orcherd skills install [--path <dir>] [--json]
",
        "preflight" => "\
orcherd preflight — Compare the agent binary path and version in hc vs. your shell

Usage: orcherd preflight --agent <id> [--on <hc_machine>] [--json]
",
        "tunnel" => "\
orcherd tunnel — Start or stop a supervised reverse SSH socket tunnel for a remote machine

Usage:
  orcherd tunnel <machine> [--remote-socket <path>] [--ssh-arg <arg>...] [--json]
  orcherd tunnel <machine> --stop [--json]

Recorded tunnels are watched by `orcherd daemon` and restarted automatically with backoff
if SSH drops; `--stop` kills the tunnel and removes its record so it stays stopped.
",
        "freeze" | "unfreeze" => "\
orcherd freeze — Stop the whole team at once (supervisor or human)

Usage:
  orcherd freeze (--reason <text> | --reason-file <path>) [--json]
  orcherd unfreeze [--json]

Freeze notifies every seat, refuses new spawns, claims and assignments, and
interrupts every seat that is mid-turn. Reads, ask, reply, done and verdict
still work. Unfreeze lifts it and rings every seat to resume.
",
        _ => crate::cli::HELP_TEXT,
    }
}
