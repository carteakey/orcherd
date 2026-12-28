//! Store operations (`Op`), request envelopes, and mutation receipts (`SPEC.md` §8).

use serde::{Deserialize, Serialize};

use super::{
    Address, AuditRow, Confidence, Dispatch, DoneOutcome, Doorbell, DoorbellOutcome, Finding,
    Gate, GateRun, GateStatus, InboxItem, Post, PostKind, Seat, SeatRole, Task, TaskPriority,
    TaskStatus, TeamProjection, TemplateKind, VerdictKind,
};

/// Store operation covering the complete CLI & daemon contract (`SPEC.md` §8).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Op {
    Init {
        name: String,
        template: Option<TemplateKind>,
        goal: Option<String>,
        workspace_root: String,
        #[serde(default)]
        bootstrap_symlinks: Vec<String>,
        #[serde(default)]
        bootstrap_copies: Vec<String>,
    },
    Status,
    SpawnPrepare {
        seat: String,
        role: Option<SeatRole>,
        agent: Option<String>,
        model: Option<String>,
        account: Option<String>,
        effort: Option<String>,
        worktree_path: Option<String>,
        branch: Option<String>,
        machine: Option<String>,
        task_id: Option<String>,
        spec: Option<String>,
        title: Option<String>,
        keep_open: Option<bool>,
        resume_session: Option<String>,
        retry_of: Option<String>,
    },
    SpawnBindAddress {
        seat: String,
        dispatch_id: Option<String>,
        address: Address,
        worktree_path: Option<String>,
        branch: Option<String>,
        resume_session: Option<String>,
    },
    SeatList {
        #[serde(default)]
        include_remote: bool,
    },
    SeatShow {
        seat: String,
    },
    SeatStop {
        target: String,
        reason: Option<String>,
    },
    SeatAbandon {
        dispatch_id: String,
    },
    SeatRelease {
        dispatch_id: String,
    },
    SeatRebind {
        seat: String,
        address: Address,
        /// The agent now running in the new terminal, when it differs from the seat's (#30).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent: Option<String>,
    },
    SeatRemove {
        seat: String,
    },
    SeatHandoff {
        to_seat: String,
    },
    SeatBrief {
        seat: String,
        brief: String,
    },
    SeatPause {
        seat: String,
        reason: Option<String>,
    },
    SeatResume {
        seat: String,
    },
    /// Upsert a lightweight addressable seat/peer bound to an existing local or remote terminal (#21).
    SeatRegister {
        seat: String,
        role: Option<SeatRole>,
        agent: Option<String>,
        address: Address,
    },
    TaskCreate {
        title: Option<String>,
        spec: String,
        #[serde(default)]
        priority: TaskPriority,
        #[serde(default)]
        deps: Vec<String>,
        assign: Option<String>,
        reviewer: Option<String>,
        issue_ref: Option<String>,
        parent_id: Option<String>,
        placement: Option<String>,
        #[serde(default)]
        budget_minutes: Option<u32>,
        #[serde(default)]
        budget_tokens: Option<u64>,
        #[serde(default)]
        gates: Vec<String>,
    },
    TaskList {
        status: Option<TaskStatus>,
        #[serde(default)]
        ready_only: bool,
        #[serde(default)]
        include_all: bool,
        #[serde(default)]
        include_archived: bool,
    },
    TaskArchive {
        done_before: Option<String>,
        #[serde(default)]
        limit: Option<usize>,
    },
    TaskShow {
        task_id: String,
    },
    TaskAssign {
        task_id: String,
        to_seat: String,
        reviewer: Option<String>,
        spec: Option<String>,
        #[serde(default)]
        override_wip: bool,
    },
    TaskClaim {
        task_id: String,
        #[serde(default)]
        override_wip: bool,
    },
    TaskUpdate {
        task_id: String,
        #[serde(default)]
        status: Option<TaskStatus>,
        #[serde(default)]
        priority: Option<TaskPriority>,
    },
    TaskReopen {
        task: String,
        spec: String,
    },
    TaskLand {
        task_id: String,
        commit_sha: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source_commit_sha: Option<String>,
        base_branch: String,
        #[serde(default)]
        pushed: bool,
        #[serde(default)]
        gates: Vec<GateRun>,
    },
    InboxRead {
        #[serde(default)]
        peek: bool,
        seat: Option<String>,
        limit: Option<usize>,
    },
    Send {
        to: String,
        subject: String,
        body: String,
    },
    Ask {
        task_id: Option<String>,
        question: String,
        body: Option<String>,
    },
    Reply {
        target_id: String,
        body: String,
    },
    Done {
        task_id: Option<String>,
        result: String,
        branch: Option<String>,
        commit_sha: Option<String>,
        #[serde(default)]
        outcome: DoneOutcome,
        #[serde(default)]
        force: bool,
    },
    Verdict {
        task_id: String,
        verdict: VerdictKind,
        body: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        commit_sha: Option<String>,
    },
    GateList {
        status: Option<GateStatus>,
    },
    BulletinPost {
        subject: Option<String>,
        body: String,
        #[serde(default)]
        mentions: Vec<String>,
        reply_to: Option<String>,
        kind: Option<PostKind>,
    },
    BulletinList {
        after_seq: Option<i64>,
        limit: Option<usize>,
        #[serde(default)]
        include_all: bool,
        #[serde(default)]
        include_archived: bool,
        #[serde(default)]
        peek: bool,
    },
    BulletinArchive {
        before: Option<String>,
        #[serde(default)]
        limit: Option<usize>,
    },
    FindingAdd {
        title: String,
        evidence: String,
        task_id: Option<String>,
        confidence: Option<Confidence>,
    },
    FindingList,
    PendingList,
    Approve {
        gate_id: String,
        resolution: Option<String>,
    },
    AuditLog {
        limit: Option<usize>,
    },
    /// Stop the team: refuse new work until `Unfreeze`. Supervisor or human only.
    Freeze {
        reason: String,
    },
    Unfreeze,
    DaemonRecordDoorbell {
        /// Address and agent observed before the terminal RPC. Older envelopes omit this.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expected_binding: Option<(Address, String)>,
        seat: String,
        rung_through_seq: i64,
        outcome: DoorbellOutcome,
    },
    DaemonEscalate {
        seat: String,
        dispatch_id: Option<String>,
        stop_reason: String,
        detail: String,
    },
}

