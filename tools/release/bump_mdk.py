#!/usr/bin/env python3
"""Move the pinned MDK revision to MDK's newest release candidate (D-202).

`master` pins MDK's newest release candidate. `.github/workflows/mdk-rc-bump.yml` reads MDK's feed for
the repositories that use it (`rc/latest.json` on MDK's `rc-meta` branch) and runs this script:

    python3 tools/release/bump_mdk.py pin
        Print the MDK revision every crate pins (they must agree).
    python3 tools/release/bump_mdk.py apply --rev SHA --mdk-cargo FILE --mdk-odin FILE [--json]
        Point every crate's MDK dependencies at SHA, then compare MDK's `[patch.crates-io]` entries
        (FILE is MDK's Cargo.toml at SHA) and its Odin release (FILE is MDK's scripts/install-odin.sh
        at SHA) with this repository's, which move together with the revision. Prints what differs,
        for the pull request to name; it changes neither, since that needs a builder.

`Cargo.lock` is brought up to date by Cargo afterwards (`cargo metadata`), not here.
"""

from __future__ import annotations

import argparse
import json
import re
import sys
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
MDK_GIT = "https://github.com/marmot-protocol/mdk.git"
PIN_RE = re.compile(r'(git\s*=\s*"' + re.escape(MDK_GIT) + r'"\s*,\s*rev\s*=\s*")([0-9a-f]{40})(")')
ODIN_RE = re.compile(r"^version=(\S+)\s*$", re.MULTILINE)
SHA_RE = re.compile(r"^[0-9a-f]{40}$")


def pinned_files(root: Path) -> list[Path]:
    return sorted(p for p in (root / "crates").glob("*/Cargo.toml") if PIN_RE.search(p.read_text(encoding="utf-8")))


def current_pin(root: Path) -> str:
    revs = {m.group(2) for p in pinned_files(root) for m in PIN_RE.finditer(p.read_text(encoding="utf-8"))}
    if len(revs) != 1:
        raise ValueError(f"the crates pin {len(revs)} MDK revisions, expected one: {sorted(revs)}")
    return revs.pop()


def set_pin(root: Path, rev: str) -> list[str]:
    if not SHA_RE.fullmatch(rev):
        raise ValueError(f"{rev!r} is not a full commit SHA")
    changed = []
    for path in pinned_files(root):
        before = path.read_text(encoding="utf-8")
        after = PIN_RE.sub(lambda m: m.group(1) + rev + m.group(3), before)
        if after != before:
            path.write_text(after, encoding="utf-8")
            changed.append(str(path.relative_to(root)))
    return changed


def patch_entries(cargo_toml: str) -> dict[str, object]:
    return tomllib.loads(cargo_toml).get("patch", {}).get("crates-io", {})


def odin_version(install_sh: str) -> str | None:
    match = ODIN_RE.search(install_sh)
    return match.group(1) if match else None


def drift(root: Path, mdk_cargo: str, mdk_odin: str) -> list[str]:
    """What moves with MDK's revision and differs from MDK's at the new one."""
    found = []
    ours = patch_entries((root / "Cargo.toml").read_text(encoding="utf-8"))
    theirs = patch_entries(mdk_cargo)
    for name in sorted(set(ours) | set(theirs)):
        if ours.get(name) != theirs.get(name):
            found.append(
                f"`[patch.crates-io]` `{name}`: here {json.dumps(ours.get(name))}, MDK {json.dumps(theirs.get(name))}"
            )
    our_odin = odin_version((root / "tools/odin/install.sh").read_text(encoding="utf-8"))
    their_odin = odin_version(mdk_odin)
    if our_odin != their_odin:
        found.append(f"Odin release: here `{our_odin}`, MDK `{their_odin}` (tools/odin/install.sh and its checksums)")
    return found


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--root", type=Path, default=ROOT)
    sub = parser.add_subparsers(dest="command", required=True)
    sub.add_parser("pin")
    apply = sub.add_parser("apply")
    apply.add_argument("--rev", required=True)
    apply.add_argument("--mdk-cargo", type=Path, required=True)
    apply.add_argument("--mdk-odin", type=Path, required=True)
    apply.add_argument("--json", action="store_true")
    args = parser.parse_args(argv)
    root = args.root.resolve()
    try:
        if args.command == "pin":
            print(current_pin(root))
            return 0
        before = current_pin(root)
        changed = set_pin(root, args.rev)
        found = drift(root, args.mdk_cargo.read_text(encoding="utf-8"), args.mdk_odin.read_text(encoding="utf-8"))
    except (OSError, ValueError, tomllib.TOMLDecodeError) as exc:
        print(f"bump-mdk: ERROR: {exc}", file=sys.stderr)
        return 1
    result = {"from": before, "to": args.rev, "changed": changed, "drift": found}
    if args.json:
        print(json.dumps(result, indent=2))
    else:
        print(f"MDK {before[:8]} -> {args.rev[:8]} in {len(changed)} file(s)")
        for line in found:
            print(f"differs: {line}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
