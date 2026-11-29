//! A run's state, folded from its events. Pure, so the gate's rules are testable without IO.
//! An event that does not fit the current state is refused, both when writing and when replaying.

use crate::{
    ApprovalId, ApprovalRequest, ArtifactId, Budget, BudgetKind, Decision, Event, GatedAction,
    Outcome, RunId,
};

/// Why the human sent a plan back.
#[derive(Clone, Debug)]
pub struct Feedback {
    pub plan: ArtifactId,
    pub text: String,
    pub rejected: bool,
}

#[derive(Clone, Debug)]
pub enum Phase {
    NeedPlan {
        feedback: Option<Feedback>,
    },
    PlanReady {
        plan: ArtifactId,
    },
    Waiting {
        request: ApprovalRequest,
    },
    Approved {
        id: ApprovalId,
        action: GatedAction,
    },
    /// The approval is used up. If the run is found here after a restart, the action may or may
    /// not have happened.
    Executing {
        id: ApprovalId,
    },
    Finished {
        outcome: Outcome,
    },
}

#[derive(Clone, Debug)]
pub struct RunState {
    pub id: RunId,
    pub goal: String,
    pub model: String,
    pub budget: Budget,
    /// Every proposed or edited plan, oldest first.
    pub plans: Vec<ArtifactId>,
    pub llm_calls: u32,
    pub tokens: u64,
    pub revisions: u32,
    pub phase: Phase,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum TransitionError {
    #[error("a run must begin with RunStarted")]
    NotStarted,
    #[error("{event} is not allowed while the run is {phase}")]
    Illegal {
        event: &'static str,
        phase: &'static str,
    },
    #[error("the approval request does not match the action it names")]
    WrongRequest,
    #[error("event refers to a different approval")]
    WrongApproval,
}

impl Phase {
    fn name(&self) -> &'static str {
        match self {
            Self::NeedPlan { .. } => "planning",
            Self::PlanReady { .. } => "holding an unsubmitted plan",
            Self::Waiting { .. } => "waiting for approval",
            Self::Approved { .. } => "approved",
            Self::Executing { .. } => "executing",
            Self::Finished { .. } => "finished",
        }
    }
}

impl RunState {
    pub fn replay(id: RunId, events: &[Event]) -> Result<Self, TransitionError> {
        let (first, rest) = events.split_first().ok_or(TransitionError::NotStarted)?;
        let mut state = Self::start(id, first)?;
        for event in rest {
            state.apply(event)?;
        }
        Ok(state)
    }

    pub fn start(id: RunId, event: &Event) -> Result<Self, TransitionError> {
        let Event::RunStarted {
            goal,
            model,
            budget,
        } = event
        else {
            return Err(TransitionError::NotStarted);
        };
        Ok(Self {
            id,
            goal: goal.clone(),
            model: model.clone(),
            budget: *budget,
            plans: Vec::new(),
            llm_calls: 0,
            tokens: 0,
            revisions: 0,
            phase: Phase::NeedPlan { feedback: None },
        })
    }

    /// The limit that forbids another LLM call, if any.
    pub fn exhausted(&self) -> Option<BudgetKind> {
        if self.llm_calls >= self.budget.max_llm_steps {
            Some(BudgetKind::LlmSteps)
        } else if self.tokens >= self.budget.max_tokens {
            Some(BudgetKind::Tokens)
        } else {
            None
        }
    }

