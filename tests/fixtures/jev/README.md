# Jev contract fixtures (ORC-09.2)

- `design6_choice.json`: the `jev_choice` arguments from DESIGN.md §6. The contract stub
  (`examples/jev_stub.rs`) answers `read_old_save_new` when the decider sends exactly this goal,
  evidence and criteria.
- `initialize_result.json`: the `initialize` result of jev-mcp 0.3.0 (MCP SDK 2.2.0), captured over
  stdio on 2026-12-18 and trimmed to the protocol version, capabilities and server info. The stub
  replays it.
- `jev_choice_input.json`: the required and known argument names of `jev_choice`, and the keys of
  its result envelope, from the same server's `tools/list`.

No `jev_choice` call was captured: that would be a paid call.
