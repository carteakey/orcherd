//! Tests for seat stop/release/abandon lifecycle cleanup and prefix validation.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::{
    Actor, Address, DispatchState, DoorbellOutcome, Error, InboxKind, Op, ReceiptData,
    RequestEnvelope, SeatRole, Store, TaskStatus, TemplateKind,
};

fn human() -> Actor {
    Actor::Human { terminal: Some("t0".to_owned()) }
}

fn setup_team() -> (Store, String) {
    let mut store = Store::open_in_memory().unwrap();
    let team_id = store
        .apply(
            &human(),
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
    (store, team_id)
}

fn spawn_and_bind(store: &mut Store, team_id: &str, seat: &str, machine: Option<&str>, terminal: &str) -> (String, String) {
    let ReceiptData::SpawnPrepared {
        task: Some(task),
        dispatch: Some(disp),
        ..
    } = store
        .apply(
            &human(),
            RequestEnvelope::new(Op::SpawnPrepare {
                seat: seat.to_owned(),
                role: Some(SeatRole::Worker),
                agent: Some("antigravity".to_owned()),
                model: None,
                account: None,
                effort: None,
                worktree_path: None,
                branch: None,
                machine: machine.map(str::to_owned),
                task_id: None,
                spec: Some(format!("Work for {seat}")),
                title: Some(format!("Work for {seat}")),
                keep_open: Some(true),
                resume_session: None,
                retry_of: None,
            })
            .with_team(team_id),
        )
        .unwrap()
        .data
    else {
        panic!("expected SpawnPrepared with task and dispatch");
    };
    store
        .apply(
            &human(),
            RequestEnvelope::new(Op::SpawnBindAddress {
                seat: seat.to_owned(),
                dispatch_id: Some(disp.dispatch_id.clone()),
                address: Address::Core {
                    machine: machine.map(str::to_owned),
                    terminal: terminal.to_owned(),
                },
                worktree_path: None,
                branch: None,
                resume_session: None,
            })
            .with_team(team_id),
        )
        .unwrap();
    (task.task_id, disp.dispatch_id)
}

#[test]
fn seat_stop_and_release_clear_seat_address_and_reject_ambiguous_prefix() {
    let (mut store, team_id) = setup_team();
    let (_, d1) = spawn_and_bind(&mut store, &team_id, "worker1", Some("m1"), "t8");
    let (_, _d2) = spawn_and_bind(&mut store, &team_id, "worker2", None, "t9");

    // Ambiguous dispatch prefix must return AmbiguousPrefix instead of falling through.
    let err = store
        .apply(
            &human(),
            RequestEnvelope::new(Op::SeatStop {
                target: "disp-".to_owned(),
                reason: Some("user_stopped".to_owned()),
            })
            .with_team(&team_id),
        )
        .unwrap_err();
    assert!(matches!(err, Error::AmbiguousPrefix { .. }), "got {err:?}");

    // Stopping a seat by name clears its bound address so daemon/UI mod stop targeting t9.
    let ReceiptData::Seat(stopped) = store
        .apply(
            &human(),
            RequestEnvelope::new(Op::SeatStop {
                target: "worker2".to_owned(),
                reason: Some("user_stopped".to_owned()),
            })
            .with_team(&team_id),
        )
        .unwrap()
        .data
    else {
        panic!("expected Seat receipt");
    };
    assert_eq!(stopped.address, Address::None);

    // Releasing a dispatch also clears its seat's bound address.
    let ReceiptData::Dispatch(released) = store
        .apply(
            &human(),
            RequestEnvelope::new(Op::SeatRelease { dispatch_id: d1 }).with_team(&team_id),
        )
        .unwrap()
        .data
    else {
        panic!("expected Dispatch receipt");
    };
    assert_eq!(released.state, DispatchState::Stopped);
    assert_eq!(released.stop_reason.as_deref(), Some("released"));
    let ReceiptData::Seat(z1) = store
        .apply(
            &human(),
            RequestEnvelope::new(Op::SeatShow { seat: "worker1".to_owned() }).with_team(&team_id),
        )
        .unwrap()
        .data
    else {
        panic!("expected Seat");
    };
    assert_eq!(z1.address, Address::None);
}

#[test]
fn seat_abandon_returns_task_ready_and_clears_unread_dispatch_inbox() {
    let (mut store, team_id) = setup_team();
    let (task_id, disp_id) = spawn_and_bind(&mut store, &team_id, "worker1", None, "t8");

    assert!(
        store
            .list_undelivered_inbox(&team_id, "worker1")
            .unwrap()
            .iter()
            .any(|i| i.kind == InboxKind::Dispatch && i.ref_id == disp_id)
    );

    let ReceiptData::Dispatch(abandoned) = store
        .apply(
            &human(),
            RequestEnvelope::new(Op::SeatAbandon { dispatch_id: disp_id.clone() }).with_team(&team_id),
        )
        .unwrap()
        .data
    else {
        panic!("expected Dispatch");
    };
    assert_eq!(abandoned.state, DispatchState::Abandoned);

    let ReceiptData::Task(task) = store
        .apply(
            &human(),
            RequestEnvelope::new(Op::TaskShow { task_id }).with_team(&team_id),
        )
        .unwrap()
        .data
    else {
        panic!("expected Task");
    };
    assert_eq!(task.status, TaskStatus::Ready);
    assert_eq!(task.assignee_seat, None);

    // Neither undelivered nor unread inbox should carry the abandoned dispatch item.
    assert!(
        store
            .list_undelivered_inbox(&team_id, "worker1")
            .unwrap()
            .iter()
            .all(|i| i.ref_id != disp_id)
    );
    let ReceiptData::Inbox(unread) = store
        .apply(
            &Actor::Seat {
                team_id: Some(team_id.clone()),
                seat_name: "worker1".to_owned(),
                terminal: None,
            },
            RequestEnvelope::new(Op::InboxRead { peek: true, seat: None, limit: None })
                .with_team(&team_id),
        )
        .unwrap()
        .data
    else {
        panic!("expected Inbox");
    };
    assert!(
        unread.iter().all(|i| i.ref_id != disp_id),
        "abandoned dispatch must not stay unread in inbox: {unread:?}"
    );
}

#[test]
fn seat_pause_and_resume_affect_only_target_seat_and_require_supervisor() {
    let (mut store, team_id) = setup_team();

    // Non-supervisor worker cannot pause or resume seats.
    let worker = Actor::Seat {
        team_id: Some(team_id.clone()),
        seat_name: "worker1".to_owned(),
        terminal: None,
    };
    let err = store
        .apply(
            &worker,
            RequestEnvelope::new(Op::SeatPause {
                seat: "worker2".to_owned(),
                reason: Some("hold".to_owned()),
            })
            .with_team(&team_id),
        )
        .unwrap_err();
    assert!(matches!(err, Error::PermissionDenied(_)), "expected permission denied, got {err:?}");

    // Supervisor can pause worker1 without freezing the team or affecting worker2.
    let super_actor = Actor::Seat {
        team_id: Some(team_id.clone()),
        seat_name: "super".to_owned(),
        terminal: None,
    };
    let ReceiptData::Seat(paused) = store
        .apply(
            &super_actor,
            RequestEnvelope::new(Op::SeatPause {
                seat: "worker1".to_owned(),
                reason: Some("Stop and read updated brief".to_owned()),
            })
            .with_team(&team_id),
        )
        .unwrap()
        .data
    else {
        panic!("expected Seat receipt");
    };
    assert!(paused.paused_at.is_some());

    let ReceiptData::TeamStatus(proj) = store
        .apply(&human(), RequestEnvelope::new(Op::Status).with_team(&team_id))
        .unwrap()
        .data
    else {
        panic!("expected TeamStatus");
    };
    assert!(proj.team.paused_at.is_none(), "team must remain unfrozen");
    assert!(proj.seats.iter().find(|s| s.name == "worker1").unwrap().paused_at.is_some());
    assert!(proj.seats.iter().find(|s| s.name == "worker2").unwrap().paused_at.is_none());

    // A Notice inbox item was queued for the paused seat.
    let ReceiptData::Inbox(items) = store
        .apply(
            &worker,
            RequestEnvelope::new(Op::InboxRead { peek: true, seat: None, limit: None })
                .with_team(&team_id),
        )
        .unwrap()
        .data
    else {
        panic!("expected Inbox");
    };
    assert!(items.iter().any(|i| i.kind == InboxKind::Notice && i.body.contains("updated brief")));

    // Supervisor resumes worker1; paused_at clears.
    let ReceiptData::Seat(resumed) = store
        .apply(
            &super_actor,
            RequestEnvelope::new(Op::SeatResume { seat: "worker1".to_owned() }).with_team(&team_id),
        )
        .unwrap()
        .data
    else {
        panic!("expected Seat receipt");
    };
    assert!(resumed.paused_at.is_none());
}

#[test]
fn seat_register_upserts_remote_peer_and_send_receipt_includes_team_name() {
    let (mut store, team_id) = setup_team();

    // Register a remote peer participant without spawning a new terminal.
    let reg = store
        .apply(
            &human(),
            RequestEnvelope::new(Op::SeatRegister {
                seat: "m2-director".to_owned(),
                role: None,
                agent: None,
                address: Address::Core {
                    machine: Some("m2".to_owned()),
                    terminal: "t7".to_owned(),
                },
            })
            .with_team(&team_id),
        )
        .unwrap();
    assert_eq!(reg.team_name.as_deref(), Some("crew"));
    let ReceiptData::Seat(peer) = reg.data else {
        panic!("expected Seat receipt");
    };
    assert_eq!(peer.role, SeatRole::Peer);
    assert_eq!(peer.agent, "peer");
    assert_eq!(
        peer.address,
        Address::Core {
            machine: Some("m2".to_owned()),
            terminal: "t7".to_owned(),
        }
    );

    // Re-registering updates the terminal address idempotently without creating duplicates.
    let updated = store
        .apply(
            &human(),
            RequestEnvelope::new(Op::SeatRegister {
                seat: "m2-director".to_owned(),
                role: None,
                agent: Some("claude".to_owned()),
                address: Address::Core {
                    machine: Some("m2".to_owned()),
                    terminal: "t9".to_owned(),
                },
            })
            .with_team(&team_id),
        )
        .unwrap();
    let ReceiptData::Seat(peer2) = updated.data else {
        panic!("expected Seat receipt");
    };
    assert_eq!(peer2.seat_id, peer.seat_id);
    assert_eq!(peer2.agent, "claude");
    assert_eq!(
        peer2.address,
        Address::Core {
            machine: Some("m2".to_owned()),
            terminal: "t9".to_owned(),
        }
    );

    // Cannot hijack supervisor role via seat register.
    let err = store
        .apply(
            &human(),
            RequestEnvelope::new(Op::SeatRegister {
                seat: "m2-director".to_owned(),
                role: Some(SeatRole::Supervisor),
                agent: None,
                address: Address::Core {
                    machine: Some("m2".to_owned()),
                    terminal: "t9".to_owned(),
                },
            })
            .with_team(&team_id),
        )
        .unwrap_err();
    assert!(matches!(err, Error::PermissionDenied(_)));

    // @workers excludes Peer seats, while direct send reaches m2-director and names the team.
    let workers_send = store
        .apply(
            &human(),
            RequestEnvelope::new(Op::Send {
                to: "@workers".to_owned(),
                subject: "Worker note".to_owned(),
                body: "Only for workers".to_owned(),
            })
            .with_team(&team_id),
        )
        .unwrap();
    let ReceiptData::Sent { recipients, .. } = workers_send.data else {
        panic!("expected Sent");
    };
    assert!(!recipients.contains(&"m2-director".to_owned()));

    let peer_send = store
        .apply(
            &human(),
            RequestEnvelope::new(Op::Send {
                to: "m2-director".to_owned(),
                subject: "Cross-host sync".to_owned(),
                body: "Build passed on yeti".to_owned(),
            })
            .with_team(&team_id),
        )
        .unwrap();
    assert_eq!(peer_send.team_name.as_deref(), Some("crew"));
    let ReceiptData::Sent { recipients, .. } = peer_send.data else {
        panic!("expected Sent");
    };
    assert_eq!(recipients, vec!["m2-director".to_owned()]);
}

#[test]
fn stopped_seat_with_none_address_never_raises_doorbell_escalation() {
    let (mut store, team_id) = setup_team();
    let super_actor = Actor::Seat {
        team_id: Some(team_id.clone()),
        seat_name: "super".to_owned(),
        terminal: None,
    };
    store
        .apply(
            &super_actor,
            RequestEnvelope::new(Op::Send {
                to: "worker1".to_string(),
                subject: "Heads up".to_string(),
                body: "Waiting for next spawn.".to_string(),
            })
            .with_team(&team_id),
        )
        .unwrap();
    store
        .apply(
            &human(),
            RequestEnvelope::new(Op::DaemonRecordDoorbell {
                expected_binding: None,
                seat: "worker1".to_string(),
                rung_through_seq: 1,
                outcome: DoorbellOutcome::Unreachable,
            })
            .with_team(&team_id),
        )
        .unwrap();
    let sup_inbox = store.list_undelivered_inbox(&team_id, "super").unwrap();
    assert!(
        sup_inbox.iter().all(|i| i.kind != InboxKind::Escalation),
        "stopped seat must not escalate doorbell refusal: {sup_inbox:?}"
    );

    store
        .apply(
            &human(),
            RequestEnvelope::new(Op::SeatRebind {
                agent: None,
                seat: "worker1".to_string(),
                address: Address::Core {
                    machine: None,
                    terminal: "t9".to_string(),
                },
            })
            .with_team(&team_id),
        )
        .unwrap();
    store
        .apply(
            &human(),
            RequestEnvelope::new(Op::DaemonRecordDoorbell {
                expected_binding: None,
                seat: "worker1".to_string(),
                rung_through_seq: 1,
                outcome: DoorbellOutcome::Unreachable,
            })
            .with_team(&team_id),
        )
        .unwrap();
    let sup_inbox_after = store.list_undelivered_inbox(&team_id, "super").unwrap();
    assert!(
        sup_inbox_after
            .iter()
            .any(|i| i.kind == InboxKind::Escalation && i.subject.contains("isn't taking its doorbell")),
        "bound seat should still escalate refused doorbell: {sup_inbox_after:?}"
    );
}
