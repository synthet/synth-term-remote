---
id: ORC-17
title: Factory mode with an interim direct writer and unattended enrollment
priority: P0
score: tbd
effort: L
depends_on: [ORC-02, ORC-06, ORC-08, ORC-10, ORC-11, ORC-16, ORC-18.1]
milestone: M1.5
status: proposed
baseline: main 565970e (2026-12-12)
---

# [ORC-17] Factory mode with an interim direct writer and unattended enrollment

## Problem
An operator wants trusted sessions to answer routine Claude Code questions unattended before
the host gate ships. The server can check what it has received and serialize competing decisions.
Only the host can observe desktop input at the final write. The direct path is temporary, explicitly
unsafe and off by default. It offers at most one dispatch per prompt and no proof of delivery.

## Current state (565970e)
| Status | What | Where |
|---|---|---|
| Partial | A viewer with an executable role sends `WriteToPty`. The Hub overwrites the participant id and relays `WriteToPtyRequested`. The send helper discards channel errors. | `src/hub.rs` `Hub::handle_viewer_message`, `Session::send_sharer` |
| Conflict | The host checks the long-running-write feature, active long-running block and the role of a **present viewer**. An observer id fails that lookup. There is a rejection path and no positive PTY receipt. | synthet/warp 4903c2819 app/src/terminal/local_tty/terminal_view_adaptor.rs, app/src/terminal/shared_session/presence_manager.rs (`viewer_role`), `src/hub.rs` `RejectWriteToPtyRequest` |
| Conflict | The client supplies `x-synth-host`. The server keeps only the first 128 characters. A shared token proves access to the server, not the origin machine. | `src/server.rs` `HOST_LABEL_HEADER`, `src/hub.rs` `SharerLabels` |
| Partial | Resume replaces `ConnId` and may leave the last event number unchanged. Active prompt, input and UDI updates can also happen outside ordered PTY events. | `src/hub.rs` `Hub::resume_session`, `Hub::handle_sharer_message` |
| Missing | Atomic claim, attempt recovery, writer registration, enrollment trigger and live-menu encoder | ORC-08, ORC-10 and this item |

## Proposed change

### ORC-17.1 Shared dispatch and arbitration
Use one per-session decision record in the Hub for ORC-17 and ORC-18. Expose separate in-process
entry points for `Hub::orchestrator_write` and `Hub::operator_input`. Both consume a one-use
attempt permit and a validated option encoding. Neither accepts shell commands, API-supplied bytes
or arbitrary text. The operator path can ship without factory activation. Observe and Recommend
retain only ORC-04 receivers. Add no route for the automatic writer.

1. Register a distinct, visibly named service viewer for a write-capable session. Publish its
   presence before a request, count it as present and apply the server's viewer-role ceiling and
   sharer role changes. A revoked role stays revoked across attempts. Keep the identity out of
   viewer rejoin and ordinary viewer input paths. Never borrow the sharer's or a human's id.
   Send no resize, replay or role request on its behalf. Withdraw it on teardown. Correlate
   host rejections by participant and request id to the attempt. Check sizing with a real viewer.
2. When opening a live decision, bind session id, sharer `ConnId`, prompt id and generation,
   last event number (including `None`), viewer-input sequence, context revision, effective
   policy revision and an expiry. Couple the observer's screen to the counters at the time it
   was produced. A lagging consumer must never pair old bytes with a freshly sampled input
   sequence. Invalidate on disconnect, resume, loss of continuity, end, authority changes,
   dismissal or take-over. Advance the input sequence before forwarding accepted `WriteToPty`,
   `ExecuteCommand`, `SendAgentPrompt`, `SendControlAction`, `UpdateInput` and operator answers.
   Invalidate context on prompt, UDI or size changes, including a forwarded resize before echo.
3. In `src/orchestrator/direct_writer.rs` (new), after a quiet period re-recognize a stable live
   screen, verify its target and selected option against the original snapshot and recheck policy.
   Use ORC-03.2 captures for the exact version and menu. An arrow sequence depends on the current
   highlight even though ORC-06 treats highlight as cosmetic. Refuse unknown position or selection
   semantics. Send one bounded request containing the proven sequence. No speculative Enter,
   follow-up keystroke, fallback command or multi-step dialogue.
