#!/usr/bin/env python3
"""Unit tests for tools/release/bump_mdk.py (D-202)."""

from __future__ import annotations

import sys
import tempfile
import unittest
from pathlib import Path

RELEASE_DIR = Path(__file__).resolve().parent
if str(RELEASE_DIR) not in sys.path:
    sys.path.insert(0, str(RELEASE_DIR))

import bump_mdk  # noqa: E402

OLD = "a" * 40
NEW = "b" * 40
PATCH = '''[patch.crates-io]
hax-lib-macros = { git = "https://github.com/cryspen/hax.git", rev = "8f9c" }
'''


def make_repo(root: Path, rev: str = OLD, patch: str = PATCH) -> None:
    dep = f'{{ git = "https://github.com/marmot-protocol/mdk.git", rev = "{rev}" }}'
    for crate, body in (
        ("marmot-agent", f"marmot-app = {dep}\ncgka-traits = {dep}\nserde = \"1\"\n"),
        ("marmot-agent-sim", f"marmot-app = {dep}\n"),
        ("marmot-agent-events", 'serde = "1"\n'),
    ):
        (root / "crates" / crate).mkdir(parents=True)
        (root / "crates" / crate / "Cargo.toml").write_text(f"[dependencies]\n{body}", encoding="utf-8")
    (root / "Cargo.toml").write_text(f"[workspace]\nmembers = []\n\n{patch}", encoding="utf-8")


class BumpMdkTests(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = tempfile.TemporaryDirectory()
        self.root = Path(self.tmp.name)

    def tearDown(self) -> None:
        self.tmp.cleanup()

    def test_moves_every_crates_pin_and_nothing_else(self) -> None:
        patch = PATCH + f'libsqlite3-sys = {{ git = "{bump_mdk.MDK_GIT}", rev = "{OLD}" }}\n'
        make_repo(self.root, patch=patch)
        changed = bump_mdk.set_pin(self.root, NEW)
        self.assertEqual(
            sorted(changed),
            ["Cargo.toml", "crates/marmot-agent-sim/Cargo.toml", "crates/marmot-agent/Cargo.toml"],
        )
        self.assertEqual(bump_mdk.current_pin(self.root), NEW)
        core = (self.root / "crates/marmot-agent/Cargo.toml").read_text(encoding="utf-8")
        self.assertEqual(core.count(NEW), 2)
        self.assertIn('serde = "1"', core)
        root_cargo = (self.root / "Cargo.toml").read_text(encoding="utf-8")
        self.assertIn(f'libsqlite3-sys = {{ git = "{bump_mdk.MDK_GIT}", rev = "{NEW}" }}', root_cargo)

    def test_crates_that_disagree_on_the_pin_are_refused(self) -> None:
        # The revision moves as one; a half-moved tree is a builder's mistake to look at, not to bump.
        make_repo(self.root)
        sim = self.root / "crates/marmot-agent-sim/Cargo.toml"
        sim.write_text(sim.read_text(encoding="utf-8").replace(OLD, NEW), encoding="utf-8")
        with self.assertRaises(ValueError):
            bump_mdk.current_pin(self.root)

    def test_a_revision_must_be_a_full_sha(self) -> None:
        make_repo(self.root)
        with self.assertRaises(ValueError):
            bump_mdk.set_pin(self.root, "348f1aee")

    def test_names_patch_entries_that_moved_in_mdk(self) -> None:
        make_repo(self.root)
        same = bump_mdk.drift(self.root, f"[workspace]\n{PATCH}")
        self.assertEqual(same, [])

        mdk_cargo = PATCH.replace("8f9c", "9e0d") + 'extra = { git = "https://example.invalid/x.git", rev = "1" }\n'
        found = bump_mdk.drift(self.root, mdk_cargo)
        self.assertEqual(len(found), 2, found)
        self.assertTrue(any("hax-lib-macros" in line for line in found))
        self.assertTrue(any("`extra`" in line for line in found))

    def test_matches_mdk_vendored_path_patch_against_pinned_mdk_git_patch(self) -> None:
        patch = PATCH + f'libsqlite3-sys = {{ git = "{bump_mdk.MDK_GIT}", rev = "{OLD}" }}\n'
        make_repo(self.root, patch=patch)
        mdk_cargo = f'[workspace]\n{PATCH}libsqlite3-sys = {{ path = "vendor/libsqlite3-sys" }}\n'
        self.assertEqual(bump_mdk.drift(self.root, mdk_cargo), [])

        # Removing the vendored patch in MDK, or adding a second one we do not mirror, still drifts.
        self.assertEqual(len(bump_mdk.drift(self.root, f"[workspace]\n{PATCH}")), 1)
        extra = mdk_cargo + 'other = { path = "vendor/other" }\n'
        self.assertEqual(len(bump_mdk.drift(self.root, extra)), 1)

    def test_names_settings_for_dependencies_that_moved_in_mdk(self) -> None:
        ours = '[profile.dev.package."*"]\nopt-level = 1\n[profile.dev.package.libsqlite3-sys]\nopt-level = 3\n'
        make_repo(self.root, patch=ours + "[profile.dev.package.marmot-app]\nopt-level = 0\n")
        # What either side sets for MDK's own crates, and MDK for a build of its own, may differ.
        own = (
            '[workspace.dependencies]\nmarmot-app = { path = "crates/marmot-app" }\nserde = "1"\n'
            "[profile.dev]\nincremental = false\n[profile.dev.package.marmot-app]\nincremental = true\n"
        )
        self.assertEqual(bump_mdk.drift(self.root, own + ours), [])

        found = bump_mdk.drift(
            self.root, own + ours.replace("opt-level = 1", "opt-level = 2") + "[profile.dev.package.serde]\nopt-level = 3\n"
        )
        self.assertEqual(
            found,
            [
                '`[profile.dev.package]` `*`: here {"opt-level": 1}, MDK {"opt-level": 2}',
                '`[profile.dev.package]` `serde`: here null, MDK {"opt-level": 3}',
            ],
        )

    def test_cli_apply_reports_json(self) -> None:
        make_repo(self.root)
        cargo = self.root / "mdk-Cargo.toml"
        cargo.write_text(PATCH, encoding="utf-8")
        code = bump_mdk.main(
            ["--root", str(self.root), "apply", "--rev", NEW, "--mdk-cargo", str(cargo), "--json"]
        )
        self.assertEqual(code, 0)
        self.assertEqual(bump_mdk.current_pin(self.root), NEW)

    def test_live_repository_pins_one_revision(self) -> None:
        self.assertRegex(bump_mdk.current_pin(bump_mdk.ROOT), r"^[0-9a-f]{40}$")


if __name__ == "__main__":
    unittest.main()
