//! Permission-prompt preflight detection, screen excerpts for `blocked` escalations,
//! and per-team safe command profiles rendered into harness allowlists (#6).

use crate::worktree::PermissionsConfigSection;
use orcherd_hc::{
    Core,
    wire::{StatusState, Terminal},
};
use serde_json::{Map, Value, json};
use std::{
    fs, io,
    path::{Path, PathBuf},
    time::Duration,
};

const PREVIEW_LINES: u32 = 24;
const EXCERPT_MAX_LINES: usize = 12;
const EXCERPT_MAX_BYTES: usize = 1024;
const PREVIEW_TIMEOUT: Duration = Duration::from_millis(500);

/// Built-in repo-local read/build/test commands allowed under `[permissions] profile = "safe"`.
const SAFE_ALLOW_PREFIXES: &[&str] = &[
    "orcherd",
    "git status",
    "git diff",
    "git log",
    "git show",
    "git rev-parse",
    "git branch",
    "git merge-base",
    "cargo test",
    "cargo check",
    "cargo clippy",
    "cargo fmt",
    "cargo build",
    "pytest",
    "npm test",
    "pnpm test",
    "go test",
    "make test",
];

/// Destructive / network-write / package-install prefixes kept blocked under `profile = "safe"`.
const SAFE_DENY_PREFIXES: &[&str] = &[
    "git push --force",
    "git reset --hard",
    "git clean -fd",
    "rm -rf /",
    "curl",
    "wget",
    "pip install",
    "npm install",
    "cargo install",
    "brew install",
    "sudo",
];

/// Visible prompt markers indicating a startup folder-trust or permission dialog.
const PROMPT_MARKERS: &[&str] = &[
    "do you trust the contents",
    "trust this folder",
    "trust the authors",
    "risk: high",
    "allow once",
    "allow this bash command",
    "approve command",
];

/// Advisory sign-in refresh warnings shown by `agy` (#23). By themselves these warn and
/// continue; paired with readiness failure, `blocked`, or an auth error they fail `auth_refresh`.
const AUTH_REFRESH_MARKERS: &[&str] = &[
    "sign-in update needed",
    "run /logout to sign in again",
];

/// Screen error markers corroborating that requests are actually failing due to auth/permissions.
/// Require HTTP/status context around 401/403 so normal output like `403 lines` or `1,401 tokens`
/// does not trigger a false positive (#23).
const AUTH_ERROR_MARKERS: &[&str] = &[
    "http 401",
    "http 403",
    "http status 401",
    "http status 403",
    "401 unauthorized",
    "403 forbidden",
    "status 401",
    "status 403",
    "status: 401",
    "status: 403",
    "status:401",
    "status:403",
    "status=401",
    "status=403",
    "status code 401",
    "status code 403",
    "status code: 401",
    "status code: 403",
    "status code:401",
    "status code:403",
    "status code=401",
    "status code=403",
    "invalid_grant",
    "permission_denied",
    "unauthenticated",
    "authentication failed",
];

/// Outcome of startup or warm-reuse screen preflight.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartupPreflight {
    Clear,
    /// Advisory warning only (`Sign-in update needed` with no failure); spawn warns and continues.
    Warn(String),
    /// Confirmed startup failure (`preflight` or corroborated `auth_refresh`).
    Block {
        stage: &'static str,
        detail: String,
    },
}

fn normalize_for_match(raw: &str) -> String {
    crate::model_check::strip_ansi(raw)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase()
}

fn is_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn contains_bounded(haystack: &str, needle: &str) -> bool {
    let hb = haystack.as_bytes();
    let nb = needle.as_bytes();
    if nb.is_empty() || hb.len() < nb.len() {
        return false;
    }
    let mut start = 0;
    while let Some(rel) = haystack[start..].find(needle) {
        let idx = start + rel;
        let end = idx + nb.len();
        let left_ok = idx == 0 || !is_word_byte(hb[idx - 1]);
        let right_ok = end == hb.len() || !is_word_byte(hb[end]);
        if left_ok && right_ok {
            return true;
        }
        start = idx + 1;
    }
    false
}