    pub fn apply(&mut self, event: &Event) -> Result<(), TransitionError> {
        use Phase::*;
        let illegal = TransitionError::Illegal {
            event: event.kind(),
            phase: self.phase.name(),
        };
        if matches!(self.phase, Finished { .. }) {
            return Err(illegal);
        }
        match (event, &self.phase) {
            (
                Event::LlmCalled {
                    prompt_tokens,
                    completion_tokens,
                    ..
                },
                _,
            ) => {
                self.llm_calls += 1;
                self.tokens += prompt_tokens + completion_tokens;
            }
            (Event::BudgetExceeded { .. }, _) => {}
            (Event::PlanProposed { plan }, NeedPlan { .. }) => {
                self.plans.push(*plan);
                self.phase = PlanReady { plan: *plan };
            }
            (Event::ApprovalRequested(request), PlanReady { plan }) => {
                let expected = GatedAction::ExecutePlan { plan: *plan };
                if request.action != expected || request.action_hash != expected.hash(self.id) {
                    return Err(TransitionError::WrongRequest);
                }
                self.phase = Waiting {
                    request: request.clone(),
                };
            }
            (Event::ApprovalResolved { id, decision }, Waiting { request }) => {
                if *id != request.id {
                    return Err(TransitionError::WrongApproval);
                }
                let GatedAction::ExecutePlan { plan } = request.action;
                let id = *id;
                self.phase = match decision {
                    Decision::Approve => Approved {
                        id,
                        action: request.action.clone(),
                    },
                    Decision::ApproveWithEdits { action } => {
                        let GatedAction::ExecutePlan { plan: edited } = action;
                        self.plans.push(*edited);
                        Approved {
                            id,
                            action: action.clone(),
                        }
                    }
                    Decision::Reject { reason: text } | Decision::Comment { text } => {
                        self.revisions += 1;
                        NeedPlan {
                            feedback: Some(Feedback {
                                plan,
                                text: text.clone(),
                                rejected: matches!(decision, Decision::Reject { .. }),
                            }),
                        }
                    }
                };
            }
            (Event::ApprovalConsumed { id }, Approved { id: approved, .. }) => {
                if id != approved {
                    return Err(TransitionError::WrongApproval);
                }
                self.phase = Executing { id: *id };
            }
            // Success is only reachable through a consumed approval; failure from anywhere.
            (
                Event::RunFinished {
                    outcome: outcome @ Outcome::Completed { .. },
                },
                Executing { .. },
            )
            | (
                Event::RunFinished {
                    outcome: outcome @ Outcome::Failed { .. },
                },
                _,
            ) => {
                self.phase = Finished {
                    outcome: outcome.clone(),
                };
            }
            _ => return Err(illegal),
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ApprovalRequest;

    fn started() -> RunState {
        let event = Event::RunStarted {
            goal: "g".into(),
            model: "default".into(),
            budget: Budget {
                max_tokens: 100,
                max_llm_steps: 2,
                max_revisions: 1,
            },
        };
        RunState::start(RunId::generate(), &event).unwrap()
    }

    fn request(run: RunId, plan: ArtifactId) -> ApprovalRequest {
        let action = GatedAction::ExecutePlan { plan };
        ApprovalRequest {
            id: ApprovalId::generate(),
            action_hash: action.hash(run),
            action,
            summary: "s".into(),
        }
    }

    #[test]
    fn nothing_executes_or_completes_without_an_approval() {
        let mut state = started();
        let id = ApprovalId::generate();
        let done = Event::RunFinished {
            outcome: Outcome::Completed {
                summary: "s".into(),
            },
        };
        let consume = Event::ApprovalConsumed { id };
        let resolve = Event::ApprovalResolved {
            id,
            decision: Decision::Approve,
        };
        for event in [&done, &consume, &resolve] {
            assert!(state.apply(event).is_err(), "{}", event.kind());
        }
        state
            .apply(&Event::PlanProposed {
                plan: ArtifactId::of(b"p"),
            })
            .unwrap();
        assert!(state.apply(&done).is_err());
        assert!(state.apply(&consume).is_err());
    }

    #[test]
    fn a_request_must_be_bound_to_this_plan_and_run() {
        let mut state = started();
        let plan = ArtifactId::of(b"p");
        state.apply(&Event::PlanProposed { plan }).unwrap();
        for wrong in [
            request(RunId::generate(), plan),
            request(state.id, ArtifactId::of(b"other")),
        ] {
            assert_eq!(
                state.apply(&Event::ApprovalRequested(wrong)),
                Err(TransitionError::WrongRequest)
            );
        }
    }

    #[test]
    fn an_approval_is_resolved_and_consumed_once() {
        let mut state = started();
        let plan = ArtifactId::of(b"p");
        state.apply(&Event::PlanProposed { plan }).unwrap();
        let request = request(state.id, plan);
        let id = request.id;
        state.apply(&Event::ApprovalRequested(request)).unwrap();
        let resolve = Event::ApprovalResolved {
            id,
            decision: Decision::Approve,
        };
        state.apply(&resolve).unwrap();
        assert!(state.apply(&resolve).is_err());
        state.apply(&Event::ApprovalConsumed { id }).unwrap();
        assert!(state.apply(&Event::ApprovalConsumed { id }).is_err());
    }
}
