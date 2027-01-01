#!/usr/bin/env python3
"""Move the pinned MDK revision to MDK's newest release candidate (D-202).

`master` pins MDK's newest release candidate. `.github/workflows/mdk-rc-bump.yml` reads MDK's feed for
the repositories that use it (`rc/latest.json` on MDK's `rc-meta` branch) and runs this script:

    python3 tools/release/bump_mdk.py pin
        Print the MDK revision every crate pins (they must agree).
    python3 tools/release/bump_mdk.py apply --rev SHA --mdk-cargo FILE [--json]
        Point every crate's MDK dependencies at SHA, then compare what this repository copies from
        MDK's Cargo.toml (FILE is that file at SHA) and what moves together with the revision: the
        `[patch.crates-io]` entries, and how test builds treat dependencies
        (`[profile.dev.package]`). Prints what differs, for the pull request to name; it changes
        nothing in Cargo.toml, since that needs a builder.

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
SHA_RE = re.compile(r"^[0-9a-f]{40}$")


def pinned_files(root: Path) -> list[Path]:
    candidates = [root / "Cargo.toml", *sorted((root / "crates").glob("*/Cargo.toml"))]
    return [p for p in candidates if p.is_file() and PIN_RE.search(p.read_text(encoding="utf-8"))]


def current_pin(root: Path) -> str:
    revs = {m.group(2) for p in pinned_files(root) for m in PIN_RE.finditer(p.read_text(encoding="utf-8"))}
    if len(revs) != 1:
        raise ValueError(f"the manifests pin {len(revs)} MDK revisions, expected one: {sorted(revs)}")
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


def own_crates(mdk_cargo: str) -> set[str]:
    """The names of MDK's own crates."""
    dependencies = tomllib.loads(mdk_cargo).get("workspace", {}).get("dependencies", {})
    return {name for name, given in dependencies.items() if isinstance(given, dict) and "path" in given}


def copied(cargo_toml: str, own: set[str]) -> dict[str, dict[str, object]]:
    """The entries of a workspace's Cargo.toml that this repository copies from MDK's, by table.

    Settings for MDK's `own` crates are left out: MDK builds them as its workspace and this
    repository as dependencies, so each has its own.
    """
    cargo = tomllib.loads(cargo_toml)
    packages = cargo.get("profile", {}).get("dev", {}).get("package", {})
    return {
        "patch.crates-io": cargo.get("patch", {}).get("crates-io", {}),
        "profile.dev.package": {name: entry for name, entry in packages.items() if name not in own},
    }


def drift(root: Path, mdk_cargo: str) -> list[str]:
    """What moves with MDK's revision and differs from MDK's at the new one."""
    found = []
    own = own_crates(mdk_cargo)
    ours = copied((root / "Cargo.toml").read_text(encoding="utf-8"), own)
    theirs = copied(mdk_cargo, own)
    pin = current_pin(root)
    for table in ours:
        for name in sorted(set(ours[table]) | set(theirs[table])):
            here, there = ours[table].get(name), theirs[table].get(name)
            expected = (
                {"git": MDK_GIT, "rev": pin}
                if table == "patch.crates-io" and isinstance(there, dict) and set(there) == {"path"}
                else there
            )
            if here != expected:
                found.append(f"`[{table}]` `{name}`: here {json.dumps(here)}, MDK {json.dumps(there)}")
    return found


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--root", type=Path, default=ROOT)
    sub = parser.add_subparsers(dest="command", required=True)
    sub.add_parser("pin")
    apply = sub.add_parser("apply")
    apply.add_argument("--rev", required=True)
    apply.add_argument("--mdk-cargo", type=Path, required=True)
    apply.add_argument("--json", action="store_true")
    args = parser.parse_args(argv)
    root = args.root.resolve()
    try:
        if args.command == "pin":
            print(current_pin(root))
            return 0
        before = current_pin(root)
        changed = set_pin(root, args.rev)
        found = drift(root, args.mdk_cargo.read_text(encoding="utf-8"))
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
