//! Which agent runs in a herdr-core terminal: first the name the program
//! reports for itself (OSC 7501's `app`), then the process in front, looking
//! past a runtime such as `node` to the script it runs.

use crate::wire::{Foreground, StatusState, Terminal, TerminalState};

/// Agents `orcherd` manages on `herdr-core` seats.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentKind {
    Claude,
    Zcode,
    Codex,
    Opencode,
    Antigravity,
    Other(String),
}

/// Runtimes that run an agent's script rather than being one.
const RUNTIMES: &[&str] = &["bun", "deno", "node", "nodejs"];
/// Runtime options whose value is the next argument, not the script.
const VALUED: &[&str] = &[
    "-r",
    "--require",
    "--import",
    "--loader",
    "--experimental-loader",
    "--env-file",
    "--title",
    "--inspect-port",
    "--conditions",
    "-C",
    "--preload",
    "--config",
];
/// Options after which the runtime runs code from the command line, so no
/// script follows.
const INLINE: &[&str] = &["-e", "--eval", "-p", "--print"];

/// Interactive/fallback shell executable basenames (lowercased, stripped of leading `-`
/// and `.exe`/`.cmd`). When a terminal's root process is one of these shells and does not
/// match the expected agent, a lingering OSC 7501 `status.app` means the agent exited.
const SHELLS: &[&str] = &[
    "ash",
    "bash",
    "cmd",
    "csh",
    "dash",
    "elvish",
    "fish",
    "ksh",
    "login",
    "mksh",
    "nu",
    "nushell",
    "powershell",
    "pwsh",
    "sh",
    "tcsh",
    "xonsh",
    "zsh",
];

/// Declarative criteria for checking whether a `herdr-core` terminal still runs
/// an expected agent, combining structured OSC 7501 `status.app` identity with
/// optional `[agents.<id>].process_globs` and configured executable matching.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AgentMatch<'a> {
    /// Expected agent identifier (e.g. `"vibe"`, `"antigravity"`, `"claude"`).
    pub expected: &'a str,
    /// Optional glob patterns (`*` and `?`, ASCII case-insensitive) matched
    /// against normalized process names, `argv[0]`, runtime scripts, and
    /// `status.app` aliases.
    pub process_globs: &'a [String],
    /// Optional configured executable from `[agents.<id>].argv[0]`.
    pub configured_bin: Option<&'a str>,
}

impl<'a> AgentMatch<'a> {
    /// Builds default matching criteria for `expected` without extra globs.
    pub const fn new(expected: &'a str) -> Self {
        Self {
            expected,
            process_globs: &[],
            configured_bin: None,
        }
    }
}

/// The longest agent name a program may report for itself, as shown.
const MAX_NAME: usize = 32;

impl AgentKind {
    /// The canonical agent name used in seat records and CLI flags.
    pub fn name(&self) -> &str {
        match self {
            Self::Claude => "claude",
            Self::Zcode => "zcode",
            Self::Codex => "codex",
            Self::Opencode => "opencode",
            Self::Antigravity => "antigravity",
            Self::Other(name) => name.as_str(),
        }
    }

    /// The executable binary for this agent.
    pub fn binary(&self) -> &str {
        match self {
            Self::Antigravity => "agy",
            other => other.name(),
        }
    }

    /// Whether this kind matches `expected` (e.g. both `"agy"` and
    /// `"antigravity"` match [`Self::Antigravity`]).
    pub fn matches(&self, expected: &str) -> bool {
        if self.name().eq_ignore_ascii_case(expected.trim()) {
            return true;
        }
        Self::lookup(expected).as_ref() == Some(self)
    }

