---
id: ORC-16
title: Agent and API deciders
priority: P1
score: tbd
effort: L
depends_on: [ORC-09, ORC-08.2]
milestone: M1
status: proposed
baseline: main 565970e (2026-12-12)
---

# [ORC-16] Agent and API deciders

## Problem
An operator needs to choose a reviewer or decider per profile. DESIGN §6 allows a direct
choice, a reviewer followed by Jev, or Jev alone. A valid response can select only an eligible
option in the original decision. Provider output cannot grant permissions or write to a session.

## Current state (565970e)
| Status | What | Where |
|---|---|---|
| Missing | Orchestrator, shared decider interface and provider clients | `src/lib.rs`, ORC-09 |
| Partial | JSON support exists. Child process features and an HTTPS client are still needed | `Cargo.toml`, `Cargo.lock` |
| Exists | Server credentials may be present in the process environment | `src/launch.rs` `Args` |
| Conflict | A temp directory is normally outside a Git repo. Read-only command execution still allows reads | `codex exec --help` (0.177.3) |
| Conflict | Claude's managed settings and managed hooks can still apply in safe mode | `claude --help` (2.1.346) |

## Proposed change
Use `src/orchestrator/decider/` (new) with `claude_cli.rs`, `codex_cli.rs`, `anthropic_api.rs`
and `chain.rs` (all new), sibling unit tests and one shared validator. Keep the ORC-09.2
`Decider` interface. ORC-07.1 resolves named deciders and rejects unknown fields, wrong-kind
settings, missing references, nested chains and cycles before starting any jobs. A profile
selecting a chain must authorize evidence transfer to **both** recipients. Observe never calls any.

### Choice contract
Freeze the ORC-09.1 packet and its ORC-08 eligible set. Refuse an empty set, duplicate ids
or an id equal to `ask_user`. Send the bounded, redacted packet as untrusted data apart from
fixed instructions. Use opaque aliases for option ids in provider schemas and map them back
only in the originating job. Keep labels, paths and all evidence out of command arguments.

