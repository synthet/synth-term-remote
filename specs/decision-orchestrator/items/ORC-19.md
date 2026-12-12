---
id: ORC-19
title: Native Android operator queue
priority: P2
score: tbd
effort: L
depends_on: [ORC-18]
milestone: M1.5
status: proposed
baseline: main 565970e (2026-12-12)
---

# [ORC-19] Native Android operator queue

## Problem
An operator needs to move from a notification to the oldest pending question across sessions,
confirm a choice and advance to the next card. A stale card must never target its replacement.
The owner selected Kotlin, Compose and ntfy. This item is planning only until ORC-18 lands.

## Current state (565970e)
| Status | What | Where |
|---|---|---|
| Exists | Web viewer deep link, separate browser cookie login | `src/server.rs` `router`, `web/app.js` `startTerminal`, `showLogin` |
| Exists | A bearer token grants access across sessions | `src/auth.rs` `is_authorized` |
| Missing | Queue snapshot, answer, SSE, dismissal, take-over and notification sender | ORC-18 |
| Missing | Native build, Android client and app tests | `android/` (new) |
| Conflict | EncryptedSharedPreferences is deprecated | [Android API reference](https://developer.android.com/reference/androidx/security/crypto/EncryptedSharedPreferences) |

## Proposed change
**ORC-19.1.** Add a standalone Gradle project in `android/` (new). Keep Android tooling out of
the Rust build. Pin compatible Kotlin, Compose, OkHttp with SSE and kotlinx.serialization releases.
Consume the ORC-18 versioned public contract and sanitized fixtures in JVM tests. Use a verified
HTTPS origin, no credentials in URLs, no redirects, no automatic mutation retries and no HTTP cache.
Disable request and response logging. A server change clears old credentials and in-flight state.
Setup explains the token's full scope and links to instructions for subscribing in the ntfy app.

Store the token as authenticated ciphertext in private no-backup storage, with a non-exportable
Android Keystore AES key. Use AES-GCM with a fresh IV per encryption and bind the normalized origin
as associated data. Never persist the token in saved UI state. A missing key, authentication failure
or invalidated key requires setup again. Provide local sign-out that clears keys, ciphertext, cards
and streams. A lost device requires server-side token rotation. Browser sessions remain separate.

**ORC-19.2.** Use a lifecycle-aware view model for the queue and focused decision. In foreground,
subscribe to ORC-18 SSE and fetch a snapshot on entry, invalidation and reconnect. Coalesce changes.
Use polling with backoff when the stream fails. Pause streams in background. Fetch a fresh snapshot
before re-enabling controls after resume. Discard late responses from previous connections or origins.

- Show oldest pending first with an optional host filter and short session id. Keep the current card
  fixed by decision id and generation during updates. Identical host labels do not identify a session.
- Show the full question, status, ordered options, separately labeled recommendation and rationale,
  and expandable redacted excerpt. Render untrusted content as plain text. Announce changes accessibly.
  A tap selects locally. Only explicit Pick submits, with no preselected recommendation. Explain
  disabled options and provide viewer access. Never generate keystrokes on the device.
- Disable controls during submission. On 202 show submitted status, refresh and advance to the next
  visible actionable card. Keep uncertain outcomes visible. On 409 clear selection and show
  “Question changed” before refetching. On unknown delivery, reconcile with the server before allowing
  another pick. Never replay on reconnect, rotation, process death or a second tap. A 401 returns to
  setup, 403 explains the restriction, and offline cards are read-only.
- Skip is local and cycles through other visible cards. Dismiss affects only the current generation.
  Take over pauses the named session until locally resumed. Confirm these server-side effects.
  Open in web viewer uses a Custom Tab on the configured origin with `/session/<encoded-id>`.
  The browser can request login. Never transfer an app bearer via query, fragment, intent or headers.

**ORC-19.3.** The user subscribes in the separate ntfy app. The sole accepted deep link is the
literal `synthrc://queue`. Treat it as an untrusted request to open the queue. Require normal app
access and authenticated refresh even on a warm start. Ignore unexpected intents and extras.
No topic, credential, host, decision or action is encoded. If dispatch fails or another app claims
the scheme, opening the app manually reaches the same queue. No dedicated FCM project is required.

## Scope / non-goals
No Android implementation during spec review. Keep all three tasks in backlog until both ORC-18
tasks land. No unattended picks, enrollment, embedded terminal, background SSE requirement or offline outbox.

## Acceptance criteria
- **ORC-19/AC-1**: The independent Android build shall decode ORC-18 fixtures and refuse action on incompatible versions, malformed rows or unknown statuses.
- **ORC-19/AC-2**: Setup shall send the bearer only to the configured verified HTTPS origin and reject redirects and credential-bearing URLs.
- **ORC-19/AC-3**: Local storage shall protect the origin-bound token with Android Keystore AES-GCM and exclude credentials from backups, UI persistence, URLs and logs.
- **ORC-19/AC-4**: On sign-out, changed origin, credential rejection or invalidated key, the app shall discard active state and require setup again.
- **ORC-19/AC-5**: The queue shall preserve oldest-first ordering, host filtering and card identity across SSE updates, reconnect and lifecycle changes.
- **ORC-19/AC-6**: On an explicit Pick, the app shall submit the selected option and displayed generation once and advance after 202 and refresh.
- **ORC-19/AC-7**: On 409, offline state, ambiguous delivery or card replacement, the app shall block stale submission and reconcile without automatic mutation retries.
- **ORC-19/AC-8**: Skip, Dismiss and Take over shall affect only the local position, specified decision and specified session respectively.
- **ORC-19/AC-9**: An incoming queue link shall permit navigation and normal refresh only, with no credential import, server change or decision action.
- **ORC-19/AC-10**: The Custom Tab shall open the encoded session path on the configured origin without receiving an app credential.
- **ORC-19/AC-11**: Compose tests shall demonstrate queue to answer to next, empty queue, stale replacement, double tap and rotation during a lost response.
- **ORC-19/AC-12**: The device report shall record ntfy click handling on cold and warm starts and demonstrate manual queue access when dispatch is unavailable.

## Test plan
| Platform | How |
|---|---|
| Windows | From the Android project run `gradlew.bat testDebugUnitTest connectedDebugAndroidTest` with an emulator |
| macOS, Linux | Same tasks using `./gradlew` |
| Physical Android device | Verify key loss, sign-out, backup exclusion, notifications, browser login, screen reader and offline recovery with disposable credentials |

Run JVM contract tests against a local mock HTTP server with synthetic fixtures, a redirect to a
second origin, disconnected SSE, delayed snapshots, dropped POST responses and recorded request counts.

## Security / license review
Treat the phone as a full remote controller. Protect sensitive screens from recent-app previews,
avoid analytics containing terminal data, and disclose that a compromised unlocked device can still
use the key. Review exported activities and verify dependency licenses at the selected versions.

## Overlaps and existing work
ORC-18 owns authority, queue semantics and fixtures. The browser session route remains unchanged.

## Open questions (owner to confirm)
Recommend verified HTTPS only, a private ntfy topic and setup instructions for device trust.
Choose the minimum Android version after checking supported devices and pinned libraries.

## References
- [Android Keystore](https://developer.android.com/privacy-and-security/keystore) and [cryptography guidance](https://developer.android.com/privacy-and-security/cryptography).
- [ntfy click actions](https://docs.ntfy.sh/publish/#click-action). The installed app and Android resolver determine whether the custom URI opens.
