mod bench;
mod display;
mod inbox;

use std::{path::PathBuf, time::Duration};

use anyhow::bail;
use arena_core::{Budget, Outcome, Phase, RunId};
use arena_llm::{Config, OpenAiCompatible};
use arena_runtime::Status;
use arena_store::{Journal, Store};
use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(name = "arena", version, about = "Run an organisation of LLM agents")]
struct Cli {
    /// Model registry and scheduler settings.
    #[arg(long, global = true, default_value = "arena.toml")]
    config: PathBuf,
    /// Event log and approvals. Keep it out of reach of tools and sandboxes.
    #[arg(long, global = true, default_value = "arena.db")]
    db: PathBuf,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Plan a goal, wait for your approval and continue.
    Run {
        goal: String,
        /// Entry in the model registry.
        #[arg(long, default_value = "default")]
        model: String,
    },
    /// Continue a run that was stopped or killed.
    Resume { run: RunId },
    /// Decide on what is waiting for you.
    Approvals {
        /// Only list; decide nothing.
        #[arg(long)]
        list: bool,
    },
    /// Compare models on how quickly and reliably they produce plans.
    Bench(bench::Args),
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "warn,arena=info".into()),
        )
        .with_writer(std::io::stderr)
        .init();

    let cli = Cli::parse();
    let config = Config::load(&cli.config)?;
    match cli.command {
        Command::Run { goal, model } => {
            // Fail on a bad model name before creating a run that cannot proceed.
            config.model(&model)?;
            let store = Store::open(&cli.db).await?;
            let limits = config.budget;
            let budget = Budget {
                max_tokens: limits.max_tokens,
                max_llm_steps: limits.max_llm_steps,
                max_revisions: limits.max_revisions,
            };
            let run = arena_runtime::start(&store, &goal, &model, budget).await?;
            println!("run {run}");
            drive(&config, &store, run).await
        }
        Command::Resume { run } => drive(&config, &Store::open(&cli.db).await?, run).await,
        Command::Approvals { list } => inbox::run(&Store::open(&cli.db).await?, list).await,
        Command::Bench(args) => bench::run(&config, args).await,
    }
}

/// Advances the run, polling while the human has not decided.
async fn drive(config: &Config, store: &Store, run: RunId) -> anyhow::Result<()> {
    let model = Journal::open(store.clone(), run)
        .await?
        .state()
        .model
        .clone();
    let backend = OpenAiCompatible::new(config.model(&model)?)?;
    let mut announced = None;
    loop {
        match arena_runtime::advance(store, &backend, run).await? {
            Status::Waiting { approval } => {
                if announced != Some(approval) {
                    announced = Some(approval);
                    println!(
                        "waiting for approval {approval}\n  decide in another terminal: arena \
                         approvals\n  stopping this process is safe: arena resume {run}"
                    );
                }
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
            Status::Finished(Outcome::Completed { summary }) => {
                print_plan(store, run).await?;
                println!("completed: {summary}");
                return Ok(());
            }
            Status::Finished(Outcome::Failed { reason }) => bail!("run failed: {reason}"),
            Status::Uncertain { approval } => bail!(
                "approval {approval} was used, but the log has no result for the action. It may \
                 or may not have happened, so it is not repeated."
            ),
        }
    }
}

async fn print_plan(store: &Store, run: RunId) -> anyhow::Result<()> {
    let journal = Journal::open(store.clone(), run).await?;
    let state = journal.state();
    if let (Phase::Finished { .. }, Some(plan)) = (&state.phase, state.plans.last()) {
        let plan = arena_runtime::load_plan(store, *plan).await?;
        println!("{}", display::safe(&serde_json::to_string_pretty(&plan)?));
    }
    Ok(())
}
