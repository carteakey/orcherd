//! Table-driven regression tests for unified dependency guards across `spawn --task`,
//! `retry` (`--retry-of`), and `claim`, and explicit `task reopen` vs `task update` lifecycle
//! separation (`REPO-REVIEW.md#P1-4`, `REPO-REVIEW.md#P1-5`).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use rusqlite::params;

use crate::{
    Actor, DoneOutcome, Error, InboxKind, Op, ReceiptData, RequestEnvelope, Store, Task,
    TaskPriority, TaskStatus, TemplateKind, VerdictKind,
};

fn human() -> Actor {
    Actor::Human { terminal: None }
}

fn seat(name: &str) -> Actor {
    Actor::Seat {
        seat_name: name.to_string(),
        team_id: None,
        terminal: None,
    }
}

fn init_team() -> (Store, String) {
    let mut store = Store::open_in_memory().unwrap();
    let receipt = store
        .apply(
            &human(),
            RequestEnvelope::new(Op::Init {
                name: "deps-reopen".to_string(),
                template: Some(TemplateKind::ReviewCrew),
                goal: Some("Guard deps and reopen".to_string()),
                workspace_root: "/tmp/orcherd-deps-reopen".to_string(),
                bootstrap_symlinks: vec![],
                bootstrap_copies: vec![],
            }),
        )
        .unwrap();
    (store, receipt.team_id)
}