    /// The agent behind `name`: a reported app such as `claude-code`, or a
    /// program such as `/usr/local/bin/zcode` or `codex.exe`.
    pub fn lookup(name: &str) -> Option<Self> {
        let normalized = base(name).to_ascii_lowercase();
        Some(match normalized.as_str() {
            "claude" | "claude-code" => Self::Claude,
            "zcode" | "z-code" => Self::Zcode,
            "codex" => Self::Codex,
            "opencode" | "opencode2" | "open-code" => Self::Opencode,
            "agy" | "antigravity" | "antigravity-cli" | "antigravity_cli" => Self::Antigravity,
            "muse" | "muse-code" | "muse_code" => Self::Other("muse".to_owned()),
            s if s.starts_with("muse-bin-") => Self::Other("muse".to_owned()),
            "pi" => Self::Other("pi".to_owned()),
            "omp" => Self::Other("omp".to_owned()),
            "copilot" | "github-copilot" | "ghcs" => Self::Other("copilot".to_owned()),
            "devin" | "devin-cli" => Self::Other("devin".to_owned()),
            "droid" => Self::Other("droid".to_owned()),
            "kimi" | "kimi-code" => Self::Other("kimi".to_owned()),
            "mastracode" | "mastra-code" => Self::Other("mastracode".to_owned()),
            "hermes" | "hermes-agent" => Self::Other("hermes".to_owned()),
            "qodercli" | "qoderclicn" | "qoder" | "qodercn" => Self::Other("qodercli".to_owned()),
            "qwen" | "qwen-code" => Self::Other("qwen".to_owned()),
            "kilo" | "kilo-code" => Self::Other("kilo".to_owned()),
            "cursor" | "cursor-agent" => Self::Other("cursor".to_owned()),
            "grok" | "grok-build" => Self::Other("grok".to_owned()),
            "letta" | "letta-code" => Self::Other("letta".to_owned()),
            "aider" => Self::Other("aider".to_owned()),
            "gemini" | "gemini-cli" => Self::Other("gemini".to_owned()),
            _ => return None,
        })
    }

    /// Identifies an agent from a reported app name, process name, and argv.
    pub fn identify(reporter: Option<&str>, name: &str, argv: &[String]) -> Option<Self> {
        if let Some(kind) = reporter.and_then(Self::lookup) {
            return Some(kind);
        }
        identify_argv(name, argv)
    }

    /// Identifies an agent from a process name and argv, looking past node/bun/deno.
    pub fn identify_argv(program: &str, argv: &[String]) -> Option<Self> {
        identify_argv(program, argv)
    }
}

/// Identifies an agent from a process name and its argument vector, looking
/// past a runtime such as `node`, `bun`, or `deno` to the script it runs.
/// Shells and unrecognized programs return `None`.
pub fn identify_argv(program: &str, argv: &[String]) -> Option<AgentKind> {
    let first = argv.first().map_or(program, String::as_str);
    if let Some(kind) = AgentKind::lookup(first).or_else(|| AgentKind::lookup(program)) {
        return Some(kind);
    }
    let runtime = base(first).to_ascii_lowercase();
    if !RUNTIMES.contains(&runtime.as_str()) {
        return None;
    }
    // `bun run x.js` and `deno run x.js`; to Node, `run` is a script.
    let subcommand = !matches!(runtime.as_str(), "node" | "nodejs");
    let script = script(argv, subcommand)?;
    package(script).or_else(|| AgentKind::lookup(script))
}

/// The agent `record`'s terminal runs, by its report, else its foreground
/// process; `None` for a shell or any other program, and `None` once the
/// program is gone.
pub fn agent_kind(record: &Terminal) -> Option<AgentKind> {
    if !is_running(record) {
        return None;
    }
    let (name, argv) = foreground_process(record).map_or_else(
        || {
            let program = record.argv.first().map_or("", String::as_str);
            (program, record.argv.as_slice())
        },
        |process| (process.name.as_str(), process.argv.as_slice()),
    );
    AgentKind::identify(effective_reporter(record), name, argv)
}

/// What to call the agent in `record`'s terminal: the canonical name of the
/// identified [`AgentKind`], else, for an unknown program that reports a
/// status of its own, the sanitized name it reports. `None` for a shell or
/// any program that reports nothing, or once the program is gone.
pub fn agent_name(record: &Terminal) -> Option<String> {
    if !is_running(record) {
        return None;
    }
    if let Some(kind) = agent_kind(record) {
        return Some(kind.name().to_owned());
    }
    let reported = effective_reporter(record)?;
    let name = safe_text(reported, MAX_NAME);
    let name = name.trim();
    let known_state = record
        .status
        .as_ref()
        .is_some_and(|status| status.state != StatusState::Other);
    (!name.is_empty() && known_state).then(|| name.to_owned())
}

/// Whether `record`'s terminal still runs `expected_agent`. An agent's OSC 7501
/// report outlives it, so the terminal's own shell back in front means it left,
/// unless the agent is the program the terminal started (or `exec`ed into).
pub fn agent_in_front(record: &Terminal, expected_agent: &str) -> bool {
    agent_in_front_with(record, &AgentMatch::new(expected_agent))
}

