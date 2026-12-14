---
id: ORC-21
title: Loop detection with a rolling automatic-answer cap
priority: P1
score: tbd
effort: M
depends_on: [ORC-03, ORC-06, ORC-07, ORC-08, ORC-10, ORC-11, ORC-17.2, ORC-18.1, ORC-23.1]
milestone: M1.5
status: proposed
baseline: main 565970e (2026-12-12)
---

# [ORC-21] Loop detection with a rolling automatic-answer cap

## Problem
An unattended agent can loop: it asks a question, takes the automatic answer and asks the same
question again. ORC-17.2 bounds attempts, time and cost per session, but nothing tracks repetition
across prompts or the automatic-answer rate, and a reshare or restart can start those budgets
afresh. Model output cannot police itself. A deterministic guard must cap automation
independently of any decider, return control to a human and stay tripped until a local person
clears it.

## Current state (565970e)
| Status | What | Where |
|---|---|---|
| Missing | Orchestrator, prompt fingerprint, pending store and enrollment registry | `src/lib.rs`; ORC-06.1, ORC-08.3, ORC-07.2 |
| Partial | Resume keeps the id; a failed resume re-shares under a new id | `src/hub.rs` `Hub::resume_session`; ORC-02 |
| Partial | The host label is client-supplied and unverified | `src/hub.rs` `SharerLabels`; ORC-17.2 adds a verified binding |
| Partial | The test sharer emits one fixed block and cannot replay captures | `examples/fake_sharer.rs` `parse_options` (`--running`, `--alt-screen`, `--pwd`, `--output`) |
| Missing | Repetition tracking, rate cap, durable budget carry-over and a sticky trip | this item |

## Proposed change

### ORC-21.1 Guard, rate cap and persistence
`LoopGuard` in `src/orchestrator/loop_guard.rs` (new) maps state, an event and an injected
`now` (unix seconds) to `Proceed` or `Escalate(reason)`. No I/O, randomness or system clock;
ORC-08 `evaluate()` stays unchanged and clock-free. The guard runs for every enrollment whose
profile is Delegate, including while suspended or held. Observe and Recommend profiles create no
guard state. It counts and refuses only actor = orchestrator. ORC-18 operator answers share
`record_intent` (ORC-17.1) but are never counted or refused by the guard.

1. **Fingerprint.** Reuse ORC-06's normalized material fingerprint (question, option labels and
   order, kind, `operation`), not `prompt_id` or generation. Store only a salted SHA-256 digest
   (sha2 from ORC-05.1) truncated to 16 bytes. Keep at most 32 per session, evicting the least
   recently opened; the hourly cap still bounds a wider cycle.
2. **Repeated prompt.** A re-opening is an ORC-06 `Opened` whose digest's previous prompt was
   answered automatically. Openings after a human answer, dismissal or escalation, `Updated`
   events and cosmetic redraws are not counted. Before any decider call, trip with
   `repeated_prompt` when one digest reaches `repeat_reopens` re-openings within
   `repeat_window_secs`. ORC-17 allows one dispatch per prompt, so a re-opening follows a
   witnessed close and has a new `prompt_id`.
3. **Rate cap.** Trip with `session_cap` when an orchestrator permit would exceed
   `max_answers_per_hour` automatic submissions per verified host binding and profile in the last
   3600 s. ORC-17.2's per-session attempt, time and cost limits keep their meaning and owner; this
   item adds no second cap for them.
4. **Counting point.** Check the rate cap and count the submission at ORC-08 `record_intent`, in
   the same atomic `pending.json` write as the intent. A failed save issues no permit
   (ORC-08/AC-16). Refused, rejected and uncertain attempts stay counted.
5. **Persistence.** A `loop_guard` section in `PendingStore` (`src/orchestrator/journal.rs`, proposed, ORC-08)
   holds per-session digests and re-opening timestamps, and per-binding-and-profile
   hourly entries and holds. ORC-21.2 adds the carried ORC-17.2 counters to the same section.
   Config reload and restart continue from the stored values. Session rows for ids not live at
   load are dropped. A backward clock step frees nothing: entries stamped after `now` still count.
