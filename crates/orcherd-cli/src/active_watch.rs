//! Active-dispatch health watch (#16): nudges non-supervisor seats that go
//! `idle`/`done` mid-task or mid-review without calling `done`/`ask`/`verdict`,
//! and escalates once (`stop_reason: "unreported_idle"`) with a bounded screen
//! excerpt if they still fail to report back. Also routes `working` seats with
//! active dispatches and `unread == 0` into `StallWatch` (`ACTIVE_STALL_AFTER`).

use crate::{
    daemon::{Ring, ring_condition},
    safe_profile::read_screen_excerpt,
    stall::StallWatch,
};
use orcherd_core::{
    Actor, Op, RequestEnvelope, Seat, SeatRole, Store, TaskStatus, TeamProjection,
};
use orcherd_hc::{
    Core,
    wire::{SendText, StatusState, Terminal},
};
use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};

/// Continuous `idle`/`done` grace period before nudging a seat with unreported active work.
pub const IDLE_NUDGE_AFTER: Duration = Duration::from_secs(60);

/// Time after the one-time idle nudge before escalating `unreported_idle` to the supervisor.
pub const IDLE_ESCALATE_AFTER: Duration = Duration::from_secs(180);

/// Unreported active work owned by a non-supervisor seat.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveTarget {
    /// Stable dedup key: dispatch ID for worker dispatches, or `review:<task_id>` for reviewers.
    pub work_key: String,
    pub task_id: String,
    pub dispatch_id: Option<String>,
}

/// Decision produced by [`ActiveWatch::observe_idle`] for one tick.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WatchAction {
    None,
    Nudge(ActiveTarget),
    Escalate(ActiveTarget),
}

#[derive(Debug, Clone)]
struct Entry {
    work_key: String,
    idle_since: Option<Instant>,
    nudged_at: Option<Instant>,
    escalated: bool,
}

/// Per-seat idle-with-active-work state kept inside the daemon alongside `RingBackoff`.
#[derive(Debug, Default)]
pub struct ActiveWatch {
    entries: BTreeMap<(String, String), Entry>,
}

impl ActiveWatch {
    pub fn clear(&mut self, key: &(String, String)) {
        self.entries.remove(key);
    }

    /// Pure state transition for deterministic testing and daemon ticks.
    pub fn observe_state(
        &mut self,
        key: &(String, String),
        target: Option<ActiveTarget>,
        state: Option<StatusState>,
        now: Instant,
    ) -> WatchAction {
        let Some(target) = target else {
            self.entries.remove(key);
            return WatchAction::None;
        };

        let reset = self
            .entries
            .get(key)
            .is_none_or(|e| e.work_key != target.work_key);
        if reset {
            self.entries.insert(
                key.clone(),
                Entry {
                    work_key: target.work_key.clone(),
                    idle_since: None,
                    nudged_at: None,
                    escalated: false,
                },
            );
        }

        let Some(entry) = self.entries.get_mut(key) else {
            return WatchAction::None;
        };
        if entry.escalated {
            return WatchAction::None;
        }

        match state {
            Some(StatusState::Idle | StatusState::Done) => {
                if let Some(nudged_at) = entry.nudged_at {
                    if now.saturating_duration_since(nudged_at) >= IDLE_ESCALATE_AFTER {
                        return WatchAction::Escalate(target);
                    }
                    return WatchAction::None;
                }
                let since = *entry.idle_since.get_or_insert(now);
                if now.saturating_duration_since(since) >= IDLE_NUDGE_AFTER {
                    WatchAction::Nudge(target)
                } else {
                    WatchAction::None
                }
            }
            Some(StatusState::Working) => {
                // Returning to `working` before a nudge cancels the grace timer;
                // after a nudge, keep `nudged_at` so returning to idle still escalates.
                if entry.nudged_at.is_none() {
                    entry.idle_since = None;
                }
                WatchAction::None
            }
            _ => WatchAction::None,
        }
    }

    pub fn mark_nudged(&mut self, key: &(String, String), now: Instant) {
        if let Some(entry) = self.entries.get_mut(key) {
            entry.nudged_at = Some(now);
            entry.idle_since = Some(now);
        }
    }

