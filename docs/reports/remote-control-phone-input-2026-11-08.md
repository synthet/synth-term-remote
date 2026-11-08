---
type: Report
title: Phone access and mid-command input (2026-11-08)
description: Why an Android phone could not reach the LAN server, how a terminal shared mid-command came to accept input, and how the tray build was redeployed.
resource: reports/remote-control-phone-input-2026-11-08.md
tags: [docs, reports, remote-control, session-sharing, android, windows, playwright]
timestamp: 2026-11-08T15:45:00-06:00
okf_version: 0.1
---

# Phone access and mid-command input (2026-11-08)

Follow-up to the [2026-11-05 verification report](remote-control-verification-2026-11-05.md). The
phone now loads the server and the two bugs that blocked phone input are fixed in `2329879` on
branch `fix/remote-control-mid-command-input` (not pushed). Input from the phone into a running
Claude Code has passed the browser tests but has not yet been confirmed on the real client.

## Phone could not load the page

Android Chrome showed `ERR_TOO_MANY_RETRIES` for `http://<LAN address A>:8787` and for the PC's
second address `<LAN address B>`.

Ruled out on the PC:

- The tray app listened on `0.0.0.0:8787` and answered `200` on loopback and on the LAN address.
- Windows Defender is the only firewall. Its allow rules for
  `bin\synth-remote-control-tray.exe` cover TCP and UDP, any port, any remote address, Private and
  Public profiles, and no inbound block rule overrides them. The network profile is Private.
- The PC pinged the phone with no loss from both of its addresses, so there was no Wi-Fi client
  isolation.

While the phone reloaded, polling `netstat` for five minutes saw no connection from the phone on
port 8787. The requests never reached Windows, so the cause was on the phone.

The page loaded after a change on the phone. The likely cause was Chrome lacking Android's local
network ("Nearby devices") permission, which blocks an app from opening LAN connections. This is
not confirmed: the user did not say which change fixed it. The phone had no VPN icon, and recent
Chrome no longer shows proxy settings at `chrome://net-internals/#proxy`.

Notes for next time:

- The PC has two wired adapters on one subnet: `Ethernet` at `<LAN address A>` and `Ethernet 4` at
  `<LAN address B>`.
- Windows firewall rules here are per executable path. Rules exist for the `bin\` tray exe and for
  `target\release`, not for `bin\synth-remote-control-server.exe`.
- Without admin rights there is no packet capture or firewall log. Polling `netstat` for the
  phone's address is the fallback, but it misses connections that last under the poll interval.

## A terminal shared mid-command showed `idle`

Claude Code was already running when the terminal was shared, so the sharer never sent
`CommandExecutionStarted` and the server kept `command_running=false`. In idle mode the web app's
*Run* sends `ExecuteCommand`, which Warp drops while a program runs, so nothing typed on the phone
reached Claude Code.

The client's share scrollback always ends with the active block (`to_scrollback` in
`app/src/terminal/shared_session/mod.rs` of `synthet/warp`). That block is the client's
`SerializedBlock` JSON, where `did_execute` is true once preexec arrives and `completed_ts` stays
null until the block finishes. A block with `did_execute: true` and `completed_ts: null` therefore
means a command was running at share time.

- The server sets `command_running` from that block when a session is created
  (`active_block_is_running` in `src/hub.rs`), which also fixes the dashboard.
- `JoinedSuccessfully` has no running flag, so the web app derives the same state from its
  `scrollback` on join (`activeBlockIsRunning` in `web/app.js`). Replayed events still override it.
- On join the web app now enters the alt screen when `scrollback.is_alt_screen_active` is set.

## Mouse reports filled the command bar

Claude Code enables mouse tracking, so xterm.js sends SGR mouse reports such as `ESC[<35;5;19M`
through `onData`. At idle, `onTerminalData` dropped the ESC and appended the rest. It now ignores
any chunk that starts with ESC, which also covers arrow keys (`ls` plus ArrowUp used to give
`ls[A`).

## Tests

Playwright is pinned to `1.64.1` in `web-tests/package.json`, so the regression suite runs for the
first time. Before the fixes, 3 tests passed and 8 failed. After them, 11 pass and 1 is skipped:
the `pwd` test, which needs a client or protocol change. All 30 Rust tests pass, including the new
`a_terminal_shared_mid_command_starts_running`, and `cargo fmt --check` and clippy are clean.

## Redeploying the tray app

- The running tray app was started from Explorer with no arguments. The token comes from the
  user-level `SYNTH_RC_TOKEN` variable.
- To redeploy: run `cargo build --release --bins`, quit the tray app, copy both release exes into
  `bin\`, rewrite `bin\SHA256SUMS`, and start the tray exe again.
- Restarting ends viewer sessions. Viewers reopen the terminal from the dashboard.
- Web assets are compiled in and served under `/assets/` (for example `/assets/app.js`). The
  service worker fetches from the network first, so a reload picks up a new build.

## Still open

- Confirm on the phone that a running Claude Code shows `running` and receives typed lines.
- The other bugs in the verification report: `pwd`, `is_agent`, viewer counts, the dashboard hint
  and `deploy.ps1`.
- Unrelated, found the same day: Codex's `codex-warp` marketplace points to the deleted fork
  `AndreKalberer/codex-warp`, so plugin upgrades fail and leave version 0.4.1 installed. Upstream
  `warpdotdev/codex-warp` exists, but its Windows hook support is unverified.