6. **Lost state.** A corrupt or unreadable store (ORC-08/AC-19) sets one store-wide
   `guard_state_lost` hold over every Delegate enrollment. It clears only on an explicit local
   Resume (tray or `OrchestratorHandle::resume`) after the rebuilt store has saved successfully.
   That Resume is journaled `resumed_local` with reason `guard_state_lost`. Before a successful
   save, Resume is refused.
7. **Config.** An optional `[profiles.<name>.loop_guard]` table in `src/orchestrator/config.rs` (proposed, ORC-07)
   with `deny_unknown_fields`. Omitting it applies defaults; the guard cannot
   be turned off. Each key has a default and a ceiling: `repeat_reopens` 2/10,
   `repeat_window_secs` 900/86400 and `max_answers_per_hour` 20/120. Reject zero, out-of-range
   values and the table on non-Delegate profiles. Document the keys in
   `config/orchestrator.example.toml` (proposed, ORC-07).

### ORC-21.2 Trip wiring and loop end-to-end test
`SessionPipeline` (`src/orchestrator/decision.rs`, proposed, ORC-10) consults the guard on
`Opened`. `record_intent` consults it before each orchestrator permit. On a trip:
1. Append the `tripped` journal row (ORC-08.2), then persist the trip and a hold keyed by the
   ORC-17.2 verified binding and profile. Append the row even if the `pending.json` save fails,
   and hold the binding in memory. At load, a `tripped` row with no later `resumed_local` row
   for the same binding and profile re-creates the hold. This is the journal reconstruction
   pattern ORC-23 uses. If the journal append also fails, the store-wide `guard_state_lost` hold applies.
2. Treat the trip as an ORC-17.1 authority change. Advance a per-enrollment `guard_epoch` (new)
   that each reservation binds, so an in-flight reservation fails its enqueue comparison. An
   already enqueued write cannot be recalled. It keeps its ORC-17 status and is not retried.
3. Cancel the outstanding decider job (ORC-10) and revoke direct permits (ORC-17.2).
4. On `repeated_prompt`, call ORC-23 `PromotionGate::demote(key, repeated_prompt)` for the tripping
   prompt's `PromotionKey { profile, class, adapter }`. A `session_cap` trip demotes no key; its
   hold is enough. A failed demote leaves ORC-23's store unavailable, and the trip still proceeds.
5. Mark the enrollment `GuardSuspended { reason }` in `src/orchestrator/enroll.rs` (proposed,
   ORC-07). This is distinct from ORC-10's `Manual`. Rebuild with ORC-10's Recommend constructor,
   which has no write handle (ORC-10/AC-4). Never move to a more permissive mode.
6. Escalate the current prompt. Journal `loop_guard` records with `event` (`tripped`,
   `hold_applied`, `resumed_local`), `reason`, verified binding id, profile, digest, count, limit,
   window and the cancelled attempt id. A `repeated_prompt` trip row also carries the ORC-22.1 `decision_class`
   and `adapter_version` of the tripping prompt so ORC-23 can tie it to one key. Raise the ORC-11 escalation notice.

**Carried budgets.** The `loop_guard` section also holds ORC-17.2's consumed attempt, time and
cost counters for each verified binding and profile. They carry across sharer resume, a reshare
under a new id with the same binding and profile, config reload and restart. They reset only on
a local Resume or a fresh ORC-17.2 activation. An activation is the explicit enabling of the
direct Delegate profile, not the per-id evaluation a reshare gets. This makes ORC-17.2's limits
apply per binding until reset. ORC-17's ACs are unchanged.

A new id matching a held binding and profile gets ORC-17.2's fresh evaluation. It still enrolls no
higher than Recommend until the hold clears, which covers reshare and auto-enrollment. A label
without an ORC-17.2 binding never keys, matches or clears a hold. Unbound sessions have no
automatic writer.

Only a local tray Resume (ORC-11 `UiAction::Resume`) or `OrchestratorHandle::resume` (ORC-10.2)
clears a trip. It resets the session's digests and the binding's hold, hourly entries and carried ORC-17.2
counters. Delegate returns only after a fresh ORC-17.2 activation check, which is
ORC-17.2 session verification run again (not a fresh activation), and,
for a demoted key, ORC-23 re-promotion. These do not clear a trip: sharer resume
(`Hub::resume_session`), reshare, auto-enrollment, `reload_config`, restart, raised limits and
ORC-18 operator routes. A human may still answer the escalated card through ORC-18. The tray
Status column shows `suspended: <reason>`. The ORC-18 queue row carries the reason code in its
existing `status` string.

