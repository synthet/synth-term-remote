# Herdr orchestrator

Status: **superseded on 2026-12-21, not to be built here.** The owner moved the Herdr orchestrator to a separate
project with a simpler design that needs neither the hub nor the tray. The HRD tickets are cancelled. This file
stays for its test results. The orchestrator for Synth Term sessions is unchanged.
Builds on [decision-orchestrator](../decision-orchestrator/spec.md) (ORC items).

## Goal
Watch the Claude Code sessions running in Herdr, recommend answers to their questions, and answer a
question automatically when it is a plain choice in an enrolled session and the decider is highly
confident. Everything else goes to the owner.

## Owner decisions (2026-12-21)
1. Herdr is the priority source of sessions. Synth Term stays supported and is not removed.
2. The first version picks answers automatically at high confidence.
3. The Herdr mod is personal. It does not ship with Synth Mux for now.

## Facts the design rests on
| Fact | How it is known |
|---|---|
| Herdr mods are JavaScript in the desktop app, start when first shown, restart on a layout switch and need the app window | mod guide |
| `herdr-plugin.toml` plugins are documented for the terminal version of Herdr, not for the desktop app | herdr.dev docs |
| herdr-core 0.1.23 streams each terminal's status, turn and labels, including added machines | API schema, seen live |
| Claude Code on Windows reports `blocked` with kind `question` and a message | tested (T5) |
| `terminal.attach` has a watch-only mode; `terminal.read` returns text without a cursor | API schema |
| `terminal.keys` has no precondition; `terminal.send` refuses a blocked program unless forced | API schema |
| Input can reach a different run than the one checked | herdr-core issue 656, open |
| A `PreToolUse` hook can answer `AskUserQuestion` with `permissionDecision: "allow"` and `updatedInput.answers` | Claude Code docs; tested in an interactive session (T2) |

## Design
```
Claude Code --PreToolUse hook--> engine (tray process) --> policy --> decider --> journal
            <--answer or nothing--      ^
herdr-core --status events--------------+--state file--> personal Herdr mod
Synth Term --existing hub---------------+
```

**Engine.** The existing Rust orchestrator in the tray process. Policy, evidence, decider client,
journal and decision logic are reused. A session-source interface replaces the direct use of the hub
in the observer, enrollment and supervisor. The hub becomes one source and Herdr the other.

**Herdr source.** Subscribes to events for the session list, status and turn. It never sends text or
keys and never relies on labels or documents for permission, because any program under the same
account can write them.

**Hook.** A small helper registered for `AskUserQuestion`. It sends the question, options, Claude
session id, tool use id and terminal id to the engine over a local named pipe, then waits.
- Engine returns a pick: the helper answers with it and the menu never opens.
- Engine returns nothing, is off, or misses the deadline: the helper exits without a decision and the
  normal menu opens.

No keys are typed, so there is no stale-menu race.

**Mod.** A personal panel: waiting sessions, the last recommendation or automatic pick with its
confidence, and a button that focuses the tab. It reads a state file and cannot enroll or answer.
Enroll, Take over and Resume stay in the tray.

## When it picks automatically
All of these must hold. Otherwise the owner gets the menu, with the recommendation shown in the tray and mod.
1. The owner enrolled this session locally, with a profile that has `mode = "delegate"`,
   `writer = "hook"` and the `choice` class. Enrollment binds the terminal and the Claude session id.
2. The session is not taken over and no loop or rate limit has tripped.
3. Every question in the call is single-select with two or more listed options.
4. No question, option or option description matches a hard-risk class (ORC-20: secrets, permission policy, protected git
   operations, deletes, releases, data leaving the machine).
5. The decider returns one of the listed options, not `ask_user`, before the deadline.
6. Its confidence is present and at or above the threshold.

The owner's enrollment gives the permission. Confidence can only narrow it, never widen it.
Permission prompts, plan approval and free text are never answered automatically.

| Setting | Proposed default | Note |
|---|---|---|
| `min_confidence` | 0.90, floor 0.80 | provisional; check against recorded picks |
| Decision deadline | 10 s | the menu stays closed this long, see T3 |
| Automatic picks | 20 per hour per profile | ORC-21 default |
| Same question again | stop after 2 repeats in 15 minutes | ORC-21 default |

## Changes to existing rules
- **Confidence.** `jev.rs` records confidence and never acts on it. This spec makes it a required gate
  for the hook writer only.
- **Promotion (ORC-23).** ORC-23 asks for 50 recorded samples with 98% agreement before any automatic
  answer. That conflicts with owner decision 2. Proposed: the hook writer may start at once with the
  confidence threshold, and a "Wrong pick" action in the tray returns that profile to Recommend until
  the owner enables it again. Confirmed by the owner on 2026-12-21.
