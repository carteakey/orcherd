//! Core domain types, operation requests, and mutation receipts for `orcherd`.

use std::collections::BTreeMap;
use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};

mod ops;
pub use ops::{ModelCheck, ModelCheckStatus, Op, Receipt, ReceiptData, RequestEnvelope};

/// Default per-seat active task (WIP) limit enforced by `task claim` and `task assign` (#3).
pub const DEFAULT_SEAT_WIP_LIMIT: usize = 1;

macro_rules! impl_str_enum {
    ($ty:ty, $label:literal, $( $variant:ident => $primary:literal $(| $alias:literal)* ),+ $(,)?) => {
        impl $ty {
            pub const fn as_str(self) -> &'static str {
                match self {
                    $( Self::$variant => $primary, )+
                }
            }
        }

        impl fmt::Display for $ty {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(self.as_str())
            }
        }

        impl FromStr for $ty {
            type Err = Error;

            fn from_str(s: &str) -> Result<Self> {
                match s.trim() {
                    $( $primary $(| $alias)* => Ok(Self::$variant), )+
                    other => Err(Error::validation(format!(concat!("unknown ", $label, ": {}"), other))),
                }
            }
        }
    };
}

/// Built-in team roster templates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TemplateKind {
    #[serde(rename = "review-crew", alias = "review_crew")]
    ReviewCrew,
    #[serde(rename = "studio-crew", alias = "studio_crew")]
    StudioCrew,
    #[serde(rename = "small")]
    Small,
}

impl_str_enum!(TemplateKind, "template",
    ReviewCrew => "review-crew" | "review_crew",
    StudioCrew => "studio-crew" | "studio_crew",
    Small => "small",
);

/// A project-scoped orchestration team (`teams` table).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Team {
    pub team_id: String,
    pub name: String,
    pub goal: String,
    pub template: Option<TemplateKind>,
    pub workspace_root: String,
    pub bootstrap_symlinks: Vec<String>,
    pub bootstrap_copies: Vec<String>,
    pub paused_at: Option<String>,
    /// Why the team is frozen (`orcherd freeze --reason`), while `paused_at` is set.
    #[serde(default)]
    pub paused_reason: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

/// Role assigned to a persistent seat on the team roster.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SeatRole {
    Supervisor,
    Reviewer,
    Planner,
    #[default]
    Worker,
    /// Addressable non-worker peer participant (e.g. a remote director over a tunnel, #21).
    Peer,
}

impl_str_enum!(SeatRole, "seat role",
    Supervisor => "supervisor",
    Reviewer => "reviewer",
    Planner => "planner",
    Worker => "worker",
    Peer => "peer",
);

/// Terminal address binding for a seat (`SPEC.md` §3.2).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Address {
    Core {
        machine: Option<String>,
        terminal: String,
    },
    #[serde(rename = "herdr1", alias = "herdr1_pane")]
    Herdr1Pane {
        pane: String,
    },
    #[default]
    None,
}

impl Address {
    /// Convert to `(address_kind, address_machine, address_terminal)` SQLite columns.
    pub fn to_db_columns(&self) -> (&'static str, Option<&str>, Option<&str>) {
        match self {
            Self::Core { machine, terminal } => {
                ("core", machine.as_deref(), Some(terminal.as_str()))
            }
            Self::Herdr1Pane { pane } => ("herdr1", None, Some(pane.as_str())),
            Self::None => ("none", None, None),
        }
    }

    /// Reconstruct from `(address_kind, address_machine, address_terminal)` SQLite columns.
    pub fn from_db_columns(
        kind: &str,
        machine: Option<String>,
        terminal: Option<String>,
    ) -> Result<Self> {
        match kind {
            "core" => Ok(Self::Core {
                machine,
                terminal: terminal.unwrap_or_default(),
            }),
            "herdr1" => Ok(Self::Herdr1Pane {
                pane: terminal.unwrap_or_default(),
            }),
            "none" | "" => Ok(Self::None),
            other => Err(Error::validation(format!("unknown address_kind: {other}"))),
        }
    }

    pub const fn is_bound(&self) -> bool {
        !matches!(self, Self::None)
    }

    pub fn machine(&self) -> Option<&str> {
        match self {
            Self::Core { machine, .. } => machine.as_deref(),
            Self::Herdr1Pane { .. } | Self::None => None,
        }
    }

