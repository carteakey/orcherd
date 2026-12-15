//! Orcherd core domain types, SQLite WAL store, and transactional `apply()` engine.

pub mod apply;
pub mod budget;
pub mod error;
pub mod schema;
pub mod store;
pub(crate) mod submissions;
pub mod templates;
pub mod types;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_lifecycle;
#[cfg(test)]
mod tests_supervise;
#[cfg(test)]
mod tests_tasks;
#[cfg(test)]
mod tests_team;
#[cfg(test)]
mod tests_review_spawn;
#[cfg(test)]
mod tests_review_enforcement;
#[cfg(test)]
mod tests_approval_binding;
#[cfg(test)]
mod tests_concurrency;
#[cfg(test)]
mod tests_deps_reopen;

pub use apply::{apply, apply_with_replay};
pub use budget::render_task_brief;
pub use error::{Error, Result};
pub use schema::{SCHEMA_VERSION, init_schema, read_user_version};
pub use store::{Store, format_doorbell};
pub use templates::{SeatTemplate, template_seats};
pub use types::{
    Actor, Address, AuditRow, BudgetOverrun, Confidence, DEFAULT_SEAT_WIP_LIMIT, Dispatch,
    DispatchState, DoneOutcome, Doorbell, DoorbellOutcome, Finding, Gate, GateKind, GateRun,
    GateStatus, InboxItem, InboxKind, ModelCheck, ModelCheckStatus, Op, Post, PostKind, Receipt,
    ReceiptData, RequestEnvelope, Seat, SeatRole, Task, TaskPriority, TaskStatus, TaskSubmission,
    Team, TeamProjection, TemplateKind, VerdictKind,
};
