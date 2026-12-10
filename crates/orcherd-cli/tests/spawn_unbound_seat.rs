//! Integration tests for starting an unbound seat with `orcherd spawn` and no task (#56):
//! `spawn --seat <s> --agent <a> --worktree current` without `--task`/`--spec-file` is accepted
//! when the seat already has a standing brief or unread inbox items, starts the seat, and creates
//! no task; otherwise it fails with a clear `next`.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use orcherd_hc::{
    Method,
    frame::{Decoder, Kind, encode},
};
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    os::unix::net::{UnixListener, UnixStream},
    path::PathBuf,
    process::Command,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::Duration,
};
use tempfile::TempDir;

#[derive(Default)]
struct CoreState {
    live: Vec<Value>,
    next_term: u64,
    run_cwds: Vec<Option<String>>,
    sends: Vec<(String, String)>,
}

/// Minimal framed `herdr-core` mock tracking live terminals and `terminal.run` cwds.
struct FakeCore {
    sock: PathBuf,
    state: Arc<Mutex<CoreState>>,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl FakeCore {
    fn start(sock: PathBuf) -> Self {
        let listener = UnixListener::bind(&sock).unwrap();
        let state = Arc::new(Mutex::new(CoreState::default()));
        let stop = Arc::new(AtomicBool::new(false));
        let (st, stp) = (Arc::clone(&state), Arc::clone(&stop));
        let handle = thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                if stp.load(Ordering::Acquire) {
                    break;
                }
                serve(stream, &st);
            }
        });
        Self {
            sock,
            state,
            stop,
            handle: Some(handle),
        }
    }

    fn run_cwds(&self) -> Vec<Option<String>> {
        self.state.lock().unwrap().run_cwds.clone()
    }

    // Every terminal.send as (terminal, text); the payload-free doorbell lines land here.
    fn sends(&self) -> Vec<(String, String)> {
        self.state.lock().unwrap().sends.clone()
    }
}

impl Drop for FakeCore {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        let _ = UnixStream::connect(&self.sock);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn serve(stream: UnixStream, state: &Arc<Mutex<CoreState>>) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let mut reader = BufReader::new(stream);
    if reader.read_line(&mut String::new()).unwrap_or(0) == 0 {
        return;
    }
    let methods: Vec<&str> = Method::ALL.iter().map(|m| m.as_str()).collect();
    let hello = json!({
        "jsonrpc": "2.0", "id": 0,
        "result": {
            "generation": 1, "version": "0.1.13", "framed": true, "features": [],
            "core": { "id": "fake-core", "name": "test-host" }, "methods": methods,
        }
    });
    let mut hello_bytes = serde_json::to_vec(&hello).unwrap();
    hello_bytes.push(b'\n');
    if reader.get_mut().write_all(&hello_bytes).is_err() {
        return;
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
            let result = handle_rpc(req["method"].as_str().unwrap_or(""), &req["params"], state);
            let reply = json!({ "jsonrpc": "2.0", "id": req["id"], "result": result });
            let wire = encode(0, Kind::Data, &serde_json::to_vec(&reply).unwrap()).unwrap();
            if reader.get_mut().write_all(&wire).is_err() {
                return;
            }
        }
        match reader.read(&mut buf) {
            Ok(0) | Err(_) => return,
            Ok(n) => decoder.push(&buf[..n]),
        }
    }
}

fn handle_rpc(method: &str, params: &Value, state: &Arc<Mutex<CoreState>>) -> Value {
    match method {
        "terminal.list" => json!({ "terminals": state.lock().unwrap().live.clone() }),
        "terminal.run" => {
            let mut g = state.lock().unwrap();
            let cwd = params["cwd"].as_str().map(str::to_owned);
            g.run_cwds.push(cwd.clone());
            g.next_term += 1;
            let term = json!({
                "address": format!("t{}", g.next_term), "labels": params["labels"],
                "argv": params["argv"], "cwd": cwd.unwrap_or_default(),
                "state": "live", "created_ms": 1, "screen": "", "cols": 80, "rows": 24,
            });
            g.live.push(term.clone());
            term
        }
        "terminal.wait" => {
            json!({ "ended": true, "reason": "status", "status": "idle", "turn": 0 })
        }
        "terminal.send" => {
            let mut g = state.lock().unwrap();
            g.sends.push((
                params["terminal"].as_str().unwrap_or_default().to_owned(),
                params["text"].as_str().unwrap_or_default().to_owned(),
            ));
            json!({ "started": true, "status": "working", "turn": 1 })
        }
        _ => json!({}),
    }
}

struct Harness {
    repo: PathBuf,
    state_dir: PathBuf,
    core: FakeCore,
    // Dropped last so `hc.sock` still exists when `FakeCore::drop` wakes `accept()`.
    _tmp: TempDir,
}

