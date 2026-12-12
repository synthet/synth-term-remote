---
id: ORC-18
title: Operator approval API and ntfy notifications
priority: P0
score: tbd
effort: L
depends_on: [ORC-02, ORC-06, ORC-08, ORC-10, ORC-17.1]
milestone: M1.5
status: proposed
baseline: main 565970e (2026-12-12)
---

# [ORC-18] Operator approval API and ntfy notifications

## Problem
An operator needs one queue across live sessions, including sessions with no automatic authority.
Taking a turn from the phone must invalidate a slow verdict even when the PTY has not echoed any
input. DESIGN §4 and §7 require one pending question per session and human priority.

## Current state (565970e)
| Status | What | Where |
|---|---|---|
| Exists | Single shared credential, bearer or cookie, no per-user identity | `src/auth.rs` `is_authorized` |
| Partial | Missing Origin passes, scheme is stripped and forwarded host is trusted | `src/auth.rs` `is_same_origin_or_native`, `src/server.rs` `check_ws_auth` |
| Partial | Authenticated session list, no pending questions or event stream | `src/server.rs` `router`, `list_sessions`, `AppState` |
| Partial | Viewer writes check role and participant id. The sender ignores errors | `src/hub.rs` `Hub::handle_viewer_message`, `Session::send_sharer` |
| Missing | Approval API, notification worker, manual cross-session queue | `src/lib.rs` |

## Proposed change
**ORC-18.1.** Mount routes under `/api/orchestrator` in `src/server.rs` only when enabled.
Give handlers a narrow operator handle in `src/orchestrator/operator.rs` (new). Keep ORC-10's
observer and recommendation workers structurally incapable of input. With `observe_all = true`,
start Observe for existing and newly live unenrolled sessions. Reuse one pipeline per session,
switching on enrollment changes and invalidating old cards. No workspace access, provider call,
enrollment, input or automatic grant follows from observing. Close cards on end, replay or gaps.
Honor take-over suspension until explicit local resume. Keep the session suspended across discovery and reconnect.

Use `auth::is_authorized` with a single unambiguous credential. A native bearer can omit Origin.
Reject duplicate credentials, mixed auth and unexpected origins. Require cookie requests, including
SSE, to present one exact trusted Origin (scheme, host and effective port). Reject missing, null or
malformed values. Configure the public origin explicitly for a TLS proxy, ignoring untrusted forwarded
headers. Without a trusted origin disable cookie access here. Require JSON for mutations, cap body
sizes, reject extra fields, rate-limit requests and streams, disable caching and cross-origin reads.
Apply auth before lookup, body processing or subscription. Recheck the configured viewer role and
participant role for mutations. Reader gets a read-only queue. No token in the URL. Browser GETs without Origin cannot use cookie auth on these routes. Native Android uses bearer authentication including SSE.

| Method and suffix | Contract |
|---|---|
| GET `/queue` | Versioned snapshot with opaque revision, oldest first, decision id as tie-breaker. Each row contains decision id, session id, nullable untrusted host label, age, status, generation, question, ordered option ids and labels, actionability and reason, nullable recommendation, rationale and bounded redacted excerpt. Bound strings, strip terminal controls and paginate large snapshots under a fixed revision. |
| POST `/decisions/{id}/answer` | Strict `{option_id, expected_generation}`. Resolve session, prompt and captured input mapping from server state. Accept only currently offered actionable options. Return 202 with attempt id and submitted status after enqueue. |
| POST `/decisions/{id}/dismiss` | Strict `{expected_generation}`. Cancel this question including its automatic job, suppress identical redraws until close or material change, return 204. No PTY input. |
| POST `/sessions/{id}/take_over` | Empty JSON object. Idempotently suspend the live session via ORC-10, cancel outstanding jobs, return 204. Disclose any already submitted attempt in status. No implicit resume. |
| GET `/events` | Authenticated SSE carrying queue invalidations only. |

