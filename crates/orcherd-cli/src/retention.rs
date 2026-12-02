//! Duration/cutoff parsing and bounded daemon retention sweeps for archived tasks
//! and old bulletin posts (#2).

use crate::worktree::ProjectConfigFile;
use chrono::{DateTime, Duration as ChronoDuration, SecondsFormat, Utc};
use orcherd_core::{Actor, Op, ReceiptData, RequestEnvelope, Store};
use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};

/// Minimum interval between retention sweeps for the same team in `orcherd daemon`.
pub const RETENTION_EVERY: Duration = Duration::from_secs(5 * 60);

/// Maximum rows archived per daemon sweep pass to keep SQLite transactions bounded.
pub const DAEMON_ARCHIVE_BATCH: usize = 100;

/// Parses a human duration such as `30m`, `24h`, `7d`, `60s`, or `2w`.
pub fn parse_duration_spec(raw: &str) -> Result<Duration, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("duration cannot be empty; expected e.g. `24h`, `7d`, or `30m`".to_owned());
    }
    let split = trimmed
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(trimmed.len());
    let (num_str, unit) = trimmed.split_at(split);
    if num_str.is_empty() || unit.is_empty() {
        return Err(format!(
            "invalid duration `{raw}`; expected `<number><s|m|h|d|w>` (e.g. `24h`, `7d`)"
        ));
    }
    let value: u64 = num_str
        .parse()
        .map_err(|e| format!("invalid duration `{raw}`: {e}"))?;
    let mult = match unit {
        "s" | "sec" | "secs" => 1u64,
        "m" | "min" | "mins" => 60,
        "h" | "hr" | "hrs" => 60 * 60,
        "d" | "day" | "days" => 24 * 60 * 60,
        "w" | "wk" | "wks" => 7 * 24 * 60 * 60,
        _ => {
            return Err(format!(
                "unknown duration unit `{unit}` in `{raw}`; expected `s`, `m`, `h`, `d`, or `w`"
            ));
        }
    };
    value
        .checked_mul(mult)
        .map(Duration::from_secs)
        .ok_or_else(|| format!("duration `{raw}` overflows"))
}

/// Converts a CLI/config cutoff argument into an RFC3339 UTC timestamp.
/// Accepts either an explicit RFC3339 timestamp or a relative duration (`24h`, `7d`).
pub fn parse_cutoff_iso(raw: &str, now_utc: DateTime<Utc>) -> Result<String, String> {
    let trimmed = raw.trim();
    if let Ok(ts) = DateTime::parse_from_rfc3339(trimmed) {
        return Ok(ts
            .with_timezone(&Utc)
            .to_rfc3339_opts(SecondsFormat::Secs, true));
    }
    let dur = parse_duration_spec(trimmed)?;
    let secs = i64::try_from(dur.as_secs()).map_err(|_| format!("duration `{raw}` is too large"))?;
    let cutoff = now_utc - ChronoDuration::seconds(secs);
    Ok(cutoff.to_rfc3339_opts(SecondsFormat::Secs, true))
}

/// Parses optional cutoff flag (`--done-before <dur>` or `--before <dur>`) for CLI archive subcommands.
pub fn parse_archive_cutoff_args(
    args: &[String],
    flag: &str,
    cmd: &str,
) -> Result<Option<String>, String> {
    let mut cutoff = None;
    let mut i = 0;
    while i < args.len() {
        if args[i] == flag {
            i += 1;
            let raw = args
                .get(i)
                .ok_or_else(|| format!("`{flag}` requires a duration (e.g. `24h`) or RFC3339 timestamp"))?;
            cutoff = Some(parse_cutoff_iso(raw, Utc::now())?);
        } else {
            return Err(format!("unknown `{cmd}` option `{}`", args[i]));
        }
        i += 1;
    }
    Ok(cutoff)
}

/// Per-team throttle for optional `.orcherd.toml` retention sweeps in `orcherd daemon`.
#[derive(Debug, Default)]
pub struct RetentionWatch {
    last_sweep: BTreeMap<String, Instant>,
}

impl RetentionWatch {
    /// Applies configured `.orcherd.toml` retention (`archive_tasks_after`,
    /// `archive_bulletin_after`) in bounded passes, throttled per team.
    /// Returns the total number of rows archived in this pass.
    pub fn maybe_sweep(
        &mut self,
        store: &mut Store,
        team_id: &str,
        cfg: &ProjectConfigFile,
        now: Instant,
        now_utc: DateTime<Utc>,
    ) -> usize {
        let tasks_spec = cfg
            .team
            .archive_tasks_after
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let bulletin_spec = cfg
            .team
            .archive_bulletin_after
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if tasks_spec.is_none() && bulletin_spec.is_none() {
            return 0;
        }
        if let Some(&prev) = self.last_sweep.get(team_id)
            && now.saturating_duration_since(prev) < RETENTION_EVERY
        {
            return 0;
        }
        self.last_sweep.insert(team_id.to_owned(), now);

        let actor = Actor::Human {
            terminal: Some("orcherd-daemon".to_owned()),
        };
        let mut archived = 0usize;

        if let Some(spec) = tasks_spec
            && let Ok(cutoff) = parse_cutoff_iso(spec, now_utc)
            && let Ok(receipt) = store.apply(
                &actor,
                RequestEnvelope::new(Op::TaskArchive {
                    done_before: Some(cutoff),
                    limit: Some(DAEMON_ARCHIVE_BATCH),
                })
                .with_team(team_id),
            )
            && let ReceiptData::ArchiveResult { archived_count, .. } = receipt.data
        {
            archived += archived_count;
        }

        if let Some(spec) = bulletin_spec
            && let Ok(cutoff) = parse_cutoff_iso(spec, now_utc)
            && let Ok(receipt) = store.apply(
                &actor,
                RequestEnvelope::new(Op::BulletinArchive {
                    before: Some(cutoff),
                    limit: Some(DAEMON_ARCHIVE_BATCH),
                })
                .with_team(team_id),
            )
            && let ReceiptData::ArchiveResult { archived_count, .. } = receipt.data
        {
            archived += archived_count;
        }

        archived
    }
}

