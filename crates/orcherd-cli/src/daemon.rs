//! Event-driven doorbell delivery, auto-escalation, `doc.set` projection,
//! and remote socket server (`orcherd daemon`, `SPEC.md` §§5–7).

use crate::{
    daemon_events::{
        active_dispatch_for_seat, publish_team_doc, seat_agent_in_front, seat_matches_terminal,
    },
    error::{Error, Result},
    identity::{resolve_db_path, resolve_state_dir},
};
pub use crate::{
    daemon_events::{handle_core_notice, handle_core_notice_with_core},
    daemon_proc::{DaemonStatus, lock_file_path, start_detached, status, stop},
};
#[cfg(unix)]
use crate::daemon_proc::{bind_remote_listeners, poll_remote_listeners};
pub(crate) use crate::daemon_proc::{process_is_alive, terminate_process};
use orcherd_core::{
    Actor, Address, DoorbellOutcome, Op, RequestEnvelope, Seat, SeatRole, Store, TeamProjection, format_doorbell,
};
use orcherd_hc::{
    Core, Error as HcError,
    event::{Notice, TerminalChange},
    wire::{BLOCKED, STATUS_MISMATCH, SendText, Sent, StatusState, Terminal},
};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
    time::{Duration, Instant},
};

/// How long a doorbell may be refused before the supervisor hears about it once.
const ESCALATE_AFTER: Duration = Duration::from_secs(60);

/// How long a newly seen terminal may report `blocked` during startup (e.g. while
/// `agy` loads its token source) before the daemon escalates it.
pub const STARTUP_GRACE: Duration = Duration::from_secs(15);

/// When to ring a seat, from the status its harness reports to herdr-core.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ring {
    /// Mid-turn: wait. The doorbell goes out when the turn ends.
    Wait,
    /// `idle`: ring, with herdr-core re-checking `idle` as it types.
    IfIdle,
    /// Turn over but not `idle` (`done`, `error`, no status reported): ring now.
    /// herdr-core still refuses a terminal blocked on a dialog.
    Now,
}

/// `hc send --if` only takes `idle` or `working`, and some harnesses (agy) end a turn as
/// `done` and stay there, so gating on `idle` alone never rang them (#12).
pub fn ring_condition(state: Option<StatusState>) -> Ring {
    match state {
        Some(StatusState::Working) => Ring::Wait,
        Some(StatusState::Idle) => Ring::IfIdle,
        Some(StatusState::Blocked | StatusState::Done | StatusState::Error | StatusState::Other) | None => Ring::Now,
    }
}

/// Per-seat memory of refused rings and startup-grace blocks, kept by the daemon
/// instead of the store so transient blips don't write audit rows or false escalations.
#[derive(Debug, Default)]
pub struct RingBackoff {
    refused_since: BTreeMap<(String, String), Instant>,
    escalated: BTreeSet<(String, String)>,
    /// Terminals already seen `working`, `idle`, or `done` (past startup grace).
    ready_terminals: BTreeSet<String>,
    /// Startup `blocked` notices waiting out `STARTUP_GRACE`, keyed by terminal address.
    pending_blocks: BTreeMap<String, (Instant, String)>,
    /// Tracks `working` seats with frozen screens while unread inbox items or active dispatches wait (#8, #16).
    stall: crate::stall::StallWatch,
    /// Tracks non-supervisor seats that go `idle`/`done` mid-task or mid-review without reporting back (#16).
    active: crate::active_watch::ActiveWatch,
    /// Tracks supervisor silence for optional prompt-cache keepalive pings (#15).
    pub(crate) keepalive: crate::keepalive::KeepaliveWatch,
    /// Throttles optional `.orcherd.toml` archive retention sweeps (#2).
    retention: crate::retention::RetentionWatch,
    /// Budget-overrun escalations already sent to the supervisor, keyed by `(team_id, task_id)` (#4).
    budget_notified: BTreeSet<(String, String)>,
}

