# Agent Arena — Requirements, Design & Task Plan

Nov 29, 2026 · @Gergely Sosovicska

## Goals and scope

Agent Arena is a single-binary Rust runtime. A human gives a goal to a root supervisor agent, which builds an organisation of agents that plan, work, review each other and pause for human approval at critical decisions. Models run locally on the MacBook Pro through an OpenAI-compatible API (Ollama first), so any backend can be swapped in later.

**Goals**

- **G1 Hierarchy:** supervisors decompose goals into plans and spawn workers or sub-supervisors to carry them out.
- **G2 Review:** artifacts are checked by independent reviewers and deterministic checks to reduce hallucinations.
- **G3 Human in the loop:** critical decisions block until a human approves, rejects, edits or comments. The runtime enforces this in code, not in prompts.
- **G4 Backend-agnostic:** any OpenAI-compatible endpoint, chosen per agent in config.
- **G5 Learning:** the orchestration core is written from scratch; only commodity plumbing is borrowed.

| Capability | MVP (v0.1, \~3 weeks) | Later |
| --- | --- | --- |
| Org shape | Root supervisor + workers | Nested sub-orgs, multiple orgs |
| Concurrency | 1 LLM slot, serialised | N slots, several backends |
| Review | Other model family (loaded in turn), fresh context, deterministic checks | Several reviewer models, models loaded in parallel |
| Human interface | CLI approval inbox | Telegram/Discord bot, web UI |
| Tools | Workspace file tools; sandbox for checks that execute code | `run_command`, web fetch, MCP |
| Persistence | SQLite event log, resume | Replay debugger, metrics |

**Non-goals for v0.1:** multi-user access, distributed nodes, fine-tuning, a polished GUI, and any tool that touches money, email or external accounts.

## Functional requirements

The phase column maps each requirement to the task plan below.

| ID | Requirement | Phase |
| --- | --- | --- |
| FR-01 | The human submits a goal via the CLI; the system creates a run with a root supervisor. | P0 |
| FR-02 | A supervisor produces a structured Plan: steps, assignee role, acceptance criteria, risk level and dependencies. | P0 |
| FR-03 | No plan step executes until the human has approved the plan. | P1 |
| FR-04 | The human can approve, approve with edits, reject with a reason, or comment. The supervisor receives the decision and revises. | P1 |
| FR-05 | Gated actions (plan execution, final deliverable, irreversible external effects, sandbox permissions beyond the default, budget increase, spawning beyond limits) require approval; high-risk steps and promoting sandbox changes do by default. | P1 |
| FR-06 | All runs are recorded as events and can be resumed after a crash or restart. | P1 |
| FR-07 | Supervisors spawn agents with a role, model, tool allowlist and budget. | P2 |
| FR-08 | Agents communicate only through typed messages on the bus, addressed by agent ID. | P2 |
| FR-09 | Agents call tools from their allowlist; arguments are validated against the tool's JSON schema, and policy rules each call Allow, Ask or Deny. | P2 |
| FR-10 | The human can pause or cancel a run or any subtree at any time. | P2 |
| FR-11 | The human can inspect a run: agent tree, task states, messages, token use, pending approvals. | P2 |
| FR-12 | A supervisor can request a review of any artifact; the reviewer returns a structured verdict (pass, revise, fail). | P3 |
| FR-13 | A review policy makes review mandatory by risk level and artifact type. | P3 |
| FR-14 | Failed reviews trigger a revise loop with a cap, then escalate to the supervisor and then the human. | P3 |
| FR-15 | Supervisors can spawn sub-supervisors that run their own sub-organisation, within a depth limit. | P4 |

## Non-functional requirements

NFR-01 and NFR-02 matter most: they make the system safe to leave running.

| ID | Requirement |
| --- | --- |
| NFR-01 | **Gate enforced in code.** A gated action runs only with an approval token bound to a hash of that action and its inputs, minted from a recorded human decision. Agents cannot create tokens or approval events, or reach the database or approval CLI. |
| NFR-02 | **Bounded execution.** Hard limits per run and per agent: tokens, LLM steps, children, depth, revisions per artifact and wall-clock time. |
| NFR-03 | **Durability.** A crash at any point resumes from the event log without repeating a side effect unnoticed. |
| NFR-04 | **Backend swap by config.** Each model entry declares capability flags (JSON schema output, tool calls, context size). |
| NFR-05 | **Configurable concurrency.** LLM slots default to 1; raising the number needs no code change. |
| NFR-06 | **Structured output.** Every agent output parses into a Rust type. A malformed reply is retried with the parse error (max 2), then the step fails. |
| NFR-07 | **Observability.** Tracing spans per agent and task; tokens, latency and queue wait recorded per LLM call. |
| NFR-08 | **Reproducibility.** Each LLM call records the model, parameters, seed and prompt hash; replay mode serves recorded responses. |
| NFR-09 | **Containment.** File tools are confined to the run's workspace. Anything that executes code runs in a sandbox with no network by default. Network tools are ruled per call. Secrets never enter prompts. |
| NFR-10 | **Local-first.** One binary, SQLite, runs on one MacBook with no cloud dependency. |

## Architecture overview