/// Evaluates whether `record`'s terminal still runs the agent described by
/// `criteria`, preferring `herdr-core`'s structured OSC 7501 `status.app`
/// alongside foreground process name, `argv`, and optional `process_globs`.
pub fn agent_in_front_with(record: &Terminal, criteria: &AgentMatch<'_>) -> bool {
    if !is_running(record) {
        return false;
    }
    let expected = criteria.expected.trim();
    if expected.is_empty() {
        return false;
    }

    let status_app = record
        .status
        .as_ref()
        .map(|status| status.app.trim())
        .filter(|app| !app.is_empty());
    let has_known_status = record
        .status
        .as_ref()
        .is_some_and(|status| status.state != StatusState::Other);
    let status_matches = status_app.is_some_and(|app| app_matches(app, criteria));

    let record_program = record.argv.first().map_or("", String::as_str);
    let record_argv_matches =
        !record.argv.is_empty() && process_matches(record_program, &record.argv, criteria);

    let Some(front) = foreground_process(record) else {
        return (status_matches && has_known_status)
            || (status_app.is_none() && record_argv_matches);
    };

    let front_matches = process_matches(&front.name, &front.argv, criteria);
    let front_other_known_agent =
        identify_argv(&front.name, &front.argv).is_some_and(|kind| !kind.matches(expected));

    // When the terminal's own root process is in front, either the agent was
    // launched directly (or `exec`ed) or it exited back to its parent/fallback shell.
    if record.pid == Some(front.pid) {
        if front_matches {
            return true;
        }
        if front_other_known_agent || is_shell(&front.name, &front.argv) {
            return false;
        }
        if status_matches && has_known_status {
            return true;
        }
        return status_app.is_none() && record_argv_matches;
    }

    // A child process is in front (e.g. shell -> agent, or agent -> tool subcommand).
    if status_matches && has_known_status {
        return true;
    }
    if status_app.is_some() {
        return false;
    }
    front_matches || record_argv_matches
}

/// ASCII case-insensitive glob match supporting `*` (zero or more chars) and
/// `?` (any single char). Empty patterns never match.
pub fn glob_match(pattern: &str, text: &str) -> bool {
    if pattern.is_empty() {
        return false;
    }
    let pat: Vec<char> = pattern.chars().map(|c| c.to_ascii_lowercase()).collect();
    let txt: Vec<char> = text.chars().map(|c| c.to_ascii_lowercase()).collect();
    let (mut p, mut t) = (0usize, 0usize);
    let mut star_p: Option<usize> = None;
    let mut star_t = 0usize;

    while t < txt.len() {
        if p < pat.len() && (pat[p] == '?' || pat[p] == txt[t]) {
            p += 1;
            t += 1;
        } else if p < pat.len() && pat[p] == '*' {
            star_p = Some(p);
            p += 1;
            star_t = t;
        } else if let Some(sp) = star_p {
            p = sp + 1;
            star_t += 1;
            t = star_t;
        } else {
            return false;
        }
    }
    while p < pat.len() && pat[p] == '*' {
        p += 1;
    }
    p == pat.len()
}

fn glob_matches_name(pattern: &str, candidate: &str) -> bool {
    let pat = pattern.trim();
    let raw = candidate.trim();
    if pat.is_empty() || raw.is_empty() {
        return false;
    }
    if pat.contains('/') || pat.contains('\\') {
        let norm_pat = pat.replace('\\', "/");
        let norm_raw = raw.replace('\\', "/");
        return glob_match(&norm_pat, &norm_raw);
    }
    let b = base(raw);
    (!b.is_empty() && glob_match(pat, b)) || glob_match(pat, raw)
}

fn app_matches(app: &str, criteria: &AgentMatch<'_>) -> bool {
    let clean = safe_text(app, MAX_NAME);
    let trimmed = clean.trim();
    if trimmed.is_empty() {
        return false;
    }
    let expected = criteria.expected.trim();
    if trimmed.eq_ignore_ascii_case(expected) || base(trimmed).eq_ignore_ascii_case(base(expected))
    {
        return true;
    }
    if AgentKind::lookup(trimmed).is_some_and(|kind| kind.matches(expected)) {
        return true;
    }
    if criteria
        .configured_bin
        .is_some_and(|bin| base(trimmed).eq_ignore_ascii_case(base(bin)))
    {
        return true;
    }
    criteria
        .process_globs
        .iter()
        .any(|glob| glob_matches_name(glob, trimmed))
}