/// Matches `Sign-in update needed` / `Run /logout to sign in again` in a screen excerpt (#23).
pub fn match_auth_refresh_warning(screen: &str) -> Option<&'static str> {
    let norm = normalize_for_match(screen);
    AUTH_REFRESH_MARKERS.iter().find(|m| norm.contains(**m)).copied()
}

/// Matches corroborating auth/permission request-failure text (`HTTP 401`, `403 Forbidden`, etc.).
pub fn match_auth_error(screen: &str) -> Option<&'static str> {
    let norm = normalize_for_match(screen);
    AUTH_ERROR_MARKERS
        .iter()
        .find(|m| contains_bounded(&norm, m))
        .copied()
}

/// Formats the actionable `next` / escalation message for a corroborated `auth_refresh` block.
pub fn format_auth_refresh_next(
    seat_name: &str,
    terminal_addr: &str,
    marker: &str,
    excerpt: Option<&str>,
) -> String {
    let base = format!(
        "seat `{seat_name}` in terminal `{terminal_addr}` failed with `{marker}`; run `/logout` and sign in once in that seat's terminal (do not spawn more seats around it)"
    );
    format_blocked_detail(&base, excerpt)
}

/// Formats an advisory note when a screen excerpt shows the `agy` sign-in warning without failure.
pub fn auth_refresh_note(terminal_addr: &str, excerpt: Option<&str>) -> Option<String> {
    let marker = excerpt.and_then(match_auth_refresh_warning)?;
    Some(format!(
        "Warning: `{terminal_addr}` showed `{marker}`; if requests fail, run `/logout` and sign in once in that seat's terminal (do not spawn more seats around it)"
    ))
}

/// Reads a bounded observe-only tail of `terminal`'s screen for escalations and preflight errors.
pub fn read_screen_excerpt(core: &Core, terminal: &str) -> Option<String> {
    let raw = core
        .read_preview(terminal, PREVIEW_LINES, PREVIEW_TIMEOUT)
        .ok()?;
    extract_screen_excerpt(&raw)
}

/// Keeps the last `EXCERPT_MAX_LINES` non-empty lines of `raw`, stripped of ANSI escapes
/// and bounded to `EXCERPT_MAX_BYTES`.
pub fn extract_screen_excerpt(raw: &str) -> Option<String> {
    let clean = crate::model_check::strip_ansi(raw);
    let lines: Vec<&str> = clean
        .lines()
        .map(str::trim_end)
        .filter(|l| !l.trim().is_empty())
        .collect();
    if lines.is_empty() {
        return None;
    }
    let start = lines.len().saturating_sub(EXCERPT_MAX_LINES);
    let joined = lines[start..].join("\n");
    if joined.len() <= EXCERPT_MAX_BYTES {
        Some(joined)
    } else {
        let mut cut = joined.len() - EXCERPT_MAX_BYTES;
        while !joined.is_char_boundary(cut) {
            cut += 1;
        }
        Some(format!("…{}", &joined[cut..]))
    }
}

/// Appends a bounded screen excerpt to a `blocked` escalation detail when available.
pub fn format_blocked_detail(base: &str, excerpt: Option<&str>) -> String {
    match excerpt.map(str::trim).filter(|s| !s.is_empty()) {
        Some(screen) => format!("{base}\n\nLast screen lines:\n{screen}"),
        None => base.to_owned(),
    }
}

/// Checks whether a freshly launched terminal is stopped at a permission or folder-trust prompt.
/// Returns `Some(reason_with_excerpt)` when preflight fails, or `None` when clear.
pub fn detect_startup_block(
    status: Option<StatusState>,
    blocked_message: Option<&str>,
    screen_preview: Option<&str>,
) -> Option<String> {
    let excerpt = screen_preview.and_then(extract_screen_excerpt);
    if status == Some(StatusState::Blocked) || blocked_message.is_some() {
        let base = blocked_message
            .map(str::trim)
            .filter(|m| !m.is_empty())
            .unwrap_or("harness reported `blocked` during startup preflight");
        return Some(format_blocked_detail(base, excerpt.as_deref()));
    }
    if let Some(ref screen) = excerpt {
        let lower = screen.to_ascii_lowercase();
        if let Some(marker) = PROMPT_MARKERS.iter().find(|m| lower.contains(**m)) {
            return Some(format_blocked_detail(
                &format!("detected startup permission/trust prompt (`{marker}`)"),
                Some(screen.as_str()),
            ));
        }
    }
    None
}

