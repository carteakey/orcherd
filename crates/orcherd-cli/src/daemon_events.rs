//! `herdr-core` event notice handling, `doc.set` projection publishing, and
//! terminal-to-seat matching helpers for `orcherd daemon`.

use crate::{
    daemon::{RingBackoff, list_all_team_ids},
    worktree::ProjectConfigFile,
};
use orcherd_core::{
    Actor, Address, DispatchState, Op, RequestEnvelope, Seat, SeatRole, Store, TeamProjection,
};
use orcherd_hc::{
    Core,
    event::{Notice, TerminalChange},
    wire::{StatusState, Terminal},
};
use std::time::Instant;

/// Processes a `herdr-core` event notice and triggers auto-escalations when a
/// managed seat terminal blocks on an auth/permission dialog or exits unexpectedly.
pub fn handle_core_notice_with_core(
    store: &mut Store,
    backoff: &mut RingBackoff,
    core: Option<&Core>,
    notice: Notice,
    now: Instant,
) {
    let Notice::Event(event) = notice else {
        return;
    };
    let Ok(team_ids) = list_all_team_ids(store) else {
        return;
    };
    let actor = Actor::Human {
        terminal: Some("orcherd-daemon".to_owned()),
    };

    for team_id in team_ids {
        let Ok(proj) = store.team_projection(&team_id) else {
            continue;
        };
        for seat in &proj.seats {
            if !seat_matches_terminal(seat, &event.terminal) {
                continue;
            }

            match &event.change {
                TerminalChange::Status {
                    status: Some(status),
                    ..
                } if status.state == StatusState::Blocked => {
                    if seat.role == SeatRole::Supervisor {
                        continue;
                    }
                    let kind = status.kind.as_deref().unwrap_or("dialog");
                    let base = format!("seat `{}` blocked on {kind}: {}", seat.name, status.msg);
                    let excerpt = core.and_then(|c| {
                        crate::safe_profile::read_screen_excerpt(c, &event.terminal)
                    });
                    let detail =
                        crate::safe_profile::format_blocked_detail(&base, excerpt.as_deref());
                    if backoff.block_grace_elapsed(&event.terminal, detail.clone(), now) {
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
                TerminalChange::Status {
                    status: Some(status),
                    ..
                } if matches!(
                    status.state,
                    StatusState::Working | StatusState::Idle | StatusState::Done
                ) =>
                {
                    backoff.mark_ready(&event.terminal);
                    if seat.role == SeatRole::Supervisor {
                        backoff
                            .keepalive
                            .record_activity(&team_id, &seat.seat_id, now);
                    }
                }
                TerminalChange::Status { .. } => {
                    backoff.clear_pending_block(&event.terminal);
                }
                TerminalChange::Finished(ended) | TerminalChange::Lost(ended) => {
                    backoff.clear_pending_block(&event.terminal);
                    if seat.role == SeatRole::Supervisor {
                        backoff.keepalive.clear(&team_id, &seat.seat_id);
                    }
                    if let Some(dispatch_id) = active_dispatch_for_seat(&proj, &seat.seat_id) {
                        let stop_reason = if matches!(event.change, TerminalChange::Lost(_)) {
                            "lost"
                        } else {
                            "exited"
                        };
                        let _ = store.apply(
                            &actor,
                            RequestEnvelope::new(Op::DaemonEscalate {
                                seat: seat.name.clone(),
                                dispatch_id: Some(dispatch_id),
                                stop_reason: stop_reason.to_owned(),
                                detail: format!(
                                    "terminal `{}` {} (exit_code: {:?}, reason: {:?})",
                                    event.terminal, stop_reason, ended.exit_code, ended.reason
                                ),
                            })
                            .with_team(&team_id),
                        );
                    }
                }
                _ => {}
            }
        }
    }
}

/// Processes a `herdr-core` event notice without screen preview (used in unit tests).
pub fn handle_core_notice(
    store: &mut Store,
    backoff: &mut RingBackoff,
    notice: Notice,
    now: Instant,
) {
    handle_core_notice_with_core(store, backoff, None, notice, now);
}

pub(crate) fn publish_team_doc(core: &Core, proj: &TeamProjection) {
    let doc_name = format!("orcherd/team/{}", proj.team.team_id);
    let Ok(value) = serde_json::to_value(proj) else {
        return;
    };
    let version = core.doc_get(&doc_name).map(|d| d.version).unwrap_or(0);
    let _ = core.doc_set(&doc_name, &value, version);
}

pub(crate) fn seat_matches_terminal(seat: &Seat, terminal: &str) -> bool {
    match &seat.address {
        Address::Core {
            machine: Some(m),
            terminal: t,
        } => terminal == *t || terminal == format!("{m}/{t}"),
        Address::Core {
            machine: None,
            terminal: t,
        } => terminal == *t,
        _ => false,
    }
}

pub(crate) fn active_dispatch_for_seat(proj: &TeamProjection, seat_id: &str) -> Option<String> {
    proj.active_dispatches
        .iter()
        .find(|d| {
            d.seat_id == seat_id
                && matches!(
                    d.state,
                    DispatchState::Starting | DispatchState::Ready | DispatchState::Working
                )
        })
        .map(|d| d.dispatch_id.clone())
}

/// Whether the expected agent (or any live agent for an unspecified `Peer` seat) is in front,
/// honoring optional declarative `[agents.<id>]` config (`process_globs` and `argv[0]`).
pub(crate) fn seat_agent_in_front(
    record: &Terminal,
    seat: &Seat,
    project_cfg: Option<&ProjectConfigFile>,
) -> bool {
    if seat.role == SeatRole::Peer && seat.agent == "peer" {
        orcherd_hc::identity::agent_name(record).is_some()
    } else if let Some(cfg) = project_cfg {
        orcherd_hc::reply::agent_in_front_with(record, &cfg.agent_match(&seat.agent))
    } else {
        orcherd_hc::reply::agent_in_front(record, &seat.agent)
    }
}

/// The agent to record for `seat` when it is rebound to `record`'s terminal: the agent running
/// there, if one is identified and it isn't the seat's own (#30). `None` keeps the seat's agent.
pub(crate) fn rebind_agent_for(
    record: &Terminal,
    seat: &Seat,
    project_cfg: Option<&ProjectConfigFile>,
) -> Option<String> {
    if seat_agent_in_front(record, seat, project_cfg) {
        return None;
    }
    orcherd_hc::identity::agent_name(record)
}