fn process_matches(program: &str, argv: &[String], criteria: &AgentMatch<'_>) -> bool {
    if identify_argv(program, argv).is_some_and(|kind| kind.matches(criteria.expected)) {
        return true;
    }
    let expected_base = base(criteria.expected);
    let configured_base = criteria.configured_bin.map(base).filter(|b| !b.is_empty());

    let matches_candidate = |cand: &str| -> bool {
        let cand_base = base(cand);
        if cand_base.is_empty() {
            return false;
        }
        if !expected_base.is_empty() && cand_base.eq_ignore_ascii_case(expected_base) {
            return true;
        }
        if configured_base.is_some_and(|bin| cand_base.eq_ignore_ascii_case(bin)) {
            return true;
        }
        criteria
            .process_globs
            .iter()
            .any(|glob| glob_matches_name(glob, cand))
    };

    if matches_candidate(program) {
        return true;
    }
    let Some(first) = argv.first().map(String::as_str) else {
        return false;
    };
    if matches_candidate(first) {
        return true;
    }
    let runtime = base(first).to_ascii_lowercase();
    if RUNTIMES.contains(&runtime.as_str()) {
        let subcommand = !matches!(runtime.as_str(), "node" | "nodejs");
        if let Some(target_script) = script(argv, subcommand)
            && matches_candidate(target_script)
        {
            return true;
        }
    }
    false
}

fn is_shell(program: &str, argv: &[String]) -> bool {
    let candidate = if !program.trim().is_empty() {
        program
    } else {
        argv.first().map_or("", String::as_str)
    };
    let normalized = base(candidate).to_ascii_lowercase();
    SHELLS.contains(&normalized.as_str())
}

fn is_running(terminal: &Terminal) -> bool {
    match terminal.state {
        TerminalState::Finished => false,
        // A kept terminal stays live after its program is lost.
        TerminalState::Live if terminal.pid.is_none() && terminal.reason.is_some() => false,
        TerminalState::Live | TerminalState::Other => true,
    }
}

fn foreground_process(terminal: &Terminal) -> Option<&Foreground> {
    terminal.foreground.as_ref().filter(|front| front.pid > 0)
}

fn effective_reporter(terminal: &Terminal) -> Option<&str> {
    terminal
        .status
        .as_ref()
        .filter(|_| !agent_left(terminal))
        .map(|status| status.app.trim())
        .filter(|app| !app.is_empty())
}

/// Whether the agent whose report `terminal` holds has quit to its shell
/// or been replaced by a different agent.
fn agent_left(terminal: &Terminal) -> bool {
    let Some(status) = &terminal.status else {
        return false;
    };
    let app = status.app.trim();
    if app.is_empty() {
        return false;
    }
    let Some(front) = terminal
        .foreground
        .as_ref()
        .filter(|front| front.pid > 0 && terminal.pid == Some(front.pid))
    else {
        return false;
    };
    let criteria = AgentMatch::new(app);
    if process_matches(&front.name, &front.argv, &criteria) {
        return false;
    }
    if is_shell(&front.name, &front.argv) {
        return true;
    }
    if let Some(reporter) = AgentKind::identify(Some(app), "", &[]) {
        let program = terminal.argv.first().map_or("", String::as_str);
        let is = |kind: Option<AgentKind>| kind.as_ref() == Some(&reporter);
        return !is(identify_argv(&front.name, &front.argv))
            && !is(identify_argv(program, &terminal.argv));
    }
    identify_argv(&front.name, &front.argv).is_some()
}

/// The script a runtime's command line runs: the first argument that is
/// neither an option nor an option's value, past a leading `run` when the
/// runtime takes `subcommand`s.
fn script(argv: &[String], subcommand: bool) -> Option<&str> {
    let mut args = argv.iter().skip(1);
    let mut first = true;
    while let Some(arg) = args.next() {
        if !arg.starts_with('-') {
            if subcommand && first && arg == "run" {
                first = false;
                continue;
            }
            return Some(arg);
        }
        if INLINE.contains(&arg.as_str()) {
            return None;
        }
        if VALUED.contains(&arg.as_str()) {
            args.next();
        }
    }
    None
}

