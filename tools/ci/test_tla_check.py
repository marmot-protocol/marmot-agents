"""Tests for how tools/tla/check.py goes on when TLC hangs (#646), with a stand-in for TLC."""

import contextlib
import io
import os
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "tla"))

import check

# Says that all is well, and then hangs, the first $HANGS times that it runs.
TLC = """#!/bin/sh
echo "Model checking completed. No error has been found."
echo run >> "$1/runs"
[ "$(wc -l < "$1/runs")" -gt "$HANGS" ] && exit 0
ulimit -c 0
exec sleep 60
"""


class HangTests(unittest.TestCase):
    def check_one_case(self, hangs):
        """How the check of a case ends whose TLC hangs so many times: the exit code, and which logs are left."""
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        out = Path(tmp.name)
        tlc = out / "run.sh"
        tlc.write_text(TLC)
        tlc.chmod(0o755)
        argv = ["check.py", "--only", "fair", "--limit", str(1 / 60), "--out", str(out)]
        with (
            mock.patch.object(check, "RUN", tlc),
            mock.patch.object(sys, "argv", argv),
            mock.patch.dict(os.environ, HANGS=str(hangs)),
            contextlib.redirect_stdout(io.StringIO()),
            contextlib.redirect_stderr(io.StringIO()),
        ):
            try:
                code = check.main()
            except SystemExit as exit:
                code = exit.code
        return code, sorted(log.name for log in (out / "fair").glob("*.log"))

    # Contract: a case in which TLC hangs is stopped, keeps the log of that run, and passes if the next one ends.
    # Regression: one hang costs the whole nightly run, and its release candidates.
    def test_a_case_that_hangs_runs_once_more(self):
        self.assertEqual(self.check_one_case(hangs=1), (None, ["stopped.log", "tlc.log"]))

    # Contract: only a run that ended counts. Regression: a case passes for what TLC printed before it hung again.
    def test_a_case_that_hangs_twice_fails(self):
        self.assertEqual(self.check_one_case(hangs=2), (1, ["stopped.log", "tlc.log"]))


if __name__ == "__main__":
    unittest.main()
