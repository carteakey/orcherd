//! Supervisor prompt-cache keepalive pings while team work is in flight (#15).
//!
//! When a supervisor seat sits idle waiting for long-running worker/reviewer
//! tasks, its prompt cache can expire before the next doorbell arrives. When
//! configured via `.orcherd.toml`, `KeepaliveWatch` sends a minimal idle-gated
//! nudge after `N` minutes of silence — strictly while the team has active
//! dispatches, in-progress/review tasks, or pending gates.

use crate::{
    daemon::{Ring, ring_condition},
    daemon_events::seat_agent_in_front,
    worktree::ProjectConfigFile,
};
use chrono::{DateTime, Utc};
use orcherd_core::{Address, Seat, SeatRole, TaskStatus, TeamProjection};
use orcherd_hc::{
    Core,
    wire::{SendText, Sent, StatusState, Terminal},
};
use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};

/// Per-supervisor silence tracker kept in memory by `orcherd daemon`.
#[derive(Debug, Default)]
pub struct KeepaliveWatch {
    last_activity: BTreeMap<(String, String), Instant>,
}

impl KeepaliveWatch {
    /// Marks a supervisor seat as recently active (turn ended, working observed,
    /// doorbell delivered, or keepalive sent), resetting its silence timer.
    pub fn record_activity(&mut self, team_id: &str, seat_id: &str, now: Instant) {
        self.last_activity
            .insert((team_id.to_owned(), seat_id.to_owned()), now);
    }

    /// Clears tracked silence for a seat (e.g. team idle, frozen, or seat stopped)
    /// so the next active period waits a full interval before pinging.
    pub fn clear(&mut self, team_id: &str, seat_id: &str) {
        self.last_activity
            .remove(&(team_id.to_owned(), seat_id.to_owned()));
    }

    /// Evaluates keepalive guards for `supervisor` and sends a minimal nudge via `core`
    /// when enabled, work is in flight, and the seat has been silent for at least `interval`.
    #[allow(clippy::too_many_arguments)]
    pub fn maybe_ping(
        &mut self,
        proj: &TeamProjection,
        supervisor: &Seat,
        interval: Option<Duration>,
        has_undelivered_inbox: bool,
        listed_terminals: Option<&[Terminal]>,
        project_cfg: Option<&ProjectConfigFile>,
        core: &Core,
        now: Instant,
    ) -> bool {
        self.maybe_ping_with(
            proj,
            supervisor,
            interval,
            has_undelivered_inbox,
            listed_terminals,
            project_cfg,
            now,
            Utc::now(),
            |send| core.send(send),
        )
    }

    /// Dependency-injected implementation of [`Self::maybe_ping`] for deterministic tests.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn maybe_ping_with<S>(
        &mut self,
        proj: &TeamProjection,
        supervisor: &Seat,
        interval: Option<Duration>,
        has_undelivered_inbox: bool,
        listed_terminals: Option<&[Terminal]>,
        project_cfg: Option<&ProjectConfigFile>,
        now: Instant,
        now_utc: DateTime<Utc>,
        send_text: S,
    ) -> bool
    where
        S: FnOnce(&SendText<'_>) -> orcherd_hc::Result<Sent>,
    {
        if supervisor.role != SeatRole::Supervisor {
            return false;
        }
        let key = (proj.team.team_id.clone(), supervisor.seat_id.clone());

        let Some(interval) = interval.filter(|d| !d.is_zero()) else {
            self.last_activity.remove(&key);
            return false;
        };

        // Respect freeze, seat pause, and stopped seats (`Address::None`).
        if proj.team.paused_at.is_some() || supervisor.paused_at.is_some() {
            self.last_activity.remove(&key);
            return false;
        }
        let Address::Core {
            ref machine,
            ref terminal,
        } = supervisor.address
        else {
            self.last_activity.remove(&key);
            return false;
        };

        // Active-only guard: stay silent when nothing is in flight.
        let Some(summary) = active_work_summary(proj, now_utc) else {
            self.last_activity.remove(&key);
            return false;
        };

        // Regular doorbells take precedence over keepalive nudges.
        if has_undelivered_inbox {
            return false;
        }

        let target_address = match machine {
            Some(m) if !terminal.contains('/') => format!("{m}/{terminal}"),
            _ => terminal.clone(),
        };
        let record = listed_terminals.and_then(|terms| {
            terms
                .iter()
                .find(|r| r.address == target_address || r.address == *terminal)
        });
        if listed_terminals.is_some() && record.is_none() {
            self.last_activity.remove(&key);
            return false;
        }
        if let Some(rec) = record
            && rec.foreground.is_some()
            && !seat_agent_in_front(rec, supervisor, project_cfg)
        {
            return false;
        }

        let state = record.and_then(|r| r.status.as_ref()).map(|st| st.state);
        if state == Some(StatusState::Blocked) {
            return false;
        }
        let only_if = match ring_condition(state) {
            Ring::Wait => {
                // Supervisor is mid-turn right now: its cache is hot.
                self.last_activity.insert(key, now);
                return false;
            }
            Ring::IfIdle => Some("idle"),
            Ring::Now => None,
        };

        let last = *self.last_activity.entry(key.clone()).or_insert(now);
        if now.saturating_duration_since(last) < interval {
            return false;
        }

        let line = format_keepalive(&summary);
        let Ok(sent) = send_text(&SendText {
            force: false,
            only_if,
            terminal: &target_address,
            text: &line,
        }) else {
            return false;
        };
        if sent.started == Some(false) {
            return false;
        }
        self.last_activity.insert(key, now);
        true
    }
}