`examples/fake_sharer.rs` gains `--loop-capture <path>` and `--loop-count <n>`. They play the
menu from a sanitized ORC-03.2 capture. After each `WriteToPtyRequested` the sharer plays the
capture's post-answer frames, so ORC-06 sees `Closed`, then replays the menu, up to n times.

## Scope / non-goals
In: re-opening detection, an hourly automatic-answer cap, durable carry-over of the hold and of
ORC-17.2 counters, local Resume and a looping e2e test. Out: model-based loop judgment, retries,
stall detection, new attempt, time or cost limits (ORC-17.2), and guards on Recommend-only profiles.
ORC-08 policy rules and ORC-18 v1 row fields are unchanged. No terminal input capability is
added. With `orchestrator.toml` absent, nothing changes (SPEC/AC-5).

## Acceptance criteria
- **ORC-21/AC-1**: When one fingerprint digest reaches repeat_reopens re-openings after automatic answers within repeat_window_secs, the guard shall return Escalate(repeated_prompt) before any decider call.
- **ORC-21/AC-2**: If a prompt reopens after a human answer, dismissal or escalation rather than an automatic answer, then the guard shall count no re-opening.
- **ORC-21/AC-3**: When a prompt is redrawn cosmetically or updated to a new generation, the guard shall count no re-opening.
- **ORC-21/AC-4**: If an orchestrator permit would exceed max_answers_per_hour for the binding and profile, then record_intent shall return Escalate(session_cap) without a permit.
- **ORC-21/AC-5**: When record_intent handles an ORC-18 operator answer, the guard shall neither count nor refuse it.
- **ORC-21/AC-6**: The guard shall save each counted orchestrator submission in the same pending.json write as its ORC-08 intent and issue no permit when that write fails.
- **ORC-21/AC-7**: When the store reloads after a restart, a config reload or a backward clock step, the guard shall retain every trip, hold, hourly entry and future-stamped entry.
- **ORC-21/AC-8**: If pending.json is corrupt or guard state cannot load, then the guard shall apply one store-wide guard_state_lost hold over every Delegate enrollment.
- **ORC-21/AC-9**: When tests run with sentinel question, option and token text, the guard's pending records and journal lines shall contain none of them.
- **ORC-21/AC-10**: If a loop_guard table is malformed, out of range or set on a non-Delegate profile, then the loader shall reject the configuration.
- **ORC-21/AC-11**: While no Delegate profile is loaded, the guard shall create no state and alter no behaviour.
- **ORC-21/AC-12**: When the guard trips, the pipeline shall cancel the outstanding decision, revoke direct permits and rebuild the enrollment at Recommend with no write-capable handle.
- **ORC-21/AC-13**: If a reservation bound to an earlier guard_epoch reaches the ORC-17.1 enqueue check, then the Hub shall refuse it and send nothing.
- **ORC-21/AC-14**: When a repeated_prompt trip occurs, the pipeline shall call PromotionGate::demote for the tripping prompt's (profile, decision class, adapter version) key.
- **ORC-21/AC-15**: When a session_cap trip occurs, the pipeline shall demote no promotion key.
- **ORC-21/AC-16**: If saving the hold to pending.json fails, then the orchestrator shall still append the tripped journal row and re-create the hold at the next load from a tripped row without a later resumed_local row for that binding and profile.
- **ORC-21/AC-17**: When a session resumes or reshares under a new id with the same verified binding and profile, the orchestrator shall continue its ORC-17.2 attempt, time and cost counters from the persisted values until a local Resume or fresh ORC-17.2 activation resets them.
- **ORC-21/AC-18**: While a trip or hold is active, the orchestrator shall keep the session and any new id matching the held binding and profile at Recommend or lower across sharer resume, reshare, auto-enrollment, reload and restart.
- **ORC-21/AC-19**: When a local tray Resume or OrchestratorHandle::resume targets a tripped session, the orchestrator shall clear its trip, hold and carried counters and restore Delegate only after a fresh ORC-17.2 activation check.
- **ORC-21/AC-20**: While the store-wide guard_state_lost hold is active, the orchestrator shall clear it only on a local Resume after a successful save of the rebuilt store and journal that Resume as resumed_local.
- **ORC-21/AC-21**: The operator API shall expose no route or action that clears a trip or hold.
- **ORC-21/AC-22**: When the guard trips, the tray row and ORC-18 queue status shall show the reason code with no new field in the version 1 row.
- **ORC-21/AC-23**: When fake_sharer replays a looping ORC-03.2 capture with closes between menus, the e2e test shall see at most repeat_reopens automatic requests for that fingerprint, then none, plus an escalated card, a suspended row and one demote call.
- **ORC-21/AC-24**: Both ORC-21.1 and ORC-21.2 PRs shall record a threat-modeling-agentic-tools review covering reshare evasion, counter loss, operator-path isolation and the trip-versus-enqueue race.

