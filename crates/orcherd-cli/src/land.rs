//! `orcherd land <task_id> --sha <commit>`: gate, rebase, fast-forward `main` & push,
//! complete the task, and post one bulletin entry in a single idempotent step (#5).
//!
//! Never force-pushes and never switches branches or modifies dirty files in the shared
//! checkout; all rebasing and verification gates run inside a detached throwaway worktree.

use crate::{
    cli::{GlobalFlags, req_val},
    identity::{
        annotate_team_not_found, resolve_actor, resolve_db_path, resolve_state_dir,
        resolve_team_ref,
    },
    output::format_receipt_with_full,
    worktree::{apply_bootstrap_copies, apply_bootstrap_symlinks, load_project_config},
};
use orcherd_core::{
    Actor, GateRun, Op, Receipt, ReceiptData, RequestEnvelope, SeatRole, Store, Task, TaskStatus,
};
use orcherd_hc::new_command;
use std::{
    path::{Path, PathBuf},
    process::Output,
    time::Instant,
};

const MAX_GATE_OUTPUT_BYTES: usize = 4096;

struct ThrowawayWorktree {
    repo_root: PathBuf,
    path: PathBuf,
    parent_dir: PathBuf,
}

impl ThrowawayWorktree {
    fn create(repo_root: &Path, commit_sha: &str) -> Result<Self, String> {
        let parent_dir =
            std::env::temp_dir().join(format!("orcherd-land-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&parent_dir)
            .map_err(|e| format!("failed to create temp dir for throwaway worktree: {e}"))?;
        let wt_path = parent_dir.join("wt");
        let wt_str = wt_path.to_string_lossy().to_string();
        if let Err(err) = run_git(
            repo_root,
            &["worktree", "add", "--detach", &wt_str, commit_sha],
        ) {
            let _ = std::fs::remove_dir_all(&parent_dir);
            return Err(format!(
                "failed to create throwaway worktree at `{commit_sha}`: {err}"
            ));
        }
        Ok(Self {
            repo_root: repo_root.to_path_buf(),
            path: wt_path,
            parent_dir,
        })
    }
}

impl Drop for ThrowawayWorktree {
    fn drop(&mut self) {
        let wt_str = self.path.to_string_lossy().to_string();
        let _ = new_command("git")
            .current_dir(&self.repo_root)
            .args(["worktree", "remove", "--force", &wt_str])
            .output();
        let _ = std::fs::remove_dir_all(&self.parent_dir);
    }
}

pub fn handle_land(args: &[String], global: &GlobalFlags) -> Result<i32, String> {
    let mut task_id = None;
    let mut sha = None;
    let mut base_branch = "main".to_owned();
    let mut remote = "origin".to_owned();
    let mut rebase = false;
    let mut no_push = false;
    let mut cli_gates: Vec<String> = Vec::new();

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--task" | "--id" => {
                i += 1;
                task_id = Some(req_val(args, i, "--task")?.to_owned());
            }
            "--sha" | "--commit" => {
                i += 1;
                sha = Some(req_val(args, i, "--sha")?.to_owned());
            }
            "--base" | "--base-branch" => {
                i += 1;
                base_branch = req_val(args, i, "--base")?.to_owned();
            }
            "--remote" => {
                i += 1;
                remote = req_val(args, i, "--remote")?.to_owned();
            }
            "--gate" => {
                i += 1;
                cli_gates.push(req_val(args, i, "--gate")?.to_owned());
            }
            "--rebase" => rebase = true,
            "--no-push" => no_push = true,
            val if !val.starts_with('-') && task_id.is_none() => {
                task_id = Some(val.to_owned());
            }
            other => return Err(format!("unknown `land` option `{other}`")),
        }
        i += 1;
    }

    let task_id = task_id.ok_or_else(|| "`land` requires `<task_id>`".to_owned())?;
    let sha = sha.ok_or_else(|| "`land` requires `--sha <commit>`".to_owned())?;

    let state_dir = resolve_state_dir();
    let db_path = resolve_db_path(&state_dir);
    let mut store =
        Store::open(&db_path).map_err(|e| format!("failed to open `{}`: {e}", db_path.display()))?;
    let team_ref = resolve_team_ref(global.team.as_deref(), Some(&store))?;
    let actor = resolve_actor(Some(&store), team_ref.as_deref(), global.act_as.as_deref());

    // Idempotent replay short-circuit: never re-run gates or re-push when `--request-id`
    // already committed a `TaskLand` receipt.
    if let Some(ref req_id) = global.request_id
        && let Some(cached) = store
            .find_cached_receipt(team_ref.as_deref(), &actor, req_id)
            .map_err(|e| annotate_team_not_found(e.to_string(), &state_dir))?
    {
        outln!(
            "{}",
            format_receipt_with_full(&cached, global.json, global.full)
        );
        return Ok(if cached.failed_stage.is_some() { 1 } else { 0 });
    }

    let team = store
        .resolve_team(team_ref.as_deref())
        .map_err(|e| annotate_team_not_found(e.to_string(), &state_dir))?;
    let proj = store
        .team_projection(&team.team_id)
        .map_err(|e| format!("failed to load team projection: {e}"))?;

    // Validate caller authority (supervisor or human only) and freeze state before touching git.
    if let Actor::Seat { ref seat_name, .. } = actor
        && proj
            .seats
            .iter()
            .find(|s| s.name == *seat_name || s.seat_id == *seat_name)
            .is_none_or(|s| s.role != SeatRole::Supervisor)
    {
        return Err("only the supervisor or a human may land a task".to_owned());
    }
    if let Some(ref paused_at) = proj.team.paused_at {
        return Err(format!(
            "team is frozen since {paused_at}: {}. Run `orcherd unfreeze` before landing",
            proj.team.paused_reason.as_deref().unwrap_or("no reason given")
        ));
    }

    let repo_root = PathBuf::from(&team.workspace_root);
    // Fail closed if `.orcherd.toml` exists but is unreadable or invalid before touching Git.
    let cfg = load_project_config(&repo_root)?;

    let ReceiptData::Task(task) = store
        .apply(
            &actor,
            RequestEnvelope::new(Op::TaskShow {
                task_id: task_id.clone(),
            })
            .with_team(&team.team_id),
        )
        .map_err(|e| annotate_team_not_found(e.to_string(), &state_dir))?
        .data
    else {
        return Err("unexpected receipt for task lookup".to_owned());
    };

    if matches!(task.status, TaskStatus::Failed | TaskStatus::Cancelled) {
        let msg = format!("Task is {}; reopen it before landing.", task.status);
        return emit_failed_land(
            global,
            &team.team_id,
            &actor,
            *task,
            "task_status",
            msg,
            Vec::new(),
        );
    }

    if let Some(ref reviewer) = task.reviewer_seat {
        if !task.passed_verdict {
            return emit_failed_land(
                global,
                &team.team_id,
                &actor,
                *task.clone(),
                "verdict",
                format!(
                    "Task '{}' requires a passing verdict from `{reviewer}`. Run: orcherd verdict {} --verdict pass --body-file <review.md>",
                    task.task_id, task.task_id
                ),
                Vec::new(),
            );
        }
        if task
            .approved_commit_sha
            .as_deref()
            .is_none_or(|s| s.trim().is_empty())
        {
            return emit_failed_land(
                global,
                &team.team_id,
                &actor,
                *task.clone(),
                "verdict",
                format!(
                    "Task '{}' has a passing verdict from `{reviewer}` without a recorded approved commit SHA. Reopen task '{}' and record the reviewed commit SHA on `done`/`verdict` before landing.",
                    task.task_id, task.task_id
                ),
                Vec::new(),
            );
        }
    }

    let resolved_sha = match run_git(&repo_root, &["rev-parse", "--verify", &format!("{sha}^{{commit}}")]) {
        Ok(s) => s,
        Err(err) => {
            return emit_failed_land(
                global,
                &team.team_id,
                &actor,
                *task,
                "sha",
                format!("Commit `{sha}` not found in `{}` ({err}). Pass a valid `--sha <commit>`.", repo_root.display()),
                Vec::new(),
            );
        }
    };

    if let Some(ref reviewer) = task.reviewer_seat
        && let Some(ref approved_raw) = task.approved_commit_sha
    {
        let approved_full = match run_git(
            &repo_root,
            &["rev-parse", "--verify", &format!("{approved_raw}^{{commit}}")],
        ) {
            Ok(s) => s,
            Err(err) => {
                return emit_failed_land(
                    global,
                    &team.team_id,
                    &actor,
                    *task.clone(),
                    "verdict",
                    format!(
                        "Approved commit `{approved_raw}` from `{reviewer}` was not found in `{}` ({err}). Reopen task '{}' and review an existing commit.",
                        repo_root.display(),
                        task.task_id
                    ),
                    Vec::new(),
                );
            }
        };
        if resolved_sha != approved_full {
            return emit_failed_land(
                global,
                &team.team_id,
                &actor,
                *task.clone(),
                "verdict",
                format!(
                    "Commit `{resolved_sha}` does not match the commit approved by `{reviewer}` (`{approved_full}`). Land `{approved_full}`, or reopen task '{}' for review of `{resolved_sha}`.",
                    task.task_id
                ),
                Vec::new(),
            );
        }
    }

    let has_remote = !no_push && run_git(&repo_root, &["remote", "get-url", &remote]).is_ok();
    if !no_push && !has_remote {
        return emit_failed_land(
            global,
            &team.team_id,
            &actor,
            *task,
            "fetch",
            format!(
                "Remote `{remote}` is not configured in `{}`. Add the remote or pass `--no-push` for a local fast-forward.",
                repo_root.display()
            ),
            Vec::new(),
        );
    }

    // 1. Fetch remote base ref (when pushing) and determine the target base ref.
    let base_ref = if has_remote {
        if let Err(err) = run_git(&repo_root, &["fetch", &remote, &base_branch]) {
            return emit_failed_land(
                global,
                &team.team_id,
                &actor,
                *task,
                "fetch",
                format!("`git fetch {remote} {base_branch}` failed ({err}). Check network/remote and retry."),
                Vec::new(),
            );
        }
        format!("refs/remotes/{remote}/{base_branch}")
    } else {
        format!("refs/heads/{base_branch}")
    };

    let base_sha = match run_git(&repo_root, &["rev-parse", "--verify", &format!("{base_ref}^{{commit}}")]) {
        Ok(s) => s,
        Err(err) => {
            return emit_failed_land(
                global,
                &team.team_id,
                &actor,
                *task,
                "fetch",
                format!("Base ref `{base_ref}` not found ({err}). Pass `--base <branch>`."),
                Vec::new(),
            );
        }
    };

    let is_based = git_is_ancestor(&repo_root, &base_sha, &resolved_sha);
    if !is_based && !rebase {
        return emit_failed_land(
            global,
            &team.team_id,
            &actor,
            *task.clone(),
            "ancestry",
            format!(
                "Commit `{resolved_sha}` is not based on `{base_ref}` (`{base_sha}`). Rebase it or rerun: orcherd land {} --sha {sha} --rebase",
                task.task_id
            ),
            Vec::new(),
        );
    }

    // Create a detached throwaway worktree at `resolved_sha` (never touches shared checkout).
    let wt = match ThrowawayWorktree::create(&repo_root, &resolved_sha) {
        Ok(w) => w,
        Err(err) => {
            return emit_failed_land(
                global,
                &team.team_id,
                &actor,
                *task,
                "worktree",
                format!("{err}. Fix repository state and retry."),
                Vec::new(),
            );
        }
    };

    let source_sha = resolved_sha.clone();
    let land_sha = if is_based {
        resolved_sha
    } else {
        if let Err(err) = run_git(&wt.path, &["rebase", &base_sha]) {
            let _ = run_git(&wt.path, &["rebase", "--abort"]);
            return emit_failed_land(
                global,
                &team.team_id,
                &actor,
                *task,
                "rebase",
                format!("Rebase onto `{base_ref}` failed with conflicts ({err}). Resolve conflicts on the task branch and re-run `orcherd land`."),
                Vec::new(),
            );
        }
        run_git(&wt.path, &["rev-parse", "HEAD"])
            .map_err(|e| format!("failed to read rebased HEAD: {e}"))?
    };

    // Bootstrap symlinks/copies in throwaway worktree so project gates can run cleanly.
    let symlinks = if team.bootstrap_symlinks.is_empty() {
        &cfg.team.bootstrap_symlinks
    } else {
        &team.bootstrap_symlinks
    };
    let copies = if team.bootstrap_copies.is_empty() {
        &cfg.team.bootstrap_copies
    } else {
        &team.bootstrap_copies
    };
    let _ = apply_bootstrap_symlinks(&repo_root, &wt.path, symlinks);
    let _ = apply_bootstrap_copies(&repo_root, &wt.path, copies);

    // 2. Run verification gates at exact `land_sha`.
    let gate_cmds: Vec<String> = if !cli_gates.is_empty() {
        cli_gates
    } else if !task.gates.is_empty() {
        task.gates.clone()
    } else {
        cfg.team.land_gates
    };

    let mut gate_runs = Vec::with_capacity(gate_cmds.len());
    for cmd in &gate_cmds {
        let run = run_gate_command(&wt.path, cmd);
        let failed = !run.passed;
        gate_runs.push(run);
        if failed {
            return emit_failed_land(
                global,
                &team.team_id,
                &actor,
                *task,
                "gates",
                format!(
                    "Gate `{cmd}` failed at `{land_sha}`. Fix the failure on the task branch and re-run `orcherd land`."
                ),
                gate_runs,
            );
        }
    }

    // 3. Fast-forward and push (never force, never switch branches in the shared checkout).
    let pushed = if has_remote {
        let refspec = format!("{land_sha}:refs/heads/{base_branch}");
        if let Err(err) = run_git(&repo_root, &["push", &remote, &refspec]) {
            return emit_failed_land(
                global,
                &team.team_id,
                &actor,
                *task,
                "push",
                format!(
                    "Fast-forward push to `{remote}/{base_branch}` failed ({err}). Re-run with `--rebase` after checking remote changes."
                ),
                gate_runs,
            );
        }
        true
    } else {
        false
    };

    // With --no-push the local ref is the landing. Once a push succeeds, a
    // local checkout problem must not turn that published commit into a failed task.
    let mode = if pushed {
        LocalSync::AfterPush
    } else {
        LocalSync::Required
    };
    let local_sync_note = match fast_forward_local_ref(&repo_root, &base_branch, &land_sha, mode) {
        Ok(()) => None,
        Err(err) if pushed => Some(format!(
            "Remote `{remote}/{base_branch}` updated to `{land_sha}`. Could not sync the local branch. {err}"
        )),
        Err(err) => {
            return emit_failed_land(
                global,
                &team.team_id,
                &actor,
                *task,
                "fast_forward",
                format!("Could not fast-forward local `{base_branch}`. {err}"),
                gate_runs,
            );
        }
    };

    // Drop the throwaway worktree before recording the final transaction.
    drop(wt);

    // 4. Mark task completed with gate results and post one bulletin entry in one transaction.
    let mut env = RequestEnvelope::new(Op::TaskLand {
        task_id: task.task_id,
        commit_sha: land_sha,
        source_commit_sha: Some(source_sha),
        base_branch,
        pushed,
        gates: gate_runs,
    })
    .with_team(&team.team_id);
    if let Some(ref req_id) = global.request_id {
        env = env.with_request_id(req_id);
    }
    let mut receipt = store
        .apply(&actor, env)
        .map_err(|e| annotate_team_not_found(e.to_string(), &state_dir))?;
    if let Some(note) = local_sync_note {
        receipt.next = Some(note);
    }
    outln!(
        "{}",
        format_receipt_with_full(&receipt, global.json, global.full)
    );
    Ok(0)
}