Use 400 for malformed input, 401 for absent or invalid credentials, 403 for forbidden origin or
role, 409 for a stale, consumed, unavailable or changed question and 422 for an invalid choice.
Unrecognized ids disclose no other sessions. Use 403 for an intrinsically read-only caller and 409 for a previously valid card whose grant was revoked. A 409 requires a fresh snapshot and a new human pick.
Never silently update the snapshot underlying an old decision id. Rotate the id on a new input
fence even if a cosmetic redraw leaves the recognizer generation unchanged. Keep dismissal and
consumption keyed to the underlying prompt so rotation cannot resurrect a dispatched choice.

**Version 1 fixtures.** Use opaque strings for ids, generations and revisions. Keep age in
nonnegative integer seconds. Include a bounded, expiring list of recent outcomes by decision id
in the snapshot, separate from pending items. A client that lost the POST response reconciles
against that list. If the outcome has expired, show unknown and require manual inspection.
A snapshot cursor is bound to its revision. Restart pagination on conflict and never merge revisions.

```json
{
  "version": 1,
  "revision": "r8",
  "items": [{
    "id": "d2", "session_id": "s4", "host": "lab", "age_seconds": 12,
    "generation": "g6", "status": "pending", "question": "Which report?",
    "options": [
      {"option_id": "a", "label": "Short", "actionable": true, "reason": null},
      {"option_id": "b", "label": "Full", "actionable": true, "reason": null}
    ],
    "recommendation": null, "rationale": null, "excerpt": null
  }],
  "recent_outcomes": [],
  "next_cursor": null
}
```

For this card POST `{"option_id":"a","expected_generation":"g6"}` to
`/api/orchestrator/decisions/d2/answer`. On enqueue return 202 with
`{"decision_id":"d2","attempt_id":"p3","status":"submitted"}`. Return a bounded
`{"error":"stale_decision"}` on conflict. SSE sends `event: invalidate` with a JSON
revision. A stale response or newer revision never silently changes a user's selection.

**Human write path.** A pick is explicit viewer input in any mode, including unenrolled Observe.
It does not require automatic eligibility or enable Delegate. Only offer capture-verified single-step
choices on stable, live, running targets. Unverified permissions, free text and unsupported navigation
stay visible with a reason and a link to the viewer. Display model advice separately from options.
Do not accept bytes, commands, session overrides, enrollment or profile changes from the card.

1. Serialize human actions and automatic dispatch per session. Revalidate prompt identity, generation,
   mapping, deadline and current role. Reserve the decision and cancel the outstanding verdict.
   Persist the ORC-08 human attempt intent before enqueue. Fail closed on persistence failure.
2. `Hub::operator_input` reuses the ORC-17.1 shared transport and its visible authorized participant.
   Under the same Hub lock compare the original session, sharer connection incarnation, event number,
   viewer input sequence, context and policy revisions and live reservation. Keep blocking I/O outside the lock.
   Atomically consume the reservation, advance the human input sequence and enqueue once. A concurrent
   tab, phone, reconnect or role change that won first invalidates this answer. A human can revoke
   an automatic reservation until enqueue. A committed dispatch locks that prompt until observed close.
3. Distinguish send failure, host rejection, submission and uncertainty in the journal. Never retry a
   mutation after timeout, restart or lost response. A submitted attempt cannot be recalled. Preserve
   this arbitration when ORC-14 replaces automatic dispatch. Local desktop input remains invisible
   until the host reports it. Never promise a desktop race guarantee on a viewer write.

**ORC-18.2.** Use bounded per-subscriber streams with heartbeat and a revision on initial connect.
Subscribe and refetch the snapshot, refetch again on a racing change, reconnect, lag or reset.
Disconnect slow clients. Include a polling fallback. Never let clients or notifications stall the Hub.
In `src/orchestrator/notify.rs` (new), coalesce queued changes and rate-limit sends to a configured
HTTPS ntfy origin. Read one validated topic segment from a private file outside git. No redirects,
credential reuse, request URL logging or session identifiers. Set a deadline and bounded backoff.
Default message is a count and `Click: synthrc://queue`. Explicit `include_question = true` permits
only a bounded redacted question when session disclosure is authorized. Otherwise send counts only.
Private topic access controls are recommended even with a random name. A failed push leaves the
queue intact and emits a sanitized health signal.

