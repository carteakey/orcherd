//! Live bulletin cursor reads and non-destructive archiving for finished tasks
//! and old bulletin posts (#2).

use rusqlite::{Connection, OptionalExtension, params};

use super::OpOutcome;
use super::supervise::require_supervisor;
use crate::error::Result;
use crate::store::{list_posts_filtered, resolve_seat};
use crate::types::{Actor, ReceiptData};

/// Archives finished (`completed`, `failed`, `cancelled`) non-archived tasks.
/// Supervisor or human only. Archived rows remain in SQLite for `task show`,
/// `log`, findings, and explicit `--archived` queries.
pub(super) fn exec_task_archive(
    conn: &Connection,
    team_id: &str,
    actor: &Actor,
    now: &str,
    done_before: Option<&str>,
    limit: Option<usize>,
) -> Result<OpOutcome> {
    require_supervisor(conn, team_id, actor, "archive tasks")?;

    let mut sql = String::from(
        "SELECT task_id FROM tasks \
         WHERE team_id = ?1 \
           AND status IN ('completed', 'failed', 'cancelled') \
           AND archived_at IS NULL",
    );
    if done_before.is_some() {
        sql.push_str(" AND COALESCE(completed_at, updated_at) <= ?2");
    }
    sql.push_str(" ORDER BY COALESCE(completed_at, updated_at) ASC, rowid ASC");
    if let Some(lim) = limit {
        sql.push_str(&format!(" LIMIT {lim}"));
    }

    let ids: Vec<String> = if let Some(cutoff) = done_before {
        let mut stmt = conn.prepare(&sql)?;
        stmt.query_map(params![team_id, cutoff], |row| row.get(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?
    } else {
        let mut stmt = conn.prepare(&sql)?;
        stmt.query_map(params![team_id], |row| row.get(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?
    };

    for id in &ids {
        conn.execute(
            "UPDATE tasks SET archived_at = ?1 WHERE team_id = ?2 AND task_id = ?3 AND archived_at IS NULL",
            params![now, team_id, id],
        )?;
    }

    Ok(OpOutcome::simple(
        team_id,
        ids.first().cloned(),
        ReceiptData::ArchiveResult {
            archived_count: ids.len(),
            ids,
        },
    ))
}

/// Lists bulletin posts. For agent seats, defaults to non-archived posts after the
/// caller's last-read cursor (`seats.bulletin_read_seq`), advancing the cursor unless
/// `peek` is set, and reporting any omitted earlier post count in `next`.
#[allow(clippy::too_many_arguments)]
pub(super) fn exec_bulletin_list(
    conn: &Connection,
    team_id: &str,
    actor: &Actor,
    after_seq: Option<i64>,
    limit: Option<usize>,
    include_all: bool,
    include_archived: bool,
    peek: bool,
) -> Result<OpOutcome> {
    let use_seat_cursor = after_seq.is_none() && !include_all && !include_archived;
    let caller_seat = if use_seat_cursor {
        match actor {
            Actor::Seat { seat_name, .. } => resolve_seat(conn, team_id, seat_name).ok(),
            Actor::Human { .. } => None,
        }
    } else {
        None
    };

    let (effective_after, earlier_count) = if let Some(ref seat) = caller_seat {
        let cursor: i64 = conn
            .query_row(
                "SELECT bulletin_read_seq FROM seats WHERE team_id = ?1 AND seat_id = ?2",
                params![team_id, seat.seat_id],
                |row| row.get(0),
            )
            .optional()?
            .unwrap_or(0);
        let earlier: i64 = conn.query_row(
            "SELECT COUNT(*) FROM bulletin WHERE team_id = ?1 AND archived_at IS NULL AND seq <= ?2",
            params![team_id, cursor],
            |row| row.get(0),
        )?;
        (Some(cursor), usize::try_from(earlier).unwrap_or(0))
    } else {
        (after_seq, 0)
    };

    let posts = list_posts_filtered(
        conn,
        team_id,
        effective_after,
        limit,
        include_all,
        include_archived,
    )?;

    if let Some(ref seat) = caller_seat
        && !peek
        && let Some(max_seq) = posts.last().map(|p| p.seq)
    {
        conn.execute(
            "UPDATE seats SET bulletin_read_seq = MAX(bulletin_read_seq, ?1) WHERE team_id = ?2 AND seat_id = ?3",
            params![max_seq, team_id, seat.seat_id],
        )?;
    }

    let next = if earlier_count > 0 {
        Some(format!(
            "{earlier_count} earlier post(s) omitted; run `orcherd bulletin list --all` to see all"
        ))
    } else {
        None
    };

    Ok(OpOutcome {
        team_id: team_id.to_string(),
        ref_id: None,
        next,
        audit_detail: None,
        data: ReceiptData::Posts(posts),
    })
}

/// Archives non-archived bulletin posts (all or those created at/before `before`).
/// Supervisor or human only.
pub(super) fn exec_bulletin_archive(
    conn: &Connection,
    team_id: &str,
    actor: &Actor,
    now: &str,
    before: Option<&str>,
    limit: Option<usize>,
) -> Result<OpOutcome> {
    require_supervisor(conn, team_id, actor, "archive bulletin posts")?;

    let mut sql = String::from(
        "SELECT post_id FROM bulletin WHERE team_id = ?1 AND archived_at IS NULL",
    );
    if before.is_some() {
        sql.push_str(" AND created_at <= ?2");
    }
    sql.push_str(" ORDER BY seq ASC");
    if let Some(lim) = limit {
        sql.push_str(&format!(" LIMIT {lim}"));
    }

    let ids: Vec<String> = if let Some(cutoff) = before {
        let mut stmt = conn.prepare(&sql)?;
        stmt.query_map(params![team_id, cutoff], |row| row.get(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?
    } else {
        let mut stmt = conn.prepare(&sql)?;
        stmt.query_map(params![team_id], |row| row.get(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?
    };

    for id in &ids {
        conn.execute(
            "UPDATE bulletin SET archived_at = ?1 WHERE team_id = ?2 AND post_id = ?3 AND archived_at IS NULL",
            params![now, team_id, id],
        )?;
    }

    Ok(OpOutcome::simple(
        team_id,
        ids.first().cloned(),
        ReceiptData::ArchiveResult {
            archived_count: ids.len(),
            ids,
        },
    ))
}
