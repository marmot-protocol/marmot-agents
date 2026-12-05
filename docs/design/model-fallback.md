# Fallback models after subscription exhaustion

Status: proposal for [#300](https://github.com/marmot-protocol/marmot-agents/issues/300). Depends on
[#298](https://github.com/marmot-protocol/marmot-agents/issues/298) and the account-rotation work in
[PR #302](https://github.com/marmot-protocol/marmot-agents/pull/302). Runtime behavior remains
unchanged.

## What a person configures

An agent may have several ordinary accounts and an optional set of fallback accounts. The latter
name the model and, where the driver supports it, provider to use. Fallback is off unless the person
configures it. The core uses the existing account scheduler within each set, and considers the
fallback set only after all ordinary accounts become unusable. When an ordinary account becomes
usable again, stop admitting new turns to the fallback, let active turns end, then switch back. Keep
messages received during the switch and deliver each once.

The core chooses accounts and models; the driver reports capacity and checks whether the harness can
resume with the requested model. Credentials stay with the harness and its own account home. An
exhausted subscription remains ineligible after a model change. Require an explicit capacity signal.

## What the harness accepts

A local experiment on 2026-12-05 used Codex 0.171.0 and a loopback model double, with temporary
homes, dummy credentials and a synthetic conversation. All model requests went to the double. The
same native thread was resumed under a new login home and a different model, then resumed again
under the original model. The double recorded these requests:

| Request | Provider | Model | Result |
| --- | --- | --- | --- |
| Ordinary | double | scripted | HTTP 429 subscription limit |
| Fallback | double | backup-model | Success, original prompt retained |
| Return | double | scripted | Success, original prompt retained |

In a separate probe, `thread/resume` requested a change from provider `double` to `backup`, both
pointing to the same loopback double. Codex rejected it with JSON-RPC error `-32600`: the thread's
model provider cannot be changed on resume. Reject cross-provider native resume during configuration
validation. This result is specific to the tested version; model-pair compatibility, particularly
where reasoning items differ, still needs testing.

An integration test on the proposed #302 scheduler (head `1aa73e3`) also exercised two ordinary
accounts returning scripted subscription-limit errors, followed by an account with a different model
on the same provider. The third request used the fallback model and still contained the original
prompt. The prototype passed its focused scheduler, configuration, driver and integration tests.
Live subscription testing remains outstanding.

## Implementation boundary

- Start with the proved same-provider Codex route. Validate incompatible settings before starting a driver.
  Confirm the thread's provider matches the selected account, including sessions that predate the change.
- Make the fallback tier part of the shared scheduler; each driver opts in only to
  the model and account changes it can prove. Claude Code's account handover is tracked in
  [#301](https://github.com/marmot-protocol/marmot-agents/issues/301). Test the real resumed request and return
  path before enabling its model changes. OpenCode and Antigravity over ACP also need proven account binding
  and structured capacity reports in addition to model selection.
- For an incompatible provider or a different harness, use a new session and an explicitly authorized handoff. That is separate from native account or model
  rotation; see [Q-08](../open-questions.md#q-08-how-do-several-agent-identities-run-together).

Before enabling a driver, test ordinary-first selection, all accounts exhausted, fallback also
exhausted, return with active and incoming turns, restart during a switch, a stopped continuation,
and preserving the original task context in the actual first resumed request. Reject unsupported
combinations unless the owner has explicitly enabled a compatible handoff.
