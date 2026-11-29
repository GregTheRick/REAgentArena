//! What needs a human, and what the human can answer.

use serde::{Deserialize, Serialize};

use crate::{ActionHash, ApprovalId, ArtifactId, RunId};

/// Actions that run only with an approval token. Later phases add more variants.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum GatedAction {
    ExecutePlan { plan: ArtifactId },
}

impl GatedAction {
    /// Covers everything that changes what the action does. The run is included so that an
    /// approval given in one run is worth nothing in another. Artifact ids are content hashes,
    /// so this pins the plan's bytes too.
    pub fn hash(&self, run: RunId) -> ActionHash {
        // Struct and variant order is fixed by the type, so this encoding is canonical.
        // A variant holding a map or free-form JSON must keep that property.
        let canonical = serde_json::to_vec(&(run, self)).expect("actions always serialise");
        ActionHash::derive(&canonical)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApprovalRequest {
    pub id: ApprovalId,
    pub action: GatedAction,
    pub action_hash: ActionHash,
    pub summary: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Decision {
    Approve,
    /// The human changed the action; the approval is bound to their version.
    ApproveWithEdits {
        action: GatedAction,
    },
    Reject {
        reason: String,
    },
    /// "Revise and ask again."
    Comment {
        text: String,
    },
}