## Test plan
| Platform | How |
|---|---|
| Windows, Linux, macOS | Run `cargo nextest run -E 'test(orchestrator::loop_guard) or test(orchestrator::journal) or test(orchestrator::config)'` with `src/orchestrator/loop_guard_tests.rs` (new). Use synthetic `RecognizedPrompt` values and an injected clock. Cover the N-1/N boundaries, human-answered reopenings, operator-actor intents, backward clock steps, 33-digest eviction, carry-over across a new id, a failed save, a corrupt store and secret sentinels. |
| Windows, Linux, macOS | Run `cargo nextest run -E 'binary(orchestrator_loop_guard_e2e) or test(orchestrator::decision)'` in `tests/orchestrator_loop_guard_e2e.rs` (new). Use `fake_sharer --running --loop-capture`, a gated stub decider, an ORC-23 gate spy and a barrier that trips between reservation and enqueue, and a forced `pending.json` failure at trip followed by restart. Then run sharer resume, reshare, reload, restart and a local Resume, and count sharer messages. |
| Windows | Manually check the tray for `suspended: repeated_prompt`, the balloon, a refused Resume before the store rebuilds, and Resume restoring Delegate only with a valid ORC-17.2 activation. Put screenshots in the PR. |

## Security / license review
Terminal text is hostile and can vary a question to avoid digest matching. The hourly cap and
ORC-17.2's limits bound that case. The guard only removes authority and never touches human
operator answers. A hold needs an ORC-17.2 binding, so a spoofed label can neither clear nor evade
one. Salted digests keep question text off disk. They do not hide it from a reader of the data
dir, which already holds the token. A persistence failure holds automation. No new crates.

## Overlaps and existing work
ORC-06 owns the fingerprint. ORC-08 owns the journal, the intent and the store format this item
extends. ORC-10 owns cancellation and the no-write constructors. ORC-17 owns per-session attempt,
time and cost limits (AC-7), suspension across resume (AC-9), revocation (AC-10) and binding; this
item makes those counters durable per binding. ORC-23 owns `PromotionGate::demote` and
re-promotion. ORC-11 renders Status and Resume. ORC-18 shows the escalated card and has no
clearing route. ORC-14 is asked to keep `record_intent` as the permit point for `host_gate`.

## Open questions (owner to confirm)
- Defaults and ceilings in ORC-21.1 step 7. Measure them on ORC-03.2 captures and a repair-loop run.
- Reshare: re-opening history resets on a new id. The hold, hourly entries and ORC-17.2 counters
  carry per binding and profile (recommended).
- Reason codes are `repeated_prompt`, `session_cap` and `guard_state_lost`. Queue `status` values match them.
- Recommend-only profiles get no guard (recommended).
- Make ORC-21.2 a prerequisite for enabling factory profiles (ORC-17.3, M1.5 exit gate) (recommended).
- Console deployments lack a local Resume and stay held until one exists (recommended).

## References
- Autonomous Software Factories with CLI Coding Agents (deep research report). It covers bounded
  self-healing, caps independent of the model, and escalation.
- DESIGN.md §4 and §7; ORC-06, ORC-08, ORC-10, ORC-11, ORC-17, ORC-18, ORC-23.