- **Host gate (ORC-13).** Still required for any writer that types keys. The hook writer types none.

## Acceptance criteria
- **HRD/AC-1**: While Herdr is running, the tray shall list its Claude Code sessions with their reported status.
- **HRD/AC-2**: While Herdr is not running, the tray shall keep listing Synth Term sessions.
- **HRD/AC-3**: The Herdr source shall call no method that sends input to a terminal.
- **HRD/AC-4**: When all conditions under "When it picks automatically" hold, the engine shall return the decider's option to the hook.
- **HRD/AC-5**: If confidence is missing or below the threshold, the engine shall return no answer and show the recommendation.
- **HRD/AC-6**: If a question, option or option description matches a hard-risk class, the engine shall return no answer and make no decider call.
- **HRD/AC-7**: If the engine is off or misses the deadline, the hook helper shall exit without a decision.
- **HRD/AC-8**: When the owner picks Take over, the engine shall return no answer to any waiting hook of that session.
- **HRD/AC-9**: If the Claude session id differs from the enrolled one, the engine shall return no answer.
- **HRD/AC-10**: The engine shall journal every automatic pick, before returning it, with session, question digest, option, confidence and policy revision.
- **HRD/AC-11**: When the owner picks "Wrong pick", the engine shall stop automatic picks for that profile until the owner enables them again.
- **HRD/AC-12**: The mod shall offer no action that enrolls or answers.

## Test results (HRD-01, 2026-12-21)
Run on Windows with Claude Code 2.1.354 and herdr-core 0.1.23, in a separate Herdr session with a
throwaway folder and a hook passed only to that Claude Code process. One session, one model, a
handful of questions.

| Test | Result |
|---|---|
| T1 hook input | Pass. The hook gets the question, options, Claude session id, tool use id and `HC_TERMINAL_ID` |
| T2 answer in an interactive session | Pass. The menu did not open and the agent continued with the chosen option |
| T3 hook waits 20 s | Pass. The session shows as working and the menu stays closed. Esc interrupts, but it ends the agent's turn instead of opening the menu |
| T4 crash, empty reply, timeout | Pass. The menu opened normally each time: after about 1.5 s for the first two, and at the hook's 30 s limit for the timeout |
| T5 Herdr events | Pass. `working` while the hook runs, then `blocked` with kind `question` and a message with the question and option labels. An automatic answer never shows as `blocked` |
| T6 watch-only attach | Pass. The size did not change and bytes sent by the watcher did not reach the terminal |

What follows from them:
- The owner cannot answer while the hook waits, so the deadline is short. Take over must release a
  waiting hook with an empty reply, which opens the menu.
- The hook's own `timeout` must be longer than the engine's deadline.
- The helper must exit cleanly on every error. A crash shows a hook error in the session.
- The hook and the Herdr message both carry the options, so the Herdr path needs no screen recognizer.

Not tested: several questions in one call, multi-select, a new Claude session id after a restart or
`/clear`, permission prompts, and macOS or Linux.

## Order of work
| Item | Content | Depends on |
|---|---|---|
| HRD-01 | Tests T1 to T6 (done, see above) | none |
| HRD-02 | Session-source interface, with the hub as first source | none |
| HRD-03 | Herdr source: list, status, turn | HRD-01, HRD-02 |
| HRD-04 | Hook helper, named pipe and Recommend | HRD-01, HRD-08 |
| HRD-05 | Hard-risk filter and loop guard: existing items ORC-20.1 and ORC-21.1, no new ticket | as listed there |
| HRD-06 | Automatic picks: config, confidence gate, journal and the engine stop | HRD-04, HRD-05 |
| HRD-07 | Personal Herdr mod | HRD-03, HRD-04 |
| HRD-08 | The pipeline accepts a structured question, without a screen | HRD-02 |
| HRD-09 | "Wrong pick" and turning picks on again in the tray | HRD-06 |

The order is HRD-02, HRD-03 and HRD-08, HRD-04, then HRD-06, HRD-09 and HRD-07. Automatic picks stay
off in real configs until HRD-09 is done.

## Out of scope
Removing Synth Term support, typing into Herdr terminals, permission prompts, agents other than
Claude Code, and answering sessions on other machines (they are listed only).

## Risks
- While the hook waits, the owner cannot answer. Esc ends the agent's turn (T3).
- A confident pick can still be wrong. Hard-risk rules match words and will miss some cases.
- Herdr's API is a preview (0.x), and Claude Code's hook behaviour can change between versions.
- Question text goes to the paid decider for enrolled sessions, after redaction.
