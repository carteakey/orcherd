//! Integration tests for #79 (declarative process matching / `vibe-rs` + `process_globs`)
//! and #80 (team-namespaced `hc` terminal names preventing cross-team collisions).
#![allow(clippy::unwrap_used, clippy::expect_used)]

#[cfg(unix)]
mod unix {
    use orcherd_hc::{
        Method,
        frame::{Decoder, Kind, encode},
    };
    use serde_json::{Value, json};
    use std::{
        collections::BTreeMap,
        fs,
        io::{BufRead, BufReader, Read, Write},
        os::unix::net::{UnixListener, UnixStream},
        path::{Path, PathBuf},
        process::Command,
        sync::{
            Arc, Mutex,
            atomic::{AtomicBool, Ordering},
        },
        thread::{self, JoinHandle},
        time::Duration,
    };
    use tempfile::TempDir;

    #[derive(Clone)]
    struct LaunchProfile {
        fg_name: String,
        fg_argv: Vec<String>,
        status: Option<Value>,
    }

    impl Default for LaunchProfile {
        fn default() -> Self {
            Self {
                fg_name: "vibe-rs".to_owned(),
                fg_argv: vec!["vibe".to_owned(), "--trust".to_owned()],
                status: Some(json!({ "app": "vibe", "state": "idle" })),
            }
        }
    }

    #[derive(Default)]
    struct CoreState {
        live: Vec<Value>,
        next_term: u64,
        run_names: Vec<Option<String>>,
        run_labels: Vec<BTreeMap<String, String>>,
        sent_terminals: Vec<String>,
        profile: LaunchProfile,
    }

    /// Framed `herdr-core` mock that enforces `hc`'s live terminal-name uniqueness
    /// and 1..=32 `[a-z0-9_-]` naming contract.
    struct FakeCore {
        sock: PathBuf,
        state: Arc<Mutex<CoreState>>,
        stop: Arc<AtomicBool>,
        handle: Option<JoinHandle<()>>,
    }

