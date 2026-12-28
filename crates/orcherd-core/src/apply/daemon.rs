//! Daemon doorbell recording and escalation handlers (`DaemonRecordDoorbell`, `DaemonEscalate`).

use rusqlite::{Connection, OptionalExtension, params};
use serde_json::json;

use super::OpOutcome;
use crate::error::Result;
use crate::store::{
    find_active_dispatch_for_seat, find_supervisor_seat_name, get_doorbell, map_dispatch,
    max_chain_failures, resolve_dispatch, resolve_seat, write_dedup_escalation_inbox, write_gate,
    write_inbox,
};
use crate::types::{
    Address, DispatchState, Doorbell, DoorbellOutcome, GateKind, InboxKind, ReceiptData, SeatRole,
};

pub(super) fn supervisor_warning(proj: &crate::TeamProjection) -> Option<String> {
    let seat = proj.seats.iter().find(|s| s.role == SeatRole::Supervisor)?;
    if !seat.address.is_bound() || proj.unread_counts.get(&seat.name).copied().unwrap_or(0) == 0 {
        return None;
    }
    let bell = proj.doorbells.iter().find(|d| d.seat_id == seat.seat_id)?;
    (bell.outcome == Some(DoorbellOutcome::StaleTarget)).then(|| format!(
        "WARNING: supervisor {} could not be reached at {} (missing terminal or wrong agent). Verify the replacement with hc ls, then run orcherd seat rebind {} --terminal <id> --agent <agent> and orcherd inbox as that supervisor.",
        seat.name, seat.address, seat.name
    ))
}

pub(super) fn exec_daemon_record_doorbell(
    conn: &Connection,
    team_id: &str,
    now: &str,
    seat: &crate::Seat,
    rung_through_seq: i64,
    outcome: DoorbellOutcome,
) -> Result<OpOutcome> {
    let existing = get_doorbell(conn, team_id, &seat.seat_id)?;
    let new_attempts = match outcome {
        DoorbellOutcome::Confirmed | DoorbellOutcome::Unconfirmed => 0,
        _ => existing.as_ref().map_or(1, |d| d.attempts + 1),
    };
    let new_seq = match outcome {
        DoorbellOutcome::Confirmed | DoorbellOutcome::Unconfirmed => rung_through_seq,
        _ => existing
            .as_ref()
            .map_or(0, |d| d.rung_through_seq),
    };

    conn.execute(
        "INSERT INTO doorbell (team_id, seat_id, rung_through_seq, rung_at, attempts, outcome) VALUES (?1, ?2, ?3, ?4, ?5, ?6) ON CONFLICT(team_id, seat_id) DO UPDATE SET rung_through_seq = excluded.rung_through_seq, rung_at = excluded.rung_at, attempts = excluded.attempts, outcome = excluded.outcome",
        params![team_id, seat.seat_id, new_seq, now, new_attempts, outcome.as_str()],
    )?;

    if matches!(
        outcome,
        DoorbellOutcome::Confirmed | DoorbellOutcome::Unconfirmed
    ) {
        conn.execute(
            "UPDATE inbox SET delivered_at = COALESCE(delivered_at, ?1) WHERE team_id = ?2 AND to_seat = ?3 AND seq <= ?4",
            params![now, team_id, seat.name, rung_through_seq],
        )?;
    } else if matches!(
        outcome,
        DoorbellOutcome::StatusMismatch | DoorbellOutcome::Unreachable
    ) && seat.address.is_bound()
    {
        // The daemon records these only after a seat has refused its doorbell for a while,
        // so this is the supervisor's one notice that a handoff is stuck. Blocked escalations
        // go through `DaemonEscalate` alone so one block never produces two inbox rows.
        // Stopped/unbound seats (`Address::None`) have no terminal to ring; their unread
        // items wait quietly for the next `spawn` (#14).
        let supervisor = find_supervisor_seat_name(conn, team_id)?;
        if seat.role != SeatRole::Supervisor && seat.name != supervisor {
            write_dedup_escalation_inbox(
                conn,
                team_id,
                &supervisor,
                &seat.name,
                &seat.seat_id,
                &format!("Seat '{}' isn't taking its doorbell", seat.name),
                &format!(
                    "Doorbell refused ({}) for over a minute; the seat has unread items it hasn't been told about. Check its terminal with `orcherd seat read {}`.",
                    outcome.as_str(),
                    seat.name
                ),
                now,
            )?;
        }
    }

    let doorbell = get_doorbell(conn, team_id, &seat.seat_id)?.unwrap_or(Doorbell {
        team_id: team_id.to_string(),
        seat_id: seat.seat_id.clone(),
        rung_through_seq: new_seq,
        rung_at: Some(now.to_string()),
        attempts: new_attempts,
        outcome: Some(outcome),
    });

    Ok(OpOutcome::simple(
        team_id,
        Some(doorbell.seat_id.clone()),
        ReceiptData::Doorbell(doorbell),
    ))
}

