//! Daemon lifecycle management: lock file, detached spawn/stop, PID checks,
//! and per-machine Unix socket listeners for remote tunneled seats.

use crate::{
    error::{Error, Result},
    tunnel::remove_stale_socket,
};
use orcherd_core::Store;
use orcherd_hc::new_command;
use serde::Serialize;
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::Stdio,
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DaemonStatus {
    pub lock_path: PathBuf,
    pub pid: Option<u32>,
    pub running: bool,
    pub state_dir: PathBuf,
}

pub fn lock_file_path(state_dir: &Path) -> PathBuf {
    state_dir.join("daemon.lock")
}

pub fn status(state_dir: &Path) -> DaemonStatus {
    let lock_path = lock_file_path(state_dir);
    let pid = fs::read_to_string(&lock_path)
        .ok()
        .and_then(|s| s.trim().parse::<u32>().ok())
        .filter(|&pid| process_is_alive(pid));
    DaemonStatus {
        state_dir: state_dir.to_path_buf(),
        lock_path,
        running: pid.is_some(),
        pid,
    }
}

pub fn start_detached(state_dir: &Path) -> Result<DaemonStatus> {
    let current = status(state_dir);
    if current.running {
        return Ok(current);
    }
    fs::create_dir_all(state_dir)
        .map_err(|e| Error::message(format!("failed to create `{}`: {e}", state_dir.display())))?;
    let exe = crate::self_update::stable_exe()
        .map_err(|e| Error::message(format!("failed to resolve current exe: {e}")))?;
    let mut cmd = new_command(&exe);
    cmd.args(["daemon", "run"])
        .env("ORCHERD_STATE_DIR", state_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let child = cmd
        .spawn()
        .map_err(|e| Error::message(format!("failed to spawn detached daemon: {e}")))?;
    let pid = child.id();
    let lock_path = lock_file_path(state_dir);
    let _ = fs::write(&lock_path, format!("{pid}\n"));
    Ok(DaemonStatus {
        state_dir: state_dir.to_path_buf(),
        lock_path,
        running: true,
        pid: Some(pid),
    })
}

pub fn stop(state_dir: &Path) -> Result<DaemonStatus> {
    let current = status(state_dir);
    if let Some(pid) = current.pid {
        terminate_process(pid);
    }
    let _ = fs::remove_file(&current.lock_path);
    Ok(DaemonStatus {
        state_dir: state_dir.to_path_buf(),
        lock_path: current.lock_path,
        running: false,
        pid: None,
    })
}

#[cfg(unix)]
pub(crate) fn bind_remote_listeners(
    state_dir: &Path,
) -> BTreeMap<String, std::os::unix::net::UnixListener> {
    let mut map = BTreeMap::new();
    refresh_remote_listeners(state_dir, &mut map);
    map
}

#[cfg(unix)]
pub(crate) fn poll_remote_listeners(
    store: &mut Store,
    state_dir: &Path,
    listeners: &mut BTreeMap<String, std::os::unix::net::UnixListener>,
) {
    refresh_remote_listeners(state_dir, listeners);
    for (machine, listener) in listeners.iter() {
        while let Ok((stream, _)) = listener.accept() {
            let m = if machine == "default" {
                None
            } else {
                Some(machine.as_str())
            };
            crate::remote::handle_client_stream(store, stream, m);
        }
    }
}

#[cfg(unix)]
fn refresh_remote_listeners(
    state_dir: &Path,
    map: &mut BTreeMap<String, std::os::unix::net::UnixListener>,
) {
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::UnixListener;

    let remote_dir = state_dir.join("remote");
    let _ = fs::create_dir_all(&remote_dir);
    let default_sock = remote_dir.join("default.sock");
    if !map.contains_key("default") {
        let _ = remove_stale_socket(&default_sock);
        if let Ok(listener) = UnixListener::bind(&default_sock) {
            let _ = fs::set_permissions(&default_sock, fs::Permissions::from_mode(0o600));
            let _ = listener.set_nonblocking(true);
            map.insert("default".to_owned(), listener);
        }
    }
    if let Ok(entries) = fs::read_dir(&remote_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) == Some("sock")
                && let Some(stem) = path.file_stem().and_then(|s| s.to_str())
                && !map.contains_key(stem)
            {
                let _ = remove_stale_socket(&path);
                if let Ok(listener) = UnixListener::bind(&path) {
                    let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o600));
                    let _ = listener.set_nonblocking(true);
                    map.insert(stem.to_owned(), listener);
                }
            }
        }
    }
}

/// Linux answers from `/proc`; macOS and the BSDs have no `/proc`, so ask `kill -0`,
/// which checks the pid without signalling it. Without this, macOS never saw a running
/// daemon: `daemon stop` was a no-op and every `init`/`spawn` started another one.
#[cfg(unix)]
pub(crate) fn process_is_alive(pid: u32) -> bool {
    if Path::new("/proc/self").exists() {
        return Path::new(&format!("/proc/{pid}")).exists();
    }
    new_command("kill")
        .args(["-0", &pid.to_string()])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

#[cfg(not(unix))]
pub(crate) fn process_is_alive(_pid: u32) -> bool {
    false
}

#[cfg(unix)]
pub(crate) fn terminate_process(pid: u32) {
    let _ = new_command("kill")
        .args(["-TERM", &pid.to_string()])
        .status();
}

#[cfg(not(unix))]
pub(crate) fn terminate_process(_pid: u32) {}
