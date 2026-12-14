---
id: ORC-23
title: Shadow-mode promotion gate for Delegate
priority: P0
score: tbd
effort: L
depends_on: [ORC-07, ORC-08, ORC-10, ORC-17.1, ORC-17.2, ORC-18.1, ORC-20, ORC-22.1]
milestone: M1.5
status: proposed
baseline: main 565970e (2026-12-12)
---

# [ORC-23] Shadow-mode promotion gate for Delegate

## Problem
ORC-17.2 and ORC-14 let an opted-in profile answer routine questions unattended once its
configuration, host and adapter version check out. None of those checks asks whether the decider
has actually been right on this workload. An owner can switch a profile to Delegate on the day it
is written. Autonomy should follow measured evidence. A profile should first run in Recommend,
humans answer the questions and the orchestrator compares their picks with its recommendations.
Delegate unlocks for one (profile, decision class, adapter version) only when that shadow record
is long, recent and nearly free of disagreement. A single observed mistake returns the class to
Recommend. This item adds that gate. It is one more refusal in front of automatic dispatch and
never grants authority on its own.

## Current state (565970e)
| Status | What | Where |
|---|---|---|
| Missing | Orchestrator, journal, pending store, decision classes and dispatch | `src/lib.rs`; ORC-08, ORC-10, ORC-14, ORC-17 |
| Missing | `profile`, `decision_class`, `adapter_version`, `version_verified`, `human_action` rows and `classify_pair` | `src/orchestrator/metrics.rs` (proposed, ORC-22.1) |
| Missing | Session verification of trusted host and version | ORC-17.2 check (M1.5), ORC-15.1 gate (M2) |
| Partial | `policy_revision` is a SHA-256 prefix of the whole file, so any edit changes it | ORC-07.1 |
| Missing | Hard-risk verdict and loop-guard trips | ORC-20.1 `hard_risk`, ORC-21 `loop_guard` rows |
| Missing | Operator picks as journal rows | ORC-18.1 answer, dismiss and take-over routes |

## Proposed change

### ORC-23.1 Gate evaluation, configuration, reasons and durable demotion
Add `PromotionGate` in `src/orchestrator/promotion.rs` (new) with tests in
`src/orchestrator/promotion_tests.rs` (new). Keep it out of ORC-08's pure `policy::evaluate`; the
gate reads a clock, which is injected for tests. The order is: the ORC-08 verdict is Proceed, the
decider picks an option, the gate is checked, then the writer's reservation (ORC-23.3, ORC-23.4).

1. **Key.** `PromotionKey { profile, class, adapter }`. `adapter` is the (adapter id, recognizer
   version, Claude Code version) tuple. It counts only when the session passed the verification for
   its phase: the ORC-17.2 check (trusted host and controlled-deployment version) in M1.5, or the
   ORC-15.1 result in M2. A Recommend profile with no writer runs the ORC-17.2 check in check-only
   mode, which grants no writer. A version string match alone never verifies a session.
   Each verdict also carries the `class_digest`: the SHA-256 of the canonical form of the inputs
   that shape this class's answers. These are the resolved decider (chain members, model, the ORC-16
   probed version), the class grant, `task`, `workspace_root`, `attachments`, `send_excerpts`,
   `budget` and the `[promotion]` table. `mode`, `writer`, `unsafe_direct_write`, limits, `auto_enroll`
   and other profiles are left out, so going from Recommend to Delegate keeps the evidence.
   ORC-07's `policy_revision` stays as is. A change still invalidates permits and cached verdicts.
2. **Samples.** A sample is one (session, prompt, generation) pair that ORC-22.1 `classify_pair` rates
   from a `recommendation` row and a `human_action` answer, both journaled with effective mode
   `recommend`. A prompt that is not promoted also runs as Recommend. It writes a normal
   `recommendation` row with a `not_promoted` field holding the reason, and its pair counts.
   The key comes from the rows' `profile`, `decision_class` and `adapter_version`. Only rows with
   `version_verified = true` count, and any `unknown` value counts for no key. ORC-22.1 defines
   `version_verified` with a default of false. ORC-23.3 sets it from the session's ORC-17.2 result
   and ORC-23.4 from the ORC-15.1 result in M2. ORC-23.1 adds
   `class_digest` and `not_promoted` to `recommendation` rows and adds two kinds,
   `promotion_reset` and `promotion_demoted`, each carrying the key and a cause code.
   Excluded from both count and ratio: `unknown` pairs, decider escalations (abstain, `ask_user`,
   error, timeout), policy escalations and delegated outcomes. One pair gives at most one sample.
   Samples dated in the future are ignored.