/// Formats the single-line keepalive nudge sent to an idle supervisor.
pub fn format_keepalive(summary: &str) -> String {
    format!(
        "[Orcherd] keepalive: {summary}. Run orcherd status if needed; otherwise acknowledge briefly."
    )
}

/// Summarizes in-flight work for a team, or returns `None` when the team is idle
/// (no active dispatches, no in-progress/review tasks, and no pending gates).
pub(crate) fn active_work_summary(
    proj: &TeamProjection,
    now_utc: DateTime<Utc>,
) -> Option<String> {
    let active_dispatches = proj.active_dispatches.len();
    let in_flight_tasks: Vec<_> = proj
        .tasks
        .iter()
        .filter(|t| matches!(t.status, TaskStatus::InProgress | TaskStatus::Review))
        .collect();
    let pending_gates = proj.pending_gates.len();

    if active_dispatches == 0 && in_flight_tasks.is_empty() && pending_gates == 0 {
        return None;
    }

    let mut parts = Vec::new();
    if active_dispatches > 0 {
        let oldest = oldest_age_minutes(
            proj.active_dispatches
                .iter()
                .map(|d| d.created_at.as_str()),
            now_utc,
        );
        match oldest {
            Some(mins) => parts.push(format!(
                "{active_dispatches} active dispatch(es) in flight (oldest {mins}m)"
            )),
            None => parts.push(format!("{active_dispatches} active dispatch(es) in flight")),
        }
    } else if !in_flight_tasks.is_empty() {
        let oldest = oldest_age_minutes(
            in_flight_tasks.iter().map(|t| t.updated_at.as_str()),
            now_utc,
        );
        match oldest {
            Some(mins) => parts.push(format!(
                "{} in-progress task(s) (oldest {mins}m)",
                in_flight_tasks.len()
            )),
            None => parts.push(format!("{} in-progress task(s)", in_flight_tasks.len())),
        }
    }
    if pending_gates > 0 {
        parts.push(format!("{pending_gates} pending gate(s)"));
    }
    Some(parts.join(", "))
}

fn oldest_age_minutes<'a>(
    timestamps: impl Iterator<Item = &'a str>,
    now_utc: DateTime<Utc>,
) -> Option<i64> {
    timestamps
        .filter_map(|raw| DateTime::parse_from_rfc3339(raw).ok())
        .map(|ts| {
            now_utc
                .signed_duration_since(ts.with_timezone(&Utc))
                .num_minutes()
                .max(0)
        })
        .max()
}

