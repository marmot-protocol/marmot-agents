#!/usr/bin/env python3
"""Tests for what release.yml asks before it builds a stable tag (D-239): full_gate.py and the plan job's steps."""

from __future__ import annotations

import contextlib
import io
import itertools
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

RELEASE_DIR = Path(__file__).resolve().parent
REPO_ROOT = RELEASE_DIR.parents[1]
CI_DIR = REPO_ROOT / "tools" / "ci"
for p in (str(RELEASE_DIR), str(CI_DIR)):
    if p not in sys.path:
        sys.path.insert(0, p)

import full_gate  # noqa: E402
from test_bisect_agent import _extract_step_run_script  # noqa: E402
from test_plan_release import commit_file, git, make_git_repo  # noqa: E402

COMMIT = "a" * 40
RUN_IDS = itertools.count(1)
FULL, SMALLER = {"Kani proofs": "success"}, {"Kani proofs": "skipped"}
CANARY = {"CI / Kani proofs": "success"}

# `gh api`, which answers for the runs in $RUNS as GitHub does. It lists every run when it is asked for an empty commit.
GH = f"""#!{sys.executable} -IS
import json, os, subprocess, sys
from urllib.parse import parse_qs, urlsplit
url = urlsplit(next(arg for arg in sys.argv if arg.startswith("repos/")))
_, _, _, *what = url.path.split("/")
runs = json.loads(os.environ["RUNS"])
if what == ["git", "ref", "heads", "canary"]:
    answer = {{"object": {{"sha": os.environ["CANARY_SHA"]}}}}
elif what[:2] == ["actions", "workflows"]:
    (commit,) = parse_qs(url.query, keep_blank_values=True)["head_sha"]
    answer = {{"workflow_runs": [r for r in runs if r["workflow"] == what[2] and commit in ("", r["head_sha"])]}}
else:
    answer = {{"jobs": next(r["jobs"] for r in runs if r["id"] == int(what[2]))}}
jq = sys.argv[sys.argv.index("--jq") + 1] if "--jq" in sys.argv else "."
sys.exit(subprocess.run(["jq", "-r", jq], input=json.dumps(answer), text=True).returncode)
"""


def run(event="push", conclusion="success", jobs=FULL, commit=COMMIT, workflow="ci.yml", attempt=1):
    """A run as GitHub lists it, with the jobs of its last attempt. One that has not finished has no conclusion."""
    number = next(RUN_IDS)
    return {
        "id": number,
        "html_url": f"https://example.com/runs/{number}",
        "workflow": workflow,
        "event": event,
        "head_sha": commit,
        "run_attempt": attempt,
        "status": "completed" if conclusion else "in_progress",
        "conclusion": conclusion,
        "jobs": [{"name": name, "conclusion": result} for name, result in jobs.items()],
    }


class WithGh(unittest.TestCase):
    def setUp(self) -> None:
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.tmp = Path(tmp.name)
        gh = self.tmp / "bin" / "gh"
        gh.parent.mkdir()
        gh.write_text(GH, encoding="utf-8")
        gh.chmod(0o755)
        self.env = os.environ | {"PATH": f"{gh.parent}:{os.environ['PATH']}"}


class FullGateTests(WithGh):
    def ask(self, *runs: dict, commit: str = COMMIT) -> tuple[int, str]:
        """What full_gate.py ends with and says about v0.2.0 when GitHub has these runs."""
        said = io.StringIO()
        with mock.patch.dict(os.environ, self.env | {"RUNS": json.dumps(runs)}), contextlib.redirect_stdout(said):
            code = full_gate.main(["--repo", "owner/name", "--commit", commit, "--ref", "v0.2.0"])
        return code, said.getvalue()

    def test_a_full_gate_counts_only_when_it_passed_on_exactly_the_commit(self) -> None:
        by_hand, canary = "workflow_dispatch", {"workflow": "canary.yml", "event": "schedule"}
        for name, runs, counts in (
            ("none", [], False),
            ("from a push to a release branch", [run()], True),
            ("started by hand", [run(by_hand)], True),
            ("failed", [run(conclusion="failure")], False),
            ("failed, and another passed", [run(conclusion="failure"), run(by_hand)], True),
            ("still running", [run(conclusion=None)], False),
            ("failed, then run again and passed", [run(attempt=2)], True),
            ("passed, and being run again", [run(conclusion=None, attempt=2)], False),
            ("the smaller tier", [run(by_hand, jobs=SMALLER)], False),
            ("canary", [run(jobs=CANARY, **canary)], True),
            ("canary had nothing to test", [run(jobs={"CI": "skipped"}, **canary)], False),
            ("canary had nothing left to test", [run(jobs={"CI": "skipped"}, **canary), run(jobs=CANARY, workflow="canary.yml")], True),
            ("a pull request's, which tested its merge", [run("pull_request")], False),
            ("another commit's", [run(commit="b" * 40)], False),
        ):
            with self.subTest(name):
                self.assertEqual(self.ask(*runs)[0], 0 if counts else 1)

    def test_no_commit_is_not_taken_for_every_commit(self) -> None:
        self.assertEqual(self.ask(run(), commit="")[0], 1)

    def test_a_refusal_names_each_run_and_says_what_to_do_next(self) -> None:
        failed, smaller = run(conclusion="failure"), run("workflow_dispatch", jobs=SMALLER)
        _, said = self.ask(failed, smaller)
        for run_found, why in ((failed, "failure"), (smaller, "not the full gate")):
            self.assertRegex(said, f"{run_found['html_url']}: .*{why}")
        self.assertIn("gh workflow run ci.yml --ref v0.2.0 -f tier=full", said)

    def test_only_the_full_tier_runs_the_job_that_tells_it(self) -> None:
        # If ci.yml renamed it, no stable release could be built; if a smaller tier ran it, that tier would count.
        ci = (REPO_ROOT / ".github/workflows/ci.yml").read_text(encoding="utf-8")
        job = ci.partition(f"\n    name: {full_gate.FULL_TIER_JOB}\n")[2].partition("\n    steps:\n")[0]
        self.assertIn("\n    if: needs.changes.outputs.full == 'true'\n", job)


