#!/usr/bin/env python3
"""Unit tests for tools/release packaging, manifest, and release resolution helpers (Phase 4.3, #222)."""

from __future__ import annotations

import hashlib
import json
import os
import subprocess
import sys
import tarfile
import tempfile
import unittest
from pathlib import Path

RELEASE_DIR = Path(__file__).resolve().parent
REPO_ROOT = RELEASE_DIR.parents[1]
CI_DIR = REPO_ROOT / "tools" / "ci"
for p in (str(RELEASE_DIR), str(CI_DIR)):
    if p not in sys.path:
        sys.path.insert(0, p)

import resolve_release as rr  # noqa: E402
import write_manifest as wm  # noqa: E402
from test_bisect_agent import _extract_step_run_script  # noqa: E402
from test_plan_release import commit_file, git, make_git_repo  # noqa: E402


class CorePackagingTests(unittest.TestCase):
    def test_package_core_includes_socket_protocol_schema(self) -> None:
        target = "x86_64-unknown-linux-gnu"
        with tempfile.TemporaryDirectory() as tmp:
            tmp_path = Path(tmp)
            fake_bin = tmp_path / "marmot-agent"
            fake_bin.write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")
            fake_bin.chmod(0o755)
            out = tmp_path / "dist"
            proc = subprocess.run(
                ["bash", str(RELEASE_DIR / "package.sh"), str(fake_bin), target, str(out)],
                cwd=REPO_ROOT,
                capture_output=True,
                text=True,
                check=True,
            )
            archive = out / f"marmot-agent-{target}.tar.gz"
            self.assertEqual(proc.stdout.strip(), str(archive))
            self.assertTrue(archive.is_file())
            schema_member = f"marmot-agent-{target}/fixtures/socket/schema.json"
            with tarfile.open(archive, "r:gz") as tf:
                names = set(tf.getnames())
                self.assertIn(f"marmot-agent-{target}/bin/marmot-agent", names)
                self.assertIn(schema_member, names)
                extracted = tf.extractfile(schema_member)
                self.assertIsNotNone(extracted)
                assert extracted is not None
                self.assertEqual(
                    extracted.read(),
                    (REPO_ROOT / "fixtures/socket/schema.json").read_bytes(),
                )