/// The agent whose package folder holds `script`.
fn package(script: &str) -> Option<AgentKind> {
    let script = script.replace('\\', "/");
    let packages: &[(&str, AgentKind)] = &[
        ("@anthropic-ai/claude-code", AgentKind::Claude),
        ("@earendil-works/pi-coding-agent", AgentKind::Other("pi".to_owned())),
        ("@github/copilot", AgentKind::Other("copilot".to_owned())),
        ("@letta-ai/letta-code", AgentKind::Other("letta".to_owned())),
        ("@mariozechner/pi-coding-agent", AgentKind::Other("pi".to_owned())),
        ("@openai/codex", AgentKind::Codex),
        ("@qwen-code/qwen-code", AgentKind::Other("qwen".to_owned())),
        ("mastracode", AgentKind::Other("mastracode".to_owned())),
        ("opencode-ai", AgentKind::Opencode),
        ("zcode", AgentKind::Zcode),
    ];
    packages
        .iter()
        .find(|(folder, _)| script.contains(&format!("/node_modules/{folder}/")))
        .map(|(_, kind)| kind.clone())
}

/// A program's name without its folder, a login shell's leading dash, or a
/// Windows or script extension.
fn base(name: &str) -> &str {
    let name = name.trim();
    let name = name.rsplit(['/', '\\']).next().unwrap_or(name);
    let name = name.trim_start_matches('-');
    [".exe", ".cmd", ".js", ".mjs", ".cjs"]
        .iter()
        .find_map(|extension| {
            let cut = name.len().checked_sub(extension.len())?;
            name.get(cut..)
                .filter(|tail| tail.eq_ignore_ascii_case(extension))
                .and_then(|_| name.get(..cut))
        })
        .unwrap_or(name)
}

/// A control or direction-override character, which untrusted text loses.
fn unsafe_char(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{202a}'..='\u{202e}'
                | '\u{2066}'..='\u{2069}'
                | '\u{200e}'
                | '\u{200f}'
                | '\u{061c}'
                | '\u{2028}'
                | '\u{2029}'
        )
}

