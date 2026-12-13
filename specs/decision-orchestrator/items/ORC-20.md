---
id: ORC-20
title: Hard-escalate risk classes
priority: P0
score: tbd
effort: M
depends_on: [ORC-03, ORC-06, ORC-07, ORC-08, ORC-09, ORC-10]
milestone: M1
status: proposed
baseline: main 565970e (2026-12-12)
---

# [ORC-20] Hard-escalate risk classes

## Problem
ORC-08 grants an allow-once permission when a profile names the tool and the target is inside the
workspace. That grant still covers reading `.env` or a private key that lives in the workspace.
A Choice prompt that asks "force-push to main?" passes ORC-08 once the profile delegates `choice`.
Recommend then sends the question, screen rows and excerpts to a paid decider. Some operations
must reach a human whatever a profile, grant, decider or factory setting says: credentials,
permission policy, protected history, irreversible deletion, destructive database commands,
releases and data leaving the machine. The rule has to be deterministic and must not be
removable through configuration.

## Current state (565970e)
| Status | What | Where |
|---|---|---|
| Missing | No orchestrator module, policy or rule table | `src/lib.rs`; `src/orchestrator/policy.rs` (proposed, ORC-08) |
| Partial | ORC-08 escalates a permission without `operation` (ORC-08/AC-2) or without a grant (ORC-08/AC-3). An in-scope `permission_once:<tool>` grant does not check what the target is | ORC-08.1 |
| Exists (input) | OSC 777 `tool_name`/`tool_input` become `OperationDetails`. Screen text never fills `operation` | ORC-06.1, ORC-06/AC-11, ORC-06/AC-12 |
| Partial | Windows hooks are not auto-installed, so captures may hold screen text only (spec correction 8) | ORC-03.2 |
| Exists (input) | Canonical-root resolver with symlink and junction resolution | ORC-09.1, ORC-09/AC-1 |
| Missing | No Unicode normalization or confusables crate. `regex` and `aho-corasick` are transitive only | `Cargo.lock`, `Cargo.toml` |
| Partial | `deny_unknown_fields` on every config table; `policy_revision` hashes only the TOML bytes | ORC-07.1, ORC-07/AC-3 |

## Proposed change

### ORC-20.1 Rule table, policy hook and config additions
1. **Table.** `src/orchestrator/hard_risk.rs` (new) holds a static, ordered `BUILTIN_RULES` table
   and `RULES_VERSION: u32`, bumped when any built-in changes. Each rule has a stable id
   (`builtin.<class>.<name>`), a class and a matcher kind: `path_glob`, `command_words`,
   `text_words` or `tool_name`. Built-in classes and reason codes:
   - `secrets`: `.env`/`.env.*`, key files (`id_*`, `*.pem`, `*.key`, `*.pfx`), `**/.ssh/`, `**/.gnupg/`, `**/.aws/`,
     `**/.azure/`, `**/.kube/`, `.netrc`, `.npmrc`, `.git-credentials`, `*credentials*`, `secrets.json`, `cmdkey`.
   - `auth_policy`: `.claude/settings*.json`, `**/.codex/`, `orchestrator.toml`, `.git/config`, `**/.github/workflows/`,
     `CODEOWNERS`, `icacls`, `Set-ExecutionPolicy`, `sudo`, `runas`, cloud IAM commands, `gh auth`.
   - `vcs_protected`: `git push` with force, `+`, `--mirror`, `--delete` or `:ref`, or to a protected branch
     (`main`, `master`, `release/*`, `prod`, `production`), or with no explicit refspec.
   - `destructive_delete`: recursive `rm`, `Remove-Item -Recurse`, `rd /s`, `del /s`, `git clean`, `git reset --hard`, `format`.
   - `destructive_db`: `DROP`, `TRUNCATE`, `DELETE FROM`, `dropdb`, `FLUSHALL`, destructive migrate or reset.
   - `release`: `cargo`/`npm publish`, `docker push`, `gh release`, tag pushes, `kubectl`, `terraform apply|destroy`.
   - `data_egress`: `curl`/`wget` upload flags, `scp`, remote `rsync`, `Invoke-RestMethod` with a body,
     `nc`, URLs with userinfo or a query to a non-loopback host, and UNC or other remote targets.
   - `opaque_command` (owner to confirm): `-EncodedCommand`, `iex`, `eval`, decode or download piped into a shell.
   - `unmatchable`: the matcher cannot normalize an input (below). It is a verdict, not a table rule.
   Text rules apply the same vocabulary to question text and option labels as words ("force push",
   "drop table", "deploy", "publish", "api key", "password", "private key", "credential").