    pub fn terminal_str(&self) -> Option<&str> {
        match self {
            Self::Core { terminal, .. } => Some(terminal.as_str()),
            Self::Herdr1Pane { pane } => Some(pane.as_str()),
            Self::None => None,
        }
    }
}

impl fmt::Display for Address {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Core {
                machine: Some(m),
                terminal,
            } if !terminal.contains('/') => write!(f, "core:{m}/{terminal}"),
            Self::Core { terminal, .. } => write!(f, "core:{terminal}"),
            Self::Herdr1Pane { pane } => write!(f, "herdr1:{pane}"),
            Self::None => f.write_str("none"),
        }
    }
}

/// Persistent named seat on a team roster (`seats` table).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Seat {
    pub team_id: String,
    pub seat_id: String,
    pub name: String,
    pub role: SeatRole,
    pub agent: String,
    pub model: Option<String>,
    pub account: Option<String>,
    pub effort: Option<String>,
    pub address: Address,
    pub worktree_path: Option<String>,
    pub branch: Option<String>,
    pub keep_open: bool,
    pub resume_session: Option<String>,
    pub standing_brief: Option<String>,
    pub paused_at: Option<String>,
    pub last_seen_at: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

/// Lifecycle state of a task on the board (`tasks.status`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    Pending,
    #[default]
    Ready,
    Assigned,
    InProgress,
    Blocked,
    Review,
    Completed,
    Failed,
    Cancelled,
}

impl_str_enum!(TaskStatus, "task status",
    Pending => "pending",
    Ready => "ready",
    Assigned => "assigned",
    InProgress => "in_progress" | "in-progress",
    Blocked => "blocked",
    Review => "review",
    Completed => "completed",
    Failed => "failed",
    Cancelled => "cancelled" | "canceled",
);

/// Priority level of a task (`tasks.priority`, ordered `P0 < P1 < P2 < P3`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default, Serialize, Deserialize)]
pub enum TaskPriority {
    P0,
    P1,
    #[default]
    P2,
    P3,
}

impl_str_enum!(TaskPriority, "task priority",
    P0 => "P0" | "p0" | "0",
    P1 => "P1" | "p1" | "1",
    P2 => "P2" | "p2" | "2",
    P3 => "P3" | "p3" | "3",
);

/// A unit of work on the team task board (`tasks` table).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Task {
    pub task_id: String,
    pub team_id: String,
    pub parent_id: Option<String>,
    pub title: String,
    pub spec: String,
    pub placement: Option<String>,
    #[serde(default)]
    pub priority: TaskPriority,
    pub status: TaskStatus,
    pub deps: Vec<String>,
    pub assignee_seat: Option<String>,
    pub reviewer_seat: Option<String>,
    pub review_round: u32,
    pub issue_ref: Option<String>,
    pub result: Option<String>,
    pub branch: Option<String>,
    pub commit_sha: Option<String>,
    pub created_by: String,
    pub created_at: String,
    pub updated_at: String,
    pub completed_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archived_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget_minutes: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub gates: Vec<String>,
    #[serde(default)]
    pub passed_verdict: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approved_commit_sha: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub submitted_by: Option<String>,
}

/// A recorded `done` submission for a task review round (`task_submissions` table).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskSubmission {
    pub seq: i64,
    pub task_id: String,
    pub team_id: String,
    pub review_round: u32,
    pub submitter_seat: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub submitter_agent: Option<String>,
    pub outcome: DoneOutcome,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit_sha: Option<String>,
    pub submitted_at: String,
}

/// Outcome of a single verification gate command run by `orcherd land` (#5).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GateRun {
    pub command: String,
    pub passed: bool,
    pub exit_code: i32,
    pub duration_ms: u64,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub output: String,
}

/// Lifecycle state of a task execution attempt (`dispatches.state`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DispatchState {
    #[default]
    Starting,
    Ready,
    Working,
    SettledSucceeded,
    SettledFailed,
    Stopping,
    StopUnknown,
    Stopped,
    Abandoned,
    CircuitBroken,
}

impl DispatchState {
    pub const fn is_active(self) -> bool {
        matches!(self, Self::Starting | Self::Ready | Self::Working)
    }
}

