# AGENTS.md - marmot-agents

Rules and routing for coding agents working in this repository. `README.md` is the overview for people; do not
duplicate it here.

## What this is

Connectors that put AI agent harnesses (Claude Code, Codex, Hermes and others) into Marmot group chats.

**Status: every harness is driven, and many agents have moved here from MDK's old connectors
([D-238](docs/decisions.md#d-238-the-swap-is-done-and-the-agents-in-use-count-as-its-test)).**
The Rust workspace under `crates/` has
ten crates, and CI checks them: `marmot-agent-events`, the agent event and its eleven item types;
`marmot-agent-driver`, the trait a driver implements; the built-in drivers `marmot-agent-codex` (Codex, with
its subagents shown in the chat that started them, each in a thread of its own,
[D-117](docs/decisions.md#d-117-codexs-subagents-are-switched-on-and-shown-flat-in-the-chat-that-started-them),
[D-142](docs/decisions.md#d-142-how-subagent-threads-are-built)),
`marmot-agent-acp` (OpenCode, Goose, Cursor and Antigravity over ACP) and `marmot-agent-pi` (Pi, in a container from
`tools/pi`); `marmot-agent`, the core, which runs one agent's account through MDK and
drives a built-in driver or serves a local socket; `marmot-agent-chat`, a terminal client for trying it;
`marmot-agent-sim`, a deterministic simulator that runs the real core against a simulated MDK and a scripted
driver, with faults, from a seed; and `marmot-agent-conformance`, the suite every driver must pass, on scriptable
fakes of the harnesses; and `marmot-agent-fuzz`, the fuzz targets for everything the core reads from outside.
Over the socket connect `packages/claude-code`, the Claude Code driver, and two **channel plugins**,
`packages/openclaw` for OpenClaw and `python/marmot_hermes` for Hermes, which run inside those gateways as one of
their channels, with a narrower contract than a driver
([D-113](docs/decisions.md#d-113-hermes-and-openclaw-are-channel-plugins-with-a-narrower-contract-than-a-driver)). Each driver
has a scenario that runs it end to end against the real harness on MDK's test relay. What is built next, and in what order, is in
[`docs/plan.md`](docs/plan.md). The core program is called `marmot-agent`
([D-050](docs/decisions.md#d-050-the-core-program-is-called-marmot-agent)). Everything else is design and
decisions under `docs/`, plus recorded harness sessions and the tools that made them. The old connectors' code
(`integrations/`, `crates/agent-connector`, `crates/agent-control`) was removed from MDK in
[mdk#4329](https://github.com/marmot-protocol/mdk/pull/4329); their source survives at MDK's `wn-agent-v*` tags,
the last `wn-agent-v0.24.0-rc.1`. Existing installs keep running and move over with [`docs/move.md`](docs/move.md).

## Read these first

1. [`docs/README.md`](docs/README.md): the design in three minutes.
2. [`docs/plan.md`](docs/plan.md): what is being built, in what order, and how the work runs.
3. [`docs/current-state.md`](docs/current-state.md): what is true of the system now, in five minutes, with a link
   to the decision behind each line.
4. [`docs/decisions.md`](docs/decisions.md): the record of what is decided, and why. Read the entries you need.
   Treat every entry as settled.
5. [`docs/open-questions.md`](docs/open-questions.md): what is not decided.

## Where to go

| Task | Start here |
| --- | --- |
| See what to build next | `docs/plan.md` |
| See what is true of the system now | `docs/current-state.md`, then the decisions it links to |
| Try the core by hand | `docs/try.md`, then `crates/marmot-agent-chat` |
| Understand how the parts fit | `docs/design/architecture.md` |
| Work on what agents send to the chat | `docs/design/event-model.md`, then `docs/design/event-carrier.md` |
| Work on what people send back to an agent | `docs/design/answers-and-controls.md` |
| Work on how a chat shows subagents | `docs/design/subagents.md`, then `docs/reference/subagents-prior-art.md` and `fixtures/recordings/codex/subagents` |
| Work on the boundary to TypeScript and Python programs | `docs/design/socket-protocol.md` |
| Change a socket message, or see every one exactly | `crates/marmot-agent/src/socket/wire.rs`, then `fixtures/socket` |
| Add or change a harness driver | `docs/design/drivers.md`, then `docs/reference/harness-interfaces.md` |
| See what a channel plugin must and need not do | `docs/design/drivers.md` ("Channel plugins"), then the gateway's reference page |
| Check what today's MDK connectors do | `docs/reference/current-connectors.md` |
| See how T3 Code, Buzz and ACP solve this | `docs/reference/prior-art.md` |
| See what Codex, Claude Code and Pi really send | `docs/reference/harness-messages.md`, then `fixtures/recordings/` |
| See what Hermes hands a platform plugin | `docs/reference/hermes-messages.md` |
| See what MDK supports for several identities in one program | `docs/reference/mdk-multiple-identities.md` |
| See what OpenClaw hands a channel plugin | `docs/reference/openclaw-messages.md` |
| Record a new session or scenario | `tools/record/README.md` |
| See or change the events that a recording gives | `expected/` beside the recording, then `docs/checks.md` for how to write it again |
| See what to run before you push, what a check needs, or what CI runs | "Verification" below, then `docs/checks.md` |
| Change a diagram | `docs/images/generate.py` |
| Work on the item types in Rust | `crates/marmot-agent-events`, after `docs/design/event-model.md` |
| Work on the driver trait, the capability flags, or what the built-in drivers share | `crates/marmot-agent-driver`, after `docs/design/drivers.md` |
| Work on the Codex driver | `crates/marmot-agent-codex`, after `fixtures/recordings/codex` and its `expected/` events |
| Work on the Pi driver | `crates/marmot-agent-pi`, after `fixtures/recordings/pi`, its `expected/` events and the Pi section of `docs/design/drivers.md` |
| Work on the Claude Code driver's translation | `packages/claude-code/src/translate.ts`, after `fixtures/recordings/claude` and its `expected/` events |
| Work on the Claude Code driver's transport | `packages/claude-code/src/connector.ts`, after `docs/design/drivers.md` and `docs/design/socket-protocol.md` |
| Work on the ACP driver | `crates/marmot-agent-acp`, after `fixtures/recordings/acp` and its `expected/` events |
| Work on the OpenClaw plugin's translation | `packages/openclaw/src/translate.ts`, after `fixtures/recordings/openclaw` and its `expected/` events |
| Work on the OpenClaw plugin's transport or its container | `packages/openclaw/src/connector.ts` and `src/index.ts`, after `docs/design/drivers.md` and `docs/reference/openclaw-messages.md` |
| Work on the Hermes plugin's translation | `python/marmot_hermes/translate.py`, after `fixtures/recordings/hermes` and its `expected/` events |
| Work on the Hermes plugin's transport | `python/marmot_hermes/connector.py` and `adapter.py`, after `docs/design/drivers.md` and `docs/reference/hermes-messages.md` |
| Work on the core | `crates/marmot-agent`, after `docs/plan.md` and `docs/design/architecture.md` |
| Work on the install scripts | `install/lib.sh`, then the harness's script beside it, after `README.md` ("Installing an agent"); what they leave to the core is `crates/marmot-agent/src/home.rs` ([D-245](docs/decisions.md#d-245-the-install-scripts-leave-copying-a-home-and-checking-keys-to-marmot-agent)) |
| Work on the release | `.github/workflows/release.yml`, `tools/release/package.sh`, `package_connector.sh`, `plan_release.py`, `resolve_release.py`, `full_gate.py`, and `write_manifest.py`; the daily MDK pin bump is `.github/workflows/mdk-rc-bump.yml` and `tools/release/bump_mdk.py` ([D-202](docs/decisions.md#d-202-one-trunk-daily-release-candidates-and-stable-releases-from-a-release-branch), [D-239](docs/decisions.md#d-239-a-stable-release-is-built-only-from-a-commit-that-passed-the-full-gate)) |
| Work on moving an install over | `crates/marmot-agent/src/import`, after `docs/move.md` and `docs/reference/current-connectors.md` |
| Change the compiler, the workspace settings or CI | `rust-toolchain.toml`, `Cargo.toml`, `.cargo/config.toml`, `.github/workflows/ci.yml`, `nightly.yml` and `.github/actions/rust` |
| Plan or add tests, models or proofs | `docs/design/verification.md` |
| See which jobs are flaky, or fix one | The open "Flaky job tracker" issue, then `docs/design/verification.md` ("Flaky tests") and `tools/ci/flake_report.py` |
| Run a real harness on a scripted or recorded model, or record a cassette | `tools/model_double/README.md`, after `docs/design/verification.md` ("A model double") |
| Work on the simulator, or replay one of its failure capsules | `crates/marmot-agent-sim/README.md`, after `docs/design/verification.md` |
| Work on the driver conformance suite or its fake harnesses, or add a driver to it | `crates/marmot-agent-conformance/README.md`, after `docs/design/verification.md` |
| Add or change a property test, a fuzz target or a Kani proof | `docs/design/verification.md` (layers 5 to 7), then `crates/marmot-agent/tests/properties`, `crates/marmot-agent-fuzz/src/lib.rs` or the `proofs` modules; for a connector, its `changed` test in `packages/*/test` or `python/tests` |
| Change the link check | `lychee.toml` |

## The shape, in brief

- One Rust **core program** holds the Marmot side (through MDK as a library) and the conversation handling.
- Each harness has a **driver**: it speaks the harness's own interface and translates to shared Marmot agent
  events.
- Rust drivers (Codex, Pi, ACP) are built into the core behind one trait; Cursor uses the ACP one. The Claude
  Code driver is a TypeScript program. Hermes and OpenClaw are messaging gateways, and connect through a
  **channel plugin** inside each: the gateway keeps its sessions, media, allow-lists and tool verbosity, and the
  core still decides who may prompt and approve. All three connect to the core over a **local socket**.
- Every agent event carries an item type from a shared vocabulary, a plain rendering, and the harness's native
  payload.

## How we work

- **The plan is the go-ahead.** Build what [`docs/plan.md`](docs/plan.md) lays out, milestone by milestone,
  without asking at each step. Build nothing outside it.
- **Decide what is internal yourself**: code layout, defaults, which cases to handle, tests. Record a choice in
  `docs/decisions.md` only when others can see it.
- **The project owner decides** what other programs, apps or people see, privacy and security, who may do
  what, any change to a decision, and the plan's scope and order. Gather those questions, normally once per
  milestone, each with your recommendation and the reason. Carry on meanwhile with the recommendation, marked
  as provisional, except on privacy or security, which wait.
- **One pull request per piece of work that makes sense alone**, on its own branch from `master`.
- **One round of review per code change**, by the two other models (using
  [`.agents/skills/review-local`](.agents/skills/review-local/SKILL.md) and
  [`.agents/skills/land-change`](.agents/skills/land-change/SKILL.md)). Fix blockers, and check again only if the
  fix is large. Fix lesser findings when cheap; otherwise open an issue. Decisions and documents need none.
- **The skills listed in [`.agents/skills/.vendored`](.agents/skills/.vendored) are exact copies** from
  [agent-tools](https://github.com/erskingardner/agent-tools), so do not edit them here. What we do differently goes
  in `.agents/<skill>.md`, such as [`.agents/land-change.md`](.agents/land-change.md): each skill reads that file
  first, and it wins. What should change for every repository goes to agent-tools; its `scripts/vendor-skills.sh` then
  updates the copies.
- **Record commit trailers on the final signed commit**
  ([D-162](docs/decisions.md#d-162-pull-requests-record-verification-review-and-release-impact-trailers-on-the-tip-commit),
  preserved on `master` under GitHub's `COMMIT_MESSAGES` squash setting), and verify them locally with
  `python3 tools/ci/check_pr_trailers.py`:
  - `Local-Checks: <commands run locally>`
  - `Local-Review: <seat-a> + <seat-b> merge @ <short-sha>` (or `human` / `exempt (<reason>)`)
  - `Release-Impact: none | patch | minor` (audited by both review seats)
  - Optional `Changelog: <one-line summary>` for user-facing changes.
- **Merge** once CI passes and the review left no blocker unfixed. The owner reads each milestone's work at its
  end.
- **Sign every commit.** If signing or `gh` is not set up on the machine, stop and say so.
- **Do not touch the MDK repository.** Read it when you need to. Changes to it are the owner's to arrange.
- **Report plainly.** If a test fails or you skipped a step, say so.

These are recorded as
[D-054](docs/decisions.md#d-054-changes-arrive-as-small-signed-pull-requests-that-ci-checks) and
[D-068](docs/decisions.md#d-068-work-follows-the-plan-and-the-builder-decides-what-is-internal).

## Rules that are settled

Each rule links to its decision. Do not work around one; if you think it is wrong, say so and propose a
replacement entry.

- Drivers and channel plugins never decide who may prompt or approve, and never touch keys, groups or relays.
  The core does
  ([D-004](docs/decisions.md#d-004-four-layers-with-drivers-behind-one-trait),
  [D-010](docs/decisions.md#d-010-the-owner-sets-who-may-prompt-and-who-may-approve)).
- Nothing above a driver depends on which harness is behind it
  ([D-004](docs/decisions.md#d-004-four-layers-with-drivers-behind-one-trait)).
- Pass agent activity through: reasoning, tool calls, results, plans. Do not hide it
  ([D-008](docs/decisions.md#d-008-pass-everything-through)).
- Never drop the native payload when translating
  ([D-007](docs/decisions.md#d-007-one-shared-event-vocabulary)). There are three exceptions: a secret
  question that is no longer waiting carries none
  ([D-056](docs/decisions.md#d-056-a-secret-question-carries-a-native-message-only-while-it-is-waiting)),
  for the pilot the core sends none to a chat that is not sent the agent's full activity
  ([D-136](docs/decisions.md#d-136-for-the-pilot-the-agents-full-activity-goes-only-to-the-owners-two-person-chat-unless-the-owner-lists-the-group)),
  and the core leaves it out of an item over 64 KB. A driver never leaves out or cuts anything to fit
  that limit ([D-026](docs/decisions.md#d-026-an-agent-item-is-at-most-64-kb),
  [D-057](docs/decisions.md#d-057-the-core-applies-the-64-kb-limit)).
- Build on the vendor's official interface or library where one exists
  ([D-006](docs/decisions.md#d-006-prefer-official-interfaces-and-libraries)). Codex is the one exception
  to "library": its driver speaks `codex app-server` with types of its own, and links neither OpenAI's crates
  nor `codex-codes`
  ([D-055](docs/decisions.md#d-055-the-codex-driver-reads-codexs-messages-with-types-of-its-own)).
- Cross-language code talks to the core over the socket. Do not add linked libraries or C interfaces
  ([D-003](docs/decisions.md#d-003-the-boundary-to-other-languages-is-a-local-socket)).
- Use MDK as a Rust library. Do not shell out to its command-line tool
  ([D-002](docs/decisions.md#d-002-one-rust-core-program-with-mdk-as-a-library)).
- Prompting and approving default to the owner only
  ([D-010](docs/decisions.md#d-010-the-owner-sets-who-may-prompt-and-who-may-approve)).
- Build with the compiler in `rust-toolchain.toml`, which is MDK's. No unsafe code: `.cargo/config.toml` forbids
  it in every crate, and a `RUSTFLAGS` environment variable would replace that setting, so do not set one.
  Every crate lives under `crates/`, takes the workspace's settings and is named `marmot-agent-…`
  ([D-053](docs/decisions.md#d-053-the-rust-workspace-builds-with-mdks-compiler-and-forbids-unsafe-code),
  [D-050](docs/decisions.md#d-050-the-core-program-is-called-marmot-agent)).

## Rules from the MDK connectors do not carry over

The existing connectors have many rules in their own `AGENTS.md` files. This project starts from a blank slate.
A rule applies here only if it is in `docs/decisions.md`. In particular, "never expose reasoning or tool output"
was dropped on purpose.

`docs/reference/current-connectors.md` ends with a list of behaviours that work today and should not be lost.
Those are things to preserve, not rules to copy.

## Keeping the record

- **A decision made in conversation is not real until it is in `docs/decisions.md`.** Add it in the same change
  as the work it affects, with the date and the reason.
- **A change that adds or replaces a decision updates `docs/current-state.md` in the same change**: the line it
  changes, its link, and the commit the page was brought up to date at
  ([D-114](docs/decisions.md#d-114-a-current-state-page-sits-beside-this-record-and-every-new-decision-updates-it)).
- **Never change the meaning of an old entry.** Add a new one and mark the old one as replaced.
- **When a question is settled, move it** from `docs/open-questions.md` to `docs/decisions.md`.
- **When a decision turns a pull request down, name it** in [`.agents/pr-triage.md`](.agents/pr-triage.md) too, so
  that the next one like it gets the same answer.
- **Every design page states its status** at the top: what on it is decided and what is a proposal. Keep that
  line true.
- **Work items are GitHub issues**, not files. The wiki is not used
  ([D-016](docs/decisions.md#d-016-decisions-and-design-live-in-this-repository-work-items-live-in-issues)).
- **An issue is a proposal, whoever opened it.** It settles nothing, even when it is titled after an open
  question or written as if the matter were closed. Read it as input. A point is decided only when the project
  owner accepts it and it is recorded in `docs/decisions.md`. Do not design or build around an issue that has
  not been accepted.

## Writing documents

There are two kinds, for two readers
([D-018](docs/decisions.md#d-018-documents-serve-both-people-and-agents)).

- **For people:** `README.md`, `docs/README.md` and `docs/design/`. Short, plain words, a diagram where it shows
  something prose cannot. A newcomer should be able to follow `docs/README.md` in three minutes. Put detail in a
  reference page and link to it.
- **For agents:** `docs/reference/`. As long and exact as needed. Each page starts by saying when its facts were
  read, how, and what was and was not checked.

Other rules:

- **Harness facts go stale in weeks.** Before relying on a version, command or capability in
  `docs/reference/`, re-check it and update the page and its date.
- **Mark what you inferred.** If a claim was concluded and not read in a source, say so.
- **Diagrams are generated.** Edit `docs/images/generate.py`, run `python3 docs/images/generate.py`, and commit
  the light and dark SVG files together. Never edit an SVG by hand. Embed a diagram with a `<picture>` element
  that offers both, as `docs/README.md` does.
- **Do not add `CLAUDE.md` files.** `AGENTS.md` is the one agent-instruction file, as in MDK. Keep it under 32 KB,
  because Codex reads no more of it than that. Detail belongs on a page under `docs/`, as the checks do.

## Privacy

This is a private messenger. Do not put real keys, account or group identifiers, relay addresses, message text,
prompts or model output into documents, fixtures, tests or logs. What a log may hold is in
[D-071](docs/decisions.md#d-071-what-may-be-logged).

Recorded sessions have their own rules:

- **Record only scripted scenarios in a throwaway copy of `tools/record/demo`.** Never commit a recording of
  real work, even scrubbed.
- **Keep raw recordings outside the repository.** They contain local paths and account details.
- **Run `tools/record/scrub.py` and read its output before committing.** It fails if it finds a path, e-mail
  address, host name or user name, but a clean exit is not proof. Check the diff yourself.
- **Real sessions may be analysed locally for structure only**: message kinds, field names, types and counts,
  as in `docs/reference/data/`. Never values.

## Related repositories

| Repository | Relation |
| --- | --- |
| `marmot-protocol/mdk` | The Marmot implementation this project depends on, and home of the connectors being replaced |
| `marmot-protocol/marmot` | The protocol specification; the agent event kinds will probably be specified there |
| `marmot-protocol/whitenoise-android`, `whitenoise-ios` and the other apps | The clients that render agent events |

## Verification

Run everything that applies to your change before you push. CI does not do it for you before the merge: a team pull
request gets a quick check that compiles no Rust, and the full one runs on `master` once an hour
([D-169](docs/decisions.md#d-169-team-pull-requests-use-a-fast-static-gate-backed-by-hourly-canary-and-the-bisect-agent)).

Nearly every change needs one of these two. For any change to Rust code, `Cargo.toml`, `Cargo.lock` or
`rust-toolchain.toml`:

```sh
cargo fmt --all --check
cargo clippy --locked --workspace --all-targets --all-features -- -D warnings
cargo test --locked --workspace --all-features
```

For any change to a Markdown file, or to a file a Markdown file links to:

```sh
lychee .    # must report 0 errors
```

What else to run depends on what you changed. Each row links to its section of [`docs/checks.md`](docs/checks.md), which
has all the commands, what they need and what they check. Read the section first: some rows name only a part of it.

| A change to | Run |
| --- | --- |
| [Rust code](docs/checks.md#rust-code) | The three commands above. The tests need `python3`, `codex`, and Node 24 with `npm ci` run in `packages/claude-code` |
| [The core's run loop, conversation or Marmot side](docs/checks.md#the-cores-run-loop-conversation-or-marmot-side) | `MARMOT_AGENT_SIM_RUNS=200 cargo test --locked --profile simulator -p marmot-agent-sim --all-features` |
| [A gateway plugin, the install scripts or the import](docs/checks.md#a-gateway-plugin-the-install-scripts-or-the-import) | With Docker: `cargo test --locked --all-features -p marmot-agent --test gateways --test import_gateways -- --ignored --nocapture` |
| [A connector, the core's socket or the conformance suite](docs/checks.md#a-connector-the-cores-socket-or-the-conformance-suite) | `cargo test --locked --all-features -p marmot-agent --test conformance_socket -- --ignored` |
| [A socket message](docs/checks.md#a-socket-message) | `MARMOT_AGENT_WRITE_SOCKET=1 cargo test -p marmot-agent --lib socket::corpus`, and commit what it writes |
| [The MDK revision](docs/checks.md#the-mdk-revision) | It moves together with what `Cargo.toml` copies from MDK's |
| [`packages/claude-code`, `packages/openclaw`](docs/checks.md#the-typescript-packages) | In the package: `npm ci`, `npm run check` and `npm test`. For its translator also `MARMOT_AGENT_CHANGED_RUNS=2000 node --test test/changed.test.ts` |
| [`python/`](docs/checks.md#the-hermes-plugin) | In `python/`: `python3 -m unittest discover -s tests`. For its translator also `MARMOT_AGENT_CHANGED_RUNS=2000 python3 -m unittest discover -s tests -p test_changed.py` |
| [`install/`, `tools/release/`, `tools/ci/`, `tools/tla/run.sh`](docs/checks.md#the-install-scripts-the-release-and-ci) | In the first three: `python3 -m unittest discover -s <folder> -p 'test_*.py'`. For a shell script: ShellCheck |
| [A workflow or `.github/actions/`](docs/checks.md#the-install-scripts-the-release-and-ci) | actionlint, the tests of `tools/ci` and `tools/release`, and the tier it changes, by hand on your branch |
| [A function that a Kani proof covers](docs/checks.md#a-function-that-a-kani-proof-covers) | `cargo kani -p marmot-agent` |
| [A fuzz target, or code that one reads](docs/checks.md#a-fuzz-target-or-code-that-one-reads) | That target for a while, with cargo-fuzz |
| [`formal/`, `tools/tla/`, or code that a model follows](docs/checks.md#the-tla-models-or-code-that-one-follows) | `python3 tools/tla/check.py`. It never reads the code, so look whether the model still says what the code does |
| [A diagram](docs/checks.md#a-diagram) | `python3 docs/images/generate.py`. CI does not check diagrams |
| [A recording or its tools, the model double, a translator, the event model](docs/checks.md#recordings-translators-and-the-event-model) | The replay test of each harness it touches, `cargo test -p marmot-agent-events --test expected`, and the tools' own tests |

**When expected events change, say in the pull request why each kind of change in them is right**, going by the
recording and the event model. Nobody reads the event model a second time for you, so a mistake in the translation is a
mistake in the expected events too. Never write them again only to make the test pass.

`CI passed` is the one check that `master` requires. What it stands for depends on the pull request:

- **From the team into `master`: the fast tier**, about a minute. Signatures, trailers, `tree-state`, `cargo fmt`,
  ShellCheck, the recording tools, the TypeScript packages, Python and the links.
- **From outside: also** Clippy, the Rust tests, the simulator, the install scripts, and the TLA+ models if they
  changed.
- **With the label `ci:full`, or into any other branch: the full tier**, which adds the gateway tests and the Kani
  proofs.

[What CI runs, and when](docs/checks.md#what-ci-runs-and-when) has the whole table, with release branches, the hourly
`canary` and the nightly run.