3. **Thresholds.** These are integer arithmetic over the samples after the key's latest reset point:
   `n = agree + disagree` counting only samples inside `window_days`. A key is promoted when
   `n >= min_samples`, `agree * 1000 >= min_agreement_permille * n` and the last `recent_k`
   counted samples contain no disagreement. Promotable classes are an allowlist containing only
   ORC-08's `choice`. Every `permission_once:<tool>`, `permission_unknown` and unknown class is
   never promotable. A prompt whose ORC-20 verdict carries a `hard_risk` match is never promotable.
4. **Configuration.** ORC-23.1 adds this table to ORC-07.1's `deny_unknown_fields` schema and to
   `config/orchestrator.example.toml` (proposed, ORC-07). If the table is missing, the defaults apply.
   No value or omission turns the gate off. Values below a floor, or with the wrong type,
   reject the file under ORC-07/AC-2.

   | Key | Default | Allowed |
   |---|---|---|
   | `min_samples` | 50 | 20 or more |
   | `min_agreement_permille` | 980 | 950 to 1000 |
   | `recent_k` | 20 | 10 to `min_samples` |
   | `window_days` | 14 | 1 to 30 |

   The thresholds can be changed only in this file. There is no route, `OrchestratorHandle` method, tray
   action, per-session or per-prompt override that changes thresholds or forces promotion.
5. **Evidence store.** The `PromotionIndex` is derived from the ORC-08.2 journal. Demotion markers
   are held in the ORC-08.3 pending store. At startup and at each reload it streams the journal once.
   After each successful append it is updated in-process. There is no separate `promotion.json`.
   A second mutable file would be an authority bit that can drift from the journal after a crash.
   A restored or synced copy could bring back a demoted class. Edits to it would be trusted without
   any underlying records. A derived index can lose samples, which fails closed. It cannot invent them.
   Only samples after the key's latest reset point count, so old agreement cannot re-promote after
   a restart. These are the reset points:
   - journaled `promotion_reset` and `promotion_demoted` rows;
   - an ORC-21 `loop_guard` `tripped` row with reason `repeated_prompt`, for the key in its fields;
   - a pending-store demotion marker, even if the journal lacks the matching row;
   - any unparseable complete journal line, for every key;
   - the current journal end, for every key, when `pending.json` loads corrupt or unreadable
     (ORC-08/AC-19);
   - an orchestrator `attempt` row that reached `submitted` (enqueue) followed by a `human_action` on
     the same session before that prompt's close, for the attempt's key, so a lost demotion is rebuilt
     from the journal. Attempts refused before enqueue are not overrides (step 8).

   A torn final line is skipped under ORC-08/AC-11. Per-key buffers are bounded by the window.
6. **Evaluation points.** The gate is evaluated at enrollment, at every config reload and before
   each automatic dispatch. The pre-dispatch check reads the cached verdict and compares the journal
   length with the index position, outside the Hub lock. It does no other I/O. A verdict is stamped
   with `class_digest`, the adapter tuple and a `promotion_epoch`. Reloads and demotions advance the epoch.
7. **Refusal.** A key that is not promoted turns the prompt into Recommend. The ORC-10 recommendation and
   the ORC-18 card stay. The card shows the reason, the `recommendation` row records `not_promoted`
   and no attempt permit is created. Enrollment of a Delegate profile still succeeds where ORC-17.2 allows it.
   The enrollment journals the gate verdict for each class and the session gathers shadow evidence.
   Reasons are checked in order and the first match wins:
   `never_promotable`, `unknown_version`, `evidence_unavailable`, `demoted`,
   `insufficient_samples`, `stale_evidence`, `recent_disagreement`, `low_agreement`.
   `evidence_unavailable` covers these cases:
   - a missing or unreadable journal;
   - a journal shorter than the index position;
   - a journal write failure since the last scan;
   - a failed demotion-marker save not yet retried successfully;
   - an index not yet built.

   `stale_evidence` means enough samples exist since the reset point but fewer than
   `min_samples` fall within the window.
