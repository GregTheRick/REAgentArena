mod bench;

use std::path::PathBuf;

use anyhow::Context;
use arena_llm::{Config, OpenAiCompatible};
use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(name = "arena", version, about = "Run an organisation of LLM agents")]
struct Cli {
    /// Model registry and scheduler settings.
    #[arg(long, global = true, default_value = "arena.toml")]
    config: PathBuf,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Turn a goal into a plan.
    Run {
        goal: String,
        /// Entry in the model registry.
        #[arg(long, default_value = "default")]
        model: String,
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
        Command::Run { goal, model } => run(&config, &model, &goal).await,
        Command::Bench(args) => bench::run(&config, args).await,
    }
}

async fn run(config: &Config, model: &str, goal: &str) -> anyhow::Result<()> {
    let model = config.model(model)?;
    tracing::info!(model = %model.model, "planning");
    let backend = OpenAiCompatible::new(model)?;
    let (plan, attempts) = arena_runtime::plan_goal(&backend, goal).await;
    tracing::info!(
        calls = attempts.calls,
        prompt_tokens = attempts.usage.prompt_tokens,
        completion_tokens = attempts.usage.completion_tokens,
        "model finished"
    );
    let plan = plan.context("planning failed")?;
    println!("{}", serde_json::to_string_pretty(&plan)?);
    Ok(())
}