impl RingBackoff {
    /// True once this seat's rings have been refused for longer than `ESCALATE_AFTER`.
    fn stalled(&mut self, key: &(String, String)) -> bool {
        self.refused_since.entry(key.clone()).or_insert_with(Instant::now).elapsed() >= ESCALATE_AFTER
    }

    /// True the first time it's asked for this seat since the last delivery.
    fn escalate_once(&mut self, key: &(String, String)) -> bool {
        self.escalated.insert(key.clone())
    }

    fn clear_delivery(&mut self, key: &(String, String)) {
        self.refused_since.remove(key);
        self.escalated.remove(key);
    }

    fn clear(&mut self, key: &(String, String)) {
        self.clear_delivery(key);
        self.stall.clear(key);
        self.active.clear(key);
    }

    pub(crate) fn mark_ready(&mut self, terminal: &str) {
        self.pending_blocks.remove(terminal);
        self.ready_terminals.insert(terminal.to_owned());
    }

    pub(crate) fn clear_pending_block(&mut self, terminal: &str) {
        self.pending_blocks.remove(terminal);
    }

    /// True if `terminal` is past startup grace (already seen ready, or first seen
    /// blocked at least `STARTUP_GRACE` ago); otherwise records/keeps its start time.
    pub(crate) fn block_grace_elapsed(&mut self, terminal: &str, detail: String, now: Instant) -> bool {
        if self.ready_terminals.contains(terminal) {
            return true;
        }
        let since = self.pending_blocks.entry(terminal.to_owned()).or_insert((now, detail)).0;
        if now.saturating_duration_since(since) >= STARTUP_GRACE {
            self.pending_blocks.remove(terminal);
            self.ready_terminals.insert(terminal.to_owned());
            true
        } else {
            false
        }
    }

    /// Escalates any deferred startup `blocked` notices whose grace period has elapsed.
    pub fn flush_pending_blocks(&mut self, store: &mut Store, now: Instant) -> usize {
        let due: Vec<String> = self
            .pending_blocks
            .iter()
            .filter(|(_, (since, _))| now.saturating_duration_since(*since) >= STARTUP_GRACE)
            .map(|(terminal, _)| terminal.clone())
            .collect();
        if due.is_empty() {
            return 0;
        }
        let Ok(team_ids) = list_all_team_ids(store) else {
            return 0;
        };
        let actor = Actor::Human {
            terminal: Some("orcherd-daemon".to_owned()),
        };
        let mut escalated = 0usize;
        for terminal in due {
            let Some((_, detail)) = self.pending_blocks.remove(&terminal) else {
                continue;
            };
            self.ready_terminals.insert(terminal.clone());
            for team_id in &team_ids {
                let Ok(proj) = store.team_projection(team_id) else {
                    continue;
                };
                for seat in &proj.seats {
                    if seat.role != SeatRole::Supervisor && seat_matches_terminal(seat, &terminal) {
                        let _ = store.apply(
                            &actor,
                            RequestEnvelope::new(Op::DaemonEscalate {
                                seat: seat.name.clone(),
                                dispatch_id: active_dispatch_for_seat(&proj, &seat.seat_id),
                                stop_reason: "blocked".to_owned(),
                                detail: detail.clone(),
                            })
                            .with_team(team_id),
                        );
                        escalated += 1;
                    }
                }
            }
        }
        escalated
    }
}

/// A list RPC failure gives no evidence about the binding. Workers retain
/// their existing send fallback, but a supervisor must be positively identified.
pub(crate) enum RingTarget<'a> {
    Ready(Option<&'a Terminal>),
    Retry,
    StaleSupervisor,
    WorkerExited,
}