impl Harness {
    /// Fresh git repo, private state dir, fake `hc`, and one initialized `review-crew` team,
    /// whose template seats (`reviewer` among them) all carry a standing brief.
    fn new() -> Self {
        let tmp = TempDir::new().unwrap();
        let (repo_raw, state_dir) = (tmp.path().join("repo"), tmp.path().join("state"));
        fs::create_dir_all(&repo_raw).unwrap();
        let repo = fs::canonicalize(&repo_raw).unwrap_or(repo_raw);
        fs::write(repo.join("README.md"), "hello\n").unwrap();
        for args in [
            &["init", "--initial-branch=main"][..],
            &["add", "README.md"][..],
            &["commit", "-m", "init"][..],
        ] {
            let out = Command::new("git")
                .current_dir(&repo)
                .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
                .args(args)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "git {args:?}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
        let core = FakeCore::start(tmp.path().join("hc.sock"));
        let h = Self {
            repo,
            state_dir,
            core,
            _tmp: tmp,
        };
        h.run(&[
            "init",
            "--name",
            "review-crew",
            "--template",
            "review-crew",
            "--json",
        ]);
        h
    }

    /// Run the CLI, assert success, and return its JSON receipt.
    fn run(&self, args: &[&str]) -> Value {
        let (code, stdout, stderr) = self.try_run(args);
        assert!(code == 0, "args={args:?}\nstdout={stdout}\nstderr={stderr}");
        serde_json::from_str(&stdout).unwrap()
    }

    /// Run the CLI without asserting on its exit code; returns `(code, stdout, stderr)`.
    fn try_run(&self, args: &[&str]) -> (i32, String, String) {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_orcherd"));
        cmd.current_dir(&self.repo)
            .args(args)
            .env("ORCHERD_STATE_DIR", &self.state_dir)
            .env("ORCHERD_NO_AUTO_DAEMON", "1")
            .env("HC_SOCKET", &self.core.sock);
        for var in [
            "ORCHERD_TEAM",
            "ORCHERD_SEAT",
            "ORCHERD_DISPATCH",
            "ORCHERD_REMOTE_SOCKET",
            "HC_TERMINAL_ID",
            "HERDR_PANE_ID",
            "HC_BINARY",
        ] {
            cmd.env_remove(var);
        }
        let out = cmd.output().unwrap();
        (
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    }

    /// Every task row, including finished ones.
    fn task_count(&self) -> usize {
        self.run(&["task", "list", "--all", "--json"])["data"]["value"]
            .as_array()
            .map(Vec::len)
            .unwrap_or(0)
    }

    /// Unread inbox items for `seat`, peeked without marking them read.
    fn unread_inbox(&self, seat: &str) -> Vec<Value> {
        self.run(&["inbox", "--peek", "--seat", seat, "--json"])["data"]["value"]
            .as_array()
            .cloned()
            .unwrap_or_default()
    }
}

/// `spawn --seat <unbound reviewer> --role reviewer --agent claude --worktree current` with no
/// `--task`/`--spec-file` starts the seat on its standing brief, points it at its inbox, and
/// creates no task (gh:carteakey/orcherd#56).
#[test]
fn spawn_without_task_starts_unbound_reviewer_and_creates_no_task() {
    let h = Harness::new();
    let repo = h.repo.display().to_string();
    let tasks_before = h.task_count();
    assert_eq!(h.unread_inbox("reviewer").len(), 0);

    let receipt = h.run(&[
        "spawn",
        "--seat",
        "reviewer",
        "--role",
        "reviewer",
        "--agent",
        "claude",
        "--worktree",
        "current",
        "--json",
    ]);
    let value = &receipt["data"]["value"];

    // The seat cold-launched in the current checkout and got bound to a live terminal.
    assert_eq!(value["warm_reuse"].as_bool(), Some(false));
    assert_eq!(value["seat"]["address"]["kind"].as_str(), Some("core"));
    assert_eq!(value["seat"]["address"]["terminal"].as_str(), Some("t1"));
    assert_eq!(value["seat"]["worktree_path"].as_str(), Some(repo.as_str()));
    assert_eq!(h.core.run_cwds(), vec![Some(repo.clone())]);

    // No task and no dispatch were created; the kickoff points the seat at its inbox.
    assert!(
        value["task"].is_null(),
        "taskless spawn must not create a task: {value}"
    );
    assert!(
        value["dispatch"].is_null(),
        "taskless spawn must not create a dispatch: {value}"
    );
    assert_eq!(receipt["next"].as_str(), Some("orcherd inbox"));
    assert_eq!(receipt["failed_stage"], Value::Null);
    assert_eq!(h.task_count(), tasks_before);

    // The seat is rung with the payload-free doorbell that points it at its inbox.
    let doorbells = h.core.sends();
    assert!(
        doorbells.iter().any(|(terminal, text)| terminal == "t1"
            && text.starts_with("[Orcherd]")
            && text.contains("orcherd inbox")),
        "the fresh seat must be rung with the inbox doorbell: {doorbells:?}"
    );

    // The standing brief is pushed to the inbox so the fresh terminal knows its role.
    let inbox = h.unread_inbox("reviewer");
    assert!(
        inbox
            .iter()
            .any(|item| item["kind"] == "notice" && item["subject"] == "Your standing brief"),
        "standing brief must reach the reviewer inbox: {inbox:?}"
    );
}

/// A seat with neither a standing brief nor an unread inbox item is refused with a clear `next`
/// and launches nothing; once one arrives in its inbox, the same taskless spawn is accepted.
#[test]
fn spawn_without_task_requires_a_standing_brief_or_unread_inbox() {
    let h = Harness::new();
    let tasks_before = h.task_count();

    // A name that is not a seat yet is refused too, and the message says to register it first.
    let (code, stdout, stderr) = h.try_run(&[
        "spawn",
        "--seat",
        "ghost",
        "--worktree",
        "current",
        "--json",
    ]);
    assert_eq!(code, 1, "expected refusal, got stdout={stdout}");
    let message = format!("{stderr}{stdout}");
    assert!(
        message.contains("registered first"),
        "an unknown seat must be told how to register: {message}"
    );
    assert_eq!(h.task_count(), tasks_before);

    // `--no-launch` registers the seat without a standing brief and without launching anything.
    let registered = h.run(&[
        "spawn",
        "--seat",
        "drifter",
        "--agent",
        "claude",
        "--no-launch",
        "--json",
    ]);
    assert_eq!(
        registered["data"]["value"]["seat"]["address"]["kind"].as_str(),
        Some("none")
    );
    assert!(h.core.run_cwds().is_empty());

    // The same seat with nothing waiting is refused, launches nothing, and creates no task.
    let (code, stdout, stderr) = h.try_run(&[
        "spawn",
        "--seat",
        "drifter",
        "--worktree",
        "current",
        "--json",
    ]);
    assert_eq!(code, 1, "expected refusal, got stdout={stdout}");
    assert_eq!(
        h.core.run_cwds().len(),
        0,
        "refused spawn must not launch a terminal"
    );
    assert!(
        h.core.sends().is_empty(),
        "refused spawn must not ring anything"
    );
    assert_eq!(h.task_count(), tasks_before);
    let message = format!("{stderr}{stdout}");
    for expected in [
        "no standing brief and no unread inbox",
        "orcherd spawn --seat drifter --task <task_id>",
        "orcherd seat brief drifter --brief-file <brief.md>",
        "orcherd send --to drifter",
    ] {
        assert!(
            message.contains(expected),
            "refusal must mention `{expected}`: {message}"
        );
    }

    // A message in the inbox is enough: the same taskless spawn now starts the seat.
    h.run(&[
        "send",
        "--to",
        "drifter",
        "--subject",
        "Look at this",
        "--body",
        "Please review.",
        "--json",
    ]);
    let receipt = h.run(&[
        "spawn",
        "--seat",
        "drifter",
        "--worktree",
        "current",
        "--json",
    ]);
    let value = &receipt["data"]["value"];
    assert_eq!(value["seat"]["address"]["kind"].as_str(), Some("core"));
    assert_eq!(value["seat"]["address"]["terminal"].as_str(), Some("t1"));
    assert!(
        value["task"].is_null() && value["dispatch"].is_null(),
        "got: {value}"
    );
    assert_eq!(receipt["next"].as_str(), Some("orcherd inbox"));
    assert_eq!(h.core.run_cwds().len(), 1);
    assert!(
        h.core
            .sends()
            .iter()
            .any(|(terminal, text)| terminal == "t1" && text.contains("orcherd inbox")),
        "the inbox-only seat must be rung to read its inbox: {:?}",
        h.core.sends()
    );
    assert_eq!(h.task_count(), tasks_before);
    assert!(
        h.unread_inbox("drifter")
            .iter()
            .any(|item| item["kind"] == "follow_up")
    );
}

/// Spawning a task-less seat is independent of the task path: `--task` still assigns and records a
/// dispatch, so the new guard changed nothing there.
#[test]
fn spawn_with_task_still_creates_task_and_dispatch() {
    let h = Harness::new();
    let task_id = h.run(&["task", "create", "--spec", "Build the thing", "--json"])["data"]["value"]["task_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let tasks_before = h.task_count();

    let receipt = h.run(&[
        "spawn",
        "--seat",
        "worker1",
        "--task",
        &task_id,
        "--worktree",
        "current",
        "--json",
    ]);
    let value = &receipt["data"]["value"];
    assert_eq!(value["task"]["task_id"].as_str(), Some(task_id.as_str()));
    assert_eq!(value["task"]["status"].as_str(), Some("in_progress"));
    assert_eq!(
        value["dispatch"]["seat_id"].as_str(),
        value["seat"]["seat_id"].as_str()
    );
    assert_eq!(
        h.task_count(),
        tasks_before,
        "`--task` must not mint an extra task"
    );
}
