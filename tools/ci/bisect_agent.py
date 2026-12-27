#!/usr/bin/env python3
"""Always-on revert-only Bisect Agent for marmot-protocol/marmot-agents (D-168, #222).

Watches completed `.github/workflows/canary.yml` runs on `master`, those of this repository that
were started by the schedule or by hand, classifies failures into
four buckets (`infra`, `known_flake`, `suspected_race`, `deterministic_regression`),
bisects deterministic regressions over `canary..tip` by exporting each commit via
`git archive` and running checks inside a `bwrap` (bubblewrap) read-only-root + PID/IPC/mount
namespace sandbox with bot credentials and the control checkout masked out, opens a signed
`revert` PR when `git revert` applies cleanly and passes the exact failed check, and enters
Meltdown Mode (`tree-state` = `"red"` + White Noise / Marmot alert) whenever automated
recovery cannot safely fix `master`.

After a failure that may be random, the failed jobs of the same run are run again, and no new run is
started. A job that passes then has flaked, and the Flaky job tracker counts it (D-223).

A run in which only known flaky tests failed (the tracker names every test that its JUnit results
name) does not enter Meltdown Mode, unless the local check shows a real break. The commit is tried up
to `KNOWN_FLAKE_RUNS` times, and each such failure is recorded on the canary issue (D-217).

When `tree-state` is `"red"` and a completed `canary.yml` run genuinely advanced `canary`
to cover `master` (ignoring skipped runs), automatically resets `tree-state` back to `"green"`.

Supports `--mode dry-run` (default; persists local dry-run state so timer ticks do not
repeat work, while performing zero remote mutations) and `--mode live`.
"""

from __future__ import annotations

import argparse
import dataclasses
import datetime as dt
import fcntl
import json
import os
import re
import shlex
import shutil
import subprocess
import sys
import time
from dataclasses import dataclass, field
from pathlib import Path
from typing import Callable, Iterator, Optional
from urllib.parse import quote

sys.path.insert(0, str(Path(__file__).resolve().parent))
import flake_report  # noqa: E402

DEFAULT_REPO = "marmot-protocol/marmot-agents"
CANARY_WORKFLOW = "canary.yml"
# Its triggers: the schedule, and by hand, which is also how this agent starts a run.
CANARY_EVENTS = {"schedule", "workflow_dispatch"}
CANARY_ISSUE_TITLE = "Canary: full gate failed"
FLAKE_ISSUE_LABEL = "flaky-tracker"
WORKFLOW_ACCOUNT = "github-actions[bot]"  # opens the issues of the workflows
# How often one commit may fail only on known flaky tests before the agent stops trying (D-217): the
# first time and three more. So far one further try in three has failed again.
KNOWN_FLAKE_RUNS = 4
HEX_SHA_RE = re.compile(r"^[0-9a-f]{40}$")

# Jobs that never indicate an independent code failure on their own.
PURE_WRAPPER_JOBS = {
    "Report canary failure",
    "Fast-forward canary",
    "Check whether master moved",
    "Tier and changed paths",
    "CI / Tier and changed paths",
}

# Gate jobs that fail whenever an inner job fails, but also run `tools/ci` tests themselves.
GATE_JOBS = {"CI passed", "CI / CI passed"}

# Labels that exempt a recovery PR from Meltdown Mode (`tree-state=red`, D-168 / D-169).
RECOVERY_LABELS = frozenset({"tree-fix", "revert"})

# cargo and rustc write these into a job's log, also in the middle of what the markers below look for:
# two of them stand between `error[E0425]` and the colon after it.
COLOUR_CODES = re.compile(r"\x1b\[[0-9;]*m")

# Test/compiler failure markers that indicate a real failure rather than an infra outage.
REAL_FAILURE_MARKERS = [
    re.compile(r"test result: FAILED", re.I),
    re.compile(r"error\[E\d{4}\]:"),
    re.compile(r"FAILED \(failures=|FAILED \(errors="),
    re.compile(r"AssertionError|panicked at|exit status: 1", re.I),
]

# Curated infrastructure / runner / network outage patterns (Bucket 1).
INFRA_PATTERNS = [
    re.compile(r"The runner has received a shutdown signal", re.I),
    re.compile(r"The self-hosted runner:.*lost communication", re.I),
    re.compile(r"lost communication with the server", re.I),
    re.compile(r"No space left on device|ENOSPC", re.I),
    re.compile(r"HTTP\s+(502|503|504|429)\b", re.I),
    re.compile(r"API rate limit exceeded|secondary rate limit", re.I),
    re.compile(r"Failed to restore.*cache|Cache service responded with", re.I),
    re.compile(
        # The status is a number of its own. One in a link or a path is none, such as `/artifacts/17836502675`,
        # `/issues/503` or `lib.rs:503:12`.
        r"(crates\.io|index\.crates\.io|registry\.npmjs\.org|pypi\.org|ghcr\.io|registry-1\.docker\.io|github\.com)"
        r".*(timed out|connection reset|could not resolve|TLS|(?<![\w/#:])50[234]\b|ECONNRESET|ETIMEDOUT|EAI_AGAIN)",
        re.I,
    ),
    re.compile(r"error: failed to get `.*` as a dependency.*Spurious network error", re.I),
    re.compile(r"Could not resolve host:", re.I),
    re.compile(r"The operation was canceled\.", re.I),
]

# Allowlisted environment variables forwarded to checked-out repository test commands.
ALLOWED_CHECK_ENV_KEYS = (
    "PATH",
    "ODIN",  # Kept so historical bisects crossing MDK's pure-Rust markdown upgrade still work.
    "RUSTC_WRAPPER",
    "SCCACHE_DIR",
    "SCCACHE_CACHE_SIZE",
    "CARGO_PROFILE_DEV_DEBUG",
    "LANG",
    "LC_ALL",
    "USER",
)


@dataclass(frozen=True)
class JobSpec:
    command: str  # steps with ` && ` between them, and no brackets: a failed run names its step
    required_bins: tuple[str, ...] = ()


# Maps normalized CI job names (with leading "CI / " stripped) to local reproduction commands.
# Note: test_bisect_agent verifies that every job name in .github/workflows/ci.yml is present
# here; keep the commands aligned with ci.yml when workflow steps change.
JOB_SPECS: dict[str, JobSpec] = {
    "Rust format": JobSpec(
        command="cargo fmt --all --check",
        required_bins=("cargo",),
    ),
    "Rust format and Clippy": JobSpec(
        command="cargo fmt --all --check && cargo clippy --locked --workspace --all-targets --all-features -- -D warnings",
        required_bins=("cargo",),
    ),
    "Rust tests (core)": JobSpec(
        command="npm ci --prefix packages/claude-code && cargo test --locked --all-features -p marmot-agent",
        required_bins=("cargo", "npm", "codex"),
    ),
    "Rust tests (drivers and the rest)": JobSpec(
        command="cargo test --locked --all-features --workspace --exclude marmot-agent --exclude marmot-agent-sim",
        required_bins=("cargo",),
    ),
    "Simulator": JobSpec(
        command=(
            "cargo test --locked --profile simulator -p marmot-agent-sim --all-features --no-run && "
            "MARMOT_AGENT_SIM_RUNS=200 timeout --kill-after=30s 4m "
            "cargo test --locked --profile simulator -p marmot-agent-sim --all-features"
        ),
        required_bins=("cargo",),
    ),
    "Move-over tests (Docker)": JobSpec(
        # Requires a host Docker daemon socket, which the bwrap sandbox intentionally masks
        # so checked-out code cannot escape via `docker run -v /:/host`. Treated as locally
        # unbisectable (retries canary once, then escalates to Meltdown on a second failure).
        command="",
        required_bins=(),
    ),
    "Conformance (socket)": JobSpec(
        command="npm ci --prefix packages/claude-code && npm ci --prefix packages/openclaw && cargo test --locked --all-features -p marmot-agent --test conformance_socket -- --ignored",
        required_bins=("cargo", "npm", "python3"),
    ),
    "Kani proofs": JobSpec(
        command="cargo kani -p marmot-agent --output-format terse",
        required_bins=("cargo-kani",),
    ),
    "Recordings": JobSpec(
        command=(
            "python3 -m unittest discover -s tools/prototype -p 'test_*.py' && "
            "python3 -m unittest discover -s tools/model_double -p 'test_*.py' && "
            "python3 tools/model_double/check_cassettes.py fixtures/cassettes --offline && "
            "python3 tools/prototype/translate.py --check "
            "fixtures/recordings/codex fixtures/recordings/claude "
            "fixtures/recordings/hermes fixtures/recordings/openclaw "
            "fixtures/recordings/acp/opencode fixtures/recordings/acp/goose fixtures/recordings/acp/cursor fixtures/recordings/acp/antigravity "
            "fixtures/recordings/pi && "
            "python3 tools/prototype/translate.py --expected fixtures/recordings/codex --check && "
            "python3 tools/prototype/translate.py --expected fixtures/recordings/claude --check && "
            "python3 tools/prototype/translate.py --expected fixtures/recordings/acp/opencode --check && "
            "python3 tools/prototype/translate.py --expected fixtures/recordings/acp/goose --check && "
            "python3 tools/prototype/translate.py --expected fixtures/recordings/acp/cursor --check && "
            "python3 tools/prototype/translate.py --expected fixtures/recordings/acp/antigravity --check && "
            "python3 tools/prototype/translate.py --expected fixtures/recordings/pi --check && "
            "python3 tools/prototype/translate.py --expected fixtures/recordings/openclaw --check && "
            "python3 tools/prototype/translate.py --expected fixtures/recordings/hermes --check"
        ),
        required_bins=("python3",),
    ),
    "TypeScript (claude-code)": JobSpec(
        command="cd packages/claude-code && npm ci && npm run check && TMPDIR=/tmp npm test",
        required_bins=("npm", "node"),
    ),
    "TypeScript (openclaw)": JobSpec(
        command="cd packages/openclaw && npm ci && npm run check && TMPDIR=/tmp npm test",
        required_bins=("npm", "node"),
    ),
    "Python": JobSpec(
        command=(
            "cd python && python3 -m unittest discover -s tests && cd .. && "
            "python3 tools/ci/check_socket_compat.py && "
            "python3 -m unittest discover -s tools/release -p 'test_*.py'"
        ),
        required_bins=("python3",),
    ),
    "ShellCheck": JobSpec(
        command=(
            "shellcheck -x install/*.sh tools/release/archive.sh tools/release/package.sh "
            "tools/release/package_connector.sh tools/tla/run.sh"
        ),
        required_bins=("shellcheck",),
    ),
    "Install scripts": JobSpec(
        command="TMPDIR=/tmp python3 -m unittest discover -v -s install -p 'test_*.py'",
        required_bins=("python3",),
    ),
    "TLA+ models (fair)": JobSpec(
        command="TLC_WORKERS=4 python3 tools/tla/check.py --model CoreLifecycle --only fair",
        required_bins=("java", "python3"),
    ),
    "TLA+ models (give-up)": JobSpec(
        command="TLC_WORKERS=4 python3 tools/tla/check.py --model CoreLifecycle --only give-up-closes-item",
        required_bins=("java", "python3"),
    ),
    "TLA+ models (the other cases)": JobSpec(
        command="TLC_WORKERS=4 python3 tools/tla/check.py --model CoreLifecycle --except fair give-up-closes-item",
        required_bins=("java", "python3"),
    ),
    "TLA+ models (SocketProtocol)": JobSpec(
        command="TLC_WORKERS=4 python3 tools/tla/check.py --model SocketProtocol",
        required_bins=("java", "python3"),
    ),
    "TLA+ models (DriverTransport)": JobSpec(
        command="TLC_WORKERS=4 python3 tools/tla/check.py --model DriverTransport",
        required_bins=("java", "python3"),
    ),
    "TLA+ models (InstallUpgrade and ActivityHoldBack)": JobSpec(
        command="TLC_WORKERS=4 python3 tools/tla/check.py --model InstallUpgrade ActivityHoldBack",
        required_bins=("java", "python3"),
    ),
    "Documents": JobSpec(
        command="lychee .",
        required_bins=("lychee",),
    ),
    "CI passed": JobSpec(
        command="python3 -m unittest discover -s tools/ci -p 'test_*.py'",
        required_bins=("python3",),
    ),
}


