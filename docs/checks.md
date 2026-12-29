# Checks

What to run before you push, and what each command needs and checks: first what CI runs, then a section for each kind
of change. [`AGENTS.md`](../AGENTS.md#verification) has the short version, with the commands that nearly every change
needs. Which layers of tests there are, and why, is in [`design/verification.md`](design/verification.md).

## What CI runs, and when

CI runs these commands (`.github/workflows/ci.yml`), with three exceptions that are marked below: the diagrams,
`tools/record/inventory.py` and ShellCheck on the recorders' scripts. Those are checked only by you. Run everything
that applies before you push:
team PRs run a fast static gate in CI and rely on local verification + hourly `canary`
([D-169](decisions.md#d-169-team-pull-requests-use-a-fast-static-gate-backed-by-hourly-canary-and-the-bisect-agent)):

| Tier | When | What |
| --- | --- | --- |
| Fast Team PR | Same-repo PR into `master` by a `write`/`maintain`/`admin` collaborator without `ci:full`; ~45–60 seconds, zero Rust compile | Verified PR commit signatures, `tree-state` check (fails closed when `red` unless labeled `tree-fix` or `revert`), hard-enforced D-162 commit trailers, `Rust format` (`cargo fmt --all --check`), `ShellCheck`, `Recordings`, `TypeScript`, `Python`, `Documents`, and `CI passed` |
| External / fork PR (or `ci:full` label) | PRs into `master` from forks, non-collaborators or read-only members, or any PR labeled `ci:full`; under 10 minutes (`ci:full` runs the full gate) | All Rust Clippy, workspace tests, conformance, simulator, install scripts, and the TLA+ models when they changed ([D-240](decisions.md#d-240-the-tla-models-are-checked-when-they-change-and-every-night)); external PRs are merged only by a collaborator with write access after reviewing the head commit |
| Release branches | A PR whose target is not `master`, and every push to `release/*` ([D-239](decisions.md#d-239-a-stable-release-is-built-only-from-a-commit-that-passed-the-full-gate)) | Full gate whatever changed, because canary tests only `master`. `release.yml` builds a stable tag, of any track, only when a full gate passed on exactly its commit: this push's, one started by hand, or a `canary` run. So tag once the branch's own run has passed |
| Hourly `canary` | Hourly on `master` (`.github/workflows/canary.yml`), skipping when `master == canary`; aim under 30 minutes ([D-161](decisions.md#d-161-ci-no-longer-runs-on-pushes-to-master), [D-163](decisions.md#d-163-hourly-canary-runs-the-full-gate-on-master-and-refreshes-build-caches), [D-168](decisions.md#d-168-always-on-revert-only-bisect-agent-watches-hourly-canary-and-activates-meltdown-mode)) | Full gate whatever changed, simulator at `MARMOT_AGENT_SIM_RUNS=200`, Docker gateway tests, Kani proofs, the TLA+ models when they changed since the commit `canary` is at ([D-240](decisions.md#d-240-the-tla-models-are-checked-when-they-change-and-every-night)), and `master` cache refresh; fast-forwards `canary` on green, or watched by the revert-only bisect agent |
| Nightly | Once a night on the verified `canary` branch (`.github/workflows/nightly.yml`, [D-164](decisions.md#d-164-nightly-verification-runs-against-the-verified-canary-branch)), and by hand | The simulator on a new seed with many runs, the property tests at `PROPTEST_CASES=10000` and the connectors' changed recordings at `MARMOT_AGENT_CHANGED_RUNS=5000`, five minutes of each fuzz target, TLC on every model and on larger bounds, a coverage report, a 64th of the core's mutants, and `check_cassettes.py`'s report on the model double's cassettes; a failed job opens an issue; once the night's checks of the code pass, which are all but the mutants, the coverage report and the cassettes, it asks `release.yml` for a release candidate of each track, built from that commit ([D-202](decisions.md#d-202-one-trunk-daily-release-candidates-and-stable-releases-from-a-release-branch), [D-252](decisions.md#d-252-mutation-testing-holds-back-no-release-candidate)) |

The job `CI passed` needs every other job of `ci.yml` and is the one check `master` requires. It checks the run's
jobs against the list of names each tier expects (`EXPECTED` in `ci.yml`), so a new job, or a new leg of a matrix,
goes in that list and in its `needs`. Label a team PR `ci:full` to run the full gate before merging, or dispatch
either tier on a branch by hand: `gh workflow run ci.yml --ref <branch> -f tier=pull-request` (or `tier=full`).
While `tree-state` is `red` (Meltdown Mode), only PRs labeled `tree-fix` or `revert` pass the `tree-state` gate.
CI's Rust jobs also set `CARGO_INCREMENTAL=0` and `CARGO_PROFILE_DEV_DEBUG=line-tables-only`, which change how fast
they build and what a cache holds, not what is tested.

## Rust code

For any change to Rust code, `Cargo.toml`, `Cargo.lock` or `rust-toolchain.toml`:

```sh
cargo fmt --all --check
cargo clippy --locked --workspace --all-targets --all-features -- -D warnings
cargo test --locked --workspace --all-features
```

`rustup` installs the pinned compiler the first time. `--locked` fails when `Cargo.lock` is out of date: update
it on purpose, with `cargo update` or by building once without the flag, and commit it.

In the crates that ship, Clippy also refuses a function of more than 100 lines, not counting blank lines and comments
(`too_many_lines`). Those that were longer already carry an `#[expect]` for it. Whoever has to change one of them splits
it first, in a commit that changes nothing else, and takes the mark away: Clippy says so when a mark is no longer
needed. Do not add new marks. Tests, the simulator, the conformance suite and the fuzz targets may have longer
functions.

The workspace's tests include the driver conformance suite (`crates/marmot-agent-conformance`), which runs every
built-in driver on fakes of its harness in about 30 seconds; its Pi tests need `python3`, as Pi's own do. For a
change to a driver, run it alone with `cargo test -p marmot-agent-conformance`.

The workspace's tests include the property tests (D-144): the core's, `cargo test -p marmot-agent --test
properties`, and every built-in translator over its recordings changed at random, `cargo test -p
marmot-agent-conformance --test translators`, each property at proptest's 256 cases unless `PROPTEST_CASES` says
otherwise (the nightly run sets 10,000). A failing case is written to the test's `proptest-regressions` file
(`crates/marmot-agent/tests/proptest-regressions/`, or beside `translators.rs`): commit it with the fix, so it runs
first from then on. They also run every fuzz target's check over its seeds (`crates/marmot-agent-fuzz`, its
`tests/seeds.rs`), on the pinned compiler.

The workspace's tests also run the real Claude Code and the real Codex through the core on the model double
(`tools/model_double`), which stands in for their model, so they need no key or sign-in. They need Node 24 with
`npm ci` run in `packages/claude-code`, and `codex` on the `PATH`, at the release CI installs.

CI runs the workspace's tests in two jobs side by side, the core's package (`-p marmot-agent`) and every other
(`--workspace --exclude marmot-agent --exclude marmot-agent-sim`), which together are the command above.

### The core's run loop, conversation or Marmot side

The workspace's tests include the simulator's at a small count of runs. CI's Rust jobs leave them out and run
them in a job of its own: at the normal count on a pull request, and at 200 in hourly `canary`. That job builds with
the profile `simulator` (`Cargo.toml`), which is release with the debug checks of our own crates. One of them stops
the core when its state changed and a save would miss it, so plain `--release` does not build the simulator. For a
change to the core's run loop, conversation or Marmot side, run that too:

```sh
MARMOT_AGENT_SIM_RUNS=200 cargo test --locked --profile simulator -p marmot-agent-sim --all-features
```

A failure prints the path of a capsule, and CI keeps the capsules as the run's `simulator-capsules` artifact;
`crates/marmot-agent-sim/README.md` says how to replay one.

### A gateway plugin, the install scripts or the import

Hourly `canary` also runs a real Hermes and a real OpenClaw, each in the repository's image of it, on a scripted
model. That needs Docker and the network, and no key or sign-in. There are two sets of tests:

- `gateways` installs an agent in each as a newcomer does, with our script, and then checks what the plugin, the
  core and the gateway do together. Run it for a change to a plugin (`packages/openclaw`, `python/marmot_hermes`),
  to what the core does with one, or to the install scripts.
- `import_gateways` moves an old install of each over. Run it for a change to the import or the install scripts.

```sh
cargo test --locked --all-features -p marmot-agent --test gateways -- --ignored --nocapture
cargo test --locked --all-features -p marmot-agent --test import_gateways -- --ignored --nocapture
```

Each takes some minutes, and some hundreds of megabytes in the temporary folder. Set `TMPDIR` to another one where
that is too small, with a path of at most 24 characters. In CI both run in the job `Move-over tests (Docker)`.

### A connector, the core's socket or the conformance suite

The socket connectors, Claude Code, Hermes and OpenClaw, run the same conformance suite over the core's real
socket, each with a scripted harness inside it (`crates/marmot-agent/tests/conformance_socket.rs`). They need
Python 3.14 and Node 24 with `npm ci` run in both packages, so the test is ignored in the core's tests and CI
runs it in a job of its own, `Conformance (socket)`. Run it for a change to a connector, the core's socket or
the suite:

```sh
cargo test --locked --all-features -p marmot-agent --test conformance_socket -- --ignored
```

Apart from these and [the ones in the real gateways](#a-gateway-plugin-the-install-scripts-or-the-import), CI runs no
ignored test. Nearly all the others need a model key or a signed-in harness.

### A socket message

The socket's messages are described by `fixtures/socket/schema.json`, made from the types in
`crates/marmot-agent/src/socket/wire.rs`, with examples of each message in `fixtures/socket/examples.json`
that the core writes and reads. The workspace's tests fail when either file differs from what the types and
the socket make. When a message changes on purpose, write both again and commit them:

```sh
MARMOT_AGENT_WRITE_SOCKET=1 cargo test -p marmot-agent --lib socket::corpus
```

The Claude Code and OpenClaw packages and the Hermes plugin check themselves against both files in their own
tests, so a change on one side only fails one of them. A field a connector sends that the core's types do not
hold fails too.

### The MDK revision

The core links MDK as a library. The MDK revision moves together with what `Cargo.toml` copies from MDK's: the
`[patch]` entries and how test builds treat dependencies (`[profile.dev.package]`).

## Markdown

For any change to a Markdown file, or to a file a Markdown file links to:

```sh
lychee .    # must report 0 errors
```

[lychee](https://github.com/lycheeverse/lychee) is a link checker. It is a tool, not a dependency of the code:
nothing in `Cargo.toml` names it. CI installs the release named in `.github/workflows/ci.yml`. Install the same
one, from its release page or with `cargo install lychee --locked --version <that version>`. If you cannot
install it, say so in the pull request and let CI run the check.

The settings are in `lychee.toml`. The check covers links inside the repository, and the headings they name.
It does not fetch web addresses; check those by hand.

Codex reads the first 32 KB of `AGENTS.md` and nothing after that, so a test in `tools/ci` fails when the file is
longer: `python3 -m unittest discover -s tools/ci -p test_agents_md.py`. Detail it has no room for goes to this page, or
to another one under `docs/`.

## The TypeScript packages

For any change under `packages/claude-code` or `packages/openclaw`, in that package, with Node 24 (CI uses the
version named in `.github/actions/node/action.yml`):

```sh
cd packages/claude-code   # or packages/openclaw
npm ci
npm run check   # tsc --noEmit
npm test        # replays every recording of that harness against its expected events, runs the
                # transport against fakes: a fake core and a fake SDK, or a fake OpenClaw, and checks
                # every message both ways against fixtures/socket
MARMOT_AGENT_CHANGED_RUNS=2000 node --test test/changed.test.ts   # for a change to the translator: every
                # recording changed at random (D-243), more often than the 200 times of `npm test`
```

A changed recording that fails is named by its recording and a number, which make the same case again.

Each package is installed on its own, so what the two share is in each of them, the same file in both:
`packages/openclaw/test/shared.test.ts` has the list. After a change to one of these files, copy it over the other and
run the checks of both packages. The tests of `packages/openclaw` fail when two copies differ.

## The Hermes plugin

For any change under `python/`, with Python 3.14 (CI uses the release named in `python/.python-version` and
`.github/workflows/ci.yml`). The Hermes plugin uses the standard library and what Hermes provides, and nothing
else:

```sh
cd python
python3 -m unittest discover -s tests   # replays every Hermes recording against its expected events,
                                        # runs the transport against a fake core and a fake Hermes, and
                                        # checks every message both ways against fixtures/socket
MARMOT_AGENT_CHANGED_RUNS=2000 python3 -m unittest discover -s tests -p test_changed.py   # for a change to the
                                        # translator: every recording changed at random (D-243), more
                                        # often than the 200 times of the line above
```

A changed recording that fails is named by its recording and a number, which make the same case again.

## The install scripts, the release and CI

For any change under `install/` or `tools/release/`, or to `tools/tla/run.sh`, with
[ShellCheck](https://github.com/koalaman/shellcheck) at the release CI names (it is a tool, like lychee):

```sh
shellcheck -x install/*.sh tools/release/*.sh tools/tla/run.sh
python3 -m unittest discover -s install -p 'test_*.py'   # runs each install script against a throwaway
                                                         # home, with stand-ins for what it calls
```

`.github/workflows/release.yml` runs on per-track version tags and on manual `workflow_dispatch` (dry-run planning or
`-rc.N` cuts from `canary`), so check changes to it by reading it, by [actionlint](https://github.com/rhysd/actionlint)
if you have it, and with the `tools/release` tests below. Check a change to `ci.yml`, `nightly.yml` or
`.github/actions/` with actionlint too, and by running the tier it changes on its branch by hand
([above](#what-ci-runs-and-when)); `nightly.yml` can be run by hand only once it is on `master`. For a change to
`ci.yml`'s jobs or to `tools/ci`, which the `CI passed` job runs:

```sh
python3 -m unittest discover -s tools/ci -p 'test_*.py'   # the gate passes each tier, and fails when a job
                                                          # the tier expects never ran, was skipped or failed;
                                                          # the flaky job tracker counts each job that failed
                                                          # and then passed, once, and reads no log
python3 tools/ci/check_socket_compat.py --base origin/master   # per-track versions, protocol alignment, and
                                                               # direction-aware socket schema compatibility (D-165)
python3 -m unittest discover -s tools/release -p 'test_*.py'   # release planner, resolver, the full gate a stable tag needs, packaging, and manifests
```

The first of these also tests `tools/ci/flake_report.py`, the script of the flaky job and test tracker
([D-143](decisions.md#d-143-one-issue-tracks-the-ci-jobs-that-flake),
[D-171](decisions.md#d-171-the-flaky-tracker-names-individual-tests-from-machine-readable-junit-results));
check its workflow, `.github/workflows/flake-report.yml`, with actionlint. It counts flaky jobs and names
individual failing tests from JUnit XML artifacts on trusted same-repository runs, reading no job logs, stdout,
stderr, or failure messages. The workflow runs only from `master`; once it is there,
`gh workflow run flake-report.yml` brings the tracker up to date by hand, and opens it if none is open.

### ClawHub release archive preview

Run `tools/release/package_clawhub.sh out` to build the existing plugin with Node 24 and stage a scoped `@marmot-protocol/marmot-agent-openclaw` archive. The script uses `openclaw --version` for the currently installed stable validation host. Inspect the built archive, run `clawhub package validate <unpacked package folder>`, and run `clawhub package publish <archive> --dry-run` with exact source repository and commit metadata.

Install the same archive on a disposable OpenClaw profile and verify that `openclaw plugins inspect marmot --json` reports `plugin.id=marmot` and `plugin.status=loaded`. Test a first reply with a disposable identity and relay, then record the OpenClaw version before publishing. Publish from the approved project account.

## A function that a Kani proof covers

For a change to a function a Kani proof covers (a `proofs` module under `#[cfg(kani)]` in the core: the rights
check, the socket's line reader and token comparison, and where the carrier's cut falls), with
[Kani](https://github.com/model-checking/kani) at the release CI names in `ci.yml` (a tool, like lychee: `cargo
install --locked kani-verifier --version <it>`, then `cargo kani setup`, which installs Kani's own nightly
compiler). The first run builds the core under Kani, which takes about 5 minutes on a fast machine:

```sh
cargo kani -p marmot-agent   # every proof holds, each over every input up to the bound it states
```

## A fuzz target, or code that one reads

For a change to a fuzz target, or to code one reads, fuzz it for a while with cargo-fuzz at the release the
nightly workflow names, on the nightly compiler it names (`FUZZ_TOOLCHAIN`, with its `llvm-tools-preview`),
from its seeds. `cargo fuzz list --fuzz-dir crates/marmot-agent-fuzz` lists the targets:

```sh
cargo run -p marmot-agent-fuzz --example seeds -- target/fuzz-corpus
cargo +nightly-2026-08-21 fuzz run --fuzz-dir crates/marmot-agent-fuzz --features libfuzzer \
    --target x86_64-unknown-linux-gnu <target> target/fuzz-corpus/<target> -- -max_total_time=300
```

The `--target` is for cargo-fuzz's own release builds, which are built for musl and otherwise build the
targets for musl, where the sanitizer does not work. On another machine give its own triple.

An input that makes a target fail is written under `crates/marmot-agent-fuzz/artifacts/`, which git ignores.
Never commit one as it is: make it a test, as small as it can be, the way the property tests' cases are kept.

## The TLA+ models, or code that one follows

For any change under `formal/` or `tools/tla/`, with Java 21, or Docker when there is no Java (the script then runs
TLC in a pinned Java image):

```sh
python3 tools/tla/check.py   # the fair models pass; every counterexample, deliberate defect and
                             # reachability probe fails as stated, and each counterexample's schedule
                             # is the committed one. TLC is downloaded once, pinned by version and
                             # checksum, by tools/tla/run.sh
```

The check reads the models, never the code. So after a change to code that a model follows, look whether the model
still says what the code does, and change it if not: the core for `CoreLifecycle` (`formal/tla/README.md`) and
`ActivityHoldBack`, the core's socket and the Claude Code, OpenClaw and Hermes connectors for `SocketProtocol`, the
built-in drivers for `DriverTransport`, and the install scripts for `InstallUpgrade`, each on its page in
`formal/tla/`. The summary of a pull request's run into `master`, and of `canary`'s, names them.

The nightly workflow runs `python3 tools/tla/check.py` as above, and with `--bounds larger`, safety on
`CoreLifecycle`'s larger bounds in `formal/tla/README.md`, which takes longer than a pull request may. It adds
`--limit 25`, so that a case in which TLC hangs is stopped after 25 minutes and runs once more.

## A diagram

For a change to a diagram, which CI does not check:

```sh
python3 docs/images/generate.py   # commit the regenerated files
git diff --stat                   # the SVG files must not change unless generate.py did
```

## Recordings, translators and the event model

For a change to the recordings, the recording tools, the model double or the event model:

```sh
python3 tools/record/inventory.py fixtures/recordings/codex --kinds    # every file must parse; CI does not run this
python3 tools/record/inventory.py fixtures/recordings/claude --kinds   # nor this
python3 tools/record/inventory.py fixtures/recordings/acp/opencode --kinds   # nor this
python3 tools/record/inventory.py fixtures/recordings/acp/goose --kinds      # nor this
python3 tools/record/inventory.py fixtures/recordings/acp/cursor --kinds     # nor this
python3 tools/record/inventory.py fixtures/recordings/acp/antigravity --kinds  # nor this
python3 tools/record/inventory.py fixtures/recordings/pi --kinds             # nor this
python3 -m unittest discover -s tools/record -p 'test_*.py'            # the scrubber and the recorders (Node 24)
shellcheck -x tools/record/*/record.sh tools/record/publish-recording.sh   # CI does not run this
python3 -m unittest discover -s tools/model_double -p 'test_*.py'      # the model double's wire formats
```

Each recording has a file of the same name in `expected/` beside it, with the events that its driver or plugin must
make of it ([D-242](decisions.md#d-242-each-drivers-replay-test-writes-its-expected-events-and-the-python-prototype-is-gone)).
For a change to a recording, a translator or the event model:

```sh
cargo test -p marmot-agent-codex --test replay        # fixtures/recordings/codex
cargo test -p marmot-agent-acp --test replay          # each folder under fixtures/recordings/acp
cargo test -p marmot-agent-pi --test replay           # fixtures/recordings/pi
node --test packages/claude-code/test/replay.test.ts  # fixtures/recordings/claude
node --test packages/openclaw/test/replay.test.ts     # fixtures/recordings/openclaw
PYTHONPATH=python python3 -m unittest discover -s python/tests -p test_replay.py   # fixtures/recordings/hermes
cargo test -p marmot-agent-events --test expected     # the core reads every expected event, and no recording
                                                      # ends with an item left open
```

A replay test also fails when the translator has no rule for a message, when a recording is empty or has no file in
`expected/`, and when a file there has no recording. CI on a team pull request compiles no Rust, so run those of Codex,
ACP and Pi yourself.

When a translation changes on purpose, put `MARMOT_AGENT_WRITE_EXPECTED=1` before the harness's command: it writes the
files whose events changed. Commit them, and **say in the pull request why each kind of change in them is right**, going
by the recording and the event model. Nobody reads the event model a second time for you, so a mistake in the
translation is now a mistake in the expected events too. Never write them again only to make the test pass.

Before relying on a claim in `docs/reference/harness-messages.md`, find it in a recording. Each recording is
one harness version on one day.
