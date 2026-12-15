//! Regression tests for submitter identity, designated reviewer, anti-self-review across
//! reassignments, per-round submission history, and v8 -> v9 SQLite migration (`REPO-REVIEW.md#P0-1`).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use rusqlite::Connection;
use tempfile::tempdir;

use crate::{
    Actor, Address, DispatchState, DoneOutcome, Error, InboxKind, Op, ReceiptData, RequestEnvelope,
    SCHEMA_VERSION, SeatRole, Store, TaskPriority, TaskStatus, TemplateKind, VerdictKind,
    read_user_version,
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

fn setup_review_crew() -> (Store, String) {
    let mut store = Store::open_in_memory().unwrap();
    let team_id = store
        .apply(
            &human(),
            RequestEnvelope::new(Op::Init {
                name: "enforce-crew".to_string(),
                template: Some(TemplateKind::ReviewCrew),
                goal: Some("Enforce submitter & reviewer rules".to_string()),
                workspace_root: "/tmp/enforce".to_string(),
                bootstrap_symlinks: vec![],
                bootstrap_copies: vec![],
            }),
        )
        .unwrap()
        .team_id;
    (store, team_id)
}

fn inbox_count_all(store: &Store, team_id: &str) -> i64 {
    store
        .connection()
        .query_row(
            "SELECT COUNT(*) FROM inbox WHERE team_id = ?1",
            [team_id],
            |row| row.get(0),
        )
        .unwrap()
}

fn bulletin_count_all(store: &Store, team_id: &str) -> i64 {
    store
        .connection()
        .query_row(
            "SELECT COUNT(*) FROM bulletin WHERE team_id = ?1",
            [team_id],
            |row| row.get(0),
        )
        .unwrap()
}

fn show_task(store: &mut Store, task_id: &str) -> crate::Task {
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
        panic!("expected Task");
    };
    *task
}

