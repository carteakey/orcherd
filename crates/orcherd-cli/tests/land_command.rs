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

    fn run_in(&self, cwd: &Path, args: &[&str]) -> Output {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_orcherd"));
        cmd.current_dir(cwd)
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

    fn run(&self, args: &[&str]) -> Output {
        self.run_in(&self.repo, args)
    }

    fn run_json_in(&self, cwd: &Path, args: &[&str]) -> (i32, Value) {
        let out = self.run_in(cwd, args);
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

    fn run_json(&self, args: &[&str]) -> (i32, Value) {
        self.run_json_in(&self.repo, args)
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

    // Record worker done (on exact feature commit) + reviewer PASS verdict.
    let (code, _) = h.run_json(&[
        "--as",
        "worker1",
        "done",
        &task_id,
        "--commit",
        &feat_sha,
        "--result",
        "Added hello.txt",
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
        "--body",
        "Looks great",
        "--json",
    ]);
    assert_eq!(code, 0);
    assert_eq!(
        passed["data"]["value"]["task"]["approved_commit_sha"].as_str(),
        Some(feat_sha.as_str())
    );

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
    assert_ne!(landed_sha, feat_sha, "rebase must produce a new commit SHA");
    assert_eq!(
        landed["data"]["value"]["reviewed_commit_sha"].as_str(),
        Some(feat_sha.as_str()),
        "rebased land must record the reviewed source SHA alongside the resulting SHA"
    );
    assert_eq!(
        landed["data"]["value"]["task"]["approved_commit_sha"].as_str(),
        Some(feat_sha.as_str())
    );
    assert_eq!(
        landed["data"]["value"]["task"]["commit_sha"].as_str(),
        Some(landed_sha.as_str())
    );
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

    // Bulletin has the landing post with both the landed SHA and the reviewed source SHA.
    let (code, posts) = h.run_json(&["bulletin", "list", "--all", "--json"]);
    assert_eq!(code, 0);
    let posts_arr = posts["data"]["value"].as_array().unwrap();
    assert!(
        posts_arr.iter().any(|p| p["body"]
            .as_str()
            .is_some_and(|b| b.contains(&landed_sha) && b.contains(&feat_sha))),
        "expected bulletin post mentioning both landed SHA {landed_sha} and reviewed SHA {feat_sha}: {posts_arr:?}"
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
    assert_eq!(
        replay["data"]["value"]["reviewed_commit_sha"],
        landed["data"]["value"]["reviewed_commit_sha"]
    );
    assert_eq!(replay["data"]["value"]["post_id"], landed["data"]["value"]["post_id"]);
}

/// Regression test for `REPO-REVIEW.md#P0-2`:
/// Worker submits commit A, reviewer passes commit A, branch moves to unreviewed commit B ->
/// `land --no-push` must refuse without moving `main`.
#[test]
fn land_refuses_unreviewed_commit_after_branch_moves_without_moving_main() {
    let h = LandHarness::new();
    let main_before = git(&h.repo, &["rev-parse", "refs/heads/main"]);

    let worker_wt = h._tmp.path().join("worker-wt");
    git(
        &h.repo,
        &[
            "worktree",
            "add",
            "-b",
            "feat/reviewed-a",
            worker_wt.to_str().unwrap(),
            "main",
        ],
    );
    fs::write(worker_wt.join("a.txt"), "commit A\n").unwrap();
    git(&worker_wt, &["add", "a.txt"]);
    git(&worker_wt, &["commit", "-m", "commit A"]);
    let commit_a = git(&worker_wt, &["rev-parse", "HEAD"]);

    let (code, created) = h.run_json(&[
        "task",
        "create",
        "--title",
        "Reviewed commit A only",
        "--spec",
        "Add a.txt",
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

    // Worker submits `done` from its feature worktree without `--commit`: HEAD (commit A) is captured automatically.
    let (code, done_rec) = h.run_json_in(
        &worker_wt,
        &[
            "--as",
            "worker1",
            "--team",
            "land-crew",
            "done",
            &task_id,
            "--result",
            "Submitted commit A",
            "--json",
        ],
    );
    assert_eq!(code, 0, "{done_rec}");
    assert_eq!(
        done_rec["data"]["value"]["task"]["commit_sha"].as_str(),
        Some(commit_a.as_str())
    );

    // Designated reviewer passes commit A.
    let (code, pass_rec) = h.run_json(&[
        "--as",
        "reviewer",
        "verdict",
        &task_id,
        "--verdict",
        "pass",
        "--body",
        "Approved commit A",
        "--json",
    ]);
    assert_eq!(code, 0, "{pass_rec}");
    assert_eq!(
        pass_rec["data"]["value"]["task"]["approved_commit_sha"].as_str(),
        Some(commit_a.as_str())
    );

    // Branch advances to unreviewed commit B after PASS verdict.
    fs::write(worker_wt.join("b.txt"), "unreviewed commit B\n").unwrap();
    git(&worker_wt, &["add", "b.txt"]);
    git(&worker_wt, &["commit", "-m", "unreviewed commit B"]);
    let commit_b = git(&worker_wt, &["rev-parse", "HEAD"]);
    assert_ne!(commit_a, commit_b);

    // Attempting `land --no-push` with commit B (by SHA or moved branch name) MUST refuse and leave `main` untouched.
    for target in [commit_b.as_str(), "feat/reviewed-a"] {
        let (code, refused) = h.run_json(&[
            "land",
            &task_id,
            "--sha",
            target,
            "--no-push",
            "--json",
        ]);
        assert_eq!(code, 1, "expected refusal for `{target}`, got {refused}");
        assert_eq!(refused["failed_stage"].as_str(), Some("verdict"));
        assert!(
            refused["next"]
                .as_str()
                .is_some_and(|n| n.contains(&commit_b) && n.contains(&commit_a)),
            "expected mismatch detail naming both SHAs: {refused}"
        );
        assert_eq!(
            git(&h.repo, &["rev-parse", "refs/heads/main"]),
            main_before,
            "`main` must not move when landing unreviewed `{target}`"
        );
    }

    // Landing the exact approved commit A succeeds and advances `main` to commit A (not B).
    let (code, landed) = h.run_json(&[
        "land",
        &task_id,
        "--sha",
        &commit_a,
        "--no-push",
        "--json",
    ]);
    assert_eq!(code, 0, "{landed}");
    assert_eq!(
        git(&h.repo, &["rev-parse", "refs/heads/main"]),
        commit_a
    );
}

/// Regression test for `REPO-REVIEW.md#P0-3`:
/// Repo with a configured failing gate + invalid TOML syntax in `.orcherd.toml` must fail closed
/// with a config error for both explicit `--team` and inferred team selection without moving `main`.
#[test]
fn land_fails_closed_on_invalid_orcherd_toml_with_explicit_and_inferred_team() {
    let h = LandHarness::new();
    let main_before = git(&h.repo, &["rev-parse", "refs/heads/main"]);

    let worker_wt = h._tmp.path().join("worker-wt");
    git(
        &h.repo,
        &[
            "worktree",
            "add",
            "-b",
            "feat/config-guard",
            worker_wt.to_str().unwrap(),
            "main",
        ],
    );
    fs::write(worker_wt.join("change.txt"), "approved change\n").unwrap();
    git(&worker_wt, &["add", "change.txt"]);
    git(&worker_wt, &["commit", "-m", "approved change"]);
    let commit_a = git(&worker_wt, &["rev-parse", "HEAD"]);

    let (code, created) = h.run_json(&[
        "task",
        "create",
        "--title",
        "Config fail-closed task",
        "--spec",
        "Add change.txt",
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

    let (code, _) = h.run_json(&[
        "--as",
        "worker1",
        "done",
        &task_id,
        "--commit",
        &commit_a,
        "--result",
        "Done",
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
        "Approved",
        "--json",
    ]);
    assert_eq!(code, 0);

    // 1. Failing gate + unrelated TOML syntax error -> must fail closed for BOTH inferred and explicit `--team`.
    let cfg_path = h.repo.join(".orcherd.toml");
    fs::write(
        &cfg_path,
        "[team]\nname = \"land-crew\"\nland_gates = [\"false\"]\nbroken = [\n",
    )
    .unwrap();

    for (label, args) in [
        (
            "inferred team",
            vec!["land", &task_id, "--sha", &commit_a, "--no-push", "--json"],
        ),
        (
            "explicit --team",
            vec![
                "--team",
                "land-crew",
                "land",
                &task_id,
                "--sha",
                &commit_a,
                "--no-push",
                "--json",
            ],
        ),
    ] {
        let (code, err_json) = h.run_json(&args);
        assert_eq!(code, 1, "{label}: expected failure, got {err_json}");
        assert_eq!(err_json["ok"].as_bool(), Some(false), "{label}: {err_json}");
        assert!(
            err_json["error"]
                .as_str()
                .is_some_and(|e| e.contains(".orcherd.toml") && e.contains("parse")),
            "{label}: expected config parse error, got {err_json}"
        );
        assert_eq!(
            git(&h.repo, &["rev-parse", "refs/heads/main"]),
            main_before,
            "{label}: `main` must remain untouched on invalid `.orcherd.toml`"
        );
    }

    // 2. Invalid field type in `.orcherd.toml` also fails closed with explicit `--team`.
    fs::write(&cfg_path, "[team]\nland_gates = \"false\"\n").unwrap();
    let (code, type_err) = h.run_json(&[
        "--team",
        "land-crew",
        "land",
        &task_id,
        "--sha",
        &commit_a,
        "--no-push",
        "--json",
    ]);
    assert_eq!(code, 1, "{type_err}");
    assert_eq!(type_err["ok"].as_bool(), Some(false));
    assert!(
        type_err["error"]
            .as_str()
            .is_some_and(|e| e.contains(".orcherd.toml") && e.contains("parse")),
        "{type_err}"
    );
    assert_eq!(git(&h.repo, &["rev-parse", "refs/heads/main"]), main_before);

    // 3. Valid `.orcherd.toml` with the failing gate enforces the gate and still refuses to move `main`.
    fs::write(&cfg_path, "[team]\nname = \"land-crew\"\nland_gates = [\"false\"]\n").unwrap();
    let (code, gate_fail) = h.run_json(&[
        "--team",
        "land-crew",
        "land",
        &task_id,
        "--sha",
        &commit_a,
        "--no-push",
        "--json",
    ]);
    assert_eq!(code, 1, "{gate_fail}");
    assert_eq!(gate_fail["failed_stage"].as_str(), Some("gates"));
    assert_eq!(git(&h.repo, &["rev-parse", "refs/heads/main"]), main_before);

    // 4. When `.orcherd.toml` is genuinely absent (`NotFound`), defaults apply and landing succeeds.
    fs::remove_file(&cfg_path).unwrap();
    let (code, landed) = h.run_json(&[
        "--team",
        "land-crew",
        "land",
        &task_id,
        "--sha",
        &commit_a,
        "--no-push",
        "--json",
    ]);
    assert_eq!(code, 0, "{landed}");
    assert_eq!(git(&h.repo, &["rev-parse", "refs/heads/main"]), commit_a);
}

#[test]
fn done_rejects_ambiguous_worktree_head_and_rebase_gates_check_resulting_commit() {
    let h = LandHarness::new();

    // Prepare a spawned worker seat with its own child worktree (`worker_wt`), then advance it to commit A.
    let (code, created) = h.run_json(&[
        "task",
        "create",
        "--title",
        "Rebase gate check",
        "--spec",
        "Add feature.txt",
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

    let (code, spawned) = h.run_json(&[
        "spawn",
        "--seat",
        "worker1",
        "--task",
        &task_id,
        "--worktree",
        "new-child",
        "--no-launch",
        "--json",
    ]);
    assert_eq!(code, 0, "{spawned}");
    let worker_wt = PathBuf::from(
        spawned["data"]["value"]["seat"]["worktree_path"]
            .as_str()
            .unwrap(),
    );
    fs::write(worker_wt.join("feature.txt"), "feature\n").unwrap();
    git(&worker_wt, &["add", "feature.txt"]);
    git(&worker_wt, &["commit", "-m", "add feature"]);
    let commit_a = git(&worker_wt, &["rev-parse", "HEAD"]);

    // Worker reads its inbox before completing.
    let (code, _) = h.run_json(&["--as", "worker1", "inbox", "--json"]);
    assert_eq!(code, 0);

    // Running `done` from the main checkout (`h.repo` on `main` != commit A) without `--commit`
    // must fail with an explicit ambiguity error rather than silently recording `main`.
    let (code, ambig) = h.run_json(&[
        "--as",
        "worker1",
        "done",
        &task_id,
        "--result",
        "Built feature",
        "--json",
    ]);
    assert_eq!(code, 1, "expected ambiguity error, got {ambig}");
    assert!(
        ambig["error"]
            .as_str()
            .is_some_and(|e| e.contains("ambiguous commit SHA") && e.contains("--commit")),
        "{ambig}"
    );

    // Passing `--commit` (or running from `worker_wt`) resolves cleanly, and reviewer passes.
    let (code, done_ok) = h.run_json_in(
        &worker_wt,
        &[
            "--as",
            "worker1",
            "--team",
            "land-crew",
            "done",
            &task_id,
            "--result",
            "Built feature",
            "--json",
        ],
    );
    assert_eq!(code, 0, "{done_ok}");
    assert_eq!(
        done_ok["data"]["value"]["task"]["commit_sha"].as_str(),
        Some(commit_a.as_str())
    );
    let (code, _) = h.run_json(&[
        "--as",
        "reviewer",
        "verdict",
        &task_id,
        "--verdict",
        "pass",
        "--body",
        "LGTM",
        "--json",
    ]);
    assert_eq!(code, 0);

    // Advance local `main` with an unrelated commit (`upstream.txt`) so `--rebase` creates a new commit A'.
    fs::write(h.repo.join("upstream.txt"), "from main\n").unwrap();
    git(&h.repo, &["add", "upstream.txt"]);
    git(&h.repo, &["commit", "-m", "upstream main commit"]);
    let main_before = git(&h.repo, &["rev-parse", "refs/heads/main"]);

    // A gate checking BOTH `upstream.txt` and `feature.txt` only passes on the rebased commit A'.
    // First confirm a failing gate on A' refuses without moving `main`.
    let (code, red) = h.run_json(&[
        "land",
        &task_id,
        "--sha",
        &commit_a,
        "--rebase",
        "--no-push",
        "--gate",
        "test -f upstream.txt && test -f missing.txt",
        "--json",
    ]);
    assert_eq!(code, 1, "{red}");
    assert_eq!(red["failed_stage"].as_str(), Some("gates"));
    assert_eq!(git(&h.repo, &["rev-parse", "refs/heads/main"]), main_before);

    // Unrelated scratch files and directories must survive a local landing (#77).
    fs::create_dir(h.repo.join("scratch dir")).unwrap();
    fs::write(h.repo.join("scratch dir/output"), "keep me").unwrap();
    fs::write(h.repo.join("notes.tmp"), "notes").unwrap();

    // Passing gate on rebased commit A' lands cleanly and records both reviewed SHA (A) and resulting SHA (A').
    let (code, landed) = h.run_json(&[
        "land",
        &task_id,
        "--sha",
        &commit_a,
        "--rebase",
        "--no-push",
        "--gate",
        "test -f upstream.txt && test -f feature.txt",
        "--json",
    ]);
    assert_eq!(code, 0, "{landed}");
    assert_eq!(fs::read_to_string(h.repo.join("scratch dir/output")).unwrap(), "keep me");
    assert_eq!(fs::read_to_string(h.repo.join("notes.tmp")).unwrap(), "notes");
    let rebased_sha = landed["data"]["value"]["commit_sha"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ne!(rebased_sha, commit_a);
    assert_eq!(
        landed["data"]["value"]["reviewed_commit_sha"].as_str(),
        Some(commit_a.as_str())
    );
    assert_eq!(
        git(&h.repo, &["rev-parse", "refs/heads/main"]),
        rebased_sha
    );
}

impl LandHarness {
    fn prepare_local_land(&self) -> (String, String) {
        let wt = self._tmp.path().join("candidate");
        git(&self.repo, &["worktree", "add", "--detach", wt.to_str().unwrap()]);
        fs::write(wt.join("incoming.txt"), "verified\n").unwrap();
        git(&wt, &["add", "incoming.txt"]);
        git(&wt, &["commit", "-m", "add incoming file"]);
        let sha = git(&wt, &["rev-parse", "HEAD"]);
        let (code, task) = self.run_json(&[
            "task", "create", "--title", "Local land", "--spec", "Add incoming.txt", "--json",
        ]);
        assert_eq!(code, 0, "{task}");
        (task["data"]["value"]["task_id"].as_str().unwrap().to_owned(), sha)
    }

    fn local_land(&self, task: &str, sha: &str) -> (i32, Value) {
        self.run_json(&[
            "land", task, "--sha", sha, "--rebase", "--no-push",
            "--gate", "test -f incoming.txt", "--json",
        ])
    }
}

#[test]
fn local_land_protects_untracked_and_ignored_collisions_after_gates() {
    for ignored in [false, true] {
        let h = LandHarness::new();
        let (task, sha) = h.prepare_local_land();
        let before = git(&h.repo, &["rev-parse", "HEAD"]);
        if ignored {
            fs::write(h.repo.join(".git/info/exclude"), "incoming.txt\n").unwrap();
        }
        let path = h.repo.join("incoming.txt");
        fs::write(&path, "private\n").unwrap();
        let (code, failed) = h.local_land(&task, &sha);
        assert_eq!(code, 1, "{failed}");
        assert_eq!(failed["failed_stage"], "fast_forward", "{failed}");
        assert_eq!(failed["data"]["value"]["gates"][0]["passed"], true);
        let next = failed["next"].as_str().unwrap();
        assert!(next.contains("incoming.txt") && !next.contains("--rebase"), "{next}");
        assert_eq!(fs::read_to_string(&path).unwrap(), "private\n");
        assert_eq!(git(&h.repo, &["rev-parse", "HEAD"]), before);
        assert_eq!(git(&h.repo, &["diff", "--cached", "--name-only"]), "");
    }
}

#[test]
fn local_land_refuses_tracked_edits_and_preserves_the_index() {
    let h = LandHarness::new();
    let (task, sha) = h.prepare_local_land();
    let before = git(&h.repo, &["rev-parse", "HEAD"]);
    fs::write(h.repo.join("README.md"), "in progress\n").unwrap();
    for staged in [false, true] {
        if staged {
            git(&h.repo, &["add", "README.md"]);
        }
        let index = git(&h.repo, &["write-tree"]);
        let (code, failed) = h.local_land(&task, &sha);
        assert_eq!(code, 1, "{failed}");
        assert_eq!(failed["failed_stage"], "fast_forward");
        let next = failed["next"].as_str().unwrap();
        assert!(next.contains("README.md") && !next.contains("--rebase"), "{next}");
        assert_eq!(git(&h.repo, &["rev-parse", "HEAD"]), before);
        assert_eq!(git(&h.repo, &["write-tree"]), index);
        assert_eq!(fs::read_to_string(h.repo.join("README.md")).unwrap(), "in progress\n");
    }
}

#[test]
fn local_land_never_moves_the_ref_under_another_worktree() {
    let h = LandHarness::new();
    let (task, sha) = h.prepare_local_land();
    git(&h.repo, &["switch", "-c", "other"]);
    let linked = h._tmp.path().join("linked checkout");
    git(&h.repo, &["worktree", "add", linked.to_str().unwrap(), "main"]);
    let before = git(&linked, &["rev-parse", "HEAD"]);
    let (code, failed) = h.local_land(&task, &sha);
    assert_eq!(code, 1, "{failed}");
    assert_eq!(failed["failed_stage"], "fast_forward");
    assert!(failed["next"].as_str().unwrap().contains("linked checkout"));
    assert_eq!(git(&linked, &["rev-parse", "HEAD"]), before);
    assert_eq!(git(&linked, &["status", "--porcelain"]), "");

    git(&h.repo, &["worktree", "remove", linked.to_str().unwrap()]);
    let (code, landed) = h.local_land(&task, &sha);
    assert_eq!(code, 0, "{landed}");
    assert_eq!(git(&h.repo, &["rev-parse", "main"]), sha);
    assert_eq!(git(&h.repo, &["rev-parse", "HEAD"]), before);
}

#[test]
fn successful_push_survives_a_local_ignored_file_collision() {
    let h = LandHarness::new();
    let (task, sha) = h.prepare_local_land();
    let before = git(&h.repo, &["rev-parse", "HEAD"]);
    fs::write(h.repo.join(".git/info/exclude"), "incoming.txt\n").unwrap();
    fs::write(h.repo.join("incoming.txt"), "private\n").unwrap();

    let (code, landed) = h.run_json(&["land", &task, "--sha", &sha, "--json"]);
    assert_eq!(code, 0, "{landed}");
    assert_eq!(landed["data"]["value"]["pushed"], true);
    assert_eq!(landed["data"]["value"]["task"]["status"], "completed");
    assert!(landed["next"].as_str().unwrap().contains("incoming.txt"));
    assert_eq!(git(&h.bare, &["rev-parse", "main"]), sha);
    assert_eq!(git(&h.repo, &["rev-parse", "HEAD"]), before);
    assert_eq!(fs::read_to_string(h.repo.join("incoming.txt")).unwrap(), "private\n");
}
