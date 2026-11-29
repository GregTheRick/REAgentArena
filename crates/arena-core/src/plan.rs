//! A supervisor's plan. The doc comments below end up in the JSON Schema the model sees.

use std::collections::{HashMap, HashSet};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
pub struct StepId(pub String);

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
pub struct ToolName(pub String);

/// The model's suggestion only. From Phase 2 code computes a floor it cannot go below.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "lowercase")]
pub enum Risk {
    Low,
    Medium,
    High,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Plan {
    /// Set by the runtime from the human's words, so the model cannot rewrite the goal.
    #[serde(default)]
    #[schemars(skip)]
    pub goal: String,
    /// Why the work is split this way.
    pub rationale: String,
    pub steps: Vec<PlanStep>,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PlanStep {
    /// Short unique identifier such as "s1".
    pub id: StepId,
    pub description: String,
    /// The kind of worker needed, for example "researcher".
    pub assignee_role: String,
    /// Checkable statements that are true when the step is done.
    pub acceptance_criteria: Vec<String>,
    /// Tools the step needs, chosen from the listed tools. May be empty.
    pub tools: Vec<ToolName>,
    pub risk: Risk,
    /// Ids of steps that must finish first.
    pub depends_on: Vec<StepId>,
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum PlanError {
    #[error("the plan has no steps")]
    Empty,
    #[error("step id {0:?} is used more than once")]
    DuplicateId(String),
    #[error("step {step:?} depends on {missing:?}, which is not a step")]
    MissingDependency { step: String, missing: String },
    #[error("the dependencies form a cycle involving steps {0:?}")]
    Cycle(Vec<String>),
    #[error("step {step:?} asks for unknown tool {tool:?}")]
    UnknownTool { step: String, tool: String },
}

impl Plan {
    /// Semantic checks that a JSON Schema cannot express.
    pub fn validate(&self, known_tools: &[&str]) -> Result<(), PlanError> {
        if self.steps.is_empty() {
            return Err(PlanError::Empty);
        }
        let mut ids = HashSet::new();
        for step in &self.steps {
            if !ids.insert(&step.id) {
                return Err(PlanError::DuplicateId(step.id.0.clone()));
            }
        }
        for step in &self.steps {
            if let Some(missing) = step.depends_on.iter().find(|d| !ids.contains(d)) {
                return Err(PlanError::MissingDependency {
                    step: step.id.0.clone(),
                    missing: missing.0.clone(),
                });
            }
            if let Some(tool) = step
                .tools
                .iter()
                .find(|t| !known_tools.contains(&t.0.as_str()))
            {
                return Err(PlanError::UnknownTool {
                    step: step.id.0.clone(),
                    tool: tool.0.clone(),
                });
            }
        }
        self.check_acyclic()
    }

    /// Kahn's algorithm: whatever cannot be scheduled is in, or behind, a cycle.
    fn check_acyclic(&self) -> Result<(), PlanError> {
        let mut pending: HashMap<&StepId, &[StepId]> = self
            .steps
            .iter()
            .map(|s| (&s.id, s.depends_on.as_slice()))
            .collect();
        while !pending.is_empty() {
            let ready: Vec<&StepId> = pending
                .iter()
                .filter(|(_, deps)| deps.iter().all(|d| !pending.contains_key(d)))
                .map(|(id, _)| *id)
                .collect();
            if ready.is_empty() {
                let mut stuck: Vec<String> = pending.keys().map(|id| id.0.clone()).collect();
                stuck.sort();
                return Err(PlanError::Cycle(stuck));
            }
            for id in ready {
                pending.remove(id);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn step(id: &str, deps: &[&str]) -> PlanStep {
        PlanStep {
            id: StepId(id.into()),
            description: "d".into(),
            assignee_role: "r".into(),
            acceptance_criteria: vec![],
            tools: vec![],
            risk: Risk::Low,
            depends_on: deps.iter().map(|d| StepId((*d).into())).collect(),
        }
    }

    fn plan(steps: Vec<PlanStep>) -> Plan {
        Plan {
            goal: "g".into(),
            rationale: "r".into(),
            steps,
        }
    }

    #[test]
    fn accepts_a_dag() {
        let p = plan(vec![
            step("a", &[]),
            step("b", &["a"]),
            step("c", &["a", "b"]),
        ]);
        assert_eq!(p.validate(&[]), Ok(()));
    }

    #[test]
    fn rejects_bad_structure() {
        assert_eq!(plan(vec![]).validate(&[]), Err(PlanError::Empty));
        assert_eq!(
            plan(vec![step("a", &[]), step("a", &[])]).validate(&[]),
            Err(PlanError::DuplicateId("a".into()))
        );
        assert!(matches!(
            plan(vec![step("a", &["x"])]).validate(&[]),
            Err(PlanError::MissingDependency { .. })
        ));
    }

    #[test]
    fn rejects_cycles_including_self_dependency() {
        for steps in [
            vec![step("a", &["a"])],
            vec![step("a", &["b"]), step("b", &["a"])],
        ] {
            assert!(matches!(
                plan(steps).validate(&[]),
                Err(PlanError::Cycle(_))
            ));
        }
    }

    #[test]
    fn rejects_unknown_tools() {
        let mut s = step("a", &[]);
        s.tools = vec![ToolName("shell".into())];
        assert!(matches!(
            plan(vec![s]).validate(&["read_file"]),
            Err(PlanError::UnknownTool { .. })
        ));
    }
}