4. Reserve the decision, then persist intent via ORC-08 outside the Hub lock. A human may invalidate
   an automatic reservation until actual enqueue. Under the sessions lock, compare every bound field,
   pending owner, active role, running state and live connection again, consume the permit, and
   check the synchronous channel send result. Never hold the lock over disk, socket I/O or awaits.
   A winning operator answer advances the input sequence in that same critical section. A losing
   operation sends nothing. Once enqueued, neither actor may answer that prompt again, even on
   redraw or generation change. Require a witnessed close and a fresh prompt before the next attempt.
5. Record refused before dispatch, submitted on enqueue, rejected on correlated host refusal, or
   uncertain on lost status, timeout or restart after intent. A closed channel is a failed enqueue.
   A witnessed live prompt close before the deadline can retire a submitted record as
   `closed_unconfirmed` and allow a new question. It does not prove which input won. Suppress
   replay and automatic retries, including after reconnect. Block further automation on unresolved
   uncertainty until local review. Record ids, revisions, provenance and outcomes only.

### ORC-17.2 Activation and revocation
Require `mode = "delegate"`, `writer = "direct"`, `unsafe_direct_write = true`, an explicit
decider, delegated question class and a verified adapter/version. Reject incompatible combinations
at load. Restrict automatic answers to single-select, policy-eligible plain options. Escalate
permissions (including Windows without hooks), persistent grants, free text, ambiguous menus,
unknown targets and unsupported versions. No automatic permission changes or hook installation.
Use a separate direct-mode allowlist of tested version tuples, empty by default. Until trusted
version metadata is available require a controlled deployment with pinned, verified binaries.
A label, screen string or OSC plugin version alone cannot establish the running adapter version.
Require per-session attempt and time limits, a global concurrency cap and a cost ceiling for paid
calls. Reserve budget before starting work. Missing cost bounds or exhausted limits pause automation
and surface the decision. A human action revokes the pending attempt even if budget remains.

Treat `auto_enroll = { host = "…" }` as an exact selector only. Require an independently verified
peer-to-host binding, for example an isolated single-host instance behind authenticated ingress
that pins the host, replaces the header and prevents direct access. Validate the original value
before truncation. Without this binding, keep sessions unenrolled and require local enrollment.
Independent peer verification also gates automatic writes after local enrollment. A
manual enrollment cannot upgrade an unknown host to trusted. Reject duplicate selectors. Never infer identity from a title, working directory or tab.
Evaluate new live ids once, record the exact match and emit a notice and visible factory badge.
Resume of the same id never re-enrolls. Manual take-over, unenroll and a local stop switch cancel
outstanding work and suppress reactivation for that id until explicit local authorization.
Invalidate pending permits on config changes. A fresh share gets a new evaluation and no old attempt.
Persist a host-level automation hold for unresolved attempts when execution identity is unavailable.
A new share or process restart cannot lift it. Clear it only through local reconciliation.
For console deployments provide a local stop through graceful shutdown. Revoke permits before
draining tasks and require a safe configuration before restarting.

**Session verification and check-only mode.** Session verification is one check shared by
activation and check-only mode. It passes only when the session's host has the independently
verified peer-to-host binding above and the running (adapter id, recognizer version, Claude Code
version) tuple is in `direct_versions` under a controlled deployment with pinned, verified
binaries. A label, screen string, OSC plugin version or manual enrollment never satisfies it.
It runs once per live session id, again on a config change, and keeps its result across a resume
of the same id. Any failure or missing input reports the session unverified.
Activation is session verification plus the writer grant. Check-only mode is session verification
alone. It runs for every Recommend enrollment and needs no new config key. It is not a `writer`, so
ORC-07's rule that only Delegate may select a writer still holds at load. It creates no service
viewer, permit, reservation or budget and never moves a session above Recommend. Its only output
is the session's verification result, which ORC-23.3 copies into `version_verified`. With no
verified binding or an empty `direct_versions`, every Recommend session is unverified and no
ORC-23 key promotes.

**Fresh activation.** A fresh activation is only an explicit local action that enables the direct
profile: a config change plus a local enrollment. Reload, restart, reconnect, resume, re-share,
auto-enrollment and raised limits never qualify. It differs from the per-id fresh evaluation a new
share gets, which resets nothing. A fresh activation resets ORC-21's carried attempt, time and cost
counters for the binding and profile, and never clears an ORC-21 hold.

### ORC-17.3 Release and retirement
Exercise the real router and service identity against a fixture-driven sharer and a real disposable
Windows session. Keep activation disabled for unverified host/adapter combinations. At ORC-14
cutover invalidate direct permits, reconcile outstanding attempts and require explicit migration
to `writer = "host_gate"`. Reject retired direct profiles. A missing or dropped host link never
reactivates direct automation. Keep ORC-18's human transport independent.

