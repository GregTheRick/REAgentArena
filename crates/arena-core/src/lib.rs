//! Domain types shared by every crate. This crate does no IO.

mod ids;
mod plan;

pub use ids::{AgentId, ApprovalId, ArtifactId, MessageId, RunId, TaskId};
pub use plan::{Plan, PlanError, PlanStep, Risk, StepId, ToolName};