#[cfg(test)]
mod tests {
    use super::{KeepaliveWatch, active_work_summary, format_keepalive};
    use crate::worktree::load_project_config;
    use chrono::Utc;
    use orcherd_core::{
        Actor, Address, Op, ReceiptData, RequestEnvelope, Seat, SeatRole, Store, TaskStatus,
        TeamProjection, TemplateKind,
    };
    use orcherd_hc::wire::{Foreground, Sent, Status, StatusState, Terminal, TerminalState};
    use std::{
        collections::BTreeMap,
        fs,
        time::{Duration, Instant},
    };
    use tempfile::TempDir;

    fn make_terminal(address: &str, fg_name: &str, state: StatusState) -> Terminal {
        Terminal {
            address: address.to_owned(),
            argv: Vec::new(),
            cols: 120,
            cwd: "/tmp/crew".to_owned(),
            exit_code: None,
            foreground: Some(Foreground {
                argv: vec![fg_name.to_owned()],
                cwd: "/tmp/crew".to_owned(),
                name: fg_name.to_owned(),
                pid: 42,
            }),
            keep: true,
            labels: BTreeMap::new(),
            name: None,
            parent: None,
            pid: Some(42),
            reason: None,
            rows: 40,
            state: TerminalState::Live,
            status: Some(Status {
                app: fg_name.to_owned(),
                kind: None,
                msg: String::new(),
                progress: None,
                state,
                title: String::new(),
            }),
            title: None,
            turn: None,
        }
    }

    fn setup_team_with_supervisor() -> (Store, String) {
        let mut store = Store::open_in_memory().unwrap();
        let human = Actor::Human { terminal: None };
        let team_id = store
            .apply(
                &human,
                RequestEnvelope::new(Op::Init {
                    name: "crew".to_owned(),
                    template: Some(TemplateKind::Small),
                    goal: Some("Keepalive test".to_owned()),
                    workspace_root: "/tmp/crew".to_owned(),
                    bootstrap_symlinks: Vec::new(),
                    bootstrap_copies: Vec::new(),
                }),
            )
            .unwrap()
            .team_id;
        store
            .apply(
                &human,
                RequestEnvelope::new(Op::SeatRebind {
                    agent: None,
                    seat: "super".to_owned(),
                    address: Address::Core {
                        machine: None,
                        terminal: "t0".to_owned(),
                    },
                })
                .with_team(&team_id),
            )
            .unwrap();
        (store, team_id)
    }

    fn spawn_worker(store: &mut Store, team_id: &str) {
        let human = Actor::Human { terminal: None };
        let ReceiptData::SpawnPrepared { .. } = store
            .apply(
                &human,
                RequestEnvelope::new(Op::SpawnPrepare {
                    seat: "w1".to_owned(),
                    role: Some(SeatRole::Worker),
                    agent: Some("antigravity".to_owned()),
                    model: None,
                    account: None,
                    effort: None,
                    worktree_path: None,
                    branch: None,
                    machine: None,
                    task_id: None,
                    spec: Some("Long render".to_owned()),
                    title: Some("Long render".to_owned()),
                    keep_open: Some(true),
                    resume_session: None,
                    retry_of: None,
                })
                .with_team(team_id),
            )
            .unwrap()
            .data
        else {
            panic!("expected SpawnPrepared");
        };
    }

    fn supervisor(proj: &TeamProjection) -> &Seat {
        proj.seats
            .iter()
            .find(|s| s.role == SeatRole::Supervisor)
            .unwrap()
    }

