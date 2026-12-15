//! Unit tests for PASS-verdict commit SHA binding, `TaskLand` verification,
//! round-reset hygiene, and v9 -> v10 schema migration (`REPO-REVIEW.md#P0-2`).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use rusqlite::Connection;
use tempfile::TempDir;

use crate::{
    Actor, DoneOutcome, Error, GateRun, Op, ReceiptData, RequestEnvelope, SCHEMA_VERSION, Store,
    Task, TaskPriority, TaskStatus, TemplateKind, VerdictKind, read_user_version,
};

const SHA_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const SHA_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const SHA_A_REBASED: &str = "1111111111111111111111111111111111111111";

fn seat(name: &str) -> Actor {
    Actor::Seat {
        team_id: None,
        seat_name: name.to_string(),
        terminal: None,
    }
}

fn human() -> Actor {
    Actor::Human { terminal: None }
}

fn init_review_team() -> (Store, String) {
    let mut store = Store::open_in_memory().unwrap();
    let rec = store
        .apply(
            &human(),
            RequestEnvelope::new(Op::Init {
                name: "sha-bind".to_string(),
                template: Some(TemplateKind::ReviewCrew),
                goal: Some("Verify SHA approval binding".to_string()),
                workspace_root: "/tmp/repo".to_string(),
                bootstrap_symlinks: vec![],
                bootstrap_copies: vec![],
            }),
        )
        .unwrap();
    (store, rec.team_id)
}

