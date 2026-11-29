//! The human side of the gate: recording decisions and minting tokens from them.
//!
//! The type system stops a bug from skipping the gate. It is not the whole boundary: the token is
//! minted from rows in the database, so whoever can write the database, or run the approval CLI,
//! can approve. Neither may be reachable from a tool or a sandbox.
//!
//! A token cannot be built outside this crate:
//!
//! ```compile_fail
//! let token = arena_hitl::ApprovalToken {
//!     run: arena_core::RunId::generate(),
//!     approval: arena_core::ApprovalId::generate(),
//!     action_hash: todo!(),
//! };
//! ```
//!
//! nor copied:
//!
//! ```compile_fail
//! fn twice(token: arena_hitl::ApprovalToken) {
//!     let copy = token.clone();
//! }
//! ```
//!
//! and redeeming it uses it up:
//!
//! ```compile_fail
//! async fn twice(
//!     token: arena_hitl::ApprovalToken,
//!     journal: &mut arena_store::Journal,
//!     action: &arena_core::GatedAction,
//! ) {
//!     token.redeem(journal, action).await.ok();
//!     token.redeem(journal, action).await.ok();
//! }
//! ```

use arena_core::{
    ActionHash, ApprovalId, ApprovalRequest, Decision, Event, GatedAction, Phase, Plan, RunId,
};
use arena_store::{Journal, Store, StoreError};

#[derive(Debug, thiserror::Error)]
pub enum GateError {
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error("run {0} has no approval waiting for that decision")]
    NotWaiting(RunId),
    #[error("there is no unused approval with that id")]
    NotApproved,
    #[error("the action is not the one that was approved")]
    WrongAction,
    #[error("the edited action does not name a readable plan")]
    BadEdit,
}

/// Permission to run one action, once. No `Clone`, `Copy`, `Default` or `Deserialize`.
#[derive(Debug)]
pub struct ApprovalToken {
    run: RunId,
    approval: ApprovalId,
    action_hash: ActionHash,
}

#[derive(Debug)]
pub struct Pending {
    pub run: RunId,
    /// Events seen when this was read; a decision is refused if the run has moved on since.
    pub version: usize,
    pub goal: String,
    pub tokens_used: u64,
    pub llm_calls: u32,
    /// The plan this one replaces, for a diff.
    pub previous_plan: Option<arena_core::ArtifactId>,
    pub request: ApprovalRequest,
}

/// Every approval waiting for the human, oldest run first.
pub async fn pending(store: &Store) -> Result<Vec<Pending>, GateError> {
    let mut waiting = Vec::new();
    for run in store.runs().await? {
        let journal = Journal::open(store.clone(), run).await?;
        let state = journal.state();
        if let Phase::Waiting { request } = &state.phase {
            waiting.push(Pending {
                run,
                version: journal.version(),
                goal: state.goal.clone(),
                tokens_used: state.tokens,
                llm_calls: state.llm_calls,
                previous_plan: state.plans.iter().rev().nth(1).copied(),
                request: request.clone(),
            });
        }
    }
    Ok(waiting)
}

/// Records what the human decided. Only the approval inbox should call this.
pub async fn resolve(store: &Store, seen: &Pending, decision: Decision) -> Result<(), GateError> {
    let mut journal = Journal::open(store.clone(), seen.run).await?;
    let same = matches!(&journal.state().phase,
        Phase::Waiting { request } if request.id == seen.request.id);
    if !same || journal.version() != seen.version {
        return Err(GateError::NotWaiting(seen.run));
    }
    if let Decision::ApproveWithEdits { action } = &decision {
        let GatedAction::ExecutePlan { plan } = action;
        serde_json::from_slice::<Plan>(&store.artifact(*plan).await?)
            .map_err(|_| GateError::BadEdit)?;
    }
    journal
        .record(Event::ApprovalResolved {
            id: seen.request.id,
            decision,
        })
        .await?;
    Ok(())
}

/// Mints a token if, according to the log itself, the human approved and nobody has used it.
pub async fn mint(
    store: &Store,
    run: RunId,
    approval: ApprovalId,
) -> Result<ApprovalToken, GateError> {
    let journal = Journal::open(store.clone(), run).await?;
    match &journal.state().phase {
        Phase::Approved { id, action } if *id == approval => Ok(ApprovalToken {
            run,
            approval,
            action_hash: action.hash(run),
        }),
        _ => Err(GateError::NotApproved),
    }
}

/// Proof that an approval was consumed, and for which action.
#[derive(Debug)]
pub struct Redeemed {
    action: GatedAction,
}

