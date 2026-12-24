# Factory mode, agent deciders and Android approvals

**Reviewed plan · 12 December 2026 · Synth Term Remote**

Start with the recorder and run-state work. Ship the manual queue as soon as the shared
viewer transport passes its controls. Keep automatic direct writes disabled until the
operator accepts the desktop race and a real host validates the selected version and key map.
The host gate remains the production destination.

This review extends [the orchestrator spec](spec.md) and preserves [the original design](DESIGN.md).
The owner selected a spec delta followed by M0 work, all four additional deciders, a temporary
unsafe server writer followed by host gating, and a native Kotlin/Compose client using ntfy.
This document plans execution. It does not grant deployment or provider access.

## Audit findings that change the implementation

| Priority | Evidence | Required change and proof |
|---|---|---|
| Blocker | In `src/hub.rs`, `handle_viewer_message` substitutes a viewer id. Synth Term checks the feature flag, active long-running block and a present viewer with execution rights. | Register a dedicated visible viewer in ORC-17.1. Keep the observer passive. Verify presence, denied role, revocation and unchanged sizing on a real host before enabling either kind of pick. |
| Blocker | `sharer_create` in `src/server.rs` takes the first 128 characters of a client-supplied header. One shared token covers all sessions. | Use the label only as a selector. Bind the peer independently at a trusted ingress or by pairing. Refuse duplicate selectors, unverified identities and truncation. A spoofed label must trigger zero grants, exports or writes. |
| Blocker | A desktop key can go unreported. A viewer change need not produce an ordered event. Resume can replace the connection at the same event number. | Limit SPEC/AC-3's interim guarantee to invalidations seen before enqueue. Compare an immutable snapshot and consume the single permit under the Hub lock. Only the host can enforce the final desktop check. |
| Blocker | `Session::send_sharer` discards send errors. The protocol can reject a PTY request but supplies no positive delivery receipt. | Check enqueue result. Respond 202 for submission only. Never treat a timeout, disappearance or prompt close as proof of success. Quarantine uncertainty and never resend. |
| High | `is_same_origin_or_native` accepts absent Origin and strips the scheme. `is_authorized` accepts either valid credential. | Reject ambiguous credentials. Require an exact configured origin for cookies. Check role, stream access, body limits and cross-origin failures independently. Never grant a writer to a read-only deployment. |
| High | The recorder joins as a viewer. The fake sharer's `report` does not report every message. | Inspect the entire protocol at a test peer. A quiet console cannot prove a recorder never resized or wrote. A scripted host cannot prove real viewer authorization. |
| High | A model can choose a syntactically valid but dangerous option. CLI read-only mode still permits reads. | Freeze the eligible set, keep authority in policy, isolate providers and restrict factory use to trusted, disposable jobs. Escalate permissions, credential requests, privileged or ambiguous choices. |
| Delivery | The tracker dry run parses the table without looking up existing keys. The table generator numbers tasks and criteria in first-seen order. | Append the new tasks after M2. Compare keys, task bodies, ACs and edges with the local tracker before import. Preserve the path as well as the numbers. |