    pub fn mark_escalated(&mut self, key: &(String, String)) {
        if let Some(entry) = self.entries.get_mut(key) {
            entry.escalated = true;
        }
    }

    /// Evaluates one seat whose inbox has no undelivered items.
    ///
    /// Handles both Case A (silent `idle`/`done` nudge → `unreported_idle` escalation)
    /// and Case B (active-dispatch `working` screen-hash stall watch when `unread == 0`).
    #[allow(clippy::too_many_arguments)]
    pub fn tick_seat(
        &mut self,
        stall: &mut StallWatch,
        store: &mut Store,
        core: &Core,
        proj: &TeamProjection,
        seat: &Seat,
        target_address: &str,
        record: Option<&Terminal>,
        now: Instant,
    ) {
        let key = (proj.team.team_id.clone(), seat.seat_id.clone());
        let unread = proj.unread_counts.get(&seat.name).copied().unwrap_or(0);
        let target = if unread == 0 {
            active_work_target(proj, seat)
        } else {
            None
        };

        let Some(target) = target else {
            self.clear(&key);
            stall.clear(&key);
            return;
        };

        let Some(record) = record else {
            self.clear(&key);
            stall.clear(&key);
            return;
        };
        if record.foreground.is_some() && !orcherd_hc::reply::agent_in_front(record, &seat.agent) {
            self.clear(&key);
            stall.clear(&key);
            return;
        }

        let state = record.status.as_ref().map(|st| st.state);
        if state == Some(StatusState::Working) {
            self.observe_state(&key, Some(target.clone()), state, now);
            stall.check_active_working(
                store,
                seat,
                target.dispatch_id.clone(),
                &target.task_id,
                now,
                || crate::stall::hash_screen(core, target_address),
            );
            return;
        }

        stall.clear(&key);
        match self.observe_state(&key, Some(target), state, now) {
            WatchAction::None => {}
            WatchAction::Nudge(t) => {
                let only_if = match ring_condition(state) {
                    Ring::IfIdle => Some("idle"),
                    Ring::Now => None,
                    Ring::Wait => return,
                };
                let line = format_idle_nudge(&t);
                let sent = core.send(&SendText {
                    force: false,
                    only_if,
                    terminal: target_address,
                    text: &line,
                });
                if matches!(sent, Ok(ref s) if s.started != Some(false)) {
                    self.mark_nudged(&key, now);
                }
            }
            WatchAction::Escalate(t) => {
                let excerpt = read_screen_excerpt(core, target_address);
                let detail = format_unreported_idle_escalation_detail(
                    seat,
                    &t,
                    target_address,
                    excerpt.as_deref(),
                );
                let actor = Actor::Human {
                    terminal: Some("orcherd-daemon".to_owned()),
                };
                let _ = store.apply(
                    &actor,
                    RequestEnvelope::new(Op::DaemonEscalate {
                        seat: seat.name.clone(),
                        dispatch_id: Some(t.dispatch_id.unwrap_or(t.task_id)),
                        stop_reason: "unreported_idle".to_owned(),
                        detail,
                    })
                    .with_team(&proj.team.team_id),
                );
                self.mark_escalated(&key);
            }
        }
    }
}

/// Returns active unreported work for `seat`, or `None` for supervisors, paused
/// seats, frozen teams, or tasks waiting on an open gate / blocked status.
pub fn active_work_target(proj: &TeamProjection, seat: &Seat) -> Option<ActiveTarget> {
    if proj.team.paused_at.is_some()
        || seat.paused_at.is_some()
        || seat.role == SeatRole::Supervisor
    {
        return None;
    }

    let has_open_gate_for = |task_id: &str| {
        proj.pending_gates.iter().any(|g| {
            g.asked_by_seat == seat.name || g.task_id.as_deref() == Some(task_id)
        })
    };

    if let Some(disp) = proj
        .active_dispatches
        .iter()
        .rev()
        .find(|d| d.seat_id == seat.seat_id && d.state.is_active())
    {
        let blocked = proj
            .tasks
            .iter()
            .find(|t| t.task_id == disp.task_id)
            .is_some_and(|t| t.status == TaskStatus::Blocked);
        if blocked || has_open_gate_for(&disp.task_id) {
            return None;
        }
        return Some(ActiveTarget {
            work_key: disp.dispatch_id.clone(),
            task_id: disp.task_id.clone(),
            dispatch_id: Some(disp.dispatch_id.clone()),
        });
    }

    if let Some(task) = proj.tasks.iter().find(|t| {
        t.status == TaskStatus::Review
            && t.reviewer_seat.as_deref() == Some(seat.name.as_str())
    }) {
        if has_open_gate_for(&task.task_id) {
            return None;
        }
        return Some(ActiveTarget {
            work_key: format!("review:{}", task.task_id),
            task_id: task.task_id.clone(),
            dispatch_id: None,
        });
    }

    None
}