pub(crate) fn ring_target<'a>(
    seat: &Seat,
    target: &str,
    listed: Option<&'a [Terminal]>,
    cfg: Option<&crate::worktree::ProjectConfigFile>,
) -> RingTarget<'a> {
    if seat.role == SeatRole::Supervisor {
        let Some(terms) = listed else { return RingTarget::Retry };
        // A local terminal can have the same short id as a remote supervisor.
        return match terms.iter().find(|r| r.address == target) {
            Some(r) if seat_agent_in_front(r, seat, cfg) => RingTarget::Ready(Some(r)),
            _ => RingTarget::StaleSupervisor,
        };
    }
    let record = listed.and_then(|terms| {
        terms.iter().find(|r| seat_matches_terminal(seat, &r.address))
    });
    match record {
        Some(r) if r.foreground.is_some() && !seat_agent_in_front(r, seat, cfg) => {
            RingTarget::WorkerExited
        }
        _ => RingTarget::Ready(record),
    }
}

fn record_doorbell(
    store: &mut Store, actor: &Actor, seat: &Seat, seq: i64, outcome: DoorbellOutcome,
) -> bool {
    let result = store.apply(
        actor,
        RequestEnvelope::new(Op::DaemonRecordDoorbell {
            seat: seat.seat_id.clone(),
            expected_binding: Some((seat.address.clone(), seat.agent.clone())),
            rung_through_seq: seq,
            outcome,
        })
        .with_team(&seat.team_id),
    );
    if let Err(err) = result {
        eprintln!("orcherd daemon: could not record doorbell for {}: {err}", seat.name);
        return false;
    }
    true
}

fn report_stale_target(store: &mut Store, actor: &Actor, proj: &TeamProjection, seat: &Seat, seq: i64) {
    // Persist the transition once, even across restarts. Keep checking on every tick.
    if proj.doorbells.iter().any(|d| {
        d.seat_id == seat.seat_id && d.outcome == Some(DoorbellOutcome::StaleTarget)
    }) {
        return;
    }
    if record_doorbell(store, actor, seat, seq, DoorbellOutcome::StaleTarget) {
        eprintln!(
            "WARNING: team {} supervisor {} has a stale doorbell target ({}). Run orcherd status.",
            proj.team.name, seat.name, seat.address
        );
    }
}

/// Delivers a single doorbell to `(team_id, seat_name)` when no daemon is
/// running for `state_dir`. When a daemon is running, it wakes on SQLite's
/// `data_version` and owns delivery, preventing concurrent duplicate doorbells
/// and spurious cross-team `exited` strikes from `orcherd spawn`.
pub fn ring_seat_if_no_daemon(
    store: &mut Store,
    state_dir: &Path,
    core: &Core,
    team_id: &str,
    seat_name: &str,
) -> Result<bool> {
    ring_seat_if_no_daemon_with(
        store,
        state_dir,
        team_id,
        seat_name,
        || core.list(false).ok().map(|l| l.terminals),
        |send| core.send(send),
    )
}