fn create_reviewed_task(store: &mut Store, assign: &str, reviewer: &str) -> Task {
    let ReceiptData::Task(task) = store
        .apply(
            &seat("super"),
            RequestEnvelope::new(Op::TaskCreate {
                title: Some("Guarded land task".to_string()),
                spec: "Ship verified commit".to_string(),
                priority: TaskPriority::P1,
                deps: vec![],
                assign: Some(assign.to_string()),
                reviewer: Some(reviewer.to_string()),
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
        panic!("expected Task");
    };
    *task
}

#[test]
fn pass_verdict_binds_approved_sha_and_land_rejects_mismatched_source_sha() {
    let (mut store, _team_id) = init_review_team();
    let task = create_reviewed_task(&mut store, "worker1", "reviewer");

    // Worker submits commit A.
    let ReceiptData::DoneResult {
        task: done_task, ..
    } = store
        .apply(
            &seat("worker1"),
            RequestEnvelope::new(Op::Done {
                task_id: Some(task.task_id.clone()),
                result: "Built commit A".to_string(),
                branch: Some("feat/a".to_string()),
                commit_sha: Some(SHA_A.to_string()),
                outcome: DoneOutcome::Succeeded,
                force: true,
            }),
        )
        .unwrap()
        .data
    else {
        panic!("expected DoneResult");
    };
    assert_eq!(done_task.commit_sha.as_deref(), Some(SHA_A));
    assert_eq!(done_task.approved_commit_sha, None);

    // Reviewer passes without explicit --commit -> binds to submitted commit A.
    let ReceiptData::VerdictResult { task: passed, .. } = store
        .apply(
            &seat("reviewer"),
            RequestEnvelope::new(Op::Verdict {
                task_id: task.task_id.clone(),
                verdict: VerdictKind::Pass,
                body: "Reviewed A".to_string(),
                commit_sha: None,
            }),
        )
        .unwrap()
        .data
    else {
        panic!("expected VerdictResult");
    };
    assert!(passed.passed_verdict);
    assert_eq!(passed.approved_commit_sha.as_deref(), Some(SHA_A));

    // Attempting to land unreviewed commit B is refused.
    let err = store
        .apply(
            &seat("super"),
            RequestEnvelope::new(Op::TaskLand {
                task_id: task.task_id.clone(),
                commit_sha: SHA_B.to_string(),
                source_commit_sha: Some(SHA_B.to_string()),
                base_branch: "main".to_string(),
                pushed: false,
                gates: vec![],
            }),
        )
        .unwrap_err();
    assert!(
        matches!(err, Error::Validation(ref msg) if msg.contains(SHA_B) && msg.contains(SHA_A)),
        "expected SHA mismatch error, got {err:?}"
    );

    // Landing rebased commit derived from approved source commit A succeeds and records both SHAs.
    let ReceiptData::LandResult {
        task: landed_task,
        commit_sha,
        reviewed_commit_sha,
        post_id,
        ..
    } = store
        .apply(
            &seat("super"),
            RequestEnvelope::new(Op::TaskLand {
                task_id: task.task_id.clone(),
                commit_sha: SHA_A_REBASED.to_string(),
                source_commit_sha: Some(SHA_A.to_string()),
                base_branch: "main".to_string(),
                pushed: true,
                gates: vec![GateRun {
                    command: "cargo test".to_string(),
                    passed: true,
                    exit_code: 0,
                    duration_ms: 42,
                    output: String::new(),
                }],
            }),
        )
        .unwrap()
        .data
    else {
        panic!("expected LandResult");
    };
    assert_eq!(commit_sha, SHA_A_REBASED);
    assert_eq!(reviewed_commit_sha.as_deref(), Some(SHA_A));
    assert_eq!(landed_task.commit_sha.as_deref(), Some(SHA_A_REBASED));
    assert_eq!(landed_task.approved_commit_sha.as_deref(), Some(SHA_A));

    // Bulletin post and audit log both preserve reviewed source SHA and resulting landed SHA.
    let ReceiptData::Posts(posts) = store
        .apply(
            &human(),
            RequestEnvelope::new(Op::BulletinList {
                after_seq: None,
                limit: None,
                include_all: true,
                include_archived: false,
                peek: true,
            }),
        )
        .unwrap()
        .data
    else {
        panic!("expected Posts");
    };
    let land_post = posts.iter().find(|p| p.post_id == post_id).unwrap();
    assert!(land_post.body.contains(SHA_A_REBASED), "{}", land_post.body);
    assert!(land_post.body.contains(SHA_A), "{}", land_post.body);

    let ReceiptData::Audit(rows) = store
        .apply(
            &human(),
            RequestEnvelope::new(Op::AuditLog { limit: Some(20) }),
        )
        .unwrap()
        .data
    else {
        panic!("expected Audit");
    };
    let land_audit = rows.iter().find(|r| r.op == "task_land").unwrap();
    assert!(land_audit.detail_json.contains(SHA_A_REBASED));
    assert!(land_audit.detail_json.contains(SHA_A));
}

#[test]
fn verdict_rejects_mismatched_commit_symbolic_refs_and_missing_approved_sha_on_land() {
    let (mut store, _team_id) = init_review_team();
    let task = create_reviewed_task(&mut store, "worker1", "reviewer");

    // Symbolic ref names cannot be stored as commit SHAs.
    for bad in ["HEAD", "main", "feat/branch", "abc123", ""] {
        let err = store
            .apply(
                &seat("worker1"),
                RequestEnvelope::new(Op::Done {
                    task_id: Some(task.task_id.clone()),
                    result: "bad sha".to_string(),
                    branch: None,
                    commit_sha: Some(bad.to_string()),
                    outcome: DoneOutcome::Succeeded,
                    force: true,
                }),
            )
            .unwrap_err();
        assert!(
            matches!(err, Error::Validation(_)),
            "expected Validation for `{bad}`, got {err:?}"
        );
    }

    // Worker submits commit A.
    store
        .apply(
            &seat("worker1"),
            RequestEnvelope::new(Op::Done {
                task_id: Some(task.task_id.clone()),
                result: "Built A".to_string(),
                branch: None,
                commit_sha: Some(SHA_A.to_string()),
                outcome: DoneOutcome::Succeeded,
                force: true,
            }),
        )
        .unwrap();

    // Reviewer trying to pass with mismatched explicit commit B is rejected.
    let err = store
        .apply(
            &seat("reviewer"),
            RequestEnvelope::new(Op::Verdict {
                task_id: task.task_id.clone(),
                verdict: VerdictKind::Pass,
                body: "Wrong commit".to_string(),
                commit_sha: Some(SHA_B.to_string()),
            }),
        )
        .unwrap_err();
    assert!(
        matches!(err, Error::Validation(ref m) if m.contains(SHA_A) && m.contains(SHA_B)),
        "got {err:?}"
    );
    assert_eq!(
        show_task(&mut store, &task.task_id).status,
        TaskStatus::Review
    );

    // Non-git task passed without commit SHA still completes, but `TaskLand` fails closed.
    let no_sha_task = create_reviewed_task(&mut store, "worker2", "reviewer");
    store
        .apply(
            &seat("worker2"),
            RequestEnvelope::new(Op::Done {
                task_id: Some(no_sha_task.task_id.clone()),
                result: "Research doc".to_string(),
                branch: None,
                commit_sha: None,
                outcome: DoneOutcome::Succeeded,
                force: true,
            }),
        )
        .unwrap();
    let ReceiptData::VerdictResult { task: passed, .. } = store
        .apply(
            &seat("reviewer"),
            RequestEnvelope::new(Op::Verdict {
                task_id: no_sha_task.task_id.clone(),
                verdict: VerdictKind::Pass,
                body: "Looks good".to_string(),
                commit_sha: None,
            }),
        )
        .unwrap()
        .data
    else {
        panic!("expected VerdictResult");
    };
    assert!(passed.passed_verdict);
    assert_eq!(passed.approved_commit_sha, None);

    let land_err = store
        .apply(
            &seat("super"),
            RequestEnvelope::new(Op::TaskLand {
                task_id: no_sha_task.task_id,
                commit_sha: SHA_A.to_string(),
                source_commit_sha: Some(SHA_A.to_string()),
                base_branch: "main".to_string(),
                pushed: false,
                gates: vec![],
            }),
        )
        .unwrap_err();
    assert!(
        matches!(land_err, Error::Validation(ref m) if m.contains("approved commit SHA")),
        "expected missing approved SHA error, got {land_err:?}"
    );
}

#[test]
fn fix_verdict_and_reopen_clear_prior_commit_and_approval() {
    let (mut store, team_id) = init_review_team();
    let task = create_reviewed_task(&mut store, "worker1", "reviewer");

    // Round 0: worker submits A, reviewer requests FIX.
    store
        .apply(
            &seat("worker1"),
            RequestEnvelope::new(Op::Done {
                task_id: Some(task.task_id.clone()),
                result: "Attempt 1".to_string(),
                branch: None,
                commit_sha: Some(SHA_A.to_string()),
                outcome: DoneOutcome::Succeeded,
                force: true,
            }),
        )
        .unwrap();
    let ReceiptData::VerdictResult {
        task: after_fix, ..
    } = store
        .apply(
            &seat("reviewer"),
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
    assert_eq!(after_fix.commit_sha, None);
    assert_eq!(after_fix.approved_commit_sha, None);
    assert!(!after_fix.passed_verdict);

    // Historical submission still records round 0 commit A.
    let subs = store
        .list_task_submissions(&team_id, &task.task_id)
        .unwrap();
    assert_eq!(subs.len(), 1);
    assert_eq!(subs[0].commit_sha.as_deref(), Some(SHA_A));

    // Round 1: worker submits B, reviewer passes -> binds to B.
    store
        .apply(
            &seat("worker1"),
            RequestEnvelope::new(Op::Done {
                task_id: Some(task.task_id.clone()),
                result: "Attempt 2".to_string(),
                branch: None,
                commit_sha: Some(SHA_B.to_string()),
                outcome: DoneOutcome::Succeeded,
                force: true,
            }),
        )
        .unwrap();
    let ReceiptData::VerdictResult { task: passed, .. } = store
        .apply(
            &seat("reviewer"),
            RequestEnvelope::new(Op::Verdict {
                task_id: task.task_id.clone(),
                verdict: VerdictKind::Pass,
                body: "Approved B".to_string(),
                commit_sha: Some(SHA_B.to_string()),
            }),
        )
        .unwrap()
        .data
    else {
        panic!("expected VerdictResult");
    };
    assert_eq!(passed.approved_commit_sha.as_deref(), Some(SHA_B));

    // Reopen clears approval and commit SHA so old approval cannot be landed.
    let ReceiptData::Task(reopened) = store
        .apply(
            &seat("super"),
            RequestEnvelope::new(Op::TaskReopen {
                task: task.task_id.clone(),
                spec: "Another pass".to_string(),
            }),
        )
        .unwrap()
        .data
    else {
        panic!("expected Task");
    };
    assert!(!reopened.passed_verdict);
    assert_eq!(reopened.approved_commit_sha, None);
    assert_eq!(reopened.commit_sha, None);
}

#[test]
fn schema_v9_to_v10_migration_preserves_tasks_and_fails_closed_on_missing_approved_sha() {
    let tmp = TempDir::new().unwrap();
    let db_path = tmp.path().join("store.sqlite3");

    let (team_id, task_id) = {
        let mut store = Store::open(&db_path).unwrap();
        let team_id = store
            .apply(
                &human(),
                RequestEnvelope::new(Op::Init {
                    name: "mig-v10".to_string(),
                    template: Some(TemplateKind::ReviewCrew),
                    goal: None,
                    workspace_root: tmp.path().display().to_string(),
                    bootstrap_symlinks: vec![],
                    bootstrap_copies: vec![],
                }),
            )
            .unwrap()
            .team_id;
        let task = create_reviewed_task(&mut store, "worker1", "reviewer");
        store
            .apply(
                &seat("worker1"),
                RequestEnvelope::new(Op::Done {
                    task_id: Some(task.task_id.clone()),
                    result: "Legacy done".to_string(),
                    branch: None,
                    commit_sha: Some(SHA_A.to_string()),
                    outcome: DoneOutcome::Succeeded,
                    force: true,
                }),
            )
            .unwrap();
        store
            .apply(
                &seat("reviewer"),
                RequestEnvelope::new(Op::Verdict {
                    task_id: task.task_id.clone(),
                    verdict: VerdictKind::Pass,
                    body: "Legacy pass".to_string(),
                    commit_sha: None,
                }),
            )
            .unwrap();
        (team_id, task.task_id)
    };

    // Downgrade schema to v9 (without `approved_commit_sha`).
    {
        let raw = Connection::open(&db_path).unwrap();
        raw.execute_batch(
            "CREATE TABLE tasks_v9 (\n\
                 task_id TEXT PRIMARY KEY, team_id TEXT NOT NULL, parent_id TEXT,\n\
                 title TEXT NOT NULL, spec TEXT NOT NULL, placement TEXT,\n\
                 status TEXT NOT NULL DEFAULT 'ready',\n\
                 deps TEXT NOT NULL DEFAULT '[]', assignee_seat TEXT, reviewer_seat TEXT,\n\
                 review_round INTEGER NOT NULL DEFAULT 0, issue_ref TEXT, result TEXT,\n\
                 branch TEXT, commit_sha TEXT, created_by TEXT NOT NULL,\n\
                 created_at TEXT NOT NULL, updated_at TEXT NOT NULL, completed_at TEXT,\n\
                 priority TEXT NOT NULL DEFAULT 'P2', archived_at TEXT,\n\
                 budget_minutes INTEGER, budget_tokens INTEGER, started_at TEXT,\n\
                 gates TEXT NOT NULL DEFAULT '[]', passed_verdict INTEGER NOT NULL DEFAULT 0,\n\
                 submitted_by TEXT\n\
             );\n\
             INSERT INTO tasks_v9 SELECT \
                 task_id, team_id, parent_id, title, spec, placement, status, deps,\n\
                 assignee_seat, reviewer_seat, review_round, issue_ref, result, branch,\n\
                 commit_sha, created_by, created_at, updated_at, completed_at, priority,\n\
                 archived_at, budget_minutes, budget_tokens, started_at, gates, passed_verdict,\n\
                 submitted_by\n\
             FROM tasks;\n\
             DROP TABLE tasks;\n\
             ALTER TABLE tasks_v9 RENAME TO tasks;\n\
             PRAGMA user_version = 9;",
        )
        .unwrap();
        assert_eq!(read_user_version(&raw).unwrap(), 9);
    }

    // Read-only open on v9 DB succeeds without migrating.
    {
        let ro = Store::open_read_only(&db_path).unwrap();
        let proj = ro.team_projection(&team_id).unwrap();
        assert_eq!(proj.tasks.len(), 1);
        assert_eq!(proj.tasks[0].approved_commit_sha, None);
    }

    // Normal open upgrades v9 -> v10 cleanly, and legacy passed task without `approved_commit_sha`
    // fails closed on `TaskLand`.
    let mut store = Store::open(&db_path).unwrap();
    assert_eq!(
        read_user_version(store.connection()).unwrap(),
        SCHEMA_VERSION
    );
    let err = store
        .apply(
            &seat("super"),
            RequestEnvelope::new(Op::TaskLand {
                task_id,
                commit_sha: SHA_A.to_string(),
                source_commit_sha: Some(SHA_A.to_string()),
                base_branch: "main".to_string(),
                pushed: false,
                gates: vec![],
            }),
        )
        .unwrap_err();
    assert!(
        matches!(err, Error::Validation(ref m) if m.contains("approved commit SHA")),
        "expected fail-closed missing approved SHA error, got {err:?}"
    );
}