pub fn format_idle_nudge(target: &ActiveTarget) -> String {
    match &target.dispatch_id {
        Some(disp) => format!(
            "[Orcherd] You went idle with active task {} (dispatch {disp}). Report back using orcherd done, orcherd ask, or orcherd verdict.",
            target.task_id
        ),
        None => format!(
            "[Orcherd] You went idle with pending review on task {}. Report back using orcherd verdict or orcherd ask.",
            target.task_id
        ),
    }
}

fn format_unreported_idle_detail(seat: &Seat, target: &ActiveTarget) -> String {
    match &target.dispatch_id {
        Some(disp) => format!(
            "seat `{}` went idle on active task `{}` (dispatch `{disp}`) and did not report back within {}s of being nudged; inspect with `orcherd seat read {}`",
            seat.name,
            target.task_id,
            IDLE_ESCALATE_AFTER.as_secs(),
            seat.name,
        ),
        None => format!(
            "reviewer seat `{}` went idle with task `{}` waiting in review and did not call `orcherd verdict` within {}s of being nudged; inspect with `orcherd seat read {}`",
            seat.name,
            target.task_id,
            IDLE_ESCALATE_AFTER.as_secs(),
            seat.name,
        ),
    }
}

pub(crate) fn format_unreported_idle_escalation_detail(
    seat: &Seat,
    target: &ActiveTarget,
    target_address: &str,
    excerpt: Option<&str>,
) -> String {
    let mut detail = format_unreported_idle_detail(seat, target);
    if let Some(screen) = excerpt.map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(note) = crate::safe_profile::auth_refresh_note(target_address, Some(screen)) {
            detail.push_str("\n\n");
            detail.push_str(&note);
        }
        detail.push_str("\n\nRecent terminal output:\n");
        detail.push_str(screen);
    }
    detail
}

#[cfg(test)]
mod tests {
    use super::{
        ActiveTarget, ActiveWatch, IDLE_ESCALATE_AFTER, IDLE_NUDGE_AFTER, WatchAction,
        active_work_target, format_idle_nudge,
    };
    use orcherd_core::{
        Actor, Address, DoneOutcome, InboxKind, Op, ReceiptData, RequestEnvelope, SeatRole, Store,
        TemplateKind,
    };
    use orcherd_hc::wire::StatusState;
    use std::time::{Duration, Instant};

