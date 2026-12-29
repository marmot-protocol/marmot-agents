#!/usr/bin/env bash
# Build the ClawHub plugin archive with the version of OpenClaw used to validate it.
# Usage: tools/release/package_clawhub.sh <out folder>
set -euo pipefail
[ "$#" -eq 1 ] || { sed -n '3p' "$0" >&2; exit 2; }

root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd -P)
revision=$(git -C "$root" rev-parse --verify HEAD)
changes=$(git -C "$root" status --porcelain --untracked-files=all -- packages/openclaw LICENSE)
if [ -n "$changes" ]; then
    echo "Commit changes to packages/openclaw and LICENSE before building the ClawHub archive." >&2
    exit 1
fi
mkdir -p "$1"
out=$(cd "$1" && pwd -P)
host=$(openclaw --version | awk '$1 == "OpenClaw" { print $2 }')
if [[ ! $host =~ ^[0-9]{4}\.[0-9]{1,2}\.[0-9]{1,2}$ ]]; then
    echo "Expected a stable OpenClaw release, got: ${host:-unknown}" >&2
    exit 1
fi

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
echo "Building the ClawHub archive from $revision"
git -C "$root" archive "$revision:packages/openclaw" \
    src package.json package-lock.json openclaw.plugin.json tsconfig.json tsconfig.build.json | tar -xf - -C "$work"
git -C "$root" show "$revision:LICENSE" > "$work/LICENSE"
npm ci --prefix "$work" --ignore-scripts --no-fund --no-audit
npm run --prefix "$work" --silent build
node - "$work/package.json" "$host" <<'JS'
const fs = require("node:fs");
const [, , file, openclawVersion] = process.argv;
const pkg = JSON.parse(fs.readFileSync(file, "utf8"));
pkg.name = "@marmot-protocol/marmot-agent-openclaw";
delete pkg.private;
pkg.openclaw.build = { ...pkg.openclaw.build, openclawVersion };
fs.writeFileSync(file, JSON.stringify(pkg, null, 2) + "\n");
JS
npm pack "$work" --ignore-scripts --pack-destination "$out"