impl_str_enum!(DispatchState, "dispatch state",
    Starting => "starting",
    Ready => "ready",
    Working => "working",
    SettledSucceeded => "settled_succeeded",
    SettledFailed => "settled_failed",
    Stopping => "stopping",
    StopUnknown => "stop_unknown",
    Stopped => "stopped",
    Abandoned => "abandoned",
    CircuitBroken => "circuit_broken",
);

/// A tracked execution attempt of a task on a seat (`dispatches` table).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Dispatch {
    pub dispatch_id: String,
    pub team_id: String,
    pub task_id: String,
    pub seat_id: String,
    pub retry_of_dispatch_id: Option<String>,
    pub state: DispatchState,
    pub stage: String,
    pub failure_count: u32,
    pub stop_reason: Option<String>,
    pub machine: Option<String>,
    pub terminal_address: Option<String>,
    pub worktree_path: Option<String>,
    pub consumer_generation: u32,
    pub created_at: String,
    pub updated_at: String,
    pub settled_at: Option<String>,
}

/// Kind of decision or governance gate (`gates.kind`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GateKind {
    Question,
    ApprovalRole,
    ApprovalRemove,
    Escalation,
}

impl_str_enum!(GateKind, "gate kind",
    Question => "question",
    ApprovalRole => "approval_role",
    ApprovalRemove => "approval_remove",
    Escalation => "escalation",
);

/// Resolution status of a gate (`gates.status`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GateStatus {
    #[default]
    Pending,
    Resolved,
    Denied,
}

impl_str_enum!(GateStatus, "gate status",
    Pending => "pending",
    Resolved => "resolved",
    Denied => "denied",
);

/// Decision, escalation, or human approval gate (`gates` table).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Gate {
    pub gate_id: String,
    pub team_id: String,
    pub task_id: Option<String>,
    pub dispatch_id: Option<String>,
    pub kind: GateKind,
    pub asked_by_seat: String,
    pub to_seat: String,
    pub question: String,
    pub payload_json: String,
    pub status: GateStatus,
    pub resolution: Option<String>,
    pub resolved_by: Option<String>,
    pub created_at: String,
    pub resolved_at: Option<String>,
}

/// Kind of shared bulletin post (`bulletin.kind`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PostKind {
    #[default]
    Post,
    Verdict,
    Handoff,
    Authorized,
    System,
}

impl_str_enum!(PostKind, "post kind",
    Post => "post",
    Verdict => "verdict",
    Handoff => "handoff",
    Authorized => "authorized",
    System => "system",
);

/// A shared bulletin post (`bulletin` table).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Post {
    pub seq: i64,
    pub post_id: String,
    pub team_id: String,
    pub author_seat: String,
    pub reply_to_post_id: Option<String>,
    pub kind: PostKind,
    pub subject: String,
    pub body: String,
    pub mentions: Vec<String>,
    pub created_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archived_at: Option<String>,
}

/// Confidence level of a recorded finding (`findings.confidence`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Confidence {
    Low,
    Medium,
    #[default]
    High,
    Verified,
}

impl_str_enum!(Confidence, "confidence",
    Low => "low",
    Medium => "medium",
    High => "high",
    Verified => "verified",
);

/// A durable technical finding recorded by a seat (`findings` table).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Finding {
    pub finding_id: String,
    pub team_id: String,
    pub author_seat: String,
    pub task_id: Option<String>,
    pub title: String,
    pub evidence: String,
    pub confidence: Confidence,
    pub created_at: String,
}

/// Category of an inbox message (`inbox.kind`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InboxKind {
    Assigned,
    Dispatch,
    FollowUp,
    Mention,
    Question,
    GateResolved,
    WorkerDone,
    ReviewRequested,
    Verdict,
    Escalation,
    Notice,
}

impl_str_enum!(InboxKind, "inbox kind",
    Assigned => "assigned",
    Dispatch => "dispatch",
    FollowUp => "follow_up",
    Mention => "mention",
    Question => "question",
    GateResolved => "gate_resolved",
    WorkerDone => "worker_done",
    ReviewRequested => "review_requested",
    Verdict => "verdict",
    Escalation => "escalation",
    Notice => "notice",
);