```mermaid
flowchart TB
  H[You] --> CLI[arena-cli: run, approvals, inspect, resume]
  CLI --> HITL[arena-hitl: approval inbox, mints tokens]
  CLI -- goal --> SUP
  subgraph RT[arena-runtime: actors on Tokio, one mailbox each]
    SUP[Supervisor: plans, spawns, escalates] --- BUS[Message bus: typed envelopes, all logged]
    WRK[Workers: one plan step each] --- BUS
    REV[Reviewer: fresh context, verdicts] --- BUS
    BUS --- EXE[Executor: policy ruling, then a valid, unused token]
    POL[Policy and budgets] --- EXE
  end
  HITL <-- requests / tokens --> EXE
  RT -- LLM calls --> SCH[Scheduler: 1 slot, by priority] --> OLL[Ollama, local]
  EXE -- tool calls --> TOOLS[arena-tools: workspace files and Sandbox]
  RT -- events --> STORE[arena-store: SQLite event log]
```

Supervisors only plan and delegate. Every model call queues in the scheduler, every action with side effects goes through the executor, and gated actions need a token that only the approval inbox can mint.

## Core domain model

The core types live in `arena-core`, which has no IO. The exception is `ApprovalToken`, which is defined in `arena-hitl`: Rust privacy is per module, so a type with private fields in `arena-core` could not be constructed by `arena-hitl` (see the gate below for what this does and does not guarantee).

```rust
// ---- identity ----
pub struct RunId(Ulid);
pub struct AgentId(Ulid);
pub struct TaskId(Ulid);
pub struct ArtifactId(blake3::Hash);   // content-addressed
pub struct ApprovalId(Ulid);

// ---- agents ----
pub enum Role { Supervisor, Worker { specialty: String }, Reviewer }

pub struct AgentSpec {
    pub role: Role,
    pub name: String,
    pub system_prompt: String,
    pub model: ModelRef,           // key into the model registry (config)
    pub tools: Vec<ToolName>,      // allowlist
    pub budget: Budget,
    pub parent: Option<AgentId>,
}

pub struct Budget {
    pub max_tokens: u64,
    pub max_llm_steps: u32,
    pub max_children: u32,
    pub max_depth: u8,
    pub max_revisions: u8,
    pub deadline: Option<Duration>,
}

// ---- planning ----
pub struct Plan { pub goal: String, pub rationale: String, pub steps: Vec<PlanStep> }

pub struct PlanStep {
    pub id: StepId,
    pub description: String,
    pub assignee_role: String,
    pub acceptance_criteria: Vec<String>,
    pub tools: Vec<ToolName>,      // what the step may use; enforced by the runtime
    pub risk: Risk,                // the model's suggestion; can only raise the computed floor
    pub depends_on: Vec<StepId>,
}
pub enum Risk { Low, Medium, High }

// ---- messaging ----
pub enum Message {
    Assign { task: TaskSpec },
    Result { task: TaskId, artifact: ArtifactId, summary: String, citations: Vec<ArtifactId> },
    ReviewRequest { artifact: ArtifactId, criteria: Vec<String>, sources: Vec<ArtifactId> },
    ReviewVerdict { artifact: ArtifactId, verdict: Verdict },
    Question { text: String },
    Answer { text: String },
    HumanDecision { approval: ApprovalId, decision: Decision },
}
pub struct Envelope { pub id: MessageId, pub from: AgentId, pub to: AgentId, pub run: RunId, pub msg: Message }

pub enum Verdict { Pass, Revise { findings: Vec<Finding> }, Fail { reason: String } }
pub struct Finding { pub severity: Severity, pub issue: String, pub location: Option<String>, pub suggestion: Option<String> }

// ---- human in the loop ----
pub enum GatedAction {
    ExecutePlan { plan: ArtifactId },
    ExecuteStep { plan: ArtifactId, step: StepId },  // high-risk steps
    Deliver { artifact: ArtifactId },
    ToolCall { tool: ToolName, tool_hash: blake3::Hash, args: serde_json::Value },
    RunSandboxed { spec: SandboxSpec },          // only when beyond the default policy; SandboxSpec is a core type
    PromoteChanges { diff: ArtifactId },
    Spawn { spec: AgentSpec },      // only when beyond budget/depth
    BudgetIncrease { agent: AgentId, delta: Budget },
}

pub struct ApprovalRequest {
    pub id: ApprovalId,
    pub requested_by: AgentId,
    pub action: GatedAction,
    pub action_hash: blake3::Hash,  // the token is bound to this
    pub summary: String,
    pub attachments: Vec<ArtifactId>, // reviews, diffs, cost so far
}

pub enum Decision {
    Approve,
    ApproveWithEdits { edited: serde_json::Value },
    Reject { reason: String },
    Comment { text: String },       // "revise and ask again"
}

// ---- events (the source of truth) ----
pub enum Event {
    RunStarted { goal: String },
    AgentSpawned { id: AgentId, spec: AgentSpec },
    MessageSent(Envelope),
    MessageProcessed { agent: AgentId, message: MessageId },
    ToolRuled { agent: AgentId, call_id: Ulid, ruling: Ruling, policy: Option<ToolPolicy>, reasons: Vec<String> },
    LlmCalled { agent: AgentId, model: ModelRef, prompt_hash: Hash, usage: Usage, queue_wait_ms: u64, response: ArtifactId },
    ToolInvoked { agent: AgentId, call_id: Ulid, tool: ToolName, args: Value },
    ToolCompleted { call_id: Ulid, output: ArtifactId },
    ArtifactStored { id: ArtifactId, kind: ArtifactKind },
    TaskStateChanged { task: TaskId, from: TaskState, to: TaskState },
    ApprovalRequested(ApprovalRequest),
    ApprovalResolved { id: ApprovalId, decision: Decision },  // written only by arena-hitl
    ApprovalConsumed { id: ApprovalId },                      // committed before the action runs
    BudgetExceeded { agent: AgentId, limit: BudgetKind },
    RunFinished { outcome: Outcome },
}
```

