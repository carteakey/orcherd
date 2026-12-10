//! Concurrent writers on one store file (`#28`): parallel `orcherd spawn` must wait on the
//! write lock instead of failing with `database is locked`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::{sync::Barrier, thread};

use tempfile::tempdir;

use crate::{Actor, Op, RequestEnvelope, Store, TaskPriority, TemplateKind};

fn human() -> Actor {
    Actor::Human {
        terminal: Some("t0".to_string()),
    }
}

fn task_create(title: String) -> Op {
    Op::TaskCreate {
        title: Some(title.clone()),
        spec: format!("Spec for {title}"),
        priority: TaskPriority::default(),
        deps: vec![],
        assign: None,
        reviewer: None,
        issue_ref: None,
        parent_id: None,
        placement: None,
        budget_minutes: None,
        budget_tokens: None,
        gates: vec![],
    }
}

#[test]
fn concurrent_writers_on_one_store_file_all_succeed() {
    const WRITERS: usize = 8;
    const OPS_EACH: usize = 15;

    let dir = tempdir().unwrap();
    let db = dir.path().join("orcherd.db");
    let team_id = Store::open(&db)
        .unwrap()
        .apply(
            &human(),
            RequestEnvelope::new(Op::Init {
                name: "race".to_string(),
                template: Some(TemplateKind::Small),
                goal: None,
                workspace_root: "/ws/race".to_string(),
                bootstrap_symlinks: vec![],
                bootstrap_copies: vec![],
            }),
        )
        .unwrap()
        .team_id;

    let barrier = Barrier::new(WRITERS);
    let failures: Vec<String> = thread::scope(|scope| {
        let handles: Vec<_> = (0..WRITERS)
            .map(|w| {
                let (db, team_id, barrier) = (&db, &team_id, &barrier);
                scope.spawn(move || {
                    // Each writer is its own process in production: its own connection.
                    let mut store = Store::open(db).unwrap();
                    barrier.wait();
                    let mut errors = Vec::new();
                    for i in 0..OPS_EACH {
                        let mut env = RequestEnvelope::new(task_create(format!("w{w}-t{i}")));
                        env.team = Some(team_id.clone());
                        if let Err(err) = store.apply(&human(), env) {
                            errors.push(err.to_string());
                        }
                    }
                    errors
                })
            })
            .collect();
        handles.into_iter().flat_map(|h| h.join().unwrap()).collect()
    });

    assert!(failures.is_empty(), "{} writes failed: {:?}", failures.len(), &failures[..failures.len().min(3)]);
    let tasks: i64 = Store::open(&db)
        .unwrap()
        .connection()
        .query_row("SELECT COUNT(*) FROM tasks", [], |r| r.get(0))
        .unwrap();
    assert_eq!(tasks, (WRITERS * OPS_EACH) as i64);
}

#[test]
fn concurrent_store_open_on_fresh_db_all_succeed() {
    const OPENERS: usize = 8;

    let dir = tempdir().unwrap();
    let db = dir.path().join("fresh.sqlite3");
    let barrier = Barrier::new(OPENERS);

    let failures: Vec<String> = thread::scope(|scope| {
        let handles: Vec<_> = (0..OPENERS)
            .map(|_| {
                let (db, barrier) = (&db, &barrier);
                scope.spawn(move || {
                    barrier.wait();
                    Store::open(db).err().map(|e| e.to_string())
                })
            })
            .collect();
        handles.into_iter().filter_map(|h| h.join().unwrap()).collect()
    });

    assert!(
        failures.is_empty(),
        "{} opens failed: {:?}",
        failures.len(),
        &failures[..failures.len().min(3)]
    );
    let store = Store::open(&db).unwrap();
    let ver = crate::schema::read_user_version(store.connection()).unwrap();
    assert_eq!(ver, crate::schema::SCHEMA_VERSION);
    let journal_mode: String = store
        .connection()
        .query_row("PRAGMA journal_mode;", [], |r| r.get(0))
        .unwrap();
    assert_eq!(journal_mode.to_ascii_lowercase(), "wal");
}