/// Evaluates cold-spawn preflight: treats `Sign-in update needed` as advisory (`Warn`) when the
/// seat became ready with no error, and fails `auth_refresh` when corroborated by readiness
/// failure, `blocked`/`error` status, or a `401`/`403` auth error on screen (#23).
pub fn evaluate_startup_preflight(
    seat_name: &str,
    terminal_addr: &str,
    ready_failed: bool,
    status: Option<StatusState>,
    blocked_message: Option<&str>,
    screen_preview: Option<&str>,
) -> StartupPreflight {
    let excerpt = screen_preview.and_then(extract_screen_excerpt);
    if let Some(marker) = excerpt.as_deref().and_then(match_auth_refresh_warning) {
        let corroborated = ready_failed
            || matches!(status, Some(StatusState::Blocked | StatusState::Error))
            || blocked_message.is_some()
            || excerpt.as_deref().and_then(match_auth_error).is_some();
        if corroborated {
            return StartupPreflight::Block {
                stage: "auth_refresh",
                detail: format_auth_refresh_next(
                    seat_name,
                    terminal_addr,
                    marker,
                    excerpt.as_deref(),
                ),
            };
        }
        if let Some(block) = detect_startup_block(status, blocked_message, screen_preview) {
            return StartupPreflight::Block {
                stage: "preflight",
                detail: format!(
                    "seat `{seat_name}` stopped at a startup/permission prompt in `{terminal_addr}`: {block}"
                ),
            };
        }
        return StartupPreflight::Warn(
            auth_refresh_note(terminal_addr, excerpt.as_deref()).unwrap_or_default(),
        );
    }
    match detect_startup_block(status, blocked_message, screen_preview) {
        Some(detail) => StartupPreflight::Block {
            stage: "preflight",
            detail: format!(
                "seat `{seat_name}` stopped at a startup/permission prompt in `{terminal_addr}`: {detail}"
            ),
        },
        None => StartupPreflight::Clear,
    }
}

/// Evaluates warm-reuse preflight: warns and continues if `Sign-in update needed` appears on an
/// idle/usable terminal, or fails `auth_refresh` when corroborated by `blocked`/`error` status or
/// an auth error (`401`/`403`) on screen (#23).
pub fn evaluate_warm_preflight(
    seat_name: &str,
    terminal_addr: &str,
    status: Option<StatusState>,
    screen_preview: Option<&str>,
) -> StartupPreflight {
    let excerpt = screen_preview.and_then(extract_screen_excerpt);
    let Some(marker) = excerpt.as_deref().and_then(match_auth_refresh_warning) else {
        return StartupPreflight::Clear;
    };
    let corroborated = matches!(status, Some(StatusState::Blocked | StatusState::Error))
        || excerpt.as_deref().and_then(match_auth_error).is_some();
    if corroborated {
        StartupPreflight::Block {
            stage: "auth_refresh",
            detail: format_auth_refresh_next(
                seat_name,
                terminal_addr,
                marker,
                excerpt.as_deref(),
            ),
        }
    } else {
        StartupPreflight::Warn(
            auth_refresh_note(terminal_addr, excerpt.as_deref()).unwrap_or_default(),
        )
    }
}

fn terminal_status_and_preview(
    core: &Core,
    terminal_addr: &str,
) -> (Option<StatusState>, Option<String>) {
    let status = core
        .list(false)
        .ok()
        .and_then(|l| {
            l.terminals
                .into_iter()
                .find(|t: &Terminal| t.address == terminal_addr)
        })
        .and_then(|t| t.status)
        .map(|s| s.state);
    let preview = core
        .read_preview(terminal_addr, PREVIEW_LINES, PREVIEW_TIMEOUT)
        .ok();
    (status, preview)
}