impl Op {
    pub const fn name(&self) -> &'static str {
        match self {
            Self::Init { .. } => "init",
            Self::Status => "status",
            Self::SpawnPrepare { .. } => "spawn_prepare",
            Self::SpawnBindAddress { .. } => "spawn_bind_address",
            Self::SeatList { .. } => "seat_list",
            Self::SeatShow { .. } => "seat_show",
            Self::SeatStop { .. } => "seat_stop",
            Self::SeatAbandon { .. } => "seat_abandon",
            Self::SeatRelease { .. } => "seat_release",
            Self::SeatRebind { .. } => "seat_rebind",
            Self::SeatRemove { .. } => "seat_remove",
            Self::SeatHandoff { .. } => "seat_handoff",
            Self::SeatBrief { .. } => "seat_brief",
            Self::SeatPause { .. } => "seat_pause",
            Self::SeatResume { .. } => "seat_resume",
            Self::SeatRegister { .. } => "seat_register",
            Self::TaskCreate { .. } => "task_create",
            Self::TaskList { .. } => "task_list",
            Self::TaskArchive { .. } => "task_archive",
            Self::TaskShow { .. } => "task_show",
            Self::TaskAssign { .. } => "task_assign",
            Self::TaskClaim { .. } => "task_claim",
            Self::TaskUpdate { .. } => "task_update",
            Self::TaskReopen { .. } => "task_reopen",
            Self::TaskLand { .. } => "task_land",
            Self::InboxRead { .. } => "inbox_read",
            Self::Send { .. } => "send",
            Self::Ask { .. } => "ask",
            Self::Reply { .. } => "reply",
            Self::Done { .. } => "done",
            Self::Verdict { .. } => "verdict",
            Self::GateList { .. } => "gate_list",
            Self::BulletinPost { .. } => "bulletin_post",
            Self::BulletinList { .. } => "bulletin_list",
            Self::BulletinArchive { .. } => "bulletin_archive",
            Self::FindingAdd { .. } => "finding_add",
            Self::FindingList => "finding_list",
            Self::PendingList => "pending_list",
            Self::Approve { .. } => "approve",
            Self::AuditLog { .. } => "audit_log",
            Self::Freeze { .. } => "freeze",
            Self::Unfreeze => "unfreeze",
            Self::DaemonRecordDoorbell { .. } => "daemon_record_doorbell",
            Self::DaemonEscalate { .. } => "daemon_escalate",
        }
    }

    /// Pure queries: they change no records, so `apply` writes no audit row for them.
    /// UI mods poll `status`, and auditing every poll would bury real mutations.
    pub const fn is_read_only(&self) -> bool {
        matches!(
            self,
            Self::Status
                | Self::SeatList { .. }
                | Self::SeatShow { .. }
                | Self::TaskList { .. }
                | Self::TaskShow { .. }
                | Self::GateList { .. }
                | Self::BulletinList { .. }
                | Self::FindingList
                | Self::PendingList
                | Self::AuditLog { .. }
                | Self::InboxRead { peek: true, .. }
        )
    }
}

