//! `arena bench`: the share of goals that become valid plans, and how fast.

use std::{path::PathBuf, time::Instant};

use anyhow::{Context, bail};
use arena_llm::{ChatRequest, Config, LlmBackend, Message, ModelConfig, OpenAiCompatible, Speaker};
use clap::ValueEnum;

#[derive(clap::Args)]
pub struct Args {
    /// Registry entries or model tags; tags reuse the `default` entry's settings.
    #[arg(long, value_delimiter = ',', required = true)]
    models: Vec<String>,
    /// One goal per line; blank lines and `#` comments are skipped.
    #[arg(long, default_value = "bench/goals.txt")]
    goals: PathBuf,
    #[arg(long, value_enum, default_value_t = Thinking::Off)]
    thinking: Thinking,
    /// Only use the first N goals.
    #[arg(long)]
    limit: Option<usize>,
}

#[derive(Clone, Copy, ValueEnum)]
enum Thinking {
    Off,
    On,
    Both,
}

#[derive(Default)]
struct Score {
    first_try: usize,
    retried: usize,
    failed: usize,
    seconds: f64,
    completion_tokens: u64,
    /// Only filled by streaming backends.
    first_token_seconds: f64,
    timed_goals: usize,
    generation_seconds: f64,
}

pub async fn run(config: &Config, args: Args) -> anyhow::Result<()> {
    let text = std::fs::read_to_string(&args.goals)
        .with_context(|| format!("cannot read {}", args.goals.display()))?;
    let goals: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .take(args.limit.unwrap_or(usize::MAX))
        .collect();
    if goals.is_empty() {
        bail!("no goals in {}", args.goals.display());
    }
    let modes: &[bool] = match args.thinking {
        Thinking::Off => &[false],
        Thinking::On => &[true],
        Thinking::Both => &[false, true],
    };

    let mut rows = Vec::new();
    for name in &args.models {
        for &thinking in modes {
            let mut model = resolve(config, name)?;
            model.thinking = thinking;
            let label = format!(
                "{} (thinking {})",
                model.model,
                if thinking { "on" } else { "off" }
            );
            match measure(model, &goals, &label).await {
                Ok(score) => rows.push(row(&label, &score, goals.len())),
                Err(error) => rows.push(format!("| {label} | skipped: {error:#} | | | | | |")),
            }
        }
    }

    println!(
        "| Model | First try | After retry | Failed | Seconds per goal | First token (s) | Output tokens/s |"
    );
    println!("| --- | --- | --- | --- | --- | --- | --- |");
    for row in rows {
        println!("{row}");
    }
    println!(
        "\n{} goals. With `stream = true`, tokens/s is measured from the first token; otherwise \
         it is over the whole call and the first-token time is n/a. Ollama caches the shared \
         prompt prefix, so first-token times after the first goal are lower than a cold call.",
        goals.len()
    );
    Ok(())
}

fn resolve(config: &Config, name: &str) -> anyhow::Result<ModelConfig> {
    if config.has_model(name) {
        return Ok(config.model(name)?);
    }
    let mut model = config.model("default")?;
    name.clone_into(&mut model.model);
    Ok(model)
}

async fn measure(model: ModelConfig, goals: &[&str], label: &str) -> anyhow::Result<Score> {
    let backend = OpenAiCompatible::new(model)?;
    // Load the model first so the reload is not charged to the first goal.
    eprintln!("{label}: loading");
    backend
        .chat(ChatRequest {
            messages: vec![Message::new(Speaker::User, "Say OK.")],
            schema: None,
        })
        .await?;

    let mut score = Score::default();
    for (index, goal) in goals.iter().enumerate() {
        let started = Instant::now();
        let (plan, attempts) = arena_runtime::plan_goal(&backend, goal, None).await;
        let seconds = started.elapsed().as_secs_f64();
        score.seconds += seconds;
        score.completion_tokens += attempts.usage.completion_tokens;
        score.generation_seconds += attempts.generation.as_secs_f64();
        let first_token = attempts.first_token.map(|t| t.as_secs_f64());
        if let Some(t) = first_token {
            score.first_token_seconds += t;
            score.timed_goals += 1;
        }
        let outcome = match plan {
            Ok(_) if attempts.calls == 1 => {
                score.first_try += 1;
                "ok".to_owned()
            }
            Ok(_) => {
                score.retried += 1;
                format!("ok after {} calls", attempts.calls)
            }
            Err(error) => {
                score.failed += 1;
                format!("failed: {error}")
            }
        };
        let first = first_token.map_or(String::new(), |t| format!(" (first token {t:.1}s)"));
        eprintln!(
            "{label}: {}/{} {seconds:.1}s{first} {outcome}",
            index + 1,
            goals.len()
        );
    }
    Ok(score)
}

fn row(label: &str, score: &Score, goals: usize) -> String {
    // Without streaming there is no first-token time, and the rate is over the whole call.
    let (first_token, rate_seconds) = if score.timed_goals == 0 {
        ("n/a".to_owned(), score.seconds)
    } else {
        let mean = score.first_token_seconds / score.timed_goals as f64;
        (format!("{mean:.2}"), score.generation_seconds)
    };
    format!(
        "| {label} | {} | {} | {} | {:.1} | {first_token} | {:.1} |",
        score.first_try,
        score.retried,
        score.failed,
        score.seconds / goals as f64,
        score.completion_tokens as f64 / rate_seconds.max(f64::EPSILON),
    )
}
