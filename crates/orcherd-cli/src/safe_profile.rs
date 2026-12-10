//! Permission-prompt and auth-refresh preflight detection, screen excerpts for
//! escalations, and per-team safe command profiles rendered into harness allowlists (#6, #23).

use crate::worktree::PermissionsConfigSection;
use orcherd_hc::{
    Core, Error as HcError,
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

/// Classification of a startup or live-screen prompt/warning matched from terminal output.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScreenPatternKind {
    /// Harness sign-in/permission refresh warning (`failed_stage = "auth_refresh"`).
    AuthRefresh,
    /// Interactive permission or folder-trust prompt (`failed_stage = "preflight"`).
    Prompt,
}

/// Visible screen markers indicating auth-refresh warnings or startup folder-trust/permission
/// dialogs (#6, #23). Keep all screen block patterns in this single table.
const SCREEN_PATTERNS: &[(ScreenPatternKind, &str)] = &[
    (ScreenPatternKind::AuthRefresh, "sign-in update needed"),
    (ScreenPatternKind::AuthRefresh, "run /logout to sign in again"),
    (ScreenPatternKind::Prompt, "do you trust the contents"),
    (ScreenPatternKind::Prompt, "trust this folder"),
    (ScreenPatternKind::Prompt, "trust the authors"),
    (ScreenPatternKind::Prompt, "risk: high"),
    (ScreenPatternKind::Prompt, "allow once"),
    (ScreenPatternKind::Prompt, "allow this bash command"),
    (ScreenPatternKind::Prompt, "approve command"),
];

/// Outcome of inspecting a terminal's startup or warm-reuse screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartupBlock {
    pub kind: StartupBlockKind,
    pub marker: Option<&'static str>,
    pub excerpt: Option<String>,
    pub detail: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartupBlockKind {
    /// `agy` sign-in refresh warning (`failed_stage = "auth_refresh"`).
    AuthRefresh,
    /// Permission/trust prompt or `StatusState::Blocked` (`failed_stage = "preflight"`).
    Preflight,
}

/// Strips ANSI CSI (`ESC [ ...`) and OSC (`ESC ] ... BEL/ST`) escape sequences.
pub(crate) fn strip_ansi(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\x1b' {
            out.push(c);
            continue;
        }
        match chars.peek().copied() {
            Some('[') => {
                chars.next();
                for ch in chars.by_ref() {
                    if ('@'..='~').contains(&ch) {
                        break;
                    }
                }
            }
            Some(']') => {
                chars.next();
                while let Some(ch) = chars.next() {
                    if ch == '\x07' {
                        break;
                    }
                    if ch == '\x1b' && chars.peek() == Some(&'\\') {
                        chars.next();
                        break;
                    }
                }
            }
            _ => {}
        }
    }
    out
}

/// Reads a bounded screen slice via `terminal.read`, falling back to `read_preview`.
fn read_screen_or_preview(core: &Core, terminal: &str) -> Option<String> {
    match core.read_screen(terminal, PREVIEW_LINES) {
        Ok(screen) if !screen.text.trim().is_empty() => Some(screen.text),
        Err(HcError::Refused {
            kind: Some(ref k), ..
        }) if k == "not_found" => None,
        Err(HcError::Lost) => None,
        Ok(_) | Err(_) => core
            .read_preview(terminal, PREVIEW_LINES, PREVIEW_TIMEOUT)
            .ok(),
    }
}

/// Reads a bounded observe-only tail of `terminal`'s screen for escalations and preflight errors.
pub fn read_screen_excerpt(core: &Core, terminal: &str) -> Option<String> {
    let raw = read_screen_or_preview(core, terminal)?;
    extract_screen_excerpt(&raw)
}

