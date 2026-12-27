"""Tests for the step of ci.yml that chooses a run's tier, and whether it checks the TLA+ models (D-169, D-239, D-240),
run as it stands there."""

import os
import re
import subprocess
import tempfile
import unittest
from pathlib import Path

from test_bisect_agent import _extract_step_run_script, _git


class TierTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.origin = Path(tmp.name)
        _git(self.origin, "init", "--quiet")
        for name, value in (("user.name", "A test"), ("user.email", "test@example.com"), ("commit.gpgsign", "false")):
            _git(self.origin, "config", name, value)
        self.start = self.land("README.md", "formal/tla/CoreLifecycle.tla")

    def land(self, *changed):
        """Change these files in a commit of their own, and return it."""
        for file in changed:
            path = self.origin / file
            path.parent.mkdir(parents=True, exist_ok=True)
            with path.open("a", encoding="utf-8") as f:
                f.write("changed\n")
        return self.commit()

    def commit(self):
        _git(self.origin, "add", "--all")
        _git(self.origin, "commit", "--quiet", "--message", "A change")
        return _git(self.origin, "rev-parse", "HEAD")

    def choose(self, event, *, by_hand="", target="", team=False, ci_full=False, last_verified=""):
        """What the step chooses, and what it writes in the summary, in a checkout as the runner has it: the last
        commit and the one before, which for a pull request is its base."""
        with tempfile.TemporaryDirectory() as tmp:
            checkout, output, summary = (Path(tmp) / name for name in ("checkout", "output", "summary"))
            _git(self.origin, "clone", "--quiet", "--depth=2", f"file://{self.origin}", str(checkout))
            env = os.environ | {
                "EVENT": event,
                "TIER": by_hand,
                "TARGET": target,
                "LAST_VERIFIED": last_verified,
                "IS_TEAM_PR": str(team).lower(),
                "HAS_CI_FULL": str(ci_full).lower(),
                "GITHUB_OUTPUT": str(output),
                "GITHUB_STEP_SUMMARY": str(summary),
            }
            script = _extract_step_run_script("ci.yml", "Choose the tier, and whether the models run")
            subprocess.run(["bash", "-c", script], env=env, cwd=checkout, check=True, capture_output=True)
            chosen = dict(line.split("=") for line in output.read_text(encoding="utf-8").splitlines())
            return chosen, summary.read_text(encoding="utf-8") if summary.exists() else ""

    def models_run(self, event, **run):
        chosen, _ = self.choose(event, **run)
        return chosen["models"] == "true"

    def named(self, event, **run):
        """The models that the summary names."""
        _, summary = self.choose(event, **run)
        return set(re.findall(r"^- `(\w+)`: `formal/tla/\w+\.md`$", summary, re.MULTILINE))

    def test_only_what_canary_tests_afterwards_gets_less_than_the_full_gate(self):
        # Nor do the models run for a change that cannot concern them, where there is a commit to compare with.
        self.land("README.md")
        for name, event, run, expected, models in (
            ("a team pull request", "pull_request", {"target": "master", "team": True}, "fast", False),
            ("one with the label ci:full", "pull_request", {"target": "master", "team": True, "ci_full": True}, "full", False),
            ("an outside pull request", "pull_request", {"target": "master"}, "middle", False),
            ("a team pull request to a release branch", "pull_request", {"target": "release/v0.2", "team": True}, "full", True),
            ("an outside one to a release branch", "pull_request", {"target": "release/v0.2"}, "full", True),
            ("one to another pull request's branch", "pull_request", {"target": "some-change", "team": True}, "full", True),
            ("a push to a release branch", "push", {}, "full", True),
            ("by hand", "workflow_dispatch", {"by_hand": "pull-request"}, "middle", True),
            ("by hand, the full tier", "workflow_dispatch", {"by_hand": "full"}, "full", True),
            ("canary", "schedule", {"by_hand": "full", "last_verified": self.start}, "full", False),
        ):
            with self.subTest(name):
                chosen, _ = self.choose(event, **run)
                tier = {("true", "false"): "fast", ("false", "true"): "full", ("false", "false"): "middle"}[
                    chosen["fast"], chosen["full"]
                ]
                self.assertEqual((tier, chosen["models"]), (expected, str(models).lower()))

    def test_a_pull_request_into_master_checks_the_models_when_they_changed(self):
        for changed, run in (
            ("tools/tla/check.py", True),
            (".github/workflows/ci.yml", True),
            ("crates/marmot-agent/src/run.rs", False),
            ("formal/tla/CoreLifecycle.tla", True),
        ):
            self.land(changed)
            with self.subTest(changed):
                self.assertEqual(self.models_run("pull_request", target="master"), run)
        self.assertTrue(self.models_run("pull_request", target="master", team=True, ci_full=True))
        self.assertFalse(self.models_run("pull_request", target="master", team=True), "canary checks them afterwards")
        _git(self.origin, "mv", "formal/tla/CoreLifecycle.tla", "docs.md")
        self.commit()
        self.assertTrue(self.models_run("pull_request", target="master"), "a model was moved away")

    def test_canary_checks_the_models_when_they_changed_since_the_last_commit_it_verified(self):
        # While the models fail, canary stays where it is, and what is compared with has to stay there too.
        self.land("formal/tla/CoreLifecycle.tla")
        passed = self.land("README.md")
        self.land("crates/marmot-agent/src/run.rs")
        self.land("README.md")
        for name, last_verified, run in (
            ("a model changed three commits ago", self.start, True),
            ("only code changed", passed, False),
            ("a commit that cannot be fetched", "a" * 40, True),
        ):
            with self.subTest(name):
                self.assertEqual(self.models_run("schedule", by_hand="full", last_verified=last_verified), run)

    def test_the_summary_names_the_models_whose_code_changed(self):
        core = {"CoreLifecycle", "ActivityHoldBack"}
        for changed, models in (
            ("crates/marmot-agent/src/run.rs", core),
            ("crates/marmot-agent/src/socket.rs", core | {"SocketProtocol"}),
            ("packages/openclaw/src/connector.ts", {"SocketProtocol"}),
            ("crates/marmot-agent-acp/src/lib.rs", {"DriverTransport"}),
            ("install/test_install.py", set()),
            ("install/lib.sh", {"InstallUpgrade"}),
        ):
            self.land(changed)
            with self.subTest(changed):
                self.assertEqual(self.named("pull_request", target="master", team=True), models)
        self.assertEqual(self.named("pull_request", target="master"), {"InstallUpgrade"})
        self.assertEqual(
            self.named("schedule", by_hand="full", last_verified=self.start),
            core | {"SocketProtocol", "DriverTransport", "InstallUpgrade"},
        )
        nobody_knows = self.named("schedule", by_hand="full", last_verified="a" * 40)
        self.assertEqual(nobody_knows, set(), "a commit that cannot be fetched")


if __name__ == "__main__":
    unittest.main()