class ConnectorPackagingTests(unittest.TestCase):
    def test_package_connector_builds_expected_archives_for_each_track(self) -> None:
        expected_members = {
            "claude-code": (
                "marmot-agent-claude-code/LICENSE",
                "marmot-agent-claude-code/packages/claude-code/package.json",
                "marmot-agent-claude-code/packages/claude-code/package-lock.json",
                "marmot-agent-claude-code/packages/claude-code/src/main.ts",
            ),
            "openclaw": (
                "marmot-agent-openclaw/LICENSE",
                "marmot-agent-openclaw/packages/openclaw/package.json",
                "marmot-agent-openclaw/packages/openclaw/openclaw.plugin.json",
                "marmot-agent-openclaw/packages/openclaw/src/index.ts",
            ),
            "hermes": (
                "marmot-agent-hermes/LICENSE",
                "marmot-agent-hermes/python/pyproject.toml",
                "marmot-agent-hermes/python/marmot_hermes/plugin.yaml",
                "marmot-agent-hermes/python/marmot_hermes/__init__.py",
            ),
        }
        with tempfile.TemporaryDirectory() as tmp:
            out = Path(tmp)
            for track, required in expected_members.items():
                with self.subTest(track=track):
                    proc = subprocess.run(
                        ["bash", str(RELEASE_DIR / "package_connector.sh"), track, str(out)],
                        cwd=REPO_ROOT,
                        capture_output=True,
                        text=True,
                        check=True,
                    )
                    archive = out / f"marmot-agent-{track}.tar.gz"
                    self.assertEqual(proc.stdout.strip(), str(archive))
                    self.assertTrue(archive.is_file())
                    with tarfile.open(archive, "r:gz") as tf:
                        names = set(tf.getnames())
                    for member in required:
                        self.assertIn(member, names)
                    self.assertFalse(any("node_modules" in n or "__pycache__" in n for n in names))

    def test_package_connector_rejects_unknown_track(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            proc = subprocess.run(
                ["bash", str(RELEASE_DIR / "package_connector.sh"), "unknown", tmp],
                cwd=REPO_ROOT,
                capture_output=True,
                text=True,
            )
            self.assertNotEqual(proc.returncode, 0)
            self.assertIn("unknown connector track", proc.stderr)


class WriteManifestTests(unittest.TestCase):
    def test_writes_sha256sums_and_latest_json_for_stable_and_rc(self) -> None:
        cases = (
            ("openclaw", "0.1.0-rc.1", "openclaw-v0.1.0-rc.1", True),
            ("marmot-agent", "0.1.0", "v0.1.0", False),
        )
        for track, version, tag, expected_pre in cases:
            with self.subTest(tag=tag), tempfile.TemporaryDirectory() as tmp:
                dist = Path(tmp)
                payload = f"tarball bytes for {tag}\n".encode()
                asset_name = f"marmot-agent-{track}.tar.gz"
                (dist / asset_name).write_bytes(payload)
                expected_sha = hashlib.sha256(payload).hexdigest()

                code = wm.main(
                    [
                        "--dir",
                        str(dist),
                        "--track",
                        track,
                        "--version",
                        version,
                        "--tag",
                        tag,
                        "--commit",
                        "a" * 40,
                        "--socket-protocol",
                        "marmot.agent-control.v3",
                    ]
                )
                self.assertEqual(code, 0)

                sums = (dist / "SHA256SUMS").read_text(encoding="utf-8")
                self.assertEqual(sums, f"{expected_sha}  {asset_name}\n")

                manifest = json.loads((dist / "latest.json").read_text(encoding="utf-8"))
                self.assertEqual(manifest["schema_version"], 1)
                self.assertEqual(manifest["track"], track)
                self.assertEqual(manifest["version"], version)
                self.assertEqual(manifest["tag"], tag)
                self.assertEqual(manifest["prerelease"], expected_pre)
                self.assertEqual(manifest["socket_protocol"], "marmot.agent-control.v3")
                self.assertEqual(
                    manifest["assets"],
                    [{"name": asset_name, "sha256": expected_sha, "size": len(payload)}],
                )

    def test_rejects_empty_dir_and_invalid_version(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            dist = Path(tmp)
            self.assertEqual(
                wm.main(
                    [
                        "--dir",
                        str(dist),
                        "--track",
                        "hermes",
                        "--version",
                        "0.1.0",
                        "--tag",
                        "hermes-v0.1.0",
                        "--commit",
                        "b" * 40,
                        "--socket-protocol",
                        "marmot.agent-control.v3",
                    ]
                ),
                1,
            )
            (dist / "marmot-agent-hermes.tar.gz").write_bytes(b"x")
            self.assertEqual(
                wm.main(
                    [
                        "--dir",
                        str(dist),
                        "--track",
                        "hermes",
                        "--version",
                        "0.0.0",
                        "--tag",
                        "hermes-v0.0.0",
                        "--commit",
                        "b" * 40,
                        "--socket-protocol",
                        "marmot.agent-control.v3",
                    ]
                ),
                1,
            )


class ResolveReleaseTests(unittest.TestCase):
    def test_resolve_tag_validates_manifest_match_and_track_notes(self) -> None:
        tmp, repo = make_git_repo("0.1.0")
        try:
            sha = git(repo, "rev-parse", "HEAD")
            meta, notes = rr.resolve_tag(repo, "openclaw-v0.1.0", sha)
            self.assertEqual(meta["track"], "openclaw")
            self.assertEqual(meta["version"], "0.1.0")
            self.assertFalse(meta["prerelease"])
            self.assertTrue(meta["should_build"])
            self.assertTrue(meta["verify_existing_tag"])
            self.assertIn("Standalone `openclaw` connector archive", notes)

            rc_meta, _ = rr.resolve_tag(repo, "v0.1.0-rc.1", sha)
            self.assertEqual(rc_meta["track"], "marmot-agent")
            self.assertTrue(rc_meta["prerelease"])

            with self.assertRaisesRegex(ValueError, "does not match"):
                rr.resolve_tag(repo, "openclaw-v0.2.0", sha)
        finally:
            tmp.cleanup()

    def test_dispatch_rc_rejects_planned_bump_ahead_of_manifest_and_allows_matching_manifest(self) -> None:
        tmp, repo = make_git_repo("0.1.0")
        try:
            # Initial RC when manifest is 0.1.0 and no tag exists yet succeeds (0.1.0-rc.1 matches 0.1.0).
            meta, _, notes = rr.resolve_dispatch(
                repo, ref="HEAD", track="hermes", channel="rc", dry_run=False
            )
            self.assertTrue(meta["should_build"])
            self.assertEqual(meta["tag"], "hermes-v0.1.0-rc.1")
            self.assertFalse(meta["verify_existing_tag"])
            self.assertIn("hermes-v0.1.0-rc.1", notes)

            # Once hermes-v0.1.0 is tagged and a patch lands without bumping manifests, RC cut fails closed.
            git(repo, "tag", "hermes-v0.1.0")
            commit_file(
                repo,
                "python/marmot_hermes/fix.py",
                "X = 1\n",
                "Fix Hermes reconnect\n\nLocal-Checks: unittest\nLocal-Review: human\nRelease-Impact: patch\n",
            )
            # Dry run still prints the plan cleanly.
            dry_meta, dry_summary, _ = rr.resolve_dispatch(
                repo, ref="HEAD", track="hermes", channel="rc", dry_run=True
            )
            self.assertFalse(dry_meta["should_build"])
            self.assertEqual(dry_meta["tag"], "hermes-v0.1.1-rc.1")
            self.assertIn("hermes-v0.1.1-rc.1", dry_summary)

            # Non-dry-run RC refuses to ship 0.1.0 artifacts under a 0.1.1-rc.1 tag.
            with self.assertRaisesRegex(ValueError, "manifest is still at 0.1.0"):
                rr.resolve_dispatch(repo, ref="HEAD", track="hermes", channel="rc", dry_run=False)
        finally:
            tmp.cleanup()

    def test_dispatch_stable_builds_nothing_and_gives_the_steps_on_a_release_branch(self) -> None:
        # The commit it plans from is on MDK's release candidate, so it must not end up under a stable tag (D-202).
        tmp, repo = make_git_repo("0.2.0")
        try:
            planned_from = git(repo, "rev-parse", "HEAD")
            for track, tag, branch in (
                ("marmot-agent", "v0.2.0", "release/v0.2"),
                ("hermes", "hermes-v0.2.0", "release/hermes-v0.2"),
            ):
                with self.subTest(track):
                    with self.assertRaises(ValueError) as refused:
                        rr.resolve_dispatch(repo, ref="HEAD", track=track, channel="stable", dry_run=False)
                    steps = str(refused.exception)
                    self.assertRegex(
                        steps, rf"(?s)Cut {branch} at .+ MDK .+/full_gate\.py .+ --ref {branch}\n.+git tag -s {tag} FULL_SHA "
                    )
                    self.assertNotIn(planned_from, steps)
        finally:
            tmp.cleanup()


class PublishStepTests(unittest.TestCase):
    """Run the step of release.yml that publishes a release itself, with a fake `gh` and the real `jq`."""

    def publish(self, track: str, tag: str, releases: dict[str, str]) -> list[str]:
        """Publish `tag` when GitHub has these `releases`, and return the options `gh release create` got.

        Forty connector releases are newer than they are: more than `gh release list` shows by default.
        """
        listed = [
            {"tagName": name, "isDraft": state == "draft", "isPrerelease": state == "pre-release"}
            for name, state in ({f"openclaw-v0.40.{n}": "stable" for n in range(40, 0, -1)} | releases).items()
        ]
        with tempfile.TemporaryDirectory() as tmp:
            created = Path(tmp) / "created.json"
            gh = Path(tmp) / "gh"
            gh.write_text(
                f"""#!{sys.executable}
import json, subprocess, sys
args = sys.argv[1:]
if args[:2] == ["release", "create"]:
    json.dump(args[2:], open({str(created)!r}, "w"))
    sys.exit()
shown = [
    r for r in {listed!r}
    if not (r["isDraft"] and "--exclude-drafts" in args) and not (r["isPrerelease"] and "--exclude-pre-releases" in args)
]
limit = int(args[args.index("--limit") + 1]) if "--limit" in args else 30
sys.exit(subprocess.run(["jq", "-r", args[args.index("--jq") + 1]], input=json.dumps(shown[:limit]), text=True).returncode)
""",
                encoding="utf-8",
            )
            gh.chmod(0o755)
            env = os.environ | {
                "PATH": f"{tmp}:{os.environ['PATH']}",
                "GITHUB_REPOSITORY": "marmot-protocol/marmot-agents",
                "TRACK": track,
                "TAG": tag,
                "COMMIT": "a" * 40,
                "PRERELEASE": "false",
                "VERIFY_TAG": "true",
            }
            script = _extract_step_run_script("release.yml", "Publish GitHub release")
            subprocess.run(["bash", "-c", script], env=env, cwd=tmp, check=True)
            return json.loads(created.read_text(encoding="utf-8"))

    def test_only_the_highest_stable_core_release_becomes_githubs_latest(self) -> None:
        # The installers download what GitHub calls "Latest" (#497).
        for name, track, tag, releases, latest in (
            ("the first core release of all", "marmot-agent", "v0.1.0", {}, True),
            ("the next version", "marmot-agent", "v0.10.0", {"v0.9.1": "stable", "v0.9.0": "stable"}, True),
            ("a fix for an older line", "marmot-agent", "v0.2.1", {"v0.3.0": "stable", "v0.2.0": "stable"}, False),
            ("the newer one was never published", "marmot-agent", "v0.2.1", {"v0.3.0": "draft"}, True),
            ("the newer one was taken back", "marmot-agent", "v0.2.1", {"v0.3.0": "pre-release"}, True),
            ("a connector", "openclaw", "openclaw-v0.41.0", {"v0.3.0": "stable"}, False),
        ):
            with self.subTest(name):
                options = self.publish(track, tag, releases)
                self.assertEqual(
                    [o for o in options if o.startswith("--latest")], ["--latest" if latest else "--latest=false"]
                )


if __name__ == "__main__":
    unittest.main()