## Work item lifecycle

```mermaid
stateDiagram-v2
  Proposed --> AwaitingApproval: submitted for approval
  Proposed --> Ready: low/medium-risk step in an approved plan
  AwaitingApproval --> Proposed: reject or comment
  AwaitingApproval --> Ready: approved, token minted
  Ready --> Running: dependencies met, slot free
  Running --> InReview: artifact produced
  InReview --> Running: revise (max 2)
  InReview --> Done: pass
  InReview --> Escalated: fail or cap hit
  Escalated --> Ready: supervisor reassigns
  Escalated --> AwaitingApproval: ask the human
  note right of Escalated: Any state can go to Cancelled when the human cancels the run, an agent or a subtree
```

Plans, final deliveries and high-risk steps pass through Awaiting approval. Low- and medium-risk steps inside an approved plan go straight from Proposed to Ready. Every transition is a `TaskStateChanged` event.

## Human-in-the-loop gate

Approval is a capability. The executor's only path to a gated action is `execute_gated(action, token)`, which takes the token **by value** so it cannot be reused. It re-hashes the action and refuses if the hash differs from the one the human approved, so an agent cannot change a plan after you sign it off.

```rust
// in arena-hitl: private fields, no Clone, Copy, Default or Deserialize
pub struct ApprovalToken { approval: ApprovalId, action_hash: blake3::Hash }
```

**What the hash covers.** Everything that changes what the action does: its arguments, the tool definition's hash and, for anything that executes, the workspace snapshot, environment and sandbox policy. Hashing only a script such as `build.sh` is not enough, because it can source other files or call other tools. The hash is taken over a canonical serialisation.

**Single use survives restarts.** `ApprovalConsumed` is committed before the action runs. `arena-hitl` never mints a token for a consumed approval; an action that was consumed but not completed is an uncertain side effect (see resume).

**Limits of the guarantee.** The type system stops bugs from skipping the gate. It is not the whole boundary: `arena approvals` is a separate process, so the running process mints the token from an `ApprovalResolved` row. Whoever can write the database or run the approval CLI can approve. Both must be unreachable from every tool and sandbox.

| Action | Gated by default | Configurable |
| --- | --- | --- |
| Execute a plan (root or sub-plan) | Always | No |
| Deliver the final result of the run | Always | No |
| Irreversible external effect (send, publish, push, delete remotely, spend) | Always | No |
| Other tool calls | By the tool policy: Allow, Ask or Deny | Yes |
| Run code with more than the default sandbox policy | Always | No |
| Promote a sandbox's changes into the run workspace | Yes | Yes |
| Budget increase for an agent or the run | Always | No |
| Spawn beyond the budget or depth limit | Always | No |
| High-risk step inside an approved plan | Yes | Yes |
| Low/medium-risk step inside an approved plan | No | Yes |

**Flow**

