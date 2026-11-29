# CLAUDE.md: Agent Arena handoff

Read this file first, then `DESIGN.md` (requirements, design and the phased task plan).
If they disagree, `DESIGN.md` wins on *what* to build and this file wins on *how* to work.

## What this is

A single-binary Rust runtime that runs an "organisation" of LLM agents. A human gives a goal to a
root supervisor, which plans, spawns workers, has their output reviewed by agents on other model
families, and pauses for human approval at critical decisions. Models run locally through Ollama's
OpenAI-compatible API on Greg's Mac.

## Current state (2026-11-29)

- The design was vetted on 2026-11-29: approval token, tool policy and sandboxing sections were revised.
- Phase 0 is built: the seven-crate workspace, `arena run` and `arena bench`.
  The default model is chosen.
- Phase 1 is built: event log, approval inbox, single-use tokens, revise loop and resume. `GatedAction` has only
  `ExecutePlan`; other variants and events arrive with the phases that need them. Executing an approved plan is a
  stub until Phase 2. **Next:** Greg reviews the demo, then Phase 2 (ask for the first real goal first).

## How Greg wants to work

- **Learning project, built fast.** Write the orchestration core from scratch: actors, bus, scheduler,
  gate, event log, review loop. Do not add agent or LLM frameworks (rig, autoagents, langchain-rust,
  async-openai, …); the OpenAI client is our own small structs on `reqwest`. Commodity crates are fine.
- **Use only the dependencies listed** in DESIGN.md, under "Workspace layout and dependencies". Ask before adding others.
- **Work in thin end-to-end slices.** Every phase ends in a demo that runs. At each phase's "Done when",
  stop, show Greg how to run the demo, and wait for his go-ahead before starting the next phase.
- **Assume an expert reader.** Greg is a senior Rust engineer (Tokio, Rocket) and a security champion, so skip
  Rust basics. Do briefly explain design choices specific to agents and LLMs (in commit messages or notes).
- **Git:** for now, work on the current branch (`greg/phase0`); don't create others. Small focused commits.
  Don't push or open PRs unless asked.

## Decisions settled in planning (not all are obvious from DESIGN.md)

- **Thinking:** don't force interleaved thinking. Keep thoughts between tool calls; stay on the chat API, not raw mode.
- **Actors.** This is meant to be a proper agent toolkit: agents are actors with their own mailboxes.
- **MCP** tools are ordinary external tools behind the `Tool` trait, with the same policy and containment.
- **Serialised first.** One LLM slot (`Semaphore(1)`), and Ollama keeps **one model loaded at a time**
  (`OLLAMA_MAX_LOADED_MODELS=1`, `OLLAMA_NUM_PARALLEL=1`). Swapping models costs a reload, so among
  calls of equal priority the scheduler serves the model that is already loaded, and reviews are batched.
  Concurrency must stay a config value (`[scheduler] slots`), not an architectural assumption.
- **Models (Greg prefers Gemma 4):**
  - Default (supervisor and workers): `gemma4:31b` (dense). Greg chose it on 2026-11-29 after the Phase 0
    benchmark, although `gemma4:26b` was about three times faster.
  - Reviewer: `qwen3.8:27b` (dense), a different family so it doesn't share the author's blind spots.
    `qwen3.6:35b` (MoE, much faster) is the fallback if 3.8 proves too slow in the benchmark.
  - Second reviewer for high-risk steps: `gpt-oss:20b`.
  - These tags exist in the Ollama library (checked 2026-11-29). Keep them in `arena.toml`, never in code.
- **Hardware:** MacBook Pro 14", M5 Pro, 48 GB unified memory. The GPU can use about 37 GiB by default.
- **Approvals:** a CLI inbox until Phase 4.
- **Risk-based gating and review** as described in DESIGN.md (plan execution, final delivery, irreversible
  external effects and budget increases are always gated).
- **Contain, don't predict.** Never rely on analysing what code will do. Anything that executes code
  (including `cargo check`) waits until the `Sandbox` trait exists.
- **Sandbox:** Apple `container` (one lightweight Linux VM per container), called as a command behind the
  `Sandbox` trait. Its network isolation is unverified: test it before relying on it.

## Invariants: never break these, and give each one a test

1. **The gate lives in code.** Gated actions run only through `execute_gated(action, token)`, token by value.
   It is bound to the blake3 hash of the action and all its inputs, and is single-use, including across
   restarts (`ApprovalConsumed` is committed first). `ApprovalToken` is defined in `arena-hitl`: private
   fields, and no `Clone`, `Copy`, `Default` or `Deserialize`. Nothing an LLM outputs can produce a token or
   an `ApprovalResolved` event. No tool or sandbox can reach the database or the approval CLI.
2. **Budgets** (tokens, steps, children, depth, revisions, deadlines) are checked by the runtime before
   every LLM call and every spawn, never left to the model.
3. **Write before acting.** An event is committed before its effect counts: `ToolInvoked` → execute → `ToolCompleted`.
   Resume replays the events in order.
4. **Typed LLM output.** Every reply is parsed with serde against a schema generated with `schemars`.
   On a parse failure, retry with the error at most twice, then fail the step.
5. **Contained tools.** File tools work only inside `runs/<run_id>/workspace`, with paths canonicalised.
   Code runs only through the `Sandbox` (clean environment, throwaway filesystem, no network by default).
   Irreversible external effects are always gated.
6. **Untrusted content.** Tool output and fetched content are labelled as untrusted data in prompts and can
   never widen permissions.
7. **The model never sets its own oversight.** Rulings (Allow, Ask, Deny) come from your tool config and run
   taint. Unclassified tools are denied. The model can raise a step's risk above the computed floor, never lower it.
8. **No content carries a control token into a model.** `arena-llm` replaces every listed token with a placeholder
   in everything it sends, and decodes the reply before anything checks or uses it. Encode then decode returns
   the original exactly. Not implemented yet: it must land before tools (DESIGN.md, "Control tokens").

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
- Structured output: Ollama 0.40.19 enforces `response_format: json_schema` on `/v1/chat/completions`
  (checked 2026-11-29), so the native `/api/chat` fallback is not implemented. The model never reads that
  schema, so it is also put in the prompt.
- Streaming honours `stream_options.include_usage`, so token counts arrive. `stream = false` still works.
- Gemma documentation: gemma.ai is the official Google site (ai.google.dev redirects there).
- Thinking is turned off with `reasoning_effort: "none"` (`thinking = false` in `arena.toml`).
- `runs/` and `*.db` belong in `.gitignore`.
- On 2026-11-29: Ollama 0.40.19 with `gemma4:31b-it-q4_K_M` and `gemma4:26b-a4b-it-q4_K_M` pulled (not the short
  tags in the examples, so use these in `arena.toml`). The benchmark also needs the Qwen models. Apple
  `container` is not installed yet.

## Phase 0: start here

Goal: any goal string turns into a valid `Plan` struct from the local model.

1. Stay on the current branch.
2. Set up the Cargo workspace and the seven crates (stubs are fine except the ones below). Set up `tracing-subscriber` in the CLI.
3. `arena-core`: `Plan`, `PlanStep`, `Risk` (serde + schemars derives), plus the ID newtypes. Validate parsed plans
   (non-empty, unique step IDs, no missing dependencies, no cycles, only known tool names).
4. `arena-llm`: `ChatRequest` / `ChatResponse`, an `LlmBackend` trait, `OpenAiCompatible` (`stream` set per model in `arena.toml`) and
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
