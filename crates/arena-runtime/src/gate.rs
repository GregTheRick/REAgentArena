//! The only place a gated action is carried out.

use arena_core::{Event, GatedAction, Outcome, Plan};
use arena_hitl::ApprovalToken;
use arena_store::Journal;

use crate::{RunError, check_plan, finish_failed};

/// Takes the token by value: it is spent here, and recorded as spent before anything happens.
pub async fn execute_gated(
    journal: &mut Journal,
    action: GatedAction,
    token: ApprovalToken,
) -> Result<(), RunError> {
    let redeemed = token.redeem(journal, &action).await?;
    match redeemed.action() {
        GatedAction::ExecutePlan { plan } => {
            let bytes = journal.store().artifact(*plan).await?;
            let plan: Plan = serde_json::from_slice(&bytes)?;
            // An edited plan reaches this point without ever passing through the model's checks.
            if let Err(reason) = check_plan(&plan) {
                finish_failed(journal, &format!("approved plan is invalid: {reason}")).await?;
                return Ok(());
            }
            // Phase 2 replaces this with workers carrying out the steps.
            let summary = format!(
                "plan of {} steps approved; nothing executes it until Phase 2",
                plan.steps.len()
            );
            let outcome = Outcome::Completed { summary };
            journal.record(Event::RunFinished { outcome }).await?;
        }
    }
    Ok(())
}