    #[test]
    fn silent_when_idle_and_pings_after_threshold_when_active() {
        let (mut store, team_id) = setup_team_with_supervisor();
        let mut watch = KeepaliveWatch::default();
        let interval = Some(Duration::from_secs(12 * 60));
        let terms = [make_terminal("t0", "claude", StatusState::Idle)];
        let t0 = Instant::now();
        let now_utc = Utc::now();

        // 1. Active-only guard: zero active dispatches/tasks/gates stays completely silent.
        let idle_proj = store.team_projection(&team_id).unwrap();
        assert!(active_work_summary(&idle_proj, now_utc).is_none());
        let mut sent = Vec::new();
        assert!(!watch.maybe_ping_with(
            &idle_proj,
            supervisor(&idle_proj),
            interval,
            false,
            Some(&terms),
            None,
            t0,
            now_utc,
            |s| {
                sent.push(s.text.to_owned());
                Ok(Sent { started: Some(true), status: None, turn: 1 })
            },
        ));
        assert!(!watch.maybe_ping_with(
            &idle_proj,
            supervisor(&idle_proj),
            interval,
            false,
            Some(&terms),
            None,
            t0 + Duration::from_secs(30 * 60),
            now_utc,
            |s| {
                sent.push(s.text.to_owned());
                Ok(Sent { started: Some(true), status: None, turn: 1 })
            },
        ));
        assert!(sent.is_empty());

        // 2. Start a worker dispatch: first tick seeds the clock, below threshold stays silent.
        spawn_worker(&mut store, &team_id);
        let active_proj = store.team_projection(&team_id).unwrap();
        let t1 = t0 + Duration::from_secs(30 * 60);
        assert!(!watch.maybe_ping_with(
            &active_proj,
            supervisor(&active_proj),
            interval,
            false,
            Some(&terms),
            None,
            t1,
            now_utc,
            |_| panic!("should not ping on initial active tick"),
        ));
        assert!(!watch.maybe_ping_with(
            &active_proj,
            supervisor(&active_proj),
            interval,
            false,
            Some(&terms),
            None,
            t1 + Duration::from_secs(11 * 60),
            now_utc,
            |_| panic!("should not ping before threshold"),
        ));

        // 3. Past threshold: sends exactly one idle-gated keepalive nudge.
        let t2 = t1 + Duration::from_secs(12 * 60);
        let mut captured_only_if = None;
        let pinged = watch.maybe_ping_with(
            &active_proj,
            supervisor(&active_proj),
            interval,
            false,
            Some(&terms),
            None,
            t2,
            now_utc,
            |s| {
                captured_only_if = s.only_if.map(str::to_owned);
                sent.push(s.text.to_owned());
                Ok(Sent { started: Some(true), status: None, turn: 2 })
            },
        );
        assert!(pinged);
        assert_eq!(captured_only_if.as_deref(), Some("idle"));
        assert_eq!(sent.len(), 1);
        assert!(sent[0].starts_with("[Orcherd] keepalive: 1 active dispatch(es) in flight"));

        // 4. Immediately after ping, timer is reset so it does not repeat until another 12m.
        assert!(!watch.maybe_ping_with(
            &active_proj,
            supervisor(&active_proj),
            interval,
            false,
            Some(&terms),
            None,
            t2 + Duration::from_secs(60),
            now_utc,
            |_| panic!("should not ping again before next interval"),
        ));
    }

