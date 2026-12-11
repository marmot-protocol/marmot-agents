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


def make_repo(root: Path, rev: str = OLD, patch: str = PATCH, odin: str = "dev-2026-10") -> None:
    dep = f'{{ git = "https://github.com/marmot-protocol/mdk.git", rev = "{rev}" }}'
    for crate, body in (
        ("marmot-agent", f"marmot-app = {dep}\ncgka-traits = {dep}\nserde = \"1\"\n"),
        ("marmot-agent-sim", f"marmot-app = {dep}\n"),
        ("marmot-agent-events", 'serde = "1"\n'),
    ):
        (root / "crates" / crate).mkdir(parents=True)
        (root / "crates" / crate / "Cargo.toml").write_text(f"[dependencies]\n{body}", encoding="utf-8")
    (root / "Cargo.toml").write_text(f"[workspace]\nmembers = []\n\n{patch}", encoding="utf-8")
    (root / "tools/odin").mkdir(parents=True)
    (root / "tools/odin/install.sh").write_text(f"#!/bin/sh\nversion={odin}\n", encoding="utf-8")


class BumpMdkTests(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = tempfile.TemporaryDirectory()
        self.root = Path(self.tmp.name)

    def tearDown(self) -> None:
        self.tmp.cleanup()

    def test_moves_every_crates_pin_and_nothing_else(self) -> None:
        make_repo(self.root)
        changed = bump_mdk.set_pin(self.root, NEW)
        self.assertEqual(sorted(changed), ["crates/marmot-agent-sim/Cargo.toml", "crates/marmot-agent/Cargo.toml"])
        self.assertEqual(bump_mdk.current_pin(self.root), NEW)
        core = (self.root / "crates/marmot-agent/Cargo.toml").read_text(encoding="utf-8")
        self.assertEqual(core.count(NEW), 2)
        self.assertIn('serde = "1"', core)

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

    def test_names_patch_entries_and_odin_release_that_moved_in_mdk(self) -> None:
        make_repo(self.root)
        same = bump_mdk.drift(self.root, f"[workspace]\n{PATCH}", "version=dev-2026-10\n")
        self.assertEqual(same, [])

        mdk_cargo = PATCH.replace("8f9c", "9e0d") + 'extra = { git = "https://example.invalid/x.git", rev = "1" }\n'
        found = bump_mdk.drift(self.root, mdk_cargo, "#!/bin/sh\nversion=dev-2026-12\n")
        self.assertEqual(len(found), 3, found)
        self.assertTrue(any("hax-lib-macros" in line for line in found))
        self.assertTrue(any("`extra`" in line for line in found))
        self.assertTrue(any("dev-2026-12" in line for line in found))

    def test_cli_apply_reports_json(self) -> None:
        make_repo(self.root)
        cargo = self.root / "mdk-Cargo.toml"
        cargo.write_text(PATCH, encoding="utf-8")
        odin = self.root / "mdk-install-odin.sh"
        odin.write_text("version=dev-2026-10\n", encoding="utf-8")
        code = bump_mdk.main(
            ["--root", str(self.root), "apply", "--rev", NEW, "--mdk-cargo", str(cargo), "--mdk-odin", str(odin), "--json"]
        )
        self.assertEqual(code, 0)
        self.assertEqual(bump_mdk.current_pin(self.root), NEW)

    def test_live_repository_pins_one_revision(self) -> None:
        self.assertRegex(bump_mdk.current_pin(bump_mdk.ROOT), r"^[0-9a-f]{40}$")


if __name__ == "__main__":
    unittest.main()
