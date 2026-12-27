#!/usr/bin/env python3
"""Look for a full gate that passed on a commit, as release.yml does before it builds a stable tag (D-239).

A full gate is a run of ci.yml in the full tier, or a canary run that ran the tests. It counts only for
exactly the commit it ran on, and only while it has passed.

    full_gate.py --repo OWNER/NAME --commit SHA --ref TAG_OR_BRANCH

Lists the commit's runs and ends with 0 at the first that counts. Without one it says what to do next
and ends with 1. GitHub is called through `gh api`.
"""

from __future__ import annotations

import argparse
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "ci"))

from flake_report import GitHub  # noqa: E402

# Only the full tier runs this job. So a run that passed, and this job in it, was the full gate.
FULL_TIER_JOB = "Kani proofs"

NEXT = """
What to do next:
1. If a run above has not finished, wait for it. Otherwise start one on this commit:
     gh workflow run ci.yml --ref {ref} -f tier=full
2. Once it has passed, run this job again.
If it is the code that fails, this version cannot be released from this commit, and a stable tag cannot be
moved: fix the code, raise the version and tag the new commit."""


def why_not(github: GitHub, run: dict) -> str | None:
    """Why `run` is no full gate that passed on its commit, or None if it is one."""
    if run["event"] == "pull_request":
        return "tested the pull request's merge into its target, not this commit"
    if run["conclusion"] != "success":
        return run["conclusion"] or "has not finished"
    jobs = github.pages(f"repos/{github.repo}/actions/runs/{run['id']}/jobs", "jobs")
    # Canary calls ci.yml, so GitHub puts `CI / ` before the names of its jobs.
    passed = {job["name"].removeprefix("CI / ") for job in jobs if job["conclusion"] == "success"}
    return None if FULL_TIER_JOB in passed else "passed, but is not the full gate"


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--repo", required=True, help="OWNER/NAME")
    parser.add_argument("--commit", required=True, help="the commit's full SHA")
    parser.add_argument("--ref", required=True, help="the tag or branch that names it, to start a run on")
    args = parser.parse_args(argv)
    github = GitHub(args.repo)
    for workflow in ("ci.yml", "canary.yml"):
        runs = f"repos/{args.repo}/actions/workflows/{workflow}/runs?head_sha={args.commit}"
        for run in github.pages(runs, "workflow_runs"):
            # Asked for the runs of an empty commit, GitHub lists every run there is.
            if run["head_sha"] != args.commit:
                continue
            reason = why_not(github, run)
            print(f"{run['html_url']}: {reason or 'the full gate, and it passed'}")
            if reason is None:
                return 0
    print(
        f"::error::No full gate has passed on {args.commit} ({args.ref}), so nothing is built. "
        "The log says what to do next."
    )
    print(NEXT.format(ref=args.ref))
    return 1


if __name__ == "__main__":
    sys.exit(main())
