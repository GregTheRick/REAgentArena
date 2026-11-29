//! `arena approvals`. Interactive only, on purpose: there is no flag that approves, so a script
//! or a tool with a shell cannot approve in one line.

use std::{io::IsTerminal, process::Command};

use anyhow::{Context, bail};
use arena_core::{ApprovalId, Decision, GatedAction, Plan};
use arena_hitl::Pending;
use arena_store::Store;
use inquire::{Confirm, InquireError, Select, Text};

use crate::display;

const SKIP: &str = "Skip (decide later)";
const APPROVE: &str = "Approve";
const EDIT: &str = "Edit, then approve";
const COMMENT: &str = "Comment and ask for a new version";
const REJECT: &str = "Reject with a reason";

pub async fn run(store: &Store, list_only: bool) -> anyhow::Result<()> {
    let pending = arena_hitl::pending(store).await?;
    if pending.is_empty() {
        println!("Nothing is waiting for approval.");
        return Ok(());
    }
    if list_only {
        for item in &pending {
            println!("{}", headline(item));
        }
        return Ok(());
    }
    if !std::io::stdin().is_terminal() {
        bail!("approving needs an interactive terminal");
    }
    for item in &pending {
        println!();
        match decide(store, item).await {
            Ok(()) => {}
            // Esc or Ctrl-C leaves the request pending.
            Err(error)
                if matches!(
                    error.downcast_ref::<InquireError>(),
                    Some(InquireError::OperationCanceled | InquireError::OperationInterrupted)
                ) =>
            {
                break;
            }
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

fn headline(item: &Pending) -> String {
    let id: ApprovalId = item.request.id;
    display::safe(&format!(
        "{id}  run {}  {}  goal: {}",
        item.run, item.request.summary, item.goal
    ))
}

async fn pretty(store: &Store, id: arena_core::ArtifactId) -> anyhow::Result<String> {
    let plan = arena_runtime::load_plan(store, id).await?;
    Ok(serde_json::to_string_pretty(&plan)?)
}

async fn decide(store: &Store, item: &Pending) -> anyhow::Result<()> {
    let GatedAction::ExecutePlan { plan } = item.request.action;
    let text = pretty(store, plan).await?;
    println!("{}", headline(item));
    println!(
        "used so far: {} tokens in {} model calls; action hash {}",
        item.tokens_used, item.llm_calls, item.request.action_hash
    );
    println!("{}", display::safe(&text));
    if let Some(previous) = item.previous_plan {
        let previous = pretty(store, previous).await?;
        println!("Changes since the previous version:");
        println!("{}", display::safe(&display::diff(&previous, &text)));
    }

    // Skip comes first, so pressing Enter never approves.
    let choice = Select::new("Decision:", vec![SKIP, APPROVE, EDIT, COMMENT, REJECT]).prompt()?;
    let decision = match choice {
        APPROVE => Decision::Approve,
        EDIT => match edit(&text, &item.goal)? {
            Some(plan) => {
                let bytes = serde_json::to_vec_pretty(&plan)?;
                let plan = store.put_artifact(&bytes).await?;
                Decision::ApproveWithEdits {
                    action: GatedAction::ExecutePlan { plan },
                }
            }
            None => return Ok(()),
        },
        COMMENT => Decision::Comment {
            text: required("Comment:")?,
        },
        REJECT => Decision::Reject {
            reason: required("Reason:")?,
        },
        _ => return Ok(()),
    };
    arena_hitl::resolve(store, item, decision).await?;
    println!("Recorded.");
    Ok(())
}

fn required(question: &str) -> anyhow::Result<String> {
    loop {
        let answer = Text::new(question).prompt()?;
        if !answer.trim().is_empty() {
            return Ok(answer);
        }
    }
}

/// Opens the plan in `$EDITOR`. `None` means the human gave up; the request stays pending.
fn edit(original: &str, goal: &str) -> anyhow::Result<Option<Plan>> {
    let path = std::env::temp_dir().join(format!("arena-plan-{}.json", ApprovalId::generate()));
    let mut file = std::fs::OpenOptions::new();
    file.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut file, 0o600);
    std::io::Write::write_all(&mut file.open(&path)?, original.as_bytes())?;
    let result = edit_file(&path, original, goal);
    let _ = std::fs::remove_file(&path);
    result
}

fn edit_file(path: &std::path::Path, original: &str, goal: &str) -> anyhow::Result<Option<Plan>> {
    let editor = std::env::var("EDITOR").unwrap_or_else(|_| "vi".into());
    // Split on spaces for things like `code --wait`; no shell is involved.
    let mut words = editor.split_whitespace();
    let program = words.next().context("EDITOR is empty")?;
    let args: Vec<&str> = words.collect();
    loop {
        let status = Command::new(program)
            .args(&args)
            .arg(path)
            .status()
            .with_context(|| format!("cannot start editor {program:?}"))?;
        if !status.success() {
            bail!("editor exited with {status}");
        }
        let edited = std::fs::read_to_string(path)?;
        let checked = serde_json::from_str::<Plan>(&edited)
            .map_err(|e| e.to_string())
            .and_then(|mut plan| {
                goal.clone_into(&mut plan.goal);
                arena_runtime::check_plan(&plan).map(|()| plan)
            });
        match checked {
            Ok(plan) => {
                let new = serde_json::to_string_pretty(&plan)?;
                println!("{}", display::safe(&display::diff(original, &new)));
                let yes = Confirm::new("Approve this edited plan?")
                    .with_default(false)
                    .prompt()?;
                return Ok(yes.then_some(plan));
            }
            Err(error) => {
                println!("Not a valid plan: {}", display::safe(&error));
                if !Confirm::new("Edit again?").with_default(true).prompt()? {
                    return Ok(None);
                }
            }
        }
    }
}
