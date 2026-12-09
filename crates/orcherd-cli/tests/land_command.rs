//! End-to-end integration tests for `orcherd land` (#5):
//! verdict guard, red gate refusal, throwaway rebase + fast-forward push,
//! untouched shared checkout, bulletin posting, and `--request-id` idempotency.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use serde_json::Value;
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};
use tempfile::TempDir;

fn git(cwd: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(cwd)
        .args([
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.com",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?} in {} failed:\nstdout={}\nstderr={}",
        cwd.display(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

struct LandHarness {
    bare: PathBuf,
    repo: PathBuf,
    state_dir: PathBuf,
    _tmp: TempDir,
}

impl LandHarness {
    fn new() -> Self {
        let tmp = TempDir::new().unwrap();
        let bare = tmp.path().join("origin.git");
        let repo_raw = tmp.path().join("repo");
        let state_dir = tmp.path().join("state");
        fs::create_dir_all(&bare).unwrap();
        fs::create_dir_all(&repo_raw).unwrap();
        let repo = fs::canonicalize(&repo_raw).unwrap_or(repo_raw);

        git(&bare, &["init", "--bare", "--initial-branch=main"]);
        git(&repo, &["init", "--initial-branch=main"]);
        git(&repo, &["remote", "add", "origin", bare.to_str().unwrap()]);
        fs::write(repo.join("README.md"), "base\n").unwrap();
        git(&repo, &["add", "README.md"]);
        git(&repo, &["commit", "-m", "init"]);
        git(&repo, &["push", "-u", "origin", "main"]);

        let h = Self {
            bare,
            repo,
            state_dir,
            _tmp: tmp,
        };
        let out = h.run(&[
            "init",
            "--name",
            "land-crew",
            "--template",
            "review-crew",
            "--json",
        ]);
        assert!(out.status.success());
        h
    }

    fn run(&self, args: &[&str]) -> Output {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_orcherd"));
        cmd.current_dir(&self.repo)
            .args(args)
            .env("ORCHERD_STATE_DIR", &self.state_dir)
            .env("ORCHERD_NO_AUTO_DAEMON", "1")
            // `land` rebases, which needs a committer; CI runners have no git identity.
            .env("GIT_AUTHOR_NAME", "Test")
            .env("GIT_AUTHOR_EMAIL", "test@example.com")
            .env("GIT_COMMITTER_NAME", "Test")
            .env("GIT_COMMITTER_EMAIL", "test@example.com");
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
}

#[test]
fn land_enforces_verdict_and_gates_rebases_pushes_completes_and_replays_idempotently() {
    let h = LandHarness::new();

    // Create a feature commit in a separate branch worktree so the shared checkout stays untouched.
    let worker_wt = h._tmp.path().join("worker-wt");
    git(
        &h.repo,
        &[
            "worktree",
            "add",
            "-b",
            "feat/hello",
            worker_wt.to_str().unwrap(),
            "main",
        ],
    );
    fs::write(worker_wt.join("hello.txt"), "hello world\n").unwrap();
    git(&worker_wt, &["add", "hello.txt"]);
    git(&worker_wt, &["commit", "-m", "add hello"]);
    let feat_sha = git(&worker_wt, &["rev-parse", "HEAD"]);

    // Advance origin/main with an unrelated commit so `feat_sha` is behind origin/main.
    let other_wt = h._tmp.path().join("other-wt");
    git(
        &h.repo,
        &[
            "worktree",
            "add",
            "-b",
            "upstream-move",
            other_wt.to_str().unwrap(),
            "main",
        ],
    );
    fs::write(other_wt.join("other.txt"), "upstream\n").unwrap();
    git(&other_wt, &["add", "other.txt"]);
    git(&other_wt, &["commit", "-m", "upstream advance"]);
    git(&other_wt, &["push", "origin", "HEAD:refs/heads/main"]);

    // Dirty the shared checkout on `main` to prove `orcherd land` never clobbers it.
    fs::write(h.repo.join("untracked.tmp"), "keep me\n").unwrap();
    let shared_head_before = git(&h.repo, &["rev-parse", "HEAD"]);

    // 1. Create a reviewed task with a passing gate and a failing gate test.
    let (code, created) = h.run_json(&[
        "task",
        "create",
        "--title",
        "Ship hello",
        "--spec",
        "Add hello.txt",
        "--reviewer",
        "reviewer",
        "--gate",
        "test -f hello.txt",
        "--json",
    ]);
    assert_eq!(code, 0);
    let task_id = created["data"]["value"]["task_id"]
        .as_str()
        .unwrap()
        .to_owned();

    // 2. Missing `pass` verdict -> refuses with failed_stage = "verdict" and next hint.
    let (code, no_verdict) = h.run_json(&["land", &task_id, "--sha", &feat_sha, "--json"]);
    assert_eq!(code, 1);
    assert_eq!(no_verdict["failed_stage"].as_str(), Some("verdict"));
    assert!(
        no_verdict["next"]
            .as_str()
            .is_some_and(|n| n.contains("verdict")),
        "{no_verdict}"
    );

    // Record worker done + reviewer PASS verdict.
    let (code, _) = h.run_json(&[
        "--as",
        "worker1",
        "done",
        &task_id,
        "--result",
        "Added hello.txt",
        "--json",
    ]);
    assert_eq!(code, 0);
    let (code, _) = h.run_json(&[
        "--as",
        "reviewer",
        "verdict",
        &task_id,
        "--verdict",
        "pass",
        "--body",
        "Looks great",
        "--json",
    ]);
    assert_eq!(code, 0);

    // 3. Not based on origin/main without `--rebase` -> refuses with failed_stage = "ancestry".
    let (code, stale) = h.run_json(&["land", &task_id, "--sha", &feat_sha, "--json"]);
    assert_eq!(code, 1);
    assert_eq!(stale["failed_stage"].as_str(), Some("ancestry"));
    assert!(
        stale["next"]
            .as_str()
            .is_some_and(|n| n.contains("--rebase")),
        "{stale}"
    );

    // 4. Red gate -> refuses with failed_stage = "gates" and leaves origin/main untouched.
    let origin_before = git(&h.bare, &["rev-parse", "refs/heads/main"]);
    let (code, red_gate) = h.run_json(&[
        "land",
        &task_id,
        "--sha",
        &feat_sha,
        "--rebase",
        "--gate",
        "test -f does-not-exist",
        "--json",
    ]);
    assert_eq!(code, 1);
    assert_eq!(red_gate["failed_stage"].as_str(), Some("gates"));
    assert_eq!(
        git(&h.bare, &["rev-parse", "refs/heads/main"]),
        origin_before,
        "red gate must not move origin/main"
    );

    // 5. Full land with `--rebase` and `--request-id`: fast-forwards origin/main, completes task,
    //    posts one bulletin entry, and leaves the dirty shared checkout untouched.
    let (code, landed) = h.run_json(&[
        "land",
        &task_id,
        "--sha",
        &feat_sha,
        "--rebase",
        "--request-id",
        "land-req-1",
        "--json",
    ]);
    assert_eq!(code, 0, "{landed}");
    assert!(landed["failed_stage"].is_null());
    let landed_sha = landed["data"]["value"]["commit_sha"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(landed["data"]["value"]["pushed"].as_bool(), Some(true));
    assert_eq!(
        git(&h.bare, &["rev-parse", "refs/heads/main"]),
        landed_sha,
        "origin/main must be fast-forwarded to landed SHA"
    );
    assert_eq!(
        git(&h.repo, &["rev-parse", "HEAD"]),
        shared_head_before,
        "dirty shared checkout must never be touched"
    );
    assert!(h.repo.join("untracked.tmp").is_file());

    // Bulletin has the landing post with the exact landed SHA.
    let (code, posts) = h.run_json(&["bulletin", "list", "--all", "--json"]);
    assert_eq!(code, 0);
    let posts_arr = posts["data"]["value"].as_array().unwrap();
    assert!(
        posts_arr.iter().any(|p| p["body"]
            .as_str()
            .is_some_and(|b| b.contains(&landed_sha))),
        "expected bulletin post mentioning landed SHA {landed_sha}: {posts_arr:?}"
    );

    // 6. Idempotent replay with the same `--request-id` returns the original receipt cleanly.
    let (code, replay) = h.run_json(&[
        "land",
        &task_id,
        "--sha",
        &feat_sha,
        "--rebase",
        "--request-id",
        "land-req-1",
        "--json",
    ]);
    assert_eq!(code, 0);
    assert_eq!(replay["data"]["value"]["commit_sha"], landed["data"]["value"]["commit_sha"]);
    assert_eq!(replay["data"]["value"]["post_id"], landed["data"]["value"]["post_id"]);
}