/// Live preflight check run right after `agent::ready` on cold spawn.
pub fn check_spawn_preflight_outcome(
    core: &Core,
    seat_name: &str,
    terminal_addr: &str,
    ready_failed: bool,
    ready_blocked: Option<&str>,
) -> StartupPreflight {
    let (status, preview) = terminal_status_and_preview(core, terminal_addr);
    evaluate_startup_preflight(
        seat_name,
        terminal_addr,
        ready_failed,
        status,
        ready_blocked,
        preview.as_deref(),
    )
}

/// Live preflight check run on warm seat reuse before ringing the seat (#23).
pub fn check_warm_preflight_outcome(
    core: &Core,
    seat_name: &str,
    terminal_addr: &str,
) -> StartupPreflight {
    let (status, preview) = terminal_status_and_preview(core, terminal_addr);
    evaluate_warm_preflight(seat_name, terminal_addr, status, preview.as_deref())
}

/// Live preflight check run right after `agent::ready` on cold spawn.
pub fn check_spawn_preflight(
    core: &Core,
    terminal_addr: &str,
    ready_blocked: Option<&str>,
) -> Option<String> {
    let (status, preview) = terminal_status_and_preview(core, terminal_addr);
    detect_startup_block(status, ready_blocked, preview.as_deref())
}

/// Resolved command allow/deny lists for a team's permission profile.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ResolvedProfile {
    pub allow: Vec<String>,
    pub deny: Vec<String>,
}

impl ResolvedProfile {
    pub fn from_config(cfg: &PermissionsConfigSection, task_gates: &[String]) -> Option<Self> {
        let preset = cfg
            .profile
            .as_deref()
            .map(str::trim)
            .unwrap_or("")
            .to_ascii_lowercase();
        let enabled = preset == "safe" || !cfg.allow.is_empty() || !cfg.deny.is_empty();
        if !enabled || preset == "none" || preset == "off" {
            return None;
        }
        let mut allow = Vec::new();
        let mut deny = Vec::new();
        if preset == "safe" {
            for p in SAFE_ALLOW_PREFIXES {
                push_unique(&mut allow, p);
            }
            for p in SAFE_DENY_PREFIXES {
                push_unique(&mut deny, p);
            }
        }
        for extra in &cfg.allow {
            push_unique(&mut allow, extra);
        }
        for gate in task_gates {
            if let Some(prefix) = gate_command_prefix(gate) {
                push_unique(&mut allow, &prefix);
            }
        }
        for blocked in &cfg.deny {
            push_unique(&mut deny, blocked);
        }
        Some(Self { allow, deny })
    }
}

/// Renders the team's safe command profile into the harness's worktree-local allowlist file.
/// Returns `Ok(Some(path))` when a settings file was updated, or `Ok(None)` when skipped
/// (remote seat, profile disabled, or unsupported harness).
pub fn apply_safe_profile(
    agent: &str,
    worktree_path: &Path,
    cfg: &PermissionsConfigSection,
    task_gates: &[String],
    remote_machine: Option<&str>,
) -> Result<Option<PathBuf>, String> {
    if remote_machine.is_some() {
        return Ok(None);
    }
    let Some(profile) = ResolvedProfile::from_config(cfg, task_gates) else {
        return Ok(None);
    };
    let kind = agent.trim().to_ascii_lowercase();
    let (settings_path, bash_wrapped) = match kind.as_str() {
        "claude" => (worktree_path.join(".claude").join("settings.local.json"), true),
        "zcode" => (worktree_path.join(".zcode").join("settings.local.json"), true),
        "antigravity" | "agy" => (worktree_path.join(".gemini").join("settings.local.json"), false),
        _ => return Ok(None),
    };
    merge_settings_file(&settings_path, &profile, bash_wrapped)
        .map_err(|e| format!("failed to write safe profile `{}`: {e}", settings_path.display()))?;
    Ok(Some(settings_path))
}

