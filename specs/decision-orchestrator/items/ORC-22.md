---
id: ORC-22
title: Autonomy metrics report
priority: P1
score: tbd
effort: M
depends_on: [ORC-08.2, ORC-10.1]
milestone: M1
status: proposed
baseline: main 565970e (2026-12-12)
---

# [ORC-22] Autonomy metrics report

## Problem
The owner cannot tell whether the orchestrator reduces human work or how often its advice is right.
Before a profile gains authority, the operator needs intervention, latency, agreement, escalation,
delivery and cost figures per profile, decision class, adapter version and mode. The journal is the
only durable record. The report stays offline and read-only, grants nothing and feeds no decision.

## Current state (565970e)
| Status | What | Where |
|---|---|---|
| Missing | Orchestrator, journal record type and any reader | `src/orchestrator/journal.rs` (proposed, ORC-08) |
| Resolved | ORC-08/AC-9 names `orchestrator/journal.jsonl` with rotation out of scope. Spec open decision 14 settled on that name (2026-12-13), and the Persistence bullet now matches. This item reads `journal.jsonl` only | ORC-08 §2, spec.md Architecture |
| Partial | Rows carry session, prompt, generation, mode, evidence references, provider and outcome. Stage rows add kind, model and usage or cost. Attempt rows add refused, submitted, rejected and uncertain | ORC-10/AC-6, ORC-16/AC-14, ORC-17/AC-6, ORC-18/AC-10 |
| Missing | Profile name, decision class, adapter version, actor and the option a human picked | ORC-08 §2 record fields |
| Partial | The operator answer carries `option_id` and `expected_generation`. A host `decision.closed{human_input}` carries no option. Desktop and web viewer picks are not observable as options | ORC-18 answer route, ORC-13/AC-12 |
| Exists (pattern) | Standalone tools in `examples/`; `clap` is a direct dependency. No `chrono` or `time` crate | `examples/fake_sharer.rs`, `Cargo.toml` |

## Proposed change

### ORC-22.1 Journal fields and aggregator library
1. Add these fields to the ORC-08.2 record type. A writer that cannot establish a value writes
   `"unknown"`. A reader puts rows without them into an `unknown` group and never drops them.
   - `profile`: the ORC-07 profile name, or `(unenrolled)` for ORC-18 observe-all sessions.
   - `decision_class`: `choice` or `permission_once:<tool_name>` per ORC-08. A permission prompt
     without operation details is `permission_unknown`.
   - `adapter_version`: `<adapter_id>/<recognizer_version>/<claude_code_version>`, the ORC-15 tuple as
     observed. Each part is `unknown` on its own.
   - `version_verified` (bool, default false) on every row with `adapter_version`. This task never
     sets it true and never derives it from the observed string, which cannot establish a version
     (ORC-17.2). ORC-23.3 sets it from the session's ORC-17.2 verification result (M1.5) and ORC-23.4
     from ORC-15.1 (M2).
   - `kind`: `prompt_opened`, `prompt_closed`, `recommendation`, `escalation`, `stale_result`,
     `human_action` or `attempt`. ORC-10.1 writes one opened and one closed row per prompt in every
     mode. `close_cause`: `answered`, `dismissed`, `take_over`, `superseded`, `session_ended`, `unobserved`.
     ORC-21 `loop_guard` rows and ORC-23 `promotion_reset` and `promotion_demoted` rows are known
     kinds: the aggregator counts them under their owners and never as unknown.
   - `actor` on `attempt` and `human_action`: `orchestrator`, `operator_api`, `tray` or `host`.
   - On `human_action`: `action` (`answer`, `dismiss`, `take_over` or `input`), the
     `option_id` and the answered `generation`. Write `option_id` only when the actor names the option.
   - An operator 409 is an `attempt` with status `refused` and reason `stale_decision`.
   - `stages[].cost_micro_usd`: an integer, null when unknown. Token usage alone leaves cost unknown.
   ORC-10.1 rows get the fields here. This task adds the `JournalRecord` constructors for
   `human_action`, `attempt` and the 409 row. ORC-23.3 wires ORC-18's answer, dismiss and take-over
   paths to write them. Desktop and terminal picks have no option and stay `unknown`.
2. `src/orchestrator/metrics.rs` (new) exposes `aggregate(readers, window) -> Report` and
   `render_markdown(&Report) -> String`. It takes `BufRead` inputs only and holds no Hub, operator,
   network or input handle. Its caller opens only `<data_dir>/orchestrator/journal.jsonl` as ORC-08
   defines it, read-only, never through `Journal::open`, and refuses a link. Skip lines over 64 KiB, torn
   lines and malformed JSON and count them as malformed. Count rows of any kind not named above as
   unknown kinds, separately. Deserialize only the fields above and ignore unknown fields.
