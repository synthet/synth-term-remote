---
type: Report
title: Web input into real Claude Code menus (2026-12-17)
description: Five recorded Synth Term shares with a real Claude Code, showing that keys sent from the web app select the intended option in permission and AskUserQuestion menus.
resource: reports/remote-control-input-verification-2026-12-17.md
tags: [docs, reports, remote-control, session-sharing, claude-code, windows]
timestamp: 2026-12-17T13:45:00-06:00
okf_version: 0.1
---

# Web input into real Claude Code menus (2026-12-17)

Follow-up to the [2026-11-05 verification report](remote-control-verification-2026-11-05.md), which
left input from the browser unverified, and the capture run for ORC-03.2.

**Result:** in all four menu captures the key sent from the web app selected the intended option, both
when the terminal was shared before Claude Code started and when it was shared with the menu already
open.

## Setup

- Windows 11, Claude Code 2.1.352, Synth Term v0.2.0 at commit `7de6f119`.
- The tray server on `127.0.0.1:8787`, and the web app in desktop Chrome on the same PC. The commit the
  tray build came from was not recorded.
- Each capture was made with `examples/record_session.rs`, which joined as a second viewer.
- Claude Code was started in an otherwise empty folder with
  `claude --setting-sources project --permission-mode manual "<prompt>"`. The project settings held
  only the Warp notification hooks.
- A coding agent drove the mouse and keyboard at the owner's request and read each screen from
  screenshots. No phone was used.

## Did the key select the intended option?

| Capture | Shared | Menu | Keys sent from the web app | Selected | Next screen |
|---------|--------|------|----------------------------|----------|-------------|
| `permission-share-first` | Before launch | Permission | `1` | `1. Yes`, as intended | The command ran, `hello.txt` was created, and Claude returned to its prompt |
| `question-share-first` | Before launch | AskUserQuestion | `2` | `HTML`, as intended | "Which report format do you want? → HTML", a reply, then the prompt |
| `permission-attach` | Menu already open | Permission | ↓ ↓ Enter | `3. No`, as intended | "Interrupted · What should Claude do instead?", then the prompt. `hello.txt` was not rewritten |
| `question-attach` | Menu already open | AskUserQuestion | ↓ Enter | `HTML`, as intended | "Which report format do you want? → HTML", a reply, then the prompt |

- **A digit submits at once.** In both menus it needed no Enter, so a wrong digit cannot be corrected.
- **Each ↓ moved the highlight by one option**, and nothing was submitted until Enter.
- Digits were tried only in the share-before-launch captures, and arrows with Enter only in the
  attach captures.

In `permission-attach` the browser was first left on the previous, ended session, so the first keys went
there. The live menu had not moved. The keys in the table were sent after opening the right session.

## Recorded state

`run_state` is from `/api/sessions` while the menu was open. The block and the interaction state are from
the `JoinedSuccessfully` message, when the recorder joined.

| Capture | `run_state` | `did_execute` | `start_ts` | `completed_ts` | Init UDI long-running interaction | OSC 777 `warp://cli-agent` in the stream |
|---------|-------------|---------------|------------|----------------|-----------------------------------|------------------------------------------|
| `idle` | `idle` | false | null | null | `NotInteracting` | No |
| `permission-share-first` | `running` | false | null | null | `NotInteracting` | Yes, 5, including `permission_request` |
| `question-share-first` | `running` | false | null | null | `NotInteracting` | Yes, 5, including `permission_request` |
| `permission-attach` | `running` | true | 2026-12-17T13:35:31-06:00 | null | `NotInteracting` | No |
| `question-attach` | `running` | true | 2026-12-17T13:38:35-06:00 | null | `NotInteracting` | Yes, 2, both after the answer |

In the share-before-launch captures the recorder joined at an empty prompt, so their last block is the
one that had not run yet.

## What this means for menu detection

- **The sentinel cannot be the only signal.** When a terminal is shared with the menu already open, the
  `permission_request` event was sent before the share and is not replayed, in the scrollback or the
  stream.
- **AskUserQuestion also arrives as `permission_request`**, with `tool_name: "AskUserQuestion"` and the
  questions and options in `tool_input`. The event name alone does not separate the two menus.
- **Choosing No sent no event.** `permission-attach` has no sentinel after the answer, and the tab title
  kept saying "Wants to run PowerShell". Closing has to be read from the screen.
- **`long_running_command_agent_interaction_state` stayed `NotInteracting`** while Claude Code was waiting.
  `cli_agent_session` did name Claude: `Active` at join in the attach captures, and through a
  `UniversalDeveloperInputContextUpdated` message in the others.
- **A running block reports `exit_code: 0`.** Only `completed_ts: null` with `did_execute: true` shows that
  it is still running.
- **Claude Code did not use the alternate screen.** It redraws in place, inside synchronized-update
  markers (mode 2026).
- **The menu is redrawn at a new width when a browser joins.** The terminal went from 94 to 134 and then 136
  columns, and option 2 of the permission menu went from two lines to one.

## Fixtures and privacy review

Nothing was skipped by the recorder in any capture, and each ended with `session_ended`.

The visible text of the five captures was read, and all decoded content was searched: scrollback blocks,
PTY output, typed input and the hex-encoded OSC 9278 data.

- Not found: the server token, email addresses, other credentials, or content from other terminals.
- Found: the Windows user name, the PC's host name, and Claude Code's transcript path, which contains the
  user name.

The repository is public, so the owner chose on 2026-12-17 to commit masked copies. In
`tests/fixtures/claude_code/` the user name is replaced by `user1` and the host name by `host01`, both the
same length as the originals. PTY messages that held the name were decompressed, masked and compressed
again, so their compressed bytes differ from the recording. The decompressed stream is otherwise
identical to it. The folder path, the session ids and the "Claude Max" banner were kept.

## Not covered

- A real phone, or any connection other than loopback.
- Multi-select questions, several questions in one menu, and free text through "Type something else".
- macOS and Linux, and other versions of Claude Code or Synth Term.
