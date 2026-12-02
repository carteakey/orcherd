//! Tests for task priorities, next-ready selection, and per-seat WIP limits (#3).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::{
    Actor, DoneOutcome, Error, Op, ReceiptData, RequestEnvelope, Store, Task, TaskPriority,
    TaskStatus, TemplateKind,
};

fn human() -> Actor {
    Actor::Human {
        terminal: Some("t0".to_string()),
    }
}

fn seat(name: &str) -> Actor {
    Actor::Seat {
        team_id: None,
        seat_name: name.to_string(),
        terminal: Some(format!("t-{name}")),
    }
}

fn init_store() -> (Store, String) {
    let mut store = Store::open_in_memory().unwrap();
    let team_id = store
        .apply(
            &human(),
            RequestEnvelope::new(Op::Init {
                name: "prio-crew".to_string(),
                template: Some(TemplateKind::ReviewCrew),
                goal: Some("Priority and WIP".to_string()),
                workspace_root: "/tmp/prio".to_string(),
                bootstrap_symlinks: vec![],
                bootstrap_copies: vec![],
            }),
        )
        .unwrap()
        .team_id;
    (store, team_id)
}

fn create_task(store: &mut Store, title: &str, priority: TaskPriority) -> Task {
    let ReceiptData::Task(task) = store
        .apply(
            &seat("super"),
            RequestEnvelope::new(Op::TaskCreate {
                title: Some(title.to_string()),
                spec: format!("Spec for {title}"),
                priority,
                deps: vec![],
                assign: None,
                reviewer: Some("vicesuper".to_string()),
                issue_ref: None,
                parent_id: None,
                placement: None,
            }),
        )
        .unwrap()
        .data
    else {
        panic!("expected Task");
    };
    *task
}

#[test]
fn tasks_sort_by_priority_then_age_and_status_names_next_ready_task() {
    let (mut store, _team_id) = init_store();

    let low = create_task(&mut store, "Low P3", TaskPriority::P3);
    let mid_older = create_task(&mut store, "Mid P2 older", TaskPriority::P2);
    let mid_newer = create_task(&mut store, "Mid P2 newer", TaskPriority::P2);
    let urgent = create_task(&mut store, "Urgent P0", TaskPriority::P0);
    let high = create_task(&mut store, "High P1", TaskPriority::P1);

    // `task list --ready` orders P0, P1, P2 (older before newer), P3.
    let ReceiptData::Tasks(ready) = store
        .apply(
            &seat("super"),
            RequestEnvelope::new(Op::TaskList {
                status: None,
                ready_only: true,
            }),
        )
        .unwrap()
        .data
    else {
        panic!("expected Tasks");
    };
    let ready_ids: Vec<&str> = ready.iter().map(|t| t.task_id.as_str()).collect();
    assert_eq!(
        ready_ids,
        vec![
            urgent.task_id.as_str(),
            high.task_id.as_str(),
            mid_older.task_id.as_str(),
            mid_newer.task_id.as_str(),
            low.task_id.as_str(),
        ]
    );

    // `status` shares the same ordering and names the highest-priority ready task.
    let ReceiptData::TeamStatus(proj) = store
        .apply(&human(), RequestEnvelope::new(Op::Status))
        .unwrap()
        .data
    else {
        panic!("expected TeamStatus");
    };
    assert_eq!(proj.next_ready_task.as_deref(), Some(urgent.task_id.as_str()));
    assert_eq!(
        proj.tasks.iter().map(|t| t.task_id.as_str()).collect::<Vec<_>>(),
        ready_ids
    );

    // Reprioritizing `low` to P0 via `task update --priority` works even while frozen.
    store
        .apply(
            &seat("super"),
            RequestEnvelope::new(Op::Freeze {
                reason: "triage".to_string(),
            }),
        )
        .unwrap();
    let ReceiptData::Task(promoted) = store
        .apply(
            &seat("super"),
            RequestEnvelope::new(Op::TaskUpdate {
                task_id: low.task_id.clone(),
                status: None,
                priority: Some(TaskPriority::P0),
            }),
        )
        .unwrap()
        .data
    else {
        panic!("expected Task");
    };
    assert_eq!(promoted.priority, TaskPriority::P0);
    assert_eq!(promoted.status, TaskStatus::Ready);

    // `low` was created earlier than `urgent`, so at equal P0 it now sorts first.
    let ReceiptData::TeamStatus(proj_after) = store
        .apply(&human(), RequestEnvelope::new(Op::Status))
        .unwrap()
        .data
    else {
        panic!("expected TeamStatus");
    };
    assert_eq!(proj_after.next_ready_task.as_deref(), Some(low.task_id.as_str()));
}

