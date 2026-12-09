//! The `next` hint on an inbox read: what the reader does with what it just read.
//!
//! A freshly spawned seat may run a harness that never loaded the Orcherd skill, so the
//! inbox itself names the reporting command for each kind of item, then points at the
//! full guide. The hint names commands only; it never repeats item text.

use crate::types::{InboxItem, InboxKind};

const GUIDE: &str = "Full protocol: `orcherd skills get orcherd`.";

pub(super) fn inbox_next(items: &[InboxItem]) -> Option<String> {
    if items.is_empty() {
        return None;
    }
    let has = |kinds: &[InboxKind]| items.iter().any(|i| kinds.contains(&i.kind));
    let mut steps: Vec<String> = Vec::new();

    if has(&[InboxKind::Dispatch, InboxKind::Assigned]) {
        steps.push(
            "Task: do it in your worktree, write a report file, run `orcherd done --result-file <report.md>` (`--outcome partial|failed` if not fully done), then end your turn. Blocked on a decision: `orcherd ask --question \"<q>\"`, then end your turn."
                .to_owned(),
        );
    }
    if has(&[InboxKind::ReviewRequested]) {
        steps.push(
            "Review: `orcherd verdict <task_id> --verdict pass|fix|escalate --body-file <review.md>`, then end your turn.".to_owned(),
        );
    }
    let questions: Vec<&str> = items
        .iter()
        .filter(|i| i.kind == InboxKind::Question)
        .map(|i| i.ref_id.as_str())
        .collect();
    if !questions.is_empty() {
        steps.push(format!(
            "Question: answer with `orcherd reply <gate_id> --body-file <answer.md>` (gate {}).",
            questions.join(", ")
        ));
    }
    if has(&[
        InboxKind::WorkerDone,
        InboxKind::Verdict,
        InboxKind::Escalation,
    ]) {
        steps.push(
            "Supervisor: check `orcherd status`, then review, `orcherd land`, reassign, or ask the human.".to_owned(),
        );
    }
    if has(&[
        InboxKind::FollowUp,
        InboxKind::Mention,
        InboxKind::GateResolved,
        InboxKind::Notice,
    ]) && steps.is_empty()
    {
        steps.push("Act on the messages above, then end your turn.".to_owned());
    }
    steps.push(GUIDE.to_owned());
    Some(steps.join(" "))
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;

    fn item(kind: InboxKind, ref_id: &str) -> InboxItem {
        serde_json::from_value(serde_json::json!({
            "seq": 1, "item_id": "i1", "team_id": "t", "to_seat": "w1", "from_seat": "super",
            "kind": kind.as_str(), "ref_id": ref_id, "subject": "s", "body": "b",
            "created_at": "", "read_at": null, "delivered_at": null
        }))
        .expect("inbox item")
    }

    #[test]
    fn empty_inbox_has_no_hint() {
        assert_eq!(inbox_next(&[]), None);
    }

    #[test]
    fn dispatch_names_done_and_ask_and_the_guide() {
        let next = inbox_next(&[item(InboxKind::Dispatch, "disp-1")]).expect("hint");
        assert!(next.contains("orcherd done --result-file"), "{next}");
        assert!(next.contains("orcherd ask"), "{next}");
        assert!(next.ends_with(GUIDE), "{next}");
    }

    #[test]
    fn question_names_its_gate_and_supervisor_items_point_at_status() {
        let next = inbox_next(&[
            item(InboxKind::Question, "gate-7"),
            item(InboxKind::WorkerDone, "disp-2"),
        ])
        .expect("hint");
        assert!(
            next.contains("orcherd reply <gate_id>") && next.contains("gate-7"),
            "{next}"
        );
        assert!(next.contains("orcherd status"), "{next}");
        assert!(!next.contains("Act on the messages"), "{next}");
    }

    #[test]
    fn plain_messages_still_point_at_the_guide() {
        let next = inbox_next(&[item(InboxKind::Mention, "post-1")]).expect("hint");
        assert!(next.starts_with("Act on the messages above"), "{next}");
        assert!(next.ends_with(GUIDE), "{next}");
    }
}
