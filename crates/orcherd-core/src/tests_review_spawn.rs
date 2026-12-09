//! `spawn --seat <reviewer> --task <task>` (re)starts a task's reviewer without minting a new
//! review task (`#43`).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::{
    Actor, DoneOutcome, Error, InboxKind, Op, ReceiptData, RequestEnvelope, Store, TaskPriority,
    TaskStatus, TemplateKind,
};

fn seat_actor(name: &str) -> Actor {
    Actor::Seat {
        team_id: None,
        seat_name: name.to_string(),
        terminal: Some(format!("t-{name}")),
    }
}

fn spawn_op(seat: &str, task_id: Option<&str>, spec: Option<&str>) -> Op {
    Op::SpawnPrepare {
        seat: seat.to_string(),
        role: None,
        agent: None,
        model: None,
        account: None,
        effort: None,
        worktree_path: None,
        branch: None,
        machine: None,
        task_id: task_id.map(str::to_string),
        spec: spec.map(str::to_string),
        title: None,
        keep_open: Some(true),
        resume_session: None,
        retry_of: None,
    }
}

fn task_count(store: &Store) -> i64 {
    store.connection().query_row("SELECT COUNT(*) FROM tasks", [], |r| r.get(0)).unwrap()
}

fn review_requests(store: &mut Store) -> Vec<String> {
    let ReceiptData::Inbox(items) = store
        .apply(
            &seat_actor("reviewer"),
            RequestEnvelope::new(Op::InboxRead { peek: true, seat: Some("reviewer".to_string()), limit: None }),
        )
        .unwrap()
        .data
    else {
        panic!("expected Inbox");
    };
    items.into_iter().filter(|i| i.kind == InboxKind::ReviewRequested).map(|i| i.body).collect()
}

#[test]
fn respawning_a_reviewer_for_a_task_in_review_reuses_the_task() {
    let mut store = Store::open_in_memory().unwrap();
    let human = Actor::Human { terminal: Some("t0".to_string()) };
    store
        .apply(
            &human,
            RequestEnvelope::new(Op::Init {
                name: "rev".to_string(),
                template: Some(TemplateKind::ReviewCrew),
                goal: None,
                workspace_root: "/ws/rev".to_string(),
                bootstrap_symlinks: vec![],
                bootstrap_copies: vec![],
            }),
        )
        .unwrap();
    let ReceiptData::Task(task) = store
        .apply(
            &seat_actor("super"),
            RequestEnvelope::new(Op::TaskCreate {
                title: Some("Cart API".to_string()),
                spec: "Build the cart API".to_string(),
                priority: TaskPriority::default(),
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
    let tid = task.task_id.clone();

    // Before the task reaches review, the reviewer can't be bound to it.
    let early = store
        .apply(&seat_actor("super"), RequestEnvelope::new(spawn_op("reviewer", Some(&tid), None)))
        .expect_err("reviewer spawn before review must fail");
    assert!(matches!(early, Error::Validation(ref m) if m.contains("not in review yet")), "{early:?}");

    store.apply(&seat_actor("super"), RequestEnvelope::new(spawn_op("worker1", Some(&tid), None))).unwrap();
    store
        .apply(
            &seat_actor("worker1"),
            RequestEnvelope::new(Op::Done {
                task_id: Some(tid.clone()),
                result: "Cart API done".to_string(),
                branch: None,
                commit_sha: None,
                outcome: DoneOutcome::Succeeded,
                force: true,
            }),
        )
        .unwrap();
    let before = task_count(&store);

    // Start the reviewer twice (e.g. a second agent after a sign-in failure).
    for spec in [None, Some("Focus on error handling")] {
        let receipt = store
            .apply(&seat_actor("super"), RequestEnvelope::new(spawn_op("reviewer", Some(&tid), spec)))
            .expect("reviewer spawn for a task in review");
        let ReceiptData::SpawnPrepared { task, dispatch, .. } = receipt.data else {
            panic!("expected SpawnPrepared");
        };
        assert!(dispatch.is_none());
        let task = task.expect("receipt names the reviewed task");
        assert_eq!(task.task_id, tid);
        assert_eq!(task.status, TaskStatus::Review);
        assert_eq!(task.assignee_seat.as_deref(), Some("worker1"));
    }
    assert_eq!(task_count(&store), before, "no review task was minted");

    let requests = review_requests(&mut store);
    assert_eq!(requests.len(), 3, "one from done, one per reviewer spawn");
    assert!(requests[2].starts_with("Focus on error handling") && requests[2].contains("Cart API done"));
}