/// Keeps the last `EXCERPT_MAX_LINES` non-empty lines of `raw`, stripped of ANSI sequences
/// and bounded to `EXCERPT_MAX_BYTES`.
pub fn extract_screen_excerpt(raw: &str) -> Option<String> {
    let clean = strip_ansi(raw);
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

/// Matches a screen slice against [`SCREEN_PATTERNS`], ignoring ANSI escapes and line wrapping.
pub fn match_screen_pattern(screen: &str) -> Option<(ScreenPatternKind, &'static str)> {
    let clean = strip_ansi(screen);
    let normalized = clean
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase();
    SCREEN_PATTERNS
        .iter()
        .find(|(_, marker)| normalized.contains(*marker))
        .copied()
}

/// Formats the actionable `next` / escalation message for an `auth_refresh` match (#23).
pub fn format_auth_refresh_next(
    seat_name: &str,
    terminal_addr: &str,
    marker: &str,
    excerpt: Option<&str>,
) -> String {
    let base = format!(
        "seat `{seat_name}` in terminal `{terminal_addr}` showed `{marker}`; run `/logout` and sign in once in that seat's terminal, then retry (do not spawn more seats around it)"
    );
    format_blocked_detail(&base, excerpt)
}

/// Returns `(stop_reason, detail)` when a daemon-captured screen excerpt shows an `AuthRefresh`
/// warning (#23), or `None` when the excerpt does not match `AuthRefresh`.
pub fn auth_refresh_escalation(
    seat_name: &str,
    terminal_addr: &str,
    excerpt: Option<&str>,
) -> Option<(&'static str, String)> {
    let screen = excerpt?;
    match match_screen_pattern(screen)? {
        (ScreenPatternKind::AuthRefresh, marker) => Some((
            "blocked",
            format_auth_refresh_next(seat_name, terminal_addr, marker, Some(screen)),
        )),
        (ScreenPatternKind::Prompt, _) => None,
    }
}

/// Checks whether a freshly launched terminal is stopped at an auth-refresh warning or
/// a permission/folder-trust prompt.
pub fn detect_startup_block_classified(
    status: Option<StatusState>,
    blocked_message: Option<&str>,
    screen_preview: Option<&str>,
) -> Option<StartupBlock> {
    let excerpt = screen_preview.and_then(extract_screen_excerpt);
    if let Some((ScreenPatternKind::AuthRefresh, marker)) =
        excerpt.as_deref().and_then(match_screen_pattern)
    {
        let detail = format_blocked_detail(
            &format!("detected sign-in refresh warning (`{marker}`)"),
            excerpt.as_deref(),
        );
        return Some(StartupBlock {
            kind: StartupBlockKind::AuthRefresh,
            marker: Some(marker),
            excerpt,
            detail,
        });
    }
    if status == Some(StatusState::Blocked) || blocked_message.is_some() {
        let base = blocked_message
            .map(str::trim)
            .filter(|m| !m.is_empty())
            .unwrap_or("harness reported `blocked` during startup preflight");
        let detail = format_blocked_detail(base, excerpt.as_deref());
        return Some(StartupBlock {
            kind: StartupBlockKind::Preflight,
            marker: None,
            excerpt,
            detail,
        });
    }
    if let Some((ScreenPatternKind::Prompt, marker)) =
        excerpt.as_deref().and_then(match_screen_pattern)
    {
        let detail = format_blocked_detail(
            &format!("detected startup permission/trust prompt (`{marker}`)"),
            excerpt.as_deref(),
        );
        return Some(StartupBlock {
            kind: StartupBlockKind::Preflight,
            marker: Some(marker),
            excerpt,
            detail,
        });
    }
    None
}

/// Checks whether a freshly launched terminal is stopped at a permission/trust prompt or
/// auth-refresh warning. Returns `Some(reason_with_excerpt)` when preflight fails, or `None` when clear.
pub fn detect_startup_block(
    status: Option<StatusState>,
    blocked_message: Option<&str>,
    screen_preview: Option<&str>,
) -> Option<String> {
    detect_startup_block_classified(status, blocked_message, screen_preview).map(|b| b.detail)
}

/// Checks whether a warm-reused terminal's captured screen excerpt shows an `AuthRefresh` warning (#23).
pub fn detect_warm_auth_refresh(screen_preview: Option<&str>) -> Option<StartupBlock> {
    let excerpt = screen_preview.and_then(extract_screen_excerpt)?;
    let (ScreenPatternKind::AuthRefresh, marker) = match_screen_pattern(&excerpt)? else {
        return None;
    };
    let detail = format_blocked_detail(
        &format!("detected sign-in refresh warning (`{marker}`)"),
        Some(excerpt.as_str()),
    );
    Some(StartupBlock {
        kind: StartupBlockKind::AuthRefresh,
        marker: Some(marker),
        excerpt: Some(excerpt),
        detail,
    })
}

/// Live preflight check run right after `agent::ready` on cold spawn.
pub fn check_spawn_preflight_classified(
    core: &Core,
    terminal_addr: &str,
    ready_blocked: Option<&str>,
) -> Option<StartupBlock> {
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
    let preview = read_screen_or_preview(core, terminal_addr);
    detect_startup_block_classified(status, ready_blocked, preview.as_deref())
}

/// Live check run on warm seat reuse before ringing the seat (#23).
pub fn check_warm_auth_refresh(core: &Core, terminal_addr: &str) -> Option<StartupBlock> {
    let preview = read_screen_or_preview(core, terminal_addr);
    detect_warm_auth_refresh(preview.as_deref())
}

/// Live preflight check run right after `agent::ready` on cold spawn.
pub fn check_spawn_preflight(
    core: &Core,
    terminal_addr: &str,
    ready_blocked: Option<&str>,
) -> Option<String> {
    check_spawn_preflight_classified(core, terminal_addr, ready_blocked).map(|b| b.detail)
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
        ResolvedProfile, StartupBlockKind, apply_safe_profile, auth_refresh_escalation,
        detect_startup_block, detect_startup_block_classified, detect_warm_auth_refresh,
        extract_screen_excerpt, format_auth_refresh_next, format_blocked_detail,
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
    fn detects_agy_signin_update_warning_plain_and_ansi_on_preflight_and_warm_reuse() {
        for sample in [ISSUE_23_PLAIN, ISSUE_23_ANSI] {
            // Cold spawn preflight catches it even when agy reports normal `idle` status.
            let cold = detect_startup_block_classified(Some(StatusState::Idle), None, Some(sample))
                .expect("cold preflight must catch Sign-in update needed");
            assert_eq!(cold.kind, StartupBlockKind::AuthRefresh);
            assert_eq!(cold.marker, Some("sign-in update needed"));
            let excerpt = cold.excerpt.as_deref().unwrap();
            assert!(!excerpt.contains('\x1b'), "excerpt must strip ANSI: {excerpt}");
            assert!(excerpt.contains("Sign-in update needed"), "{excerpt}");

            let next = format_auth_refresh_next("worker1", "t7", cold.marker.unwrap(), Some(excerpt));
            assert!(next.contains("/logout"), "{next}");
            assert!(next.contains("sign in once in that seat's terminal"), "{next}");
            assert!(next.contains("do not spawn more seats around it"), "{next}");
            assert!(next.contains("`t7`"), "{next}");

            // Warm reuse catches the same warning.
            let warm = detect_warm_auth_refresh(Some(sample))
                .expect("warm reuse must catch Sign-in update needed");
            assert_eq!(warm.kind, StartupBlockKind::AuthRefresh);
            assert_eq!(warm.marker, Some("sign-in update needed"));

            // Daemon excerpt escalation produces `blocked` with `/logout` guidance.
            let (stop_reason, detail) =
                auth_refresh_escalation("worker1", "t7", Some(excerpt))
                    .expect("daemon escalation must classify auth_refresh");
            assert_eq!(stop_reason, "blocked");
            assert!(detail.contains("/logout"), "{detail}");
            assert!(detail.contains("do not spawn more seats around it"), "{detail}");
        }

        // Fallback marker (`Run /logout to sign in again`) also matches if heading scrolled away.
        let logout_only = "\x1b[2mrequests may fail. Run /logout to sign in again.\x1b[0m\n> ";
        let block = detect_startup_block_classified(Some(StatusState::Done), None, Some(logout_only))
            .expect("must match secondary marker");
        assert_eq!(block.kind, StartupBlockKind::AuthRefresh);
        assert_eq!(block.marker, Some("run /logout to sign in again"));

        // Warm reuse ignores unrelated permission-prompt words in historical scrollback.
        let normal_warm = "Finished review: risk: high note resolved.\nReady > ";
        assert!(detect_warm_auth_refresh(Some(normal_warm)).is_none());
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
}