/// Envelope wrapping an `Op` with optional team target and idempotency key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequestEnvelope {
    pub request_id: Option<String>,
    pub team: Option<String>,
    pub op: Op,
}

impl RequestEnvelope {
    pub fn new(op: Op) -> Self {
        Self {
            request_id: None,
            team: None,
            op,
        }
    }

    pub fn with_team(mut self, team: impl Into<String>) -> Self {
        self.team = Some(team.into());
        self
    }

    pub fn with_request_id(mut self, request_id: impl Into<String>) -> Self {
        self.request_id = Some(request_id.into());
        self
    }
}

/// Outcome of verifying a spawned seat's active model against `--model`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelCheck {
    pub requested: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed: Option<String>,
    pub status: ModelCheckStatus,
}

/// Whether the launched terminal's first screen confirmed the requested model.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelCheckStatus {
    Verified,
    Mismatch,
    Unverified,
}

/// Structured result payload inside a `Receipt`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum ReceiptData {
    TeamStatus(Box<TeamProjection>),
    SpawnPrepared {
        seat: Box<Seat>,
        task: Option<Box<Task>>,
        dispatch: Option<Box<Dispatch>>,
        warm_reuse: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model_check: Option<ModelCheck>,
    },
    Seat(Box<Seat>),
    Seats(Vec<Seat>),
    Dispatch(Box<Dispatch>),
    Task(Box<Task>),
    Tasks(Vec<Task>),
    Inbox(Vec<InboxItem>),
    Sent {
        recipients: Vec<String>,
        item_ids: Vec<String>,
    },
    Gate(Box<Gate>),
    Gates(Vec<Gate>),
    Post(Box<Post>),
    Posts(Vec<Post>),
    Finding(Box<Finding>),
    Findings(Vec<Finding>),
    Audit(Vec<AuditRow>),
    Doorbell(Doorbell),
    DoneResult {
        task: Box<Task>,
        dispatch: Option<Box<Dispatch>>,
        unblocked_task_ids: Vec<String>,
    },
    VerdictResult {
        task: Box<Task>,
        gate: Option<Box<Gate>>,
        unblocked_task_ids: Vec<String>,
        escalated: bool,
    },
    ArchiveResult {
        archived_count: usize,
        ids: Vec<String>,
    },
    LandResult {
        task: Box<Task>,
        commit_sha: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reviewed_commit_sha: Option<String>,
        base_branch: String,
        pushed: bool,
        gates: Vec<GateRun>,
        post_id: String,
        unblocked_task_ids: Vec<String>,
    },
}

/// Actionable receipt returned by every `Store::apply` transaction.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Receipt {
    pub request_id: Option<String>,
    pub team_id: String,
    /// Resolved team name for clear human/JSON confirmation on multi-team setups (#21).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub team_name: Option<String>,
    pub actor: String,
    pub next: Option<String>,
    pub failed_stage: Option<String>,
    pub data: ReceiptData,
}
