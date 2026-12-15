//! `orcherd` standalone binary entry point.
// Tests start real processes and use unwrap/expect; production code uses `new_command`.
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

/// `println!` that exits quietly when stdout is closed (`orcherd log | head`) instead of
/// panicking with "failed printing to stdout: Broken pipe".
macro_rules! outln {
    ($($arg:tt)*) => { $crate::output::emit(&format!($($arg)*), true) };
}
/// `print!` with the same broken-pipe handling as `outln!`.
macro_rules! out {
    ($($arg:tt)*) => { $crate::output::emit(&format!($($arg)*), false) };
}

pub mod active_watch;
pub mod agent_argv;
pub mod agy_trust;
pub mod board;
pub mod cli;
pub mod core_link;
pub mod daemon;
pub mod daemon_events;
pub mod daemon_proc;
pub mod error;
pub use error::{Error, Result};
pub mod freeze;
pub mod git_ref;
pub mod herdr_space;
pub mod identity;
pub mod keepalive;
pub mod land;
pub mod mod_install;
pub mod model_check;
pub mod output;
pub mod preflight;
pub mod remote;
pub mod retention;
pub mod safe_profile;
pub mod seat_parent;
pub mod self_update;
pub mod skills;
pub mod spawn;
pub mod spawn_replay;
pub mod stall;
pub mod task_cmd;
pub mod tunnel;
pub mod tunnel_watch;
pub mod worktree;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_daemon;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match cli::run_from_args(args) {
        Ok(code) => std::process::exit(code),
        Err(err) => {
            if err.json {
                let payload = serde_json::json!({
                    "ok": false,
                    "error": err.message,
                });
                outln!(
                    "{}",
                    serde_json::to_string_pretty(&payload).unwrap_or_else(|_| payload.to_string())
                );
            } else {
                eprintln!("orcherd error: {}", err.message);
            }
            std::process::exit(1);
        }
    }
}