    #[test]
    fn idle_worker_nudges_after_grace_and_escalates_once_after_followup() {
        let mut watch = ActiveWatch::default();
        let key = ("team".to_owned(), "seat".to_owned());
        let target = ActiveTarget {
            work_key: "disp-1".to_owned(),
            task_id: "task-1".to_owned(),
            dispatch_id: Some("disp-1".to_owned()),
        };
        let t0 = Instant::now();

        assert_eq!(
            watch.observe_state(&key, Some(target.clone()), Some(StatusState::Idle), t0),
            WatchAction::None
        );
        // Resuming `working` before grace resets the idle clock.
        assert_eq!(
            watch.observe_state(
                &key,
                Some(target.clone()),
                Some(StatusState::Working),
                t0 + IDLE_NUDGE_AFTER - Duration::from_secs(5),
            ),
            WatchAction::None
        );
        let t1 = t0 + IDLE_NUDGE_AFTER;
        assert_eq!(
            watch.observe_state(&key, Some(target.clone()), Some(StatusState::Done), t1),
            WatchAction::None
        );
        assert_eq!(
            watch.observe_state(
                &key,
                Some(target.clone()),
                Some(StatusState::Done),
                t1 + IDLE_NUDGE_AFTER,
            ),
            WatchAction::Nudge(target.clone())
        );
        let t_nudge = t1 + IDLE_NUDGE_AFTER;
        watch.mark_nudged(&key, t_nudge);

        // Even if it briefly flickers working and goes idle again, escalate past IDLE_ESCALATE_AFTER.
        assert_eq!(
            watch.observe_state(
                &key,
                Some(target.clone()),
                Some(StatusState::Working),
                t_nudge + Duration::from_secs(30),
            ),
            WatchAction::None
        );
        assert_eq!(
            watch.observe_state(
                &key,
                Some(target.clone()),
                Some(StatusState::Idle),
                t_nudge + IDLE_ESCALATE_AFTER - Duration::from_secs(1),
            ),
            WatchAction::None
        );
        assert_eq!(
            watch.observe_state(
                &key,
                Some(target.clone()),
                Some(StatusState::Idle),
                t_nudge + IDLE_ESCALATE_AFTER,
            ),
            WatchAction::Escalate(target.clone())
        );
        watch.mark_escalated(&key);
        // Escalates only once for the same work_key.
        assert_eq!(
            watch.observe_state(
                &key,
                Some(target),
                Some(StatusState::Idle),
                t_nudge + IDLE_ESCALATE_AFTER + Duration::from_secs(600),
            ),
            WatchAction::None
        );
    }