## Acceptance criteria
- **ORC-17/AC-1**: The Hub shall register a present service viewer, reject external rejoin under its id and refuse writes on absent, reader or revoked roles while leaving observers passive.
- **ORC-17/AC-2**: The Hub shall reject a stale connection, decision, event, input sequence, context, policy, expiry or reservation under the same lock as enqueue and send nothing on ineligible run state, gap or replay.
- **ORC-17/AC-3**: Each accepted human input path above, take-over or context change before enqueue shall invalidate the pending automatic attempt even without PTY output.
- **ORC-17/AC-4**: The encoder shall produce exactly the captured sequence for the current verified highlight and option, and refuse unproven mappings.
- **ORC-17/AC-5**: Concurrent submissions shall enqueue at most one request per prompt, with durable intent first and zero sends on persistence failure.
- **ORC-17/AC-6**: Channel failure, correlated rejection and uncertain delivery shall be distinguishable in the audit record. None shall retry or claim confirmed delivery.
- **ORC-17/AC-7**: Invalid direct configuration shall fail closed. Require trusted host and version, remaining time, attempt and cost budgets, explicit Delegate opt-in and eligible single-select questions for every automatic dispatch.
- **ORC-17/AC-8**: An unverified, ambiguous, overlong or mismatched host shall never auto-enroll. A trusted unique match shall bind only the new live id and emit one enrollment notice and a factory badge.
- **ORC-17/AC-9**: Resume, reload and discovery shall not undo local suspension or reuse stale attempts. A new id shall require a fresh evaluation subject to all unresolved holds.
- **ORC-17/AC-10**: Stopping factory mode or switching to the host gate shall invalidate direct permits and prevent automatic downgrade.
- **ORC-17/AC-11**: The scripted race suite shall show one exact request on success, zero automatic requests on invalidation, and no duplicate after redraw, crash or reconnect.
- **ORC-17/AC-12**: Before enabling a host/adapter combination, the verifier shall record one correct real-host selection, one denied-role negative control and unchanged viewer sizing with the service viewer present.
- **ORC-17/AC-13**: Both ORC-17.1 and ORC-17.2 PRs shall record a threat-modeling-agentic-tools review, including the residual desktop race and trust boundary.
- **ORC-17/AC-14**: While a Recommend enrollment runs in check-only mode, the orchestrator shall run the same session verification as activation and grant no service viewer, permit, reservation or budget.
- **ORC-17/AC-15**: If the host binding, the allowlisted version tuple or the controlled deployment cannot be verified for a live session id, then session verification shall report that session unverified.
- **ORC-17/AC-16**: The orchestrator shall count only an explicit local action that enables the direct profile, a config change plus a local enrollment, as a fresh activation, and never a reload, restart, reconnect, resume, re-share, auto-enrollment or raised limit.
- **ORC-17/AC-17**: When a fresh activation occurs while an ORC-21 hold applies to the binding and profile, the orchestrator shall keep the hold.

## Test plan
| Platform | How |
|---|---|
| Windows, Linux, macOS | `cargo nextest run -E 'test(hub) or test(direct_writer) or test(orchestrator)'`. Include `src/hub_tests.rs` and `src/orchestrator/direct_writer_tests.rs` (new). Use barriers before and after intent, and exercise both interleavings of operator versus automation. |
| All | `cargo nextest run -E 'binary(orchestrator_factory_e2e)'` in `tests/orchestrator_factory_e2e.rs` (new). Extend `examples/fake_sharer.rs` with presence/role assertions and rejection simulation. Feed sanitized ORC-03.2 captures as live output under `--running`, with a gated stub decider and disposable test credentials. |
| Windows | Exercise AC-12 on a disposable real host, record versions, role and visible next state. Verify manual recovery after an ambiguous delivery. |

## Security / license review
The terminal and model output are untrusted. A convincing fake menu can still be drawn by a process.
An unobserved desktop key need not echo, and input can change between enqueue and host processing.
The direct path guarantees cancellation only for invalidations observed before enqueue. Reserve
the full desktop guarantee for ORC-13/14. Keep factory use to isolated, trusted workloads with
bounded policy, a local stop control and audited revocation. No protocol revision change.

## Overlaps and existing work
ORC-07 owns the config shape, ORC-08 owns policy and durable permits, ORC-10 owns job cancellation,
ORC-11 owns tray rendering and ORC-18 owns operator routes. Only ORC-17.3 depends on ORC-18.1.
ORC-14 retires the automatic branch of the shared dispatch mechanism.