    impl FakeCore {
        fn start(sock: PathBuf, profile: LaunchProfile) -> Self {
            let listener = UnixListener::bind(&sock).unwrap();
            let state = Arc::new(Mutex::new(CoreState {
                profile,
                ..CoreState::default()
            }));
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

        fn run_names(&self) -> Vec<Option<String>> {
            self.state.lock().unwrap().run_names.clone()
        }

        fn run_labels(&self) -> Vec<BTreeMap<String, String>> {
            self.state.lock().unwrap().run_labels.clone()
        }

        fn sent_terminals(&self) -> Vec<String> {
            self.state.lock().unwrap().sent_terminals.clone()
        }

        fn set_terminal_foreground(
            &self,
            address: &str,
            fg_name: &str,
            fg_argv: &[&str],
            status: Option<Value>,
        ) {
            let mut g = self.state.lock().unwrap();
            for term in &mut g.live {
                if term["address"].as_str() == Some(address) {
                    let pid = term["pid"].as_i64().unwrap_or(4242);
                    term["foreground"] = json!({
                        "pid": pid,
                        "name": fg_name,
                        "argv": fg_argv,
                        "cwd": term["cwd"],
                    });
                    if let Some(st) = status.clone() {
                        term["status"] = st;
                    } else if let Some(obj) = term.as_object_mut() {
                        obj.remove("status");
                    }
                }
            }
        }

        fn set_terminal_argv(&self, address: &str, argv: &[&str]) {
            let mut g = self.state.lock().unwrap();
            for term in &mut g.live {
                if term["address"].as_str() == Some(address) {
                    term["argv"] = json!(argv);
                }
            }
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

    fn is_valid_hc_name(name: &str) -> bool {
        !name.is_empty()
            && name.len() <= 32
            && name
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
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
                "generation": 1, "version": "0.1.23", "framed": true, "features": [],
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
                let reply =
                    match handle_rpc(req["method"].as_str().unwrap_or(""), &req["params"], state) {
                        Ok(result) => {
                            json!({ "jsonrpc": "2.0", "id": req["id"], "result": result })
                        }
                        Err(msg) => json!({
                            "jsonrpc": "2.0",
                            "id": req["id"],
                            "error": { "code": -32000, "message": msg }
                        }),
                    };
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

    fn handle_rpc(
        method: &str,
        params: &Value,
        state: &Arc<Mutex<CoreState>>,
    ) -> Result<Value, String> {
        match method {
            "terminal.list" => Ok(json!({ "terminals": state.lock().unwrap().live.clone() })),
            "terminal.run" => {
                let mut g = state.lock().unwrap();
                let requested_name = params["name"].as_str().map(str::to_owned);
                if let Some(ref name) = requested_name {
                    if !is_valid_hc_name(name) {
                        return Err(format!("invalid terminal name `{name}`"));
                    }
                    if g.live
                        .iter()
                        .any(|t| t["name"].as_str() == Some(name.as_str()))
                    {
                        return Err(format!("a live terminal is already named \"{name}\""));
                    }
                }
                g.run_names.push(requested_name.clone());
                let labels: BTreeMap<String, String> =
                    serde_json::from_value(params["labels"].clone()).unwrap_or_default();
                g.run_labels.push(labels);
                g.next_term += 1;
                let pid = 4200 + g.next_term as i64;
                let cwd = params["cwd"].as_str().unwrap_or_default().to_owned();
                let mut term = json!({
                    "address": format!("t{}", g.next_term),
                    "name": requested_name,
                    "labels": params["labels"],
                    "argv": params["argv"],
                    "cwd": cwd,
                    "pid": pid,
                    "foreground": {
                        "pid": pid,
                        "name": g.profile.fg_name,
                        "argv": g.profile.fg_argv,
                        "cwd": cwd,
                    },
                    "state": "live",
                    "cols": 80,
                    "rows": 24,
                });
                if let Some(ref status) = g.profile.status {
                    term["status"] = status.clone();
                }
                g.live.push(term.clone());
                Ok(term)
            }
            "terminal.wait" => {
                Ok(json!({ "ended": true, "reason": "status", "status": "idle", "turn": 0 }))
            }
            "terminal.send" => {
                let mut g = state.lock().unwrap();
                if let Some(t) = params["terminal"].as_str() {
                    g.sent_terminals.push(t.to_owned());
                }
                Ok(json!({ "started": true, "status": "working", "turn": 1 }))
            }
            "events.subscribe" => Ok(json!({
                "channel": 1,
                "seq": 1,
                "terminals": state.lock().unwrap().live.clone(),
            })),
            "doc.get" => Ok(json!({ "value": null, "version": 0 })),
            "doc.set" => Ok(json!({ "version": 1 })),
            _ => Ok(json!({})),
        }
    }

    fn init_git_repo(dir: &Path) -> PathBuf {
        fs::create_dir_all(dir).unwrap();
        let repo = fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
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
        repo
    }

    fn run_orcherd(cwd: &Path, state_dir: &Path, sock: &Path, args: &[&str]) -> Value {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_orcherd"));
        cmd.current_dir(cwd)
            .args(args)
            .env("ORCHERD_STATE_DIR", state_dir)
            .env("ORCHERD_NO_AUTO_DAEMON", "1")
            .env("HC_SOCKET", sock);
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
        assert!(
            out.status.success(),
            "args={args:?}\nstdout={}\nstderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).unwrap()
    }

    #[test]
    fn vibe_rs_with_status_app_and_process_globs_matches_in_daemon_and_spawn_warm_reuse() {
        let tmp = TempDir::new().unwrap();
        let repo = init_git_repo(&tmp.path().join("repo"));
        let state_dir = tmp.path().join("state");
        fs::write(
            repo.join(".orcherd.toml"),
            r#"
[agents.vibe]
argv = ["vibe", "--trust", "--auto-approve"]
process_globs = ["vibe", "vibe-*"]
"#,
        )
        .unwrap();

        let core = FakeCore::start(
            tmp.path().join("hc.sock"),
            LaunchProfile {
                fg_name: "vibe-rs".to_owned(),
                fg_argv: vec![
                    "vibe".to_owned(),
                    "--trust".to_owned(),
                    "--auto-approve".to_owned(),
                ],
                status: Some(json!({ "app": "vibe", "state": "idle" })),
            },
        );

        run_orcherd(
            &repo,
            &state_dir,
            &core.sock,
            &[
                "init",
                "--name",
                "vibe-team",
                "--template",
                "small",
                "--json",
            ],
        );

        // 1. Cold spawn launches `vibe`; inline ring delivers doorbell to `t1` without false exit.
        let first = run_orcherd(
            &repo,
            &state_dir,
            &core.sock,
            &[
                "spawn",
                "--seat",
                "worker-vibe",
                "--agent",
                "vibe",
                "--spec",
                "Task 1",
                "--no-ui",
                "--json",
            ],
        );
        assert_eq!(first["data"]["value"]["warm_reuse"].as_bool(), Some(false));
        assert_eq!(
            first["data"]["value"]["seat"]["address"]["terminal"].as_str(),
            Some("t1")
        );
        assert_eq!(core.run_names().len(), 1);
        assert_eq!(core.sent_terminals(), vec!["t1"]);

        // 2. Warm reuse recognizes live `vibe-rs` with `status.app = "vibe"` without relaunching.
        let t2 = run_orcherd(
            &repo,
            &state_dir,
            &core.sock,
            &["task", "create", "--spec", "Task 2", "--json"],
        )["data"]["value"]["task_id"]
            .as_str()
            .unwrap()
            .to_owned();
        let warm = run_orcherd(
            &repo,
            &state_dir,
            &core.sock,
            &[
                "spawn",
                "--seat",
                "worker-vibe",
                "--task",
                &t2,
                "--no-ui",
                "--json",
            ],
        );
        assert_eq!(warm["data"]["value"]["warm_reuse"].as_bool(), Some(true));
        assert_eq!(
            core.run_names().len(),
            1,
            "must warm-reuse rather than re-running terminal"
        );
        assert_eq!(core.sent_terminals().len(), 2);

        // 3. Drop OSC 7501 status and record.argv so ONLY `[agents.vibe].process_globs` matches `vibe-rs`.
        core.set_terminal_argv("t1", &[]);
        core.set_terminal_foreground("t1", "vibe-rs", &["vibe-rs"], None);
        let t3 = run_orcherd(
            &repo,
            &state_dir,
            &core.sock,
            &["task", "create", "--spec", "Task 3", "--json"],
        )["data"]["value"]["task_id"]
            .as_str()
            .unwrap()
            .to_owned();
        let warm_glob = run_orcherd(
            &repo,
            &state_dir,
            &core.sock,
            &[
                "spawn",
                "--seat",
                "worker-vibe",
                "--task",
                &t3,
                "--no-ui",
                "--json",
            ],
        );
        assert_eq!(
            warm_glob["data"]["value"]["warm_reuse"].as_bool(),
            Some(true)
        );
        assert_eq!(core.run_names().len(), 1);

        // Send a message and tick daemon once: must ring `t1` and produce ZERO escalations.
        run_orcherd(
            &repo,
            &state_dir,
            &core.sock,
            &[
                "send",
                "--to",
                "worker-vibe",
                "--subject",
                "ping",
                "--body",
                "check in",
                "--json",
            ],
        );
        let sent_before_daemon_tick = core.sent_terminals().len();
        let mut daemon_cmd = Command::new(env!("CARGO_BIN_EXE_orcherd"));
        daemon_cmd
            .current_dir(&repo)
            .args(["daemon", "run", "--once"])
            .env("ORCHERD_STATE_DIR", &state_dir)
            .env("ORCHERD_NO_AUTO_DAEMON", "1")
            .env("HC_SOCKET", &core.sock);
        for var in [
            "ORCHERD_TEAM",
            "ORCHERD_SEAT",
            "ORCHERD_DISPATCH",
            "ORCHERD_REMOTE_SOCKET",
            "HC_TERMINAL_ID",
            "HERDR_PANE_ID",
            "HC_BINARY",
        ] {
            daemon_cmd.env_remove(var);
        }
        let daemon_out = daemon_cmd.output().unwrap();
        assert!(
            daemon_out.status.success(),
            "daemon run --once failed: {}",
            String::from_utf8_lossy(&daemon_out.stderr)
        );
        assert_eq!(
            core.sent_terminals().len(),
            sent_before_daemon_tick + 1,
            "daemon must recognize live vibe-rs via process_globs and deliver doorbell"
        );
        let super_inbox = run_orcherd(
            &repo,
            &state_dir,
            &core.sock,
            &["inbox", "--seat", "super", "--peek", "--json"],
        );
        let escalations = super_inbox["data"]["value"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|item| item["kind"].as_str() == Some("escalation"))
            .count();
        assert_eq!(
            escalations, 0,
            "live vibe-rs must not trip exited-back-to-shell escalation"
        );

        // 4. When `vibe` genuinely exits back to `bash` (with stale `status.app = "vibe"`),
        // daemon escalates `exited` and does NOT ring the shell.
        core.set_terminal_foreground(
            "t1",
            "bash",
            &["-bash"],
            Some(json!({ "app": "vibe", "state": "idle" })),
        );
        run_orcherd(
            &repo,
            &state_dir,
            &core.sock,
            &[
                "send",
                "--to",
                "worker-vibe",
                "--subject",
                "after-exit",
                "--body",
                "hello?",
                "--json",
            ],
        );
        let sent_before_exit_tick = core.sent_terminals().len();
        let mut daemon_exit_cmd = Command::new(env!("CARGO_BIN_EXE_orcherd"));
        daemon_exit_cmd
            .current_dir(&repo)
            .args(["daemon", "run", "--once"])
            .env("ORCHERD_STATE_DIR", &state_dir)
            .env("ORCHERD_NO_AUTO_DAEMON", "1")
            .env("HC_SOCKET", &core.sock);
        for var in [
            "ORCHERD_TEAM",
            "ORCHERD_SEAT",
            "ORCHERD_DISPATCH",
            "ORCHERD_REMOTE_SOCKET",
            "HC_TERMINAL_ID",
            "HERDR_PANE_ID",
            "HC_BINARY",
        ] {
            daemon_exit_cmd.env_remove(var);
        }
        let daemon_exit = daemon_exit_cmd.output().unwrap();
        assert!(daemon_exit.status.success());
        assert_eq!(
            core.sent_terminals().len(),
            sent_before_exit_tick,
            "must not type doorbell into bash shell after agent exited"
        );
        let super_inbox_after = run_orcherd(
            &repo,
            &state_dir,
            &core.sock,
            &["inbox", "--seat", "super", "--peek", "--json"],
        );
        let exit_escalations: Vec<_> = super_inbox_after["data"]["value"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|item| {
                item["kind"].as_str() == Some("escalation")
                    && item["body"]
                        .as_str()
                        .is_some_and(|b| b.contains("exited back to shell"))
            })
            .collect();
        assert_eq!(
            exit_escalations.len(),
            1,
            "genuine exit to bash must escalate once"
        );
    }

    #[test]
    fn two_teams_on_same_host_launching_same_seat_name_derive_distinct_hc_terminal_names() {
        let tmp = TempDir::new().unwrap();
        let repo_a = init_git_repo(&tmp.path().join("repo-a"));
        let repo_b = init_git_repo(&tmp.path().join("repo-b"));
        let state_dir = tmp.path().join("state");
        let core = FakeCore::start(
            tmp.path().join("hc.sock"),
            LaunchProfile {
                fg_name: "muse-bin-1.4.28".to_owned(),
                fg_argv: vec!["muse-bin-1.4.28".to_owned()],
                status: Some(json!({ "app": "muse", "state": "idle" })),
            },
        );

        let team_a_id = run_orcherd(
            &repo_a,
            &state_dir,
            &core.sock,
            &["init", "--name", "proj-a", "--template", "small", "--json"],
        )["team_id"]
            .as_str()
            .unwrap()
            .to_owned();
        let team_b_id = run_orcherd(
            &repo_b,
            &state_dir,
            &core.sock,
            &["init", "--name", "proj-b", "--template", "small", "--json"],
        )["team_id"]
            .as_str()
            .unwrap()
            .to_owned();

        let spawn_a = run_orcherd(
            &repo_a,
            &state_dir,
            &core.sock,
            &[
                "--team",
                "proj-a",
                "spawn",
                "--seat",
                "worker-muse-1",
                "--agent",
                "muse",
                "--spec",
                "Work A",
                "--no-ui",
                "--json",
            ],
        );
        let spawn_b = run_orcherd(
            &repo_b,
            &state_dir,
            &core.sock,
            &[
                "--team",
                "proj-b",
                "spawn",
                "--seat",
                "worker-muse-1",
                "--agent",
                "muse",
                "--spec",
                "Work B",
                "--no-ui",
                "--json",
            ],
        );

        // Both spawns succeed without colliding on `terminal.run` and bind distinct addresses.
        assert_eq!(
            spawn_a["data"]["value"]["seat"]["name"].as_str(),
            Some("worker-muse-1")
        );
        assert_eq!(
            spawn_b["data"]["value"]["seat"]["name"].as_str(),
            Some("worker-muse-1")
        );
        let addr_a = spawn_a["data"]["value"]["seat"]["address"]["terminal"]
            .as_str()
            .unwrap();
        let addr_b = spawn_b["data"]["value"]["seat"]["address"]["terminal"]
            .as_str()
            .unwrap();
        assert_ne!(addr_a, addr_b);

        // `hc` terminal names are distinct, team-namespaced, valid for hc, and labels stay readable.
        let names = core.run_names();
        assert_eq!(names.len(), 2);
        let name_a = names[0].as_deref().expect("team A terminal name");
        let name_b = names[1].as_deref().expect("team B terminal name");
        assert_ne!(name_a, name_b);
        assert_ne!(name_a, "worker-muse-1");
        assert_ne!(name_b, "worker-muse-1");
        assert!(is_valid_hc_name(name_a), "invalid hc name: {name_a}");
        assert!(is_valid_hc_name(name_b), "invalid hc name: {name_b}");
        assert!(
            name_a.starts_with("proj-a-") && name_a.ends_with("-worker-muse-1"),
            "{name_a}"
        );
        assert!(
            name_b.starts_with("proj-b-") && name_b.ends_with("-worker-muse-1"),
            "{name_b}"
        );

        let labels = core.run_labels();
        assert_eq!(
            labels[0].get("orcherd.team").map(String::as_str),
            Some(team_a_id.as_str())
        );
        assert_eq!(
            labels[0].get("orcherd.seat").map(String::as_str),
            Some("worker-muse-1")
        );
        assert_eq!(
            labels[1].get("orcherd.team").map(String::as_str),
            Some(team_b_id.as_str())
        );
        assert_eq!(
            labels[1].get("orcherd.seat").map(String::as_str),
            Some("worker-muse-1")
        );

        // `orcherd status` shows clean seat names and bound addresses for both teams.
        let status_a = run_orcherd(
            &repo_a,
            &state_dir,
            &core.sock,
            &["--team", "proj-a", "status", "--json"],
        );
        let status_b = run_orcherd(
            &repo_b,
            &state_dir,
            &core.sock,
            &["--team", "proj-b", "status", "--json"],
        );
        let seat_a = status_a["data"]["value"]["seats"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["name"].as_str() == Some("worker-muse-1"))
            .unwrap();
        let seat_b = status_b["data"]["value"]["seats"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["name"].as_str() == Some("worker-muse-1"))
            .unwrap();
        assert_eq!(seat_a["address"]["terminal"].as_str(), Some(addr_a));
        assert_eq!(seat_b["address"]["terminal"].as_str(), Some(addr_b));
    }
}