pub(crate) fn ring_seat_if_no_daemon_with<L, S>(
    store: &mut Store,
    state_dir: &Path,
    team_id: &str,
    seat_name: &str,
    list_terminals: L,
    send_text: S,
) -> Result<bool>
where
    L: FnOnce() -> Option<Vec<Terminal>>,
    S: FnOnce(&SendText<'_>) -> orcherd_hc::Result<Sent>,
{
    if status(state_dir).running {
        return Ok(false);
    }
    let proj = store
        .team_projection(team_id)
        .map_err(|e| Error::message(format!("failed to load projection for `{team_id}`: {e}")))?;
    if proj.team.paused_at.is_some() {
        return Ok(false);
    }
    let Some(seat) = proj.seats.iter().find(|s| s.name == seat_name) else {
        return Ok(false);
    };
    if seat.paused_at.is_some() {
        return Ok(false);
    }
    let Address::Core {
        ref machine,
        ref terminal,
    } = seat.address
    else {
        return Ok(false);
    };
    let target_address = match machine {
        Some(m) if !terminal.contains('/') => format!("{m}/{terminal}"),
        _ => terminal.clone(),
    };
    let undelivered = store
        .list_undelivered_inbox(team_id, &seat.name)
        .map_err(|e| Error::message(format!("failed listing undelivered inbox: {e}")))?;
    let Some(latest) = undelivered.last() else {
        return Ok(false);
    };
    let listed = list_terminals();
    let project_cfg =
        crate::worktree::load_project_config(Path::new(&proj.team.workspace_root)).ok();
    let actor = Actor::Human {
        terminal: Some("orcherd-daemon".to_owned()),
    };
    let record = match ring_target(seat, &target_address, listed.as_deref(), project_cfg.as_ref()) {
        RingTarget::Ready(record) => record,
        RingTarget::StaleSupervisor => {
            report_stale_target(store, &actor, &proj, seat, latest.seq);
            return Ok(false);
        }
        RingTarget::Retry | RingTarget::WorkerExited => return Ok(false),
    };
    let state = record.and_then(|r| r.status.as_ref()).map(|st| st.state);
    let only_if = match ring_condition(state) {
        Ring::Wait => return Ok(false),
        Ring::IfIdle => Some("idle"),
        Ring::Now => None,
    };
    let doorbell_line = format_doorbell(undelivered.len(), latest.kind, &latest.ref_id);
    let sent = match send_text(&SendText {
        force: false,
        only_if,
        terminal: &target_address,
        text: &doorbell_line,
    }) {
        Ok(sent) => sent,
        Err(HcError::Refused { kind: Some(kind), .. })
            if seat.role == SeatRole::Supervisor && kind == "not_found" =>
        {
            report_stale_target(store, &actor, &proj, seat, latest.seq);
            return Ok(false);
        }
        Err(_) => return Ok(false),
    };
    if sent.started == Some(false) {
        return Ok(false);
    }
    let outcome = if sent.started == Some(true) {
        DoorbellOutcome::Confirmed
    } else {
        DoorbellOutcome::Unconfirmed
    };
    Ok(record_doorbell(store, &actor, seat, latest.seq, outcome))
}

/// Runs one delivery and escalation pass across all teams in `store`, using `core` when available.
pub fn tick_once(
    store: &mut Store,
    core: Option<&Core>,
    backoff: &mut RingBackoff,
) -> Result<usize> {
    let team_ids = list_all_team_ids(store)?;
    let mut deliveries = 0usize;
    let actor = Actor::Human {
        terminal: Some("orcherd-daemon".to_owned()),
    };

    for team_id in team_ids {
        let proj = store
            .team_projection(&team_id)
            .map_err(|e| Error::message(format!("failed to load projection for `{team_id}`: {e}")))?;

        if let Some(core) = core {
            publish_team_doc(core, &proj);
        }

        if proj.team.paused_at.is_some() {
            for seat in &proj.seats {
                if seat.role == SeatRole::Supervisor {
                    backoff.keepalive.clear(&team_id, &seat.seat_id);
                }
            }
            continue;
        }

        let listed_terminals = core.and_then(|c| c.list(false).ok()).map(|l| l.terminals);
        let project_cfg = match crate::worktree::load_project_config(Path::new(&proj.team.workspace_root)) {
            Ok(cfg) => Some(cfg),
            Err(err) => {
                eprintln!("orcherd daemon: {err}");
                None
            }
        };
        let tick_now = Instant::now();
        if let Some(ref cfg) = project_cfg {
            let _ = backoff.retention.maybe_sweep(
                store,
                &team_id,
                cfg,
                tick_now,
                chrono::Utc::now(),
            );
        }

        // Flag newly overrunning budgeted tasks once to the supervisor (#4).
        let active_overrun_keys: BTreeSet<(String, String)> = proj
            .budget_overruns
            .iter()
            .map(|ov| (team_id.clone(), ov.task_id.clone()))
            .collect();
        backoff
            .budget_notified
            .retain(|(tid, task_id)| tid != &team_id || active_overrun_keys.contains(&(tid.clone(), task_id.clone())));
        for ov in &proj.budget_overruns {
            let key = (team_id.clone(), ov.task_id.clone());
            if let Some(seat_name) = ov.seat.as_deref()
                && backoff.budget_notified.insert(key)
            {
                let _ = store.apply(
                    &actor,
                    RequestEnvelope::new(Op::DaemonEscalate {
                        seat: seat_name.to_owned(),
                        dispatch_id: Some(ov.task_id.clone()),
                        stop_reason: "budget_overrun".to_owned(),
                        detail: format!(
                            "Task '{}' ({}) on seat `{seat_name}` exceeded its {}m budget (elapsed {}m). Check `orcherd status` or ask the seat to hand in with `orcherd done --outcome partial`.",
                            ov.title, ov.task_id, ov.budget_minutes, ov.elapsed_minutes
                        ),
                    })
                    .with_team(&team_id),
                );
            }
        }

        for seat in &proj.seats {
            if seat.paused_at.is_some() {
                backoff.keepalive.clear(&team_id, &seat.seat_id);
                continue;
            }
            let key = (team_id.clone(), seat.seat_id.clone());
            let Address::Core {
                ref machine,
                ref terminal,
            } = seat.address
            else {
                backoff.clear(&key);
                backoff.keepalive.clear(&team_id, &seat.seat_id);
                continue;
            };
            let target_address = match machine {
                Some(m) if !terminal.contains('/') => format!("{m}/{terminal}"),
                _ => terminal.clone(),
            };

            let undelivered = store
                .list_undelivered_inbox(&team_id, &seat.name)
                .map_err(|e| Error::message(format!("failed listing undelivered inbox: {e}")))?;
            if undelivered.is_empty() {
                backoff.clear_delivery(&key);
                if let Some(core) = core {
                    if seat.role == SeatRole::Supervisor {
                        backoff.stall.clear(&key);
                        backoff.active.clear(&key);
                        backoff.keepalive.maybe_ping(
                            &proj,
                            seat,
                            project_cfg
                                .as_ref()
                                .and_then(|cfg| cfg.keepalive_interval(&seat.name)),
                            false,
                            listed_terminals.as_deref(),
                            project_cfg.as_ref(),
                            core,
                            tick_now,
                        );
                    } else {
                        let record = listed_terminals.as_ref().and_then(|terms| {
                            terms
                                .iter()
                                .find(|r| r.address == target_address || r.address == *terminal)
                        });
                        backoff.active.tick_seat(
                            &mut backoff.stall,
                            store,
                            core,
                            &proj,
                            seat,
                            &target_address,
                            record,
                            project_cfg.as_ref(),
                            tick_now,
                        );
                    }
                }
                continue;
            }
            backoff.active.clear(&key);
            let Some(latest) = undelivered.last() else {
                continue;
            };
            let max_seq = latest.seq;
            let doorbell_line = format_doorbell(undelivered.len(), latest.kind, &latest.ref_id);

            let Some(core) = core else {
                continue;
            };

            let record = match ring_target(
                seat, &target_address, listed_terminals.as_deref(), project_cfg.as_ref(),
            ) {
                RingTarget::Retry => continue,
                RingTarget::StaleSupervisor => {
                    report_stale_target(store, &actor, &proj, seat, max_seq);
                    continue;
                }
                // Closed workers without a dispatch wait quietly for the next spawn (#14).
                RingTarget::Ready(None) if listed_terminals.is_some()
                    && active_dispatch_for_seat(&proj, &seat.seat_id).is_none() =>
                {
                    backoff.clear(&key);
                    continue;
                }
                RingTarget::Ready(record) => record,
                RingTarget::WorkerExited => {
                    if backoff.escalate_once(&key)
                        && let Some(dispatch_id) = active_dispatch_for_seat(&proj, &seat.seat_id)
                    {
                        let _ = store.apply(
                            &actor,
                            RequestEnvelope::new(Op::DaemonEscalate {
                                seat: seat.name.clone(),
                                dispatch_id: Some(dispatch_id),
                                stop_reason: "exited".to_owned(),
                                detail: format!(
                                    "agent `{}` exited back to shell in terminal `{target_address}`",
                                    seat.agent
                                ),
                            })
                            .with_team(&team_id),
                        );
                    }
                    continue;
                }
            };

            let state = record.and_then(|r| r.status.as_ref()).map(|st| st.state);
            if matches!(state, Some(StatusState::Working | StatusState::Idle | StatusState::Done)) {
                backoff.mark_ready(&target_address);
            }
            let only_if = match ring_condition(state) {
                Ring::Wait => {
                    if seat.role == SeatRole::Supervisor {
                        backoff.keepalive.record_activity(&team_id, &seat.seat_id, tick_now);
                    }
                    backoff.stall.check_working(
                        store,
                        seat,
                        active_dispatch_for_seat(&proj, &seat.seat_id),
                        undelivered.len(),
                        tick_now,
                        || crate::stall::hash_screen(core, &target_address),
                    );
                    continue;
                }
                Ring::IfIdle => {
                    backoff.stall.clear(&key);
                    Some("idle")
                }
                Ring::Now => {
                    backoff.stall.clear(&key);
                    None
                }
            };
            let send_res = core.send(&SendText {
                force: false,
                only_if,
                terminal: &target_address,
                text: &doorbell_line,
            });

            // Only real deliveries and one-time escalations reach the store (and its audit log).
            // A refused ring retries on the next tick and escalates once after ESCALATE_AFTER.
            match send_res {
                Ok(sent) if sent.started != Some(false) => {
                    let outcome = if sent.started == Some(true) {
                        DoorbellOutcome::Confirmed
                    } else {
                        DoorbellOutcome::Unconfirmed
                    };
                    if !record_doorbell(store, &actor, seat, max_seq, outcome) {
                        continue;
                    }
                    backoff.clear(&key);
                    backoff.mark_ready(&target_address);
                    if seat.role == SeatRole::Supervisor {
                        backoff.keepalive.record_activity(&team_id, &seat.seat_id, tick_now);
                    }
                    deliveries += 1;
                }
                Err(HcError::Refused {
                    kind: Some(ref kind),
                    ref message,
                    ..
                }) if kind == BLOCKED => {
                    // Supervisor dialogs are for the human operator; never self-escalate.
                    // Check startup grace before consuming the one-shot escalation bit,
                    // and escalate via DaemonEscalate alone so one block writes one inbox item.
                    if seat.role != SeatRole::Supervisor {
                        let base =
                            format!("terminal `{target_address}` is blocked on a dialog: {message}");
                        let excerpt = crate::safe_profile::read_screen_excerpt(core, &target_address);
                        let detail =
                            crate::safe_profile::format_blocked_detail(&base, excerpt.as_deref());
                        if backoff.block_grace_elapsed(&target_address, detail.clone(), Instant::now())
                            && backoff.escalate_once(&key)
                        {
                            let _ = store.apply(
                                &actor,
                                RequestEnvelope::new(Op::DaemonEscalate {
                                    seat: seat.name.clone(),
                                    dispatch_id: active_dispatch_for_seat(&proj, &seat.seat_id),
                                    stop_reason: "blocked".to_owned(),
                                    detail,
                                })
                                .with_team(&team_id),
                            );
                        }
                    }
                }
                Err(HcError::Refused { kind: Some(ref kind), .. })
                    if seat.role == SeatRole::Supervisor && kind == "not_found" =>
                {
                    report_stale_target(store, &actor, &proj, seat, max_seq);
                }
                refused => {
                    let outcome = match refused {
                        Err(HcError::Refused { kind: Some(ref kind), .. }) if kind == STATUS_MISMATCH => {
                            DoorbellOutcome::StatusMismatch
                        }
                        Ok(_) => DoorbellOutcome::StatusMismatch,
                        Err(_) => DoorbellOutcome::Unreachable,
                    };
                    if seat.role != SeatRole::Supervisor
                        && backoff.stalled(&key)
                        && backoff.escalate_once(&key)
                    {
                        // Recording a failed outcome writes one escalation to the supervisor.
                        record_doorbell(store, &actor, seat, max_seq, outcome);
                    }
                }
            }
        }
    }

    Ok(deliveries)
}

pub fn run_foreground(once: bool) -> Result<()> {
    let state_dir = resolve_state_dir();
    fs::create_dir_all(&state_dir)
        .map_err(|e| Error::message(format!("failed to create `{}`: {e}", state_dir.display())))?;
    // One daemon per store: two concurrent `spawn`s can both start one.
    if let Some(pid) = status(&state_dir).pid.filter(|&pid| pid != std::process::id()) {
        if once {
            return Err(Error::message(format!(
                "orcherd daemon already running (pid {pid}); stop it before `daemon run --once`"
            )));
        }
        return Ok(());
    }
    let lock_path = lock_file_path(&state_dir);
    let _ = fs::write(&lock_path, format!("{}\n", std::process::id()));

    let db_path = resolve_db_path(&state_dir);
    let mut store = Store::open(&db_path)
        .map_err(|e| Error::message(format!("failed to open `{}`: {e}", db_path.display())))?;

    let mut link = crate::core_link::CoreLink::default();
    let _ = link.ensure_live(Instant::now());

    if once {
        let _ = tick_once(&mut store, link.core(), &mut RingBackoff::default())?;
        return Ok(());
    }

    #[cfg(unix)]
    let mut listeners = bind_remote_listeners(&state_dir);
    let mut last_data_version = -1i64;
    let mut last_tick = Instant::now() - Duration::from_secs(10);
    let mut backoff = RingBackoff::default();
    let mut tunnels = crate::tunnel_watch::TunnelWatch::default();
    let mut binary = crate::self_update::BinaryWatch::start();

    loop {
        if let Some(new_binary) = binary.as_mut().and_then(crate::self_update::BinaryWatch::replaced) {
            // Keeps the pid, so `daemon.lock` stays valid; the new code rebinds the sockets.
            let err = crate::self_update::reexec(&new_binary);
            eprintln!("orcherd daemon: couldn't re-exec `{}`: {err}", new_binary.display());
            binary = None;
        }
        #[cfg(unix)]
        poll_remote_listeners(&mut store, &state_dir, &mut listeners);

        let mut woke_by_event = link.ensure_live(Instant::now());
        let mut pending_notices = Vec::new();
        if let Some(sub) = link.subscription_mut() {
            match sub.next(Duration::from_millis(20)) {
                Ok(notices) => pending_notices = notices,
                Err(HcError::Lost) => link.disconnect(),
                Err(_) => {}
            }
        }
        for notice in pending_notices {
            if matches!(
                notice,
                Notice::Event(ref ev)
                    if matches!(
                        ev.change,
                        TerminalChange::Status {
                            status: Some(ref s),
                            ..
                        } if matches!(s.state, StatusState::Idle | StatusState::Done)
                    )
            ) {
                woke_by_event = true;
            }
            handle_core_notice_with_core(&mut store, &mut backoff, link.core(), notice, Instant::now());
        }
        if backoff.flush_pending_blocks(&mut store, Instant::now()) > 0 {
            woke_by_event = true;
        }
        if tunnels.tick(&mut store, &state_dir) > 0 {
            woke_by_event = true;
        }

        let current_dv = store.data_version().unwrap_or(last_data_version);
        if woke_by_event
            || current_dv != last_data_version
            || last_tick.elapsed() >= Duration::from_secs(2)
        {
            let _ = tick_once(&mut store, link.core(), &mut backoff);
            if link.core().is_some_and(Core::is_lost) {
                link.disconnect();
            }
            last_data_version = store.data_version().unwrap_or(current_dv);
            last_tick = Instant::now();
        }

        std::thread::sleep(Duration::from_millis(80));
    }
}

pub(crate) fn list_all_team_ids(store: &Store) -> Result<Vec<String>> {
    let mut stmt = store
        .connection()
        .prepare("SELECT team_id FROM teams ORDER BY created_at ASC")
        .map_err(|e| Error::message(format!("failed preparing teams query: {e}")))?;
    let rows = stmt
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(|e| Error::message(format!("failed querying teams: {e}")))?;
    let mut ids = Vec::new();
    for id in rows.flatten() {
        ids.push(id);
    }
    Ok(ids)
}