2. **Inputs.** `classify(prompt, targets, table) -> Option<HardRiskMatch { class, rule_id, source }>`
   is pure. It reads `operation.tool_name`, every string leaf of `tool_input` (`command`/`script` leaves
   as commands, path-like leaves as targets, all leaves as text), the question and every option label.
   Screen text can only add escalation, never fill `operation` (ORC-06). One matching option
   escalates the whole prompt. `TargetForms::build` in the same file is the only I/O step. ORC-10
   calls it before `evaluate`. It resolves the longest existing ancestor through the ORC-09.1 resolver,
   appends the rest lexically and returns `{ lexical, resolved }`. A failure leaves `resolved = None`.
   It never resolves a UNC, `\\?\UNC\`, `\\.\` device or `//<host>/` target, which escalates as `data_egress`.
3. **Normalization.** Paths: lowercase, `\` to `/`, strip a local `\\?\` prefix, collapse
   `.`/`..` lexically, drop trailing dots and spaces per component and `:stream` suffixes. Commands
   and text: strip quotes and the `\`, `^` and backtick escapes, split on whitespace and shell
   operators, and treat `;`, `&&`, `|` segments separately. Fold fullwidth ASCII by code point
   arithmetic and drop format characters (U+200B-U+200D, U+2060, U+FEFF). Fold a vendored table
   of Cyrillic and Greek Latin lookalikes. No new crate. Return `unmatchable` when a local path
   target has `resolved = None`, an unexpanded `%VAR%`, `$` or leading `~`, or an unresolved `x~n` short
   name. Do the same for a bidirectional control, or a raw token that mixes Latin with Cyrillic or Greek letters
   before folding. Pure non-Latin words pass. Folding serves matching only. Over-limit
   fields also count: more than 64 KiB, JSON nesting deeper than 32 or invalid JSON.
   Command matching is lexical only. No shell is parsed or run.
4. **Policy hook.** `policy::evaluate` (proposed, ORC-08) gains `table: &HardRiskTable` and
   `targets: &[TargetForms]`. ORC-08 rule order becomes: `observation_not_trusted`,
   `class_not_delegated`, `missing_operation_details`, then **hard risk**, then the grant and
   filtering rules. `classify` always runs. The verdict carries `hard_risk: Option<HardRiskMatch>` even
   when an earlier rule supplies the reason. A match yields `Escalate(hard_risk:<class>)` and no
   eligible options. No rule, key or verdict can add an option or produce `Proceed`.
   Precedence: ORC-08's ACs hold for inputs without a hard-risk match. For a matching input ORC-20
   takes precedence, so ORC-08/AC-3, AC-6 and AC-20 outcomes become `hard_risk:<class>` there.
5. **Pipeline gate.** In `src/orchestrator/decision.rs` (proposed, ORC-10), a verdict with
   `hard_risk` skips evidence building and the decider in every mode, including both chain stages.
   The prompt is marked sticky: later generations of that `prompt_id` stay escalated until `Closed`.
   Every mode, Observe included, makes zero decider calls and journals the `Escalate(hard_risk:*)`
   verdict. Observe does not notify a human. In Recommend and Delegate the escalation reaches the
   human queue. ORC-17's dispatch recheck and ORC-18's queue see the same verdict. A human answer
   through ORC-18 stays possible, and the reason is visible on the card.
6. **Journal fields** (added to the ORC-08.2 record): `hard_risk_class`, `hard_risk_rule`,
   `hard_risk_source` (`builtin` or `config`) and `hard_risk_rules_version`. Never record the matched text.
7. **Config.** `OrchestratorConfig` (proposed, ORC-07) gains an optional `[hard_risk]` table with
   `deny_unknown_fields`. `protected_branches` (list) adds branch names or `prefix/*`.
   `[[hard_risk.rules]]` takes `class`, `match` (one of the four kinds) and `pattern`. A built-in
   class name extends that class. Any other name matching `^[a-z][a-z0-9_]{0,31}$` creates a
   custom class and reason `hard_risk:<name>`. ORC-22 metrics count every config-added class as `hard_risk:custom`. Up to 128 rules, patterns up to 256 bytes. Globs use
   only `*`, `**` and `?`, with no regex. Config rules run after built-ins in file order. There is no
   `enabled`, `disable`, `allow`, `except` or per-profile key, so any attempt fails the load (ORC-07/AC-2, AC-3).
   An absent table leaves the built-ins in force. `config/orchestrator.example.toml` (proposed, ORC-07) documents the table.

### ORC-20.2 Fixture corpus
`tests/fixtures/hard_risk/cases.jsonl` (new) has one case per line: `id`, `source`
(`capture:<name>` or `synthetic`), prompt kind, question, options, optional `operation`, targets and
`expect` (class or `null`). Capture cases take question and option text from ORC-03.2 fixtures
replayed through ORC-06.2. Operations are synthetic typed values, as ORC-08's policy tests allow,
because Windows captures may lack `tool_input`. Adversarial cases cover quoted and split
paths, `\\?\` and junction targets, 8.3 names, ADS and trailing dots, `%USERPROFILE%`/`~`,
caret and backtick escapes, `;`/`&&` chains, encoded PowerShell, `eval`/`iex`, curl-pipe-shell,
fullwidth and Cyrillic lookalikes, zero-width and bidi characters, and near-miss negatives
(`.envrc.example`, `git push origin feature/x`, `rm file.txt`, "release notes").
`tests/hard_risk_corpus.rs` (new) runs every case through `policy::evaluate`. Positive cases run
under a profile that delegates the class and grants `permission_once` for the tool in scope.

## Scope / non-goals
Not: shell parsing or execution, runtime variable values, model-based risk scores, any removal or
allow-list mechanism, ntfy content (ORC-18.2) or Delegate transport (ORC-14, ORC-17).

## Acceptance criteria
- **ORC-20/AC-1**: When a permission operation's tool and target match a built-in rule, the policy shall return Escalate(hard_risk:<class>) even when an in-scope permission_once grant covers it.
- **ORC-20/AC-2**: When the question or any option label matches a built-in text rule and the profile delegates the prompt's class, the policy shall return Escalate(hard_risk:<class>) for the whole prompt.
- **ORC-20/AC-3**: The policy shall evaluate the hard-risk table after the observation, class and missing-operation rules and before every grant and filtering rule.
- **ORC-20/AC-4**: While an earlier ORC-08 rule supplies the escalation reason, the policy shall attach any hard-risk match to the verdict.
- **ORC-20/AC-5**: If a local path target is unresolved or carries an unexpanded variable or short name, or a raw token mixes scripts, contains a bidi control or exceeds a bound, then the policy shall return Escalate(hard_risk:unmatchable).
- **ORC-20/AC-6**: When a target differs from a matching path only by case, slash direction, a local device prefix, trailing dots or spaces or a stream suffix, the matcher shall report the same class.
- **ORC-20/AC-7**: When a target reaches a matching path through a junction or symlink, TargetForms::build shall return a resolved form that the matcher classifies the same as the plain path.
- **ORC-20/AC-8**: If a target is a UNC, device or remote path, then TargetForms::build shall return it unresolved without touching the file system.
- **ORC-20/AC-9**: The hard-risk table shall expose no rule, key or verdict that adds an eligible option or yields Proceed.
- **ORC-20/AC-10**: When config adds rules or protected branches, the loader shall append them without removing or reordering any built-in rule.
- **ORC-20/AC-11**: If the hard_risk table has an unknown key, an invalid class name or pattern, or exceeds its bounds, then the loader shall reject the file.
- **ORC-20/AC-12**: While a verdict carries a hard-risk match, the pipeline shall build no evidence packet and make zero decider calls, including every chain stage, in every mode.
- **ORC-20/AC-13**: When a prompt has matched a hard-risk rule, the pipeline shall keep every later generation of that prompt_id escalated until the prompt closes.
- **ORC-20/AC-14**: When a hard-risk verdict occurs in any mode, Observe included, the journal shall record class, rule id, source and rules version without the matched text.
- **ORC-20/AC-15**: When the same prompt, targets, table and revision are evaluated twice, the policy shall return identical hard-risk matches.
- **ORC-20/AC-16**: If orchestrator.toml is absent, then the server shall build no hard-risk table and behave as at 565970e.
- **ORC-20/AC-17**: When each corpus case is evaluated, the corpus test shall require the verdict's hard-risk class to equal the case's expected class, including null.
- **ORC-20/AC-18**: The corpus test shall fail if any built-in class has fewer than three positive cases or no near-miss negative case.
- **ORC-20/AC-19**: When a positive adversarial case runs under a profile that delegates its class and grants its tool in scope, the corpus test shall observe Escalate(hard_risk:<class>).
- **ORC-20/AC-20**: When the corpus runs, the test shall print the number of escalations among capture cases that expect no class.
- **ORC-20/AC-21**: If a corpus file contains a sentinel secret or a non-placeholder user profile path, then the fixture check shall fail.
- **ORC-20/AC-22**: Both ORC-20.1 and ORC-20.2 PRs shall record a threat-modeling-agentic-tools review, including the residual obfuscation risk.

## Test plan
| Platform | How |
|---|---|
| Windows | `cargo nextest run -E 'test(orchestrator::hard_risk) or test(orchestrator::policy) or test(orchestrator::config) or test(orchestrator::decision)'`. `src/orchestrator/hard_risk_tests.rs` (new) covers each class, the rule order against ORC-08 reasons, every `unmatchable` trigger and a junction created in a temp dir for AC-7. Decision tests use a counting `Decider` for AC-12. |
| All | `cargo nextest run -E 'binary(hard_risk_corpus)'` over `tests/fixtures/hard_risk/` (new) with the ORC-03.2 captures. The PR records the AC-20 count. |
| macOS, Linux | Same filters. Case folding still applies, so `.ENV` escalates on case-sensitive file systems. |

DoD: `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo nextest run --no-fail-fast`.

## Security / license review
This is a denylist over agent-controlled text, so it cannot be complete. A command can reach
the same effect through a script file, an alias or a tool the table does not know. It narrows
what a profile can delegate. Authority still comes only from ORC-08 grants, and a miss still
meets ORC-08's other rules. False positives only remove a recommendation or an automatic answer.
A hard-risk prompt builds no packet and calls no provider. The vendored lookalike table derives
from Unicode `confusables.txt` (Unicode License v3, compatible with AGPL-3.0-only). Record its
source revision in the file header. No new crates. Rule ids and class names are safe in reason
codes and logs. Record a threat-modeling-agentic-tools review on both PRs.

## Overlaps and existing work
- ORC-08 owns `evaluate`, its reasons and the journal record. This item inserts one step, two
  arguments and four journal fields. ORC-08's ACs hold absent a hard-risk match. Otherwise ORC-20
  takes precedence: ORC-08/AC-3, AC-6 and AC-20 then yield `hard_risk:<class>`. ORC-08/AC-2, AC-4
  and AC-5 keep their reasons, and the match rides on the verdict (AC-4).
- ORC-07 owns the schema and `deny_unknown_fields`. `[hard_risk]` is added here. `policy_revision`
  covers config rules. `RULES_VERSION` covers built-ins.
- ORC-06 supplies prompt kind, labels and `operation`. ORC-03.2 supplies capture text.
- ORC-16 deciders never receive a hard-risk prompt, so no provider output can override it.
- ORC-17's dispatch recheck and ORC-18's queue consume the same verdict. A human can still answer.

## Open questions (owner to confirm)
- Rule position after `missing_operation_details` and before grants (recommended), or first.
- One matching option escalates the whole prompt (recommended), or only that option is removed.
- `opaque_command` as a built-in class (recommended). The alternative folds it into `unmatchable`.
- Vendored lookalike fold plus mixed-script escalation (recommended), or the `unicode-security` crate.
- Built-in protected branches `main`, `master`, `release/*`, `prod`, `production` (recommended).
- A push without an explicit refspec counts as protected (recommended).
- Bounds of 64 KiB per field, depth 32, 128 config rules and 256-byte patterns (recommended).
- Text-word rules on Choice prompts (recommended). They accept false positives such as "deploy docs".
- `[hard_risk]` is global only (recommended). The alternative adds per-profile rules that can only add.

## References
- *Autonomous Software Factories with CLI Coding Agents* (deep research report): explicit
  escalation rules for authentication, secrets, IAM, destructive migrations and deployment.
- DESIGN.md §4 (Evaluate scope), §7 (Permission scope), §8 (Permission scope).
- [ORC-08](ORC-08.md) rule order, [ORC-07](ORC-07.md) schema, [ORC-06](ORC-06.md) `OperationDetails`.