## Scope / non-goals
No public enrollment, arbitrary input endpoint, new embedded UI, individual attribution or delivery
guarantee. A token holder already has broad viewer access. The server cannot prove physical human intent.

## Acceptance criteria
- **ORC-18/AC-1**: With the operator API disabled, the server shall expose no operator routes.
- **ORC-18/AC-2**: For every route including SSE, the server shall enforce the credential, origin and role matrix above before disclosing a row or changing state.
- **ORC-18/AC-3**: With observe_all enabled, the supervisor shall expose existing and new live unenrolled questions exactly once without provider calls, enrollment or automatic input.
- **ORC-18/AC-4**: The queue shall return bounded, redacted and correctly attributed snapshot rows in deterministic order across identical menus and enrollment changes.
- **ORC-18/AC-5**: For an explicit valid pick in each mode, the operator path shall submit exactly one mapped viewer request after durable intent and advance the human input sequence.
- **ORC-18/AC-6**: If generation, prompt, connection, event number, viewer input sequence or authority has changed, the answer endpoint shall return 409 without writing.
- **ORC-18/AC-7**: Across simultaneous answers, delayed verdicts, redraws and lost responses, the shared arbiter shall permit at most one submission for the prompt.
- **ORC-18/AC-8**: For invalid options, arbitrary bytes, unsupported mappings, persistence failure or disconnection, the server shall submit no input.
- **ORC-18/AC-9**: Dismiss and take_over shall cancel the corresponding automation without input for the specified prompt or session respectively.
- **ORC-18/AC-10**: The operator journal shall distinguish submission, rejection and uncertainty without replaying an unresolved attempt or recording raw content.
- **ORC-18/AC-11**: On initial subscription, change, lag or reconnect, SSE clients shall be able to converge to the authoritative snapshot without exposing question text in the stream.
- **ORC-18/AC-12**: With default notification privacy, the publisher shall send only a count and fixed queue link without any session, prompt or credential data in the message.
- **ORC-18/AC-13**: Only with explicit disclosure consent and include_question enabled shall the publisher include a bounded redacted question.
- **ORC-18/AC-14**: Under burst load, a slow subscriber, invalid topic, redirect or provider outage, the notification path shall bound work and preserve queue availability without leaking the destination or token.
- **ORC-18/AC-15**: Both implementation PRs shall record a threat-modeling-agentic-tools review covering authentication, replay, terminal authority and disclosure.

## Test plan
| Platform | How |
|---|---|
| Windows, Linux, macOS | `cargo nextest run -E 'binary(orchestrator_operator_e2e)'` in `tests/orchestrator_operator_e2e.rs` (new), plus `cargo nextest run operator` |
| Windows real host | Verify participant visibility, role denial and actual menu selection on a disposable terminal before enabling picks. |

Use a barrier before enqueue, reconnect with unchanged event number, two phones and a slow decider.
Assert sharer message counts and final journal states. Test absent, malformed and cross-scheme Origin,
spoofed proxy headers, invalid bearer plus valid cookie, reader and revoked role, oversized JSON,
forced storage failure, stream overflow and secret sentinels in a local mock ntfy sink and logs.

## Security / license review
The queue aggregates sensitive terminal data. Keep excerpts in memory, sanitize labels and rationale,
and avoid logging bodies. Verify HTTP and stream dependency versions and licenses before pinning.

## Overlaps and existing work
Reuse ORC-07 configuration, ORC-08 pending store, ORC-10 supervisor and ORC-17.1 arbitration.
ORC-18.1 depends only on the shared ORC-17.1 transport within ORC-17. Its factory tests follow in ORC-17.3.
ORC-19 consumes this contract. Publish sanitized success, stale, unavailable and SSE fixtures together.

## Open questions (owner to confirm)
Recommend opt-in operator routes, explicit trusted cookie origin and count-only ntfy for all sessions.

## References
- DESIGN §4 and §7, ORC-06, ORC-08, ORC-10, ORC-14, ORC-17.
- [ntfy click actions](https://docs.ntfy.sh/publish/#click-action) support URIs handled by other apps. Verify dispatch on the target Android build.
