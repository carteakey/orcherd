//! Git worktree placement and `.orcherd.toml` bootstrap symlinks/copies.
//!
//! Creates child or top-level worktrees and links git-ignored dependencies
//! (`.env`, `.venv`, `node_modules`, media caches) from the workspace root.

use crate::error::{Error, Result as CliResult};
use orcherd_hc::new_command;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
    process::Stdio,
    thread,
    time::{Duration, Instant},
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorktreeSpec {
    Current,
    NewChild { name: Option<String> },
    NewTopLevel { name: Option<String> },
    Path(PathBuf),
}

impl WorktreeSpec {
    pub fn parse(raw: &str, default_name: Option<&str>) -> Result<Self, String> {
        let trimmed = raw.trim();
        match trimmed {
            "" | "current" | "active" => Ok(Self::Current),
            "new-child" => Ok(Self::NewChild {
                name: default_name.map(str::to_owned),
            }),
            "new-top-level" => Ok(Self::NewTopLevel {
                name: default_name.map(str::to_owned),
            }),
            other => {
                if let Some(rest) = other.strip_prefix("path:") {
                    if rest.trim().is_empty() {
                        return Err("worktree `path:` selector cannot be empty".to_owned());
                    }
                    Ok(Self::Path(PathBuf::from(rest.trim())))
                } else {
                    Err(format!(
                        "invalid `--worktree` value `{other}`; expected `current`, `new-child`, `new-top-level`, or `path:<dir>`"
                    ))
                }
            }
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct ProjectConfigFile {
    #[serde(default)]
    pub agents: BTreeMap<String, AgentConfigSection>,
    #[serde(default)]
    pub permissions: PermissionsConfigSection,
    #[serde(default)]
    pub seats: BTreeMap<String, SeatConfigSection>,
    #[serde(default)]
    pub team: TeamConfigSection,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct PermissionsConfigSection {
    /// Built-in preset: `"safe"` (repo-local read/build/test + `orcherd` allowed;
    /// network writes, installs, destructive git denied) or `"none"` (disabled).
    #[serde(default)]
    pub profile: Option<String>,
    #[serde(default)]
    pub allow: Vec<String>,
    #[serde(default)]
    pub deny: Vec<String>,
}

/// Declarative `[agents.<id>]` profile in `.orcherd.toml`.
///
/// - `argv`: replaces the built-in base binary and flags (`--model` and resume
///   flags are still appended on spawn).
/// - `process_globs`: optional ASCII case-insensitive glob patterns (`*`, `?`)
///   matching foreground process names, `argv[0]`, runtime scripts, or OSC 7501
///   `status.app` aliases (for example `process_globs = ["vibe", "vibe-*"]`).
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct AgentConfigSection {
    #[serde(default)]
    pub argv: Option<Vec<String>>,
    #[serde(default)]
    pub process_globs: Vec<String>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct SeatConfigSection {
    /// Override `[team].supervisor_keepalive_minutes` for this seat (`0` disables).
    #[serde(default)]
    pub keepalive_minutes: Option<u64>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct TeamConfigSection {
    /// Optional retention window for old bulletin posts (e.g. `"72h"`, `"14d"`), applied by `orcherd daemon` (#2).
    #[serde(default)]
    pub archive_bulletin_after: Option<String>,
    /// Optional retention window for finished tasks (e.g. `"24h"`, `"7d"`), applied by `orcherd daemon` (#2).
    #[serde(default)]
    pub archive_tasks_after: Option<String>,
    #[serde(default)]
    pub bootstrap_copies: Vec<String>,
    #[serde(default)]
    pub bootstrap_symlinks: Vec<String>,
    #[serde(default)]
    pub goal: Option<String>,
    /// Optional default verification gates for `orcherd land` when a task defines none (#5).
    #[serde(default)]
    pub land_gates: Vec<String>,
    /// Optional warm-seat turn ceiling (#20). Seats at or past this turn count are
    /// flagged in `orcherd status` and recycled fresh on the next idle `spawn --task`.
    #[serde(default)]
    pub max_warm_turns: Option<u64>,
    #[serde(default)]
    pub name: Option<String>,
    /// Optional interval (minutes) for supervisor prompt-cache keepalive pings while
    /// work is in flight (#15). `None` or `Some(0)` disables keepalive.
    #[serde(default)]
    pub supervisor_keepalive_minutes: Option<u64>,
    #[serde(default)]
    pub template: Option<String>,
}

impl ProjectConfigFile {
    /// Effective keepalive interval for `seat_name`, honoring per-seat overrides
    /// (`[seats.<name>].keepalive_minutes`) over `[team].supervisor_keepalive_minutes`.
    /// Returns `None` when disabled (`None` or `Some(0)`).
    pub fn keepalive_interval(&self, seat_name: &str) -> Option<Duration> {
        let minutes = self
            .seats
            .get(seat_name)
            .and_then(|s| s.keepalive_minutes)
            .or(self.team.supervisor_keepalive_minutes)?;
        (minutes > 0).then(|| Duration::from_secs(minutes.saturating_mul(60)))
    }

    /// Configured warm-seat turn ceiling (`[team].max_warm_turns`), or `None` when disabled (#20).
    pub fn max_warm_turns(&self) -> Option<u64> {
        self.team.max_warm_turns.filter(|&n| n > 0)
    }

    /// Resolves `[agents.<id>]` by exact key first, then canonical `AgentKind` name.
    pub fn agent_section(&self, agent: &str) -> Option<&AgentConfigSection> {
        self.agents.get(agent).or_else(|| {
            orcherd_hc::AgentKind::lookup(agent).and_then(|kind| self.agents.get(kind.name()))
        })
    }

    /// Builds declarative process-matching criteria for `expected` from `.orcherd.toml`.
    pub fn agent_match<'a>(&'a self, expected: &'a str) -> orcherd_hc::AgentMatch<'a> {
        let section = self.agent_section(expected);
        orcherd_hc::AgentMatch {
            expected,
            process_globs: section.map_or(&[], |s| s.process_globs.as_slice()),
            configured_bin: section
                .and_then(|s| s.argv.as_deref())
                .and_then(|argv| argv.first())
                .map(String::as_str)
                .filter(|bin| !bin.trim().is_empty()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PreparedWorktree {
    pub branch: Option<String>,
    pub copied: Vec<String>,
    pub created: bool,
    pub path: PathBuf,
    pub symlinked: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
}

/// Reads and validates `.orcherd.toml` from `workspace_root` when present.
///
/// Returns `Ok(None)` only when `.orcherd.toml` is genuinely absent (`NotFound`).
/// Any read failure (including permission errors, directories, or broken symlinks),
/// TOML syntax/type error, or invalid config value returns a typed config error.
pub fn load_project_config_if_present(workspace_root: &Path) -> CliResult<Option<ProjectConfigFile>> {
    let path = workspace_root.join(".orcherd.toml");
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(source) if source.kind() == io::ErrorKind::NotFound => {
            match fs::symlink_metadata(&path) {
                Ok(_) => return Err(Error::ConfigRead { path, source }),
                Err(meta_err) if meta_err.kind() == io::ErrorKind::NotFound => return Ok(None),
                Err(meta_err) => {
                    return Err(Error::ConfigRead {
                        path,
                        source: meta_err,
                    });
                }
            }
        }
        Err(source) => return Err(Error::ConfigRead { path, source }),
    };
    let cfg: ProjectConfigFile =
        toml::from_str(&text).map_err(|source| Error::ConfigParse {
            path: path.clone(),
            source,
        })?;
    for (agent, section) in &cfg.agents {
        if let Some(argv) = &section.argv
            && argv.first().is_none_or(|bin| bin.trim().is_empty())
        {
            return Err(Error::ConfigInvalid {
                path,
                detail: format!("`[agents.{agent}].argv` must start with a non-empty executable"),
            });
        }
        if section.process_globs.iter().any(|g| g.trim().is_empty()) {
            return Err(Error::ConfigInvalid {
                path,
                detail: format!(
                    "`[agents.{agent}].process_globs` entries must be non-empty strings"
                ),
            });
        }
    }
    Ok(Some(cfg))
}

/// Reads `.orcherd.toml` from `workspace_root` when present, returning defaults only if absent.
pub fn load_project_config(workspace_root: &Path) -> CliResult<ProjectConfigFile> {
    Ok(load_project_config_if_present(workspace_root)?.unwrap_or_default())
}

/// Walks up from `cwd` to the enclosing git root (inclusive) and loads the first `.orcherd.toml`.
pub fn load_project_config_up_to_git_root(cwd: &Path) -> CliResult<ProjectConfigFile> {
    for dir in cwd.ancestors() {
        if let Some(cfg) = load_project_config_if_present(dir)? {
            return Ok(cfg);
        }
        if dir.join(".git").exists() {
            break;
        }
    }
    Ok(ProjectConfigFile::default())
}

/// Resolves or creates the worktree for a seat and applies `bootstrap_symlinks` and `bootstrap_copies`.
pub fn prepare(
    workspace_root: &Path,
    spec: &WorktreeSpec,
    seat_name: &str,
    base_branch: Option<&str>,
    symlinks: &[String],
    copies: &[String],
) -> Result<PreparedWorktree, String> {
    match spec {
        WorktreeSpec::Current => Ok(PreparedWorktree {
            path: workspace_root.to_path_buf(),
            branch: None,
            created: false,
            symlinked: Vec::new(),
            copied: Vec::new(),
            warning: None,
        }),
        WorktreeSpec::Path(path) => {
            let resolved = if path.is_absolute() {
                path.clone()
            } else {
                workspace_root.join(path)
            };
            if !resolved.is_dir() {
                return Err(format!(
                    "worktree directory `{}` does not exist",
                    resolved.display()
                ));
            }
            Ok(PreparedWorktree {
                path: resolved,
                branch: None,
                created: false,
                symlinked: Vec::new(),
                copied: Vec::new(),
                warning: None,
            })
        }
        WorktreeSpec::NewChild { name } | WorktreeSpec::NewTopLevel { name } => {
            let slug = sanitize_slug(name.as_deref().unwrap_or(seat_name));
            let is_child = matches!(spec, WorktreeSpec::NewChild { .. });
            let target_dir = worktree_target_dir(workspace_root, &slug, is_child)?;
            let branch = format!("orcherd/{slug}");
            let (created, warning) = if target_dir.join(".git").exists() {
                (false, None)
            } else {
                let warning =
                    create_git_worktree(workspace_root, &target_dir, &branch, base_branch)?;
                (true, warning)
            };
            let symlinked = apply_bootstrap_symlinks(workspace_root, &target_dir, symlinks)?;
            let copied = apply_bootstrap_copies(workspace_root, &target_dir, copies)?;
            Ok(PreparedWorktree {
                path: target_dir,
                branch: Some(branch),
                created,
                symlinked,
                copied,
                warning,
            })
        }
    }
}

fn worktree_target_dir(workspace_root: &Path, slug: &str, is_child: bool) -> Result<PathBuf, String> {
    let parent = workspace_root
        .parent()
        .ok_or_else(|| format!("workspace root `{}` has no parent directory", workspace_root.display()))?;
    let repo_name = workspace_root
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("repo");
    if is_child {
        Ok(parent.join(format!("{repo_name}-wt")).join(slug))
    } else {
        Ok(parent.join(format!("{repo_name}-{slug}")))
    }
}

const FETCH_TIMEOUT: Duration = Duration::from_secs(5);

struct ResolvedBase {
    start_point: Option<String>,
    warning: Option<String>,
}

/// Resolves the starting commit for a fresh worktree without touching local branch refs.
///
/// When `base_branch` (or `HEAD` if omitted) tracks an upstream, fetches that upstream
/// with a short wall-clock bound (ignoring fetch failures) and prefers whichever is newer.
/// If local and upstream have diverged, keeps local and returns a warning for the receipt.
fn resolve_base_ref(workspace_root: &Path, base_branch: Option<&str>) -> ResolvedBase {
    let explicit = base_branch.map(str::trim).filter(|s| !s.is_empty());
    let local_ref = explicit.unwrap_or("HEAD");
    let fallback = || ResolvedBase {
        start_point: explicit.map(str::to_owned),
        warning: None,
    };

    let upstream_spec = format!("{local_ref}@{{upstream}}");
    let Some(upstream_full) = git_stdout(
        workspace_root,
        &["rev-parse", "--symbolic-full-name", &upstream_spec],
    ) else {
        return fallback();
    };
    let upstream_short = git_stdout(
        workspace_root,
        &["rev-parse", "--abbrev-ref", &upstream_spec],
    )
    .unwrap_or_else(|| upstream_full.clone());

    if let Some(local_branch) =
        git_stdout(workspace_root, &["rev-parse", "--abbrev-ref", local_ref])
            .filter(|b| b != "HEAD")
        && let Some(remote) = git_stdout(
            workspace_root,
            &["config", "--get", &format!("branch.{local_branch}.remote")],
        )
        && remote != "."
        && let Some(merge) = git_stdout(
            workspace_root,
            &["config", "--get", &format!("branch.{local_branch}.merge")],
        )
    {
        let remote_branch = merge.strip_prefix("refs/heads/").unwrap_or(&merge);
        fetch_upstream(workspace_root, &remote, remote_branch);
    }

    let range = format!("{local_ref}...{upstream_full}");
    let Some(counts) = git_stdout(
        workspace_root,
        &["rev-list", "--left-right", "--count", &range],
    ) else {
        return fallback();
    };
    let mut parts = counts.split_whitespace();
    let (Some(ahead), Some(behind)) = (
        parts.next().and_then(|s| s.parse::<u64>().ok()),
        parts.next().and_then(|s| s.parse::<u64>().ok()),
    ) else {
        return fallback();
    };

    if ahead == 0 && behind > 0 {
        let commit_spec = format!("{upstream_full}^{{commit}}");
        if let Some(oid) = git_stdout(workspace_root, &["rev-parse", "--verify", &commit_spec]) {
            return ResolvedBase {
                start_point: Some(oid),
                warning: None,
            };
        }
    } else if ahead > 0 && behind > 0 {
        let local_label = git_stdout(workspace_root, &["rev-parse", "--abbrev-ref", local_ref])
            .unwrap_or_else(|| local_ref.to_owned());
        return ResolvedBase {
            start_point: explicit.map(str::to_owned),
            warning: Some(format!(
                "warning: local `{local_label}` and `{upstream_short}` have diverged ({ahead} ahead, {behind} behind); based worktree on local `{local_label}`"
            )),
        };
    }

    fallback()
}

fn git_stdout(workspace_root: &Path, args: &[&str]) -> Option<String> {
    let output = new_command("git")
        .current_dir(workspace_root)
        .args(args)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8(output.stdout).ok()?;
    let trimmed = text.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

/// Best-effort bounded fetch of the tracked remote branch; failures and timeouts are non-fatal.
fn fetch_upstream(workspace_root: &Path, remote: &str, remote_branch: &str) {
    let mut cmd = new_command("git");
    cmd.current_dir(workspace_root)
        .env("GIT_TERMINAL_PROMPT", "0")
        .args(["fetch", "--quiet", "--no-tags", remote, remote_branch])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let Ok(mut child) = cmd.spawn() else {
        return;
    };
    let deadline = Instant::now() + FETCH_TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(_)) | Err(_) => return,
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return;
            }
            Ok(None) => thread::sleep(Duration::from_millis(25)),
        }
    }
}

fn create_git_worktree(
    workspace_root: &Path,
    target_dir: &Path,
    branch: &str,
    base_branch: Option<&str>,
) -> Result<Option<String>, String> {
    if let Some(parent) = target_dir.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create worktree parent `{}`: {e}", parent.display()))?;
    }
    let resolved = resolve_base_ref(workspace_root, base_branch);
    let mut cmd = new_command("git");
    cmd.current_dir(workspace_root)
        .args(["worktree", "add", "-B", branch])
        .arg(target_dir);
    if let Some(ref start) = resolved.start_point {
        cmd.arg(start);
    }
    let output = cmd
        .output()
        .map_err(|e| format!("failed to run `git worktree add`: {e}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!(
            "`git worktree add` failed ({}): {}",
            output.status,
            stderr.trim()
        ));
    }
    Ok(resolved.warning)
}

pub fn apply_bootstrap_symlinks(
    source_root: &Path,
    target_root: &Path,
    rel_paths: &[String],
) -> Result<Vec<String>, String> {
    let mut applied = Vec::new();
    for rel in rel_paths {
        let clean = validate_relative_path(rel)?;
        let src = source_root.join(&clean);
        if !src.exists() {
            continue;
        }
        let dst = target_root.join(&clean);
        if dst.exists() || dst.symlink_metadata().is_ok() {
            continue;
        }
        if let Some(parent) = dst.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("failed to create parent `{}`: {e}", parent.display()))?;
        }
        create_symlink(&src, &dst)
            .map_err(|e| format!("failed to symlink `{}` -> `{}`: {e}", dst.display(), src.display()))?;
        applied.push(rel.clone());
    }
    Ok(applied)
}

pub fn apply_bootstrap_copies(
    source_root: &Path,
    target_root: &Path,
    rel_paths: &[String],
) -> Result<Vec<String>, String> {
    let mut applied = Vec::new();
    for rel in rel_paths {
        let clean = validate_relative_path(rel)?;
        let src = source_root.join(&clean);
        if !src.exists() {
            continue;
        }
        let dst = target_root.join(&clean);
        if dst.exists() {
            continue;
        }
        copy_recursive(&src, &dst)
            .map_err(|e| format!("failed to copy `{}` -> `{}`: {e}", src.display(), dst.display()))?;
        applied.push(rel.clone());
    }
    Ok(applied)
}

fn validate_relative_path(rel: &str) -> Result<PathBuf, String> {
    let path = Path::new(rel.trim());
    if path.as_os_str().is_empty() || path.is_absolute() {
        return Err(format!("bootstrap path `{rel}` must be a non-empty relative path"));
    }
    for comp in path.components() {
        if matches!(
            comp,
            std::path::Component::ParentDir
                | std::path::Component::RootDir
                | std::path::Component::Prefix(_)
        ) {
            return Err(format!("bootstrap path `{rel}` cannot traverse outside root"));
        }
    }
    Ok(path.to_path_buf())
}

#[cfg(unix)]
fn create_symlink(src: &Path, dst: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(src, dst)
}

#[cfg(windows)]
fn create_symlink(src: &Path, dst: &Path) -> io::Result<()> {
    if src.is_dir() {
        std::os::windows::fs::symlink_dir(src, dst)
    } else {
        std::os::windows::fs::symlink_file(src, dst)
    }
}

fn copy_recursive(src: &Path, dst: &Path) -> io::Result<()> {
    if src.is_dir() {
        fs::create_dir_all(dst)?;
        for entry in fs::read_dir(src)? {
            let entry = entry?;
            copy_recursive(&entry.path(), &dst.join(entry.file_name()))?;
        }
        Ok(())
    } else {
        if let Some(parent) = dst.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::copy(src, dst).map(|_| ())
    }
}

fn sanitize_slug(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
            out.push(ch);
        } else if ch == ' ' || ch == '/' {
            out.push('-');
        }
    }
    let trimmed = out.trim_matches('-');
    if trimmed.is_empty() {
        "worker".to_owned()
    } else {
        trimmed.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn project_config_defaults_only_when_absent_and_fails_closed_when_invalid() {
        let tmp = TempDir::new().unwrap();

        // 1. Genuinely absent file returns `Ok(None)` and default config.
        assert!(load_project_config_if_present(tmp.path()).unwrap().is_none());
        assert!(load_project_config(tmp.path()).unwrap().team.land_gates.is_empty());

        // 2. TOML syntax error fails closed with `Error::ConfigParse`.
        fs::write(tmp.path().join(".orcherd.toml"), "[team]\nland_gates = [\n").unwrap();
        assert!(matches!(
            load_project_config(tmp.path()),
            Err(Error::ConfigParse { .. })
        ));

        // 3. Invalid field type fails closed with `Error::ConfigParse`.
        fs::write(tmp.path().join(".orcherd.toml"), "[team]\nland_gates = \"false\"\n").unwrap();
        assert!(matches!(
            load_project_config(tmp.path()),
            Err(Error::ConfigParse { .. })
        ));

        // 4. Empty agent argv fails closed with `Error::ConfigInvalid`.
        fs::write(tmp.path().join(".orcherd.toml"), "[agents.codex]\nargv = []\n").unwrap();
        assert!(matches!(
            load_project_config(tmp.path()),
            Err(Error::ConfigInvalid { .. })
        ));

        // 4b. Empty process_globs entry fails closed with `Error::ConfigInvalid`.
        fs::write(
            tmp.path().join(".orcherd.toml"),
            "[agents.vibe]\nprocess_globs = [\"vibe\", \"  \"]\n",
        )
        .unwrap();
        assert!(matches!(
            load_project_config(tmp.path()),
            Err(Error::ConfigInvalid { .. })
        ));

        // 4c. Valid process_globs (with or without argv) loads cleanly and populates agent_match.
        fs::write(
            tmp.path().join(".orcherd.toml"),
            "[agents.vibe]\nargv = [\"vibe\", \"--trust\"]\nprocess_globs = [\"vibe\", \"vibe-*\"]\n\n[agents.antigravity]\nprocess_globs = [\"agy*\"]\n",
        )
        .unwrap();
        let loaded = load_project_config(tmp.path()).unwrap();
        let vibe_match = loaded.agent_match("vibe");
        assert_eq!(vibe_match.expected, "vibe");
        assert_eq!(vibe_match.configured_bin, Some("vibe"));
        assert_eq!(vibe_match.process_globs, &["vibe", "vibe-*"]);
        let agy_match = loaded.agent_match("agy");
        assert_eq!(agy_match.process_globs, &["agy*"]);

        // 5. Directory named `.orcherd.toml` fails closed with `Error::ConfigRead`.
        let dir_case = TempDir::new().unwrap();
        fs::create_dir_all(dir_case.path().join(".orcherd.toml")).unwrap();
        assert!(matches!(
            load_project_config(dir_case.path()),
            Err(Error::ConfigRead { .. })
        ));

        // 6. Broken symlink and unreadable file fail closed with `Error::ConfigRead` on Unix.
        #[cfg(unix)]
        {
            use std::os::unix::fs::{PermissionsExt, symlink};

            let link_case = TempDir::new().unwrap();
            symlink(
                link_case.path().join("does-not-exist.toml"),
                link_case.path().join(".orcherd.toml"),
            )
            .unwrap();
            assert!(matches!(
                load_project_config(link_case.path()),
                Err(Error::ConfigRead { .. })
            ));

            let perm_case = TempDir::new().unwrap();
            let cfg_path = perm_case.path().join(".orcherd.toml");
            fs::write(&cfg_path, "[team]\nland_gates = [\"false\"]\n").unwrap();
            fs::set_permissions(&cfg_path, fs::Permissions::from_mode(0o000)).unwrap();
            let res = load_project_config(perm_case.path());
            // Restore permissions before TempDir cleanup.
            fs::set_permissions(&cfg_path, fs::Permissions::from_mode(0o644)).unwrap();
            // Root (euid 0) bypasses 0o000 read checks on Unix.
            if fs::read_to_string(&cfg_path).is_ok() {
                let is_root = new_command("id")
                    .arg("-u")
                    .output()
                    .ok()
                    .is_some_and(|o| String::from_utf8_lossy(&o.stdout).trim() == "0");
                if !is_root {
                    assert!(matches!(res, Err(Error::ConfigRead { .. })), "got {res:?}");
                }
            }
        }
    }
}