    #[test]
    fn respects_freeze_stopped_busy_blocked_and_undelivered_inbox() {
        let (mut store, team_id) = setup_team_with_supervisor();
        spawn_worker(&mut store, &team_id);
        let human = Actor::Human { terminal: None };
        let mut watch = KeepaliveWatch::default();
        let interval = Some(Duration::from_secs(5 * 60));
        let t0 = Instant::now();
        let t_late = t0 + Duration::from_secs(10 * 60);
        let now_utc = Utc::now();

        let active_proj = store.team_projection(&team_id).unwrap();
        let sup_id = supervisor(&active_proj).seat_id.clone();
        watch.record_activity(&team_id, &sup_id, t0);

        // Undelivered inbox defers to regular doorbell.
        let idle_terms = [make_terminal("t0", "claude", StatusState::Idle)];
        assert!(!watch.maybe_ping_with(
            &active_proj,
            supervisor(&active_proj),
            interval,
            true,
            Some(&idle_terms),
            None,
            t_late,
            now_utc,
            |_| panic!("must not ping when unread inbox exists"),
        ));

        // Blocked dialog is never typed into.
        let blocked_terms = [make_terminal("t0", "claude", StatusState::Blocked)];
        assert!(!watch.maybe_ping_with(
            &active_proj,
            supervisor(&active_proj),
            interval,
            false,
            Some(&blocked_terms),
            None,
            t_late,
            now_utc,
            |_| panic!("must not ping blocked supervisor"),
        ));

        // Working supervisor resets silence timer and does not ping.
        let working_terms = [make_terminal("t0", "claude", StatusState::Working)];
        assert!(!watch.maybe_ping_with(
            &active_proj,
            supervisor(&active_proj),
            interval,
            false,
            Some(&working_terms),
            None,
            t_late,
            now_utc,
            |_| panic!("must not ping working supervisor"),
        ));
        assert!(!watch.maybe_ping_with(
            &active_proj,
            supervisor(&active_proj),
            interval,
            false,
            Some(&idle_terms),
            None,
            t_late + Duration::from_secs(60),
            now_utc,
            |_| panic!("working state should have reset the silence clock"),
        ));

        // Frozen team stays silent.
        watch.record_activity(&team_id, &sup_id, t0);
        store
            .apply(
                &human,
                RequestEnvelope::new(Op::Freeze {
                    reason: "maintenance".to_owned(),
                })
                .with_team(&team_id),
            )
            .unwrap();
        let frozen_proj = store.team_projection(&team_id).unwrap();
        assert!(!watch.maybe_ping_with(
            &frozen_proj,
            supervisor(&frozen_proj),
            interval,
            false,
            Some(&idle_terms),
            None,
            t_late,
            now_utc,
            |_| panic!("must not ping frozen team"),
        ));

        // Unfreeze, then stop supervisor (`Address::None`): stays silent.
        store
            .apply(&human, RequestEnvelope::new(Op::Unfreeze).with_team(&team_id))
            .unwrap();
        store
            .apply(
                &human,
                RequestEnvelope::new(Op::SeatStop {
                    target: "super".to_owned(),
                    reason: Some("off".to_owned()),
                })
                .with_team(&team_id),
            )
            .unwrap();
        let stopped_proj = store.team_projection(&team_id).unwrap();
        watch.record_activity(&team_id, &sup_id, t0);
        assert!(!watch.maybe_ping_with(
            &stopped_proj,
            supervisor(&stopped_proj),
            interval,
            false,
            Some(&idle_terms),
            None,
            t_late,
            now_utc,
            |_| panic!("must not ping stopped supervisor"),
        ));
    }

    #[test]
    fn config_supports_team_default_per_seat_override_and_zero_disable() {
        let tmp = TempDir::new().unwrap();
        fs::write(
            tmp.path().join(".orcherd.toml"),
            r#"
[team]
name = "lvl2"
supervisor_keepalive_minutes = 12

[seats.director]
keepalive_minutes = 4

[seats.quiet]
keepalive_minutes = 0
"#,
        )
        .unwrap();
        let cfg = load_project_config(tmp.path()).unwrap();
        assert_eq!(cfg.keepalive_interval("super"), Some(Duration::from_secs(12 * 60)));
        assert_eq!(cfg.keepalive_interval("director"), Some(Duration::from_secs(4 * 60)));
        assert_eq!(cfg.keepalive_interval("quiet"), None);

        // Verify summary includes pending gate and in-progress task without dispatches.
        let (mut store, team_id) = setup_team_with_supervisor();
        let human = Actor::Human { terminal: None };
        let ReceiptData::Task(task) = store
            .apply(
                &human,
                RequestEnvelope::new(Op::TaskCreate {
                    title: Some("Render".to_owned()),
                    spec: "Spec".to_owned(),
                    priority: orcherd_core::TaskPriority::default(),
                    deps: vec![],
                    assign: Some("w1".to_owned()),
                    reviewer: None,
                    issue_ref: None,
                    parent_id: None,
                    placement: None,
                    budget_minutes: None,
                    budget_tokens: None,
                    gates: vec![],
                })
                .with_team(&team_id),
            )
            .unwrap()
            .data
        else {
            panic!("expected Task");
        };
        store
            .apply(
                &human,
                RequestEnvelope::new(Op::TaskUpdate {
                    task_id: task.task_id,
                    status: Some(TaskStatus::InProgress),
                    priority: None,
                })
                .with_team(&team_id),
            )
            .unwrap();
        let proj = store.team_projection(&team_id).unwrap();
        let summary = active_work_summary(&proj, Utc::now()).unwrap();
        assert!(summary.contains("1 in-progress task(s)"), "{summary}");
        assert!(format_keepalive(&summary).contains("Run orcherd status if needed"));
    }
}
