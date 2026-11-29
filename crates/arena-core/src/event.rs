//! The source of truth. Everything else is rebuilt by folding these in order.

use serde::{Deserialize, Serialize};

use crate::{ApprovalId, ApprovalRequest, ArtifactId, Decision};

/// Run-wide limits, fixed when the run starts so a later config edit cannot widen them.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct Budget {
    pub max_tokens: u64,
    pub max_llm_steps: u32,
    /// Plans the human may send back before the run fails.
    pub max_revisions: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum BudgetKind {
    Tokens,
    LlmSteps,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Outcome {
    Completed { summary: String },
    Failed { reason: String },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Event {
    RunStarted {
        goal: String,
        /// Entry in the model registry, so a resumed run uses the same one.
        model: String,
        budget: Budget,
    },
    /// One per call to the backend, including retries and failures.
    LlmCalled {
        prompt: ArtifactId,
        /// `None` if the call failed.
        response: Option<ArtifactId>,
        prompt_tokens: u64,
        completion_tokens: u64,
    },
    PlanProposed {
        plan: ArtifactId,
    },
    ApprovalRequested(ApprovalRequest),
    /// Written only by `arena-hitl`.
    ApprovalResolved {
        id: ApprovalId,
        decision: Decision,
    },
    /// Committed before the approved action runs.
    ApprovalConsumed {
        id: ApprovalId,
    },
    BudgetExceeded {
        limit: BudgetKind,
    },
    RunFinished {
        outcome: Outcome,
    },
}

impl Event {
    pub fn kind(&self) -> &'static str {
        match self {
            Self::RunStarted { .. } => "RunStarted",
            Self::LlmCalled { .. } => "LlmCalled",
            Self::PlanProposed { .. } => "PlanProposed",
            Self::ApprovalRequested(_) => "ApprovalRequested",
            Self::ApprovalResolved { .. } => "ApprovalResolved",
            Self::ApprovalConsumed { .. } => "ApprovalConsumed",
            Self::BudgetExceeded { .. } => "BudgetExceeded",
            Self::RunFinished { .. } => "RunFinished",
        }
    }

    pub fn approval_id(&self) -> Option<ApprovalId> {
        match self {
            Self::ApprovalRequested(request) => Some(request.id),
            Self::ApprovalResolved { id, .. } | Self::ApprovalConsumed { id } => Some(*id),
            _ => None,
        }
    }
}
