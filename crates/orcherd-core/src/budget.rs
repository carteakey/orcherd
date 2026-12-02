//! Per-task time/token budget brief rendering and overrun detection (#4).

use chrono::{DateTime, Utc};

use crate::types::{BudgetOverrun, Dispatch, Task, TaskStatus};

/// Renders a task brief for a seat's inbox, appending the budget & stop rule when
/// `budget_minutes` or `budget_tokens` is set (#4).
pub fn render_task_brief(
    spec: &str,
    budget_minutes: Option<u32>,
    budget_tokens: Option<u64>,
) -> String {
    if budget_minutes.is_none() && budget_tokens.is_none() {
        return spec.to_string();
    }
    let mut limits = Vec::new();
    if let Some(m) = budget_minutes {
        limits.push(format!("{m} min"));
    }
    if let Some(t) = budget_tokens {
        limits.push(format!("{t} tokens"));
    }
    format!(
        "{}\n\n---\nBudget & Stop Rule:\n- Budget: {}\n- Stop at the budget: do not start a new slice. Summarize what is verified so far and run `orcherd done --outcome partial --result-file <report.md>`, then end your turn.",
        spec.trim_end(),
        limits.join(" / "),
    )
}

/// Computes active budgeted tasks whose elapsed active time exceeds `budget_minutes` (#4).
pub(crate) fn compute_budget_overruns(
    tasks: &[Task],
    dispatches: &[Dispatch],
    now_utc: DateTime<Utc>,
) -> Vec<BudgetOverrun> {
    let mut out = Vec::new();
    for task in tasks {
        let Some(limit) = task.budget_minutes else {
            continue;
        };
        if !matches!(
            task.status,
            TaskStatus::InProgress | TaskStatus::Assigned | TaskStatus::Blocked
        ) {
            continue;
        }
        let start_iso = task.started_at.as_deref().or_else(|| {
            dispatches
                .iter()
                .find(|d| d.task_id == task.task_id)
                .map(|d| d.created_at.as_str())
        });
        let Some(raw) = start_iso else {
            continue;
        };
        let Ok(parsed) = DateTime::parse_from_rfc3339(raw) else {
            continue;
        };
        let elapsed_secs = now_utc
            .signed_duration_since(parsed.with_timezone(&Utc))
            .num_seconds();
        if elapsed_secs > i64::from(limit) * 60 {
            let elapsed_minutes = u64::try_from(elapsed_secs / 60).unwrap_or(0);
            out.push(BudgetOverrun {
                task_id: task.task_id.clone(),
                title: task.title.clone(),
                seat: task.assignee_seat.clone(),
                elapsed_minutes,
                budget_minutes: limit,
            });
        }
    }
    out
}
