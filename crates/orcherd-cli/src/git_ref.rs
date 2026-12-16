//! Git commit/branch resolution helpers for `orcherd done` and `orcherd verdict`.

use crate::{
    cli::GlobalFlags,
    error::{Error, Result},
    identity::{resolve_actor, resolve_db_path, resolve_state_dir, resolve_team_ref},
};
use orcherd_core::{Actor, Store};
use orcherd_hc::new_command;
use std::{
    env, fs,
    path::{Path, PathBuf},
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ResolvedDoneGit {
    pub branch: Option<String>,
    pub commit_sha: Option<String>,
}

struct SeatGitContext {
    seat_name: String,
    seat_worktree: Option<PathBuf>,
    workspace_root: Option<PathBuf>,
}

struct WorktreeHead {
    toplevel: PathBuf,
    commit_sha: String,
    branch: Option<String>,
}

/// Resolves the submitted commit SHA and branch for `orcherd done`.
///
/// Precedence:
/// 1. Explicit `--commit`/`--sha` (canonicalized via `git rev-parse --verify <rev>^{commit}` when inside a Git repo).
/// 2. Explicit `--branch` (resolved to its commit SHA when inside a Git repo).
/// 3. Automatic `HEAD` inspection of `cwd` and the calling seat's recorded `worktree_path`,
///    failing with an explicit ambiguity error when they point to different commits.
pub(crate) fn resolve_done_git(
    explicit_branch: Option<String>,
    explicit_commit: Option<String>,
    global: &GlobalFlags,
) -> Result<ResolvedDoneGit> {
    let cwd = env::current_dir().ok();
    let ctx = load_local_seat_context(global)?;

    if let Some(raw_commit) = explicit_commit {
        let trimmed = raw_commit.trim();
        if trimmed.is_empty() {
            return Err(Error::Usage("`--commit` cannot be empty".to_owned()));
        }
        if let Some(git_dir) = first_git_dir(&[
            cwd.as_deref(),
            ctx.as_ref().and_then(|c| c.seat_worktree.as_deref()),
            ctx.as_ref().and_then(|c| c.workspace_root.as_deref()),
        ]) {
            let full = git_verify_commit(&git_dir, trimmed)?;
            return Ok(ResolvedDoneGit {
                branch: explicit_branch,
                commit_sha: Some(full),
            });
        }
        return Ok(ResolvedDoneGit {
            branch: explicit_branch,
            commit_sha: Some(trimmed.to_owned()),
        });
    }

    if let Some(raw_branch) = explicit_branch {
        let trimmed = raw_branch.trim();
        if trimmed.is_empty() {
            return Err(Error::Usage("`--branch` cannot be empty".to_owned()));
        }
        if let Some(git_dir) = first_git_dir(&[
            cwd.as_deref(),
            ctx.as_ref().and_then(|c| c.seat_worktree.as_deref()),
            ctx.as_ref().and_then(|c| c.workspace_root.as_deref()),
        ]) {
            let full = git_verify_commit(&git_dir, &format!("refs/heads/{trimmed}"))
                .or_else(|_| git_verify_commit(&git_dir, trimmed))
                .map_err(|e| {
                    Error::message(format!(
                        "branch `{trimmed}` does not resolve to a commit in `{}` ({e}); pass `--commit <sha>` explicitly",
                        git_dir.display()
                    ))
                })?;
            return Ok(ResolvedDoneGit {
                branch: Some(trimmed.to_owned()),
                commit_sha: Some(full),
            });
        }
        return Ok(ResolvedDoneGit {
            branch: Some(trimmed.to_owned()),
            commit_sha: None,
        });
    }

    let cwd_head = cwd.as_deref().and_then(read_worktree_head);
    let seat_head = ctx
        .as_ref()
        .and_then(|c| c.seat_worktree.as_deref())
        .and_then(read_worktree_head);

    match (cwd_head, seat_head) {
        (Some(cwd_info), Some(wt_info)) => {
            let same_dir =
                canonical_or_raw(&cwd_info.toplevel) == canonical_or_raw(&wt_info.toplevel);
            if same_dir || cwd_info.commit_sha == wt_info.commit_sha {
                Ok(ResolvedDoneGit {
                    branch: wt_info.branch.or(cwd_info.branch),
                    commit_sha: Some(wt_info.commit_sha),
                })
            } else {
                let seat_label = ctx.as_ref().map_or("caller", |c| c.seat_name.as_str());
                Err(Error::message(format!(
                    "ambiguous commit SHA for `done`: current worktree `{}` is at `{}` while seat `{seat_label}` worktree `{}` is at `{}`; run `orcherd done` from the target worktree or pass `--commit <sha>` explicitly",
                    cwd_info.toplevel.display(),
                    cwd_info.commit_sha,
                    wt_info.toplevel.display(),
                    wt_info.commit_sha
                )))
            }
        }
        (Some(info), None) | (None, Some(info)) => Ok(ResolvedDoneGit {
            branch: info.branch,
            commit_sha: Some(info.commit_sha),
        }),
        (None, None) => Ok(ResolvedDoneGit {
            branch: None,
            commit_sha: None,
        }),
    }
}

/// Resolves an optional `--commit`/`--sha` argument for `orcherd verdict`.
///
/// When omitted, returns `Ok(None)` so `orcherd-core` binds `PASS` to the commit SHA
/// recorded by the assignee at `done` time (never guessing from the reviewer's `cwd`).
pub(crate) fn resolve_verdict_commit(
    explicit_commit: Option<String>,
    global: &GlobalFlags,
) -> Result<Option<String>> {
    let Some(raw_commit) = explicit_commit else {
        return Ok(None);
    };
    let trimmed = raw_commit.trim();
    if trimmed.is_empty() {
        return Err(Error::Usage("`--commit` cannot be empty".to_owned()));
    }
    let cwd = env::current_dir().ok();
    let ctx = load_local_seat_context(global)?;
    if let Some(git_dir) = first_git_dir(&[
        cwd.as_deref(),
        ctx.as_ref().and_then(|c| c.workspace_root.as_deref()),
    ]) {
        let full = git_verify_commit(&git_dir, trimmed)?;
        return Ok(Some(full));
    }
    Ok(Some(trimmed.to_owned()))
}

fn load_local_seat_context(global: &GlobalFlags) -> Result<Option<SeatGitContext>> {
    if env::var("ORCHERD_REMOTE_SOCKET")
        .ok()
        .is_some_and(|v| !v.trim().is_empty())
    {
        return Ok(None);
    }
    let state_dir = resolve_state_dir();
    let db_path = resolve_db_path(&state_dir);
    if !db_path.is_file() {
        return Ok(None);
    }
    let Ok(store) = Store::open_read_only(&db_path) else {
        return Ok(None);
    };
    let team_ref =
        resolve_team_ref(global.team.as_deref(), Some(&store)).map_err(Error::message)?;
    let Ok(team) = store.resolve_team(team_ref.as_deref()) else {
        return Ok(None);
    };
    let actor = resolve_actor(Some(&store), team_ref.as_deref(), global.act_as.as_deref());
    let workspace_root =
        (!team.workspace_root.trim().is_empty()).then(|| PathBuf::from(&team.workspace_root));
    let seat_worktree = if let Actor::Seat { ref seat_name, .. } = actor
        && let Ok(proj) = store.team_projection(&team.team_id)
    {
        let clean = seat_name.trim().trim_start_matches('@');
        proj.seats
            .into_iter()
            .find(|s| s.name == clean || s.seat_id == clean)
            .and_then(|s| s.worktree_path)
            .filter(|p| !p.trim().is_empty())
            .map(PathBuf::from)
    } else {
        None
    };
    Ok(Some(SeatGitContext {
        seat_name: actor.actor_name().to_owned(),
        seat_worktree,
        workspace_root,
    }))
}

fn first_git_dir(candidates: &[Option<&Path>]) -> Option<PathBuf> {
    for candidate in candidates.iter().flatten() {
        if let Some(top) = git_toplevel(candidate) {
            return Some(top);
        }
    }
    None
}

fn read_worktree_head(dir: &Path) -> Option<WorktreeHead> {
    let toplevel = git_toplevel(dir)?;
    let commit_sha = git_verify_commit(&toplevel, "HEAD").ok()?;
    let branch = git_stdout(&toplevel, &["symbolic-ref", "--short", "-q", "HEAD"]).ok();
    Some(WorktreeHead {
        toplevel,
        commit_sha,
        branch,
    })
}

fn git_toplevel(dir: &Path) -> Option<PathBuf> {
    if !dir.is_dir() {
        return None;
    }
    git_stdout(dir, &["rev-parse", "--show-toplevel"])
        .ok()
        .map(PathBuf::from)
}

fn git_verify_commit(dir: &Path, rev: &str) -> Result<String> {
    let spec = format!("{rev}^{{commit}}");
    git_stdout(dir, &["rev-parse", "--verify", &spec]).map_err(|err| {
        Error::message(format!(
            "commit `{rev}` not found in `{}` ({err}). Pass a valid `--commit <sha>`.",
            dir.display()
        ))
    })
}

fn git_stdout(cwd: &Path, args: &[&str]) -> Result<String> {
    let out = new_command("git")
        .current_dir(cwd)
        .args(args)
        .output()
        .map_err(|e| Error::message(format!("failed to run git {args:?}: {e}")))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_owned();
        let stdout = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        return Err(Error::message(if !stderr.is_empty() {
            stderr
        } else {
            stdout
        }));
    }
    let text = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    if text.is_empty() {
        return Err(Error::message("empty git output"));
    }
    Ok(text)
}

fn canonical_or_raw(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}
