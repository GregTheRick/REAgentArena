//! Domain types shared by every crate. This crate does no IO.

mod event;
mod gate;
mod ids;
mod plan;
mod state;

pub use event::{Budget, BudgetKind, Event, Outcome};
pub use gate::{ApprovalRequest, Decision, GatedAction};
pub use ids::{ActionHash, AgentId, ApprovalId, ArtifactId, MessageId, RunId, TaskId};
pub use plan::{Plan, PlanError, PlanStep, Risk, StepId, ToolName};
pub use state::{Feedback, Phase, RunState, TransitionError};
