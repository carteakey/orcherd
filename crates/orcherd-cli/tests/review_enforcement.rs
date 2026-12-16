//! End-to-end CLI regression tests for submitter identity, designated reviewer,
//! and anti-self-review enforcement (`REPO-REVIEW.md#P0-1`).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use serde_json::Value;
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};
use tempfile::TempDir;

struct Harness {
    repo: PathBuf,
    state_dir: PathBuf,
    _tmp: TempDir,
}

impl Harness {
    fn new() -> Self {
        let tmp = TempDir::new().unwrap();
        let repo = tmp.path().join("repo");
        let state_dir = tmp.path().join("state");
        fs::create_dir_all(repo.join(".git")).unwrap();

        let h = Self {
            repo,
            state_dir,
            _tmp: tmp,
        };
        let (code, _) = h.run_json(&[
            "init",
            "--name",
            "review-guard",
            "--template",
            "review-crew",
            "--json",
        ]);
        assert_eq!(code, 0);
        h
    }

    fn run(&self, args: &[&str]) -> Output {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_orcherd"));
        cmd.current_dir(&self.repo)
            .args(args)
            .env("ORCHERD_STATE_DIR", &self.state_dir)
            .env("ORCHERD_NO_AUTO_DAEMON", "1");
        for var in [
            "ORCHERD_TEAM",
            "ORCHERD_SEAT",
            "ORCHERD_DISPATCH",
            "ORCHERD_REMOTE_SOCKET",
            "HC_TERMINAL_ID",
            "HERDR_PANE_ID",
        ] {
            cmd.env_remove(var);
        }
        cmd.output().unwrap()
    }

    fn run_json(&self, args: &[&str]) -> (i32, Value) {
        let out = self.run(args);
        let code = out.status.code().unwrap_or(-1);
        let val: Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
            panic!(
                "invalid json (exit {code}) for {args:?}: {e}\nstdout={}\nstderr={}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            )
        });
        (code, val)
    }

    fn write_file(&self, name: &str, content: &str) -> PathBuf {
        let path = self._tmp.path().join(name);
        fs::write(&path, content).unwrap();
        path
    }
}

fn unread_count(status_json: &Value, seat: &str) -> u64 {
    status_json["data"]["value"]["unread_counts"][seat]
        .as_u64()
        .unwrap_or(0)
}