class PlanJobTests(WithGh):
    """The steps of release.yml's plan job as they stand there, in a clone of a small repository.

    `v0.1.0` is on canary, `openclaw-v0.1.0` on a release branch from before full_gate.py, and `hermes-v0.1.0` on a
    branch that is neither. The first two each have a release candidate on the same commit.
    """

    def setUp(self) -> None:
        super().setUp()
        tmp, origin = make_git_repo("0.1.0")
        self.addCleanup(tmp.cleanup)
        for tools in (RELEASE_DIR, CI_DIR):
            shutil.copytree(tools, origin / "tools" / tools.name, ignore=shutil.ignore_patterns("__pycache__", "full_gate.py"))
        git(origin, "add", ".")
        git(origin, "commit", "-m", "The release's scripts")
        for branch, tag in (("release/openclaw-v0.1", "openclaw-v0.1.0"), ("some-change", "hermes-v0.1.0")):
            git(origin, "switch", "-c", branch, "master")
            commit_file(origin, "change", branch, "A change")
            git(origin, "tag", tag)
        git(origin, "switch", "master")
        shutil.copy(RELEASE_DIR / "full_gate.py", origin / "tools" / "release")
        git(origin, "add", ".")
        git(origin, "commit", "-m", "Look for the full gate")
        git(origin, "tag", "v0.1.0")
        git(origin, "tag", "v0.1.0-rc.1")
        git(origin, "tag", "openclaw-v0.1.0-rc.1", "openclaw-v0.1.0")
        git(origin, "branch", "canary")
        self.canary = git(origin, "rev-parse", "canary")
        self.clone = self.tmp / "clone"
        git(origin, "clone", "--quiet", str(origin), str(self.clone))

    def plan(self, tag: str, *, pushed: bool = False, tested: str = "") -> tuple[int, str]:
        """How the plan job ends for `tag`, and what it says, when a full gate passed on `tested`.

        The tag was pushed, or named as `existing_tag` by hand. Without `tested` the gate passed on the tag's commit.
        """
        commit = git(self.clone, "rev-parse", f"{tag}^{{commit}}")
        output = self.tmp / "output"
        output.write_text("", encoding="utf-8")
        env = self.env | {
            "GITHUB_OUTPUT": str(output),
            "GITHUB_REPOSITORY": "owner/name",
            "GH_REPO": "owner/name",
            "CANARY_SHA": self.canary,
            "RUNS": json.dumps([run(commit=tested or commit)]),
        }
        if pushed:
            env |= {"EVENT_NAME": "push", "REF_NAME": tag, "HEAD_SHA": commit, "GITHUB_SHA": commit}
        else:
            env |= {"EVENT_NAME": "workflow_dispatch", "REF": "refs/heads/master", "GITHUB_SHA": self.canary}
            env |= {"INPUT_EXISTING_TAG": tag, "INPUT_DRY_RUN": "false"}
        git(self.clone, "checkout", "--quiet", "--detach", env["GITHUB_SHA"])
        code, said = self.step("Resolve track, version, and compatibility metadata", env)
        if code == 0:
            outputs = dict(line.split("=", 1) for line in output.read_text(encoding="utf-8").splitlines())
            gate = "A full gate passed on the stable tag's commit"
            if self.applies(gate, outputs):
                code, said = self.step(gate, env | {"TAG": outputs["tag"], "COMMIT": outputs["commit"]})
        return code, said

    def step(self, name: str, env: dict) -> tuple[int, str]:
        ended = subprocess.run(
            ["bash", "-c", _extract_step_run_script("release.yml", name)],
            cwd=self.clone, env=env, text=True, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
        )
        return ended.returncode, ended.stdout

    def applies(self, step: str, outputs: dict[str, str]) -> bool:
        """What the step's `if:` says, read as Python, when the step before it gave these outputs."""
        release = (REPO_ROOT / ".github/workflows/release.yml").read_text(encoding="utf-8")
        condition = release.partition(f"- name: {step}\n")[2].partition(" if: ")[2].partition("\n")[0]
        python = re.sub(r"steps\.resolve\.outputs\.(\w+)", r"outputs['\1']", condition).replace("&&", "and")
        return eval(python, {"outputs": outputs})

    def test_an_existing_tag_is_built_from_canary_and_a_stable_one_from_a_release_branch_too(self) -> None:
        for tag, built in (
            ("v0.1.0", True),
            ("v0.1.0-rc.1", True),
            ("openclaw-v0.1.0", True),
            ("openclaw-v0.1.0-rc.1", False),
            ("hermes-v0.1.0", False),
        ):
            with self.subTest(tag):
                code, said = self.plan(tag)
                self.assertEqual(code == 0, built, said)

    def test_a_stable_tag_but_no_candidate_needs_a_full_gate_on_its_commit(self) -> None:
        for pushed in (True, False):
            with self.subTest(pushed=pushed):
                self.assertEqual(self.plan("v0.1.0", pushed=pushed)[0], 0)
                code, said = self.plan("v0.1.0", pushed=pushed, tested="b" * 40)
                self.assertEqual(code, 1)
                self.assertIn("No full gate has passed", said)
                self.assertEqual(self.plan("v0.1.0-rc.1", pushed=pushed, tested="b" * 40)[0], 0)


if __name__ == "__main__":
    unittest.main()