fn emit_failed_land(
    global: &GlobalFlags,
    team_id: &str,
    actor: &Actor,
    task: Task,
    stage: &str,
    next: String,
    gates: Vec<GateRun>,
) -> Result<i32, String> {
    let data = if gates.is_empty() {
        ReceiptData::Task(Box::new(task))
    } else {
        ReceiptData::LandResult {
            reviewed_commit_sha: task.approved_commit_sha.clone(),
            task: Box::new(task),
            commit_sha: String::new(),
            base_branch: String::new(),
            pushed: false,
            gates,
            post_id: String::new(),
            unblocked_task_ids: Vec::new(),
        }
    };
    let receipt = Receipt {
        request_id: global.request_id.clone(),
        team_id: team_id.to_owned(),
        team_name: None,
        actor: actor.actor_name().to_owned(),
        next: Some(next),
        failed_stage: Some(stage.to_owned()),
        data,
    };
    outln!(
        "{}",
        format_receipt_with_full(&receipt, global.json, global.full)
    );
    Ok(1)
}

#[derive(Clone, Copy)]
enum LocalSync {
    Required,
    AfterPush,
}

/// Advance only the verified commit. A checked-out branch must go through
/// Git's worktree and index checks, never a bare ref update.
fn fast_forward_local_ref(
    repo_root: &Path,
    base_branch: &str,
    land_sha: &str,
    mode: LocalSync,
) -> crate::error::Result<()> {
    use crate::error::Error;

    let local_ref = format!("refs/heads/{base_branch}");
    let branch = run_git(
        repo_root,
        &["branch", "--list", "--format=%(objectname) %(worktreepath)", "--", base_branch],
    )?;
    if branch.is_empty() {
        if matches!(mode, LocalSync::Required) {
            return Err(Error::message(format!("Local `{base_branch}` disappeared during verification.")));
        }
        // Empty expected old value means create only if still absent.
        run_git(repo_root, &["update-ref", &local_ref, land_sha, ""])?;
        return Ok(());
    }
    let (old_local, checkout) = branch.split_once(' ').unwrap_or((&branch, ""));
    if old_local == land_sha {
        return Ok(());
    }
    if !git_is_ancestor(repo_root, old_local, land_sha) {
        return Err(Error::message(format!(
            "Local `{base_branch}` at `{old_local}` is not an ancestor of `{land_sha}`. Inspect the branch history before retrying."
        )));
    }

    if checkout.is_empty() {
        run_git(repo_root, &["update-ref", &local_ref, land_sha, old_local])?;
        return Ok(());
    }
    if run_git(repo_root, &["rev-parse", "--symbolic-full-name", "HEAD"])? != local_ref {
        return Err(Error::message(format!(
            "Branch `{base_branch}` is checked out in `{checkout}`. Free it there before retrying."
        )));
    }

    // After a push leave any dirty shared checkout alone. For local-only
    // landing Git itself checks untracked collisions during the fast-forward.
    let untracked = match mode {
        LocalSync::Required => "--untracked-files=no",
        LocalSync::AfterPush => "--untracked-files=normal",
    };
    let changes = run_git(repo_root, &["status", "--porcelain", untracked])?;
    if let Some(first) = changes.lines().next() {
        return Err(Error::message(format!(
            "Shared checkout has pending changes (`{first}`). Inspect `git status` and save your changes before updating `{base_branch}`."
        )));
    }

    run_git(
        repo_root,
        &["merge", "--ff-only", "--no-squash", "--no-autostash", "--no-overwrite-ignore", land_sha],
    )?;
    Ok(())
}