#[test]
fn assigned_submitter_designated_reviewer_and_atomic_refusal_reproduce_repo_review() {
    let (mut store, team_id) = setup_review_crew();

    // Create task assigned to `worker2` with designated reviewer `reviewer`.
    let ReceiptData::Task(task) = store
        .apply(
            &seat("super"),
            RequestEnvelope::new(Op::TaskCreate {
                title: Some("P0-1 reproduction".to_string()),
                spec: "Only worker2 may submit; only reviewer may verdict.".to_string(),
                priority: TaskPriority::P0,
                deps: vec![],
                assign: Some("worker2".to_string()),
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

    // Start an active dispatch for `worker2` on this task so we verify refused `done`
    // does not touch dispatch state either.
    let ReceiptData::SpawnPrepared {
        dispatch: Some(disp),
        ..
    } = store
        .apply(
            &seat("super"),
            RequestEnvelope::new(Op::SpawnPrepare {
                seat: "worker2".to_string(),
                role: Some(SeatRole::Worker),
                agent: Some("codex".to_string()),
                model: None,
                account: None,
                effort: None,
                worktree_path: None,
                branch: None,
                machine: None,
                task_id: Some(task.task_id.clone()),
                spec: None,
                title: None,
                keep_open: Some(true),
                resume_session: None,
                retry_of: None,
            }),
        )
        .unwrap()
        .data
    else {
        panic!("expected SpawnPrepared with dispatch");
    };
    store
        .apply(
            &seat("super"),
            RequestEnvelope::new(Op::SpawnBindAddress {
                seat: "worker2".to_string(),
                dispatch_id: Some(disp.dispatch_id.clone()),
                address: Address::Core {
                    machine: None,
                    terminal: "t-w2".to_string(),
                },
                worktree_path: None,
                branch: None,
                resume_session: None,
            }),
        )
        .unwrap();

    // Snapshot task, dispatch, submission, and inbox state before refused operations.
    let task_before = show_task(&mut store, &task.task_id);
    let inbox_before = inbox_count_all(&store, &team_id);

    // 1. `worker3` (and non-assignees `super` / `human`) attempting `done` MUST be rejected.
    for intruder in [seat("worker3"), seat("super"), human()] {
        let err = store
            .apply(
                &intruder,
                RequestEnvelope::new(Op::Done {
                    task_id: Some(task.task_id.clone()),
                    result: "hijacked report".to_string(),
                    branch: Some("evil".to_string()),
                    commit_sha: Some("deadbeef".to_string()),
                    outcome: DoneOutcome::Succeeded,
                    force: true,
                }),
            )
            .unwrap_err();
        assert!(
            matches!(err, Error::PermissionDenied(ref m) if m.contains("worker2") && m.contains(intruder.actor_name())),
            "expected PermissionDenied for {}, got {err:?}",
            intruder.actor_name()
        );
    }

    // Verify SQLite task, dispatch, submissions, and inbox state are completely unchanged.
    assert_eq!(show_task(&mut store, &task.task_id), task_before);
    assert_eq!(inbox_count_all(&store, &team_id), inbox_before);
    assert!(
        store
            .list_task_submissions(&team_id, &task.task_id)
            .unwrap()
            .is_empty()
    );
    let proj = store.team_projection(&team_id).unwrap();
    let active_disp = proj
        .active_dispatches
        .iter()
        .find(|d| d.dispatch_id == disp.dispatch_id)
        .expect("worker2 dispatch must still be active");
    assert_eq!(active_disp.state, DispatchState::Working);

    // 2. `worker2` reads inbox and legitimately submits `done`.
    store
        .apply(
            &seat("worker2"),
            RequestEnvelope::new(Op::InboxRead {
                peek: false,
                seat: None,
                limit: None,
            }),
        )
        .unwrap();
    let ReceiptData::DoneResult {
        task: submitted_task,
        dispatch: settled_disp,
        ..
    } = store
        .apply(
            &seat("worker2"),
            RequestEnvelope::new(Op::Done {
                task_id: Some(task.task_id.clone()),
                result: "Verified implementation by worker2".to_string(),
                branch: Some("feat/p0-1".to_string()),
                commit_sha: Some("abc1234".to_string()),
                outcome: DoneOutcome::Succeeded,
                force: false,
            }),
        )
        .unwrap()
        .data
    else {
        panic!("expected DoneResult");
    };
    assert_eq!(submitted_task.status, TaskStatus::Review);
    assert_eq!(submitted_task.assignee_seat.as_deref(), Some("worker2"));
    assert_eq!(submitted_task.submitted_by.as_deref(), Some("worker2"));
    assert_eq!(
        settled_disp.as_ref().map(|d| d.state),
        Some(DispatchState::SettledSucceeded)
    );

    let submissions = store
        .list_task_submissions(&team_id, &task.task_id)
        .unwrap();
    assert_eq!(submissions.len(), 1);
    assert_eq!(submissions[0].review_round, 0);
    assert_eq!(submissions[0].submitter_seat, "worker2");
    assert_eq!(submissions[0].submitter_agent.as_deref(), Some("codex"));
    assert_eq!(submissions[0].outcome, DoneOutcome::Succeeded);
    assert_eq!(submissions[0].branch.as_deref(), Some("feat/p0-1"));
    assert_eq!(submissions[0].commit_sha.as_deref(), Some("abc1234"));

    // Snapshot before refused verdicts.
    let task_in_review = show_task(&mut store, &task.task_id);
    let inbox_in_review = inbox_count_all(&store, &team_id);
    let bulletin_in_review = bulletin_count_all(&store, &team_id);

    // 3. `worker2` attempting self-verdict (Pass, Fix, Escalate) MUST fail with ReviewerBlindness.
    for v in [VerdictKind::Pass, VerdictKind::Fix, VerdictKind::Escalate] {
        let err = store
            .apply(
                &seat("worker2"),
                RequestEnvelope::new(Op::Verdict {
                    task_id: task.task_id.clone(),
                    verdict: v,
                    body: "self verdict".to_string(),
                    commit_sha: None,
                }),
            )
            .unwrap_err();
        assert!(
            matches!(err, Error::ReviewerBlindness { ref seat } if seat == "worker2"),
            "expected ReviewerBlindness for worker2 on {v}, got {err:?}"
        );
    }

    // 4. Non-designated seats (`worker3`, prefix `"r"`, `super`, `human`) MUST fail closed.
    for non_reviewer in [seat("worker3"), seat("r"), seat("super"), human()] {
        for v in [VerdictKind::Pass, VerdictKind::Fix, VerdictKind::Escalate] {
            let err = store
                .apply(
                    &non_reviewer,
                    RequestEnvelope::new(Op::Verdict {
                        task_id: task.task_id.clone(),
                        verdict: v,
                        body: "unauthorized verdict".to_string(),
                        commit_sha: None,
                    }),
                )
                .unwrap_err();
            assert!(
                matches!(err, Error::PermissionDenied(ref m) if m.contains("reviewer")),
                "expected PermissionDenied for {} on {v}, got {err:?}",
                non_reviewer.actor_name()
            );
        }
    }

    // Verify refused verdicts left task, inbox, and bulletin completely untouched.
    assert_eq!(show_task(&mut store, &task.task_id), task_in_review);
    assert_eq!(inbox_count_all(&store, &team_id), inbox_in_review);
    assert_eq!(bulletin_count_all(&store, &team_id), bulletin_in_review);

    // 5. Designated `reviewer` passes cleanly.
    let ReceiptData::VerdictResult { task: passed, .. } = store
        .apply(
            &seat("reviewer"),
            RequestEnvelope::new(Op::Verdict {
                task_id: task.task_id.clone(),
                verdict: VerdictKind::Pass,
                body: "LGTM".to_string(),
                commit_sha: None,
            }),
        )
        .unwrap()
        .data
    else {
        panic!("expected VerdictResult");
    };
    assert_eq!(passed.status, TaskStatus::Completed);
    assert!(passed.passed_verdict);
    assert_eq!(passed.submitted_by.as_deref(), Some("worker2"));
}

#[test]
fn reassignment_after_submission_still_blocks_submitter_self_verdict() {
    let (mut store, team_id) = setup_review_crew();

    // Create task assigned to `worker2` with `reviewer`.
    let ReceiptData::Task(task) = store
        .apply(
            &seat("super"),
            RequestEnvelope::new(Op::TaskCreate {
                title: Some("Handoff after done".to_string()),
                spec: "Build feature".to_string(),
                priority: TaskPriority::P1,
                deps: vec![],
                assign: Some("worker2".to_string()),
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

    // `worker2` submits `done` -> status becomes `review`, `submitted_by = worker2`.
    store
        .apply(
            &seat("worker2"),
            RequestEnvelope::new(Op::Done {
                task_id: Some(task.task_id.clone()),
                result: "Submitted by worker2".to_string(),
                branch: None,
                commit_sha: None,
                outcome: DoneOutcome::Succeeded,
                force: true,
            }),
        )
        .unwrap();

    // Trying to reassign assignee to `worker3` AND reviewer to `worker2` while in `review`
    // must be rejected immediately because `worker2` submitted the active review round.
    let assign_rev_err = store
        .apply(
            &seat("super"),
            RequestEnvelope::new(Op::TaskAssign {
                task_id: task.task_id.clone(),
                to_seat: "worker3".to_string(),
                reviewer: Some("worker2".to_string()),
                spec: None,
                override_wip: false,
            }),
        )
        .unwrap_err();
    assert!(
        matches!(assign_rev_err, Error::ReviewerBlindness { ref seat } if seat == "worker2"),
        "expected ReviewerBlindness on assign --reviewer worker2, got {assign_rev_err:?}"
    );

    // Reassigning ownership to `worker3` (keeping `reviewer`) leaves `submitted_by = worker2`.
    let ReceiptData::Task(reassigned) = store
        .apply(
            &seat("super"),
            RequestEnvelope::new(Op::TaskAssign {
                task_id: task.task_id.clone(),
                to_seat: "worker3".to_string(),
                reviewer: None,
                spec: None,
                override_wip: false,
            }),
        )
        .unwrap()
        .data
    else {
        panic!("expected Task");
    };
    assert_eq!(reassigned.status, TaskStatus::Review);
    assert_eq!(reassigned.assignee_seat.as_deref(), Some("worker3"));
    assert_eq!(reassigned.submitted_by.as_deref(), Some("worker2"));

    // Even though `assignee_seat` is now `worker3`, `worker2` STILL cannot verdict its submission!
    let self_verdict = store
        .apply(
            &seat("worker2"),
            RequestEnvelope::new(Op::Verdict {
                task_id: task.task_id.clone(),
                verdict: VerdictKind::Pass,
                body: "Sneaky self-pass after reassignment".to_string(),
                commit_sha: None,
            }),
        )
        .unwrap_err();
    assert!(
        matches!(self_verdict, Error::ReviewerBlindness { ref seat } if seat == "worker2"),
        "expected ReviewerBlindness for submitter worker2, got {self_verdict:?}"
    );

    // New assignee `worker3` also cannot verdict the task.
    let new_assignee_verdict = store
        .apply(
            &seat("worker3"),
            RequestEnvelope::new(Op::Verdict {
                task_id: task.task_id.clone(),
                verdict: VerdictKind::Pass,
                body: "Assignee pass".to_string(),
                commit_sha: None,
            }),
        )
        .unwrap_err();
    assert!(
        matches!(new_assignee_verdict, Error::ReviewerBlindness { ref seat } if seat == "worker3"),
        "expected ReviewerBlindness for new assignee worker3, got {new_assignee_verdict:?}"
    );

    // Even if `reviewer_seat` were NULL (no designated reviewer), `worker2` is STILL blocked
    // by `submitted_by` and `task_submissions` for round 0.
    store
        .connection()
        .execute(
            "UPDATE tasks SET reviewer_seat = NULL WHERE team_id = ?1 AND task_id = ?2",
            rusqlite::params![team_id, task.task_id],
        )
        .unwrap();
    let still_blocked = store
        .apply(
            &seat("worker2"),
            RequestEnvelope::new(Op::Verdict {
                task_id: task.task_id.clone(),
                verdict: VerdictKind::Pass,
                body: "Self-pass without designated reviewer".to_string(),
                commit_sha: None,
            }),
        )
        .unwrap_err();
    assert!(
        matches!(still_blocked, Error::ReviewerBlindness { ref seat } if seat == "worker2"),
        "expected ReviewerBlindness without designated reviewer, got {still_blocked:?}"
    );

    // An independent seat (`reviewer`) passes cleanly.
    let ReceiptData::VerdictResult { task: passed, .. } = store
        .apply(
            &seat("reviewer"),
            RequestEnvelope::new(Op::Verdict {
                task_id: task.task_id,
                verdict: VerdictKind::Pass,
                body: "Independent verification".to_string(),
                commit_sha: None,
            }),
        )
        .unwrap()
        .data
    else {
        panic!("expected VerdictResult");
    };
    assert_eq!(passed.status, TaskStatus::Completed);
}

#[test]
fn multi_round_handoff_tracks_per_round_submitters_and_enforces_seat_id_matching() {
    let (mut store, team_id) = setup_review_crew();

    let ReceiptData::Task(task) = store
        .apply(
            &seat("super"),
            RequestEnvelope::new(Op::TaskCreate {
                title: Some("Multi-round task".to_string()),
                spec: "Round 0 -> FIX -> handoff -> Round 1 -> PASS".to_string(),
                priority: TaskPriority::P2,
                deps: vec![],
                assign: Some("worker2".to_string()),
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

    // Look up exact seat IDs to verify seat_id matching works on both `done` and `verdict`.
    let proj = store.team_projection(&team_id).unwrap();
    let w2_id = proj
        .seats
        .iter()
        .find(|s| s.name == "worker2")
        .unwrap()
        .seat_id
        .clone();
    let rev_id = proj
        .seats
        .iter()
        .find(|s| s.name == "reviewer")
        .unwrap()
        .seat_id
        .clone();

    // Round 0: `worker2` submits via its exact `seat_id` -> canonical `submitted_by = "worker2"`.
    let ReceiptData::DoneResult { task: r0_task, .. } = store
        .apply(
            &seat(&w2_id),
            RequestEnvelope::new(Op::Done {
                task_id: Some(task.task_id.clone()),
                result: "Round 0 submission".to_string(),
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
    assert_eq!(r0_task.submitted_by.as_deref(), Some("worker2"));

    // Reviewer requests FIX -> moves to round 1, clears `submitted_by`.
    let ReceiptData::VerdictResult {
        task: after_fix, ..
    } = store
        .apply(
            &seat(&rev_id),
            RequestEnvelope::new(Op::Verdict {
                task_id: task.task_id.clone(),
                verdict: VerdictKind::Fix,
                body: "Fix edge case".to_string(),
                commit_sha: None,
            }),
        )
        .unwrap()
        .data
    else {
        panic!("expected VerdictResult");
    };
    assert_eq!(after_fix.review_round, 1);
    assert_eq!(after_fix.status, TaskStatus::InProgress);
    assert_eq!(after_fix.submitted_by, None);

    // Reassign task to `worker3` for round 1.
    store
        .apply(
            &seat("super"),
            RequestEnvelope::new(Op::TaskAssign {
                task_id: task.task_id.clone(),
                to_seat: "worker3".to_string(),
                reviewer: None,
                spec: None,
                override_wip: false,
            }),
        )
        .unwrap();

    // Previous owner `worker2` can no longer submit `done` for round 1.
    let stale_submit = store
        .apply(
            &seat("worker2"),
            RequestEnvelope::new(Op::Done {
                task_id: Some(task.task_id.clone()),
                result: "Late worker2 submit".to_string(),
                branch: None,
                commit_sha: None,
                outcome: DoneOutcome::Succeeded,
                force: true,
            }),
        )
        .unwrap_err();
    assert!(
        matches!(stale_submit, Error::PermissionDenied(_)),
        "{stale_submit:?}"
    );

    // `worker3` submits round 1.
    let ReceiptData::DoneResult { task: r1_task, .. } = store
        .apply(
            &seat("worker3"),
            RequestEnvelope::new(Op::Done {
                task_id: Some(task.task_id.clone()),
                result: "Round 1 fixed by worker3".to_string(),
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
    assert_eq!(r1_task.submitted_by.as_deref(), Some("worker3"));

    // Both rounds are recorded in `task_submissions` with their distinct submitters and agents.
    let subs = store
        .list_task_submissions(&team_id, &task.task_id)
        .unwrap();
    assert_eq!(subs.len(), 2);
    assert_eq!(subs[0].review_round, 0);
    assert_eq!(subs[0].submitter_seat, "worker2");
    assert!(subs[0].submitter_agent.is_some());
    assert_eq!(subs[1].review_round, 1);
    assert_eq!(subs[1].submitter_seat, "worker3");
    assert!(subs[1].submitter_agent.is_some());

    // `worker3` cannot self-verdict; designated `reviewer` passes cleanly.
    let err = store
        .apply(
            &seat("worker3"),
            RequestEnvelope::new(Op::Verdict {
                task_id: task.task_id.clone(),
                verdict: VerdictKind::Pass,
                body: "self pass".to_string(),
                commit_sha: None,
            }),
        )
        .unwrap_err();
    assert!(matches!(err, Error::ReviewerBlindness { ref seat } if seat == "worker3"));

    let ReceiptData::VerdictResult { task: done, .. } = store
        .apply(
            &seat("reviewer"),
            RequestEnvelope::new(Op::Verdict {
                task_id: task.task_id,
                verdict: VerdictKind::Pass,
                body: "Clean round 1".to_string(),
                commit_sha: None,
            }),
        )
        .unwrap()
        .data
    else {
        panic!("expected VerdictResult");
    };
    assert_eq!(done.status, TaskStatus::Completed);
    assert_eq!(done.review_round, 1);
}

#[test]
fn schema_v8_to_v9_migration_preserves_in_review_tasks_and_enforces_rules() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("legacy_v8.sqlite3");

    // Seed a database and then downgrade its `tasks` table and `user_version` to exact v8 layout.
    let (team_id, task_id) = {
        let mut store = Store::open(&db_path).unwrap();
        let team_id = store
            .apply(
                &human(),
                RequestEnvelope::new(Op::Init {
                    name: "legacy".to_string(),
                    template: Some(TemplateKind::ReviewCrew),
                    goal: None,
                    workspace_root: "/tmp/legacy".to_string(),
                    bootstrap_symlinks: vec![],
                    bootstrap_copies: vec![],
                }),
            )
            .unwrap()
            .team_id;
        let ReceiptData::Task(task) = store
            .apply(
                &seat("super"),
                RequestEnvelope::new(Op::TaskCreate {
                    title: Some("Pre-v9 task".to_string()),
                    spec: "Already in review before upgrade".to_string(),
                    priority: TaskPriority::P1,
                    deps: vec![],
                    assign: Some("worker2".to_string()),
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
        store
            .apply(
                &seat("worker2"),
                RequestEnvelope::new(Op::Done {
                    task_id: Some(task.task_id.clone()),
                    result: "Legacy submission".to_string(),
                    branch: None,
                    commit_sha: None,
                    outcome: DoneOutcome::Succeeded,
                    force: true,
                }),
            )
            .unwrap();
        (team_id, task.task_id)
    };

    // Simulate v8 schema: remove `task_submissions`, recreate `tasks` without `submitted_by`,
    // and set `PRAGMA user_version = 8`.
    {
        let raw = Connection::open(&db_path).unwrap();
        raw.execute_batch(
            "DROP TABLE task_submissions;\n\
             CREATE TABLE tasks_v8 (\n\
                 task_id TEXT PRIMARY KEY, team_id TEXT NOT NULL, parent_id TEXT,\n\
                 title TEXT NOT NULL, spec TEXT NOT NULL, placement TEXT,\n\
                 status TEXT NOT NULL DEFAULT 'ready',\n\
                 deps TEXT NOT NULL DEFAULT '[]', assignee_seat TEXT, reviewer_seat TEXT,\n\
                 review_round INTEGER NOT NULL DEFAULT 0, issue_ref TEXT, result TEXT,\n\
                 branch TEXT, commit_sha TEXT, created_by TEXT NOT NULL,\n\
                 created_at TEXT NOT NULL, updated_at TEXT NOT NULL, completed_at TEXT,\n\
                 priority TEXT NOT NULL DEFAULT 'P2', archived_at TEXT,\n\
                 budget_minutes INTEGER, budget_tokens INTEGER, started_at TEXT,\n\
                 gates TEXT NOT NULL DEFAULT '[]', passed_verdict INTEGER NOT NULL DEFAULT 0\n\
             );\n\
             INSERT INTO tasks_v8 SELECT \
                 task_id, team_id, parent_id, title, spec, placement, status, deps,\n\
                 assignee_seat, reviewer_seat, review_round, issue_ref, result, branch,\n\
                 commit_sha, created_by, created_at, updated_at, completed_at, priority,\n\
                 archived_at, budget_minutes, budget_tokens, started_at, gates, passed_verdict\n\
             FROM tasks;\n\
             DROP TABLE tasks;\n\
             ALTER TABLE tasks_v8 RENAME TO tasks;\n\
             PRAGMA user_version = 8;",
        )
        .unwrap();
        assert_eq!(read_user_version(&raw).unwrap(), 8);
    }

    // Read-only open on a v8 database must still succeed without migrating.
    {
        let ro = Store::open_read_only(&db_path).unwrap();
        let proj = ro.team_projection(&team_id).unwrap();
        assert_eq!(proj.tasks.len(), 1);
        assert_eq!(proj.tasks[0].task_id, task_id);
        assert_eq!(proj.tasks[0].submitted_by, None);
    }

    // Opening normally upgrades v8 -> v9 cleanly and preserves enforcement on legacy tasks.
    let mut store = Store::open(&db_path).unwrap();
    assert_eq!(
        read_user_version(store.connection()).unwrap(),
        SCHEMA_VERSION
    );

    let legacy_task = show_task(&mut store, &task_id);
    assert_eq!(legacy_task.status, TaskStatus::Review);
    assert_eq!(legacy_task.submitted_by, None);

    // Legacy task still blocks `worker2` (self-review) and `worker3` (non-designated reviewer).
    let self_err = store
        .apply(
            &seat("worker2"),
            RequestEnvelope::new(Op::Verdict {
                task_id: task_id.clone(),
                verdict: VerdictKind::Pass,
                body: "self pass".to_string(),
                commit_sha: None,
            }),
        )
        .unwrap_err();
    assert!(matches!(self_err, Error::ReviewerBlindness { ref seat } if seat == "worker2"));

    let wrong_rev = store
        .apply(
            &seat("worker3"),
            RequestEnvelope::new(Op::Verdict {
                task_id: task_id.clone(),
                verdict: VerdictKind::Pass,
                body: "wrong reviewer".to_string(),
                commit_sha: None,
            }),
        )
        .unwrap_err();
    assert!(matches!(wrong_rev, Error::PermissionDenied(_)));

    // Designated `reviewer` passes cleanly, and subsequent `done` records into `task_submissions`.
    let ReceiptData::VerdictResult { task: passed, .. } = store
        .apply(
            &seat("reviewer"),
            RequestEnvelope::new(Op::Verdict {
                task_id,
                verdict: VerdictKind::Pass,
                body: "Approved after v9 upgrade".to_string(),
                commit_sha: None,
            }),
        )
        .unwrap()
        .data
    else {
        panic!("expected VerdictResult");
    };
    assert_eq!(passed.status, TaskStatus::Completed);
    assert!(
        store
            .list_undelivered_inbox(&team_id, "super")
            .unwrap()
            .iter()
            .any(|i| i.kind == InboxKind::Verdict)
    );
}