#[cfg(test)]
mod tests {
    use super::{RETENTION_EVERY, RetentionWatch, parse_cutoff_iso, parse_duration_spec};
    use crate::worktree::load_project_config;
    use chrono::{DateTime, Utc};
    use orcherd_core::{
        Actor, Op, ReceiptData, RequestEnvelope, Store, TaskPriority, TaskStatus, TemplateKind,
    };
    use std::{
        fs,
        time::{Duration, Instant},
    };
    use tempfile::TempDir;

    #[test]
    fn parses_relative_durations_and_rfc3339_cutoffs() {
        assert_eq!(parse_duration_spec("30m").unwrap(), Duration::from_secs(1800));
        assert_eq!(parse_duration_spec("24h").unwrap(), Duration::from_secs(86_400));
        assert_eq!(parse_duration_spec("7d").unwrap(), Duration::from_secs(7 * 86_400));
        assert!(parse_duration_spec("bogus").is_err());

        let base = DateTime::parse_from_rfc3339("2026-12-02T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        assert_eq!(
            parse_cutoff_iso("24h", base).unwrap(),
            "2026-12-01T12:00:00Z"
        );
        assert_eq!(
            parse_cutoff_iso("2026-11-30T00:00:00Z", base).unwrap(),
            "2026-11-30T00:00:00Z"
        );
    }

    #[test]
    fn daemon_retention_sweeps_respect_config_and_throttle() {
        let tmp = TempDir::new().unwrap();
        fs::write(
            tmp.path().join(".orcherd.toml"),
            r#"
[team]
name = "ret"
archive_tasks_after = "24h"
archive_bulletin_after = "48h"
"#,
        )
        .unwrap();
        let cfg = load_project_config(tmp.path()).unwrap();

        let mut store = Store::open_in_memory().unwrap();
        let human = Actor::Human { terminal: None };
        let team_id = store
            .apply(
                &human,
                RequestEnvelope::new(Op::Init {
                    name: "ret".to_owned(),
                    template: Some(TemplateKind::Small),
                    goal: None,
                    workspace_root: tmp.path().display().to_string(),
                    bootstrap_symlinks: vec![],
                    bootstrap_copies: vec![],
                }),
            )
            .unwrap()
            .team_id;

        let ReceiptData::Task(t) = store
            .apply(
                &human,
                RequestEnvelope::new(Op::TaskCreate {
                    title: Some("Old done".to_owned()),
                    spec: "done".to_owned(),
                    priority: TaskPriority::P2,
                    deps: vec![],
                    assign: None,
                    reviewer: None,
                    issue_ref: None,
                    parent_id: None,
                    placement: None,
                    budget_minutes: None,
                    budget_tokens: None,
                    gates: vec![],
                })
                .with_team(&team_id),
            )
            .unwrap()
            .data
        else {
            panic!("expected Task");
        };
        store
            .apply(
                &human,
                RequestEnvelope::new(Op::TaskUpdate {
                    task_id: t.task_id.clone(),
                    status: Some(TaskStatus::Completed),
                    priority: None,
                })
                .with_team(&team_id),
            )
            .unwrap();
        store
            .apply(
                &human,
                RequestEnvelope::new(Op::BulletinPost {
                    subject: Some("Old post".to_owned()),
                    body: "History".to_owned(),
                    mentions: vec![],
                    reply_to: None,
                    kind: None,
                })
                .with_team(&team_id),
            )
            .unwrap();

        // Backdate both rows so they qualify for the retention sweep.
        store
            .connection()
            .execute(
                "UPDATE tasks SET completed_at = '2026-11-01T00:00:00Z' WHERE task_id = ?1",
                [&t.task_id],
            )
            .unwrap();
        store
            .connection()
            .execute(
                "UPDATE bulletin SET created_at = '2026-11-01T00:00:00Z' WHERE team_id = ?1",
                [&team_id],
            )
            .unwrap();

        let mut watch = RetentionWatch::default();
        let t0 = Instant::now();
        let now_utc = DateTime::parse_from_rfc3339("2026-12-02T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let archived = watch.maybe_sweep(&mut store, &team_id, &cfg, t0, now_utc);
        assert_eq!(archived, 2, "expected 1 task + 1 post archived");

        // Throttled within RETENTION_EVERY.
        assert_eq!(
            watch.maybe_sweep(&mut store, &team_id, &cfg, t0 + Duration::from_secs(30), now_utc),
            0
        );
        // After throttle elapses, nothing left to archive returns 0 cleanly.
        assert_eq!(
            watch.maybe_sweep(&mut store, &team_id, &cfg, t0 + RETENTION_EVERY, now_utc),
            0
        );
    }
}
