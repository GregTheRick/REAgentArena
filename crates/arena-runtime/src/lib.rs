//! Drives a run: what happens next follows from the event log alone, so a run killed at any
//! point continues from where the log says it was. Actors and the bus arrive in Phase 2.

mod gate;
mod planner;
mod recorded;

use arena_core::{
    ApprovalId, ApprovalRequest, ArtifactId, Budget, Event, GatedAction, Outcome, Phase, Plan,
    Risk, RunId,
};
use arena_llm::{LlmBackend, LlmError};
use arena_store::{Journal, Store, StoreError};
use arena_tools::BUILTIN_TOOLS;

pub use gate::execute_gated;
pub use planner::{Revision, plan_goal};

#[derive(Debug, thiserror::Error)]
pub enum RunError {
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error(transparent)]
    Gate(#[from] arena_hitl::GateError),
    #[error(transparent)]
    Llm(#[from] LlmError),
    #[error("stored plan is not readable: {0}")]
    Plan(#[from] serde_json::Error),
}

/// Where [`advance`] stopped.
#[derive(Debug)]
pub enum Status {
    /// The human has to decide. Nothing more happens until they do.
    Waiting {
        approval: ApprovalId,
    },
    Finished(Outcome),
    /// An approval was used but the action has no recorded result. It is not repeated.
    Uncertain {
        approval: ApprovalId,
    },
}

/// The checks every plan passes, whether a model or the human wrote it.
pub fn check_plan(plan: &Plan) -> Result<(), String> {
    let known: Vec<&str> = BUILTIN_TOOLS.iter().map(|(name, _)| *name).collect();
    plan.validate(&known).map_err(|e| e.to_string())
}

pub async fn load_plan(store: &Store, id: ArtifactId) -> Result<Plan, RunError> {
    Ok(serde_json::from_slice(&store.artifact(id).await?)?)
}

pub async fn start(
    store: &Store,
    goal: &str,
    model: &str,
    budget: Budget,
) -> Result<RunId, RunError> {
    let run = RunId::generate();
    let started = Event::RunStarted {
        goal: goal.to_owned(),
        model: model.to_owned(),
        budget,
    };
    Journal::create(store.clone(), run, started).await?;
    Ok(run)
}

/// Does everything that needs no human, then says why it stopped. Safe to call again at any time.
/// A transport error leaves the run where it was, to be resumed later.
pub async fn advance(
    store: &Store,
    backend: &dyn LlmBackend,
    run: RunId,
) -> Result<Status, RunError> {
    loop {
        // Reloaded each time: the approval inbox writes from another process.
        let mut journal = Journal::open(store.clone(), run).await?;
        match journal.state().phase.clone() {
            Phase::NeedPlan { feedback } => {
                let state = journal.state();
                if state.revisions > u32::from(state.budget.max_revisions) {
                    finish_failed(&mut journal, "the plan was sent back too many times").await?;
                    continue;
                }
                let goal = state.goal.clone();
                let previous = match &feedback {
                    Some(f) => Some(load_plan(store, f.plan).await?),
                    None => None,
                };
                let revision = feedback
                    .as_ref()
                    .zip(previous.as_ref())
                    .map(|(f, plan)| Revision {
                        previous: plan,
                        feedback: &f.text,
                        rejected: f.rejected,
                    });
                let result = {
                    let recorded = recorded::Recorded::new(backend, &mut journal);
                    plan_goal(&recorded, &goal, revision).await.0
                };
                match result {
                    Ok(plan) => {
                        let bytes = serde_json::to_vec_pretty(&plan)?;
                        let plan = store.put_artifact(&bytes).await?;
                        journal.record(Event::PlanProposed { plan }).await?;
                    }
                    Err(error @ (LlmError::Unparseable { .. } | LlmError::BudgetExhausted(_))) => {
                        finish_failed(&mut journal, &error.to_string()).await?
                    }
                    Err(error) => return Err(error.into()),
                }
            }
            Phase::PlanReady { plan } => {
                let summary = summarise(&load_plan(store, plan).await?);
                let action = GatedAction::ExecutePlan { plan };
                let request = ApprovalRequest {
                    id: ApprovalId::generate(),
                    action_hash: action.hash(run),
                    action,
                    summary,
                };
                journal.record(Event::ApprovalRequested(request)).await?;
            }
            Phase::Waiting { request } => {
                return Ok(Status::Waiting {
                    approval: request.id,
                });
            }
            Phase::Approved { id, action } => {
                let token = arena_hitl::mint(store, run, id).await?;
                execute_gated(&mut journal, action, token).await?;
            }
            Phase::Executing { id } => return Ok(Status::Uncertain { approval: id }),
            Phase::Finished { outcome } => return Ok(Status::Finished(outcome)),
        }
    }
}

async fn finish_failed(journal: &mut Journal, reason: &str) -> Result<(), StoreError> {
    let outcome = Outcome::Failed {
        reason: reason.to_owned(),
    };
    journal.record(Event::RunFinished { outcome }).await
}

fn summarise(plan: &Plan) -> String {
    let high = plan.steps.iter().filter(|s| s.risk == Risk::High).count();
    format!(
        "Execute a plan of {} steps ({high} marked high risk)",
        plan.steps.len()
    )
}

#[cfg(test)]
mod tests;