The three standalone adapters require one JSON object with `option_id` (eligible aliases plus
`ask_user`) and `rationale` (string). Require every field and set `additionalProperties: false`
on every object. Enforce 500 Unicode scalar values for the rationale locally. Anthropic's
[schema subset](https://platform.claude.com/docs/en/build-with-claude/structured-outputs)
excludes `maxLength`. Reject duplicate keys before converting to a map, extra fields, trailing
text, oversized output and invalid ids. Never repair JSON or extract a choice from prose.
The original Jev envelope retains its own ORC-09 parser.

### CLI adapters (ORC-16.1)
Use a trusted absolute executable, direct argv and stdin, no shell. Check the installed version,
top-level help and relevant subcommand help with a short deadline at configuration load.
Unknown versions require a compatibility test before enablement. These candidate invocations
match local help, which cannot establish end-to-end behavior.

```text
claude -p --safe-mode --no-session-persistence --output-format json --json-schema <schema> --tools "" --strict-mcp-config --permission-mode dontAsk --permission-prompts none
codex --ask-for-approval never exec --sandbox read-only --skip-git-repo-check --ephemeral --ignore-user-config --output-schema <schema-file> -o <answer-file> -
```

Pass `--model` when configured and `--max-budget-usd` only to Claude when requested.
Preserve the empty tools argument on Windows. Require successful exit and a successful Claude
envelope containing `structured_output`. Read only Codex's new final-message file on success.
Keep schema and output in a private per-job directory. Disallow links and reused files.

Apply the same isolation to probes and jobs. Start with an environment allowlist excluding
`SYNTH_RC_TOKEN`, `SYNTH_RC_TOKEN_FILE` and unrelated provider keys. Give the worker a dedicated
identity or sandbox that cannot read the server data directory, workspace or personal agent
configuration. Permit only the selected provider's authentication and network access. Disable
ambient integrations and verify restrictions with sentinel fixtures. Refuse the adapter if
isolation cannot be established. A temporary cwd and CLI flags alone cannot enforce this.
Use bounded pipe readers, `kill_on_drop(true)`, `CREATE_NO_WINDOW` on Windows and process-tree
containment. On timeout or cancellation stop and reap descendants before removing job files.

### Messages API (ORC-16.2)
POST JSON to `https://api.anthropic.com/v1/messages` with `x-api-key` from
`ANTHROPIC_API_KEY` in the server environment and
[`anthropic-version: 2026-10-21`](https://platform.claude.com/docs/en/api/versioning).
Send a configured model, positive bounded `max_tokens`, fixed system instructions, one user
message and `output_config.format = {type: "json_schema", schema: ...}`. Include
[`output_config.effort`](https://platform.claude.com/docs/en/build-with-claude/effort) only for
a compatible model. Use no tools, fallback models, automatic retries or redirects. Verify TLS
and cap response bytes before parsing. Accept HTTP 200 with `stop_reason = "end_turn"` and
one JSON text block. Ignore documented thinking metadata, reject unexpected actions and
discard raw response bodies. Map refusal, truncation, timeout and protocol errors to typed
escalations even if a syntactically valid choice is present.

### Reviewer then Jev (ORC-16.3)
Use a distinct reviewer response schema containing `rows`, one object per eligible alias with
`option_id`, `benefit`, `drawback`, `evidence_refs` and `missing_facts`. The last two fields are
arrays of strings. Bound fields and aggregate bytes. Reject duplicate or missing rows, foreign
references, nonempty missing facts and references with stale digests before calling Jev.
Instruct Jev to abstain on contradictory evidence. Recheck the
job's generation, policy revision, cancellation and remaining budget between stages. Put valid
rows in `state.evidence` as untrusted observations. Keep Jev's instructions and criteria fixed.
Use one ORC-10 pool slot and a single end-to-end deadline. Return the final Jev verdict only.
Report stage metadata in the original ORC-10 outcome for the ORC-08.2 journal.

## Scope / non-goals
This item covers provider selection, execution, validation and audit metadata. Recognition,
eligibility, queueing and terminal input belong to their existing items. No live paid calls in CI.

## Acceptance criteria
- **ORC-16/AC-1**: If a configured CLI lacks a required capability or isolation, the loader shall reject its configuration before accepting jobs.
- **ORC-16/AC-2**: When a standalone adapter returns output, the validator shall require exactly two fields, an eligible id or ask_user and a rationale of at most 500 Unicode scalar values.
- **ORC-16/AC-3**: If Claude exits unsuccessfully, reports an error or omits structured_output even on success, the adapter shall escalate.
- **ORC-16/AC-4**: When Codex runs outside a repository, the adapter shall consume only the fresh final-message file after a successful exit.
- **ORC-16/AC-5**: When a CLI or probe runs, the runner shall prevent access to server token sentinels, unrelated keys, workspace files and ambient tools.
- **ORC-16/AC-6**: When a CLI exceeds its time or output budget or is cancelled, the runner shall terminate its process tree and clean up private job files.
- **ORC-16/AC-7**: When a Messages request is sent, the adapter shall use the pinned version, fixed HTTPS destination, environment key, bounded token count and compatible structured output schema.
- **ORC-16/AC-8**: When a successful end_turn response contains one valid JSON text answer, the API adapter shall return the validated result.
- **ORC-16/AC-9**: If a response is refused, truncated, redirected, oversized, malformed or incomplete, the API adapter shall escalate without retry.
- **ORC-16/AC-10**: When sentinel secrets appear in request or error fixtures, the API adapter shall keep them out of evidence, diagnostics, journal and operator output.
- **ORC-16/AC-11**: If a chain is recursive, mistyped, unresolved or unauthorized for either recipient, the loader shall reject it before either provider runs.
- **ORC-16/AC-12**: If review fails, contains unknown references or missing facts, lacks unique complete rows, or the job becomes stale, the chain shall stop before calling Jev.
- **ORC-16/AC-13**: When review succeeds within the shared budget, the chain shall pass only validated rows as additional evidence to Jev with the original criteria unchanged.
- **ORC-16/AC-14**: When a decision ends, the journal shall include each attempted stage's kind, model, outcome and available usage or cost, marking unavailable metrics unknown.
- **ORC-16/AC-15**: If any provider abstains, fails, exceeds budget or returns an invalid option, the decider shall escalate without switching providers or submitting terminal input.

## Test plan
| Platform | How |
|---|---|
| Windows | `cargo nextest run -E 'test(orchestrator::decider)'` with fake executables, empty argv fixture, no console, denied file reads, descendant cancellation and private directory cleanup |
| macOS | Same filter with process-group cleanup and symlink fixtures |
| Linux | Same filter with a mock HTTP transport, CLI fixtures and ORC-09 Jev stub |

On every platform include 500/501-character boundaries, duplicate keys, malformed successful
responses, refusal with HTTP 200, stale results and cancellation between stages. Assert exact
call counts and zero input on escalation. Use synthetic data only.

## Security / license review
Record a threat-modeling-agentic-tools review on all three PRs. Treat reviewer text as hostile.
Redact secrets across all outbound fields and returned rationales. Retain bounded metadata and
safe reason codes in the journal. Review `reqwest` with rustls, feature names, trust roots,
transitive dependencies and license compatibility at the selected lockfile revision.

## Overlaps and existing work
Reuse ORC-09's evidence and Jev transport. Reuse ORC-10's job ownership and cancellation.
The sibling synthet-agent-swarm checkout documents Claude's missing structured output case in
docs/LESSONS_LEARNED.md and Codex's strict schema rejection in codex-schema-rejected.txt.

## Open questions (owner to confirm)
Evaluate `claude-opus-5-5` with `low` effort on the captured corpus before making it a default.
Until then require an explicit API model and leave omitted effort to the provider. Choose and
verify a deployment-specific CLI isolation mechanism before enabling unattended use.

## References
- [Evidence and reviewer design](../DESIGN.md) §6 and §7.
- [Anthropic structured outputs](https://platform.claude.com/docs/en/build-with-claude/structured-outputs).