The server evidence is at `origin/main` `565970e`, the merge of PR #3. The initial docs
branch had no commits ahead but differed in four metadata files. Use the main baseline.
Host checks were read at synthet/warp `4903c2819` in
[the terminal adapter](https://github.com/synthet/warp/blob/4903c2819/app/src/terminal/local_tty/terminal_view_adaptor.rs),
[viewer presence](https://github.com/synthet/warp/blob/4903c2819/app/src/terminal/shared_session/presence_manager.rs)
and [reconnect handling](https://github.com/synthet/warp/blob/4903c2819/app/src/terminal/shared_session/sharer/network.rs).
Keep the protocol revision `f86afe1` unchanged. No orchestrator implementation exists at this baseline.

## Execution order

### 1. Land the four M0 units separately

The local tracker has one epic `warpr-jbzo9` and 32 children in backlog. The ready queue was
empty at review. Recheck status, owner and blockers at execution. Promote only an unblocked
unit, claim it and use the branch name returned by the tracker. Verify the actual Git base.
Keep the recorder independent. Normally land each Hub change before claiming its successor.
If stacked work is authorized and the tracker admits the claim, base each dependent review
on its predecessor and retarget to main after merge. Never bypass a tracker blocker to stack.
Record the parent PR and exact tested commits. The owner controls merges.

| Order | Ticket and prerequisites | First failing test and completion evidence |
|---|---|---|
| 1 | [ORC-03.1](items/ORC-03.md) `warpr-3lj2n`, independent | Exercise a recording against a test peer. Parse every JSONL record, check first join and sidecar, allow only Initialize and Ping, scan output for a synthetic secret. Use private disposable data. |
| 2 | [ORC-01.1](items/ORC-01.md) `warpr-cb5q2`, independent | Table-test alt screen, no blocks, malformed, static, unfinished and completed blocks, plus command start/finish. Update `dashboard_summary_reflects_session_state`. Keep one derivation helper and boolean compatibility. |
| 3 | [ORC-04.1](items/ORC-04.md) `warpr-j6kse` after ORC-01.1 | Test replay/live ordering at attach, resync, lag, detach, every broadcast and all three end paths. Assert no upstream, presence, viewer count or route. Record security review. |
| 4 | [ORC-02.1](items/ORC-02.md) `warpr-grf8b` after ORC-04.1 | Test default secret with correct and incorrect tokens, wrong nonempty secret, original valid pair, unchanged disconnect state on failure and uninterrupted viewer delivery on resume. Compare transparent token bytes in constant time. Record security review. |

For each implementation PR run the focused test first, implement, then run the full checks.
Record exact test names, results and remaining manual work in AC evidence and handoff.
Submit for independent review. Never self-approve. Do not stage local settings, transcripts,
private captures or unrelated code-signing work.

```powershell
cargo build --examples
cargo nextest run -E 'test(hub)'
cargo nextest run -E 'binary(websocket_e2e)'
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo nextest run --no-fail-fast
```

ORC-01.2 (web and Playwright) follows ORC-01.1 separately. It and ORC-03.1 unblock the
owner-run Windows capture ORC-03.2. Record share-before-launch, mid-command, idle, permission,
single-choice and unsupported screens with exact versions and observed key behavior. Review
fixtures before committing. Revisit provisional idle rules and hold ORC-06.2 and terminal
encoding until the real evidence exists.

### 2. Prove recommendations without terminal authority

Complete ORC-05 through ORC-11 against the recorded fixtures. Keep no-config operation intact.
Observe-all watches unenrolled sessions without external calls. Recommend and Delegate each
select a named decider. Enrollment and resumption remain local. See [config](items/ORC-07.md)
and [evidence](items/ORC-09.md). In M1.5 the only new caller of local enrollment acts on
a freshly verified share. It cannot reactivate a suspended session.

[ORC-16](items/ORC-16.md) adds three direct choices and a reviewer → Jev chain to existing
Jev. Validate provider output locally and refuse silent fallback. Test both CLIs with fake
processes, the API with a mock transport and Jev with its stub. Help output establishes flag
availability only. Confirm isolation, full envelopes, cancellation and fail-closed budgets
before using live credentials. Validate model and effort against the captured workload.

The [Messages version](https://platform.claude.com/docs/en/api/versioning) supports
`2026-10-21`. The [schema subset](https://platform.claude.com/docs/en/build-with-claude/structured-outputs)
excludes `maxLength`. Test 500 and 501 Unicode scalar values locally. Require an explicit
model pending owner selection. Keep paid calls out of CI.

### 3. Build one shared dispatch path before either caller

[ORC-17.1](items/ORC-17.md) supplies an authorized viewer, verified encoder and one decision
record per session. The API can then ship without direct automation. The sequence below applies
to human picks and automatic dispatch.

1. Freeze the session and connection, observer event position, input and context revisions,
   prompt identity and generation, expiry, policy and option mapping. Do not refresh counters
   on an old card. Resync or an ambiguous frame invalidates it.
2. Re-recognize a stable live menu. Recheck current highlight and version. Require a capture-proven
   single request. Unknown targets and unsupported actions stay manual in the ordinary viewer.
3. Reserve one attempt. Persist intent outside the Hub lock. Human input may revoke an automatic
   reservation while storage is pending. A failed durable write permits zero sends.
4. Revalidate and consume the exact reservation under the Hub lock, including role, running state
   and live transport. Enqueue once. A phone pick advances the human input sequence there too.
   Only the winning attempt may enqueue. After that point a take-over can stop future work only.
5. Distinguish refused, submitted, rejected, closed without confirmation and uncertain. Suppress
   retry across redraws, reconnects and restart. Require local review of uncertainty before rearming.
   Re-sharing cannot clear an unresolved attempt against the same workload.

| Test interleaving | Required result |
|---|---|
| Delayed verdict then viewer input, take-over, expiry, policy reload, role loss or new screen | Zero automatic requests, including when the event number stays unchanged |
| Two phones race each other or an automatic job | At most one request and a stale response to a losing pick. Pre-enqueue human cancellation wins |
| Channel closes, host rejects, or process stops after intent | No replay or claim of confirmed delivery |
| Identical menus on two sessions | Only the originating session receives the verified bytes |
| Spoofed host, unsupported version, no trusted operation details or uncertain screen | No automatic answer |
| Valid disposable host, correct role, supported prompt | One exact selection, observed next screen and unchanged viewer sizing |

### 4. Ship the queue and gate the factory independently

[ORC-18.1](items/ORC-18.md) follows ORC-17.1. Ship a versioned queue snapshot, answer,
dismiss and take-over with sanitized fixtures. Every HTTP mutation is explicit. A 409 forces
refresh. ORC-18.2 adds authenticated SSE invalidations and rate-limited count-only ntfy by
default. Test cold reconnect, lost responses, stale snapshots, malformed inputs and disclosure.
Notifications never authorize actions.

ORC-17.2 depends on the transport, deciders and local controls. ORC-17.3 needs both ORC-17.2
and ORC-18.1 to prove arbitration. Start with one disposable, pinned host in Recommend, then
enable one bounded direct profile after the release checks. Require a visible badge, local
stop, per-enrollment notice, tested limits and a reviewed journal before expanding. On an
unexpected choice, version change or ambiguous delivery, suspend, revoke every permit and
reconcile the journal. Return to Observe or Recommend by explicit local action.

Autonomy gates come first. Land [ORC-20](items/ORC-20.md) hard-risk classes before ORC-17.1
and ORC-18.1, and [ORC-22](items/ORC-22.md) metrics with M1. Recommend runs produce agreement
samples only after [ORC-23.3](items/ORC-23.md) journals operator picks, because terminal picks
have no option id. ORC-17.2 lands with activation off. No direct profile is enabled before
ORC-23.3 refuses unpromoted keys on the direct writer and ORC-23.2 and [ORC-21.2](items/ORC-21.md)
pass; both also precede ORC-17.3. ORC-23.4 and ORC-21.2 precede ORC-15.2. These are release gates outside the import graph. Existing rows keep their edges.

[ORC-19](items/ORC-19.md) stays in backlog until both API tasks land. Keep the bearer bound
to a verified HTTPS origin with [Android Keystore](https://developer.android.com/privacy-and-security/keystore).
[EncryptedSharedPreferences is deprecated](https://developer.android.com/reference/androidx/security/crypto/EncryptedSharedPreferences).
The [ntfy click action](https://docs.ntfy.sh/publish/#click-action) allows app-handled URIs.
Verify cold and warm dispatch on a physical device. The link opens the queue only. Require
explicit Pick, a fresh snapshot after submission and no replay on a lost response.

### 5. Retire automatic viewer dispatch

ORC-12 and ORC-13 can proceed independently of the app. ORC-14 drains automatic direct
attempts and requires explicit host-gate migration. Keep human viewer authority separate.
ORC-15 must verify the exact adapter tuple on a real host before release. No host link means
no host-gated automation. A downgrade never grants direct authority.

## Spec and tracker verification

Run from the repository root on Windows. The generator replaces the entire import file.
Compare it with the committed baseline before proceeding.

```powershell
$spec = 'specs/decision-orchestrator'
$checker = "$HOME/.agents/skills/elaborate-spec/scripts/spec_checks.py"
python -I $checker import-table $spec --title "Headless decision orchestrator (ORC, M0-M2)"
foreach ($check in 'coverage','graph','paths') {
    python -I $checker $check $spec
    if ($LASTEXITCODE) { throw "Failed $check" }
}
agent-flow.cmd import-tasks "$spec/tasks-import.md" --format framework --spec "$spec/tasks-import.md" --epic warpr-jbzo9 --backlog --dry-run
agent-flow.cmd list --epic warpr-jbzo9 --all --limit 100 --json
```

At review, comparison with the live local tracker found all 32 existing child keys, titles,
bodies, types, scopes, labels, acceptance ids and text, parents and blocker sets unchanged.
The preview listed T-33 through T-43 with no warnings. T-38 correctly depends on later row T-39.
There are 45 task rows, including two covered by existing Warp work. A real import, publication,
ticket promotion and implementation are separate execution steps. Recheck for drift and confirm
the import before writing to the tracker.
