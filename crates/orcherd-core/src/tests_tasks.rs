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
                reviewer: Some("reviewer".to_string()),
                issue_ref: None,
                parent_id: None,
                placement: None,
                budget_minutes: None,
                budget_tokens: None,
                gates: vec![],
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
                include_all: false,
                include_archived: false,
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
            &seat("worker1"),
            RequestEnvelope::new(Op::TaskClaim {
                task_id: t1.task_id.clone(),
                override_wip: false,
            }),
        )
        .unwrap();

    // Claiming a second task fails with a clear WIP error naming t1.
    let err = store
        .apply(
            &seat("worker1"),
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
            &seat("worker1"),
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
                to_seat: "worker1".to_string(),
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
                to_seat: "worker1".to_string(),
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

    // Once worker1 reads its inbox and hands in t1 and t2 (moving them to `review`), worker1 can claim t3 cleanly.
    store
        .apply(
            &seat("worker1"),
            RequestEnvelope::new(Op::InboxRead {
                peek: false,
                seat: None,
                limit: None,
            }),
        )
        .unwrap();
    for tid in [&t1.task_id, &t2.task_id] {
        store
            .apply(
                &seat("worker1"),
                RequestEnvelope::new(Op::Done {
                    task_id: Some(tid.clone()),
                    result: "Done".to_string(),
                    branch: None,
                    commit_sha: None,
                    outcome: DoneOutcome::Succeeded,
                    force: false,
                }),
            )
            .unwrap();
    }
    let ReceiptData::Task(claimed_t3) = store
        .apply(
            &seat("worker1"),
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
    assert_eq!(claimed_t3.assignee_seat.as_deref(), Some("worker1"));
}

#[test]
fn task_list_defaults_to_open_work_and_archive_preserves_queryable_history() {
    let (mut store, _team_id) = init_store();

    let open = create_task(&mut store, "Open work", TaskPriority::P1);
    let mut completed_ids = Vec::new();
    for idx in 0..50 {
        let t = create_task(&mut store, &format!("Done #{idx}"), TaskPriority::P2);
        store
            .apply(
                &seat("super"),
                RequestEnvelope::new(Op::TaskUpdate {
                    task_id: t.task_id.clone(),
                    status: Some(TaskStatus::Completed),
                    priority: None,
                }),
            )
            .unwrap();
        completed_ids.push(t.task_id);
    }

    // Default `task list` returns only open work (omitting all 50 completed tasks).
    let ReceiptData::Tasks(default_list) = store
        .apply(
            &seat("super"),
            RequestEnvelope::new(Op::TaskList {
                status: None,
                ready_only: false,
                include_all: false,
                include_archived: false,
            }),
        )
        .unwrap()
        .data
    else {
        panic!("expected Tasks");
    };
    assert_eq!(default_list.len(), 1);
    assert_eq!(default_list[0].task_id, open.task_id);

    // `--all` and `--status completed` return completed non-archived tasks.
    let ReceiptData::Tasks(all_live) = store
        .apply(
            &seat("super"),
            RequestEnvelope::new(Op::TaskList {
                status: None,
                ready_only: false,
                include_all: true,
                include_archived: false,
            }),
        )
        .unwrap()
        .data
    else {
        panic!("expected Tasks");
    };
    assert_eq!(all_live.len(), 51);

    let ReceiptData::Tasks(only_done) = store
        .apply(
            &seat("super"),
            RequestEnvelope::new(Op::TaskList {
                status: Some(TaskStatus::Completed),
                ready_only: false,
                include_all: false,
                include_archived: false,
            }),
        )
        .unwrap()
        .data
    else {
        panic!("expected Tasks");
    };
    assert_eq!(only_done.len(), 50);

    // Workers cannot archive; supervisor archives finished tasks without touching open ones.
    let denied = store
        .apply(
            &seat("worker1"),
            RequestEnvelope::new(Op::TaskArchive {
                done_before: None,
                limit: None,
            }),
        )
        .unwrap_err();
    assert!(matches!(denied, Error::PermissionDenied(_)), "{denied}");

    let ReceiptData::ArchiveResult { archived_count, .. } = store
        .apply(
            &seat("super"),
            RequestEnvelope::new(Op::TaskArchive {
                done_before: None,
                limit: None,
            }),
        )
        .unwrap()
        .data
    else {
        panic!("expected ArchiveResult");
    };
    assert_eq!(archived_count, 50);

    // Live `status` and `--all` now contain only the open task; `--archived` and `task show`
    // still return the archived records intact.
    let ReceiptData::TeamStatus(proj) = store
        .apply(&human(), RequestEnvelope::new(Op::Status))
        .unwrap()
        .data
    else {
        panic!("expected TeamStatus");
    };
    assert_eq!(proj.tasks.len(), 1);
    assert_eq!(proj.tasks[0].task_id, open.task_id);

    let ReceiptData::Tasks(archived) = store
        .apply(
            &seat("super"),
            RequestEnvelope::new(Op::TaskList {
                status: None,
                ready_only: false,
                include_all: false,
                include_archived: true,
            }),
        )
        .unwrap()
        .data
    else {
        panic!("expected Tasks");
    };
    assert_eq!(archived.len(), 50);
    assert!(archived.iter().all(|t| t.archived_at.is_some()));

    let ReceiptData::Task(shown) = store
        .apply(
            &human(),
            RequestEnvelope::new(Op::TaskShow {
                task_id: completed_ids[0].clone(),
            }),
        )
        .unwrap()
        .data
    else {
        panic!("expected Task");
    };
    assert!(shown.archived_at.is_some());
}

#[test]
fn bulletin_list_tracks_seat_cursor_and_archives_without_deleting() {
    let (mut store, _team_id) = init_store();

    for i in 1..=3 {
        store
            .apply(
                &seat("super"),
                RequestEnvelope::new(Op::BulletinPost {
                    subject: Some(format!("Update {i}")),
                    body: format!("Body {i}"),
                    mentions: vec![],
                    reply_to: None,
                    kind: None,
                }),
            )
            .unwrap();
    }

    // Seat's first `bulletin list` sees all 3 posts and advances its cursor.
    let first = store
        .apply(
            &seat("worker1"),
            RequestEnvelope::new(Op::BulletinList {
                after_seq: None,
                limit: None,
                include_all: false,
                include_archived: false,
                peek: false,
            }),
        )
        .unwrap();
    let ReceiptData::Posts(p1) = first.data else { panic!("expected Posts") };
    assert_eq!(p1.len(), 3);
    assert!(first.next.is_none());

    // Post #4 arrives; seat's second `bulletin list` returns only #4 and reports 3 earlier posts.
    store
        .apply(
            &seat("super"),
            RequestEnvelope::new(Op::BulletinPost {
                subject: Some("Update 4".to_string()),
                body: "Body 4".to_string(),
                mentions: vec![],
                reply_to: None,
                kind: None,
            }),
        )
        .unwrap();
    let second = store
        .apply(
            &seat("worker1"),
            RequestEnvelope::new(Op::BulletinList {
                after_seq: None,
                limit: None,
                include_all: false,
                include_archived: false,
                peek: true,
            }),
        )
        .unwrap();
    let ReceiptData::Posts(p2) = second.data else { panic!("expected Posts") };
    assert_eq!(p2.len(), 1);
    assert_eq!(p2[0].subject, "Update 4");
    assert!(
        second.next.as_deref().is_some_and(|n| n.contains("3 earlier post(s)")),
        "expected earlier-post count hint, got: {:?}",
        second.next
    );

    // Because `peek: true` was used, reading again still sees Update 4.
    let third = store
        .apply(
            &seat("worker1"),
            RequestEnvelope::new(Op::BulletinList {
                after_seq: None,
                limit: None,
                include_all: false,
                include_archived: false,
                peek: false,
            }),
        )
        .unwrap();
    let ReceiptData::Posts(p3) = third.data else { panic!("expected Posts") };
    assert_eq!(p3.len(), 1);

    // Archive all 4 posts; live reads return empty while `--archived` retains all 4.
    let ReceiptData::ArchiveResult { archived_count, .. } = store
        .apply(
            &seat("super"),
            RequestEnvelope::new(Op::BulletinArchive {
                before: None,
                limit: None,
            }),
        )
        .unwrap()
        .data
    else {
        panic!("expected ArchiveResult");
    };
    assert_eq!(archived_count, 4);

    let ReceiptData::Posts(live_after) = store
        .apply(
            &human(),
            RequestEnvelope::new(Op::BulletinList {
                after_seq: None,
                limit: None,
                include_all: false,
                include_archived: false,
                peek: false,
            }),
        )
        .unwrap()
        .data
    else {
        panic!("expected Posts");
    };
    assert!(live_after.is_empty());

    let ReceiptData::Posts(archived_posts) = store
        .apply(
            &human(),
            RequestEnvelope::new(Op::BulletinList {
                after_seq: None,
                limit: None,
                include_all: false,
                include_archived: true,
                peek: false,
            }),
        )
        .unwrap()
        .data
    else {
        panic!("expected Posts");
    };
    assert_eq!(archived_posts.len(), 4);
    assert!(archived_posts.iter().all(|p| p.archived_at.is_some()));
}

#[test]
fn budgeted_task_renders_stop_rule_in_inbox_flags_overrun_in_status_and_supports_partial_done() {
    let (mut store, team_id) = init_store();

    let ReceiptData::Task(task) = store
        .apply(
            &seat("super"),
            RequestEnvelope::new(Op::TaskCreate {
                title: Some("First slice".to_string()),
                spec: "Refactor parser cleanly.".to_string(),
                priority: TaskPriority::P1,
                deps: vec![],
                assign: Some("worker1".to_string()),
                reviewer: Some("reviewer".to_string()),
                issue_ref: None,
                parent_id: None,
                placement: None,
                budget_minutes: Some(15),
                budget_tokens: Some(40_000),
                gates: vec![],
            }),
        )
        .unwrap()
        .data
    else {
        panic!("expected Task");
    };
    assert_eq!(task.budget_minutes, Some(15));
    assert_eq!(task.budget_tokens, Some(40_000));

    // Assigned inbox brief must include the budget and stop rule with `--outcome partial`.
    let z1_inbox = store.list_undelivered_inbox(&team_id, "worker1").unwrap();
    assert_eq!(z1_inbox.len(), 1);
    assert!(
        z1_inbox[0].body.contains("15 min / 40000 tokens")
            && z1_inbox[0].body.contains("--outcome partial")
            && z1_inbox[0].body.contains("do not start a new slice"),
        "expected budget & stop rule in inbox brief, got:\n{}",
        z1_inbox[0].body
    );

    // Claiming sets `started_at`. Backdating `started_at` by 25 minutes surfaces an overrun in `status`.
    store
        .apply(
            &seat("worker1"),
            RequestEnvelope::new(Op::TaskClaim {
                task_id: task.task_id.clone(),
                override_wip: false,
            }),
        )
        .unwrap();
    store
        .connection()
        .execute(
            "UPDATE tasks SET started_at = '2026-01-01T00:00:00Z' WHERE task_id = ?1",
            [&task.task_id],
        )
        .unwrap();

    let ReceiptData::TeamStatus(proj) = store
        .apply(&human(), RequestEnvelope::new(Op::Status))
        .unwrap()
        .data
    else {
        panic!("expected TeamStatus");
    };
    assert_eq!(proj.budget_overruns.len(), 1);
    assert_eq!(proj.budget_overruns[0].task_id, task.task_id);
    assert_eq!(proj.budget_overruns[0].budget_minutes, 15);
    assert!(proj.budget_overruns[0].elapsed_minutes > 15);

    // Daemon budget_overrun escalation notifies supervisor once without killing the task.
    for _ in 0..2 {
        store
            .apply(
                &human(),
                RequestEnvelope::new(Op::DaemonEscalate {
                    seat: "worker1".to_string(),
                    dispatch_id: Some(task.task_id.clone()),
                    stop_reason: "budget_overrun".to_string(),
                    detail: "Exceeded 15m budget".to_string(),
                }),
            )
            .unwrap();
    }
    let sup_escalations: Vec<_> = store
        .list_undelivered_inbox(&team_id, "super")
        .unwrap()
        .into_iter()
        .filter(|i| i.kind == crate::InboxKind::Escalation)
        .collect();
    assert_eq!(sup_escalations.len(), 1, "budget overrun should dedup to 1 supervisor notice");

    // Worker stops at budget with `done --outcome partial`: moves task to `blocked` and wakes supervisor.
    let ReceiptData::DoneResult { task: after_partial, .. } = store
        .apply(
            &seat("worker1"),
            RequestEnvelope::new(Op::Done {
                task_id: Some(task.task_id.clone()),
                result: "Completed lexer split; parser next.".to_string(),
                branch: Some("orcherd/worker1".to_string()),
                commit_sha: Some("abc1234".to_string()),
                outcome: DoneOutcome::Partial,
                force: false,
            }),
        )
        .unwrap()
        .data
    else {
        panic!("expected DoneResult");
    };
    assert_eq!(after_partial.status, TaskStatus::Blocked);
    let sup_done: Vec<_> = store
        .list_undelivered_inbox(&team_id, "super")
        .unwrap()
        .into_iter()
        .filter(|i| i.kind == crate::InboxKind::WorkerDone && i.subject.contains("partial"))
        .collect();
    assert_eq!(sup_done.len(), 1);
}

#[test]
fn done_refuses_when_caller_has_unread_supervisor_messages_unless_forced() {
    let (mut store, _team_id) = init_store();
    let task = create_task(&mut store, "Cut A", TaskPriority::P1);
    store
        .apply(
            &seat("worker1"),
            RequestEnvelope::new(Op::TaskClaim {
                task_id: task.task_id.clone(),
                override_wip: false,
            }),
        )
        .unwrap();

    // Supervisor sends a follow-up instruction to `worker1` mid-task.
    store
        .apply(
            &seat("super"),
            RequestEnvelope::new(Op::Send {
                to: "worker1".to_string(),
                subject: "Hold up".to_string(),
                body: "Adjust the opening timing before submitting.".to_string(),
            }),
        )
        .unwrap();

    // `done` without `--force` is refused while the supervisor message is unread.
    let err = store
        .apply(
            &seat("worker1"),
            RequestEnvelope::new(Op::Done {
                task_id: Some(task.task_id.clone()),
                result: "Stale build".to_string(),
                branch: None,
                commit_sha: None,
                outcome: DoneOutcome::Succeeded,
                force: false,
            }),
        )
        .unwrap_err();
    let msg = err.to_string();
    assert!(
        msg.contains("1 unread message(s) from super")
            && msg.contains("orcherd inbox")
            && msg.contains("--force"),
        "{msg}"
    );

    // Reading inbox clears the guard so `done` succeeds cleanly.
    store
        .apply(
            &seat("worker1"),
            RequestEnvelope::new(Op::InboxRead {
                peek: false,
                seat: None,
                limit: None,
            }),
        )
        .unwrap();
    let ReceiptData::DoneResult { task: done_task, .. } = store
        .apply(
            &seat("worker1"),
            RequestEnvelope::new(Op::Done {
                task_id: Some(task.task_id.clone()),
                result: "Updated build".to_string(),
                branch: None,
                commit_sha: None,
                outcome: DoneOutcome::Succeeded,
                force: false,
            }),
        )
        .unwrap()
        .data
    else {
        panic!("expected DoneResult");
    };
    assert_eq!(done_task.status, TaskStatus::Review);

    // Another unread message can be intentionally bypassed with `--force`.
    let t2 = create_task(&mut store, "Cut B", TaskPriority::P1);
    store
        .apply(
            &seat("worker1"),
            RequestEnvelope::new(Op::TaskClaim {
                task_id: t2.task_id.clone(),
                override_wip: false,
            }),
        )
        .unwrap();
    store
        .apply(
            &human(),
            RequestEnvelope::new(Op::Send {
                to: "worker1".to_string(),
                subject: "FYI".to_string(),
                body: "Non-blocking note".to_string(),
            }),
        )
        .unwrap();
    let ReceiptData::DoneResult { task: forced, .. } = store
        .apply(
            &seat("worker1"),
            RequestEnvelope::new(Op::Done {
                task_id: Some(t2.task_id),
                result: "Forced submit".to_string(),
                branch: None,
                commit_sha: None,
                outcome: DoneOutcome::Succeeded,
                force: true,
            }),
        )
        .unwrap()
        .data
    else {
        panic!("expected DoneResult");
    };
    assert_eq!(forced.status, TaskStatus::Review);
}

#[test]
fn fix_verdict_then_freeze_and_unfreeze_keeps_task_in_progress_and_refuses_stale_pass() {
    use crate::VerdictKind;

    let (mut store, team_id) = init_store();
    let task = create_task(&mut store, "S7 #6", TaskPriority::P0);
    store
        .apply(
            &seat("worker1"),
            RequestEnvelope::new(Op::TaskClaim {
                task_id: task.task_id.clone(),
                override_wip: false,
            }),
        )
        .unwrap();

    // Two review FIX rounds move the task back to `in_progress` with review_round = 2.
    for round in 1..=2 {
        store
            .apply(
                &seat("worker1"),
                RequestEnvelope::new(Op::Done {
                    task_id: Some(task.task_id.clone()),
                    result: format!("Attempt {round}"),
                    branch: None,
                    commit_sha: None,
                    outcome: DoneOutcome::Succeeded,
                    force: false,
                }),
            )
            .unwrap();
        store
            .apply(
                &seat("reviewer"),
                RequestEnvelope::new(Op::Verdict {
                    task_id: task.task_id.clone(),
                    verdict: VerdictKind::Fix,
                    body: format!("Fix round {round}"),
                    commit_sha: None,
                }),
            )
            .unwrap();
    }

    // Accidental freeze + unfreeze mid-FIX-round must NEVER transition the task to `completed`.
    store
        .apply(
            &seat("super"),
            RequestEnvelope::new(Op::Freeze {
                reason: "accidental freeze".to_string(),
            }),
        )
        .unwrap();
    store
        .apply(&seat("super"), RequestEnvelope::new(Op::Unfreeze))
        .unwrap();

    let ReceiptData::Task(after_unfreeze) = store
        .apply(
            &human(),
            RequestEnvelope::new(Op::TaskShow {
                task_id: task.task_id.clone(),
            }),
        )
        .unwrap()
        .data
    else {
        panic!("expected Task");
    };
    assert_eq!(after_unfreeze.status, TaskStatus::InProgress);
    assert_eq!(after_unfreeze.review_round, 2);
    assert!(!after_unfreeze.passed_verdict);

    // Assignee has an unread unfreeze notice so the daemon re-rings it.
    let z1_unread = store.list_undelivered_inbox(&team_id, "worker1").unwrap();
    assert!(
        z1_unread.iter().any(|i| i.subject.contains("unfrozen")),
        "expected unfreeze notice to re-ring assignee: {z1_unread:?}"
    );

    // A stale/premature `verdict pass` before a fresh `done` MUST be refused.
    let err = store
        .apply(
            &seat("reviewer"),
            RequestEnvelope::new(Op::Verdict {
                task_id: task.task_id.clone(),
                verdict: VerdictKind::Pass,
                body: "Stale pass".to_string(),
                commit_sha: None,
            }),
        )
        .unwrap_err();
    assert!(err.to_string().contains("expected `review`"), "{err}");

    let ReceiptData::Task(still_in_progress) = store
        .apply(
            &human(),
            RequestEnvelope::new(Op::TaskShow {
                task_id: task.task_id,
            }),
        )
        .unwrap()
        .data
    else {
        panic!("expected Task");
    };
    assert_eq!(still_in_progress.status, TaskStatus::InProgress);
}
