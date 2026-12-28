//! Tests for spawn inline doorbell isolation and daemon deduplication.

use crate::daemon::{lock_file_path, ring_seat_if_no_daemon_with};
use orcherd_core::{
    Actor, Address, DispatchState, InboxKind, Op, ReceiptData, RequestEnvelope, SeatRole, Store,
    TemplateKind,
};
use orcherd_hc::wire::{Foreground, Sent, Status, StatusState, Terminal, TerminalState};
use std::{collections::BTreeMap, fs};
use tempfile::TempDir;

fn spawn_seat(store: &mut Store, team_id: &str, name: &str, terminal: &str) -> String {
    let human = Actor::Human { terminal: None };
    let ReceiptData::SpawnPrepared {
        dispatch: Some(disp),
        ..
    } = store
        .apply(
            &human,
            RequestEnvelope::new(Op::SpawnPrepare {
                seat: name.to_owned(),
                role: Some(SeatRole::Worker),
                agent: Some("antigravity".to_owned()),
                model: None,
                account: None,
                effort: None,
                worktree_path: None,
                branch: None,
                machine: None,
                task_id: None,
                spec: Some(format!("Work for {name}")),
                title: Some(format!("Work for {name}")),
                keep_open: Some(true),
                resume_session: None,
                retry_of: None,
            })
            .with_team(team_id),
        )
        .unwrap()
        .data
    else {
        panic!("expected SpawnPrepared with dispatch");
    };
    store
        .apply(
            &human,
            RequestEnvelope::new(Op::SpawnBindAddress {
                seat: name.to_owned(),
                dispatch_id: Some(disp.dispatch_id.clone()),
                address: Address::Core {
                    machine: None,
                    terminal: terminal.to_owned(),
                },
                worktree_path: None,
                branch: None,
                resume_session: None,
            })
            .with_team(team_id),
        )
        .unwrap();
    disp.dispatch_id
}

