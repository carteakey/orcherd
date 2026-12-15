//! End-to-end CLI regression tests for dependency-guarded `spawn --task`, `retry`, and `claim`,
//! plus explicit `task reopen` vs `task update` lifecycle separation
//! (`REPO-REVIEW.md#P1-4`, `REPO-REVIEW.md#P1-5`).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use serde_json::Value;
use std::{
    fs,
    path::PathBuf,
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
            "deps-reopen-cli",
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

    fn active_dispatch_count(&self, task_id: &str) -> usize {
        let (code, status) = self.run_json(&["status", "--json"]);
        assert_eq!(code, 0);
        status["data"]["value"]["active_dispatches"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|d| d["task_id"].as_str() == Some(task_id))
            .count()
    }

    fn unread_inbox_count(&self, seat: &str) -> usize {
        let (code, inbox) = self.run_json(&["inbox", "--peek", "--seat", seat, "--json"]);
        assert_eq!(code, 0);
        inbox["data"]["value"].as_array().unwrap().len()
    }
}

#[test]
fn cli_spawn_no_launch_claim_and_retry_enforce_dependencies_without_side_effects() {
    let h = Harness::new();
    let root_spec = h.write_file("root.md", "Root task.\n");
    let prereq_spec = h.write_file("prereq.md", "Prerequisite task.\n");
    let dep_spec = h.write_file("dep.md", "Dependent task.\n");
    let done_file = h.write_file("done.md", "Finished cleanly.\n");
    let reopen_file = h.write_file("reopen.md", "Need a fix in prereq.\n");

    // Create a 3-node chain: root -> prereq -> dependent.
    let (code, root_res) = h.run_json(&[
        "--as",
        "super",
        "task",
        "create",
        "--title",
        "Root",
        "--spec-file",
        root_spec.to_str().unwrap(),
        "--json",
    ]);
    assert_eq!(code, 0);
    let root_id = root_res["data"]["value"]["task_id"]
        .as_str()
        .unwrap()
        .to_owned();

    let (code, prereq_res) = h.run_json(&[
        "--as",
        "super",
        "task",
        "create",
        "--title",
        "Prereq",
        "--spec-file",
        prereq_spec.to_str().unwrap(),
        "--deps",
        &root_id,
        "--json",
    ]);
    assert_eq!(code, 0);
    let prereq_id = prereq_res["data"]["value"]["task_id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(
        prereq_res["data"]["value"]["status"].as_str(),
        Some("pending")
    );

    let (code, dep_res) = h.run_json(&[
        "--as",
        "super",
        "task",
        "create",
        "--title",
        "Dependent",
        "--spec-file",
        dep_spec.to_str().unwrap(),
        "--deps",
        &prereq_id,
        "--json",
    ]);
    assert_eq!(code, 0);
    let dep_id = dep_res["data"]["value"]["task_id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(dep_res["data"]["value"]["status"].as_str(), Some("pending"));

    let assert_refused_pending = |expected_prereq_state: &str| {
        let out = h.run(&[
            "--as",
            "super",
            "spawn",
            "--seat",
            "worker1",
            "--task",
            &dep_id,
            "--no-launch",
            "--json",
        ]);
        assert_ne!(
            out.status.code(),
            Some(0),
            "spawn --task must fail while prereq is {expected_prereq_state}: stdout={} stderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        let combined = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            combined.contains(&prereq_id) && combined.contains(expected_prereq_state),
            "expected error naming {prereq_id} ({expected_prereq_state}), got: {combined}"
        );

        let (code, claim_err) =
            h.run_json(&["--as", "worker1", "task", "claim", &dep_id, "--json"]);
        assert_eq!(code, 1);
        assert_eq!(claim_err["ok"].as_bool(), Some(false));
        assert!(
            claim_err["error"]
                .as_str()
                .is_some_and(|e| e.contains(&prereq_id) && e.contains(expected_prereq_state)),
            "unexpected claim error: {claim_err}"
        );

        let (code, shown) = h.run_json(&["task", "show", &dep_id, "--json"]);
        assert_eq!(code, 0);
        assert_eq!(shown["data"]["value"]["status"].as_str(), Some("pending"));
        assert!(shown["data"]["value"]["started_at"].is_null());
        assert!(shown["data"]["value"]["assignee_seat"].is_null());
        assert_eq!(h.active_dispatch_count(&dep_id), 0);
        assert_eq!(h.unread_inbox_count("worker1"), 0);
    };

    // 1. Prereq is `pending`.
    assert_refused_pending("pending");

    // 2. Complete root -> prereq becomes `ready`.
    let (code, _) = h.run_json(&[
        "--as",
        "super",
        "task",
        "update",
        &root_id,
        "--status",
        "completed",
        "--json",
    ]);
    assert_eq!(code, 0);
    assert_refused_pending("ready");

    // 3. Claim prereq on worker2 -> prereq becomes `in_progress`.
    let (code, _) = h.run_json(&["--as", "worker2", "task", "claim", &prereq_id, "--json"]);
    assert_eq!(code, 0);
    assert_refused_pending("in_progress");

    // 4. Complete prereq -> dependent unblocks to `ready` and `spawn --no-launch` succeeds.
    let (code, _) = h.run_json(&[
        "--as",
        "worker2",
        "done",
        &prereq_id,
        "--result-file",
        done_file.to_str().unwrap(),
        "--json",
    ]);
    assert_eq!(code, 0);

    let (code, spawned) = h.run_json(&[
        "--as",
        "super",
        "spawn",
        "--seat",
        "worker1",
        "--task",
        &dep_id,
        "--no-launch",
        "--json",
    ]);
    assert_eq!(code, 0);
    assert_eq!(
        spawned["data"]["value"]["task"]["status"].as_str(),
        Some("in_progress")
    );
    let first_disp_id = spawned["data"]["value"]["dispatch"]["dispatch_id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(h.active_dispatch_count(&dep_id), 1);
    let w1_inbox_after_first = h.unread_inbox_count("worker1");
    assert!(w1_inbox_after_first >= 1);

    // 5. Reopen prereq -> retrying the dependent dispatch via `--retry-of --no-launch` fails cleanly.
    let (code, _) = h.run_json(&[
        "--as",
        "super",
        "task",
        "reopen",
        &prereq_id,
        "--spec-file",
        reopen_file.to_str().unwrap(),
        "--json",
    ]);
    assert_eq!(code, 0);

    let retry_out = h.run(&[
        "--as",
        "super",
        "spawn",
        "--seat",
        "worker1",
        "--retry-of",
        &first_disp_id,
        "--no-launch",
        "--json",
    ]);
    assert_ne!(retry_out.status.code(), Some(0));
    let retry_combined = format!(
        "{}{}",
        String::from_utf8_lossy(&retry_out.stdout),
        String::from_utf8_lossy(&retry_out.stderr)
    );
    assert!(
        retry_combined.contains(&prereq_id) && retry_combined.contains("assigned"),
        "expected retry refusal naming {prereq_id} (assigned), got: {retry_combined}"
    );
    assert_eq!(h.active_dispatch_count(&dep_id), 1);
    assert_eq!(h.unread_inbox_count("worker1"), w1_inbox_after_first);
}

#[test]
fn cli_finished_task_cannot_revert_via_task_update_while_priority_and_task_reopen_work() {
    const SHA: &str = "2222222222222222222222222222222222222222";

    let h = Harness::new();
    let spec_file = h.write_file("spec.md", "Implement feature.\n");
    let result_file = h.write_file("result.md", "Implemented and tested.\n");
    let verdict_file = h.write_file("verdict.md", "PASS.\n");
    let reopen_file = h.write_file("reopen.md", "Follow-up polish round.\n");

    let (code, created) = h.run_json(&[
        "--as",
        "super",
        "task",
        "create",
        "--title",
        "Reviewed task",
        "--spec-file",
        spec_file.to_str().unwrap(),
        "--assign",
        "worker1",
        "--reviewer",
        "reviewer",
        "--json",
    ]);
    assert_eq!(code, 0);
    let task_id = created["data"]["value"]["task_id"]
        .as_str()
        .unwrap()
        .to_owned();

    let (code, _) = h.run_json(&["--as", "worker1", "task", "claim", &task_id, "--json"]);
    assert_eq!(code, 0);

    let (code, _) = h.run_json(&[
        "--as",
        "worker1",
        "done",
        &task_id,
        "--commit",
        SHA,
        "--result-file",
        result_file.to_str().unwrap(),
        "--json",
    ]);
    assert_eq!(code, 0);

    let (code, passed) = h.run_json(&[
        "--as",
        "reviewer",
        "verdict",
        &task_id,
        "--verdict",
        "pass",
        "--commit",
        SHA,
        "--body-file",
        verdict_file.to_str().unwrap(),
        "--json",
    ]);
    assert_eq!(code, 0);
    let completed_task = &passed["data"]["value"]["task"];
    assert_eq!(completed_task["status"].as_str(), Some("completed"));
    let original_completed_at = completed_task["completed_at"]
        .as_str()
        .expect("completed_at must be set")
        .to_owned();
    assert_eq!(completed_task["passed_verdict"].as_bool(), Some(true));
    assert_eq!(completed_task["approved_commit_sha"].as_str(), Some(SHA));

    // Attempting to revert finished task to `in_progress` via `task update` fails and keeps state intact.
    let (code, revert_err) = h.run_json(&[
        "--as",
        "super",
        "task",
        "update",
        &task_id,
        "--status",
        "in_progress",
        "--json",
    ]);
    assert_eq!(code, 1);
    assert_eq!(revert_err["ok"].as_bool(), Some(false));
    assert!(
        revert_err["error"]
            .as_str()
            .is_some_and(|e| e.contains("completed") && e.contains("task reopen")),
        "unexpected revert error: {revert_err}"
    );

    let (code, shown) = h.run_json(&["task", "show", &task_id, "--json"]);
    assert_eq!(code, 0);
    assert_eq!(shown["data"]["value"]["status"].as_str(), Some("completed"));
    assert_eq!(
        shown["data"]["value"]["completed_at"].as_str(),
        Some(original_completed_at.as_str())
    );
    assert_eq!(
        shown["data"]["value"]["passed_verdict"].as_bool(),
        Some(true)
    );

    // Priority-only `task update` still succeeds on a finished task.
    let (code, prio_res) = h.run_json(&[
        "--as",
        "super",
        "task",
        "update",
        &task_id,
        "--priority",
        "P0",
        "--json",
    ]);
    assert_eq!(code, 0);
    assert_eq!(prio_res["data"]["value"]["priority"].as_str(), Some("P0"));
    assert_eq!(
        prio_res["data"]["value"]["status"].as_str(),
        Some("completed")
    );
    assert_eq!(
        prio_res["data"]["value"]["completed_at"].as_str(),
        Some(original_completed_at.as_str())
    );

    // Explicit `task reopen` resets timestamps, result, and approval state cleanly.
    let (code, reopened_res) = h.run_json(&[
        "--as",
        "super",
        "task",
        "reopen",
        &task_id,
        "--spec-file",
        reopen_file.to_str().unwrap(),
        "--json",
    ]);
    assert_eq!(code, 0);
    let reopened = &reopened_res["data"]["value"];
    assert_eq!(reopened["status"].as_str(), Some("assigned"));
    assert_eq!(reopened["priority"].as_str(), Some("P0"));
    assert!(reopened["completed_at"].is_null());
    assert!(reopened["started_at"].is_null());
    assert!(reopened["result"].is_null());
    assert_eq!(reopened["passed_verdict"].as_bool(), Some(false));
    assert!(reopened["approved_commit_sha"].is_null());
    assert!(reopened["commit_sha"].is_null());
    assert!(reopened["submitted_by"].is_null());
}