#[test]
fn per_seat_wip_limit_blocks_second_active_task_and_audits_supervisor_override() {
    let (mut store, _team_id) = init_store();

    let t1 = create_task(&mut store, "First slice", TaskPriority::P1);
    let t2 = create_task(&mut store, "Second slice", TaskPriority::P1);
    let t3 = create_task(&mut store, "Third slice", TaskPriority::P2);

    // Worker claims first task cleanly.
    store
        .apply(
            &seat("zcode1"),
            RequestEnvelope::new(Op::TaskClaim {
                task_id: t1.task_id.clone(),
                override_wip: false,
            }),
        )
        .unwrap();

    // Claiming a second task fails with a clear WIP error naming t1.
    let err = store
        .apply(
            &seat("zcode1"),
            RequestEnvelope::new(Op::TaskClaim {
                task_id: t2.task_id.clone(),
                override_wip: false,
            }),
        )
        .unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("WIP limit") && msg.contains(&t1.task_id), "{msg}");

    // Worker cannot pass `--override` to bypass its own WIP limit.
    let denied = store
        .apply(
            &seat("zcode1"),
            RequestEnvelope::new(Op::TaskClaim {
                task_id: t2.task_id.clone(),
                override_wip: true,
            }),
        )
        .unwrap_err();
    assert!(matches!(denied, Error::PermissionDenied(_)), "{denied}");

    // Supervisor assign without `--override` also fails against WIP limit.
    let assign_err = store
        .apply(
            &seat("super"),
            RequestEnvelope::new(Op::TaskAssign {
                task_id: t2.task_id.clone(),
                to_seat: "zcode1".to_string(),
                reviewer: None,
                spec: None,
                override_wip: false,
            }),
        )
        .unwrap_err();
    assert!(assign_err.to_string().contains("WIP limit"), "{assign_err}");

    // Supervisor assign WITH `--override` succeeds and is recorded in the audit log.
    store
        .apply(
            &seat("super"),
            RequestEnvelope::new(Op::TaskAssign {
                task_id: t2.task_id.clone(),
                to_seat: "zcode1".to_string(),
                reviewer: None,
                spec: None,
                override_wip: true,
            }),
        )
        .unwrap();

    let ReceiptData::Audit(audit_rows) = store
        .apply(
            &human(),
            RequestEnvelope::new(Op::AuditLog { limit: Some(10) }),
        )
        .unwrap()
        .data
    else {
        panic!("expected Audit");
    };
    let override_row = audit_rows
        .iter()
        .find(|r| r.op == "task_assign" && r.ref_id.as_deref() == Some(t2.task_id.as_str()))
        .expect("audited task_assign row");
    assert!(
        override_row.detail_json.contains("\"wip_override\":true")
            && override_row.detail_json.contains(&t1.task_id),
        "expected audited wip_override detail, got: {}",
        override_row.detail_json
    );

    // Once zcode1 hands in t1 and t2 (moving them to `review`), zcode1 can claim t3 cleanly.
    for tid in [&t1.task_id, &t2.task_id] {
        store
            .apply(
                &seat("zcode1"),
                RequestEnvelope::new(Op::Done {
                    task_id: Some(tid.clone()),
                    result: "Done".to_string(),
                    branch: None,
                    commit_sha: None,
                    outcome: DoneOutcome::Succeeded,
                }),
            )
            .unwrap();
    }
    let ReceiptData::Task(claimed_t3) = store
        .apply(
            &seat("zcode1"),
            RequestEnvelope::new(Op::TaskClaim {
                task_id: t3.task_id.clone(),
                override_wip: false,
            }),
        )
        .unwrap()
        .data
    else {
        panic!("expected Task");
    };
    assert_eq!(claimed_t3.status, TaskStatus::InProgress);
    assert_eq!(claimed_t3.assignee_seat.as_deref(), Some("zcode1"));
}