impl Redeemed {
    pub fn action(&self) -> &GatedAction {
        &self.action
    }
}

impl ApprovalToken {
    /// Uses the token up. `ApprovalConsumed` is committed before this returns, so the caller acts
    /// only after the log says the approval is spent.
    pub async fn redeem(
        self,
        journal: &mut Journal,
        action: &GatedAction,
    ) -> Result<Redeemed, GateError> {
        if journal.state().id != self.run || action.hash(self.run) != self.action_hash {
            return Err(GateError::WrongAction);
        }
        if !matches!(journal.state().phase, Phase::Approved { id, .. } if id == self.approval) {
            return Err(GateError::NotApproved);
        }
        journal
            .record(Event::ApprovalConsumed { id: self.approval })
            .await?;
        Ok(Redeemed {
            action: action.clone(),
        })
    }
}

#[cfg(test)]
mod tests {
    use arena_core::{ArtifactId, Budget};

    use super::*;

    struct Fixture {
        store: Store,
        path: std::path::PathBuf,
        run: RunId,
        action: GatedAction,
        approval: ApprovalId,
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.path);
        }
    }

    /// A run that is waiting for approval of a plan.
    async fn waiting() -> Fixture {
        let path = std::env::temp_dir().join(format!("arena-hitl-{}.db", RunId::generate()));
        let store = Store::open(&path).await.unwrap();
        let run = RunId::generate();
        let started = Event::RunStarted {
            goal: "g".into(),
            model: "default".into(),
            budget: Budget {
                max_tokens: 1,
                max_llm_steps: 1,
                max_revisions: 1,
            },
        };
        let mut journal = Journal::create(store.clone(), run, started).await.unwrap();
        let plan = store.put_artifact(b"plan").await.unwrap();
        journal.record(Event::PlanProposed { plan }).await.unwrap();
        let action = GatedAction::ExecutePlan { plan };
        let approval = ApprovalId::generate();
        journal
            .record(Event::ApprovalRequested(ApprovalRequest {
                id: approval,
                action_hash: action.hash(run),
                action: action.clone(),
                summary: "s".into(),
            }))
            .await
            .unwrap();
        Fixture {
            store,
            path,
            run,
            action,
            approval,
        }
    }

    async fn decide(f: &Fixture, decision: Decision) {
        let seen = pending(&f.store).await.unwrap().remove(0);
        resolve(&f.store, &seen, decision).await.unwrap();
    }

    async fn journal(f: &Fixture) -> Journal {
        Journal::open(f.store.clone(), f.run).await.unwrap()
    }

    #[tokio::test]
    async fn no_token_without_an_approval() {
        let f = waiting().await;
        let minted = mint(&f.store, f.run, f.approval).await;
        assert!(matches!(minted, Err(GateError::NotApproved)));
        decide(&f, Decision::Comment { text: "no".into() }).await;
        let minted = mint(&f.store, f.run, f.approval).await;
        assert!(matches!(minted, Err(GateError::NotApproved)));
    }

    #[tokio::test]
    async fn a_token_is_bound_to_the_approved_action() {
        let f = waiting().await;
        decide(&f, Decision::Approve).await;
        let token = mint(&f.store, f.run, f.approval).await.unwrap();
        let other = GatedAction::ExecutePlan {
            plan: ArtifactId::of(b"swapped"),
        };
        let result = token.redeem(&mut journal(&f).await, &other).await;
        assert!(matches!(result, Err(GateError::WrongAction)));
    }

    #[tokio::test]
    async fn a_consumed_approval_stays_consumed_after_restart() {
        let f = waiting().await;
        decide(&f, Decision::Approve).await;
        let first = mint(&f.store, f.run, f.approval).await.unwrap();
        // A second token minted before either is used must not work either.
        let second = mint(&f.store, f.run, f.approval).await.unwrap();
        let mut stale = journal(&f).await;
        first
            .redeem(&mut journal(&f).await, &f.action)
            .await
            .unwrap();

        assert!(second.redeem(&mut stale, &f.action).await.is_err());
        let reopened = Store::open(&f.path).await.unwrap();
        let minted = mint(&reopened, f.run, f.approval).await;
        assert!(matches!(minted, Err(GateError::NotApproved)));
    }

    #[tokio::test]
    async fn a_decision_on_a_stale_view_is_refused() {
        let f = waiting().await;
        let seen = pending(&f.store).await.unwrap().remove(0);
        resolve(&f.store, &seen, Decision::Approve).await.unwrap();
        let again = resolve(&f.store, &seen, Decision::Approve).await;
        assert!(matches!(again, Err(GateError::NotWaiting(_))));
    }
}