fn merge_settings_file(
    path: &Path,
    profile: &ResolvedProfile,
    bash_wrapped: bool,
) -> io::Result<()> {
    let mut root: Map<String, Value> = if path.is_file() {
        let raw = fs::read_to_string(path)?;
        serde_json::from_str::<Value>(&raw)
            .ok()
            .and_then(|v| v.as_object().cloned())
            .unwrap_or_default()
    } else {
        Map::new()
    };

    let format_rule = |prefix: &str| {
        if bash_wrapped {
            format!("Bash({prefix}:*)")
        } else {
            prefix.to_owned()
        }
    };

    if bash_wrapped {
        let perms = root
            .entry("permissions".to_owned())
            .or_insert_with(|| json!({}));
        if !perms.is_object() {
            *perms = json!({});
        }
        if let Some(obj) = perms.as_object_mut() {
            merge_string_array(obj, "allow", profile.allow.iter().map(|s| format_rule(s)));
            merge_string_array(obj, "deny", profile.deny.iter().map(|s| format_rule(s)));
        }
    } else {
        let tools = root
            .entry("tools".to_owned())
            .or_insert_with(|| json!({}));
        if !tools.is_object() {
            *tools = json!({});
        }
        if let Some(obj) = tools.as_object_mut() {
            merge_string_array(obj, "allowed", profile.allow.iter().map(|s| format_rule(s)));
            merge_string_array(obj, "denied", profile.deny.iter().map(|s| format_rule(s)));
        }
    }

    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("json.orcherd-tmp");
    let body = serde_json::to_string_pretty(&Value::Object(root))
        .map_err(io::Error::other)?;
    fs::write(&tmp, format!("{body}\n"))?;
    fs::rename(&tmp, path)?;
    Ok(())
}

fn merge_string_array(
    obj: &mut Map<String, Value>,
    key: &str,
    additions: impl Iterator<Item = String>,
) {
    let entry = obj.entry(key.to_owned()).or_insert_with(|| json!([]));
    if !entry.is_array() {
        *entry = json!([]);
    }
    if let Some(arr) = entry.as_array_mut() {
        for item in additions {
            if !arr.iter().any(|v| v.as_str() == Some(item.as_str())) {
                arr.push(Value::String(item));
            }
        }
    }
}

fn gate_command_prefix(cmd: &str) -> Option<String> {
    let mut parts = cmd.split_whitespace();
    let first = parts.next()?;
    let second = parts.next();
    match (first, second) {
        (bin, Some(sub)) if !sub.starts_with('-') => Some(format!("{bin} {sub}")),
        (bin, _) => Some(bin.to_owned()),
    }
}

fn push_unique(list: &mut Vec<String>, raw: &str) {
    let trimmed = raw.trim();
    if !trimmed.is_empty() && !list.iter().any(|existing| existing == trimmed) {
        list.push(trimmed.to_owned());
    }
}

#[cfg(test)]
mod tests {
    use super::{
        ResolvedProfile, StartupPreflight, apply_safe_profile, auth_refresh_note,
        detect_startup_block, evaluate_startup_preflight, evaluate_warm_preflight,
        extract_screen_excerpt, format_blocked_detail,
    };
    use crate::worktree::PermissionsConfigSection;
    use orcherd_hc::wire::StatusState;
    use serde_json::{Value, json};
    use std::fs;
    use tempfile::TempDir;

    const ISSUE_23_PLAIN: &str = "\
  ⚠ Sign-in update needed
    ⎿  Your sign-in is missing permissions that are now required, so some
requests may fail. Run /logout to sign in again.";