fn run_gate_command(cwd: &Path, cmd: &str) -> GateRun {
    let start = Instant::now();
    #[cfg(unix)]
    let out = new_command("sh")
        .current_dir(cwd)
        .args(["-lc", cmd])
        .output();
    #[cfg(windows)]
    let out = new_command("cmd")
        .current_dir(cwd)
        .args(["/C", cmd])
        .output();
    let duration_ms = u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);
    match out {
        Ok(output) => {
            let passed = output.status.success();
            let exit_code = output.status.code().unwrap_or(-1);
            GateRun {
                command: cmd.to_owned(),
                passed,
                exit_code,
                duration_ms,
                output: bounded_output(&output),
            }
        }
        Err(err) => GateRun {
            command: cmd.to_owned(),
            passed: false,
            exit_code: -1,
            duration_ms,
            output: format!("failed to spawn gate command: {err}"),
        },
    }
}

fn bounded_output(output: &Output) -> String {
    let mut combined = String::new();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    if !stdout.trim().is_empty() {
        combined.push_str(stdout.trim());
    }
    if !stderr.trim().is_empty() {
        if !combined.is_empty() {
            combined.push('\n');
        }
        combined.push_str(stderr.trim());
    }
    if combined.len() <= MAX_GATE_OUTPUT_BYTES {
        combined
    } else {
        let mut start = combined.len() - MAX_GATE_OUTPUT_BYTES;
        while !combined.is_char_boundary(start) {
            start += 1;
        }
        format!("…{}", &combined[start..])
    }
}

fn git_is_ancestor(cwd: &Path, ancestor: &str, descendant: &str) -> bool {
    new_command("git")
        .current_dir(cwd)
        .args(["merge-base", "--is-ancestor", ancestor, descendant])
        .status()
        .is_ok_and(|s| s.success())
}

fn run_git(cwd: &Path, args: &[&str]) -> Result<String, String> {
    let out = new_command("git")
        .current_dir(cwd)
        .args(args)
        .output()
        .map_err(|e| format!("failed to run git {args:?}: {e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_owned();
        let stdout = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        let msg = if !stderr.is_empty() { stderr } else { stdout };
        return Err(msg);
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}