8. **Demotion.** `PromotionGate::demote(key, cause)` has two triggers:
   - A human override of a delegated attempt. This is an ORC-22.1 `human_action` (`take_over`,
     `dismiss`, `input` or `answer`) on the session between the automatic attempt's enqueue and the
     witnessed close of that prompt. It demotes that attempt's key.
   - An ORC-21 trip. A `repeated_prompt` trip demotes only the key of the tripping prompt. A
     `session_cap` trip demotes no key; ORC-21's binding hold covers it.

   Demotion first blocks the key in memory and advances its epoch, which invalidates outstanding permits
   for the key in every session. It then saves a marker `{ key, cause, ts, journal_offset }` to a
   `promotion` section of `pending.json` (beside ORC-21's `loop_guard` section) through the ORC-08.3
   atomic save, and appends `promotion_demoted`. Each write is attempted even if the other fails, and
   either one is a reset point at load. The in-memory block stays until the marker is saved; after
   that, the reset point keeps the key unpromoted. Until a later save succeeds, a failed save makes
   every key `evidence_unavailable`; the gate retries at each evaluation point. On load, a marker
   excludes samples before its `journal_offset` or `ts`. One marker per key is kept, and a marker older
   than 30 days may be pruned because no sample before it can still count.

### ORC-23.2 Adversarial suite
In `src/orchestrator/promotion_tests.rs` (new) and `tests/orchestrator_promotion_e2e.rs` (new), with
`examples/fake_sharer.rs` and the ORC-09 stub decider, exercise thresholds, resets, demotion, corrupt
stores and reload races. The races run through the ORC-23.3 direct-writer path. Each refusal is
asserted against sharer message counts, not only journal state.

### ORC-23.3 Direct writer wiring, version verification and operator samples
Add `promotion_epoch` and the cached verdict to the ORC-17.1 bound fields compared under the Hub lock
in `src/orchestrator/direct_writer.rs` (proposed, ORC-17). The reservation refuses an unpromoted key.
Set `version_verified` on journal rows from the session's ORC-17.2 verification result. Writer-less
Recommend profiles use check-only mode. In `src/orchestrator/operator.rs` (proposed, ORC-18), accepted
answer, dismiss and take-over calls journal ORC-22.1 `human_action` rows. Each row has actor
`operator_api`, the action, the generation and, for an answer, `option_id`. These rows are the main
source of shadow samples. ORC-17.2 lands with activation off. Enabling a direct profile is the release
gate, and it requires ORC-23.3.

### ORC-23.4 Host-gated Delegate dispatch
This task depends on ORC-14.1 and lands in M2; the rest of the item does not wait for it.
In `src/orchestrator/delegate.rs` (proposed, ORC-14), add the gate check and epoch to ORC-14's dispatch
preconditions before `answer` is sent. A refusal escalates to Recommend and sends nothing on the link.
Set `version_verified` from the ORC-15.1 result.

## Scope / non-goals
In scope: the evaluator, index, configuration, reason codes, durable demotion, epoch binding and the
two writer hooks. Out of scope: defining agreement (ORC-22), trip logic (ORC-21), the hard-risk
taxonomy (ORC-20), version sources (ORC-15, ORC-17.2) and tray rendering of shadow status (ORC-11).
The gate grants nothing in Observe or Recommend (SPEC/AC-1). With `orchestrator.toml` absent nothing
is built or read (SPEC/AC-5). Promotion is never a substitute for ORC-17.2 or ORC-15 checks.

## Acceptance criteria
- **ORC-23/AC-1**: The gate shall report a key promoted only when its counted samples, agreement ratio and last recent_k samples all meet the configured thresholds.
- **ORC-23/AC-2**: When computing sample count and agreement, the gate shall exclude unknown pairs, decider escalations, policy escalations, delegated outcomes and rows without version_verified true from both numerator and denominator.
- **ORC-23/AC-3**: If a prompt's decision class is outside the promotable allowlist or its verdict carries an ORC-20 hard_risk match, then the gate shall return not_promoted:never_promotable regardless of evidence.
- **ORC-23/AC-4**: If the session has not passed the ORC-17.2 verification in M1.5 or the ORC-15.1 gate in M2, then the gate shall return not_promoted:unknown_version.
- **ORC-23/AC-5**: While a key is not promoted, the orchestrator shall run its prompts as Recommend, record the not_promoted reason on the recommendation row and create no attempt permit.
- **ORC-23/AC-6**: When a human answers a not_promoted prompt's recommendation, the gate shall count the pair as a sample for that key.
- **ORC-23/AC-7**: If the promotion table has an unknown field, a wrong type or a value outside its allowed range, then the loader shall reject the file.
- **ORC-23/AC-8**: When the promotion table is absent, the gate shall apply the default thresholds.
- **ORC-23/AC-9**: The orchestrator shall offer no route, handle method, tray action or per-session or per-prompt input that changes thresholds or promotes a key.
- **ORC-23/AC-10**: The promotion index shall derive its state only from the ORC-08.2 journal and ORC-08.3 pending-store markers without a separate promotion state file.
- **ORC-23/AC-11**: When the adapter tuple or class_digest changes, the gate shall count only samples recorded under the new values.
- **ORC-23/AC-12**: When a human override of a delegated attempt is observed, the gate shall demote that attempt's key and invalidate its outstanding permits before saving the marker.
- **ORC-23/AC-13**: When an ORC-21 repeated_prompt trip is observed, the gate shall demote only the key of the tripping prompt.
- **ORC-23/AC-14**: When an ORC-21 session_cap trip is observed, the gate shall leave every promotion key unchanged.
- **ORC-23/AC-15**: When a key is demoted, the gate shall keep the key refused until its marker is saved in the pending store.
- **ORC-23/AC-16**: When a key is demoted, the gate shall attempt both the pending-store marker save and the promotion_demoted append even if the other write fails.
- **ORC-23/AC-17**: If saving a demotion marker fails, then the gate shall return not_promoted:evidence_unavailable for every key until a save succeeds.
- **ORC-23/AC-18**: When the index loads a pending-store demotion marker, a promotion_demoted row or an ORC-21 repeated_prompt trip row, the index shall treat it as a reset point for its key.
- **ORC-23/AC-19**: When the index reads an orchestrator attempt that reached submitted followed by a human_action on the same session before that prompt's close, the index shall treat it as a reset point for the attempt's key.
- **ORC-23/AC-20**: After any reset point, the gate shall promote the key only on samples recorded after it, including after a restart.
- **ORC-23/AC-21**: If the journal is missing, unreadable, shorter than the index position or failed a write since the last scan, then the gate shall return not_promoted:evidence_unavailable.
- **ORC-23/AC-22**: When the index reads an unparseable complete journal line, or pending.json loads corrupt, the index shall treat the current position as a reset point for every key.
- **ORC-23/AC-23**: When orchestrator.toml is absent, the server shall build no promotion index and read no journal or pending store for it.
- **ORC-23/AC-24**: The ORC-23.1 PR shall record a threat-modeling-agentic-tools review covering evidence forgery, automation bias and fail-closed store handling.
- **ORC-23/AC-25**: The suite shall cover each threshold at and one step past its boundary, the window edge, unknown-only evidence and each reason code in its precedence order.
- **ORC-23/AC-26**: Across reload, demotion and enqueue interleavings at barriers on the direct-writer path, the e2e suite shall observe zero automatic requests for every refused attempt.
- **ORC-23/AC-27**: The ORC-23.2 PR shall record a threat-modeling-agentic-tools review covering the tested refusal and reset paths.
- **ORC-23/AC-28**: When the direct writer reserves an attempt for a key that is not promoted, the reservation shall refuse it with zero terminal input.
- **ORC-23/AC-29**: If a reload or demotion advances the promotion epoch between evaluation and enqueue, then the Hub shall refuse the attempt with zero terminal input.
- **ORC-23/AC-30**: When the orchestrator journals a row for a session, it shall set version_verified from that session's ORC-17.2 verification result, including check-only mode, and never from a version string match.
- **ORC-23/AC-31**: When an ORC-18 answer, dismissal or take-over is accepted, the operator path shall journal an ORC-22.1 human_action row whose option_id is set for an answer.
- **ORC-23/AC-32**: The ORC-23.3 PR shall record a threat-modeling-agentic-tools review covering terminal authority, sample provenance, version verification and the release gate.
- **ORC-23/AC-33**: When ORC-14 dispatch reaches a key that is not promoted, the delegate path shall escalate to Recommend and send no answer on the host link.
- **ORC-23/AC-34**: While in M2, the delegate path shall set version_verified from the ORC-15.1 gate result.
- **ORC-23/AC-35**: The ORC-23.4 PR shall record a threat-modeling-agentic-tools review covering host-gated dispatch and version verification.

## Test plan
| Platform | How |
|---|---|
| Windows, Linux, macOS | `cargo nextest run -E 'test(orchestrator::promotion) or test(orchestrator::config)'`: table tests with an injected clock, synthetic journal lines and seeded `pending.json` for AC-1 to AC-23 and AC-25. |
| Windows, Linux, macOS | `cargo nextest run -E 'binary(orchestrator_promotion_e2e)'`: real router, `fake_sharer --running`, stub decider, an ORC-17.2 check-only session and barriers before evaluation and enqueue for AC-12, AC-26, AC-28, AC-29 and AC-30. |
| Windows, Linux, macOS | `cargo nextest run -E 'binary(orchestrator_operator_e2e)'` for AC-31; `cargo nextest run -E 'binary(orchestrator_delegate_e2e)'` for AC-33 and AC-34. |
| Windows | Point the data dir at a read-only folder, and put a file in place of the journal and of `pending.json`, to check AC-17, AC-21 and AC-22. |

Seed sample counts 49/50, ratios 979/980, a disagreement at positions recent_k and recent_k+1 and
samples one second inside and outside the window. Seed version and digest switches with samples
before and after, and a failed marker save followed by a restart. Seed a demotion whose marker and
journal row are both lost but whose attempt and human_action rows remain. Also seed session_cap and
repeated_prompt trips on two keys and a corrupt line mid-window. Use synthetic data only.

## Security / license review
Evidence comes from the orchestrator's own journal and pending store, so its integrity is that of the
data dir ACL (ORC-08). A same-user process that can rewrite them can also edit `orchestrator.toml`.
That is out of scope and no tamper-proofing is claimed. A lost write only removes evidence or keeps
a refusal. An operator credential holder can farm agreement by accepting recommendations. That holder
already has viewer input authority, and promotion still needs explicit Delegate opt-in in the file.
Humans shown a recommendation may rubber-stamp it (automation bias), which inflates agreement.
The floors and freshness limit this but do not remove it. No new crates; `sha2` arrives with ORC-05.1.

## Overlaps and existing work
ORC-22.1 defines the row fields, `version_verified` and `classify_pair`. ORC-21 defines trips and holds.
ORC-20 defines the `hard_risk` verdict. This item consumes them and adds `class_digest`, `not_promoted`,
two row kinds and a `promotion` pending-store section. ORC-07 owns the schema this item extends.
ORC-07/AC-9 and ORC-17/AC-7 are unchanged; the gate only narrows the ORC-17.2 exception. ORC-08 owns
the journal and pending store. ORC-15 and ORC-17.2 own version gating, which this gate requires as well.
Enabling a direct profile needs ORC-23.3. M2 Delegate needs ORC-23.4, which alone depends on ORC-14.1. ORC-18 picks supply most shadow samples.

## Open questions (owner to confirm)
- Defaults 50 samples, 980 permille, recent_k 20 and a 14-day window. Floors 20, 950, 10 and at most 30 days.
- Evidence store: the journal plus pending-store demotion markers (recommended) versus a separate `promotion.json`.
- Scope of resets: `class_digest` including the `[promotion]` table (recommended, conservative) versus
  resetting on ORC-07's whole-file `policy_revision`, which also resets when Recommend switches to Delegate.
- Corrupt journal line or pending store: reset every key (recommended, self-healing) versus blocking Delegate until local reconciliation.
- Permission classes are never promotable, which also removes ORC-08 allow-once automation under ORC-14
  in M2. Settled 2026-12-13 (owner-delegated, receipt on warpr-g6vqu); a promotion path for `permission_once:<tool>`
  would be a new item. ORC-15 verifies that permission menus escalate.
- Lapse: a promoted class drops back to Recommend once its window holds fewer than `min_samples`
  (recommended). The alternative, routing a fraction of delegated prompts back to shadow, would be a follow-up item.
- Automation bias: accept it and document it (recommended) versus blind shadow cards in ORC-18 for a sampled fraction.
- Diversity: no minimum number of distinct sessions (recommended for now) versus requiring three sessions per key.
- Check-only verification: settled. ORC-17.2 ("Session verification and check-only mode") runs the same verifier as
  activation for every Recommend enrollment and grants no writer (ORC-17/AC-14, AC-15). Without a verified binding or
  an allowlisted version tuple, every Recommend row keeps `version_verified = false` and no key promotes (fail-closed).

## References
- "Autonomous Software Factories with CLI Coding Agents" (deep research report), adoption roadmap.
- DESIGN §1 (Delegate), §7 (audit record), §8 (release criterion by adapter version).
- [ORC-07](ORC-07.md), [ORC-08](ORC-08.md), [ORC-14](ORC-14.md), [ORC-17](ORC-17.md), [ORC-18](ORC-18.md), [ORC-20](ORC-20.md), [ORC-21](ORC-21.md), [ORC-22](ORC-22.md).