#[test]
fn cli_blocks_unassigned_submitter_non_designated_reviewer_and_post_reassignment_self_verdict() {
    let h = Harness::new();
    let spec_file = h.write_file("spec.md", "Implement guarded workflow.\n");
    let result_file = h.write_file("result.md", "Completed by assigned worker.\n");
    let verdict_file = h.write_file("verdict.md", "Verified diff cleanly.\n");

    // 1. Create a task assigned to `worker2` with designated reviewer `reviewer`.
    let (code, created) = h.run_json(&[
        "--as",
        "super",
        "task",
        "create",
        "--title",
        "Guarded task",
        "--spec-file",
        spec_file.to_str().unwrap(),
        "--assign",
        "worker2",
        "--reviewer",
        "reviewer",
        "--json",
    ]);
    assert_eq!(code, 0);
    let task_id = created["data"]["value"]["task_id"]
        .as_str()
        .unwrap()
        .to_owned();

    let (_, status_before) = h.run_json(&["status", "--json"]);
    let rev_unread_before = unread_count(&status_before, "reviewer");
    let sup_unread_before = unread_count(&status_before, "super");

    // 2. `worker3` tries `done` on `worker2`'s task -> rejected, no state mutation.
    let (code, err_done) = h.run_json(&[
        "--as",
        "worker3",
        "done",
        &task_id,
        "--result-file",
        result_file.to_str().unwrap(),
        "--json",
    ]);
    assert_eq!(code, 1);
    assert_eq!(err_done["ok"].as_bool(), Some(false));
    assert!(
        err_done["error"]
            .as_str()
            .is_some_and(|e| e.contains("worker2") && e.contains("worker3")),
        "unexpected error: {err_done}"
    );

    let (_, shown_after_refusal) = h.run_json(&["task", "show", &task_id, "--json"]);
    assert_eq!(
        shown_after_refusal["data"]["value"]["status"].as_str(),
        Some("assigned")
    );
    assert_eq!(
        shown_after_refusal["data"]["value"]["assignee_seat"].as_str(),
        Some("worker2")
    );
    assert!(
        shown_after_refusal["data"]["value"]
            .get("submitted_by")
            .is_none()
    );
    let (_, status_after_refusal) = h.run_json(&["status", "--json"]);
    assert_eq!(
        unread_count(&status_after_refusal, "reviewer"),
        rev_unread_before
    );
    assert_eq!(
        unread_count(&status_after_refusal, "super"),
        sup_unread_before
    );

    // 3. `worker2` submits `done` cleanly; `submitted_by` is recorded as `worker2`.
    let (code, done_rec) = h.run_json(&[
        "--as",
        "worker2",
        "done",
        &task_id,
        "--result-file",
        result_file.to_str().unwrap(),
        "--json",
    ]);
    assert_eq!(code, 0, "done failed: {done_rec}");
    assert_eq!(
        done_rec["data"]["value"]["task"]["status"].as_str(),
        Some("review")
    );
    assert_eq!(
        done_rec["data"]["value"]["task"]["submitted_by"].as_str(),
        Some("worker2")
    );

    let (_, status_in_review) = h.run_json(&["status", "--json"]);
    let sup_unread_in_review = unread_count(&status_in_review, "super");

    // 4. `worker2` (submitter), `worker3` (non-designated), and `super` (non-designated)
    //    all get rejected on `verdict`, leaving task & inbox unchanged.
    for (actor, expected_substr) in [
        ("worker2", "reviewer blindness"),
        ("worker3", "designates reviewer"),
        ("super", "designates reviewer"),
    ] {
        let (code, err) = h.run_json(&[
            "--as",
            actor,
            "verdict",
            &task_id,
            "--verdict",
            "pass",
            "--body-file",
            verdict_file.to_str().unwrap(),
            "--json",
        ]);
        assert_eq!(code, 1, "expected refusal for {actor}, got {err}");
        assert!(
            err["error"]
                .as_str()
                .is_some_and(|m| m.to_lowercase().contains(expected_substr)),
            "unexpected error for {actor}: {err}"
        );
    }
    let (_, shown_still_review) = h.run_json(&["task", "show", &task_id, "--json"]);
    assert_eq!(
        shown_still_review["data"]["value"]["status"].as_str(),
        Some("review")
    );
    assert_eq!(
        shown_still_review["data"]["value"]["passed_verdict"].as_bool(),
        Some(false)
    );
    let (_, status_still_review) = h.run_json(&["status", "--json"]);
    assert_eq!(
        unread_count(&status_still_review, "super"),
        sup_unread_in_review
    );

    // 5. Reassigning the task to `worker3` after submission still blocks `worker2` from self-verdict.
    let (code, reassigned) = h.run_json(&[
        "--as", "super", "task", "assign", &task_id, "--to", "worker3", "--json",
    ]);
    assert_eq!(code, 0, "reassign failed: {reassigned}");
    assert_eq!(
        reassigned["data"]["value"]["assignee_seat"].as_str(),
        Some("worker3")
    );
    assert_eq!(
        reassigned["data"]["value"]["submitted_by"].as_str(),
        Some("worker2")
    );

    let (code, post_reassign_self) = h.run_json(&[
        "--as",
        "worker2",
        "verdict",
        &task_id,
        "--verdict",
        "pass",
        "--body-file",
        verdict_file.to_str().unwrap(),
        "--json",
    ]);
    assert_eq!(code, 1);
    assert!(
        post_reassign_self["error"]
            .as_str()
            .is_some_and(|m| m.to_lowercase().contains("reviewer blindness")),
        "expected reviewer blindness after reassignment: {post_reassign_self}"
    );

    // 6. Designated `reviewer` passes cleanly.
    let (code, passed) = h.run_json(&[
        "--as",
        "reviewer",
        "verdict",
        &task_id,
        "--verdict",
        "pass",
        "--body-file",
        verdict_file.to_str().unwrap(),
        "--json",
    ]);
    assert_eq!(code, 0, "reviewer pass failed: {passed}");
    assert_eq!(
        passed["data"]["value"]["task"]["status"].as_str(),
        Some("completed")
    );
    assert_eq!(
        passed["data"]["value"]["task"]["passed_verdict"].as_bool(),
        Some(true)
    );
    assert_eq!(
        passed["data"]["value"]["task"]["submitted_by"].as_str(),
        Some("worker2")
    );

    // Sanity check: no stray Path unused warning.
    assert!(Path::new(&h.state_dir).exists());
}