fn make_terminal(address: &str, fg_name: Option<&str>, state: StatusState) -> Terminal {
    Terminal {
        address: address.to_owned(),
        argv: Vec::new(),
        cols: 120,
        cwd: "/tmp/crew".to_owned(),
        exit_code: None,
        foreground: fg_name.map(|n| Foreground {
            argv: vec![n.to_owned()],
            cwd: "/tmp/crew".to_owned(),
            name: n.to_owned(),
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
            app: "antigravity".to_owned(),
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

#[test]
fn spawn_inline_ring_skips_when_daemon_running_and_isolates_seat_when_not() {
    let state_dir = TempDir::new().unwrap();
    let mut store = Store::open_in_memory().unwrap();
    let human = Actor::Human { terminal: None };
    let team_id = store
        .apply(
            &human,
            RequestEnvelope::new(Op::Init {
                name: "crew".to_owned(),
                template: Some(TemplateKind::Small),
                goal: Some("Spawn isolation test".to_owned()),
                workspace_root: "/tmp/crew".to_owned(),
                bootstrap_symlinks: Vec::new(),
                bootstrap_copies: Vec::new(),
            }),
        )
        .unwrap()
        .team_id;

    // Unrelated seat `w1` exited back to `bash` with unread mail; `w2` is newly spawned.
    let w1_disp = spawn_seat(&mut store, &team_id, "w1", "t1");
    let _w2_disp = spawn_seat(&mut store, &team_id, "w2", "t2");
    let w2_unread_before = store.list_undelivered_inbox(&team_id, "w2").unwrap().len();
    assert!(w2_unread_before >= 1);

    // 1. When a daemon is running, spawn must not send an inline doorbell at all.
    #[cfg(unix)]
    {
        fs::write(
            lock_file_path(state_dir.path()),
            format!("{}\n", std::process::id()),
        )
        .unwrap();
        let mut sent = 0usize;
        let delivered = ring_seat_if_no_daemon_with(
            &mut store,
            state_dir.path(),
            &team_id,
            "w2",
            || Some(vec![make_terminal("t2", Some("agy"), StatusState::Done)]),
            |_| {
                sent += 1;
                Ok(Sent {
                    started: Some(true),
                    status: Some("done".to_owned()),
                    turn: 1,
                })
            },
        )
        .unwrap();
        assert!(!delivered);
        assert_eq!(sent, 0, "must not double-ring while daemon is running");
        assert_eq!(
            store.list_undelivered_inbox(&team_id, "w2").unwrap().len(),
            w2_unread_before
        );
        fs::remove_file(lock_file_path(state_dir.path())).unwrap();
    }

    // 2. When no daemon is running, spawn rings ONLY `w2` and never strikes unrelated `w1`.
    let mut sent_to = Vec::new();
    let delivered = ring_seat_if_no_daemon_with(
        &mut store,
        state_dir.path(),
        &team_id,
        "w2",
        || {
            Some(vec![
                make_terminal("t1", Some("bash"), StatusState::Idle),
                make_terminal("t2", Some("agy"), StatusState::Done),
            ])
        },
        |send| {
            sent_to.push(send.terminal.to_owned());
            Ok(Sent {
                started: Some(true),
                status: Some("done".to_owned()),
                turn: 1,
            })
        },
    )
    .unwrap();

    assert!(delivered);
    assert_eq!(sent_to, ["t2"], "must ring only the spawned seat");
    assert!(store.list_undelivered_inbox(&team_id, "w2").unwrap().is_empty());

    let proj = store.team_projection(&team_id).unwrap();
    let d1 = proj
        .active_dispatches
        .iter()
        .find(|d| d.dispatch_id == w1_disp)
        .expect("w1 dispatch must stay active");
    assert_eq!(d1.failure_count, 0);
    assert_eq!(d1.state, DispatchState::Working);
    let sup_escalations: Vec<_> = store
        .list_undelivered_inbox(&team_id, "super")
        .unwrap()
        .into_iter()
        .filter(|i| i.kind == InboxKind::Escalation)
        .collect();
    assert!(
        sup_escalations.is_empty(),
        "must not emit exited escalation for unrelated seat: {sup_escalations:?}"
    );
}

#[test]
fn model_mismatch_cleanup_abandons_dispatch_reverts_task_and_clears_inbox() {
    use crate::model_check::{apply_model_check, cleanup_model_mismatch};
    use orcherd_core::{ModelCheck, ModelCheckStatus, TaskStatus};

    let mut store = Store::open_in_memory().unwrap();
    let human = Actor::Human { terminal: None };
    let team_id = store
        .apply(
            &human,
            RequestEnvelope::new(Op::Init {
                name: "crew".to_owned(),
                template: Some(TemplateKind::Small),
                goal: Some("Mismatch cleanup".to_owned()),
                workspace_root: "/tmp/crew".to_owned(),
                bootstrap_symlinks: Vec::new(),
                bootstrap_copies: Vec::new(),
            }),
        )
        .unwrap()
        .team_id;

    let mut receipt = store
        .apply(
            &human,
            RequestEnvelope::new(Op::SpawnPrepare {
                seat: "w1".to_owned(),
                role: Some(SeatRole::Worker),
                agent: Some("antigravity".to_owned()),
                model: Some("gemini-4-neon-high".to_owned()),
                account: None,
                effort: None,
                worktree_path: None,
                branch: None,
                machine: None,
                task_id: None,
                spec: Some("Fix bug".to_owned()),
                title: Some("Fix bug".to_owned()),
                keep_open: Some(true),
                resume_session: None,
                retry_of: None,
            })
            .with_team(&team_id),
        )
        .unwrap();

    let (task_id, disp_id) = match &receipt.data {
        ReceiptData::SpawnPrepared {
            task: Some(t),
            dispatch: Some(d),
            ..
        } => (t.task_id.clone(), d.dispatch_id.clone()),
        _ => panic!("expected SpawnPrepared with task and dispatch"),
    };

    let check = ModelCheck {
        requested: "gemini-4-neon-high".to_owned(),
        observed: Some("Gemini 3 Flash".to_owned()),
        status: ModelCheckStatus::Mismatch,
    };
    assert!(apply_model_check(&mut receipt, "t7", "antigravity", check));
    cleanup_model_mismatch(&mut store, &human, &team_id, Some(&disp_id), &mut receipt);

    assert_eq!(receipt.failed_stage.as_deref(), Some("model_mismatch"));
    let proj = store.team_projection(&team_id).unwrap();
    assert!(
        proj.active_dispatches.is_empty(),
        "mismatch must leave no orphaned active dispatch: {:?}",
        proj.active_dispatches
    );
    let task = proj.tasks.iter().find(|t| t.task_id == task_id).unwrap();
    assert_eq!(task.status, TaskStatus::Ready);
    assert_eq!(task.assignee_seat, None);
    assert!(
        store
            .list_undelivered_inbox(&team_id, "w1")
            .unwrap()
            .iter()
            .all(|i| i.kind != InboxKind::Dispatch),
        "stale dispatch inbox item must be cleared"
    );

    // Retrying spawn on the same task creates one clean dispatch and one unread dispatch item.
    store
        .apply(
            &human,
            RequestEnvelope::new(Op::SpawnPrepare {
                seat: "w1".to_owned(),
                role: Some(SeatRole::Worker),
                agent: Some("antigravity".to_owned()),
                model: Some("gemini-4-neon-high".to_owned()),
                account: None,
                effort: None,
                worktree_path: None,
                branch: None,
                machine: None,
                task_id: Some(task_id),
                spec: None,
                title: None,
                keep_open: Some(true),
                resume_session: None,
                retry_of: None,
            })
            .with_team(&team_id),
        )
        .unwrap();
    let proj2 = store.team_projection(&team_id).unwrap();
    assert_eq!(proj2.active_dispatches.len(), 1);
    let dispatch_items: Vec<_> = store
        .list_undelivered_inbox(&team_id, "w1")
        .unwrap()
        .into_iter()
        .filter(|i| i.kind == InboxKind::Dispatch)
        .collect();
    assert_eq!(dispatch_items.len(), 1);
}

#[test]
fn seat_stop_and_release_validate_before_killing_and_kill_exact_resolved_terminal() {
    use crate::board::stop_or_release_with;

    let mut store = Store::open_in_memory().unwrap();
    let human = Actor::Human { terminal: None };
    let team_id = store
        .apply(
            &human,
            RequestEnvelope::new(Op::Init {
                name: "crew".to_owned(),
                template: Some(TemplateKind::Small),
                goal: Some("Stop ordering".to_owned()),
                workspace_root: "/tmp/crew".to_owned(),
                bootstrap_symlinks: Vec::new(),
                bootstrap_copies: Vec::new(),
            }),
        )
        .unwrap()
        .team_id;

    let d1 = spawn_seat(&mut store, &team_id, "w1", "t8");
    let _d2 = spawn_seat(&mut store, &team_id, "w2", "t9");
    // Rebind w1 to a remote machine to verify `<machine>/<terminal>` formatting.
    store
        .apply(
            &human,
            RequestEnvelope::new(Op::SeatRebind {
                agent: None,
                seat: "w1".to_owned(),
                address: Address::Core {
                    machine: Some("m1".to_owned()),
                    terminal: "t8".to_owned(),
                },
            })
            .with_team(&team_id),
        )
        .unwrap();

    // 1. Ambiguous prefix fails in apply() and MUST NOT kill any live terminal.
    let mut killed = Vec::new();
    let err = stop_or_release_with(
        Op::SeatStop {
            target: "disp-".to_owned(),
            reason: Some("user_stopped".to_owned()),
        },
        |op| {
            store
                .apply(&human, RequestEnvelope::new(op).with_team(&team_id))
                .map_err(|e| e.to_string())
        },
        |addr| killed.push(addr.to_owned()),
    )
    .unwrap_err();
    assert!(err.contains("ambiguous"), "expected ambiguous prefix error, got: {err}");
    assert!(killed.is_empty(), "ambiguous stop must never kill a terminal: {killed:?}");

    // 2. Stopping `w2` clears `seats.address` first, then kills only `t9`.
    let stop_receipt = stop_or_release_with(
        Op::SeatStop {
            target: "w2".to_owned(),
            reason: Some("user_stopped".to_owned()),
        },
        |op| {
            store
                .apply(&human, RequestEnvelope::new(op).with_team(&team_id))
                .map_err(|e| e.to_string())
        },
        |addr| killed.push(addr.to_owned()),
    )
    .unwrap();
    let ReceiptData::Seat(w2_after) = stop_receipt.data else {
        panic!("expected Seat receipt");
    };
    assert_eq!(w2_after.address, Address::None);
    assert_eq!(killed, ["t9"]);

    // 3. Releasing `d1` clears `w1`'s address and kills `m1/t8`.
    killed.clear();
    let rel_receipt = stop_or_release_with(
        Op::SeatRelease { dispatch_id: d1 },
        |op| {
            store
                .apply(&human, RequestEnvelope::new(op).with_team(&team_id))
                .map_err(|e| e.to_string())
        },
        |addr| killed.push(addr.to_owned()),
    )
    .unwrap();
    assert!(matches!(rel_receipt.data, ReceiptData::Dispatch(_)));
    assert_eq!(killed, ["m1/t8"]);
    let proj = store.team_projection(&team_id).unwrap();
    let w1 = proj.seats.iter().find(|s| s.name == "w1").unwrap();
    assert_eq!(w1.address, Address::None);
}

#[cfg(unix)]
fn with_empty_core(test: impl FnOnce(&orcherd_hc::Core, &std::sync::Mutex<Vec<String>>)) {
    use orcherd_hc::{
        Core, Endpoint, Method,
        frame::{Decoder, Kind, encode},
    };
    use serde_json::{Value, json};
    use std::{
        io::{BufRead, BufReader, Read, Write},
        os::unix::net::UnixListener,
        sync::{Arc, Mutex},
        thread,
    };

    let tmp = TempDir::new().unwrap();
    let sock = tmp.path().join("hc.sock");
    let listener = UnixListener::bind(&sock).unwrap();
    let sent_calls: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let sent_clone = Arc::clone(&sent_calls);

    let server = thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(stream);
        if reader.read_line(&mut String::new()).unwrap_or(0) == 0 {
            return;
        }
        let methods: Vec<&str> = Method::ALL.iter().map(|m| m.as_str()).collect();
        let hello = json!({
            "jsonrpc": "2.0", "id": 0,
            "result": {
                "generation": 1, "version": "0.1.15", "framed": true, "features": [],
                "core": { "id": "fake-core", "name": "test-host" }, "methods": methods,
            }
        });
        let mut hello_bytes = serde_json::to_vec(&hello).unwrap();
        hello_bytes.push(b'\n');
        let _ = reader.get_mut().write_all(&hello_bytes);

        let (mut decoder, mut buf) = (Decoder::default(), [0u8; 4096]);
        loop {
            while let Ok(Some(f)) = decoder.next_frame() {
                if f.channel != 0 || f.kind != Kind::Data {
                    continue;
                }
                let Ok(req) = serde_json::from_slice::<Value>(&f.payload) else {
                    continue;
                };
                let method = req["method"].as_str().unwrap_or("");
                let reply = match method {
                    "terminal.list" => json!({ "jsonrpc": "2.0", "id": req["id"], "result": { "terminals": [] } }),
                    "doc.get" => json!({ "jsonrpc": "2.0", "id": req["id"], "result": { "name": "d", "value": null, "version": 0 } }),
                    "doc.set" => json!({ "jsonrpc": "2.0", "id": req["id"], "result": { "version": 1 } }),
                    "terminal.send" => {
                        let term = req["params"]["terminal"].as_str().unwrap_or("").to_owned();
                        sent_clone.lock().unwrap().push(term);
                        json!({ "jsonrpc": "2.0", "id": req["id"], "error": { "code": -32000, "message": "not found" } })
                    }
                    _ => json!({ "jsonrpc": "2.0", "id": req["id"], "result": {} }),
                };
                let wire = encode(0, Kind::Data, &serde_json::to_vec(&reply).unwrap()).unwrap();
                if reader.get_mut().write_all(&wire).is_err() {
                    return;
                }
            }
            match reader.read(&mut buf) {
                Ok(0) | Err(_) => return,
                Ok(n) => decoder.push(&buf[..n]),
            }
        }
    });

    let core = Core::connect(&Endpoint {
        socket: sock,
        session: "test".to_owned(),
    })
    .unwrap();
    test(&core, &sent_calls);
    drop(core);
    server.join().unwrap();
}

#[cfg(unix)]
#[test]
fn daemon_skips_stopped_and_dead_idle_seats_without_ringing_or_escalating() {
    with_empty_core(check_stopped_seats);
}

#[cfg(unix)]
fn check_stopped_seats(core: &orcherd_hc::Core, sent_calls: &std::sync::Mutex<Vec<String>>) {
    use crate::daemon::{RingBackoff, tick_once};
    let mut store = Store::open_in_memory().unwrap();
    let human = Actor::Human { terminal: None };
    let team_id = store
        .apply(
            &human,
            RequestEnvelope::new(Op::Init {
                name: "crew".to_owned(),
                template: Some(TemplateKind::Small),
                goal: Some("Stopped seat quiet".to_owned()),
                workspace_root: "/tmp/crew".to_owned(),
                bootstrap_symlinks: Vec::new(),
                bootstrap_copies: Vec::new(),
            }),
        )
        .unwrap()
        .team_id;

    // `w1` is stopped cleanly (`Address::None`). `w2` has a stale terminal address from a
    // closed tab and no active dispatch. Both receive a team notice.
    let _ = spawn_seat(&mut store, &team_id, "w1", "t1");
    store
        .apply(
            &human,
            RequestEnvelope::new(Op::SeatStop {
                target: "w1".to_owned(),
                reason: Some("done".to_owned()),
            })
            .with_team(&team_id),
        )
        .unwrap();
    store
        .apply(
            &human,
            RequestEnvelope::new(Op::SeatRebind {
                agent: None,
                seat: "w2".to_owned(),
                address: Address::Core {
                    machine: None,
                    terminal: "t-stale".to_owned(),
                },
            })
            .with_team(&team_id),
        )
        .unwrap();
    store
        .apply(
            &human,
            RequestEnvelope::new(Op::Send {
                to: "@workers".to_owned(),
                subject: "Bulletin".to_owned(),
                body: "FYI update".to_owned(),
            })
            .with_team(&team_id),
        )
        .unwrap();

    let mut backoff = RingBackoff::default();
    let delivered = tick_once(&mut store, Some(core), &mut backoff).unwrap();
    assert_eq!(delivered, 0);
    assert!(
        sent_calls.lock().unwrap().is_empty(),
        "daemon must not ring stopped or dead-idle seats: {:?}",
        *sent_calls.lock().unwrap()
    );
    let sup_escalations: Vec<_> = store
        .list_undelivered_inbox(&team_id, "super")
        .unwrap()
        .into_iter()
        .filter(|i| i.kind == InboxKind::Escalation)
        .collect();
    assert!(sup_escalations.is_empty(), "unexpected escalations: {sup_escalations:?}");
}

#[test]
fn warm_seat_turn_ceiling_flags_status_and_recycles_only_idle_free_seats() {
    // 1. wire::Terminal parses `turn` from herdr-core JSON.
    let parsed: Terminal = serde_json::from_value(serde_json::json!({
        "address": "t9",
        "state": "live",
        "turn": 15,
        "status": { "state": "idle" }
    }))
    .unwrap();
    assert_eq!(parsed.turn, Some(15));

    // 2. Recycle decision respects ceiling, role, idle state, --resume, and active dispatch.
    assert_eq!(
        crate::spawn::should_recycle_warm_seat(&parsed, SeatRole::Worker, Some(12), false, false),
        Some(15)
    );
    assert_eq!(
        crate::spawn::should_recycle_warm_seat(&parsed, SeatRole::Worker, Some(20), false, false),
        None
    );
    assert_eq!(
        crate::spawn::should_recycle_warm_seat(&parsed, SeatRole::Worker, None, false, false),
        None
    );
    assert_eq!(
        crate::spawn::should_recycle_warm_seat(&parsed, SeatRole::Worker, Some(12), true, false),
        None,
        "--resume must not recycle"
    );
    assert_eq!(
        crate::spawn::should_recycle_warm_seat(&parsed, SeatRole::Worker, Some(12), false, true),
        None,
        "active dispatch must not recycle"
    );
    assert_eq!(
        crate::spawn::should_recycle_warm_seat(
            &parsed,
            SeatRole::Supervisor,
            Some(12),
            false,
            false
        ),
        None,
        "supervisor seat must never recycle, whatever its turn count (#57)"
    );
    let working = make_terminal("t9", Some("antigravity"), StatusState::Working);
    let working_high = Terminal { turn: Some(30), ..working };
    assert_eq!(
        crate::spawn::should_recycle_warm_seat(
            &working_high,
            SeatRole::Worker,
            Some(12),
            false,
            false
        ),
        None,
        "working seat must not recycle mid-turn"
    );

    // 3. `orcherd status` formatting surfaces turns and `[RECYCLE]` past max_warm_turns.
    let mut store = Store::open_in_memory().unwrap();
    let human = Actor::Human { terminal: None };
    let team_id = store
        .apply(
            &human,
            RequestEnvelope::new(Op::Init {
                name: "small-crew".to_owned(),
                template: Some(TemplateKind::Small),
                goal: None,
                workspace_root: "/tmp/small-crew".to_owned(),
                bootstrap_symlinks: vec![],
                bootstrap_copies: vec![],
            }),
        )
        .unwrap()
        .team_id;
    let mut receipt = store
        .apply(&human, RequestEnvelope::new(Op::Status).with_team(&team_id))
        .unwrap();
    if let ReceiptData::TeamStatus(ref mut proj) = receipt.data {
        proj.max_warm_turns = Some(12);
        proj.seat_turns.insert("w1".to_owned(), 15);
        proj.seat_turns.insert("w2".to_owned(), 4);
    }
    let formatted = crate::output::format_receipt(&receipt, false);
    assert!(formatted.contains("w1 [worker]"), "missing w1 line: {formatted}");
    assert!(formatted.contains("turns=15/12 [RECYCLE]"), "missing recycle tag: {formatted}");
    assert!(formatted.contains("turns=4/12"), "missing w2 turns: {formatted}");
    assert!(!formatted.contains("turns=4/12 [RECYCLE]"), "w2 must not be flagged: {formatted}");
}

/// The supervisor seat (often the human-facing terminal `super`) runs for the whole
/// session, so `max_warm_turns` must neither flag it `[RECYCLE]` nor hang its ceiling
/// over it, while a worker seat past the same ceiling is still flagged (#57).
#[test]
fn supervisor_seat_over_ceiling_prints_no_recycle_tag() {
    let mut store = Store::open_in_memory().unwrap();
    let human = Actor::Human { terminal: None };
    let team_id = store
        .apply(
            &human,
            RequestEnvelope::new(Op::Init {
                name: "sup-ceiling".to_owned(),
                template: Some(TemplateKind::Small),
                goal: None,
                workspace_root: "/tmp/sup-ceiling".to_owned(),
                bootstrap_symlinks: vec![],
                bootstrap_copies: vec![],
            }),
        )
        .unwrap()
        .team_id;
    let mut receipt = store
        .apply(&human, RequestEnvelope::new(Op::Status).with_team(&team_id))
        .unwrap();
    if let ReceiptData::TeamStatus(ref mut proj) = receipt.data {
        assert_eq!(
            proj.seats
                .iter()
                .find(|s| s.name == "super")
                .map(|s| s.role),
            Some(SeatRole::Supervisor),
            "small template must seed a supervisor seat named super"
        );
        proj.max_warm_turns = Some(12);
        proj.seat_turns.insert("super".to_owned(), 20);
        proj.seat_turns.insert("w1".to_owned(), 20);
    }
    let formatted = crate::output::format_receipt(&receipt, false);
    let line_for = |needle: &str| {
        formatted
            .lines()
            .find(|line| line.contains(needle))
            .unwrap_or_else(|| panic!("missing `{needle}` line: {formatted}"))
    };

    let sup_line = line_for("super [supervisor]");
    assert!(
        !sup_line.contains("[RECYCLE]"),
        "supervisor must not be flagged: {sup_line}"
    );
    assert!(
        !sup_line.contains("20/12"),
        "supervisor must not show the ceiling: {sup_line}"
    );
    assert!(
        sup_line.contains("turns=20"),
        "supervisor turn count should still show: {sup_line}"
    );

    let worker_line = line_for("w1 [worker]");
    assert!(
        worker_line.contains("turns=20/12 [RECYCLE]"),
        "worker past the ceiling must still be flagged: {worker_line}"
    );
}

#[test]
fn send_output_names_resolved_team_and_daemon_rings_registered_peer() {
    let mut store = Store::open_in_memory().unwrap();
    let human = Actor::Human { terminal: None };
    let team_id = store
        .apply(
            &human,
            RequestEnvelope::new(Op::Init {
                name: "lvl2".to_owned(),
                template: Some(TemplateKind::Small),
                goal: None,
                workspace_root: "/tmp/lvl2".to_owned(),
                bootstrap_symlinks: vec![],
                bootstrap_copies: vec![],
            }),
        )
        .unwrap()
        .team_id;

    store
        .apply(
            &human,
            RequestEnvelope::new(Op::SeatRegister {
                seat: "m2-dir".to_owned(),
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

    let sent = store
        .apply(
            &human,
            RequestEnvelope::new(Op::Send {
                to: "m2-dir".to_owned(),
                subject: "Status".to_owned(),
                body: "Ready on yeti".to_owned(),
            })
            .with_team(&team_id),
        )
        .unwrap();
    let rendered = crate::output::format_receipt(&sent, false);
    assert!(
        rendered.contains("Sent to [\"m2-dir\"] (team: lvl2, inbox items:"),
        "expected team name in send output, got: {rendered}"
    );

    // Daemon rings the registered peer terminal when any known agent (e.g. claude) is idle in front.
    let tmp = TempDir::new().unwrap();
    let mut sent_terms = Vec::new();
    let mut peer_term = make_terminal("m2/t7", Some("claude"), StatusState::Idle);
    peer_term.status.as_mut().unwrap().app = "claude-code".to_owned();
    let delivered = ring_seat_if_no_daemon_with(
        &mut store,
        tmp.path(),
        &team_id,
        "m2-dir",
        || Some(vec![peer_term.clone()]),
        |req| {
            sent_terms.push(req.terminal.to_owned());
            Ok(Sent {
                started: Some(true),
                status: None,
                turn: 1,
            })
        },
    )
    .unwrap();
    assert!(delivered);
    assert_eq!(sent_terms, vec!["m2/t7".to_owned()]);
}

#[test]
fn a_seat_rebound_to_another_agents_terminal_is_rung_after_rebind_records_that_agent() {
    // #30: `init --template small` records `super` as claude; the user rebinds it to a terminal
    // running antigravity. The daemon only rings a seat whose own agent is in front.
    let mut store = Store::open_in_memory().unwrap();
    let human = Actor::Human { terminal: None };
    let team_id = store
        .apply(
            &human,
            RequestEnvelope::new(Op::Init {
                name: "rebind".to_owned(),
                template: Some(TemplateKind::Small),
                goal: None,
                workspace_root: "/tmp/rebind".to_owned(),
                bootstrap_symlinks: vec![],
                bootstrap_copies: vec![],
            }),
        )
        .unwrap()
        .team_id;
    let rebind = |store: &mut Store, agent: Option<String>| {
        store
            .apply(
                &human,
                RequestEnvelope::new(Op::SeatRebind {
                    seat: "super".to_owned(),
                    address: Address::Core { machine: None, terminal: "t29".to_owned() },
                    agent,
                })
                .with_team(&team_id),
            )
            .unwrap()
    };
    rebind(&mut store, None);
    spawn_seat(&mut store, &team_id, "w1", "t2j");
    store
        .apply(
            &Actor::Seat { team_id: Some(team_id.clone()), seat_name: "w1".to_owned(), terminal: Some("t2j".to_owned()) },
            RequestEnvelope::new(Op::Done {
                task_id: None,
                result: "w1 finished".to_owned(),
                branch: None,
                commit_sha: None,
                outcome: orcherd_core::DoneOutcome::Succeeded,
                force: true,
            })
            .with_team(&team_id),
        )
        .unwrap();

    let super_term = make_terminal("t29", Some("antigravity"), StatusState::Idle);
    let tmp = TempDir::new().unwrap();
    let ring = |store: &mut Store| {
        ring_seat_if_no_daemon_with(
            store,
            tmp.path(),
            &team_id,
            "super",
            || Some(vec![super_term.clone()]),
            |_| Ok(Sent { started: Some(true), status: None, turn: 1 }),
        )
        .unwrap()
    };
    assert!(!ring(&mut store), "a claude seat isn't rung while antigravity is in front");

    let ReceiptData::Seat(seat) = store
        .apply(&human, RequestEnvelope::new(Op::SeatShow { seat: "super".to_owned() }).with_team(&team_id))
        .unwrap()
        .data
    else {
        panic!("expected Seat");
    };
    assert_eq!(seat.agent, "claude");
    let detected = crate::daemon_events::rebind_agent_for(&super_term, &seat, None);
    assert_eq!(detected.as_deref(), Some("antigravity"));
    let claude_term = make_terminal("t29", Some("claude"), StatusState::Idle);
    assert_eq!(
        crate::daemon_events::rebind_agent_for(&claude_term, &seat, None),
        None,
        "matching agent keeps the seat's"
    );

    let ReceiptData::Seat(rebound) = rebind(&mut store, detected).data else {
        panic!("expected Seat");
    };
    assert_eq!(rebound.agent, "antigravity");
    assert!(ring(&mut store), "after rebind records antigravity, the supervisor is rung");
}

#[cfg(unix)]
#[test]
fn supervisor_turnover_preserves_mail_and_rejects_late_delivery() {
    use crate::daemon::{RingBackoff, RingTarget, ring_target, tick_once};
    use orcherd_core::DoorbellOutcome;

    let mut store = Store::open_in_memory().unwrap();
    let human = Actor::Human { terminal: None };
    let tmp = TempDir::new().unwrap();
    let team = store.apply(&human, RequestEnvelope::new(Op::Init {
        name: "turnover".into(),
        template: Some(TemplateKind::Small),
        goal: None,
        workspace_root: tmp.path().display().to_string(),
        bootstrap_symlinks: vec![],
        bootstrap_copies: vec![],
    })).unwrap().team_id;
    let apply = |store: &mut Store, op| {
        store.apply(&human, RequestEnvelope::new(op).with_team(&team)).unwrap()
    };
    let bind = |id: &str| Op::SeatRebind {
        seat: "super".into(),
        address: Address::Core { machine: None, terminal: id.into() },
        agent: Some("antigravity".into()),
    };
    let ReceiptData::Seat(old) = apply(&mut store, bind("t1")).data else { panic!() };
    for subject in ["first", "second"] {
        apply(&mut store, Op::Send {
            to: "super".into(), subject: subject.into(), body: "private".into(),
        });
    }

    let target = |terms| ring_target(&old, "t1", terms, None);
    assert!(matches!(target(None), RingTarget::Retry));
    let shell = [make_terminal("t1", Some("bash"), StatusState::Idle)];
    assert!(matches!(target(Some(&shell)), RingTarget::StaleSupervisor));
    let local = [make_terminal("t1", Some("antigravity"), StatusState::Idle)];
    assert!(matches!(
        ring_target(&old, "remote/t1", Some(&local), None),
        RingTarget::StaleSupervisor
    ));

    with_empty_core(|core, sends| {
        for _ in 0..2 {
            assert_eq!(tick_once(&mut store, Some(core), &mut RingBackoff::default()).unwrap(), 0);
        }
        assert!(sends.lock().unwrap().is_empty());
    });
    let status = apply(&mut store, Op::Status);
    assert!(crate::output::format_receipt(&status, false).contains("WARNING: supervisor super"));
    assert!(crate::output::format_receipt(&status, true).contains("seat rebind super"));
    let ReceiptData::TeamStatus(proj) = status.data else { panic!() };
    let bell = proj.doorbells.iter().find(|d| d.seat_id == old.seat_id).unwrap();
    assert_eq!(bell.outcome, Some(DoorbellOutcome::StaleTarget));
    assert_eq!((bell.attempts, bell.rung_through_seq), (1, 0));
    let pending = store.list_undelivered_inbox(&team, "super").unwrap();
    assert_eq!(pending.len(), 2);

    apply(&mut store, bind("t2"));
    for outcome in [DoorbellOutcome::Confirmed, DoorbellOutcome::StaleTarget] {
        let late = Op::DaemonRecordDoorbell {
            seat: old.seat_id.clone(),
            expected_binding: Some((old.address.clone(), old.agent.clone())),
            rung_through_seq: pending[1].seq,
            outcome,
        };
        assert!(store.apply(&human, RequestEnvelope::new(late).with_team(&team)).is_err());
    }
    assert!(apply(&mut store, Op::Status).next.is_none());
    assert_eq!(store.list_undelivered_inbox(&team, "super").unwrap(), pending);
    assert!(ring_seat_if_no_daemon_with(
        &mut store, tmp.path(), &team, "super",
        || Some(vec![make_terminal("t2", Some("antigravity"), StatusState::Idle)]),
        |send| {
            assert_eq!(send.terminal, "t2");
            assert!(!send.text.contains("private"));
            Ok(Sent { started: Some(true), status: None, turn: 1 })
        },
    ).unwrap());
    assert!(store.list_undelivered_inbox(&team, "super").unwrap().is_empty());
    assert_eq!(store.team_projection(&team).unwrap().unread_counts["super"], 2);
}
