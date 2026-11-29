//! The supervisor's planning call.

use arena_core::Plan;
use arena_llm::{Attempts, LlmBackend, LlmError, Message, Speaker, structured};
use arena_tools::BUILTIN_TOOLS;

const ROLE: &str = "You are the supervisor of a team of agents. Break the goal into a short plan \
of narrow steps, usually two to six. Each step is done by one worker and has acceptance criteria \
that can be checked. Plan only; do not do the work. Mark a step high risk if a mistake in it \
would be costly or hard to undo.";

pub async fn plan_goal(backend: &dyn LlmBackend, goal: &str) -> (Result<Plan, LlmError>, Attempts) {
    let tools: Vec<String> = BUILTIN_TOOLS
        .iter()
        .map(|(name, about)| format!("- {name}: {about}"))
        .collect();
    let messages = vec![
        Message::new(
            Speaker::System,
            format!("{ROLE}\n\nTools:\n{}", tools.join("\n")),
        ),
        Message::new(Speaker::User, format!("Goal: {goal}")),
    ];
    let known: Vec<&str> = BUILTIN_TOOLS.iter().map(|(name, _)| *name).collect();
    let (result, attempts) = structured(backend, messages, |plan: &Plan| {
        plan.validate(&known).map_err(|e| e.to_string())
    })
    .await;
    let result = result.map(|mut plan| {
        goal.clone_into(&mut plan.goal);
        plan
    });
    (result, attempts)
}

#[cfg(test)]
mod tests {
    use arena_llm::MockBackend;

    use super::*;

    fn reply(tool: &str) -> String {
        format!(
            r#"{{"rationale":"r","steps":[{{"id":"s1","description":"d","assignee_role":"w",
            "acceptance_criteria":["c"],"tools":["{tool}"],"risk":"low","depends_on":[]}}]}}"#
        )
    }

    #[tokio::test]
    async fn invalid_plans_are_retried_and_the_goal_is_the_humans() {
        let mock = MockBackend::new([reply("shell"), reply("note")]);
        let (plan, attempts) = plan_goal(&mock, "the real goal").await;
        assert_eq!(plan.unwrap().goal, "the real goal");
        assert_eq!(attempts.calls, 2);
    }

    #[tokio::test]
    async fn a_model_supplied_goal_is_overwritten() {
        let mock = MockBackend::new([reply("note").replacen('{', r#"{"goal":"other","#, 1)]);
        let (plan, _) = plan_goal(&mock, "mine").await;
        assert_eq!(plan.unwrap().goal, "mine");
    }
}