pub(super) fn exec_daemon_escalate(
    conn: &Connection,
    team_id: &str,
    now: &str,
    seat_ref: &str,
    dispatch_ref: Option<&str>,
    stop_reason: &str,
    detail: &str,
) -> Result<OpOutcome> {
    let seat = resolve_seat(conn, team_id, seat_ref)?;
    let supervisor = find_supervisor_seat_name(conn, team_id)?;

    if matches!(stop_reason, "budget_overrun" | "unreported_idle") {
        let prefix = if stop_reason == "budget_overrun" {
            "budget"
        } else {
            "unreported_idle"
        };
        let ref_id = format!("{prefix}:{}", dispatch_ref.unwrap_or(&seat.seat_id));
        let subject = if stop_reason == "budget_overrun" {
            format!("Task budget overrun on '{}'", seat.name)
        } else {
            format!("Seat '{}' went idle without reporting back", seat.name)
        };
        if seat.role != SeatRole::Supervisor && seat.name != supervisor {
            write_dedup_escalation_inbox(
                conn,
                team_id,
                &supervisor,
                &seat.name,
                &ref_id,
                &subject,
                detail,
                now,
            )?;
        }
        return Ok(OpOutcome::simple(
            team_id,
            Some(ref_id),
            ReceiptData::Seat(Box::new(seat)),
        ));
    }

    let target_dispatch = if let Some(dref) = dispatch_ref {
        Some(resolve_dispatch(conn, team_id, dref)?)
    } else if let Some(active) = find_active_dispatch_for_seat(conn, team_id, &seat.seat_id, None)?
    {
        Some(active)
    } else {
        conn.query_row(
            "SELECT * FROM dispatches WHERE team_id = ?1 AND seat_id = ?2 AND state != 'settled_succeeded' ORDER BY rowid DESC LIMIT 1",
            params![team_id, seat.seat_id],
            map_dispatch,
        )
        .optional()?
    };

    if stop_reason == "tunnel_down" {
        let machine = match &seat.address {
            Address::Core {
                machine: Some(m), ..
            } => m.as_str(),
            Address::Core {
                machine: None,
                terminal,
            } => terminal
                .split_once('/')
                .map_or(seat.name.as_str(), |(m, _)| m),
            _ => seat.name.as_str(),
        };
        let ref_id = format!("tunnel:{machine}");
        if seat.role != SeatRole::Supervisor && seat.name != supervisor {
            write_dedup_escalation_inbox(
                conn,
                team_id,
                &supervisor,
                &seat.name,
                &ref_id,
                &format!("Tunnel to '{machine}' is down"),
                detail,
                now,
            )?;
        }
        return Ok(OpOutcome::simple(
            team_id,
            Some(ref_id),
            ReceiptData::Seat(Box::new(seat)),
        ));
    }

    if matches!(stop_reason, "blocked" | "stalled") {
        conn.execute(
            "INSERT INTO doorbell (team_id, seat_id, rung_through_seq, rung_at, attempts, outcome) VALUES (?1, ?2, 0, ?3, 1, ?4) ON CONFLICT(team_id, seat_id) DO UPDATE SET rung_at = excluded.rung_at, outcome = excluded.outcome",
            params![team_id, seat.seat_id, now, stop_reason],
        )?;
        if seat.role != SeatRole::Supervisor && seat.name != supervisor {
            let ref_id = target_dispatch
                .as_ref()
                .map_or(seat.seat_id.as_str(), |d| d.dispatch_id.as_str());
            let subject = if stop_reason == "stalled" {
                format!("Seat '{}' appears stalled", seat.name)
            } else {
                format!("Seat '{}' is blocked ({stop_reason})", seat.name)
            };
            write_dedup_escalation_inbox(
                conn,
                team_id,
                &supervisor,
                &seat.name,
                ref_id,
                &subject,
                detail,
                now,
            )?;
        }
        if let Some(disp) = target_dispatch {
            conn.execute(
                "UPDATE dispatches SET stop_reason = ?1, updated_at = ?2 WHERE dispatch_id = ?3",
                params![stop_reason, now, disp.dispatch_id],
            )?;
            let updated = resolve_dispatch(conn, team_id, &disp.dispatch_id)?;
            return Ok(OpOutcome::simple(
                team_id,
                Some(updated.dispatch_id.clone()),
                ReceiptData::Dispatch(Box::new(updated)),
            ));
        }
        return Ok(OpOutcome::simple(
            team_id,
            Some(seat.seat_id.clone()),
            ReceiptData::Seat(Box::new(seat)),
        ));
    }

    if let Some(disp) = target_dispatch {
        let chain_max = max_chain_failures(conn, team_id, &disp)?;
        let new_failures = chain_max + 1;
        let new_state = if new_failures >= 3 {
            DispatchState::CircuitBroken
        } else {
            DispatchState::SettledFailed
        };

        conn.execute(
            "UPDATE dispatches SET state = ?1, stage = ?2, failure_count = ?3, stop_reason = ?4, settled_at = ?5, updated_at = ?5 WHERE dispatch_id = ?6",
            params![new_state.as_str(), new_state.as_str(), new_failures, stop_reason, now, disp.dispatch_id],
        )?;

        if new_failures >= 3 {
            conn.execute(
                "UPDATE tasks SET status = 'failed', updated_at = ?1 WHERE task_id = ?2",
                params![now, disp.task_id],
            )?;
            let question = format!(
                "Circuit breaker tripped for task '{}' after {} failures ({})",
                disp.task_id, new_failures, stop_reason
            );
            let payload = json!({
                "dispatch_id": disp.dispatch_id,
                "task_id": disp.task_id,
                "failures": new_failures,
                "stop_reason": stop_reason,
                "detail": detail,
            })
            .to_string();
            let _ = write_gate(
                conn,
                team_id,
                Some(&disp.task_id),
                Some(&disp.dispatch_id),
                GateKind::Escalation,
                &seat.name,
                &supervisor,
                &question,
                &payload,
                now,
            )?;
        }

        write_inbox(
            conn,
            team_id,
            &supervisor,
            &seat.name,
            InboxKind::Escalation,
            &disp.dispatch_id,
            &format!(
                "Dispatch {} failed (strike {new_failures}, reason: {stop_reason})",
                disp.dispatch_id
            ),
            detail,
            now,
        )?;
        let updated = resolve_dispatch(conn, team_id, &disp.dispatch_id)?;
        return Ok(OpOutcome::simple(
            team_id,
            Some(updated.dispatch_id.clone()),
            ReceiptData::Dispatch(Box::new(updated)),
        ));
    }

    write_inbox(
        conn,
        team_id,
        &supervisor,
        &seat.name,
        InboxKind::Escalation,
        &seat.seat_id,
        &format!("Seat '{}' escalated ({stop_reason})", seat.name),
        detail,
        now,
    )?;
    Ok(OpOutcome::simple(
        team_id,
        Some(seat.seat_id.clone()),
        ReceiptData::Seat(Box::new(seat)),
    ))
}