/// A point-to-point inbox item queued for a seat (`inbox` table).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InboxItem {
    pub seq: i64,
    pub item_id: String,
    pub team_id: String,
    pub to_seat: String,
    pub from_seat: String,
    pub kind: InboxKind,
    pub ref_id: String,
    pub subject: String,
    pub body: String,
    pub created_at: String,
    pub delivered_at: Option<String>,
    pub read_at: Option<String>,
}

/// Delivery receipt status for a payload-free terminal doorbell (`doorbell.outcome`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DoorbellOutcome {
    Confirmed,
    Unconfirmed,
    StatusMismatch,
    Blocked,
    Unreachable,
    StaleTarget,
    Stalled,
}

impl_str_enum!(DoorbellOutcome, "doorbell outcome",
    Confirmed => "confirmed",
    Unconfirmed => "unconfirmed",
    StatusMismatch => "status_mismatch",
    Blocked => "blocked",
    Unreachable => "unreachable",
    StaleTarget => "stale_target",
    Stalled => "stalled",
);

/// Per-seat doorbell delivery cursor and status (`doorbell` table).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Doorbell {
    pub team_id: String,
    pub seat_id: String,
    pub rung_through_seq: i64,
    pub rung_at: Option<String>,
    pub attempts: u32,
    pub outcome: Option<DoorbellOutcome>,
}

/// Reviewer verdict on a task in `review` status.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VerdictKind {
    Pass,
    Fix,
    Escalate,
}

impl_str_enum!(VerdictKind, "verdict",
    Pass => "pass",
    Fix => "fix",
    Escalate => "escalate",
);

/// Worker completion outcome for `orcherd done`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DoneOutcome {
    #[default]
    Succeeded,
    Partial,
    Failed,
}

impl_str_enum!(DoneOutcome, "done outcome",
    Succeeded => "succeeded" | "success",
    Partial => "partial",
    Failed => "failed" | "failure",
);

/// An append-only audit log entry (`audit` table).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditRow {
    pub seq: i64,
    pub team_id: String,
    pub actor: String,
    pub terminal: Option<String>,
    pub op: String,
    pub ref_id: Option<String>,
    pub detail_json: String,
    pub at: String,
}

/// Active task whose elapsed time exceeds its configured `budget_minutes` (#4).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BudgetOverrun {
    pub task_id: String,
    pub title: String,
    pub seat: Option<String>,
    pub elapsed_minutes: u64,
    pub budget_minutes: u32,
}

/// Live snapshot projection published to `doc.set("orcherd/team/<id>")` and `orcherd status --json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TeamProjection {
    pub team: Team,
    pub seats: Vec<Seat>,
    pub tasks: Vec<Task>,
    /// Highest-priority, oldest `ready` task ID on the board, if any (#3).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_ready_task: Option<String>,
    /// Active budgeted tasks currently over their `budget_minutes` (#4).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub budget_overruns: Vec<BudgetOverrun>,
    pub active_dispatches: Vec<Dispatch>,
    pub pending_gates: Vec<Gate>,
    pub unread_counts: BTreeMap<String, usize>,
    pub doorbells: Vec<Doorbell>,
    /// Live turn counts reported by `herdr-core` per seat name, when reachable (#20).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub seat_turns: BTreeMap<String, u64>,
    /// Optional warm-seat turn ceiling from `.orcherd.toml` `[team].max_warm_turns` (#20).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_warm_turns: Option<u64>,
}

/// Authenticated caller identity executing a store operation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Actor {
    Seat {
        team_id: Option<String>,
        seat_name: String,
        terminal: Option<String>,
    },
    Human {
        terminal: Option<String>,
    },
}

impl Actor {
    pub fn caller_id(&self) -> String {
        match self {
            Self::Seat { seat_name, .. } => format!("seat:{seat_name}"),
            Self::Human { .. } => "human".to_string(),
        }
    }

    pub fn actor_name(&self) -> &str {
        match self {
            Self::Seat { seat_name, .. } => seat_name.as_str(),
            Self::Human { .. } => "human",
        }
    }

    pub fn terminal(&self) -> Option<&str> {
        match self {
            Self::Seat { terminal, .. } | Self::Human { terminal } => terminal.as_deref(),
        }
    }

    pub const fn is_human(&self) -> bool {
        matches!(self, Self::Human { .. })
    }
}