def _pr_check_state(rollup: list[dict] | None) -> str:
    """Summarize GitHub `statusCheckRollup` entries as `'failed'`, `'pending'`, or `'passed'`."""
    if not rollup:
        return "pending"
    saw_pending = False
    for item in rollup:
        if not isinstance(item, dict):
            continue
        conclusion = str(item.get("conclusion") or "").upper()
        status = str(item.get("status") or "").upper()
        state = str(item.get("state") or "").upper()
        if conclusion in {"FAILURE", "TIMED_OUT", "CANCELLED", "ACTION_REQUIRED", "STARTUP_FAILURE", "STALE"} or state in {"FAILURE", "ERROR"}:
            return "failed"
        if status in {"QUEUED", "IN_PROGRESS", "PENDING", "WAITING", "REQUESTED"} or state == "PENDING":
            saw_pending = True
    return "pending" if saw_pending else "passed"


def _normalize_pr_info(pr: dict) -> dict:
    return {
        "url": str(pr.get("url") or ""),
        "state": str(pr.get("state") or "OPEN").upper(),
        "auto_merge": pr.get("autoMergeRequest") is not None,
        # Note: GitHub computes `mergeable` lazily and may return UNKNOWN on the first read;
        # pending revert monitoring re-checks on subsequent ticks until merged or blocked.
        "mergeable": str(pr.get("mergeable") or "UNKNOWN").upper(),
        "checks": _pr_check_state(pr.get("statusCheckRollup")),
    }