1. An agent proposes a gated action. The runtime writes `ApprovalRequested` and marks that agent's subtree Blocked. Agents outside the subtree carry on.
2. The CLI inbox (`arena approvals`) shows the summary, a diff against the previous version, attached review verdicts, and tokens used so far.
3. You choose Approve, Edit (opens the action's JSON in `$EDITOR`), Reject with a reason, or Comment.
4. `arena approvals` records your decision as `ApprovalResolved` through `arena-hitl`. The running process picks it up from the database. On approval its `arena-hitl` mints the token; otherwise the decision goes to the requesting supervisor as `HumanDecision`, and the supervisor revises and asks again.
5. The scheduler wakes the blocked subtree.

**Rules**

- Requests never time out into approval. A pending request waits indefinitely and survives restarts.
- Each token is single-use and bound to one action hash; replaying it is refused.
- Static analysis of a command (for example spotting `curl | sh`) may add a warning or raise scrutiny. It never lowers it.
- To avoid approval fatigue, gate few things and show the evidence. A request with no review attached for a high-risk step is flagged in the inbox.
- Later: a Telegram or Discord bot posts the same request with buttons, so you can approve from your phone.

## Tool policy: what needs approval

The model is never asked whether something is safe, and a tool's own claims are not believed. MCP annotations such as `readOnlyHint` are hints and are untrusted unless the server is trusted ([MCP blog](https://blog.modelcontextprotocol.io/posts/2026-03-16-tool-annotations/)).

**Classification.** You classify each tool when you install it, in config:

```rust
pub struct ToolPolicy {
    pub reads_private: bool,      // can return data you would not publish
    pub ingests_untrusted: bool,  // web pages, emails, issues, third-party files
    pub egress: bool,             // can send data off the machine
    pub irreversible: bool,       // cannot be undone, or spends money
    pub executes_code: bool,      // must go through the sandbox
    pub definition_hash: Hash,    // name + description + schema at classification time
}

pub enum Ruling { Allow, Ask, Deny }

// arena-core: pure. Inputs are config and run history, never LLM claims.
pub fn rule(tool: Option<&ToolPolicy>, args: &Value, run: &RunTaint) -> Ruling;
```

**Rules**

- An unclassified tool is denied.
- Arguments matter: path and host allowlists are checked per call.
- **Taint:** once a run has both read private data and ingested untrusted content, every call with `egress` is at least Ask. This is the "lethal trifecta" ([background](https://simonwillison.net/2025/Apr/11/camel/)). Taint is never cleared within a run.
- `irreversible` is always at least Ask.
- If a tool's definition hash changes, it becomes unclassified again. Descriptions also enter prompts, so a changed description is an injection risk.
- Taint is rebuilt on resume from the policy recorded in `ToolRuled`, so a later config change cannot remove it.
- **Risk floor:** a step's effective risk is the higher of the floor computed from its `tools` and the model's suggested `risk`. The model can raise it, never lower it.

## Sandboxing

An LLM cannot be sandboxed and does not need to be: it only emits text. Two things are controlled instead: whether a call is made (the policy above) and what the executing process can reach (the sandbox).

**Do not predict, contain.** The framework does not try to work out what a script will do. Behaviour can depend on `eval`, downloaded content, environment variables or compiled binaries, so no analysis of the call tree can guarantee safety.

```rust
#[async_trait]
pub trait Sandbox: Send + Sync {
    // runs argv against a snapshot; the real workspace is never touched
    async fn run(&self, spec: &SandboxSpec) -> Result<SandboxOutput, SandboxError>; // output + diff
    // long-running process with piped stdin/stdout, for local MCP servers
    async fn spawn(&self, spec: &SandboxSpec) -> Result<SandboxProcess, SandboxError>;
}
// in arena-core, because GatedAction carries it
pub struct SandboxSpec { pub image: ImageDigest, pub argv: Vec<String>, pub snapshot: ArtifactId, pub env: BTreeMap<String, String>, pub policy: SandboxPolicy }
```

**Default policy**

1. **Clean start:** exec an argument list with no implicit shell, an empty environment plus an explicit allowlist, a fixed `PATH`, an empty `HOME` and no startup files. This shuts out aliases, `PATH` hijacks, `BASH_ENV`, `.zshenv` and exported functions from the host.
2. **Throwaway filesystem:** a copy of the workspace (APFS clones are cheap), a read-only toolchain and nothing else visible.
3. **No network.** When granted, only named hosts through a proxy.
4. **Limits** on time, memory, processes and disk.

Inside the default policy, running needs no approval. Changes reach the run workspace only through `PromoteChanges`, approved against the diff's hash. Checks such as `cargo check` discard their changes.

**External effects cannot be staged.** A sent email or pushed commit has no throwaway copy, so it is gated before it happens, at the tool call or the network proxy. Allowing a host also allows whatever the credentials permit there.

**The guarantee** is not "this script is safe" but "whatever it does stays inside these limits, assuming the sandbox holds".

**Mechanism: [Apple `container`](https://github.com/apple/container).** Each container runs in its own lightweight Linux VM, so it does not share the host kernel or a VM with other containers. The runtime calls the `container` command (no new crate) behind the `Sandbox` trait, so the mechanism stays swappable. It is not installed yet.

| Need | How |
| --- | --- |
| Filesystem | `--read-only` root; mount only the throwaway workspace copy; read-only inputs with `--mount …,readonly` |
| Limits | `--cpus`, `--memory` (defaults 4 CPUs, 1 GiB), `--ulimit nproc=<n>`; wall-clock and disk limits enforced by the runtime |
| Privileges | `--cap-drop ALL` |
| Toolchain | An image with dependencies already fetched, pinned by digest; the digest is part of the approval hash |

- **Network isolation is unverified.** No `--network none` is documented. `container network create --internal` is described as host-only, which could still reach host services such as Ollama. Test this before anything relies on it; if the default policy's "no network" cannot be met, revisit the choice.
- A named-host allowlist needs a filtering proxy that is the container's only route out.
- Linux only: it cannot build or test macOS or iOS code.
- Each container is a VM next to a large loaded model, so run one or two at a time.

**MCP servers**

| Server type | Contained by | Not contained |
| --- | --- | --- |
| Local (stdio child process) | The sandbox: files, network, environment, secrets | What it does with access you grant |
| Remote (HTTP) | Only which calls and data are sent, and the token's scopes | Anything on the server's side |

Use four layers: exposure (per-agent tool allowlist), policy (per call), containment (sandbox) and narrow credentials.

## Review design

Review runs in two stages: cheap deterministic checks first, then an independent LLM reviewer that sees the artifact and its criteria but not the author's reasoning. Its verdict is structured, so the runtime can act on it.

**Pipeline for every reviewed artifact**

1. **Deterministic checks:** schema validation, link and file-existence checks, checking that cited artifacts exist, and artifact-specific checks such as `cargo check` or tests for code. Any check that executes code (including `cargo check`, which runs `build.rs` and proc macros) runs only in the sandbox.
2. **LLM review:** a Reviewer agent with fresh context receives only the artifact, the step's acceptance criteria and the cited source artifacts. It is told to look for problems and to pass only when there is no blocking finding.
3. **Verdict:** Pass, Revise with findings (severity, issue, location, suggestion), or Fail with a reason.

**Policy (default)**

| Step risk | Review | On Revise | On Fail |
| --- | --- | --- | --- |
| High | Always: deterministic checks + 1 reviewer (a second reviewer model once Phase 3 works) | Author revises, max 2 rounds | Escalate to supervisor, then human |
| Medium | Deterministic checks always; reviewer if the supervisor asks | Author revises, max 2 rounds | Escalate to supervisor |
| Low | Deterministic checks only | n/a | Escalate to supervisor |

**Grounding: the claim ledger**

Workers must cite the tool-output artifacts that back factual claims (`citations` on `Result`). Reviewers get those sources and flag any claim that has no citation or contradicts its source. On a small local model this is likely to catch more than a second opinion from the same model would, because the check is against evidence rather than against similar intuition.

Whether a claim is actually supported by its source is an LLM judgement, made in stage 2. Reviewers read untrusted content, so a verdict never lowers gating.

**Diversity on one Mac**

Reviewers use a different model family from the author, loaded in turn rather than at the same time. They also get an adversarial system prompt, temperature 0 and no shared history.

**Measuring it**

Events make review quality measurable: findings per review, revise rounds per step, and problems you catch at approval that review missed (false passes).

## LLM backend and scheduler

One trait, one HTTP implementation for the OpenAI-compatible API, and one scheduler that every call goes through. Agents never talk to the backend directly.

```rust
#[async_trait]
pub trait LlmBackend: Send + Sync {
    async fn chat(&self, req: ChatRequest) -> Result<ChatResponse, LlmError>;
    fn capabilities(&self) -> &Capabilities; // json_schema, tool_calls, max_context
}

pub struct Scheduler {
    slots: Arc<Semaphore>,                  // 1 today, N later (NFR-05)
    queue: Mutex<Vec<QueuedCall>>,          // scanned on each free slot, so ageing just works
}
```

**Implementations**

- `OpenAiCompatible { base_url, api_key: Option<Secret>, model }` built on `reqwest`. It targets Ollama today; llama.cpp `llama-server`, the MLX server or a cloud API later.
- `MockBackend` for unit tests (scripted responses).
- `ReplayBackend` serves recorded responses from the event log, so runs can be debugged deterministically.

**Model registry (config, TOML)**

```toml
[models.default]
backend  = "openai_compatible"
base_url = "http://localhost:11434/v1"
model    = "gemma4:31b"
temperature = 0.2
json_schema = true

[models.reviewer]
inherits    = "default"
model       = "qwen3.8:27b"
temperature = 0.0

[scheduler]
slots = 1
```

**Scheduling rules**

- Priority order: revisions that unblock a human request > supervisors > reviewers > workers.
- Ageing raises a call's priority while it waits, so workers are not starved. Within the same priority, calls for the model already loaded go first, which avoids model swaps.
- Every call records `queue_wait_ms`, so the trace can show who blocked whom.
- Each agent's token budget is checked before its call is queued.

**Structured output**

- JSON Schema is generated from the Rust types with `schemars` and sent as `response_format: json_schema` (or Ollama's `format` field).
- The reply is parsed with `serde`. If parsing fails, the call is re-prompted with the error, at most twice (NFR-06).
- Keep schemas small and flat; small models handle shallow structures far better.
- A parsed value is then validated semantically. For a `Plan`: at least one step, unique step IDs, no missing dependencies, no cycles and only known tool names (the prompt lists them). Failures count as parse failures.

**Thinking**

- Agents are not forced to interleave thought and output. Gemma 4 31B did not do it in nine tries on 2026-11-29, even when asked.
- Within one model turn (since the last `user` message), each thought is kept in order and sent back between tool calls, as the [Gemma documentation](https://gemma.ai/get-started/capabilities/thinking/) asks. Ollama accepts it as `reasoning` on assistant messages and drops it from earlier turns. So observations go back as tool results, not as new `user` messages.
- A reply is therefore an ordered list of thought, text and tool-call segments. Only a streamed reply preserves the order. The client does not keep thoughts yet (Phase 2).
- Later, if earlier reasoning should survive across turns: a fresh context of the same model summarises it, and the summary goes back as ordinary text labelled as a summary. The event log keeps the original.
- The runtime stays on the chat API. Raw mode would need our own template per model family, and a JSON schema there applies from the first token, which suppresses thinking.

**Control tokens**

Text that spells a model's control token (such as `<|turn>`) is treated by llama.cpp as the real token, and Ollama does not escape it. A web page, file or tool description could forge a system turn through the ordinary chat API (checked on 2026-11-29). Gemma asked to copy a real token also stops early; it copies a placeholder correctly.

1. **Encode in one place**, where `arena-llm` builds the request: every listed token becomes a placeholder such as `⟦tok:turn_open⟧`. This covers everything sent: goals, tool output, other agents' messages, the model's own history and thoughts, tool-call arguments, and tool names, descriptions and schemas.
2. **Escape the prefix.** Literal `⟦tok:` in the source becomes `⟦tok:lit⟧`, so decoding is exact. Other brackets are untouched.
3. **Decode model output once**, including tool arguments and what the human sees. A streaming display holds back a half-received placeholder.
4. **Decode before checking.** Schema validation, policy rulings, approval hashes and diffs see the real bytes the tool will receive.
5. **Store real text** in the event log and files. Placeholders exist only between the runtime and the model.
6. **The token list is per model family**, in config. A model without a list is refused. The system prompt explains the placeholders.

Gemma 4's list starts with `<|turn>`, `<turn|>`, `<|channel>`, `<channel|>`, `<|think|>`, `<|"|>`, `<|tool>`, `<tool|>`, `<|tool_call>`, `<tool_call|>`, `<|tool_response>` and `<tool_response|>`. Check it, including BOS and EOS, against the model's tokenizer. The Qwen and gpt-oss lists are not yet known. Copying a placeholder inside tool-call arguments is untested. A model could still emit a real token from its training and end a reply early; the completeness checks are the backstop.

**Context assembly**

Each agent's prompt holds its role prompt, its task spec, summaries of the relevant artifacts (by ID, not full text) and a sliding window of recent messages. When the prompt nears 70% of the context window, older turns are summarised into a note artifact.

## Hardware and models

The target machine is a 14-inch MacBook Pro with an M5 Pro and 48 GB of unified memory. Models run one at a time: Ollama keeps one model loaded and swaps when a call needs another, so each model gets the whole GPU budget, which is about 37 GiB by default ([source](https://pub.towardsai.net/best-local-llms-for-coding-on-your-mac-in-november-2026-16gb-to-128gb-picks-68625d99becd)).

| Role | Model (Ollama tag) | Why |
| --- | --- | --- |
| Default: supervisor and workers | `gemma4:31b` (dense, about 20 GB at 4-bit) or `gemma4:26b` (26B A4B MoE, about 18 GB) | Your preferred family. The Phase 0 benchmark decides between quality (31B) and speed (26B A4B) ([sizes](https://simonwillison.net/b/9404)) |
| Reviewer | `qwen3.8:27b` (dense, about 18 GB at 4-bit) | Newest open Qwen and a different family from the author, so it does not share Gemma's blind spots. Reviews are few and batched, so its dense-model speed matters less ([source](https://github.com/QwenLM/Qwen3.8)) |
| Fast reviewer fallback | `qwen3.6:35b` (35B-A3B MoE) | Much faster per token; use it if the Phase 0 benchmark shows 3.8 is too slow ([source](https://insiderllm.com/guides/best-local-llms-mac-2026/)) |
| Second reviewer for high-risk steps | `gpt-oss:20b`, about 14 GB | A third family for a second opinion ([source](https://www.analyticsvidhya.com/?p=257217)) |

- **One model loaded at a time:** `OLLAMA_MAX_LOADED_MODELS=1`, `OLLAMA_NUM_PARALLEL=1`. Each switch reloads a model from disk, so the scheduler serves calls for the loaded model first.
- **Batch the reviews:** reviews queue until their artifacts are ready and then run together, so a run swaps to the reviewer model once per batch rather than once per artifact.
- **Context:** set the length explicitly with `OLLAMA_CONTEXT_LENGTH`. The OpenAI-compatible endpoint has no way to set it per request ([Ollama docs](https://docs.ollama.com/api/openai-compatibility)); the other option is a Modelfile with `PARAMETER num_ctx`. With only one model loaded, 32K or more fits.
- **Thinking mode:** Gemma 4 can reason step by step before answering. Benchmark structured output with it both off and on.
- **Check the tags:** confirm the exact model tags with `ollama list` after pulling.
- **Later, in parallel:** keeping two models loaded needs both, plus their caches, under the GPU limit. The limit can be raised with `sudo sysctl iogpu.wired_limit_mb=<MB>`, which resets on reboot.
- **Long runs:** keep the Mac on the power adapter. A 14-inch chassis throttles under sustained load on battery.

## Event log, persistence and resume

The append-only event log in SQLite is the single source of truth. All other state is a projection rebuilt from it, so pausing for approval, resuming after a crash, replaying a run and the trace view all come from the same mechanism.

**Schema (v0.1)**

```sql
CREATE TABLE events (
  seq      INTEGER PRIMARY KEY,   -- total order (serialised runtime)
  run_id   TEXT NOT NULL,
  ts       TEXT NOT NULL,
  agent_id TEXT,
  kind     TEXT NOT NULL,
  payload  TEXT NOT NULL          -- serde_json of Event
);
CREATE TABLE artifacts (
  id      TEXT PRIMARY KEY,       -- blake3 of content
  kind    TEXT NOT NULL,
  content BLOB NOT NULL
);
CREATE INDEX events_run ON events(run_id, seq);
```

**Rules**

- **Write before acting.** A state change counts only once its event is committed. For tools: commit `ToolInvoked`, execute, then commit `ToolCompleted`.
- **Resume:** load the run's events in order, fold them into `RunState` (agent tree, task states, mailboxes as sent minus processed, pending and consumed approvals, run taint, budgets used), then re-create the agent actors and re-queue their pending work.
- **Uncertain side effects:** if a `ToolInvoked` has no matching `ToolCompleted`, a tool marked idempotent is re-run; anything else is escalated to the supervisor, and to the human if it had egress or was irreversible.
- **Large payloads** (prompts, responses, tool outputs) go into `artifacts`; events reference them by hash, which keeps the log small and de-duplicates.
- **Replay:** `arena replay <run>` drives the runtime with `ReplayBackend` and recorded tool outputs. It is your main debugging tool and the basis of regression tests.

## Tools, sandboxing and budgets

Each tool has a `ToolPolicy` held in config (built-ins ship with defaults), and the policy decides gating. The tool does not classify itself. Budgets are checked in the runtime before every LLM call and spawn, never left to the model.

```rust
#[async_trait]
pub trait Tool: Send + Sync {
    fn name(&self) -> ToolName;
    fn description(&self) -> &str;
    fn schema(&self) -> schemars::Schema;   // args, validated before call
    fn idempotent(&self) -> bool;
    async fn call(&self, args: Value, ctx: &ToolCtx) -> Result<ToolOutput, ToolError>;
}
```

| Tool | Policy | Phase | Notes |
| --- | --- | --- | --- |
| `read_file`, `list_dir` | Workspace read | P2 | Paths canonicalised; must stay inside `runs/<run_id>/workspace` |
| `write_file` | Workspace write | P2 | Same path rule; every write stored as an artifact (gives diffs) |
| `note` | Internal | P2 | Agent scratchpad stored as an artifact |
| `web_fetch` | Egress, ingests untrusted | P4 | GET can leak data in the URL, so hosts are allowlisted and others are Ask; size cap; output stored and labelled untrusted |
| `run_command` | Executes code | P4 | Only through the `Sandbox` trait; not offered without it |

**Budget enforcement**

- Before each LLM call: tokens used plus an estimated prompt must fit within the agent's and the run's `max_tokens`, and `max_llm_steps` must not be exceeded.
- Before each spawn: the parent's `max_children`, plus the depth limit.
- Per artifact: `max_revisions`. Per wait: a timeout, after which the supervisor is notified.
- Exceeding a limit writes `BudgetExceeded` and escalates: the agent's supervisor first; at run level, you.

**Prompt injection**

Tool outputs and fetched pages are data. They are wrapped and labelled as untrusted in prompts. Control tokens are replaced before anything reaches a model (see Control tokens). Labelling is only a hint to the model. The protection is that gating, permissions and taint are enforced in code, so injected text cannot widen what an agent can do. It can still misuse what the agent is already allowed to do, which is why allowlists stay narrow.

## Workspace layout and dependencies

The workspace has seven crates, so the boundaries that matter for safety are crate boundaries. Only `arena-hitl` can construct `ApprovalToken`, and only `arena-runtime` executes actions.

```text
agent-arena/
├─ Cargo.toml              # [workspace]
├─ arena.toml              # models, scheduler, policy defaults
├─ crates/
│  ├─ arena-core/          # ids, domain types, Event, policy rules — no IO
│  ├─ arena-llm/           # LlmBackend, OpenAiCompatible, Mock, Replay, Scheduler
│  ├─ arena-store/         # SQLite event store, artifacts, projections
│  ├─ arena-tools/         # Tool trait + builtins, workspace paths, Sandbox trait
│  ├─ arena-hitl/          # ApprovalRequest/Decision, token minting, CLI inbox
│  ├─ arena-runtime/       # actors, bus, supervision tree, budgets, executor
│  └─ arena-cli/           # binary: run, approvals, inspect, resume, replay
└─ runs/<run_id>/workspace # per-run workspace (gitignored); the database lives outside it
```

Dependency direction: `core` ← `llm`, `store`, `tools` ← `hitl` ← `runtime` ← `cli`. `core` depends on nothing in the workspace.

| Crate | Used for |
| --- | --- |
| `tokio` (+ `tokio-util`) | Runtime, mpsc mailboxes, `Semaphore`, `CancellationToken` |
| `reqwest` (rustls) | OpenAI-compatible HTTP client |
| `serde`, `serde_json` | Messages, events, LLM I/O |
| `schemars` | JSON Schema from Rust types for structured output and tool args |
| `sqlx` (sqlite) | Event store and artifacts |
| `ulid`, `blake3` | IDs, content addressing, action hashes |
| `clap`, `inquire` | CLI and interactive approval prompts |
| `tracing`, `tracing-subscriber` | Spans per agent and task |
| `thiserror`, `anyhow` | Library errors, binary errors |
| `toml` or `figment` | Config |
| `async-trait` | Object-safe async traits (`dyn LlmBackend`, `dyn Tool`) |

Later: `axum` or Rocket plus htmx for a web UI, `teloxide` for a Telegram bot, and `rmcp` for MCP tools.

## Task plan

The plan has five phases. Each ends in a demo you can run, so the system works end to end from Phase 1 and every later phase widens it. Phase 0 fits in this afternoon; the MVP (P0–P3) is about three weeks part-time.

### Phase 0 — Today: from goal to a parsed plan (\~3–4 h)

- [x] Create the Cargo workspace and the seven empty crates; add `tracing-subscriber` to the CLI
- [ ] Install Ollama, pull gemma4:31b, gemma4:26b, qwen3.8:27b and qwen3.6:35b, and check `/v1/chat/completions` with curl; run 20 goals through each model and record tokens per second and how many plans parse
- [x] `arena-llm`: `ChatRequest`/`ChatResponse` structs and an `OpenAiCompatible::chat` built on `reqwest`; streams when the model has `stream = true` but always returns one complete reply
- [x] Load the model registry from `arena.toml`
- [x] `arena-core`: `Plan`, `PlanStep`, `Risk` with `serde` and `schemars` derives
- [x] Validate parsed plans: non-empty, unique IDs, no missing dependencies, no cycles, only known tool names (`read_file`, `list_dir`, `write_file`, `note`)
- [x] Ask for `json_schema` output, parse into `Plan`, retry up to twice with the parse error
- [x] `arena run "<goal>"` prints the parsed plan

**Done when:** any goal turns into a valid `Plan` struct from the local model.

### Phase 1 — The human gate and the event log (days 2–4)

- [x] `arena-core`: IDs, `Event`, `GatedAction`, `Decision`, `ApprovalRequest`
- [x] `arena-store`: SQLite schema, `append(event)`, `load(run_id)`, artifact put/get
- [x] `arena-hitl`: `ApprovalToken` (private fields), minted only from a recorded `Decision::Approve*` bound to the action hash; `ApprovalConsumed` committed before execution
- [x] CLI inbox: `arena approvals` lists pending requests; approve, edit (`$EDITOR`), reject or comment
- [x] Supervisor revise loop: reject or comment feeds back and produces a new plan version with a diff
- [x] `execute_gated(action, token)` checks the hash and single use; tests cover a wrong hash, a consumed approval after resume and a missing token
- [x] `arena resume <run>` folds events into `RunState` and continues

**Done when:** you kill the process while it waits for approval, resume, approve, and the run continues.

### Phase 2 — Agents, spawning and the scheduler (week 2)

- [ ] Agent actor: mpsc mailbox, step loop (receive → assemble context → LLM → act), persisted state
- [ ] Message bus: `Envelope` routing by `AgentId`, every message logged as an event
- [ ] Supervisor spawns one worker per plan step with role, model, tools and budget, respecting `depends_on`
- [ ] Scheduler: priority queue plus `Semaphore(slots)`, ageing, `queue_wait_ms`
- [ ] Budgets enforced before each LLM call and spawn; `BudgetExceeded` escalation
- [ ] `arena-tools`: workspace path confinement, `read_file`, `list_dir`, `write_file`, `note`; tool-call loop with schema validation
- [ ] Control-token placeholders in `arena-llm`, with the token list per model family; must land before any tool output reaches a model
- [ ] Keep reply segments in order and send thoughts back between tool calls
- [ ] Tool policy: `rule()` returning Allow, Ask or Deny, run taint and the risk floor, designed so MCP tools fit later; table-driven tests
- [ ] Timeouts on waits; `arena cancel <run|agent>` through `CancellationToken`
- [ ] `arena inspect <run>`: agent tree, task states, tokens, queue wait

**Done when:** an approved three-step plan runs with three workers producing files in the workspace, and you approve the final delivery.

### Phase 3 — Review (week 3)

- [ ] Reviewer role with fresh-context prompt assembly (artifact + criteria + cited sources only)
- [ ] `Verdict` and `Finding` types; revise loop capped by `max_revisions`, then escalation
- [ ] Review policy by risk (see the review design)
- [ ] Deterministic check hook: schema validation first, then pluggable checks
- [ ] Install Apple `container` and prove the network is cut off (internet, LAN and host services such as Ollama)
- [ ] Implement `Sandbox` on it; only then add checks that execute code, such as `cargo check`
- [ ] Claim ledger: workers cite artifact IDs; the reviewer flags claims that are uncited or contradicted
- [ ] Attach verdicts to approval requests and flag high-risk requests that have none

**Done when:** a deliberately planted error in a worker's output is caught by review and fixed before it reaches your approval.

### Phase 4 — Depth and comfort (week 4 onwards)

- [ ] Sub-supervisors and nested organisations within a depth limit
- [ ] `ReplayBackend` and `arena replay <run>`; regression tests from recorded runs
- [ ] Approvals from your phone through a Telegram or Discord bot, or a small web UI
- [ ] Trace viewer: agent tree, timeline, who blocked whom
- [ ] `web_fetch` with a host allowlist, and `run_command` through the `Sandbox` with change promotion
- [ ] More than one LLM slot; several models loaded in parallel
- [ ] MCP tools via `rmcp`: local servers sandboxed, definitions pinned by hash, unclassified tools denied

## Risks and open questions

The biggest risk is the local model's planning quality, not the Rust. Narrow tasks and constrained output are the main defences.

| Risk | Effect | Mitigation |
| --- | --- | --- |
| Local model weak at planning or JSON | Malformed or shallow plans | Constrained decoding, small flat schemas, retry with the error, narrow steps |
| Runaway loops (delegation, revise, chatter) | Hours of wasted compute | Hard budgets, revision caps, timeouts, all in the runtime |
| Approval fatigue | You rubber-stamp, so the gate loses its value | Gate few actions, attach evidence and diffs, flag high-risk requests with no review |
| Reviewer shares the author's blind spots | False passes | Reviewer from another model family, plus deterministic checks and the claim ledger |
| Context overflow on long runs | Degraded output | Artifacts by reference, summaries at 70% of context |
| Prompt injection via tool output | Agent misled | Permissions, taint and gates enforced in code; narrow allowlists |
| Sandbox escape or over-broad grant | Host or account compromised | Default-deny policy, narrow credentials, one VM per container |
| Scope creep versus "ASAP" | MVP slips | Strict "done when" per phase; anything else goes to Phase 4 |

**Open questions**

- [x] Answered: 14-inch MacBook Pro, M5 Pro, 48 GB. See Hardware and models.
- [ ] What is the first real goal you'll give it (code, research reports, something else)? This decides the first tools and deterministic checks.
- [ ] Is a CLI inbox enough for approvals until Phase 4, or do you want phone approvals earlier?
- [x] Answered: independent actors. The aim is a proper agent toolkit.
- [x] Answered: agents can use MCP. An MCP tool is just another external tool behind the `Tool` trait, under the same policy and containment.
- [x] Answered: Apple `container` is the sandbox, subject to the network isolation test in Phase 3.
- [ ] What's the project name? "Agent Arena" is a working title.