3. A prompt is a distinct `(session_id, prompt_id)` opened in `[since, until)`. Ignore events after
   `until`. Group by `(profile, decision_class, adapter_version, mode)` at open. Per group:
   - `prompts_seen`, `resolved` (closed in window), `unresolved` and `abandoned` (session ended).
     Rates use `resolved` minus `abandoned` as denominator.
   - Human intervention: any `human_action`, a human-actor attempt, or a close without an automatic
     submission. A Recommend or Observe close counts because a person answered at the terminal.
   - Human latency: open to first human action, else to an `unobserved` close, which in Observe and
     Recommend is only a proxy. Report `n` and nearest-rank p50 and p90 in whole seconds.
   - Autonomous completion, Delegate only and null elsewhere: a resolved prompt whose only answer is
     an `orchestrator` attempt that reached `submitted`, `confirmed` or `closed_unconfirmed` with no
     human action. Desktop input is invisible to the ORC-17 direct writer, so that count is an
     upper bound.
   - Agreement: compare a `human_action` answer with the recommendation for the same prompt and
     generation. Equal ids agree and different ids disagree. Count `unknown` when a prompt closes
     without an observed pick, the pick answers a generation without a recommendation, or a
     take-over or dismissal ends it. Never infer a pick from the next screen. Until ORC-23.3 wires
     ORC-18 picks almost every pair is `unknown`.
     Override rate is `disagree / (agree + disagree)`.
   - Escalations by reason over a closed set: ORC-08's five policy codes, the ORC-09.2 and ORC-16
     decider codes, ORC-21 trip reasons and the `hard_risk:` and `not_promoted:` families (ORC-20,
     ORC-23) with a restricted suffix. Config-added hard-risk classes report as `hard_risk:custom`.
     Anything else counts as `other`. An escalation is complete when it
     has a valid code and either an evidence reference or a policy code. Report complete and
     incomplete counts.
   - Delivery: `stale_result` over decider calls, `refused` with `stale_decision` (409) over attempts,
     and `uncertain`, `rejected` and `closed_unconfirmed` counts over attempts.
   - Cost: a decision with any unknown stage cost is unknown. Report known and unknown decision counts
     and the known total. Per decision and per resolved prompt are null if any decision is unknown.
4. JSON `report_version: 1`, groups sorted by key, maps ordered, no wall-clock field. Rates are
   integer basis points (0 to 10000) with null for a zero denominator; costs are micro-USD integers.
   Restrict profile, class and adapter strings to `[A-Za-z0-9_.:/()-]{1,64}`; otherwise write
   `unrecognized`.
   Output no question, label, excerpt, rationale, host label, session id, prompt id or option id.
   Each group also counts prompts with `version_verified = true`.
5. `classify_pair` in `metrics.rs` is the single agreement rule. ORC-23 builds its own index from
   the journal, calls it per decision and counts only verified samples. The report authorizes nothing.

### ORC-22.2 Report entry point
`examples/journal_report.rs` (new) takes `--data-dir`, `--since` and `--until` (unix seconds) or
`--days` (default 7), `--format json|md` and an optional `--out`. It refuses an output path under
`<data_dir>/orchestrator`, writes nowhere else and leaves the server's `Args` and the tray unchanged.

## Scope / non-goals
In: journal fields, offline aggregation, JSON and Markdown and an example entry point. Out: a tray
summary, promotion records, detection precision and missed questions (labelled captures, ORC-15),
a token price table, dashboards, routes, network export, rotation and any change to policy,
enrollment, deciders or ORC-23's gate.

