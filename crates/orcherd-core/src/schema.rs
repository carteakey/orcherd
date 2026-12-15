//! SQLite WAL initialization, `PRAGMA user_version` guard, and schema DDL (`SPEC.md` §4).

use std::{thread, time::Duration};

use rusqlite::{Connection, ErrorCode, Transaction, TransactionBehavior};

use crate::error::{Error, Result};

/// Current supported SQLite schema version (`PRAGMA user_version`).
pub const SCHEMA_VERSION: u32 = 10;

const SCHEMA_V1_DDL: &str = r#"
CREATE TABLE IF NOT EXISTS teams (
    team_id             TEXT PRIMARY KEY,
    name                TEXT NOT NULL UNIQUE,
    goal                TEXT NOT NULL DEFAULT '',
    template            TEXT,
    workspace_root      TEXT NOT NULL,
    bootstrap_symlinks  TEXT NOT NULL DEFAULT '[]',
    bootstrap_copies    TEXT NOT NULL DEFAULT '[]',
    paused_at           TEXT,
    created_at          TEXT NOT NULL,
    updated_at          TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS seats (
    team_id             TEXT NOT NULL,
    seat_id             TEXT NOT NULL,
    name                TEXT NOT NULL,
    role                TEXT NOT NULL DEFAULT 'worker'
                        CHECK(role IN ('supervisor', 'reviewer', 'planner', 'worker', 'peer')),
    agent               TEXT NOT NULL,
    model               TEXT,
    account             TEXT,
    effort              TEXT,
    address_kind        TEXT NOT NULL DEFAULT 'none',
    address_machine     TEXT,
    address_terminal    TEXT,
    worktree_path       TEXT,
    branch              TEXT,
    keep_open           INTEGER NOT NULL DEFAULT 1,
    resume_session      TEXT,
    standing_brief      TEXT,
    paused_at           TEXT,
    last_seen_at        TEXT,
    created_at          TEXT NOT NULL,
    updated_at          TEXT NOT NULL,
    PRIMARY KEY (team_id, seat_id),
    UNIQUE (team_id, name)
);

CREATE TABLE IF NOT EXISTS tasks (
    task_id             TEXT PRIMARY KEY,
    team_id             TEXT NOT NULL,
    parent_id           TEXT,
    title               TEXT NOT NULL,
    spec                TEXT NOT NULL,
    placement           TEXT,
    status              TEXT NOT NULL DEFAULT 'ready'
                        CHECK(status IN (
                            'pending', 'ready', 'assigned', 'in_progress',
                            'blocked', 'review', 'completed', 'failed', 'cancelled'
                        )),
    deps                TEXT NOT NULL DEFAULT '[]',
    assignee_seat       TEXT,
    reviewer_seat       TEXT,
    review_round        INTEGER NOT NULL DEFAULT 0,
    issue_ref           TEXT,
    result              TEXT,
    branch              TEXT,
    commit_sha          TEXT,
    created_by          TEXT NOT NULL,
    created_at          TEXT NOT NULL,
    updated_at          TEXT NOT NULL,
    completed_at        TEXT
);
CREATE INDEX IF NOT EXISTS idx_tasks_team_status ON tasks(team_id, status);
CREATE INDEX IF NOT EXISTS idx_tasks_assignee ON tasks(team_id, assignee_seat, status);

CREATE TABLE IF NOT EXISTS dispatches (
    dispatch_id          TEXT PRIMARY KEY,
    team_id              TEXT NOT NULL,
    task_id              TEXT NOT NULL,
    seat_id              TEXT NOT NULL,
    retry_of_dispatch_id TEXT,
    state                TEXT NOT NULL DEFAULT 'starting'
                         CHECK(state IN (
                             'starting', 'ready', 'working',
                             'settled_succeeded', 'settled_failed',
                             'stopping', 'stop_unknown', 'stopped',
                             'abandoned', 'circuit_broken'
                         )),
    stage                TEXT NOT NULL DEFAULT 'accepted',
    failure_count        INTEGER NOT NULL DEFAULT 0,
    stop_reason          TEXT,
    machine              TEXT,
    terminal_address     TEXT,
    worktree_path        TEXT,
    consumer_generation  INTEGER NOT NULL DEFAULT 0,
    created_at           TEXT NOT NULL,
    updated_at           TEXT NOT NULL,
    settled_at           TEXT
);
CREATE INDEX IF NOT EXISTS idx_dispatches_task ON dispatches(task_id);
CREATE INDEX IF NOT EXISTS idx_dispatches_seat ON dispatches(team_id, seat_id, state);

CREATE TABLE IF NOT EXISTS gates (
    gate_id             TEXT PRIMARY KEY,
    team_id             TEXT NOT NULL,
    task_id             TEXT,
    dispatch_id         TEXT,
    kind                TEXT NOT NULL
                        CHECK(kind IN ('question', 'approval_role', 'approval_remove', 'escalation')),
    asked_by_seat       TEXT NOT NULL,
    to_seat             TEXT NOT NULL,
    question            TEXT NOT NULL,
    payload_json        TEXT NOT NULL DEFAULT '{}',
    status              TEXT NOT NULL DEFAULT 'pending'
                        CHECK(status IN ('pending', 'resolved', 'denied')),
    resolution          TEXT,
    resolved_by         TEXT,
    created_at          TEXT NOT NULL,
    resolved_at         TEXT
);
CREATE INDEX IF NOT EXISTS idx_gates_team_status ON gates(team_id, status);

CREATE TABLE IF NOT EXISTS bulletin (
    seq                 INTEGER PRIMARY KEY AUTOINCREMENT,
    post_id             TEXT NOT NULL UNIQUE,
    team_id             TEXT NOT NULL,
    author_seat         TEXT NOT NULL,
    reply_to_post_id    TEXT,
    kind                TEXT NOT NULL DEFAULT 'post'
                        CHECK(kind IN ('post', 'verdict', 'handoff', 'authorized', 'system')),
    subject             TEXT NOT NULL DEFAULT '',
    body                TEXT NOT NULL,
    mentions_json       TEXT NOT NULL DEFAULT '[]',
    created_at          TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_bulletin_team_seq ON bulletin(team_id, seq);

CREATE TABLE IF NOT EXISTS findings (
    finding_id          TEXT PRIMARY KEY,
    team_id             TEXT NOT NULL,
    author_seat         TEXT NOT NULL,
    task_id             TEXT,
    title               TEXT NOT NULL,
    evidence            TEXT NOT NULL,
    confidence          TEXT NOT NULL DEFAULT 'high'
                        CHECK(confidence IN ('low', 'medium', 'high', 'verified')),
    created_at          TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_findings_team ON findings(team_id, created_at);

CREATE TABLE IF NOT EXISTS inbox (
    seq                 INTEGER PRIMARY KEY AUTOINCREMENT,
    item_id             TEXT NOT NULL UNIQUE,
    team_id             TEXT NOT NULL,
    to_seat             TEXT NOT NULL,
    from_seat           TEXT NOT NULL,
    kind                TEXT NOT NULL
                        CHECK(kind IN (
                            'assigned', 'dispatch', 'follow_up', 'mention',
                            'question', 'gate_resolved', 'worker_done',
                            'review_requested', 'verdict', 'escalation', 'notice'
                        )),
    ref_id              TEXT NOT NULL,
    subject             TEXT NOT NULL,
    body                TEXT NOT NULL,
    created_at          TEXT NOT NULL,
    delivered_at        TEXT,
    read_at             TEXT
);
CREATE INDEX IF NOT EXISTS idx_inbox_unread ON inbox(team_id, to_seat, read_at, seq);
CREATE INDEX IF NOT EXISTS idx_inbox_undelivered ON inbox(team_id, to_seat, delivered_at, seq);

CREATE TABLE IF NOT EXISTS doorbell (
    team_id             TEXT NOT NULL,
    seat_id             TEXT NOT NULL,
    rung_through_seq    INTEGER NOT NULL DEFAULT 0,
    rung_at             TEXT,
    attempts            INTEGER NOT NULL DEFAULT 0,
    outcome             TEXT,
    PRIMARY KEY (team_id, seat_id)
);

CREATE TABLE IF NOT EXISTS mutation_receipts (
    caller_id           TEXT NOT NULL,
    request_id          TEXT NOT NULL,
    op                  TEXT NOT NULL,
    payload_hash        TEXT NOT NULL,
    state               TEXT NOT NULL DEFAULT 'completed'
                        CHECK(state IN ('pending', 'completed')),
    receipt_json        TEXT NOT NULL,
    created_at          TEXT NOT NULL,
    PRIMARY KEY (caller_id, request_id)
);

CREATE TABLE IF NOT EXISTS audit (
    seq                 INTEGER PRIMARY KEY AUTOINCREMENT,
    team_id             TEXT NOT NULL,
    actor               TEXT NOT NULL,
    terminal            TEXT,
    op                  TEXT NOT NULL,
    ref_id              TEXT,
    detail_json         TEXT NOT NULL DEFAULT '{}',
    at                  TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_audit_team_seq ON audit(team_id, seq);
"#;

/// Read `PRAGMA user_version` from a SQLite connection.
pub fn read_user_version(conn: &Connection) -> Result<u32> {
    let version: u32 = conn.query_row("PRAGMA user_version;", [], |row| row.get(0))?;
    Ok(version)
}

fn is_sqlite_busy(err: &rusqlite::Error) -> bool {
    matches!(
        err,
        rusqlite::Error::SqliteFailure(code, _)
            if matches!(code.code, ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked)
    )
}

/// Switches a file-backed database to WAL mode, retrying brief `SQLITE_BUSY` races when
/// multiple processes open a brand-new store simultaneously.
fn enable_wal(conn: &Connection) -> Result<()> {
    const MAX_ATTEMPTS: usize = 50;
    for attempt in 0..MAX_ATTEMPTS {
        let backoff = Duration::from_millis((attempt as u64 + 1) * 5).min(Duration::from_millis(50));
        match conn.query_row("PRAGMA journal_mode;", [], |row| row.get::<_, String>(0)) {
            Ok(mode) if mode.eq_ignore_ascii_case("wal") || mode.eq_ignore_ascii_case("memory") => {
                return Ok(());
            }
            Ok(_) => {}
            Err(err) if is_sqlite_busy(&err) && attempt + 1 < MAX_ATTEMPTS => {
                thread::sleep(backoff);
                continue;
            }
            Err(err) => return Err(err.into()),
        }
        match conn.execute_batch("PRAGMA journal_mode = WAL;") {
            Ok(()) => return Ok(()),
            Err(err) if is_sqlite_busy(&err) && attempt + 1 < MAX_ATTEMPTS => {
                thread::sleep(backoff);
            }
            Err(err) => return Err(err.into()),
        }
    }
    Ok(())
}

/// Configure WAL pragmas, verify `user_version <= SCHEMA_VERSION`, and apply schema migrations.
pub fn init_schema(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "PRAGMA busy_timeout = 5000;\n\
         PRAGMA foreign_keys = ON;",
    )?;
    enable_wal(conn)?;

    let found = read_user_version(conn)?;
    if found > SCHEMA_VERSION {
        return Err(Error::SchemaTooNew {
            found,
            supported: SCHEMA_VERSION,
        });
    }
    if found == SCHEMA_VERSION {
        return Ok(());
    }

    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
    let found = read_user_version(&tx)?;
    if found > SCHEMA_VERSION {
        return Err(Error::SchemaTooNew {
            found,
            supported: SCHEMA_VERSION,
        });
    }
    if found == SCHEMA_VERSION {
        tx.commit()?;
        return Ok(());
    }

    if found < 1 {
        tx.execute_batch(SCHEMA_V1_DDL)?;
    }
    if found < 2 {
        // v2: why a team is frozen (`orcherd freeze`), shown to every caller it refuses.
        add_column_if_missing(&tx, "teams", "paused_reason", "TEXT")?;
    }
    if found < 3 {
        // v3: scope `mutation_receipts` by `team_id` so `--request-id` never collides across teams.
        migrate_v3_mutation_receipts(&tx)?;
    }
    if found < 4 {
        // v4: task priority (P0..P3, default P2) for mechanical priority-then-age ordering (#3).
        add_column_if_missing(
            &tx,
            "tasks",
            "priority",
            "TEXT NOT NULL DEFAULT 'P2' CHECK(priority IN ('P0', 'P1', 'P2', 'P3'))",
        )?;
    }
    if found < 5 {
        // v5: non-destructive archiving for finished tasks & old bulletin posts, plus
        // per-seat bulletin read cursor for live default reads (#2).
        add_column_if_missing(&tx, "tasks", "archived_at", "TEXT")?;
        add_column_if_missing(&tx, "bulletin", "archived_at", "TEXT")?;
        add_column_if_missing(
            &tx,
            "seats",
            "bulletin_read_seq",
            "INTEGER NOT NULL DEFAULT 0",
        )?;
    }
    if found < 6 {
        // v6: per-task time/token budgets and active start timestamp (#4).
        add_column_if_missing(&tx, "tasks", "budget_minutes", "INTEGER")?;
        add_column_if_missing(&tx, "tasks", "budget_tokens", "INTEGER")?;
        add_column_if_missing(&tx, "tasks", "started_at", "TEXT")?;
    }
    if found < 7 {
        // v7: per-task verification gate commands and passing-verdict flag for `orcherd land` (#5).
        add_column_if_missing(&tx, "tasks", "gates", "TEXT NOT NULL DEFAULT '[]'")?;
        add_column_if_missing(
            &tx,
            "tasks",
            "passed_verdict",
            "INTEGER NOT NULL DEFAULT 0",
        )?;
    }
    if found < 8 {
        // v8: allow `'peer'` in `seats.role` for lightweight remote/non-seat peer registration (#21).
        migrate_v8_seats_peer_role(&tx)?;
    }
    if found < 9 {
        // v9: track actual submitter on tasks and per-review-round submission history.
        add_column_if_missing(&tx, "tasks", "submitted_by", "TEXT")?;
        tx.execute_batch(TASK_SUBMISSIONS_V9_DDL)?;
    }
    if found < 10 {
        // v10: bind PASS verdicts to the reviewed commit SHA for `orcherd land`.
        add_column_if_missing(&tx, "tasks", "approved_commit_sha", "TEXT")?;
    }
    tx.execute_batch(&format!("PRAGMA user_version = {SCHEMA_VERSION};"))?;
    tx.commit()?;

    Ok(())
}

/// Adds a column to `table` only when it is not already present (checked via `PRAGMA table_info`).
fn add_column_if_missing(conn: &Connection, table: &str, column: &str, definition: &str) -> Result<()> {
    let mut stmt = conn.prepare(&format!("PRAGMA table_info({table});"))?;
    let exists = stmt
        .query_map([], |row| row.get::<_, String>(1))?
        .filter_map(std::result::Result::ok)
        .any(|name| name == column);
    if !exists {
        conn.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {column} {definition};"))?;
    }
    Ok(())
}

const MUTATION_RECEIPTS_V3_DDL: &str = r#"
CREATE TABLE mutation_receipts_v3 (
    team_id             TEXT NOT NULL DEFAULT '',
    caller_id           TEXT NOT NULL,
    request_id          TEXT NOT NULL,
    op                  TEXT NOT NULL,
    payload_hash        TEXT NOT NULL,
    state               TEXT NOT NULL DEFAULT 'completed'
                        CHECK(state IN ('pending', 'completed')),
    receipt_json        TEXT NOT NULL,
    created_at          TEXT NOT NULL,
    PRIMARY KEY (team_id, caller_id, request_id)
);
"#;

fn migrate_v3_mutation_receipts(conn: &Connection) -> Result<()> {
    conn.execute_batch(MUTATION_RECEIPTS_V3_DDL)?;
    let existing: Vec<(String, String, String, String, String, String, String)> = {
        let mut stmt = conn.prepare(
            "SELECT caller_id, request_id, op, payload_hash, state, receipt_json, created_at FROM mutation_receipts",
        )?;
        stmt.query_map([], |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
                row.get(5)?,
                row.get(6)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?
    };
    {
        let mut insert = conn.prepare(
            "INSERT OR REPLACE INTO mutation_receipts_v3 \
             (team_id, caller_id, request_id, op, payload_hash, state, receipt_json, created_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        )?;
        for (caller_id, request_id, op, payload_hash, state, receipt_json, created_at) in existing {
            let team_id = if op == "init" {
                String::new()
            } else {
                serde_json::from_str::<serde_json::Value>(&receipt_json)
                    .ok()
                    .and_then(|v| v.get("team_id").and_then(|t| t.as_str()).map(str::to_owned))
                    .unwrap_or_default()
            };
            insert.execute(rusqlite::params![
                team_id,
                caller_id,
                request_id,
                op,
                payload_hash,
                state,
                receipt_json,
                created_at,
            ])?;
        }
    }
    conn.execute_batch(
        "DROP TABLE mutation_receipts;\n\
         ALTER TABLE mutation_receipts_v3 RENAME TO mutation_receipts;",
    )?;
    Ok(())
}

const SEATS_V8_DDL: &str = r#"
CREATE TABLE seats_v8 (
    team_id             TEXT NOT NULL,
    seat_id             TEXT NOT NULL,
    name                TEXT NOT NULL,
    role                TEXT NOT NULL DEFAULT 'worker'
                        CHECK(role IN ('supervisor', 'reviewer', 'planner', 'worker', 'peer')),
    agent               TEXT NOT NULL,
    model               TEXT,
    account             TEXT,
    effort              TEXT,
    address_kind        TEXT NOT NULL DEFAULT 'none',
    address_machine     TEXT,
    address_terminal    TEXT,
    worktree_path       TEXT,
    branch              TEXT,
    keep_open           INTEGER NOT NULL DEFAULT 1,
    resume_session      TEXT,
    standing_brief      TEXT,
    paused_at           TEXT,
    last_seen_at        TEXT,
    created_at          TEXT NOT NULL,
    updated_at          TEXT NOT NULL,
    bulletin_read_seq   INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (team_id, seat_id),
    UNIQUE (team_id, name)
);
"#;

fn migrate_v8_seats_peer_role(conn: &Connection) -> Result<()> {
    let ddl: String = conn.query_row(
        "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'seats'",
        [],
        |row| row.get(0),
    )?;
    if ddl.contains("'peer'") {
        return Ok(());
    }
    conn.execute_batch(SEATS_V8_DDL)?;
    conn.execute_batch(
        "INSERT INTO seats_v8 \
         (team_id, seat_id, name, role, agent, model, account, effort, \
          address_kind, address_machine, address_terminal, worktree_path, branch, \
          keep_open, resume_session, standing_brief, paused_at, last_seen_at, \
          created_at, updated_at, bulletin_read_seq) \
         SELECT team_id, seat_id, name, role, agent, model, account, effort, \
          address_kind, address_machine, address_terminal, worktree_path, branch, \
          keep_open, resume_session, standing_brief, paused_at, last_seen_at, \
          created_at, updated_at, bulletin_read_seq \
         FROM seats;\n\
         DROP TABLE seats;\n\
         ALTER TABLE seats_v8 RENAME TO seats;",
    )?;
    Ok(())
}

const TASK_SUBMISSIONS_V9_DDL: &str = r#"
CREATE TABLE IF NOT EXISTS task_submissions (
    seq                 INTEGER PRIMARY KEY AUTOINCREMENT,
    task_id             TEXT NOT NULL,
    team_id             TEXT NOT NULL,
    review_round        INTEGER NOT NULL,
    submitter_seat      TEXT NOT NULL,
    submitter_agent     TEXT,
    outcome             TEXT NOT NULL DEFAULT 'succeeded'
                        CHECK(outcome IN ('succeeded', 'partial', 'failed')),
    branch              TEXT,
    commit_sha          TEXT,
    submitted_at        TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_task_submissions_task_round
    ON task_submissions(team_id, task_id, review_round, seq);
"#;