/// `text` cut to `limit` characters, without the characters `unsafe_char`
/// refuses.
fn safe_text(text: &str, limit: usize) -> String {
    text.chars()
        .take(limit)
        .filter(|c| !unsafe_char(*c))
        .collect()
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn identifies_muse_and_node_wrapped_pi() {
        assert_eq!(
            identify_argv(
                "muse-bin-1.4.28",
                &["/home/u/.local/bin/muse-bin-1.4.28-R10562.1".into()]
            ),
            Some(AgentKind::Other("muse".to_owned()))
        );
        assert_eq!(
            identify_argv("muse-bin-1.4.28", &[]),
            Some(AgentKind::Other("muse".to_owned()))
        );
        assert_eq!(
            identify_argv(
                "node",
                &[
                    "node".into(),
                    "/home/u/.nvm/lib/node_modules/@earendil-works/pi-coding-agent/dist/bundle/cli.js"
                        .into()
                ]
            ),
            Some(AgentKind::Other("pi".to_owned()))
        );

        let muse: Terminal = serde_json::from_value(json!({
            "address": "t1",
            "state": "live",
            "argv": ["/home/u/.local/bin/muse", "--yolo"],
            "pid": 100,
            "foreground": {
                "pid": 100,
                "name": "muse-bin-1.4.28",
                "argv": ["/home/u/.local/bin/muse-bin-1.4.28-R10562.1", "--yolo"],
                "cwd": ""
            },
            "status": {"state": "done", "app": "muse"}
        }))
        .unwrap();
        assert!(agent_in_front(&muse, "muse"));
        assert!(agent_in_front(&muse, "muse-code"));

        let pi: Terminal = serde_json::from_value(json!({
            "address": "t1",
            "state": "live",
            "argv": ["pi"],
            "pid": 100,
            "foreground": {
                "pid": 100,
                "name": "node",
                "argv": ["node", "/usr/lib/node_modules/@earendil-works/pi-coding-agent/dist/bundle/cli.js"],
                "cwd": ""
            },
            "status": {"state": "idle", "app": "pi"}
        }))
        .unwrap();
        assert!(agent_in_front(&pi, "pi"));
    }

    #[test]
    fn prefers_status_app_and_supports_declarative_process_globs_for_vibe_rs() {
        // Exact #79 payload: live vibe-rs foreground with structured status.app = "vibe".
        let vibe_live: Terminal = serde_json::from_value(json!({
            "address": "t5",
            "state": "live",
            "argv": ["vibe", "--trust", "--auto-approve"],
            "pid": 100,
            "foreground": {
                "pid": 100,
                "name": "vibe-rs",
                "argv": ["vibe", "--trust", "--auto-approve"],
                "cwd": "/repo"
            },
            "status": {"state": "idle", "app": "vibe"}
        }))
        .unwrap();
        assert!(agent_in_front(&vibe_live, "vibe"));
        assert_eq!(agent_name(&vibe_live).as_deref(), Some("vibe"));

        // Even when foreground.argv reports the real binary name `vibe-rs` and record.argv is empty,
        // structured `status.app = "vibe"` still identifies the live agent without hardcoded Rust quirks.
        let vibe_status_only: Terminal = serde_json::from_value(json!({
            "address": "t6",
            "state": "live",
            "argv": [],
            "pid": 100,
            "foreground": {
                "pid": 100,
                "name": "vibe-rs",
                "argv": ["/usr/local/bin/vibe-rs", "--trust"],
                "cwd": "/repo"
            },
            "status": {"state": "idle", "app": "vibe"}
        }))
        .unwrap();
        assert!(agent_in_front(&vibe_status_only, "vibe"));
        assert!(!agent_in_front(&vibe_status_only, "codex"));

        // Without OSC 7501 status, declarative `process_globs` matches `vibe-rs` cleanly.
        let vibe_no_status: Terminal = serde_json::from_value(json!({
            "address": "t7",
            "state": "live",
            "argv": [],
            "pid": 100,
            "foreground": {
                "pid": 100,
                "name": "vibe-rs",
                "argv": ["vibe-rs"],
                "cwd": "/repo"
            }
        }))
        .unwrap();
        assert!(!agent_in_front(&vibe_no_status, "vibe"));
        let globs = vec!["vibe".to_owned(), "vibe-*".to_owned()];
        let criteria = AgentMatch {
            expected: "vibe",
            process_globs: &globs,
            configured_bin: None,
        };
        assert!(agent_in_front_with(&vibe_no_status, &criteria));

        // When `vibe` actually exits back to a shell with stale `status.app = "vibe"`,
        // both default and glob-configured checks detect the exit.
        let vibe_exited: Terminal = serde_json::from_value(json!({
            "address": "t8",
            "state": "live",
            "argv": ["vibe", "--trust"],
            "pid": 100,
            "foreground": {
                "pid": 100,
                "name": "bash",
                "argv": ["-bash"],
                "cwd": "/repo"
            },
            "status": {"state": "idle", "app": "vibe"}
        }))
        .unwrap();
        assert!(!agent_in_front(&vibe_exited, "vibe"));
        assert!(!agent_in_front_with(&vibe_exited, &criteria));
        assert_eq!(agent_name(&vibe_exited), None);

        // Configured alias glob can also match `status.app` and configured `[agents.<id>].argv[0]`.
        let custom_app: Terminal = serde_json::from_value(json!({
            "address": "t9",
            "state": "live",
            "argv": ["custom-wrapper"],
            "pid": 200,
            "foreground": {
                "pid": 200,
                "name": "custom-wrapper-bin",
                "argv": ["custom-wrapper-bin"],
                "cwd": "/repo"
            },
            "status": {"state": "working", "app": "custom-engine-v2"}
        }))
        .unwrap();
        let custom_globs = vec!["custom-engine-*".to_owned()];
        assert!(agent_in_front_with(
            &custom_app,
            &AgentMatch {
                expected: "custom",
                process_globs: &custom_globs,
                configured_bin: None,
            }
        ));
        let custom_bin_only: Terminal = serde_json::from_value(json!({
            "address": "t10",
            "state": "live",
            "argv": ["custom-wrapper"],
            "pid": 200,
            "foreground": {
                "pid": 200,
                "name": "custom-wrapper",
                "argv": ["custom-wrapper"],
                "cwd": "/repo"
            }
        }))
        .unwrap();
        assert!(agent_in_front_with(
            &custom_bin_only,
            &AgentMatch {
                expected: "custom",
                process_globs: &[],
                configured_bin: Some("/opt/bin/custom-wrapper"),
            }
        ));
    }

    #[test]
    fn glob_match_supports_wildcards_and_case_insensitivity() {
        assert!(glob_match("vibe-*", "vibe-rs"));
        assert!(glob_match("VIBE-*", "vibe-3.2.3"));
        assert!(glob_match("vibe-??", "vibe-rs"));
        assert!(!glob_match("vibe-??", "vibe-rust"));
        assert!(glob_match("*vibe*", "my-vibe-cli"));
        assert!(!glob_match("", "vibe"));
        assert!(!glob_match("vibe-*", "bash"));
    }
}