fn create_task(
    store: &mut Store,
    title: &str,
    deps: Vec<String>,
    assign: Option<&str>,
    reviewer: Option<&str>,
) -> Task {
    let ReceiptData::Task(task) = store
        .apply(
            &seat("super"),
            RequestEnvelope::new(Op::TaskCreate {
                title: Some(title.to_string()),
                spec: format!("Spec for {title}"),
                priority: TaskPriority::P2,
                deps,
                assign: assign.map(str::to_string),
                reviewer: reviewer.map(str::to_string),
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
        panic!("expected Task receipt");
    };
    *task
}

fn spawn_task_op(seat_name: &str, task_id: Option<String>, retry_of: Option<String>) -> Op {
    Op::SpawnPrepare {
        seat: seat_name.to_string(),
        role: None,
        agent: Some("antigravity".to_string()),
        model: None,
        account: None,
        effort: None,
        worktree_path: None,
        branch: None,
        machine: None,
        task_id,
        spec: None,
        title: None,
        keep_open: None,
        resume_session: None,
        retry_of,
    }
}

fn show_task(store: &mut Store, task_id: &str) -> Task {
    let ReceiptData::Task(task) = store
        .apply(
            &human(),
            RequestEnvelope::new(Op::TaskShow {
                task_id: task_id.to_string(),
            }),
        )
        .unwrap()
        .data
    else {
        panic!("expected Task receipt");
    };
    *task
}

fn dispatch_count_for_task(store: &Store, task_id: &str) -> i64 {
    store
        .connection()
        .query_row(
            "SELECT COUNT(*) FROM dispatches WHERE task_id = ?1",
            params![task_id],
            |row| row.get(0),
        )
        .unwrap()
}

fn inbox_count_for_seat(store: &Store, team_id: &str, seat_name: &str) -> i64 {
    store
        .connection()
        .query_row(
            "SELECT COUNT(*) FROM inbox WHERE team_id = ?1 AND to_seat = ?2",
            params![team_id, seat_name],
            |row| row.get(0),
        )
        .unwrap()
}

#[test]
fn table_driven_dependency_guard_blocks_spawn_claim_and_active_update_across_all_non_completed_prereq_states()
 {
    let non_completed_states = [
        TaskStatus::Pending,
        TaskStatus::Ready,
        TaskStatus::Assigned,
        TaskStatus::InProgress,
        TaskStatus::Blocked,
        TaskStatus::Review,
        TaskStatus::Failed,
        TaskStatus::Cancelled,
    ];

    for prereq_state in non_completed_states {
        let (mut store, team_id) = init_team();

        let prereq = if prereq_state == TaskStatus::Pending {
            let root = create_task(&mut store, "Root", vec![], None, None);
            create_task(&mut store, "Prereq", vec![root.task_id], None, None)
        } else {
            let t = create_task(&mut store, "Prereq", vec![], None, None);
            if prereq_state != TaskStatus::Ready {
                store
                    .apply(
                        &seat("super"),
                        RequestEnvelope::new(Op::TaskUpdate {
                            task_id: t.task_id.clone(),
                            status: Some(prereq_state),
                            priority: None,
                        }),
                    )
                    .unwrap();
            }
            show_task(&mut store, &t.task_id)
        };
        assert_eq!(prereq.status, prereq_state);

        let dependent = create_task(
            &mut store,
            "Dependent",
            vec![prereq.task_id.clone()],
            None,
            None,
        );
        assert_eq!(dependent.status, TaskStatus::Pending);

        let w1_inbox_before = inbox_count_for_seat(&store, &team_id, "worker1");

        // 1. `spawn --task <dependent>` fails and creates zero dispatches or inbox items.
        let spawn_err = store
            .apply(
                &seat("super"),
                RequestEnvelope::new(spawn_task_op(
                    "worker1",
                    Some(dependent.task_id.clone()),
                    None,
                )),
            )
            .unwrap_err();
        let spawn_msg = spawn_err.to_string();
        assert!(
            matches!(spawn_err, Error::Validation(_))
                && spawn_msg.contains(&prereq.task_id)
                && spawn_msg.contains(prereq_state.as_str()),
            "prereq={prereq_state}: unexpected spawn error: {spawn_msg}"
        );

        let after_spawn = show_task(&mut store, &dependent.task_id);
        assert_eq!(after_spawn.status, TaskStatus::Pending);
        assert_eq!(after_spawn.assignee_seat, None);
        assert_eq!(after_spawn.started_at, None);
        assert_eq!(dispatch_count_for_task(&store, &dependent.task_id), 0);
        assert_eq!(
            inbox_count_for_seat(&store, &team_id, "worker1"),
            w1_inbox_before,
            "refused spawn must not even write a standing-brief or dispatch inbox item"
        );

        // 2. `task claim <dependent>` fails with the same dependency guard.
        let claim_err = store
            .apply(
                &seat("worker1"),
                RequestEnvelope::new(Op::TaskClaim {
                    task_id: dependent.task_id.clone(),
                    override_wip: false,
                }),
            )
            .unwrap_err();
        let claim_msg = claim_err.to_string();
        assert!(
            matches!(claim_err, Error::Validation(_))
                && claim_msg.contains(&prereq.task_id)
                && claim_msg.contains(prereq_state.as_str()),
            "prereq={prereq_state}: unexpected claim error: {claim_msg}"
        );
        assert_eq!(
            show_task(&mut store, &dependent.task_id).status,
            TaskStatus::Pending
        );
        assert_eq!(dispatch_count_for_task(&store, &dependent.task_id), 0);
        assert_eq!(
            inbox_count_for_seat(&store, &team_id, "worker1"),
            w1_inbox_before
        );

        // 3. `task update --status ready|assigned|in_progress` cannot bypass unfinished deps.
        for active_status in [
            TaskStatus::Ready,
            TaskStatus::Assigned,
            TaskStatus::InProgress,
        ] {
            let upd_err = store
                .apply(
                    &seat("super"),
                    RequestEnvelope::new(Op::TaskUpdate {
                        task_id: dependent.task_id.clone(),
                        status: Some(active_status),
                        priority: None,
                    }),
                )
                .unwrap_err();
            assert!(
                matches!(upd_err, Error::Validation(_))
                    && upd_err.to_string().contains(&prereq.task_id),
                "prereq={prereq_state}, target={active_status}: unexpected update error: {upd_err}"
            );
            assert_eq!(
                show_task(&mut store, &dependent.task_id).status,
                TaskStatus::Pending
            );
        }

        // 4. Priority-only `task update` remains allowed while pending without changing status.
        let ReceiptData::Task(reprioritized) = store
            .apply(
                &seat("super"),
                RequestEnvelope::new(Op::TaskUpdate {
                    task_id: dependent.task_id.clone(),
                    status: None,
                    priority: Some(TaskPriority::P0),
                }),
            )
            .unwrap()
            .data
        else {
            panic!("expected Task");
        };
        assert_eq!(reprioritized.priority, TaskPriority::P0);
        assert_eq!(reprioritized.status, TaskStatus::Pending);
    }
}

#[test]
fn retry_and_claim_recheck_dependencies_when_prerequisite_is_reopened() {
    let (mut store, team_id) = init_team();

    let prereq = create_task(&mut store, "Prereq", vec![], Some("worker2"), None);
    let dep_for_retry = create_task(
        &mut store,
        "Retry dependent",
        vec![prereq.task_id.clone()],
        None,
        None,
    );
    let dep_for_claim = create_task(
        &mut store,
        "Claim dependent",
        vec![prereq.task_id.clone()],
        None,
        None,
    );
    assert_eq!(dep_for_retry.status, TaskStatus::Pending);
    assert_eq!(dep_for_claim.status, TaskStatus::Pending);

    // Complete prerequisite so both dependents unblock to `ready`.
    store
        .apply(
            &seat("worker2"),
            RequestEnvelope::new(Op::Done {
                task_id: Some(prereq.task_id.clone()),
                result: "Prereq done".to_string(),
                branch: None,
                commit_sha: None,
                outcome: DoneOutcome::Succeeded,
                force: false,
            }),
        )
        .unwrap();
    assert_eq!(
        show_task(&mut store, &dep_for_retry.task_id).status,
        TaskStatus::Ready
    );
    assert_eq!(
        show_task(&mut store, &dep_for_claim.task_id).status,
        TaskStatus::Ready
    );

    // Start `dep_for_retry`, then simulate a dispatch crash so it becomes eligible for `--retry-of`.
    let ReceiptData::SpawnPrepared {
        dispatch: Some(first_disp),
        ..
    } = store
        .apply(
            &seat("super"),
            RequestEnvelope::new(spawn_task_op(
                "worker1",
                Some(dep_for_retry.task_id.clone()),
                None,
            )),
        )
        .unwrap()
        .data
    else {
        panic!("expected SpawnPrepared with dispatch");
    };
    store
        .apply(
            &human(),
            RequestEnvelope::new(Op::DaemonEscalate {
                seat: "worker1".to_string(),
                dispatch_id: Some(first_disp.dispatch_id.clone()),
                stop_reason: "exited".to_string(),
                detail: "exit 1".to_string(),
            }),
        )
        .unwrap();

    // Now reopen the prerequisite! Neither retry nor claim may start dependents while prereq is open.
    store
        .apply(
            &seat("super"),
            RequestEnvelope::new(Op::TaskReopen {
                task: prereq.task_id.clone(),
                spec: "Fix regression in prereq".to_string(),
            }),
        )
        .unwrap();
    assert_eq!(
        show_task(&mut store, &prereq.task_id).status,
        TaskStatus::Assigned
    );

    let dispatches_before = dispatch_count_for_task(&store, &dep_for_retry.task_id);
    let w1_inbox_before = inbox_count_for_seat(&store, &team_id, "worker1");

    // Retry via `--retry-of` only.
    let retry_only_err = store
        .apply(
            &seat("super"),
            RequestEnvelope::new(spawn_task_op(
                "worker1",
                None,
                Some(first_disp.dispatch_id.clone()),
            )),
        )
        .unwrap_err();
    assert!(
        matches!(retry_only_err, Error::Validation(_))
            && retry_only_err.to_string().contains(&prereq.task_id)
            && retry_only_err.to_string().contains("assigned"),
        "unexpected retry error: {retry_only_err}"
    );
    assert_eq!(
        dispatch_count_for_task(&store, &dep_for_retry.task_id),
        dispatches_before
    );
    assert_eq!(
        inbox_count_for_seat(&store, &team_id, "worker1"),
        w1_inbox_before
    );

    // Retry via `--task` + `--retry-of`.
    let retry_with_task_err = store
        .apply(
            &seat("super"),
            RequestEnvelope::new(spawn_task_op(
                "worker1",
                Some(dep_for_retry.task_id.clone()),
                Some(first_disp.dispatch_id.clone()),
            )),
        )
        .unwrap_err();
    assert!(
        matches!(retry_with_task_err, Error::Validation(_))
            && retry_with_task_err.to_string().contains(&prereq.task_id),
        "unexpected retry-with-task error: {retry_with_task_err}"
    );
    assert_eq!(
        dispatch_count_for_task(&store, &dep_for_retry.task_id),
        dispatches_before
    );
    assert_eq!(
        inbox_count_for_seat(&store, &team_id, "worker1"),
        w1_inbox_before
    );

    // Claiming `dep_for_claim` (even though its status is `ready`) is also refused while prereq is open.
    let claim_err = store
        .apply(
            &seat("worker3"),
            RequestEnvelope::new(Op::TaskClaim {
                task_id: dep_for_claim.task_id.clone(),
                override_wip: false,
            }),
        )
        .unwrap_err();
    assert!(
        matches!(claim_err, Error::Validation(_))
            && claim_err.to_string().contains(&prereq.task_id),
        "unexpected claim error: {claim_err}"
    );
    assert_eq!(
        show_task(&mut store, &dep_for_claim.task_id).status,
        TaskStatus::Ready
    );

    // Complete prerequisite again -> retry and claim both succeed.
    store
        .apply(
            &seat("worker2"),
            RequestEnvelope::new(Op::Done {
                task_id: Some(prereq.task_id),
                result: "Prereq fixed".to_string(),
                branch: None,
                commit_sha: None,
                outcome: DoneOutcome::Succeeded,
                force: true,
            }),
        )
        .unwrap();

    let ReceiptData::SpawnPrepared {
        dispatch: Some(retry_disp),
        ..
    } = store
        .apply(
            &seat("super"),
            RequestEnvelope::new(spawn_task_op("worker1", None, Some(first_disp.dispatch_id))),
        )
        .unwrap()
        .data
    else {
        panic!("expected retry SpawnPrepared");
    };
    assert_eq!(retry_disp.failure_count, 1);
    assert_eq!(
        dispatch_count_for_task(&store, &dep_for_retry.task_id),
        dispatches_before + 1
    );

    let ReceiptData::Task(claimed) = store
        .apply(
            &seat("worker3"),
            RequestEnvelope::new(Op::TaskClaim {
                task_id: dep_for_claim.task_id,
                override_wip: false,
            }),
        )
        .unwrap()
        .data
    else {
        panic!("expected claimed Task");
    };
    assert_eq!(claimed.status, TaskStatus::InProgress);
}

#[test]
fn multi_prereq_reports_only_incomplete_dependencies_and_unblocks_once_all_complete() {
    let (mut store, _team_id) = init_team();

    let dep_a = create_task(&mut store, "Dep A", vec![], Some("worker1"), None);
    let dep_b = create_task(&mut store, "Dep B", vec![], Some("worker2"), None);
    let child = create_task(
        &mut store,
        "Join child",
        vec![dep_a.task_id.clone(), dep_b.task_id.clone()],
        None,
        None,
    );
    assert_eq!(child.status, TaskStatus::Pending);

    // Complete dep_a only; dep_b remains assigned.
    store
        .apply(
            &seat("worker1"),
            RequestEnvelope::new(Op::Done {
                task_id: Some(dep_a.task_id.clone()),
                result: "A done".to_string(),
                branch: None,
                commit_sha: None,
                outcome: DoneOutcome::Succeeded,
                force: false,
            }),
        )
        .unwrap();

    let err = store
        .apply(
            &seat("super"),
            RequestEnvelope::new(spawn_task_op("worker3", Some(child.task_id.clone()), None)),
        )
        .unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains(&dep_b.task_id), "expected dep_b in {msg}");
    assert!(
        !msg.contains(&dep_a.task_id),
        "completed dep_a should not be listed as blocking: {msg}"
    );
    assert_eq!(
        show_task(&mut store, &child.task_id).status,
        TaskStatus::Pending
    );
    assert_eq!(dispatch_count_for_task(&store, &child.task_id), 0);

    // Complete dep_b -> child becomes ready and spawn succeeds.
    store
        .apply(
            &seat("worker2"),
            RequestEnvelope::new(Op::Done {
                task_id: Some(dep_b.task_id),
                result: "B done".to_string(),
                branch: None,
                commit_sha: None,
                outcome: DoneOutcome::Succeeded,
                force: false,
            }),
        )
        .unwrap();

    let ReceiptData::SpawnPrepared {
        task: Some(started),
        dispatch: Some(_),
        ..
    } = store
        .apply(
            &seat("super"),
            RequestEnvelope::new(spawn_task_op("worker3", Some(child.task_id.clone()), None)),
        )
        .unwrap()
        .data
    else {
        panic!("expected SpawnPrepared");
    };
    assert_eq!(started.status, TaskStatus::InProgress);
    assert_eq!(dispatch_count_for_task(&store, &child.task_id), 1);
}

#[test]
fn table_driven_task_update_rejects_finished_status_reversion_while_priority_and_reopen_stay_clean()
{
    const APPROVED_SHA: &str = "1111111111111111111111111111111111111111";

    let all_statuses = [
        TaskStatus::Pending,
        TaskStatus::Ready,
        TaskStatus::Assigned,
        TaskStatus::InProgress,
        TaskStatus::Blocked,
        TaskStatus::Review,
        TaskStatus::Completed,
        TaskStatus::Failed,
        TaskStatus::Cancelled,
    ];

    for terminal in [
        TaskStatus::Completed,
        TaskStatus::Failed,
        TaskStatus::Cancelled,
    ] {
        let (mut store, team_id) = init_team();
        let task = create_task(
            &mut store,
            "Reviewed slice",
            vec![],
            Some("worker1"),
            Some("reviewer"),
        );

        // Move the task through real execution into its terminal state.
        store
            .apply(
                &seat("worker1"),
                RequestEnvelope::new(Op::TaskClaim {
                    task_id: task.task_id.clone(),
                    override_wip: false,
                }),
            )
            .unwrap();
        match terminal {
            TaskStatus::Completed => {
                store
                    .apply(
                        &seat("worker1"),
                        RequestEnvelope::new(Op::Done {
                            task_id: Some(task.task_id.clone()),
                            result: "Shipped round 0".to_string(),
                            branch: Some("feat/reopen".to_string()),
                            commit_sha: Some(APPROVED_SHA.to_string()),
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
                            verdict: VerdictKind::Pass,
                            body: "Approved".to_string(),
                            commit_sha: Some(APPROVED_SHA.to_string()),
                        }),
                    )
                    .unwrap();
            }
            TaskStatus::Failed => {
                store
                    .apply(
                        &seat("worker1"),
                        RequestEnvelope::new(Op::Done {
                            task_id: Some(task.task_id.clone()),
                            result: "Build failed".to_string(),
                            branch: Some("feat/reopen".to_string()),
                            commit_sha: Some(APPROVED_SHA.to_string()),
                            outcome: DoneOutcome::Failed,
                            force: false,
                        }),
                    )
                    .unwrap();
            }
            TaskStatus::Cancelled => {
                store
                    .apply(
                        &seat("super"),
                        RequestEnvelope::new(Op::TaskUpdate {
                            task_id: task.task_id.clone(),
                            status: Some(TaskStatus::Cancelled),
                            priority: None,
                        }),
                    )
                    .unwrap();
            }
            _ => unreachable!(),
        }

        let snapshot = show_task(&mut store, &task.task_id);
        assert_eq!(snapshot.status, terminal);
        if terminal == TaskStatus::Completed {
            assert!(snapshot.completed_at.is_some());
            assert!(snapshot.passed_verdict);
            assert_eq!(snapshot.approved_commit_sha.as_deref(), Some(APPROVED_SHA));
            assert_eq!(snapshot.result.as_deref(), Some("Shipped round 0"));
        }

        // Every `--status <any>` update on a finished task is rejected without mutating state.
        for target in all_statuses {
            for prio in [None, Some(TaskPriority::P0)] {
                let err = store
                    .apply(
                        &seat("super"),
                        RequestEnvelope::new(Op::TaskUpdate {
                            task_id: task.task_id.clone(),
                            status: Some(target),
                            priority: prio,
                        }),
                    )
                    .unwrap_err();
                let msg = err.to_string();
                assert!(
                    matches!(err, Error::Validation(_))
                        && msg.contains(terminal.as_str())
                        && msg.contains("task reopen"),
                    "terminal={terminal}, target={target}, prio={prio:?}: unexpected error: {msg}"
                );
                let unchanged = show_task(&mut store, &task.task_id);
                assert_eq!(unchanged.status, snapshot.status);
                assert_eq!(unchanged.priority, snapshot.priority);
                assert_eq!(unchanged.completed_at, snapshot.completed_at);
                assert_eq!(unchanged.passed_verdict, snapshot.passed_verdict);
                assert_eq!(unchanged.approved_commit_sha, snapshot.approved_commit_sha);
            }
        }

        // Priority-only `task update` remains allowed and preserves finished timestamps & approval.
        let ReceiptData::Task(reprioritized) = store
            .apply(
                &seat("super"),
                RequestEnvelope::new(Op::TaskUpdate {
                    task_id: task.task_id.clone(),
                    status: None,
                    priority: Some(TaskPriority::P0),
                }),
            )
            .unwrap()
            .data
        else {
            panic!("expected Task");
        };
        assert_eq!(reprioritized.priority, TaskPriority::P0);
        assert_eq!(reprioritized.status, terminal);
        assert_eq!(reprioritized.completed_at, snapshot.completed_at);
        assert_eq!(reprioritized.passed_verdict, snapshot.passed_verdict);
        assert_eq!(
            reprioritized.approved_commit_sha,
            snapshot.approved_commit_sha
        );

        // Explicit `task reopen` resets timestamps, prior result, and review/approval state cleanly.
        let ReceiptData::Task(reopened) = store
            .apply(
                &seat("super"),
                RequestEnvelope::new(Op::TaskReopen {
                    task: task.task_id.clone(),
                    spec: "Fresh follow-up round".to_string(),
                }),
            )
            .unwrap()
            .data
        else {
            panic!("expected Task");
        };
        assert_eq!(reopened.status, TaskStatus::Assigned);
        assert_eq!(reopened.priority, TaskPriority::P0);
        assert_eq!(reopened.spec, "Fresh follow-up round");
        assert_eq!(reopened.started_at, None);
        assert_eq!(reopened.completed_at, None);
        assert_eq!(reopened.archived_at, None);
        assert_eq!(reopened.result, None);
        assert!(!reopened.passed_verdict);
        assert_eq!(reopened.approved_commit_sha, None);
        assert_eq!(reopened.commit_sha, None);
        assert_eq!(reopened.submitted_by, None);

        let w1_inbox = store.list_undelivered_inbox(&team_id, "worker1").unwrap();
        assert!(
            w1_inbox.iter().any(
                |item| item.kind == InboxKind::Assigned && item.subject.starts_with("Reopened")
            ),
            "expected reopen assignment inbox notice: {w1_inbox:?}"
        );
    }
}

#[test]
fn task_reopen_handles_unassigned_and_dependency_blocked_finished_tasks() {
    let (mut store, team_id) = init_team();

    // 1. Reopening an unassigned finished task returns it to `ready` without deadlocking.
    let unassigned = create_task(&mut store, "Unassigned task", vec![], None, None);
    store
        .apply(
            &seat("super"),
            RequestEnvelope::new(Op::TaskUpdate {
                task_id: unassigned.task_id.clone(),
                status: Some(TaskStatus::Cancelled),
                priority: None,
            }),
        )
        .unwrap();
    let ReceiptData::Task(reopened_unassigned) = store
        .apply(
            &seat("super"),
            RequestEnvelope::new(Op::TaskReopen {
                task: unassigned.task_id.clone(),
                spec: "Actually needed".to_string(),
            }),
        )
        .unwrap()
        .data
    else {
        panic!("expected Task");
    };
    assert_eq!(reopened_unassigned.status, TaskStatus::Ready);
    assert_eq!(reopened_unassigned.completed_at, None);

    // 2. Reopening a finished task whose prerequisite was also reopened sets it to `pending`
    // without ringing its assignee prematurely.
    let prereq = create_task(&mut store, "Prereq", vec![], Some("worker1"), None);
    let child = create_task(
        &mut store,
        "Child",
        vec![prereq.task_id.clone()],
        Some("worker2"),
        None,
    );
    store
        .apply(
            &seat("worker1"),
            RequestEnvelope::new(Op::Done {
                task_id: Some(prereq.task_id.clone()),
                result: "Prereq finished".to_string(),
                branch: None,
                commit_sha: None,
                outcome: DoneOutcome::Succeeded,
                force: false,
            }),
        )
        .unwrap();
    store
        .apply(
            &seat("worker2"),
            RequestEnvelope::new(Op::Done {
                task_id: Some(child.task_id.clone()),
                result: "Child finished".to_string(),
                branch: None,
                commit_sha: None,
                outcome: DoneOutcome::Succeeded,
                force: true,
            }),
        )
        .unwrap();
    store
        .apply(
            &seat("super"),
            RequestEnvelope::new(Op::TaskReopen {
                task: prereq.task_id.clone(),
                spec: "Redo prereq".to_string(),
            }),
        )
        .unwrap();

    let w2_inbox_before = inbox_count_for_seat(&store, &team_id, "worker2");
    let ReceiptData::Task(reopened_child) = store
        .apply(
            &seat("super"),
            RequestEnvelope::new(Op::TaskReopen {
                task: child.task_id.clone(),
                spec: "Redo child after prereq".to_string(),
            }),
        )
        .unwrap()
        .data
    else {
        panic!("expected Task");
    };
    assert_eq!(reopened_child.status, TaskStatus::Pending);
    assert_eq!(reopened_child.completed_at, None);
    assert_eq!(reopened_child.result, None);
    assert_eq!(
        inbox_count_for_seat(&store, &team_id, "worker2"),
        w2_inbox_before,
        "reopening a dep-blocked task must not ring assignee early"
    );
}