    const ISSUE_23_ANSI: &str = "\
\x1b[33m⚠\x1b[39m \x1b[1;33mSign-in\x1b[0m \x1b[1mupdate needed\x1b[22m
  \x1b[2m⎿  Your sign-in is missing permissions that are now required, so some\x1b[22m
\x1b[2mrequests may fail.\x1b[22m \x1b[36mRun /logout\x1b[0m \x1b[2mto sign in again.\x1b[22m";

    #[test]
    fn detects_blocked_status_and_folder_trust_prompts_with_excerpt() {
        // Clean idle startup passes preflight.
        assert!(detect_startup_block(Some(StatusState::Idle), None, Some("Ready > ")).is_none());

        // `agy` folder-trust dialog fails preflight even if status wasn't `blocked`.
        let screen = "Workspace: /tmp/repo-wt/w1\nDo you trust the contents of this project?\n[Y] Yes  [N] No\n";
        let detected = detect_startup_block(Some(StatusState::Idle), None, Some(screen)).unwrap();
        assert!(detected.contains("do you trust the contents"), "{detected}");
        assert!(detected.contains("Last screen lines:"), "{detected}");
        assert!(detected.contains("[Y] Yes  [N] No"), "{detected}");

        // Explicit `blocked` status includes the blocked message and last lines.
        let blocked = detect_startup_block(
            Some(StatusState::Blocked),
            Some("Risk: high / Allow once"),
            Some("Command: orcherd status\nRisk: high / Allow once"),
        )
        .unwrap();
        assert!(blocked.contains("orcherd status"), "{blocked}");
        assert!(
            format_blocked_detail(
                "blocked",
                extract_screen_excerpt("line1\n\nline2").as_deref()
            )
            .contains("line2")
        );
    }

    #[test]
    fn renders_safe_profile_into_claude_zcode_and_agy_settings_preserving_existing_keys() {
        let tmp = TempDir::new().unwrap();
        let cfg = PermissionsConfigSection {
            profile: Some("safe".to_owned()),
            allow: vec!["uv run".to_owned()],
            deny: vec!["terraform destroy".to_owned()],
        };
        let gates = vec!["cargo nextest run --workspace".to_owned()];

        // Pre-seed Claude local settings with an unrelated key to ensure preservation.
        let claude_dir = tmp.path().join(".claude");
        fs::create_dir_all(&claude_dir).unwrap();
        fs::write(
            claude_dir.join("settings.local.json"),
            serde_json::to_string_pretty(&json!({
                "model": "claude-opus-4",
                "permissions": { "allow": ["Bash(orcherd:*)"] }
            }))
            .unwrap(),
        )
        .unwrap();

        let claude_path = apply_safe_profile("claude", tmp.path(), &cfg, &gates, None)
            .unwrap()
            .unwrap();
        let parsed: Value = serde_json::from_str(&fs::read_to_string(&claude_path).unwrap()).unwrap();
        assert_eq!(parsed["model"], "claude-opus-4");
        let allow = parsed["permissions"]["allow"].as_array().unwrap();
        let orcherd_count = allow.iter().filter(|v| v.as_str() == Some("Bash(orcherd:*)")).count();
        assert_eq!(orcherd_count, 1, "must deduplicate existing allow rules");
        assert!(allow.iter().any(|v| v.as_str() == Some("Bash(uv run:*)")));
        assert!(allow.iter().any(|v| v.as_str() == Some("Bash(cargo nextest:*)")));
        let deny = parsed["permissions"]["deny"].as_array().unwrap();
        assert!(deny.iter().any(|v| v.as_str() == Some("Bash(git push --force:*)")));
        assert!(deny.iter().any(|v| v.as_str() == Some("Bash(terraform destroy:*)")));

        // ZCode and Antigravity render into their own harness paths.
        let zcode_path = apply_safe_profile("zcode", tmp.path(), &cfg, &[], None)
            .unwrap()
            .unwrap();
        assert!(zcode_path.ends_with(".zcode/settings.local.json"));

        let agy_path = apply_safe_profile("antigravity", tmp.path(), &cfg, &[], None)
            .unwrap()
            .unwrap();
        let agy_json: Value = serde_json::from_str(&fs::read_to_string(&agy_path).unwrap()).unwrap();
        assert!(agy_json["tools"]["allowed"].as_array().unwrap().iter().any(|v| v == "orcherd"));

        // Remote seats and disabled profiles leave worktree untouched.
        assert!(apply_safe_profile("claude", tmp.path(), &cfg, &[], Some("m1")).unwrap().is_none());
        assert!(ResolvedProfile::from_config(&PermissionsConfigSection::default(), &[]).is_none());
    }

    #[test]
    fn signin_warning_is_advisory_when_ready_and_fails_auth_refresh_when_corroborated() {
        for sample in [ISSUE_23_PLAIN, ISSUE_23_ANSI] {
            // 1. Warning present + seat becomes ready and works = spawn warns and succeeds.
            let cold_warn = evaluate_startup_preflight(
                "worker1",
                "t7",
                false,
                Some(StatusState::Idle),
                None,
                Some(sample),
            );
            assert!(
                matches!(cold_warn, StartupPreflight::Warn(ref msg) if msg.contains("/logout") && msg.contains("do not spawn more seats around it")),
                "unexpected cold outcome: {cold_warn:?}"
            );

            // Warm reuse with warning on an idle usable seat also warns and succeeds.
            let warm_warn =
                evaluate_warm_preflight("worker1", "t7", Some(StatusState::Done), Some(sample));
            assert!(
                matches!(warm_warn, StartupPreflight::Warn(ref msg) if msg.contains("/logout")),
                "unexpected warm outcome: {warm_warn:?}"
            );

            // 2. Warning present + readiness failure -> fails with `auth_refresh`.
            let ready_fail = evaluate_startup_preflight(
                "worker1",
                "t7",
                true,
                Some(StatusState::Error),
                None,
                Some(sample),
            );
            match ready_fail {
                StartupPreflight::Block { stage, detail } => {
                    assert_eq!(stage, "auth_refresh");
                    assert!(detail.contains("/logout"), "{detail}");
                    assert!(detail.contains("sign in once in that seat's terminal"), "{detail}");
                    assert!(detail.contains("do not spawn more seats around it"), "{detail}");
                    assert!(!detail.contains('\x1b'), "{detail}");
                }
                other => panic!("expected auth_refresh block, got {other:?}"),
            }

            // 3. Warning present + 401/403 request error on screen -> fails `auth_refresh` on both cold and warm.
            let with_401 = format!("{sample}\nError: HTTP 401 Unauthorized");
            let cold_err = evaluate_startup_preflight(
                "worker1",
                "t7",
                false,
                Some(StatusState::Idle),
                None,
                Some(&with_401),
            );
            assert!(
                matches!(cold_err, StartupPreflight::Block { stage: "auth_refresh", .. }),
                "expected auth_refresh block on 401: {cold_err:?}"
            );
            let warm_err =
                evaluate_warm_preflight("worker1", "t7", Some(StatusState::Idle), Some(&with_401));
            assert!(
                matches!(warm_err, StartupPreflight::Block { stage: "auth_refresh", .. }),
                "expected warm auth_refresh block on 401: {warm_err:?}"
            );
            // 4. Warning + incidental numbers/words like `403 lines`, `1,401 tokens`, `port 4031`,
            // or `forbidden` in code text must NOT false-positive as `auth_refresh`.
            let benign_output = format!(
                "{sample}\n403 lines changed, 1,401 tokens used on port 4031 (commit a401f: forbidden path)"
            );
            let cold_benign = evaluate_startup_preflight(
                "worker1",
                "t7",
                false,
                Some(StatusState::Idle),
                None,
                Some(&benign_output),
            );
            assert!(
                matches!(cold_benign, StartupPreflight::Warn(_)),
                "benign numbers/words must stay Warn: {cold_benign:?}"
            );
            let warm_benign = evaluate_warm_preflight(
                "worker1",
                "t7",
                Some(StatusState::Idle),
                Some(&benign_output),
            );
            assert!(
                matches!(warm_benign, StartupPreflight::Warn(_)),
                "benign numbers/words on warm reuse must stay Warn: {warm_benign:?}"
            );
        }

        // Secondary marker alone (`Run /logout to sign in again`) matches without heading.
        let logout_only = "\x1b[2mrequests may fail. Run /logout to sign in again.\x1b[0m";
        assert!(auth_refresh_note("t7", Some(logout_only)).is_some());
        assert!(auth_refresh_note("t7", Some("Ready > ")).is_none());
    }
}
