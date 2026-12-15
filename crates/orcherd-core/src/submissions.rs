//! Per-round task submission tracking and seat identity enforcement helpers.

use std::str::FromStr;

use rusqlite::{Connection, OptionalExtension, Row, params};

use crate::error::{Error, Result};
use crate::store::{check_reviewer_blindness, map_seat};
use crate::types::{Actor, DoneOutcome, Seat, Task, TaskSubmission};

/// Looks up a seat strictly by exact normalized `name` or exact `seat_id` (no prefix matching),
/// so authorization checks never let a short prefix like `r` impersonate `reviewer`.
pub(crate) fn resolve_seat_exact(
    conn: &Connection,
    team_id: &str,
    name_or_id: &str,
) -> Result<Option<Seat>> {
    let q = name_or_id.trim().trim_start_matches('@');
    if q.is_empty() {
        return Ok(None);
    }
    Ok(conn
        .query_row(
            "SELECT * FROM seats WHERE team_id = ?1 AND (name = ?2 OR seat_id = ?2)",
            params![team_id, q],
            map_seat,
        )
        .optional()?)
}

/// Returns `true` when two seat references identify the same seat (by exact normalized name or `seat_id`).
pub(crate) fn seats_match(conn: &Connection, team_id: &str, a: &str, b: &str) -> Result<bool> {
    let a = a.trim().trim_start_matches('@');
    let b = b.trim().trim_start_matches('@');
    if a.is_empty() || b.is_empty() {
        return Ok(false);
    }
    if a == b {
        return Ok(true);
    }
    Ok(matches!(
        (
            resolve_seat_exact(conn, team_id, a)?,
            resolve_seat_exact(conn, team_id, b)?,
        ),
        (Some(sa), Some(sb)) if sa.seat_id == sb.seat_id
    ))
}

/// Resolves the canonical submitter name and agent for an actor submitting `done`.
pub(crate) fn canonical_submitter(
    actor: &Actor,
    caller_seat: Option<&Seat>,
) -> (String, Option<String>) {
    if let Some(seat) = caller_seat {
        (seat.name.clone(), Some(seat.agent.clone()))
    } else {
        (
            actor
                .actor_name()
                .trim()
                .trim_start_matches('@')
                .to_string(),
            None,
        )
    }
}

pub(crate) fn map_task_submission(row: &Row<'_>) -> rusqlite::Result<TaskSubmission> {
    let outcome_str: String = row.get("outcome")?;
    Ok(TaskSubmission {
        seq: row.get("seq")?,
        task_id: row.get("task_id")?,
        team_id: row.get("team_id")?,
        review_round: row.get("review_round")?,
        submitter_seat: row.get("submitter_seat")?,
        submitter_agent: row.get("submitter_agent")?,
        outcome: DoneOutcome::from_str(&outcome_str).unwrap_or_default(),
        branch: row.get("branch")?,
        commit_sha: row.get("commit_sha")?,
        submitted_at: row.get("submitted_at")?,
    })
}

/// Records a `done` submission for `(team_id, task_id, review_round)`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn record_task_submission(
    conn: &Connection,
    team_id: &str,
    task_id: &str,
    review_round: u32,
    submitter_seat: &str,
    submitter_agent: Option<&str>,
    outcome: DoneOutcome,
    branch: Option<&str>,
    commit_sha: Option<&str>,
    now: &str,
) -> Result<TaskSubmission> {
    conn.execute(
        "INSERT INTO task_submissions \
         (task_id, team_id, review_round, submitter_seat, submitter_agent, outcome, branch, commit_sha, submitted_at) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        params![
            task_id,
            team_id,
            review_round,
            submitter_seat,
            submitter_agent,
            outcome.as_str(),
            branch,
            commit_sha,
            now
        ],
    )?;
    let seq = conn.last_insert_rowid();
    Ok(conn.query_row(
        "SELECT * FROM task_submissions WHERE seq = ?1",
        params![seq],
        map_task_submission,
    )?)
}

/// Lists all recorded `done` submissions for a task in chronological order.
pub(crate) fn list_task_submissions(
    conn: &Connection,
    team_id: &str,
    task_id: &str,
) -> Result<Vec<TaskSubmission>> {
    let mut stmt = conn.prepare(
        "SELECT * FROM task_submissions \
         WHERE team_id = ?1 AND task_id = ?2 \
         ORDER BY seq ASC",
    )?;
    let rows = stmt
        .query_map(params![team_id, task_id], map_task_submission)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// Lists all distinct submitter seats recorded for a task's specific review round.
pub(crate) fn list_round_submitters(
    conn: &Connection,
    team_id: &str,
    task_id: &str,
    review_round: u32,
) -> Result<Vec<String>> {
    let mut stmt = conn.prepare(
        "SELECT DISTINCT submitter_seat FROM task_submissions \
         WHERE team_id = ?1 AND task_id = ?2 AND review_round = ?3 \
         ORDER BY seq ASC",
    )?;
    let rows = stmt
        .query_map(params![team_id, task_id, review_round], |row| row.get(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// Validates and normalizes a Git commit SHA (7..=64 ASCII hexadecimal chars, lowercased)
/// so symbolic refs like `HEAD` or branch names can never be stored as an approved commit.
pub(crate) fn normalize_commit_sha(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.len() < 7
        || trimmed.len() > 64
        || !trimmed.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Err(Error::validation(format!(
            "invalid commit SHA `{trimmed}`: expected 7..=64 hexadecimal characters"
        )));
    }
    Ok(trimmed.to_ascii_lowercase())
}

/// Returns `true` when `source_sha` matches `approved_sha` (exact match, or a full 40/64-char
/// commit OID matching an approved hex prefix of at least 7 chars). Never allows a shorter
/// `source_sha` to match a longer `approved_sha`.
pub(crate) fn commit_sha_matches_approved(source_sha: &str, approved_sha: &str) -> bool {
    let src = source_sha.trim().to_ascii_lowercase();
    let app = approved_sha.trim().to_ascii_lowercase();
    if src == app {
        return true;
    }
    matches!(src.len(), 40 | 64) && app.len() >= 7 && app.len() < src.len() && src.starts_with(&app)
}

/// Rejects `reviewer` if it matches the task's `submitted_by` or any recorded submitter
/// for the task's current `review_round`.
pub(crate) fn check_round_submitters_blindness(
    conn: &Connection,
    team_id: &str,
    task: &Task,
    reviewer: &str,
) -> Result<()> {
    if let Some(submitter) = task.submitted_by.as_deref() {
        check_reviewer_blindness(conn, team_id, submitter, reviewer)?;
    }
    for submitter in list_round_submitters(conn, team_id, &task.task_id, task.review_round)? {
        check_reviewer_blindness(conn, team_id, &submitter, reviewer)?;
    }
    Ok(())
}