def utc_now_iso() -> str:
    return dt.datetime.now(dt.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def normalize_job_name(name: str) -> str:
    return name[5:] if name.startswith("CI / ") else name


def validate_sha(sha: str) -> str:
    s = sha.strip().lower()
    if not HEX_SHA_RE.match(s):
        raise ValueError(f"invalid 40-hex commit SHA: {sha!r}")
    return s


def parse_flake_tracker_jobs(issue_body: str) -> set[str]:
    """Extract job names with recorded flakes from `Flaky job tracker` (D-143) via flake_report."""
    if not issue_body:
        return set()
    try:
        state = flake_report.read_state(issue_body)
    except flake_report.StateError:
        return set()
    flaky: set[str] = set()
    for entry in state.get("jobs", []):
        if isinstance(entry, dict) and isinstance(entry.get("count"), int) and entry["count"] > 0:
            job_name = entry.get("job")
            if isinstance(job_name, str) and job_name and job_name != flake_report.NOT_ON_DEFAULT_BRANCH:
                flaky.add(job_name)
                flaky.add(normalize_job_name(job_name))
    return flaky


def parse_flake_tracker_tests(issue_body: str) -> set[tuple[str, str]]:
    """The tests the `Flaky job tracker` names (D-171), each as `(job, test)`.

    Its workflow is left out, because canary runs the jobs of `ci.yml`. The job stays: the two
    TypeScript packages have tests of the same name, and nightly runs its tests on other inputs.
    """
    try:
        tests = flake_report.read_state(issue_body)["tests"]
    except flake_report.StateError:
        return set()
    return {(normalize_job_name(entry["job"]), entry["test"]) for entry in tests}


def is_infra_failure(conclusion: str, log_tail: str) -> Optional[str]:
    """Return the matched infra reason if log/conclusion looks like infrastructure failure.

    Real test/compiler failure markers take precedence so an earlier transient warning
    (e.g. cache restore error) cannot mask a real test failure.
    """
    text = log_tail or ""
    if any(p.search(text) for p in REAL_FAILURE_MARKERS):
        return None
    for pat in INFRA_PATTERNS:
        m = pat.search(text)
        if m:
            return f"matched infra signature: {m.group(0)}"
    if conclusion == "timed_out":
        return "job timed_out with no test/compiler failure marker"
    return None


def detect_sandbox_backend(which_fn: Callable[[str], Optional[str]] = shutil.which) -> Optional[str]:
    """Detect working `bwrap` (bubblewrap) with read-only root and PID/IPC namespace isolation."""
    if which_fn("bwrap"):
        probe = subprocess.run(
            [
                "bwrap",
                "--ro-bind",
                "/",
                "/",
                "--dev",
                "/dev",
                "--unshare-pid",
                "--proc",
                "/proc",
                "--unshare-ipc",
                "--die-with-parent",
                "--",
                "true",
            ],
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            timeout=10,
            check=False,
        )
        if probe.returncode == 0:
            return "bwrap"
    return None


@dataclass
class RunInfo:
    run_id: int
    head_sha: str
    conclusion: str
    html_url: str
    attempt: int = 1  # a run keeps its number when it is run again


@dataclass
class FailedJob:
    job_id: int
    name: str
    conclusion: str
    html_url: str
    log_tail: str = ""
    # The tests that failed in it, from its JUnit results; empty unless those name every one.
    failed_tests: list[str] = field(default_factory=list)


def is_known_flake(job: FailedJob, flaky_names: set[str], flaky_tests: set[tuple[str, str]]) -> bool:
    """Whether the tracker names every test that failed in the job or, when they have no names, the job."""
    name = normalize_job_name(job.name)
    if job.failed_tests:
        return all((name, test) in flaky_tests for test in job.failed_tests)
    return job.name in flaky_names or name in flaky_names


@dataclass
class JobClassification:
    job: FailedJob
    bucket: str
    reason: str
    spec: Optional[JobSpec] = None
    passes_tip: int = 0
    fails_tip: int = 0
    tip_tail: str = ""


@dataclass
class AgentResult:
    action: str
    bucket: Optional[str] = None
    dry_run: bool = True
    run_id: Optional[int] = None
    head_sha: Optional[str] = None
    canary_sha: Optional[str] = None
    failed_job: Optional[str] = None
    culprit_sha: Optional[str] = None
    revert_branch: Optional[str] = None
    revert_pr_url: Optional[str] = None
    tree_state: Optional[str] = None
    alert_message: Optional[str] = None
    details: dict = field(default_factory=dict)


class GitHubError(Exception):
    """A call to GitHub failed. Its text can go on the canary issue, which is public: it names the call and not why."""


class GitHubClient:
    """Thin wrapper over `gh` CLI so tests can inject a fake client."""

    def __init__(self, repo: str, run_fn: Callable = subprocess.run):
        self.repo = repo
        self._run = run_fn

    def _gh(self, args: list[str], check: bool = True) -> subprocess.CompletedProcess:
        """Run `gh`. A call fails when GitHub refuses it, when it takes too long, and when `gh` cannot be started. It
        then raises GitHubError or, without `check`, returns a result whose `returncode` is not 0."""
        try:
            proc = self._run(["gh", *args], text=True, capture_output=True, timeout=120)
        except (subprocess.TimeoutExpired, OSError) as exc:
            proc = subprocess.CompletedProcess(args, 1, "", str(exc))
        if proc.returncode != 0:
            call = f"`gh {' '.join(args[:4])}` failed"
            print(f"bisect_agent: warning: {call}: {proc.stderr.strip()}", file=sys.stderr)
            if check:
                raise GitHubError(call)
        return proc

    def iter_completed_canary_runs(
        self, per_page: int = 30, max_pages: int = 10, status: str = "completed"
    ) -> Iterator[RunInfo]:
        """Yield canary's own completed runs on master newest-first across pages: those of this
        repository that were started by the schedule or by hand. GitHub's `status` takes a conclusion too."""
        for page in range(1, max_pages + 1):
            out = self._gh(
                [
                    "api",
                    f"repos/{self.repo}/actions/workflows/{CANARY_WORKFLOW}/runs"
                    f"?branch=master&status={status}&per_page={per_page}&page={page}",
                ]
            ).stdout
            runs = json.loads(out).get("workflow_runs", [])
            if not runs:
                return
            for r in runs:
                if r.get("event") not in CANARY_EVENTS or not flake_report.is_trusted_run(r, self.repo):
                    continue
                conclusion = r.get("conclusion") or ""
                if conclusion in {"success", "failure", "timed_out"}:
                    attempt = int(r.get("run_attempt") or 1)
                    yield RunInfo(
                        run_id=int(r["id"]),
                        head_sha=validate_sha(r["head_sha"]),
                        conclusion=conclusion,
                        # The run's own page shows another attempt once it is run again.
                        html_url=f"{r.get('html_url') or ''}/attempts/{attempt}",
                        attempt=attempt,
                    )
            if len(runs) < per_page:
                return

    def latest_failed_canary_run(self) -> Optional[RunInfo]:
        """Query `status=failure` and `status=timed_out` directly so an unresolved failure is never
        hidden behind >300 retry-cap skip runs."""
        best: Optional[RunInfo] = None
        for status in ("failure", "timed_out"):
            for cand in self.iter_completed_canary_runs(status=status):
                if cand.conclusion in {"failure", "timed_out"}:
                    if best is None or cand.run_id > best.run_id:
                        best = cand
                    break
        return best

    def failed_jobs_for_run(self, run_id: int) -> list[FailedJob]:
        out = self._gh(["api", "--paginate", f"repos/{self.repo}/actions/runs/{run_id}/jobs?per_page=100"]).stdout
        jobs: list[dict] = []
        dec = json.JSONDecoder()
        idx = 0
        s = out.strip()
        while idx < len(s):
            obj, end = dec.raw_decode(s, idx)
            jobs.extend(obj.get("jobs", []))
            idx = end
            while idx < len(s) and s[idx].isspace():
                idx += 1

        junit = flake_report.GitHub(self.repo, run=self._run)
        # A job cancelled at its time limit is not among the failed ones and leaves no results, so
        # what the other jobs left does not name every failure of the run.
        cut_short = any(j.get("conclusion") == "cancelled" for j in jobs)
        artifacts = [] if cut_short else self._junit_artifacts(junit, run_id)
        inner_failed: list[FailedJob] = []
        gate_failed: list[FailedJob] = []
        for j in jobs:
            conclusion = j.get("conclusion") or ""
            name = j.get("name") or ""
            if conclusion not in {"failure", "timed_out"}:
                continue
            if name in PURE_WRAPPER_JOBS:
                continue
            fj = FailedJob(
                job_id=int(j["id"]),
                name=name,
                conclusion=conclusion,
                html_url=str(j.get("html_url") or ""),
                log_tail=self.job_log_tail(int(j["id"])),
                failed_tests=flake_report.failed_tests_for_job(junit, artifacts, run_id, j, all_or_none=True),
            )
            if name in GATE_JOBS:
                gate_failed.append(fj)
            else:
                inner_failed.append(fj)
        return inner_failed if inner_failed else gate_failed

    def _junit_artifacts(self, junit: flake_report.GitHub, run_id: int) -> list[dict]:
        """The artifacts of a run of this repository itself; none when GitHub does not list them."""
        try:
            run = json.loads(junit.call(f"repos/{self.repo}/actions/runs/{run_id}"))
            return junit.artifacts(run_id) if flake_report.is_trusted_run(run, self.repo) else []
        except (subprocess.SubprocessError, flake_report.ListingTooLong, OSError, ValueError) as exc:
            print(f"bisect_agent: warning: could not list the artifacts of run {run_id}: {exc}", file=sys.stderr)
            return []

    def job_log_tail(self, job_id: int, max_chars: int = 16000) -> str:
        args = ["api", f"repos/{self.repo}/actions/jobs/{job_id}/logs"]
        # From 2.97.0 on, `gh` prints a log with colour codes only with this flag, which older ones do not know.
        flag = "--allow-escape-sequences"
        if flag in self._gh(["api", "--help"], check=False).stdout:
            args.append(flag)
        proc = self._gh(args, check=False)
        if proc.returncode != 0:
            return ""
        text = COLOUR_CODES.sub("", proc.stdout or "")
        return text[-max_chars:] if len(text) > max_chars else text

    def flaky_tracker(self) -> tuple[set[str], set[tuple[str, str]]]:
        """The jobs, and the tests as `(job, test)`, that the open `Flaky job tracker` names.

        It is found as flake-report.yml finds it, by who opened it and its label. Anybody can open an
        issue under its title, and what the tracker names keeps `master` open (D-217).
        """
        proc = self._gh(
            [
                "api",
                f"repos/{self.repo}/issues?state=open&creator=github-actions%5Bbot%5D"
                f"&labels={FLAKE_ISSUE_LABEL}&per_page=100",
            ],
            check=False,
        )
        if proc.returncode != 0:
            return set(), set()
        trackers = [
            issue
            for issue in json.loads(proc.stdout or "[]")
            if "pull_request" not in issue
            and (issue.get("user") or {}).get("login") == WORKFLOW_ACCOUNT
            and any(label.get("name") == FLAKE_ISSUE_LABEL for label in issue.get("labels") or [])
        ]
        if not trackers:
            return set(), set()
        body = min(trackers, key=lambda issue: issue["number"]).get("body") or ""
        return parse_flake_tracker_jobs(body), parse_flake_tracker_tests(body)

    def open_revert_pr_for_sha(self, culprit_sha: str) -> Optional[dict]:
        """The open revert of `culprit_sha`, looked for only among this repository's own pull requests into `master`."""
        short = culprit_sha[:9]
        expected_branch = f"bisect/revert-{short}"
        proc = self._gh(
            [
                "pr",
                "list",
                "--repo",
                self.repo,
                "--state",
                "open",
                "--json",
                "url,state,headRefName,baseRefName,isCrossRepository,body,autoMergeRequest,mergeable,statusCheckRollup",
                "--limit",
                "100",
            ],
            check=False,
        )
        if proc.returncode != 0:
            return None
        for pr in json.loads(proc.stdout or "[]"):
            if pr.get("isCrossRepository") is not False or pr.get("baseRefName") != "master":
                continue
            ref = pr.get("headRefName") or ""
            body = pr.get("body") or ""
            if ref == expected_branch or (ref.startswith("bisect/revert-") and culprit_sha in body):
                return _normalize_pr_info(pr)
        return None

    def inspect_pr(self, pr_url: str) -> Optional[dict]:
        proc = self._gh(
            [
                "pr",
                "view",
                pr_url,
                "--repo",
                self.repo,
                "--json",
                "url,state,autoMergeRequest,mergeable,statusCheckRollup",
            ],
            check=False,
        )
        if proc.returncode != 0:
            return None
        try:
            return _normalize_pr_info(json.loads(proc.stdout))
        except json.JSONDecodeError:
            return None

    def enable_auto_merge(self, pr_url: str) -> bool:
        proc = self._gh(["pr", "merge", pr_url, "--repo", self.repo, "--auto", "--squash"], check=False)
        return proc.returncode == 0

    def list_open_prs(self, base: str = "master") -> list[dict]:
        """List open PRs targeting `base`, paginated across all pages."""
        out = self._gh(
            ["api", "--paginate", f"repos/{self.repo}/pulls?state=open&base={base}&per_page=100"]
        ).stdout
        prs: list[dict] = []
        dec = json.JSONDecoder()
        idx = 0
        s = out.strip()
        while idx < len(s):
            chunk, end = dec.raw_decode(s, idx)
            if isinstance(chunk, list):
                for pr in chunk:
                    if not isinstance(pr, dict):
                        continue
                    labels = [
                        str(lbl.get("name"))
                        for lbl in (pr.get("labels") or [])
                        if isinstance(lbl, dict) and lbl.get("name")
                    ]
                    prs.append(
                        {
                            "number": pr.get("number"),
                            "url": str(pr.get("html_url") or ""),
                            "labels": labels,
                            "auto_merge": pr.get("auto_merge") is not None,
                        }
                    )
            idx = end
            while idx < len(s) and s[idx].isspace():
                idx += 1
        return prs

    def disable_auto_merge(self, pr_url: str) -> bool:
        proc = self._gh(["pr", "merge", pr_url, "--repo", self.repo, "--disable-auto"], check=False)
        return proc.returncode == 0

    def rerun_failed_jobs(self, run_id: int) -> None:
        self._gh(["api", "--method", "POST", f"repos/{self.repo}/actions/runs/{run_id}/rerun-failed-jobs"])

    def dispatch_canary(self, force: bool = True) -> None:
        args = ["workflow", "run", CANARY_WORKFLOW, "--repo", self.repo, "--ref", "master"]
        if force:
            args += ["-f", "force=true"]
        self._gh(args)

    def _canary_issue(self, author: str) -> Optional[int]:
        """The open canary issue that this account opened, if there is one."""
        issues = self._gh(["api", f"repos/{self.repo}/issues?state=open&creator={quote(author)}&per_page=100"]).stdout
        return min((i["number"] for i in json.loads(issues) if i["title"] == CANARY_ISSUE_TITLE), default=None)

    def comment_canary_issue(self, body: str) -> None:
        """Comment on the canary issue, or open one. It is the one that canary.yml or this agent opened, whatever
        else has its title."""
        number = self._canary_issue(WORKFLOW_ACCOUNT)
        if number is None:
            number = self._canary_issue(json.loads(self._gh(["api", "user"]).stdout)["login"])
        if number is not None:
            self._gh(["issue", "comment", str(number), "--repo", self.repo, "--body", body])
        else:
            self._gh(["issue", "create", "--repo", self.repo, "--title", CANARY_ISSUE_TITLE, "--body", body])

    def open_revert_pr(self, branch: str, title: str, body: str) -> tuple[str, bool]:
        args = [
            "pr",
            "create",
            "--repo",
            self.repo,
            "--base",
            "master",
            "--head",
            branch,
            "--title",
            title,
            "--body",
            body,
            "--label",
            "revert",
            "--label",
            "impact:patch",
        ]
        proc = self._gh(args, check=False)
        if proc.returncode != 0:
            proc = self._gh(args[:-2], check=False)
        if proc.returncode != 0:
            proc = self._gh(args[:-4], check=True)
        pr_url = proc.stdout.strip().splitlines()[-1].strip()
        return pr_url, self.enable_auto_merge(pr_url)


def send_marmot_alert(message: str, dry_run: bool, alert_cmd: Optional[str] = None) -> dict:
    """Deliver a Meltdown alert via White Noise / Marmot CLI (`MARMOT_ALERT_CMD` on stdin)."""
    cmd = alert_cmd if alert_cmd is not None else os.environ.get("MARMOT_ALERT_CMD", "").strip()
    record = {"sent": False, "dry_run": dry_run, "channel": "command" if cmd else "none", "message": message}
    if cmd and not dry_run:
        try:
            proc = subprocess.run(
                shlex.split(cmd),
                input=message,
                text=True,
                capture_output=True,
                timeout=60,
                check=False,
            )
        except (subprocess.TimeoutExpired, OSError) as exc:
            record["error"] = type(exc).__name__  # not its text, which holds the command (D-071)
            return record
        record["sent"] = proc.returncode == 0
        record["returncode"] = proc.returncode
    return record


class BisectAgent:
    def __init__(
        self,
        repo_dir: Path,
        worktrees_dir: Path,
        state_dir: Path,
        gh: GitHubClient,
        dry_run: bool = True,
        repro_attempts: int = 2,
        step_timeout_sec: int = 1200,
        sign_commits: bool = True,
        require_sandbox: bool = True,
        extra_masked_dirs: tuple[Path, ...] = (),
        job_specs: Optional[dict[str, JobSpec]] = None,
        which_fn: Callable[[str], Optional[str]] = shutil.which,
        alert_fn: Callable[[str, bool], dict] = send_marmot_alert,
    ):
        self.repo_dir = Path(repo_dir).resolve()
        self.worktrees_dir = Path(worktrees_dir).resolve()
        self.state_dir = Path(state_dir).resolve()
        self.gh = gh
        self.dry_run = dry_run
        self.repro_attempts = max(1, repro_attempts)
        self.step_timeout_sec = step_timeout_sec
        self.sign_commits = sign_commits
        self.require_sandbox = require_sandbox
        self.extra_masked_dirs = tuple(Path(p).resolve() for p in extra_masked_dirs)
        self.job_specs = job_specs if job_specs is not None else JOB_SPECS
        self._which = which_fn
        self._alert = alert_fn
        self._sandbox_backend = detect_sandbox_backend(which_fn)
        self.local_runs: list[str] = []  # what became of each local run, for the canary issue

        # Validate directory separation before creating directories so rejected layouts leave nothing behind.
        self._validate_directory_separation()
        self.worktrees_dir.mkdir(parents=True, exist_ok=True)
        self.state_dir.mkdir(parents=True, exist_ok=True)
        # Keep dry-run local state separate from live state so dry-run ticks never pollute live.
        self.state_file = self.state_dir / ("bisect-state.dry-run.json" if dry_run else "bisect-state.json")

    def _sccache_dir(self) -> Optional[Path]:
        raw = os.environ.get("SCCACHE_DIR", "").strip()
        return Path(raw).resolve() if raw else None

    def _validate_directory_separation(self) -> None:
        """Reject overlapping writable/sensitive directory layouts so sandbox masks are never bypassed."""
        cargo_dir, rustup_dir = self._sandbox_cache_dirs(create=False)
        writable: list[Path] = [self.worktrees_dir, cargo_dir, rustup_dir]
        sccache_dir = self._sccache_dir()
        if sccache_dir is not None:
            writable.append(sccache_dir)
        sensitive = [self.repo_dir, self.state_dir, *self.extra_masked_dirs]
        real_home = os.environ.get("HOME")
        if real_home:
            hp = Path(real_home).resolve()
            sensitive += [hp / ".ssh", hp / ".config", hp / ".gnupg", hp / ".cargo"]
        for w in writable:
            for s in sensitive:
                if w == s or s in w.parents or w in s.parents:
                    raise ValueError(
                        f"writable bisect directory {w} overlaps sensitive masked path {s}; "
                        "place --worktrees-dir and cache directories outside repo/state/credential paths"
                    )

    @staticmethod
    def _clean_git_env() -> dict[str, str]:
        """Remove repository-location Git env vars so inherited hooks/wrappers cannot redirect git."""
        strip = {
            "GIT_DIR",
            "GIT_WORK_TREE",
            "GIT_INDEX_FILE",
            "GIT_COMMON_DIR",
            "GIT_OBJECT_DIRECTORY",
            "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        }
        return {k: v for k, v in os.environ.items() if k not in strip}

    def _git(self, args: list[str], cwd: Optional[Path] = None, check: bool = True) -> subprocess.CompletedProcess:
        return subprocess.run(
            ["git", *args],
            cwd=str(cwd or self.repo_dir),
            env=self._clean_git_env(),
            text=True,
            capture_output=True,
            timeout=120,
            check=check,
        )

    def _load_state(self) -> dict:
        if self.state_file.is_file():
            try:
                return json.loads(self.state_file.read_text(encoding="utf-8"))
            except json.JSONDecodeError:
                pass
        return {"last_handled_run_id": None, "last_failed_sha": None, "consecutive_failures": 0}

    def _record_handled(
        self,
        state: dict,
        run_info: RunInfo,
        consecutive_failures: int,
        last_failed_sha: Optional[str],
        pending_revert_pr: Optional[dict] = None,
    ) -> None:
        state["last_handled_run_id"] = run_info.run_id
        state["last_handled_attempt"] = run_info.attempt
        state["consecutive_failures"] = consecutive_failures
        state["last_failed_sha"] = last_failed_sha
        state["pending_revert_pr"] = pending_revert_pr
        self._save_state(state)

    def _save_state(self, state: dict) -> None:
        # Local state is persisted in both dry-run and live modes (zero remote mutations in dry-run)
        # so timer ticks do not repeat expensive bisects and dry-run can verify 2nd-failure escalation.
        tmp = self.state_file.with_suffix(".tmp")
        tmp.write_text(json.dumps(state, indent=2, sort_keys=True) + "\n", encoding="utf-8")
        tmp.replace(self.state_file)

    def _remove_worktree(self, path: Path) -> None:
        self._git(["worktree", "remove", "--force", str(path)], check=False)
        shutil.rmtree(path, ignore_errors=True)

    def _is_ancestor(self, older: str, newer: str) -> bool:
        return self._git(["merge-base", "--is-ancestor", older, newer], check=False).returncode == 0

    def _fetch_refs(self) -> tuple[str, str, str]:
        self._git(["fetch", "--prune", "origin", "master", "canary"])
        self._git(["fetch", "--prune", "origin", "tree-state"], check=False)
        master_sha = validate_sha(self._git(["rev-parse", "origin/master"]).stdout)
        canary_sha = validate_sha(self._git(["rev-parse", "origin/canary"]).stdout)
        return master_sha, canary_sha, self._read_tree_state()

    def _read_tree_state(self) -> str:
        proc = self._git(["show", "origin/tree-state:state.json"], check=False)
        if proc.returncode != 0:
            return "unknown"
        try:
            return str(json.loads(proc.stdout).get("state") or "unknown")
        except json.JSONDecodeError:
            return "unknown"

    def update_tree_state(self, new_state: str, reason: str, run_url: Optional[str]) -> str:
        """Update remote `tree-state` branch. Returns `'updated'`, `'already_set'`, or `'failed'`."""
        cur_state = self._read_tree_state()
        if cur_state == new_state:
            return "already_set"
        payload = {
            "schema_version": 1,
            "state": new_state,
            "updated_at": utc_now_iso(),
            "reason": reason,
            "run_url": run_url,
        }
        if self.dry_run:
            return "updated"
        ts_wt = self.worktrees_dir / "tree-state"
        self._remove_worktree(ts_wt)
        try:
            fetch = self._git(["fetch", "origin", "tree-state"], check=False)
            if fetch.returncode != 0:
                return "failed"
            if self._read_tree_state() == new_state:
                return "already_set"
            add_wt = self._git(["worktree", "add", str(ts_wt), "-B", "tree-state", "origin/tree-state"], check=False)
            if add_wt.returncode != 0:
                return "failed"
            (ts_wt / "state.json").write_text(json.dumps(payload, indent=2) + "\n", encoding="utf-8")
            self._git(["add", "state.json"], cwd=ts_wt)
            commit_cmd = ["commit"] + (["-S"] if self.sign_commits else [])
            commit_cmd += ["-m", f"Set tree-state to {new_state}: {reason}"]
            if self._git(commit_cmd, cwd=ts_wt, check=False).returncode != 0:
                return "failed"
            if self._git(["push", "origin", "tree-state"], cwd=ts_wt, check=False).returncode != 0:
                return "failed"
            return "updated"
        finally:
            self._remove_worktree(ts_wt)

    def _masked_paths(self) -> tuple[list[Path], list[Path]]:
        """Directories (masked via tmpfs) and files (masked via /dev/null) hidden from check code."""
        dirs: list[Path] = [self.repo_dir, self.state_dir, *self.extra_masked_dirs]
        files: list[Path] = [
            Path("/run/docker.sock"),
            Path("/var/run/docker.sock"),
        ]
        real_home = os.environ.get("HOME")
        if real_home:
            hp = Path(real_home).resolve()
            for sub in (".ssh", ".config", ".gnupg", ".cargo"):
                dirs.append(hp / sub)
            for fname in (".gitconfig", ".git-credentials", ".netrc"):
                files.append(hp / fname)
        run_user = Path(f"/run/user/{os.getuid()}")
        dirs.append(run_user)
        dirs.append(Path("/run/podman"))
        existing_dirs = [d for d in dict.fromkeys(dirs) if d.is_dir()]
        existing_files = [f for f in dict.fromkeys(files) if f.exists()]
        return existing_dirs, existing_files

    def _sandbox_cache_dirs(self, create: bool = True) -> tuple[Path, Path]:
        """Dedicated credential-free writable CARGO_HOME and RUSTUP_HOME directories."""
        cargo_dir = (self.worktrees_dir / "cache/cargo").resolve()
        rustup_dir = (self.worktrees_dir / "cache/rustup").resolve()
        env_cargo = os.environ.get("BISECT_CARGO_HOME", "").strip()
        env_rustup = os.environ.get("BISECT_RUSTUP_HOME", "").strip()
        if env_cargo:
            cargo_dir = Path(env_cargo).resolve()
        if env_rustup:
            rustup_dir = Path(env_rustup).resolve()
        if create:
            cargo_dir.mkdir(parents=True, exist_ok=True)
            rustup_dir.mkdir(parents=True, exist_ok=True)
        return cargo_dir, rustup_dir

    def _check_env(self) -> dict[str, str]:
        """Build a minimal allowlisted environment without bot tokens, SSH agent, or alert hooks."""
        env: dict[str, str] = {}
        for key in ALLOWED_CHECK_ENV_KEYS:
            val = os.environ.get(key)
            if val is not None:
                env[key] = val
        cargo_dir, rustup_dir = self._sandbox_cache_dirs()
        cargo_bin = cargo_dir / "bin"
        if cargo_bin.is_dir():
            cur_path = env.get("PATH", "")
            parts = cur_path.split(os.pathsep) if cur_path else []
            if str(cargo_bin) not in parts:
                env["PATH"] = os.pathsep.join([str(cargo_bin), *parts])
        env["CARGO_HOME"] = str(cargo_dir)
        env["RUSTUP_HOME"] = str(rustup_dir)
        sandbox_home = (self.worktrees_dir / ".check-home").resolve()
        env["HOME"] = str(sandbox_home)
        env["XDG_CONFIG_HOME"] = str(sandbox_home / ".config")
        env["TMPDIR"] = "/tmp"
        env["CARGO_TERM_COLOR"] = "never"
        env["CARGO_INCREMENTAL"] = "0"
        # Each check starts an sccache server of its own, behind a socket in the sandbox's private /tmp. On sccache's
        # standard port it would use the server of MDK's canary while that builds on this host. That one runs as
        # another user, who cannot write here, so every build failed. MDK's builds failed on ours the same way (#523).
        env["SCCACHE_SERVER_UDS"] = "/tmp/sccache.sock"
        return env

    def _export_tree(self, source_repo: Path, ref: str, dest: Path) -> None:
        """Export a commit via `git archive` so checked-out code has no `.git` pointer to repo_dir."""
        shutil.rmtree(dest, ignore_errors=True)
        dest.mkdir(parents=True, exist_ok=True)
        archive = subprocess.Popen(
            ["git", "archive", "--format=tar", ref],
            cwd=str(source_repo),
            env=self._clean_git_env(),
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
        )
        assert archive.stdout is not None
        extract = subprocess.run(
            ["tar", "-xf", "-", "-C", str(dest)],
            stdin=archive.stdout,
            capture_output=True,
            timeout=120,
            check=False,
        )
        archive.stdout.close()
        _, arch_err = archive.communicate(timeout=120)
        if archive.returncode != 0 or extract.returncode != 0:
            raise RuntimeError(f"git archive export failed: {arch_err.decode(errors='replace')} {extract.stderr.decode(errors='replace')}")

    def _build_sandbox_argv(self, export_dir: Path, command: str) -> list[str]:
        backend = self._sandbox_backend
        if backend != "bwrap":
            if self.require_sandbox:
                raise RuntimeError(
                    "bwrap (bubblewrap) with read-only root and PID/IPC namespace isolation is unavailable; "
                    "refusing to run repository code without OS filesystem isolation"
                )
            return ["bash", "-euo", "pipefail", "-c", command]

        self._validate_directory_separation()
        mask_dirs, mask_files = self._masked_paths()
        sandbox_home = (self.worktrees_dir / ".check-home").resolve()
        cargo_dir, rustup_dir = self._sandbox_cache_dirs()
        writable_dirs: list[Path] = [export_dir.resolve(), sandbox_home, cargo_dir, rustup_dir]
        sccache_dir = self._sccache_dir()
        if sccache_dir is not None and sccache_dir.is_dir():
            writable_dirs.append(sccache_dir)

        # Read-only host root + private /tmp, PID, and IPC namespaces + tmpfs/dev-null masks over
        # credentials, container daemon sockets, and control-plane directories + explicit writable
        # build/cache binds (credential-free CARGO_HOME, RUSTUP_HOME, per-check HOME, and sccache).
        argv = [
            "bwrap",
            "--ro-bind",
            "/",
            "/",
            "--dev",
            "/dev",
            "--tmpfs",
            "/tmp",
            "--unshare-pid",
            "--proc",
            "/proc",
            "--unshare-ipc",
            "--die-with-parent",
        ]
        # Never silently skip any mask: directory separation was enforced at __init__.
        for d in mask_dirs:
            argv += ["--tmpfs", str(d)]
        # Preserve read-only toolchain shims if cargo/rustup live under $HOME/.cargo/bin.
        real_home = os.environ.get("HOME")
        if real_home:
            host_cargo_bin = (Path(real_home).resolve() / ".cargo/bin")
            if host_cargo_bin.is_dir():
                argv += ["--ro-bind", str(host_cargo_bin), str(host_cargo_bin)]
        for f in mask_files:
            argv += ["--ro-bind", "/dev/null", str(f)]
        for w in dict.fromkeys(writable_dirs):
            argv += ["--bind", str(w), str(w)]
        # Keep toolchain shims in CARGO_HOME/bin read-only so checked-out code cannot overwrite them,
        # and mask crates.io credentials/config overrides inside cargo_dir.
        cargo_bin = cargo_dir / "bin"
        if cargo_bin.is_dir():
            argv += ["--ro-bind", str(cargo_bin), str(cargo_bin)]
        for masked_name in ("credentials.toml", "credentials", "config.toml", "config"):
            masked_file = cargo_dir / masked_name
            if masked_file.exists():
                argv += ["--ro-bind", "/dev/null", str(masked_file)]
        argv += ["--chdir", str(export_dir), "--", "bash", "-euo", "pipefail", "-c", command]
        return argv

    def _can_run_locally(self, spec: JobSpec) -> tuple[bool, list[str]]:
        if not spec.command:
            return (False, list(spec.required_bins))
        missing = [b for b in spec.required_bins if self._which(b) is None]
        return (len(missing) == 0, missing)

    def _run_check_in_export(self, source_repo: Path, ref: str, command: str) -> tuple[bool, str]:
        export_dir = self.worktrees_dir / "sandbox-export"
        sandbox_home = (self.worktrees_dir / ".check-home").resolve()
        # A step that fails ends the run with a code of its own, by which the report can name it.
        steps = dict(enumerate(command.split(" && "), 200))
        script = "\n".join(f"{step} || exit {code}" for code, step in steps.items())
        job = next((name for name, spec in self.job_specs.items() if spec.command == command), "A check")
        run = f"{job} on `{ref[:9]}`"
        began = time.monotonic()
        try:
            # Recreate .check-home fresh every run so no checked-out commit leaks state to the next.
            shutil.rmtree(sandbox_home, ignore_errors=True)
            sandbox_home.mkdir(parents=True, exist_ok=True)
            self._export_tree(source_repo, ref, export_dir)
            argv = self._build_sandbox_argv(export_dir, script)
            proc = subprocess.run(
                argv,
                cwd=str(export_dir),
                env=self._check_env(),
                text=True,
                capture_output=True,
                timeout=self.step_timeout_sec,
                check=False,
            )
            tail = ((proc.stdout or "") + "\n" + (proc.stderr or ""))[-4000:]
            took = f"{time.monotonic() - began:.0f} s"
            if proc.returncode == 0:
                self.local_runs.append(f"{run} passed in {took}")
                return (True, tail)
            step = steps.get(proc.returncode)
            self.local_runs.append(f"{run} failed after {took}" + (f" at `{step}`" if step else ""))
            # The output stays in the log of this host: the canary issue is public.
            print(f"bisect_agent: local run: {self.local_runs[-1]}. It ended with:\n{tail}", file=sys.stderr)
            return (False, tail)
        except subprocess.TimeoutExpired as exc:
            self.local_runs.append(f"{run} was stopped after {self.step_timeout_sec} s")
            return (False, f"command timed out after {self.step_timeout_sec}s: {exc}")
        finally:
            shutil.rmtree(export_dir, ignore_errors=True)
            shutil.rmtree(sandbox_home, ignore_errors=True)

    def _reproduce_on_sha(
        self, sha: str, command: str, attempts: int, stop_on_pass: bool = False
    ) -> tuple[int, int, int, str]:
        """Run command up to `attempts` times on clean sandboxed exports of `sha`.
        Returns `(passes, fails, timeouts, last_tail)` where supervisor timeouts are tracked
        separately from deterministic check failures."""
        passes = 0
        fails = 0
        timeouts = 0
        last_tail = ""
        for _ in range(attempts):
            ok, tail = self._run_check_in_export(self.repo_dir, sha, command)
            last_tail = tail
            if ok:
                passes += 1
                if stop_on_pass:
                    break
            elif "command timed out" in tail:
                timeouts += 1
            else:
                fails += 1
        return passes, fails, timeouts, last_tail

    def _classify_job(
        self, job: FailedJob, run_info: RunInfo, canary_sha: str, is_known_flake: bool, only_known_flakes: bool
    ) -> JobClassification:
        # When the names say that only known flaky tests failed in the run, the log is not searched for
        # signs of an outage, so that a real break in such a test still shows in the local run (D-217).
        infra_reason = None if only_known_flakes else is_infra_failure(job.conclusion, job.log_tail)
        if infra_reason is not None:
            return JobClassification(job=job, bucket="infra", reason=infra_reason)

        spec = self.job_specs.get(normalize_job_name(job.name))
        can_run, missing_bins = self._can_run_locally(spec) if spec else (False, [])

        if not spec or not can_run:
            if is_known_flake:
                return JobClassification(job=job, bucket="known_flake", reason="listed in Flaky job tracker (not locally runnable)")
            reason = (
                f"no local repro command for job {job.name}"
                if not spec
                else f"missing local tools {missing_bins} to bisect {job.name}"
            )
            return JobClassification(job=job, bucket="unmapped", reason=reason)

        if self.require_sandbox and self._sandbox_backend != "bwrap":
            return JobClassification(
                job=job,
                bucket="baseline_broken",
                reason="required bwrap sandbox is unavailable on bisect host; refusing unsandboxed execution",
                spec=spec,
            )

        # Require full `repro_attempts` failures before promoting even a tracked flake to
        # deterministic, while stopping early on the first pass so flaky jobs finish in 1 try.
        attempts = self.repro_attempts
        passes_tip, fails_tip, timeouts_tip, tip_tail = self._reproduce_on_sha(
            run_info.head_sha, spec.command, attempts, stop_on_pass=is_known_flake
        )
        if fails_tip == attempts:
            passes_base, *_ = self._reproduce_on_sha(canary_sha, spec.command, 1)
            if passes_base == 0:
                return JobClassification(
                    job=job,
                    bucket="baseline_broken",
                    reason=f"baseline canary {canary_sha[:9]} also fails `{job.name}` locally",
                    spec=spec,
                    passes_tip=passes_tip,
                    fails_tip=fails_tip,
                    tip_tail=tip_tail,
                )
            # A job that fails at random does the same, so the new commit is to blame only if it fails once more.
            attempts += 1
            passes_tip, fails_again, timeouts_tip, tip_tail = self._reproduce_on_sha(run_info.head_sha, spec.command, 1)
            fails_tip += fails_again

        if passes_tip > 0:
            if is_known_flake:
                return JobClassification(
                    job=job,
                    bucket="known_flake",
                    reason="listed in Flaky job tracker and did not reproduce deterministically",
                    spec=spec,
                    passes_tip=passes_tip,
                    fails_tip=fails_tip,
                    tip_tail=tip_tail,
                )
            return JobClassification(
                job=job,
                bucket="suspected_race",
                reason=f"passed {passes_tip}/{attempts} locally on {run_info.head_sha[:9]}",
                spec=spec,
                passes_tip=passes_tip,
                fails_tip=fails_tip,
                tip_tail=tip_tail,
            )

        if timeouts_tip > 0 or fails_tip < attempts:
            return JobClassification(
                job=job,
                bucket="known_flake" if is_known_flake else "infra",
                reason=f"local reproduction timed out ({timeouts_tip}/{attempts}) on {run_info.head_sha[:9]}",
                spec=spec,
                passes_tip=passes_tip,
                fails_tip=fails_tip,
                tip_tail=tip_tail,
            )

        return JobClassification(
            job=job,
            bucket="deterministic_regression",
            reason=f"failed {fails_tip}/{attempts} on {run_info.head_sha[:9]} and passed on canary {canary_sha[:9]}",
            spec=spec,
            passes_tip=passes_tip,
            fails_tip=fails_tip,
            tip_tail=tip_tail,
        )

    def _bisect_culprit(self, good_sha: str, bad_sha: str, command: str, max_steps: int = 24) -> Optional[str]:
        """Bisect `good_sha..bad_sha` using `git rev-list --bisect-all` plumbing, testing each
        candidate SHA in a clean sandboxed export (no worktree checkout or porcelain text parsing)."""
        cur_bad = validate_sha(bad_sha)
        goods: list[str] = [validate_sha(good_sha)]
        skipped: set[str] = set()
        for _ in range(max_steps + 1):
            proc = self._git(["rev-list", "--bisect-all", cur_bad, "--not", *goods], check=False)
            if proc.returncode != 0:
                return None
            candidates = [line.split()[0] for line in proc.stdout.splitlines() if line.strip()]
            if not candidates:
                return None
            if len(candidates) == 1:
                return validate_sha(candidates[0]) if candidates[0] == cur_bad else None
            next_sha = next((c for c in candidates if c != cur_bad and c not in skipped), None)
            if next_sha is None:
                # Only skipped commits plus `cur_bad` remain; cannot isolate a single culprit.
                return None
            ok, tail = self._run_check_in_export(self.repo_dir, next_sha, command)
            if not ok and "command timed out" in tail:
                skipped.add(next_sha)
            elif ok:
                goods.append(validate_sha(next_sha))
            else:
                cur_bad = validate_sha(next_sha)
        return None

    def _attempt_clean_revert(
        self,
        master_sha: str,
        culprit_sha: str,
        job_name: str,
        command: str,
        run_info: RunInfo,
    ) -> tuple[bool, str, Optional[str], Optional[str]]:
        """Try `git revert` of `culprit_sha` onto `master_sha` and prove `command` passes."""
        short = culprit_sha[:9]
        branch = f"bisect/revert-{short}"
        subject = self._git(["log", "-1", "--format=%s", culprit_sha]).stdout.strip()
        wt = self.worktrees_dir / "revert"
        self._remove_worktree(wt)
        try:
            self._git(["worktree", "add", "-B", branch, str(wt), master_sha])
            rev = self._git(["revert", "--no-edit", culprit_sha], cwd=wt, check=False)
            if rev.returncode != 0:
                self._git(["revert", "--abort"], cwd=wt, check=False)
                return False, "revert_conflict", branch, None

            ok, _ = self._run_check_in_export(wt, "HEAD", command)
            if not ok:
                return False, "revert_still_fails", branch, None

            commit_msg = (
                f'Revert "{subject}"\n\n'
                f"This reverts commit {culprit_sha}.\n\n"
                f"Automated revert by the marmot-agents bisect agent after canary.yml failed\n"
                f"in `{job_name}` ({run_info.html_url}). Bisected `canary..master` and verified\n"
                f"the exact failed check fails on {short}, passes on canary, and passes on\n"
                f"the reverted tree.\n\n"
                f"Local-Checks: {command}\n"
                f"Local-Review: exempt (automated bisect revert)\n"
                f"Release-Impact: patch\n"
            )
            amend_cmd = ["commit", "--amend"] + (["-S"] if self.sign_commits else []) + ["-m", commit_msg]
            self._git(amend_cmd, cwd=wt)

            pr_title = f'Revert "{subject}" (canary bisect)'
            pr_body = (
                f"## Automated Revert (Bisect Agent)\n\n"
                f"- **Failing canary run:** {run_info.html_url}\n"
                f"- **Failing job:** `{job_name}`\n"
                f"- **Bisected culprit commit:** `{culprit_sha}` (`{subject}`)\n"
                f"- **Verification command:** `{command}`\n"
                f"- **Result on reverted tree:** PASS\n\n"
                f"This PR was opened automatically by the revert-only bisect agent (#222).\n"
            )
            if self.dry_run:
                return True, "dry_run_clean_revert_verified", branch, None

            try:
                # Fetch existing remote revert branch (if any) so --force-with-lease knows its ref.
                self._git(["fetch", "origin", branch], cwd=wt, check=False)
                self._git(["push", "--force-with-lease", "-u", "origin", branch], cwd=wt)
                pr_url, auto_merge_ok = self.gh.open_revert_pr(branch, pr_title, pr_body)
            except subprocess.SubprocessError as exc:
                # Why stays in the log of this host: the canary issue is public.
                print(f"bisect_agent: warning: could not push {branch}: {exc} {exc.stderr or ''}", file=sys.stderr)
                return False, "revert_push_failed", branch, None
            except GitHubError:
                return False, "revert_pr_create_failed", branch, None
            if not auto_merge_ok:
                return False, f"revert_auto_merge_failed ({pr_url})", branch, pr_url
            return True, "revert_pr_opened", branch, pr_url
        finally:
            self._remove_worktree(wt)

    def _disarm_non_recovery_prs(self) -> dict:
        """Best-effort disarm of auto-merge on open non-recovery PRs targeting master.

        Never raises so Meltdown activation, alerting, and issue reporting always complete.
        In dry-run mode, runs only the read-only listing and records candidates without mutating.
        """
        summary: dict = {"disarmed": [], "would_disarm": [], "failed": [], "skipped_recovery": []}
        try:
            open_prs = self.gh.list_open_prs(base="master")
        except Exception as exc:
            print(f"bisect_agent: warning: could not list open PRs during Meltdown: {exc}", file=sys.stderr)
            summary["list_error"] = str(exc)
            return summary

        for pr in open_prs:
            if not pr.get("auto_merge"):
                continue
            url = str(pr.get("url") or "")
            if not url:
                continue
            labels = set(pr.get("labels") or ())
            if labels & RECOVERY_LABELS:
                summary["skipped_recovery"].append(url)
                continue
            if self.dry_run:
                summary["would_disarm"].append(url)
                continue
            try:
                ok = self.gh.disable_auto_merge(url)
            except Exception as exc:
                print(f"bisect_agent: warning: failed to disarm auto-merge on {url}: {exc}", file=sys.stderr)
                summary["failed"].append(url)
                continue
            if ok:
                summary["disarmed"].append(url)
            else:
                print(f"bisect_agent: warning: could not disarm auto-merge on {url}", file=sys.stderr)
                summary["failed"].append(url)
        return summary

    def _local_runs_line(self) -> str:
        """How long each local run of a check took and which step failed, for a comment on the canary issue."""
        return f"- **Local runs:** {'; '.join(self.local_runs)}\n" if self.local_runs else ""

    def _enter_meltdown(
        self,
        note_handled: Callable[[], None],
        reason: str,
        bucket: str,
        run_info: RunInfo,
        canary_sha: str,
        failed_job: Optional[str] = None,
        culprit_sha: Optional[str] = None,
        extra: Optional[dict] = None,
    ) -> AgentResult:
        """Freeze `master`, disarm auto-merge, alert, and comment on the canary issue.

        `note_handled` is called once `master` is frozen and before the rest, so that no later tick does it all again
        when some of the rest fails. When the freeze itself fails it is not called, and the next tick tries again.
        """
        ts_status = self.update_tree_state("red", reason, run_info.html_url)
        if ts_status == "failed":
            details = {"reason": reason, "tree_state_error": "failed to update origin/tree-state"}
            if extra:
                details.update(extra)
            return AgentResult(
                action="meltdown_failed",
                bucket=bucket,
                dry_run=self.dry_run,
                run_id=run_info.run_id,
                head_sha=run_info.head_sha,
                canary_sha=canary_sha,
                failed_job=failed_job,
                culprit_sha=culprit_sha,
                tree_state=self._read_tree_state(),
                details=details,
            )

        note_handled()
        disarm = self._disarm_non_recovery_prs()
        disarm_alert_lines = ""
        if disarm["disarmed"]:
            disarm_alert_lines += f"Disarmed auto-merge ({len(disarm['disarmed'])}): {', '.join(disarm['disarmed'])}\n"
        if disarm["would_disarm"]:
            disarm_alert_lines += f"Would disarm auto-merge ({len(disarm['would_disarm'])}): {', '.join(disarm['would_disarm'])}\n"
        if disarm["failed"]:
            disarm_alert_lines += f"Failed to disarm auto-merge ({len(disarm['failed'])}): {', '.join(disarm['failed'])}\n"
        if disarm.get("list_error"):
            disarm_alert_lines += f"Auto-merge disarm warning: {disarm['list_error']}\n"

        alert_text = (
            f"[MELTDOWN] {self.gh.repo} tree-state set to RED\n"
            f"Reason: {reason}\n"
            f"Bucket: {bucket}\n"
            f"Canary run: {run_info.html_url}\n"
            f"Range: {canary_sha[:9]}..{run_info.head_sha[:9]}\n"
            f"Job: {failed_job or 'unknown'}\n"
            + (f"Culprit: {culprit_sha}\n" if culprit_sha else "")
            + disarm_alert_lines
            + "Recovery: land a PR labeled `tree-fix` or `revert` and verify canary."
        )
        alert_record = self._alert(alert_text, self.dry_run)
        if not self.dry_run and alert_record.get("channel") != "none" and not alert_record.get("sent"):
            print(f"bisect_agent: warning: Meltdown alert command failed: {alert_record}", file=sys.stderr)
        if not self.dry_run:
            disarm_comment_lines = ""
            if disarm["disarmed"]:
                disarm_comment_lines += f"- **Disarmed auto-merge:** {', '.join(disarm['disarmed'])}\n"
            if disarm["failed"]:
                disarm_comment_lines += f"- **Failed to disarm auto-merge:** {', '.join(disarm['failed'])}\n"
            if disarm.get("list_error"):
                disarm_comment_lines += f"- **Auto-merge disarm warning:** {disarm['list_error']}\n"
            comment = (
                f"### Meltdown Mode Activated (`tree-state` = `red`)\n\n"
                f"- **Reason:** {reason}\n"
                f"- **Bucket:** `{bucket}`\n"
                f"- **Canary run:** {run_info.html_url}\n"
                f"- **Range:** `{canary_sha[:9]}..{run_info.head_sha[:9]}`\n"
                f"- **Job:** `{failed_job or 'unknown'}`\n"
                + self._local_runs_line()
                + (f"- **Culprit:** `{culprit_sha}`\n" if culprit_sha else "")
                + disarm_comment_lines
                + "\n`tree-state` is now `red` (enforced on team PRs once the Phase 3 gate is active). "
                "Label recovery PRs `tree-fix` or `revert`."
            )
            self._on_github(self.gh.comment_canary_issue, comment)
        details = {
            "reason": reason,
            "tree_state_status": ts_status,
            "auto_merge_disarm": disarm,
            "alert": alert_record,
        }
        if extra:
            details.update(extra)
        return AgentResult(
            action="meltdown",
            bucket=bucket,
            dry_run=self.dry_run,
            run_id=run_info.run_id,
            head_sha=run_info.head_sha,
            canary_sha=canary_sha,
            failed_job=failed_job,
            culprit_sha=culprit_sha,
            tree_state="red",
            alert_message=alert_text,
            details=details,
        )

    def _on_github(self, call: Callable, argument) -> bool:
        """Make a call that a dry run leaves out. Returns False when GitHub refuses it."""
        if self.dry_run:
            return True
        try:
            call(argument)
        except GitHubError:
            return False
        return True

    def _retry_canary(self, run_info: RunInfo) -> str:
        """Run the failed jobs of a run again, or start a new run when GitHub refuses that (D-223).

        Returns what was done, in words for the canary issue, or "" when GitHub refused both.
        """
        if self._on_github(self.gh.rerun_failed_jobs, run_info.run_id):
            return "The failed jobs are run again."
        if self._on_github(self.gh.dispatch_canary, True):
            return "GitHub refused to run the failed jobs again, so a new run was started."
        return ""

    def _handle_known_flakes(
        self,
        state: dict,
        run_info: RunInfo,
        canary_sha: str,
        tree_state: str,
        other_failures: int,
        classifications: list[JobClassification],
    ) -> AgentResult:
        """Try a commit again on which only known flaky tests failed, up to `KNOWN_FLAKE_RUNS` times, and
        record each time on the canary issue. `tree-state` stays as it is (D-217).

        These failures have a count of their own, so they do not use up the one retry that another failure
        of the commit gets. When GitHub refuses the retry, or the comment that there is no further
        one, the run stays unhandled, and the next tick takes it up again.
        """
        runs = state["known_flake_runs"] = int(state.get("known_flake_runs", 0)) + 1
        again = runs < KNOWN_FLAKE_RUNS
        retried = self._retry_canary(run_info) if again else ""
        failed = "".join(
            f"- `{c.job.name}`: {', '.join(map(flake_report.code, c.job.failed_tests))}. Local check: {c.reason}.\n"
            for c in classifications
        )
        if again:
            then = f"{retried} This was try {runs} of at most {KNOWN_FLAKE_RUNS} of this commit."
        else:
            then = (
                f"The agent does not try this commit again, because {runs} tries of it failed like this. "
                f"`tree-state` stays `{tree_state}`. Until a run passes, `canary` stays at `{canary_sha[:9]}`, "
                f"and the nightly run goes on testing that commit. The hourly run tries the next commit on "
                f"`master`. To try this one now: `gh run rerun {run_info.run_id} --failed`"
            )
        comment = (
            f"### Only known flaky tests failed\n\n"
            f"In {run_info.html_url} on `{run_info.head_sha[:9]}`:\n\n{failed}{self._local_runs_line()}\n{then}"
        )

        done = bool(retried) if again else self._on_github(self.gh.comment_canary_issue, comment)
        if done:
            self._record_handled(state, run_info, other_failures, run_info.head_sha)
            if again:
                # Only now, so that a comment GitHub refuses cannot start another run.
                self._on_github(self.gh.comment_canary_issue, comment)
        action = "retry_canary" if again else "report_known_flakes"
        return AgentResult(
            action=action if done else f"{action}_failed",
            bucket="known_flake",
            dry_run=self.dry_run,
            run_id=run_info.run_id,
            head_sha=run_info.head_sha,
            canary_sha=canary_sha,
            failed_job=classifications[0].job.name,
            tree_state=tree_state,
            details={"reason": classifications[0].reason},
        )

    def _select_actionable_run(self, canary_sha: str) -> tuple[Optional[RunInfo], bool]:
        """Find the newest non-skipped completed canary run (walking past skipped successes).

        Falls back to a direct `status=failure` query if the paginated window contains only
        unverified skipped `success` runs, or none of canary's own, so an unresolved failure is
        never hidden even after weeks of hourly retry-cap skips. Returns `(run_info, saw_any_run)`.
        """
        saw_any = False
        for run in self.gh.iter_completed_canary_runs():
            saw_any = True
            if run.conclusion == "success":
                # A skipped canary run (e.g. 2-failure retry cap on a broken SHA) ends `success`
                # without advancing `canary`. Skip past it to find the underlying failure.
                if not self._is_ancestor(run.head_sha, canary_sha):
                    continue
                return run, True
            return run, True
        fallback_fail = self.gh.latest_failed_canary_run()
        if fallback_fail is not None and not self._is_ancestor(fallback_fail.head_sha, canary_sha):
            return fallback_fail, True
        return None, saw_any

    def run_once(self) -> AgentResult:
        lock_path = self.state_dir / "bisect.lock"
        with open(lock_path, "w", encoding="utf-8") as lock_fh:
            try:
                fcntl.flock(lock_fh.fileno(), fcntl.LOCK_EX | fcntl.LOCK_NB)
            except BlockingIOError:
                return AgentResult(action="skipped_locked", dry_run=self.dry_run)
            return self._run_once_locked()

    def _monitor_pending_revert(
        self,
        state: dict,
        pending: dict,
        run_info: RunInfo,
        canary_sha: str,
        tree_state: str,
    ) -> Optional[AgentResult]:
        """Check an open automated revert PR on every tick until it merges or becomes blocked."""
        pr_url = pending["url"]
        culprit = pending["culprit_sha"]
        job_name = pending.get("job_name")
        pr = self.gh.inspect_pr(pr_url)
        if pr is None:
            return None
        pr_state = pr.get("state", "OPEN")
        if pr_state == "MERGED":
            # Recovery PR landed; persist cleared pending marker and let normal handling proceed.
            state["pending_revert_pr"] = None
            self._save_state(state)
            return None
        if pr_state != "OPEN":
            reason = f"automated revert PR {pr_url} was closed without merging (state={pr_state})"
            status = "revert_pr_closed"
        elif pr.get("mergeable") == "CONFLICTING":
            reason = f"automated revert PR {pr_url} for culprit {culprit[:9]} has merge conflicts"
            status = "revert_pr_conflicting"
        elif pr.get("checks") == "failed":
            reason = f"automated revert PR {pr_url} for culprit {culprit[:9]} failed CI checks"
            status = "revert_pr_checks_failed"
        elif not pr.get("auto_merge") and not self.dry_run and not self.gh.enable_auto_merge(pr_url):
            reason = f"could not enable auto-merge on automated revert PR {pr_url} for culprit {culprit[:9]}"
            status = "revert_auto_merge_failed"
        else:
            return AgentResult(
                action="noop_revert_pending",
                bucket="deterministic_regression",
                dry_run=self.dry_run,
                run_id=run_info.run_id,
                head_sha=run_info.head_sha,
                canary_sha=canary_sha,
                failed_job=job_name,
                culprit_sha=culprit,
                revert_pr_url=pr_url,
                tree_state=tree_state,
                details={"checks": pr.get("checks"), "mergeable": pr.get("mergeable")},
            )

        def note_handled() -> None:
            # The run handled last stays the PR's own, so a newer failed canary run remains eligible.
            state["pending_revert_pr"] = None
            self._save_state(state)

        return self._enter_meltdown(
            note_handled,
            reason=reason,
            bucket="deterministic_regression",
            run_info=run_info,
            canary_sha=canary_sha,
            failed_job=job_name,
            culprit_sha=culprit,
            extra={"revert_pr_url": pr_url, "revert_status": status},
        )

    def _run_once_locked(self) -> AgentResult:
        state = self._load_state()
        master_sha, canary_sha, tree_state = self._fetch_refs()
        run_info, saw_any = self._select_actionable_run(canary_sha)
        if run_info is None:
            return AgentResult(
                action="noop_skipped_canary_run" if saw_any else "noop_no_runs",
                dry_run=self.dry_run,
                head_sha=master_sha,
                canary_sha=canary_sha,
                tree_state=tree_state,
            )

        this_run = (run_info.run_id, run_info.attempt)
        handled = (state.get("last_handled_run_id") or 0, state.get("last_handled_attempt", 1))
        if this_run < handled:
            # GitHub does not list a run as completed while it is run again, so an older one comes up. It
            # says nothing new, and must not reset the counts of the commit. The rerun ends the wait, or
            # the next run does, also when the rerun was cancelled (D-223).
            return AgentResult(
                action="noop_rerun_pending",
                dry_run=self.dry_run,
                run_id=handled[0],
                canary_sha=canary_sha,
                tree_state=tree_state,
            )

        if run_info.conclusion == "success":
            recovered = False
            if tree_state == "red" and self._is_ancestor(master_sha, canary_sha):
                ts_status = self.update_tree_state(
                    "green",
                    f"canary verified {run_info.head_sha[:9]}",
                    run_info.html_url,
                )
                if ts_status == "failed":
                    return AgentResult(
                        action="recovery_failed",
                        dry_run=self.dry_run,
                        run_id=run_info.run_id,
                        head_sha=run_info.head_sha,
                        canary_sha=canary_sha,
                        tree_state=tree_state,
                    )
                recovered = ts_status == "updated"
            self._record_handled(state, run_info, 0, None, pending_revert_pr=None)
            return AgentResult(
                action="recovered_green" if recovered else "noop_green",
                dry_run=self.dry_run,
                run_id=run_info.run_id,
                head_sha=run_info.head_sha,
                canary_sha=canary_sha,
                tree_state="green" if recovered else tree_state,
            )

        # Monitor any pending automated revert PR BEFORE the handled-run early return so a PR
        # whose CI fails or becomes conflicting escalates to Meltdown even on the same canary run.
        pending_pr = state.get("pending_revert_pr")
        if isinstance(pending_pr, dict) and pending_pr.get("url"):
            monitored = self._monitor_pending_revert(
                state,
                pending_pr,
                run_info,
                canary_sha,
                tree_state,
            )
            if monitored is not None:
                return monitored

        if this_run == handled:
            return AgentResult(
                action="noop_already_handled",
                dry_run=self.dry_run,
                run_id=run_info.run_id,
                head_sha=run_info.head_sha,
                canary_sha=canary_sha,
                tree_state=tree_state,
            )

        if self._is_ancestor(run_info.head_sha, canary_sha):
            self._record_handled(state, run_info, 0, None)
            return AgentResult(
                action="noop_superseded_by_canary",
                dry_run=self.dry_run,
                run_id=run_info.run_id,
                head_sha=run_info.head_sha,
                canary_sha=canary_sha,
                tree_state=tree_state,
            )

        # Reset the per-SHA counts whenever the failed SHA changes (D-168: 1 retry per SHA; D-217).
        prev_count = int(state.get("consecutive_failures", 0))
        if state.get("last_failed_sha") != run_info.head_sha:
            prev_count = 0
            state["known_flake_runs"] = 0
        consecutive = prev_count + 1

        def note_handled() -> None:
            self._record_handled(state, run_info, consecutive, run_info.head_sha)

        failed_jobs = self.gh.failed_jobs_for_run(run_info.run_id)
        if not failed_jobs:
            reason = f"canary run {run_info.run_id} failed with no identifiable inner failed job"
            if consecutive < 2:
                retried = self._retry_canary(run_info)
                if retried:
                    self._record_handled(state, run_info, consecutive, run_info.head_sha)
                return AgentResult(
                    action="retry_canary" if retried else "retry_canary_failed",
                    bucket="infra",
                    dry_run=self.dry_run,
                    run_id=run_info.run_id,
                    head_sha=run_info.head_sha,
                    canary_sha=canary_sha,
                    tree_state=tree_state,
                    details={"reason": reason},
                )
            return self._enter_meltdown(
                note_handled, reason=reason, bucket="infra", run_info=run_info, canary_sha=canary_sha
            )

        # Classify failed jobs, stopping early as soon as a deterministic regression is confirmed
        # so a compile error breaking multiple Rust jobs does not run redundant builds.
        flaky_names, flaky_tests = self.gh.flaky_tracker()
        # One other failure, or one without a name, and the whole run is handled as before (D-217).
        only_known_flakes = all(
            job.failed_tests and is_known_flake(job, flaky_names, flaky_tests) for job in failed_jobs
        )
        classifications: list[JobClassification] = []
        # Check cheap/infra/non-flaky jobs first so a deterministic regression surfaces quickly.
        ordered_jobs = sorted(
            failed_jobs,
            key=lambda j: (
                (j.name in flaky_names or normalize_job_name(j.name) in flaky_names),
                normalize_job_name(j.name) not in self.job_specs,
            ),
        )
        for job in ordered_jobs:
            known_flake = is_known_flake(job, flaky_names, flaky_tests)
            c = self._classify_job(job, run_info, canary_sha, known_flake, only_known_flakes)
            classifications.append(c)
            if c.bucket == "deterministic_regression":
                break

        priority = {
            "deterministic_regression": 0,
            "baseline_broken": 1,
            "suspected_race": 2,
            "unmapped": 3,
            "infra": 4,
            "known_flake": 5,  # last, so that an alert names what else failed
        }
        chosen = min(classifications, key=lambda c: priority.get(c.bucket, 99))

        if only_known_flakes and chosen.bucket != "deterministic_regression":
            # Not even a broken baseline freezes `master` here: it says nothing about the commit.
            return self._handle_known_flakes(state, run_info, canary_sha, tree_state, prev_count, classifications)

        if chosen.bucket in {"infra", "known_flake", "suspected_race", "unmapped"}:
            if consecutive < 2:
                retried = self._retry_canary(run_info)
                if retried:
                    # Persist handled state right after the retry so a failed comment cannot trigger another.
                    self._record_handled(state, run_info, consecutive, run_info.head_sha)
                if retried and chosen.bucket == "suspected_race":
                    self._on_github(
                        self.gh.comment_canary_issue,
                        f"Bisect agent classified `{chosen.job.name}` on `{run_info.head_sha[:9]}` "
                        f"as **suspected new race** ({chosen.reason}). {retried}\n\n{self._local_runs_line()}",
                    )
                return AgentResult(
                    action="retry_canary" if retried else "retry_canary_failed",
                    bucket=chosen.bucket,
                    dry_run=self.dry_run,
                    run_id=run_info.run_id,
                    head_sha=run_info.head_sha,
                    canary_sha=canary_sha,
                    failed_job=chosen.job.name,
                    tree_state=tree_state,
                    details={"reason": chosen.reason},
                )
            return self._enter_meltdown(
                note_handled,
                reason=f"{chosen.bucket} in `{chosen.job.name}` failed canary {consecutive} consecutive times ({chosen.reason})",
                bucket=chosen.bucket,
                run_info=run_info,
                canary_sha=canary_sha,
                failed_job=chosen.job.name,
            )

        if chosen.bucket == "baseline_broken":
            return self._enter_meltdown(
                note_handled,
                reason=f"{chosen.reason} (environmental or upstream breakage)",
                bucket="baseline_broken",
                run_info=run_info,
                canary_sha=canary_sha,
                failed_job=chosen.job.name,
            )

        # Bucket 4: Deterministic regression over canary..run_info.head_sha.
        assert chosen.spec is not None
        if master_sha != run_info.head_sha:
            passes_master, fails_master, timeouts_master, _ = self._reproduce_on_sha(master_sha, chosen.spec.command, 1)
            if passes_master > 0 and fails_master == 0 and timeouts_master == 0:
                self._record_handled(state, run_info, 0, None)
                return AgentResult(
                    action="noop_already_fixed_on_master",
                    bucket="deterministic_regression",
                    dry_run=self.dry_run,
                    run_id=run_info.run_id,
                    head_sha=master_sha,
                    canary_sha=canary_sha,
                    failed_job=chosen.job.name,
                    tree_state=tree_state,
                    details={"failed_run_sha": run_info.head_sha},
                )

        culprit = self._bisect_culprit(canary_sha, run_info.head_sha, chosen.spec.command)
        if not culprit:
            return self._enter_meltdown(
                note_handled,
                reason=f"git bisect over {canary_sha[:9]}..{run_info.head_sha[:9]} could not isolate a single culprit for `{chosen.job.name}`",
                bucket="deterministic_regression",
                run_info=run_info,
                canary_sha=canary_sha,
                failed_job=chosen.job.name,
            )

        existing_pr = self.gh.open_revert_pr_for_sha(culprit)
        if existing_pr:
            pr_url = existing_pr["url"]
            if existing_pr.get("mergeable") == "CONFLICTING":
                reason = f"existing revert PR {pr_url} for culprit {culprit[:9]} has merge conflicts"
                status = "revert_pr_conflicting"
            elif existing_pr.get("checks") == "failed":
                reason = f"existing revert PR {pr_url} for culprit {culprit[:9]} failed CI checks"
                status = "revert_pr_checks_failed"
            elif not existing_pr.get("auto_merge") and not self.dry_run and not self.gh.enable_auto_merge(pr_url):
                reason = f"could not enable auto-merge on existing revert PR {pr_url} for culprit {culprit[:9]}"
                status = "revert_auto_merge_failed"
            else:
                pending_meta = {"url": pr_url, "culprit_sha": culprit, "run_id": run_info.run_id, "job_name": chosen.job.name}
                self._record_handled(state, run_info, consecutive, run_info.head_sha, pending_revert_pr=pending_meta)
                return AgentResult(
                    action="noop_revert_already_open",
                    bucket="deterministic_regression",
                    dry_run=self.dry_run,
                    run_id=run_info.run_id,
                    head_sha=run_info.head_sha,
                    canary_sha=canary_sha,
                    failed_job=chosen.job.name,
                    culprit_sha=culprit,
                    revert_pr_url=pr_url,
                    tree_state=tree_state,
                )
            return self._enter_meltdown(
                note_handled,
                reason=reason,
                bucket="deterministic_regression",
                run_info=run_info,
                canary_sha=canary_sha,
                failed_job=chosen.job.name,
                culprit_sha=culprit,
                extra={"revert_pr_url": pr_url, "revert_status": status},
            )

        reverted_ok, rev_status, branch, pr_url = self._attempt_clean_revert(
            master_sha=master_sha,
            culprit_sha=culprit,
            job_name=chosen.job.name,
            command=chosen.spec.command,
            run_info=run_info,
        )
        if not reverted_ok:
            return self._enter_meltdown(
                note_handled,
                reason=f"could not cleanly auto-revert culprit {culprit[:9]} for `{chosen.job.name}` ({rev_status})",
                bucket="deterministic_regression",
                run_info=run_info,
                canary_sha=canary_sha,
                failed_job=chosen.job.name,
                culprit_sha=culprit,
                extra={"revert_status": rev_status},
            )

        pending_meta = (
            {"url": pr_url, "culprit_sha": culprit, "run_id": run_info.run_id, "job_name": chosen.job.name}
            if pr_url
            else None
        )
        self._record_handled(state, run_info, consecutive, run_info.head_sha, pending_revert_pr=pending_meta)
        return AgentResult(
            action="revert_pr_opened" if not self.dry_run else "dry_run_revert_verified",
            bucket="deterministic_regression",
            dry_run=self.dry_run,
            run_id=run_info.run_id,
            head_sha=run_info.head_sha,
            canary_sha=canary_sha,
            failed_job=chosen.job.name,
            culprit_sha=culprit,
            revert_branch=branch,
            revert_pr_url=pr_url,
            tree_state=tree_state,
            details={"revert_status": rev_status, "tip_tail": chosen.tip_tail[-500:]},
        )


def parse_args(argv: list[str]) -> argparse.Namespace:
    p = argparse.ArgumentParser(description="Revert-only Bisect Agent for marmot-agents (#222).")
    p.add_argument("--repo", default=DEFAULT_REPO, help="GitHub repository (owner/name)")
    p.add_argument("--repo-dir", type=Path, required=True, help="Local git checkout of marmot-agents")
    p.add_argument("--worktrees-dir", type=Path, required=True, help="Directory for isolated worktrees")
    p.add_argument("--state-dir", type=Path, required=True, help="Directory for bisect state and lock")
    p.add_argument(
        "--mode",
        choices=("dry-run", "live"),
        default="dry-run",
        help="dry-run performs zero remote mutations; live opens revert PRs and updates tree-state",
    )
    p.add_argument("--repro-attempts", type=int, default=2, help="Local reproduction attempts on tip; one more follows a pass on canary")
    p.add_argument("--step-timeout", type=int, default=1200, help="Per-command timeout in seconds")
    p.add_argument("--no-sign", action="store_true", help="Disable git commit -S (for local testing only)")
    p.add_argument(
        "--allow-unsandboxed",
        action="store_true",
        help="Allow running checks without bwrap mount-namespace isolation (testing only)",
    )
    return p.parse_args(argv)


def main(argv: Optional[list[str]] = None) -> int:
    args = parse_args(sys.argv[1:] if argv is None else argv)
    gh = GitHubClient(args.repo)
    agent = BisectAgent(
        repo_dir=args.repo_dir,
        worktrees_dir=args.worktrees_dir,
        state_dir=args.state_dir,
        gh=gh,
        dry_run=(args.mode != "live"),
        repro_attempts=args.repro_attempts,
        step_timeout_sec=args.step_timeout,
        sign_commits=(not args.no_sign),
        require_sandbox=(not args.allow_unsandboxed),
    )
    result = agent.run_once()
    print(json.dumps(dataclasses.asdict(result), indent=2, sort_keys=True))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
