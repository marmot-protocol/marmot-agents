"""Tests for the step of ci.yml that chooses a run's tier (D-169, D-239), run as it stands there."""

import os
import subprocess
import tempfile
import unittest
from pathlib import Path

from test_bisect_agent import _extract_step_run_script


class TierTests(unittest.TestCase):
    def tier(self, event, *, by_hand="", target="", team=False, ci_full=False):
        """The tier of a run: `fast`, `full`, or `middle` for the one between them."""
        with tempfile.TemporaryDirectory() as tmp:
            output = Path(tmp) / "output"
            env = os.environ | {
                "EVENT": event,
                "TIER": by_hand,
                "TARGET": target,
                "IS_TEAM_PR": str(team).lower(),
                "HAS_CI_FULL": str(ci_full).lower(),
                "GITHUB_OUTPUT": str(output),
            }
            script = _extract_step_run_script("ci.yml", "Choose the tier, and whether the models run")
            subprocess.run(["bash", "-c", script], env=env, cwd=tmp, check=True, capture_output=True)
            chosen = dict(line.split("=") for line in output.read_text(encoding="utf-8").splitlines())
        return {("true", "false"): "fast", ("false", "true"): "full", ("false", "false"): "middle"}[
            chosen["fast"], chosen["full"]
        ]

    def test_only_what_canary_tests_afterwards_gets_less_than_the_full_gate(self):
        for name, tier, expected in (
            ("a team pull request", self.tier("pull_request", target="master", team=True), "fast"),
            ("one with the label ci:full", self.tier("pull_request", target="master", team=True, ci_full=True), "full"),
            ("an outside pull request", self.tier("pull_request", target="master"), "middle"),
            ("a team pull request to a release branch", self.tier("pull_request", target="release/v0.2", team=True), "full"),
            ("an outside one to a release branch", self.tier("pull_request", target="release/v0.2"), "full"),
            ("one to another pull request's branch", self.tier("pull_request", target="some-change", team=True), "full"),
            ("a push to a release branch", self.tier("push"), "full"),
            ("by hand", self.tier("workflow_dispatch", by_hand="pull-request"), "middle"),
            ("by hand, the full tier", self.tier("workflow_dispatch", by_hand="full"), "full"),
            ("canary", self.tier("schedule", by_hand="full"), "full"),
        ):
            with self.subTest(name):
                self.assertEqual(tier, expected)


if __name__ == "__main__":
    unittest.main()