## Acceptance criteria
- **ORC-22/AC-1**: When a prompt opens and closes in any mode, the pipeline shall journal exactly one prompt_opened and one prompt_closed row carrying profile, decision_class, adapter_version, kind and close_cause, with unknown for unestablished values.
- **ORC-22/AC-2**: When ORC-22.1 code builds a row carrying adapter_version, the journal record shall set version_verified to false regardless of the observed tuple.
- **ORC-22/AC-3**: When a `human_action` record is built for an operator answer, it shall carry actor operator_api, the picked option id and the answered generation.
- **ORC-22/AC-4**: The aggregator shall accept only readers and expose no API that takes a Hub, operator, network or input-capable handle.
- **ORC-22/AC-5**: When the same journal file and window are aggregated twice, the aggregator shall emit byte-identical JSON.
- **ORC-22/AC-6**: If a journal holds oversized, torn, malformed or unknown-kind lines, the aggregator shall skip them with separate malformed and unknown-kind counts and report the remaining rows.
- **ORC-22/AC-7**: When a human answer and a recommendation exist for the same prompt and generation, the aggregator shall count agree on equal option ids and disagree otherwise.
- **ORC-22/AC-8**: If a prompt closes without an observed pick, or the pick answers a generation without a recommendation, then the aggregator shall count it unknown.
- **ORC-22/AC-9**: If any stage cost in a group is null or absent, then the aggregator shall report that group's per decision and per resolved prompt costs as null.
- **ORC-22/AC-10**: When a rate has a zero denominator or a latency has no samples, the aggregator shall emit null.
- **ORC-22/AC-11**: When the golden fixtures are aggregated, the aggregator shall produce exactly their expected per-group counts, rates, percentiles, reasons, delivery outcomes and verified counts.
- **ORC-22/AC-12**: When fixture lines contain sentinel question text, excerpts, rationale, tokens, host labels and ids, the JSON and Markdown output shall contain none of them.
- **ORC-22/AC-13**: If a profile, class, adapter version or reason value falls outside its allowed set, then the aggregator shall report it as unrecognized or other.
- **ORC-22/AC-14**: The ORC-22.1 PR shall record a threat-modeling-agentic-tools review covering journal privacy and untrusted adapter strings.
- **ORC-22/AC-15**: When journal_report runs on a fixture data dir and window, it shall print the version 1 JSON or Markdown that matches the expected fixture.
- **ORC-22/AC-16**: The report entry point shall create, modify or lock no file under the data dir's orchestrator directory.
- **ORC-22/AC-17**: The ORC-22.2 PR shall record a threat-modeling-agentic-tools review covering local file reads and report disclosure.

## Test plan
| Platform | How |
|---|---|
| Windows, Linux, macOS | `cargo nextest run -E 'test(orchestrator::metrics) or test(orchestrator::journal)'` with `src/orchestrator/metrics_tests.rs` (new) and `tests/fixtures/journal/` (new): `recommend/`, `delegate/`, `legacy_no_fields/`, `malformed/` and `privacy_sentinels/`, each with `orchestrator/journal.jsonl`, `expected.json` and `expected.md`. Cover zero denominators, generation changes, take-over, 409, uncertain, unknown cost, a version change and unverified rows. |
| Windows, Linux, macOS | `cargo nextest run -E 'binary(journal_report_e2e)'` in `tests/journal_report_e2e.rs` (new) runs the example, built first by `cargo build --examples`, on each fixture. It diffs output, snapshots the fixture tree before and after, and checks `--out` refusal. |

## Security / license review
The journal is local but its strings partly come from the terminal: `plugin_version` and recognizer
output are untrusted. Bound and restrict every echoed string and parse no Markdown or HTML from rows.
Aggregates can still reveal work patterns, so the report stays local with no network path.
The reader never writes the journal or `pending.json`, so SPEC/AC-1 and SPEC/AC-5 are unaffected.
Record a threat-modeling-agentic-tools review on both PRs. No new crates (`clap`, `serde_json` exist).

## Overlaps and existing work
ORC-08 owns the journal and its location. This item adds fields only and keeps `journal.jsonl`.
ORC-10/AC-6 and ORC-16/AC-14 supply the base row and stage fields. ORC-17/AC-6 and ORC-18/AC-10 supply
attempt outcomes. ORC-23.3 wires ORC-18's answer, dismiss and take-over paths to the `human_action`
constructors defined here. ORC-23.3 and ORC-23.4 set `version_verified` from ORC-17.2 and ORC-15.1 verification results.
ORC-15 can use `journal_report` for abstentions, latency, overrides and uncertain deliveries under
AC-10. ORC-23's gate builds its own index from the journal through `classify_pair` and counts only
verified samples. This report never authorizes Delegate.

## Open questions (owner to confirm)
- Rate denominator: resolved prompts minus abandoned (recommended) rather than all prompts seen. Open prompts are reported separately.
- Latency resolution: whole seconds from `ts` (recommended) rather than a new millisecond field.
- Cost per completed prompt: per resolved prompt (recommended) rather than per autonomous completion.
- Unknown-cost rule: null if any decision is unknown (recommended) rather than a known-only mean.
- Entry point: `examples/journal_report.rs` (new; recommended, matches ORC-15) rather than a server `--report` flag.
- Escalation completeness: policy codes count as complete without evidence references (recommended).

## References
- DESIGN.md §7 (audit record) and §8 (release criterion); ORC-08, ORC-10, ORC-15, ORC-16, ORC-17, ORC-18.
- "Autonomous Software Factories with CLI Coding Agents", section "Adoption roadmap and operating metrics".
