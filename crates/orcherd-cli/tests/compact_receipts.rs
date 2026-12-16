//! Integration tests for compact `--json` receipts and `--full` (#31).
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
        .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?} failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

struct Harness {
    repo: PathBuf,
    state_dir: PathBuf,
    _tmp: TempDir,
}

impl Harness {
    fn new(template: &str) -> Self {
        let tmp = TempDir::new().unwrap();
        let repo_raw = tmp.path().join("repo");
        let state_dir = tmp.path().join("state");
        fs::create_dir_all(&repo_raw).unwrap();
        let repo = fs::canonicalize(&repo_raw).unwrap_or(repo_raw);

        git(&repo, &["init", "--initial-branch=main"]);
        fs::write(repo.join("README.md"), "base\n").unwrap();
        git(&repo, &["add", "README.md"]);
        git(&repo, &["commit", "-m", "init"]);

        let h = Self {
            repo,
            state_dir,
            _tmp: tmp,
        };
        let out = h.run(
            &[
                "init",
                "--name",
                "compact",
                "--template",
                template,
                "--json",
            ],
            &[],
        );
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        h
    }

    fn run(&self, args: &[&str], extra_env: &[(&str, &str)]) -> Output {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_orcherd"));
        cmd.current_dir(&self.repo)
            .args(args)
            .env("ORCHERD_STATE_DIR", &self.state_dir)
            .env("ORCHERD_NO_AUTO_DAEMON", "1")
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
            "HC_BINARY",
            "HC_SOCKET",
        ] {
            cmd.env_remove(var);
        }
        for (k, v) in extra_env {
            cmd.env(k, v);
        }
        cmd.output().unwrap()
    }

    fn run_json(&self, args: &[&str], extra_env: &[(&str, &str)]) -> (i32, Value) {
        let out = self.run(args, extra_env);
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

fn assert_task_compact(task: &Value, expected_spec: &str, expected_result: Option<&str>) {
    assert!(
        task.get("spec").is_none(),
        "expected `spec` omitted: {task}"
    );
    assert!(
        task.get("result").is_none(),
        "expected `result` omitted: {task}"
    );
    assert_eq!(
        task["spec_bytes"].as_u64(),
        Some(expected_spec.len() as u64),
        "unexpected spec_bytes in {task}"
    );
    match expected_result {
        Some(res) => assert_eq!(
            task["result_bytes"].as_u64(),
            Some(res.len() as u64),
            "unexpected result_bytes in {task}"
        ),
        None => assert!(
            task.get("result_bytes").is_none(),
            "expected `result_bytes` omitted when result is null: {task}"
        ),
    }
    assert!(task["task_id"].as_str().is_some());
    assert!(task["title"].as_str().is_some());
    assert!(task["status"].as_str().is_some());
    assert!(task["deps"].is_array());
}

fn assert_task_full(task: &Value, expected_spec: &str, expected_result: Option<&str>) {
    assert_eq!(task["spec"].as_str(), Some(expected_spec));
    assert!(
        task.get("spec_bytes").is_none(),
        "unexpected spec_bytes: {task}"
    );
    assert!(
        task.get("result_bytes").is_none(),
        "unexpected result_bytes: {task}"
    );
    match expected_result {
        Some(res) => assert_eq!(task["result"].as_str(), Some(res)),
        None => assert!(task["result"].is_null(), "expected null result: {task}"),
    }
}

#[test]
fn task_create_assign_list_show_status_done_verdict_and_land_compact_and_full() {
    let h = Harness::new("review-crew");
    let spec_v1 = "Detailed initial specification body\nwith multiple lines.";
    let spec_v2 = "Updated assignment specification body with extra constraints.";
    let result_body = "Branch feat/x, SHA abc123, all 42 tests passed.";

    // 1. `task create --json` omits `spec` & `result`, keeps metadata and `spec_bytes`.
    let (code, created) = h.run_json(
        &[
            "task",
            "create",
            "--title",
            "Compact receipt test",
            "--spec",
            spec_v1,
            "--reviewer",
            "reviewer",
            "--gate",
            "test -f feature.txt",
            "--json",
        ],
        &[],
    );
    assert_eq!(code, 0);
    let task_id = created["data"]["value"]["task_id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_task_compact(&created["data"]["value"], spec_v1, None);
    assert_eq!(
        created["data"]["value"]["reviewer_seat"].as_str(),
        Some("reviewer")
    );
    assert_eq!(
        created["data"]["value"]["gates"][0].as_str(),
        Some("test -f feature.txt")
    );

    // 2. `task create --full --json` keeps full `spec`.
    let (code, created_full) = h.run_json(
        &[
            "task",
            "create",
            "--title",
            "Full create test",
            "--spec",
            spec_v1,
            "--full",
            "--json",
        ],
        &[],
    );
    assert_eq!(code, 0);
    assert_task_full(&created_full["data"]["value"], spec_v1, None);

    // 3. `task show --json` always returns full bodies without `--full`.
    let (code, shown) = h.run_json(&["task", "show", &task_id, "--json"], &[]);
    assert_eq!(code, 0);
    assert_task_full(&shown["data"]["value"], spec_v1, None);

    // 4. `task assign --json` omits `spec` & `result`; `--full` restores them.
    let (code, assigned) = h.run_json(
        &[
            "task", "assign", &task_id, "--to", "worker1", "--spec", spec_v2, "--json",
        ],
        &[],
    );
    assert_eq!(code, 0);
    assert_task_compact(&assigned["data"]["value"], spec_v2, None);
    assert_eq!(
        assigned["data"]["value"]["assignee_seat"].as_str(),
        Some("worker1")
    );
    assert_eq!(
        assigned["data"]["value"]["status"].as_str(),
        Some("assigned")
    );

    let (code, assigned_full) = h.run_json(
        &[
            "task", "assign", &task_id, "--to", "worker1", "--spec", spec_v2, "--full", "--json",
        ],
        &[],
    );
    assert_eq!(code, 0);
    assert_task_full(&assigned_full["data"]["value"], spec_v2, None);

    // 5. `task list --json` omits bodies; `--full` restores them.
    let (code, listed) = h.run_json(&["task", "list", "--json"], &[]);
    assert_eq!(code, 0);
    let listed_task = listed["data"]["value"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["task_id"].as_str() == Some(task_id.as_str()))
        .unwrap();
    assert_task_compact(listed_task, spec_v2, None);

    let (code, listed_full) = h.run_json(&["task", "list", "--full", "--json"], &[]);
    assert_eq!(code, 0);
    let listed_full_task = listed_full["data"]["value"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["task_id"].as_str() == Some(task_id.as_str()))
        .unwrap();
    assert_task_full(listed_full_task, spec_v2, None);

    // 6. `done --json` and `verdict --json` omit bodies and emit `spec_bytes` + `result_bytes`.
    let worker_wt = h._tmp.path().join("feat-wt");
    git(
        &h.repo,
        &[
            "worktree",
            "add",
            "-b",
            "feat/compact",
            worker_wt.to_str().unwrap(),
            "main",
        ],
    );
    fs::write(worker_wt.join("feature.txt"), "ok\n").unwrap();
    git(&worker_wt, &["add", "feature.txt"]);
    git(&worker_wt, &["commit", "-m", "add feature"]);
    let feat_sha = git(&worker_wt, &["rev-parse", "HEAD"]);

    let (code, done_rec) = h.run_json(
        &[
            "--as",
            "worker1",
            "done",
            &task_id,
            "--commit",
            &feat_sha,
            "--result",
            result_body,
            "--json",
        ],
        &[],
    );
    assert_eq!(code, 0);
    assert_task_compact(
        &done_rec["data"]["value"]["task"],
        spec_v2,
        Some(result_body),
    );

    // Failed `land` (before gates, `failed_stage: "verdict"`) omits bodies and keeps `next`.
    let (code, failed_land) = h.run_json(
        &["land", &task_id, "--sha", &feat_sha, "--no-push", "--json"],
        &[],
    );
    assert_eq!(code, 1);
    assert_eq!(failed_land["failed_stage"].as_str(), Some("verdict"));
    assert!(failed_land["next"].as_str().is_some());
    assert_task_compact(&failed_land["data"]["value"], spec_v2, Some(result_body));

    let (code, verdict_rec) = h.run_json(
        &[
            "--as",
            "reviewer",
            "verdict",
            &task_id,
            "--verdict",
            "pass",
            "--body",
            "Verified",
            "--json",
        ],
        &[],
    );
    assert_eq!(code, 0);
    let (code, shown_after_verdict) = h.run_json(&["task", "show", &task_id, "--json"], &[]);
    assert_eq!(code, 0);
    let after_verdict_result = shown_after_verdict["data"]["value"]["result"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(after_verdict_result.contains(result_body));
    assert_task_compact(
        &verdict_rec["data"]["value"]["task"],
        spec_v2,
        Some(&after_verdict_result),
    );

    // 7. `status --json` omits bodies on all tasks; `status --json --full` restores them.
    let (code, status_compact) = h.run_json(&["status", "--json"], &[]);
    assert_eq!(code, 0);
    let st_task = status_compact["data"]["value"]["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["task_id"].as_str() == Some(task_id.as_str()))
        .unwrap();
    assert_task_compact(st_task, spec_v2, Some(&after_verdict_result));

    let (code, status_full) = h.run_json(&["status", "--json", "--full"], &[]);
    assert_eq!(code, 0);
    let st_task_full = status_full["data"]["value"]["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["task_id"].as_str() == Some(task_id.as_str()))
        .unwrap();
    assert_task_full(st_task_full, spec_v2, Some(&after_verdict_result));

    // 8. `land --json` omits `spec` & `result`, keeps `commit_sha`, `gates`, `post_id`, and `--full` restores bodies.
    let (code, landed) = h.run_json(
        &[
            "land",
            &task_id,
            "--sha",
            &feat_sha,
            "--no-push",
            "--request-id",
            "land-compact-1",
            "--json",
        ],
        &[],
    );
    assert_eq!(code, 0, "{landed}");
    assert_eq!(
        landed["data"]["value"]["commit_sha"].as_str(),
        Some(feat_sha.as_str())
    );
    assert_eq!(
        landed["data"]["value"]["gates"][0]["passed"].as_bool(),
        Some(true)
    );

    let (code, landed_full) = h.run_json(
        &[
            "land",
            &task_id,
            "--sha",
            &feat_sha,
            "--no-push",
            "--request-id",
            "land-compact-1",
            "--full",
            "--json",
        ],
        &[],
    );
    assert_eq!(code, 0, "{landed_full}");
    assert_eq!(
        landed_full["data"]["value"]["commit_sha"].as_str(),
        Some(feat_sha.as_str())
    );
    let after_land_result = landed_full["data"]["value"]["task"]["result"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(after_land_result.contains(result_body));
    assert_task_compact(
        &landed["data"]["value"]["task"],
        spec_v2,
        Some(&after_land_result),
    );
    assert_task_full(
        &landed_full["data"]["value"]["task"],
        spec_v2,
        Some(&after_land_result),
    );

    // `task show --json` after completion still has full `spec` and `result`.
    let (code, shown_after) = h.run_json(&["task", "show", &task_id, "--json"], &[]);
    assert_eq!(code, 0);
    assert_task_full(
        &shown_after["data"]["value"],
        spec_v2,
        Some(&after_land_result),
    );
}

#[cfg(unix)]
#[test]
fn spawn_and_preflight_error_receipts_omit_spec_by_default_and_keep_with_full() {
    use orcherd_hc::{
        Method,
        frame::{Decoder, Kind, encode},
    };
    use serde_json::json;
    use std::{
        io::{BufRead, BufReader, Read, Write},
        os::unix::net::{UnixListener, UnixStream},
        sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        },
        thread,
        time::Duration,
    };

    let h = Harness::new("small");
    let spec_body = "Long spawn task spec that should stay out of spawn receipts.";

    // 1. `spawn --no-launch --json` omits `spec`, keeps `spec_bytes` and seat/dispatch IDs.
    let (code, spawned) = h.run_json(
        &[
            "spawn",
            "--seat",
            "w1",
            "--spec",
            spec_body,
            "--no-launch",
            "--json",
        ],
        &[],
    );
    assert_eq!(code, 0);
    assert_task_compact(&spawned["data"]["value"]["task"], spec_body, None);
    assert!(
        spawned["data"]["value"]["seat"]["seat_id"]
            .as_str()
            .is_some()
    );
    assert!(
        spawned["data"]["value"]["dispatch"]["dispatch_id"]
            .as_str()
            .is_some()
    );

    // 2. `spawn --full --no-launch --json` includes full `spec`.
    let (code, spawned_full) = h.run_json(
        &[
            "spawn",
            "--seat",
            "w2",
            "--spec",
            spec_body,
            "--no-launch",
            "--full",
            "--json",
        ],
        &[],
    );
    assert_eq!(code, 0);
    assert_task_full(&spawned_full["data"]["value"]["task"], spec_body, None);

    // 3. Preflight error receipt (`failed_stage == "preflight"`) omits `spec` by default,
    //    keeps `failed_stage` and `next`, and `--full` restores `spec`.
    let sock = h._tmp.path().join("hc-preflight.sock");
    let listener = UnixListener::bind(&sock).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_bg = Arc::clone(&stop);
    let srv = thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            if stop_bg.load(Ordering::Acquire) {
                break;
            }
            let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
            let mut reader = BufReader::new(stream);
            if reader.read_line(&mut String::new()).unwrap_or(0) == 0 {
                continue;
            }
            let methods: Vec<&str> = Method::ALL.iter().map(|m| m.as_str()).collect();
            let hello = json!({
                "jsonrpc": "2.0", "id": 0,
                "result": {
                    "generation": 1, "version": "0.1.15", "framed": true, "features": [],
                    "core": { "id": "fake-core", "name": "test-host" }, "methods": methods,
                }
            });
            let mut hello_bytes = serde_json::to_vec(&hello).unwrap();
            hello_bytes.push(b'\n');
            if reader.get_mut().write_all(&hello_bytes).is_err() {
                continue;
            }
            let (mut decoder, mut buf) = (Decoder::default(), [0u8; 4096]);
            loop {
                while let Ok(Some(f)) = decoder.next_frame() {
                    if f.channel != 0 || f.kind != Kind::Data {
                        continue;
                    }
                    let Ok(req) = serde_json::from_slice::<Value>(&f.payload) else {
                        continue;
                    };
                    let result = match req["method"].as_str().unwrap_or("") {
                        "terminal.list" => json!({ "terminals": [] }),
                        "terminal.run" => json!({
                            "address": "t1", "labels": req["params"]["labels"],
                            "argv": req["params"]["argv"], "cwd": req["params"]["cwd"],
                            "state": "live", "created_ms": 1, "screen": "", "cols": 80, "rows": 24,
                        }),
                        "terminal.wait" => {
                            json!({ "ended": true, "reason": "status", "status": "blocked", "turn": 0 })
                        }
                        "terminal.read" => {
                            json!({ "screen": "Do you trust the contents of this project?\n" })
                        }
                        _ => json!({}),
                    };
                    let reply = json!({ "jsonrpc": "2.0", "id": req["id"], "result": result });
                    let wire = encode(0, Kind::Data, &serde_json::to_vec(&reply).unwrap()).unwrap();
                    if reader.get_mut().write_all(&wire).is_err() {
                        break;
                    }
                }
                match reader.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => decoder.push(&buf[..n]),
                }
            }
        }
    });

    let sock_str = sock.to_string_lossy().into_owned();
    let (code, preflight_compact) = h.run_json(
        &[
            "spawn", "--seat", "w3", "--spec", spec_body, "--no-ui", "--json",
        ],
        &[("HC_SOCKET", &sock_str)],
    );
    assert_eq!(code, 1);
    assert_eq!(
        preflight_compact["failed_stage"].as_str(),
        Some("preflight")
    );
    assert!(preflight_compact["next"].as_str().is_some());
    assert_task_compact(&preflight_compact["data"]["value"]["task"], spec_body, None);

    let (code, preflight_full) = h.run_json(
        &[
            "spawn", "--seat", "w3", "--spec", spec_body, "--no-ui", "--full", "--json",
        ],
        &[("HC_SOCKET", &sock_str)],
    );
    assert_eq!(code, 1);
    assert_eq!(preflight_full["failed_stage"].as_str(), Some("preflight"));
    assert_task_full(&preflight_full["data"]["value"]["task"], spec_body, None);

    stop.store(true, Ordering::Release);
    let _ = UnixStream::connect(&sock);
    let _ = srv.join();
}
