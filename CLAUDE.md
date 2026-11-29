# CLAUDE.md: Agent Arena handoff

Read this file first, then `DESIGN.md` (requirements, design and the phased task plan).
If they disagree, `DESIGN.md` wins on *what* to build and this file wins on *how* to work.

## What this is

A single-binary Rust runtime that runs an "organisation" of LLM agents. A human gives a goal to a
root supervisor, which plans, spawns workers, has their output reviewed by agents on other model
families, and pauses for human approval at critical decisions. Models run locally through Ollama's
OpenAI-compatible API on Greg's Mac.

## Current state (2026-11-29)

- The repo is a fresh `cargo new` binary crate `agent_arena` (edition 2024) with a hello-world `src/main.rs`.
  `DESIGN.md` and this file are committed (`Initial setup with Claude`).
- Nothing from `DESIGN.md` is implemented yet. **Next: Phase 0** (bottom of this file).

## How Greg wants to work

- **Learning project, built fast.** Write the orchestration core from scratch: actors, bus, scheduler,
  gate, event log, review loop. Do not add agent or LLM frameworks (rig, autoagents, langchain-rust,
  async-openai, …); the OpenAI client is our own small structs on `reqwest`. Commodity crates are fine.
- **Use only the dependencies listed** in DESIGN.md, under "Workspace layout and dependencies". Ask before adding others.
- **Work in thin end-to-end slices.** Every phase ends in a demo that runs. At each phase's "Done when",
  stop, show Greg how to run the demo, and wait for his go-ahead before starting the next phase.
- **Assume an expert reader.** Greg is a senior Rust engineer (Tokio, Rocket) and a security champion, so skip
  Rust basics. Do briefly explain design choices specific to agents and LLMs (in commit messages or notes).
- **Git:** one branch per phase (`phase-0-skeleton`, `phase-1-gate`, …), small focused commits.
  Don't push or open PRs unless asked.

## Decisions settled in planning (not all are obvious from DESIGN.md)

- **Serialised first.** One LLM slot (`Semaphore(1)`), and Ollama keeps **one model loaded at a time**
  (`OLLAMA_MAX_LOADED_MODELS=1`, `OLLAMA_NUM_PARALLEL=1`). Swapping models costs a reload, so among
  calls of equal priority the scheduler serves the model that is already loaded, and reviews are batched.
  Concurrency must stay a config value (`[scheduler] slots`), not an architectural assumption.
- **Models (Greg prefers Gemma 4):**
  - Default (supervisor and workers): `gemma4:31b` (dense, better quality) or `gemma4:26b` (MoE, faster).
    The Phase 0 benchmark decides between them.
  - Reviewer: `qwen3.8:27b` (dense), a different family so it doesn't share the author's blind spots.
    `qwen3.6:35b` (MoE, much faster) is the fallback if 3.8 proves too slow in the benchmark.
  - Second reviewer for high-risk steps: `gpt-oss:20b`.
  - These tags are **unverified**: confirm with `ollama list` and keep them in `arena.toml`, never in code.
- **Hardware:** MacBook Pro 14", M5 Pro, 48 GB unified memory. The GPU can use about 37 GiB by default.
- **Approvals:** a CLI inbox until Phase 4.
- **Risk-based gating and review** as described in DESIGN.md (plan execution, final delivery, external
  side effects and budget increases are always gated).

## Invariants: never break these, and give each one a test

1. **The gate lives in code.** Gated actions run only through `execute_gated(action, &ApprovalToken)`. The token
   is bound to the blake3 hash of the exact action and is single-use. `ApprovalToken` can only be built inside
   `arena-hitl`: private fields, and no `Clone`, `Copy`, `Default` or `Deserialize`. Nothing an LLM outputs
   can produce a token or an `ApprovalResolved` event.
2. **Budgets** (tokens, steps, children, depth, revisions, deadlines) are checked by the runtime before
   every LLM call and every spawn, never left to the model.
3. **Write before acting.** An event is committed before its effect counts: `ToolInvoked` → execute → `ToolCompleted`.
   Resume replays the events in order.
4. **Typed LLM output.** Every reply is parsed with serde against a schema generated with `schemars`.
   On a parse failure, retry with the error at most twice, then fail the step.
5. **Sandboxed tools.** Tools work only inside `runs/<run_id>/workspace`, with paths canonicalised.
   `SideEffect::External` is always gated.
6. **Untrusted content.** Tool output and fetched content are labelled as untrusted data in prompts and can
   never widen permissions.

## Target layout

Convert the single crate into the workspace described in DESIGN.md:
`crates/{arena-core, arena-llm, arena-store, arena-tools, arena-hitl, arena-runtime, arena-cli}`.
The binary is called `arena` and lives in `arena-cli`; move `src/main.rs` there.
Dependencies point inward: `core` ← `llm`, `store`, `tools` ← `hitl` ← `runtime` ← `cli`.
`arena-core` does no IO.

## Commands

```sh
cargo build --workspace
cargo test --workspace                 # must pass WITHOUT Ollama running (use MockBackend)
cargo test --workspace -- --ignored    # tests that need a real model; run only when Ollama is up
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all
```

## Environment notes

- Ollama runs on the **macOS host** at `http://localhost:11434/v1`. If you're in a VM or sandbox, localhost may not
  reach the host. Take the base URL from `arena.toml`, overridable by the `ARENA_LLM_BASE_URL` env var.
  Never hard-code it.
- Structured output: try `response_format: {type: "json_schema", …}` on `/v1/chat/completions` first.
  If the installed Ollama ignores it, fall back to the native `/api/chat` with `format: <schema>`.
  Record what works as the model's `json_schema` capability flag.
- Gemma 4 has a step-by-step "thinking" mode. Benchmark structured output with it off and on.
- `runs/` and `*.db` belong in `.gitignore`.

## Phase 0: start here

Goal: any goal string turns into a valid `Plan` struct from the local model.

1. Create a `phase-0-skeleton` branch.
2. Set up the Cargo workspace and the seven crates (stubs are fine except the ones below). Set up `tracing-subscriber` in the CLI.
3. `arena-core`: `Plan`, `PlanStep`, `Risk` (serde + schemars derives), plus the ID newtypes.
4. `arena-llm`: `ChatRequest` / `ChatResponse`, an `LlmBackend` trait, `OpenAiCompatible` (non-streaming) and
   `MockBackend`. Load the model registry from `arena.toml` (see the TOML example in DESIGN.md, "LLM backend and scheduler").
5. Structured-output helper: schema from `schemars` → request → serde parse → retry with the error (max 2).
6. `arena run "<goal>"` prints the parsed plan, pretty-printed.
7. `arena bench --models gemma4:31b,gemma4:26b,qwen3.8:27b,qwen3.6:35b --goals bench/goals.txt`: run about 20 goals through each
   model and report tokens/s, time to first token where available, and the share of plans that parsed. Greg picks
   the default model from this.

Then stop and hand the demo back to Greg. Phase 1 (the gate and the event log) is in DESIGN.md's task plan.

## Open questions for Greg (ask when they become relevant)

- What's the first real goal he'll give the system (code, research, …)? It decides the Phase 2 tools and the
  Phase 3 checks. Ask before Phase 2.
- The project name: "Agent Arena" is a working title, and crates use the `arena-` prefix.

## Diagrams

The architecture and lifecycle diagrams are Mermaid blocks in DESIGN.md.