    #[test]
    fn active_work_target_tracks_worker_and_reviewer_and_skips_blocked_or_frozen() {
        let mut store = Store::open_in_memory().unwrap();
        let human = Actor::Human { terminal: None };
        let team_id = store
            .apply(
                &human,
                RequestEnvelope::new(Op::Init {
                    name: "crew".to_owned(),
                    template: Some(TemplateKind::ReviewCrew),
                    goal: None,
                    workspace_root: "/tmp/crew".to_owned(),
                    bootstrap_symlinks: vec![],
                    bootstrap_copies: vec![],
                }),
            )
            .unwrap()
            .team_id;

        let ReceiptData::SpawnPrepared {
            seat,
            task: Some(task),
            dispatch: Some(disp),
            ..
        } = store
            .apply(
                &human,
                RequestEnvelope::new(Op::SpawnPrepare {
                    seat: "worker1".to_owned(),
                    role: Some(SeatRole::Worker),
                    agent: Some("antigravity".to_owned()),
                    model: None,
                    account: None,
                    effort: None,
                    worktree_path: None,
                    branch: None,
                    machine: None,
                    task_id: None,
                    spec: Some("Build feature".to_owned()),
                    title: Some("Build feature".to_owned()),
                    keep_open: Some(true),
                    resume_session: None,
                    retry_of: None,
                })
                .with_team(&team_id),
            )
            .unwrap()
            .data
        else {
            panic!("expected SpawnPrepared");
        };
        store
            .apply(
                &human,
                RequestEnvelope::new(Op::SpawnBindAddress {
                    seat: "worker1".to_owned(),
                    dispatch_id: Some(disp.dispatch_id.clone()),
                    address: Address::Core {
                        machine: None,
                        terminal: "t1".to_owned(),
                    },
                    worktree_path: None,
                    branch: None,
                    resume_session: None,
                })
                .with_team(&team_id),
            )
            .unwrap();

        let proj = store.team_projection(&team_id).unwrap();
        let target = active_work_target(&proj, &seat).expect("active dispatch target");
        assert_eq!(target.task_id, task.task_id);
        assert_eq!(target.dispatch_id.as_deref(), Some(disp.dispatch_id.as_str()));
        assert!(format_idle_nudge(&target).contains("orcherd done"));

        // Asking a gate blocks the task: active_work_target returns None.
        let worker = Actor::Seat {
            team_id: Some(team_id.clone()),
            seat_name: "worker1".to_owned(),
            terminal: None,
        };
        let ReceiptData::Gate(gate) = store
            .apply(
                &worker,
                RequestEnvelope::new(Op::Ask {
                    question: "Need decision?".to_owned(),
                    task_id: Some(task.task_id.clone()),
                    body: None,
                })
                .with_team(&team_id),
            )
            .unwrap()
            .data
        else {
            panic!("expected Gate");
        };
        let proj = store.team_projection(&team_id).unwrap();
        assert!(active_work_target(&proj, &seat).is_none());

        // Reply unblocks; hand in; create reviewed task -> reviewer seat becomes active_work_target.
        store
            .apply(
                &human,
                RequestEnvelope::new(Op::Reply {
                    target_id: gate.gate_id,
                    body: "Proceed".to_owned(),
                })
                .with_team(&team_id),
            )
            .unwrap();
        store
            .apply(
                &worker,
                RequestEnvelope::new(Op::InboxRead {
                    peek: false,
                    seat: None,
                    limit: None,
                })
                .with_team(&team_id),
            )
            .unwrap();
        let _ = store
            .apply(
                &worker,
                RequestEnvelope::new(Op::Done {
                    task_id: Some(task.task_id.clone()),
                    result: "Ready".to_owned(),
                    branch: None,
                    commit_sha: None,
                    outcome: DoneOutcome::Succeeded,
                    force: false,
                })
                .with_team(&team_id),
            )
            .unwrap();

        // Create a task assigned to worker1 with reviewer `reviewer` and hand it in to enter `review`.
        let ReceiptData::Task(rev_task) = store
            .apply(
                &human,
                RequestEnvelope::new(Op::TaskCreate {
                    title: Some("Reviewed work".to_owned()),
                    spec: "Build and submit".to_owned(),
                    deps: vec![],
                    reviewer: Some("reviewer".to_owned()),
                    assign: Some("worker1".to_owned()),
                    issue_ref: None,
                    parent_id: None,
                    placement: None,
                    priority: orcherd_core::TaskPriority::default(),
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
                &worker,
                RequestEnvelope::new(Op::InboxRead {
                    peek: false,
                    seat: None,
                    limit: None,
                })
                .with_team(&team_id),
            )
            .unwrap();
        store
            .apply(
                &worker,
                RequestEnvelope::new(Op::Done {
                    task_id: Some(rev_task.task_id.clone()),
                    result: "Submitted for review".to_owned(),
                    branch: None,
                    commit_sha: None,
                    outcome: DoneOutcome::Succeeded,
                    force: false,
                })
                .with_team(&team_id),
            )
            .unwrap();
        let proj = store.team_projection(&team_id).unwrap();
        let reviewer = proj
            .seats
            .iter()
            .find(|s| s.name == "reviewer")
            .unwrap()
            .clone();
        let rev_target = active_work_target(&proj, &reviewer).expect("reviewer target");
        assert_eq!(rev_target.task_id, rev_task.task_id);
        assert!(rev_target.dispatch_id.is_none());
        assert!(format_idle_nudge(&rev_target).contains("orcherd verdict"));

        // Non-destructive unreported_idle escalation with the agy sign-in warning keeps
        // `unreported_idle` and appends an advisory `/logout` note.
        let warning_detail = super::format_unreported_idle_escalation_detail(
            &reviewer,
            &rev_target,
            "t1",
            Some("⚠ Sign-in update needed\n  Run /logout to sign in again."),
        );
        store
            .apply(
                &human,
                RequestEnvelope::new(Op::DaemonEscalate {
                    seat: "reviewer".to_owned(),
                    dispatch_id: Some(rev_task.task_id.clone()),
                    stop_reason: "unreported_idle".to_owned(),
                    detail: warning_detail,
                })
                .with_team(&team_id),
            )
            .unwrap();
        let escalations: Vec<_> = store
            .list_undelivered_inbox(&team_id, "super")
            .unwrap()
            .into_iter()
            .filter(|i| i.kind == InboxKind::Escalation && i.subject.contains("went idle"))
            .collect();
        assert_eq!(escalations.len(), 1);
        assert!(escalations[0].body.contains("/logout"), "{}", escalations[0].body);
        assert!(
            escalations[0].body.contains("do not spawn more seats around it"),
            "{}",
            escalations[0].body
        );
        let proj_after = store.team_projection(&team_id).unwrap();
        let review_task = proj_after
            .tasks
            .iter()
            .find(|t| t.task_id == rev_task.task_id)
            .unwrap();
        assert_eq!(review_task.status, orcherd_core::TaskStatus::Review);
    }
}
