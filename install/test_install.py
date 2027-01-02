"""Tests for the install scripts in this folder (D-091).

    python3 -m unittest discover -s install -p 'test_*.py'

Each script runs against a throwaway HOME, with stand-ins for the programs it calls (the harnesses,
systemctl, launchctl, docker, npm and node) on PATH, so nothing on the machine running the tests is
installed, started or changed. The stand-ins for OpenClaw and Hermes keep their settings in files in
that HOME, as the real ones do, and do what the installers ask of them: add a plugin, set and unset a
setting. A move from today's connectors' plugins is also stopped at each step it takes (Interrupted), and so is
an upgrade of the core and its support files (Upgrade).
A stand-in marmot-agent plays the core; the download test serves a release from a folder, packaged by
tools/release/package.sh. The OpenClaw installer reads JSON with node, so its tests use the node on
the PATH the tests run with, and are skipped without one.
"""

import fcntl
import hashlib
import json
import os
import re
import shlex
import shutil
import signal
import stat
import subprocess
import tempfile
import time
import tomllib
import unittest
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent
HARNESSES = ["codex", "claude-code", "opencode", "goose", "cursor", "antigravity", "pi", "openclaw", "hermes"]
# A connector of ours, as a service beside the core's.
SOCKET = {"claude-code"}
# Our plugin, in the person's own gateway.
PLUGIN = {"openclaw", "hermes"}
# What may run in a container instead, with --container.
CONTAINER = {"goose", "pi"}
# Each harness's program, as the stand-ins on PATH provide it.
PROGRAMS = ("codex", "opencode", "cursor-agent", "agy", "goose", "pi", "openclaw", "hermes")
REAL_NODE = shutil.which("node")
OWNER = "ab" * 32
AGENT_KEY = "cd" * 32
# NIP-19's own example.
NPUB = "npub10elfcs4fr0l0r8af98jlmgdh9c8tcxjvz9qkw038js35mp4dma8qzvjptg"
NPUB_HEX = "7e7e9c42a91bfef19fa929e5fda1b72e0ebc1a4c1141673e2794234d86addf4e"
BECH32 = "qpzry9x8gf2tvdw0s3jn54khce6mua7l"


def npub_with(data: list) -> str:
    """An npub of the 52 five-bit values given, with its BIP-173 checksum, whatever they hold."""
    def polymod(values):
        chk = 1
        for v in values:
            top = chk >> 25
            chk = (chk & 0x1ffffff) << 5 ^ v
            for i, g in enumerate((0x3b6a57b2, 0x26508e6d, 0x1ea119fa, 0x3d4233dd, 0x2a1462b3)):
                chk ^= g if (top >> i) & 1 else 0
        return chk
    hrp = [ord(c) >> 5 for c in "npub"] + [0] + [ord(c) & 31 for c in "npub"]
    sum_ = polymod(hrp + data + [0] * 6) ^ 1
    return "npub1" + "".join(BECH32[v] for v in data + [(sum_ >> 5 * (5 - i)) & 31 for i in range(6)])
SYSTEM_PATH = "/usr/bin:/bin"
# A model endpoint and a model, which a harness in a container needs and has no default for (D-100).
MODEL = ["--model-url", "https://models.example/v1", "--model", "some/model"]


def fake_core(version="", stores="", says="") -> str:
    """A stand-in marmot-agent. Asked for its version, it says which it is and the stores it opens (D-226), for
    which it needs a temporary folder. One given a version alone fails at the stores, as on a full disk. One given
    neither is from before that command: it says how it is used. `says` is what it does instead, in shell."""
    stores = f"[ -w \"${{TMPDIR:-/tmp}}\" ] && echo 'stores {stores}'" if stores else "false"
    says = says or (f"echo 'marmot-agent {version}'; {stores}; exit" if version
                    else "echo 'usage: marmot-agent init|run|groups <settings.toml>' >&2; exit 2")
    return f"""#!/bin/sh
case $1 in
    version) {says} ;;
    key)
        case $2 in
            {NPUB}) echo {NPUB_HEX} ;;
            *) exit 1 ;;
        esac
        exit 0
        ;;
esac
echo "marmot-agent $*" >> "$FAKE_LOG"
case $1 in
    init) home=$(sed -n 's/^home = "\\(.*\\)"$/\\1/p' "$2"); mkdir -p "$home"; echo {AGENT_KEY} ;;
    run) echo "with MODEL_BASE_URL=${{MODEL_BASE_URL:-}}" >> "$FAKE_LOG" ;;
esac
"""


FAKE_CORE = fake_core("0.2.0-rc.12 (commit 11111111, MDK 22222222)", "268 9 7")
# An older core, which the upgrade tests install first.
OLDER_CORE = fake_core("0.2.0-rc.11 (commit 33333333, MDK 44444444)", "268 8 7") + "# an older core\n"
# A service that starts says it is ready as its launcher asks it to (MARMOT_AGENT_READY_FILE, D-178), unless
# FAKE_NOT_READY names its launcher: "start", the core's, or "connector". A systemctl that succeeds is a core
# that said it is ready, as its unit is Type=notify; on macOS the core makes the file too.
FAKE_READY = r"""
ready() {
    [ -f "$1" ] || return 0
    case " ${FAKE_NOT_READY:-} " in *" $(basename "$1") "*) return 0 ;; esac
    line=$(grep '^export MARMOT_AGENT_READY_FILE=' "$1") || return 0
    (eval "$line" && : >"$MARMOT_AGENT_READY_FILE")
}
case "$(basename "$0") $1 $2" in
    "systemctl --user restart" | "systemctl --user start")
        for unit; do
            file="$HOME/.config/systemd/user/$unit"
            [ -f "$file" ] && ready "$(sed -n 's/^ExecStart="\(.*\)"$/\1/p' "$file")"
        done ;;
    "launchctl bootstrap "*) ready "$(sed -n 's|^        <string>\(.*\)</string>$|\1|p' "$3" | head -n 1)" ;;
esac
exit 0
"""
# What systemd and launchd keep of a service, in the file `services` beside FAKE_LOG, a line each: "enabled" and
# the unit, which systemd starts at login (launchd starts what is in LaunchAgents), and "running" and the unit or
# label, from its start until it is stopped. One whose start failed runs too: both start it again and again
# (Restart=always, KeepAlive). A unit's state is FAKE_ACTIVE's, if it says one. Any other command that FAKE_FAIL
# names changes nothing here.
FAKE_SERVICES = r"""
services="$(dirname "$FAKE_LOG")/services"
call="$(basename "$0") $*"
has() { grep -qxF "$1" "$services" 2>/dev/null; }
keep() { has "$1" || echo "$1" >>"$services"; }
drop() { ! has "$1" || { grep -vxF "$1" "$services" >"$services.new"; mv "$services.new" "$services"; }; }
for last; do :; done
case "$call" in "systemctl --user start "* | "systemctl --user restart "*)
    for unit; do case $unit in *.service) keep "running $unit" ;; esac; done ;;
esac
if [ -z "${FAKE_FAIL:-}" ] || [ "${call#"$FAKE_FAIL"}" = "$call" ]; then case "$call" in
    "systemctl --user show "*)
        if has "running $last"; then echo "${FAKE_ACTIVE:-active}"; else echo "${FAKE_ACTIVE:-inactive}"; fi
        exit 0 ;;
    "systemctl --user is-active "*) if has "running $last"; then exit 0; else exit 3; fi ;;
    "systemctl --user is-enabled "*) if has "enabled $last"; then echo enabled; exit 0; fi; echo disabled; exit 1 ;;
    "systemctl --user enable "*) for unit; do case $unit in *.service) keep "enabled $unit" ;; esac; done ;;
    "systemctl --user disable "*)
        for unit; do drop "enabled $unit"; case "$call" in *" --now "*) drop "running $unit" ;; esac; done ;;
    "systemctl --user stop "*) for unit; do drop "running $unit"; done ;;
    "launchctl bootstrap "*) keep "running $(basename "$last" .plist)" ;;
    "launchctl bootout "*) drop "running ${last##*/}" ;;
    "launchctl print "*) if has "running ${last##*/}"; then exit 0; else exit 113; fi ;;
esac; fi
"""
# A stand-in fails a command that starts as FAKE_FAIL says, such as "systemctl --user restart". One that
# starts as FAKE_PAUSE says makes the file FAKE_PAUSE_AT.reached, then waits until FAKE_PAUSE_AT is there.
FAKE_LOGGER = """#!/bin/sh
echo "$(basename "$0") $*" >> "$FAKE_LOG"
""" + FAKE_SERVICES + """
if [ -n "${FAKE_FAIL:-}" ]; then case "$(basename "$0") $*" in "$FAKE_FAIL"*) echo "failing, as asked" >&2; exit 1 ;; esac; fi
if [ -n "${FAKE_PAUSE:-}" ]; then case "$(basename "$0") $*" in "$FAKE_PAUSE"*)
    : >"$FAKE_PAUSE_AT.reached"
    n=0; while [ ! -e "$FAKE_PAUSE_AT" ] && [ "$n" -lt 1200 ]; do sleep 0.05; n=$((n + 1)); done ;;
esac; fi
""" + FAKE_READY
# A stand-in for docker that keeps its images' tags, in docker-tags beside FAKE_LOG, and its images, in
# docker-images: each build makes a new image. An image a tag no longer names is kept, as docker keeps it
# (dangling), and may be tagged again by its id; `rmi` of its last tag removes it. It says nothing of the
# containers it does not run. A command that starts as FAKE_DOCKER_FAIL says fails as one does when docker
# cannot be reached, such as "image inspect".
FAKE_DOCKER = r'''#!/usr/bin/env python3
import json, os, sys
from pathlib import Path

args = sys.argv[1:]
with open(os.environ["FAKE_LOG"], "a") as log:
    log.write("docker " + " ".join(args) + "\n")
if os.environ.get("FAKE_DOCKER_FAIL") and " ".join(args).startswith(os.environ["FAKE_DOCKER_FAIL"]):
    sys.exit("Cannot connect to the Docker daemon at unix:///var/run/docker.sock. Is the docker daemon running?")
store = Path(os.environ["FAKE_LOG"]).parent / "docker-tags"
kept = Path(os.environ["FAKE_LOG"]).parent / "docker-images"
tags = json.loads(store.read_text()) if store.exists() else {}
images = json.loads(kept.read_text()) if kept.exists() else sorted(set(tags.values()))


def name(tag):
    return tag if ":" in tag.rsplit("/", 1)[-1] else tag + ":latest"


if args[:1] == ["build"]:
    built = 1 + max([int(i.split(":")[1]) for i in images] + [0])
    tags[name(args[args.index("-t") + 1])] = f"image:{built}"
    images.append(f"image:{built}")
elif args[:1] == ["tag"]:
    source = tags.get(name(args[1])) or (args[1] if args[1] in images else None)
    tags[name(args[2])] = source or sys.exit(f"Error: No such image: {args[1]}")
elif args[:2] == ["image", "inspect"]:
    print(tags.get(name(args[-1])) or sys.exit(f"Error: No such image: {args[-1]}"))
elif args[:2] == ["image", "ls"]:
    # With --quiet and a reference: the image it names, if any.
    if name(args[-1]) in tags:
        print(tags[name(args[-1])])
elif args[:1] == ["rmi"]:
    for tag in args[1:]:
        image = tags.pop(name(tag), None) or sys.exit(f"Error: No such image: {tag}")
        if image not in tags.values():
            images.remove(image)
elif args[:1] == ["run"]:
    takes_value = {"--name", "--label", "--cidfile", "--user", "--log-driver", "--mount", "-v", "-w", "-e"}
    no_value = {"--rm", "-i"}
    i = 1
    while i < len(args) and args[i].startswith("-"):
        flag = args[i]
        opt = flag.split("=", 1)[0]
        if opt in takes_value:
            i += 1 if "=" in flag else 2
        elif flag in no_value:
            i += 1
        else:
            sys.exit(f"Error: docker run stand-in does not recognise flag: {flag}")
    ref = args[i] if i < len(args) else sys.exit("Error: docker run missing image")
    resolved = tags.get(name(ref)) or sys.exit(f"Error: No such image: {ref}")
    runs = Path(os.environ["FAKE_LOG"]).parent / "docker-runs"
    with runs.open("a") as out:
        out.write(f"{ref}\t{resolved}\n")
    if os.environ.get("FAKE_DOCKER_RUN_FAIL") == resolved:
        sys.exit(f"the docker stand-in fails run for {resolved}, as asked")
store.write_text(json.dumps(tags))
kept.write_text(json.dumps(images))
'''
# npm ci makes the packages it installs, and npm pack the archive, as the real one does.
FAKE_NPM = """#!/bin/sh
echo "npm $*" >> "$FAKE_LOG"
if [ -n "${FAKE_FAIL:-}" ]; then case "npm $*" in "$FAKE_FAIL"*) echo "failing, as asked" >&2; exit 1 ;; esac; fi
command=$1 prefix=.
while [ $# -gt 0 ]; do [ "$1" = --prefix ] && prefix=$2; shift; done
case $command in
    ci) mkdir -p "$prefix/node_modules/a-package" ;;
    pack) echo "a packed plugin" > marmot-agent-openclaw-0.0.0.tgz ;;
esac
"""
# A script node runs is run by the real one, where there is one.
FAKE_NODE = f"""#!/bin/sh
[ "$1" = -p ] && {{ echo "${{FAKE_NODE_MAJOR:-24}}"; exit 0; }}
[ "$1" = -e ] && exec "{REAL_NODE or 'false'}" "$@"
echo "node $*" >> "$FAKE_LOG"
"""
# Pi and Goose say their version, as Pi 1.6.0 and Goose 1.59.2 print it, and are not run otherwise.
FAKE_VERSIONED = """#!/bin/sh
[ "$1" = --version ] && {{ echo "${{FAKE_VERSION:-{version}}}"; exit 0; }}
echo "$(basename "$0") $*" >> "$FAKE_LOG"
"""
FAKE_OPENCLAW = r'''#!/usr/bin/env python3
"""A stand-in for `openclaw`: the commands the installer runs, on a JSON file as OpenClaw keeps it."""
import json, os, shutil, signal, sys
from pathlib import Path

args = sys.argv[1:]
profile = os.environ.get("OPENCLAW_PROFILE", "default")
state = Path(os.environ.get("OPENCLAW_STATE_DIR") or Path(os.environ.get("OPENCLAW_HOME") or os.environ["HOME"]) / (
    ".openclaw" if profile == "default" else f".openclaw-{profile}"))
config = state / "openclaw.json"
plugin = state / "extensions" / "marmot"


def load():
    return json.loads(config.read_text()) if config.exists() else {}


def save(c):
    state.mkdir(parents=True, exist_ok=True)
    config.write_text(json.dumps(c, indent=2) + "\n")


def note():
    with open(os.environ["FAKE_LOG"], "a") as log:
        log.write("openclaw " + " ".join(args) + "\n")


def walk(c, path, make=False):
    *parents, last = path.split(".")
    for p in parents:
        if p not in c:
            if not make:
                return None, last
            c[p] = {}
        c = c[p]
    return c, last


def valid():
    """OpenClaw checks the whole of its settings before it reads or changes one: here the gateway's port, and the
    marmot channel against the schema of the plugin installed, ours (packages/openclaw/openclaw.plugin.json)
    taking only these. Of the commands the installer runs, only `config file` and `agents bindings` work without
    (as OpenClaw 2026.11.5 does)."""
    if not isinstance(load().get("gateway", {}).get("port", 0), int):
        sys.exit("OpenClaw config is invalid: gateway.port: Invalid input: expected number, received string")
    ours = plugin / "package.json"
    if ours.is_file() and json.loads(ours.read_text()).get("name") in (
        "marmot-agent-openclaw", "@marmot-protocol/marmot-agent-openclaw",
    ):
        extra = set(load().get("channels", {}).get("marmot", {})) - {"enabled", "home"}
        if extra:
            sys.exit("OpenClaw config is invalid: channels.marmot: invalid config for plugin marmot: "
                     f"must not have additional properties: {sorted(extra)}")


def fail():
    """A command made to fail, as FAKE_OPENCLAW_FAIL names it by its first words."""
    want = os.environ.get("FAKE_OPENCLAW_FAIL", "").split()
    if want and args[:len(want)] == want:
        # OpenClaw says why on its output, and for some settings it finds wrong it advises this.
        print("Run: openclaw config unset gateway.tailscale.preserveFunnel")
        sys.exit(f"the openclaw stand-in fails {' '.join(want)}, as asked")


if args == ["--version"]:
    print(f"OpenClaw {os.environ.get('FAKE_OPENCLAW_VERSION', '2026.11.5')} (e13cf15)")
elif args[:2] == ["config", "file"]:
    print(config)
elif args[:2] == ["config", "get"]:
    valid()
    fail()
    c, last = walk(load(), args[2])
    if c is None or last not in c:
        print(json.dumps({"ok": False, "error": {"message": f"Config path is valid but unset: {args[2]}"}}, indent=2))
        sys.exit(1)
    value = c[last]
    print(json.dumps(value, indent=2) if "--json" in args or not isinstance(value, str) else value)
elif args[:2] == ["config", "set"]:
    note()
    valid()
    fail()
    c = load()
    parent, last = walk(c, args[2], make=True)
    # It writes nothing over a value that is not the one the caller says it read.
    expected = args[args.index("--expect-current-json") + 1] if "--expect-current-json" in args else None
    if "--expect-current-absent" in args and last in parent or expected and parent.get(last) != json.loads(expected):
        sys.exit(f"{args[2]} is not as expected")
    parent[last] = json.loads(args[3]) if "--strict-json" in args else args[3]
    save(c)
    if os.environ.get("FAKE_OPENCLAW_KILL_AFTER") == f"config set {args[2]}":
        # The installer killed outright once this command has done its work.
        os.kill(os.getppid(), signal.SIGKILL)
elif args[:2] == ["config", "unset"]:
    note()
    valid()
    fail()
    c = load()
    parent, last = walk(c, args[2])
    if parent is None or last not in parent:
        sys.exit(1)
    del parent[last]
    save(c)
    if os.environ.get("FAKE_OPENCLAW_NOT_APPLIED") == " ".join(args):
        sys.exit("config.patch persisted but was not applied to the active Gateway (failed)")
elif args[:2] == ["agents", "list"] and "--json" in args:
    valid()
    # Each agent with its workspace, resolved as OpenClaw resolves it, and whether it takes what no
    # binding routes: the one agent, or the system agent.
    agents = load().get("agents", {})
    defaults = agents.get("defaults", {})
    entries = agents.get("entries") or {"main": {}}
    system = (defaults.get("systemAgent") or {}).get("agentId")
    first = system or ("main" if "main" in entries else next(iter(entries)))
    out = []
    for agent, entry in entries.items():
        workspace = (entry or {}).get("workspace")
        if not workspace and agent == first:
            workspace = defaults.get("workspace") or str(state / "workspace")
        elif not workspace:
            workspace = f"{defaults['workspace']}/{agent}" if defaults.get("workspace") else str(state / f"workspace-{agent}")
        out.append({"id": agent, "workspace": os.path.expanduser(workspace), "agentDir": str(state / "agents" / agent / "agent"),
                    "isDefault": len(entries) == 1 or agent == system})
    print(json.dumps(out, indent=2))
elif args[:2] == ["agents", "bindings"] and "--json" in args:
    print(json.dumps(load().get("bindings", []), indent=2))
elif args[:2] == ["plugins", "install"]:
    # Installing enables the plugin, but not one that is switched off. A failed one may have taken the old one out.
    note()
    valid()
    shutil.rmtree(plugin, ignore_errors=True)
    fail()
    plugin.mkdir(parents=True)
    (plugin / "package.json").write_text(json.dumps({"name": "marmot-agent-openclaw"}))
    shutil.copy(args[-1], plugin / "packed.tgz")
    c = load()
    c.setdefault("plugins", {}).setdefault("entries", {}).setdefault("marmot", {}).setdefault("enabled", True)
    save(c)
elif args[:2] == ["plugins", "enable"]:
    note()
    valid()
    fail()
    if not plugin.is_dir():
        sys.exit("Plugin not found: marmot")
    c = load()
    c["plugins"]["entries"]["marmot"]["enabled"] = True
    save(c)
elif args[:2] == ["plugins", "inspect"]:
    # One found in a folder of plugins.load.paths wins, and has no install record.
    valid()
    fail()
    if os.environ.get("FAKE_OPENCLAW_MALFORMED_INSPECT"):
        print("not JSON")
        sys.exit(0)
    found = [f for f in load().get("plugins", {}).get("load", {}).get("paths", []) if Path(f, "package.json").is_file()]
    if found:
        print(json.dumps({"plugin": {"id": "marmot", "rootDir": found[0], "source": found[0] + "/dist/index.js"}}))
    elif plugin.is_dir():
        record = {"source": "archive", "installPath": str(plugin)}
        registry_record = state / "marmot-clawhub-install.json"
        if registry_record.is_file():
            record.update(json.loads(registry_record.read_text()))
        print(json.dumps({"plugin": {"id": "marmot", "rootDir": str(plugin)}, "install": record}))
    else:
        print(json.dumps({"ok": False, "error": {"type": "cli_error", "message": "Plugin not found: marmot."}}))
        sys.exit(1)
elif args[:2] == ["plugins", "uninstall"]:
    note()
    fail()
    shutil.rmtree(plugin, ignore_errors=True)
    c = load()
    c.get("channels", {}).pop("marmot", None)
    c.setdefault("plugins", {}).setdefault("entries", {})["marmot"] = {"enabled": False}
    save(c)
else:
    sys.exit(f"the openclaw stand-in does not know: {args}")
'''
FAKE_HERMES = r'''#!/usr/bin/env python3
"""A stand-in for `hermes`: the commands the installer runs. Its config.yaml is JSON, which is YAML."""
import json, os, signal, sys, time
from pathlib import Path

args = sys.argv[1:]
home = Path(os.environ.get("HERMES_HOME") or Path(os.environ["HOME"]) / ".hermes")
config = home / "config.yaml"
env = home / ".env"


def load():
    return json.loads(config.read_text()) if config.exists() else {}


def save(c):
    home.mkdir(parents=True, exist_ok=True)
    config.write_text(json.dumps(c, indent=2) + "\n")


def lines():
    return env.read_text().splitlines() if env.exists() else []


def env_key(line):
    """The key of a .env line, which may start with export and have spaces around the =."""
    left = line.split("=", 1)[0].strip()
    return left[len("export "):].strip() if left.startswith("export ") else left


def note():
    """Logs a command that changes something, then fails it if FAKE_HERMES_FAIL names it by its first words."""
    with open(os.environ["FAKE_LOG"], "a") as log:
        log.write("hermes " + " ".join(args) + "\n")
    want = os.environ.get("FAKE_HERMES_FAIL", "").split()
    if want and args[:len(want)] == want:
        sys.exit(f"the hermes stand-in fails {' '.join(want)}, as asked")


def walk(c, path, make=False):
    *parents, last = path.split(".")
    for p in parents:
        if p not in c:
            if not make:
                return None, last
            c[p] = {}
        c = c[p]
    return c, last


if args == ["--version"]:
    print(f"Hermes Agent v{os.environ.get('FAKE_HERMES_VERSION', '0.23.2')} (2026.9.24) · stable")
elif args[:2] == ["config", "path"]:
    if os.environ.get("FAKE_HERMES_FAIL") == "config path":
        sys.exit("the hermes stand-in fails config path, as asked")
    print(config)
elif args[:2] == ["config", "env-path"]:
    print(env)
elif args[:2] == ["config", "get"]:
    key = args[2]
    if key.isupper():
        found = [l.split("=", 1)[1].strip() for l in lines() if "=" in l and env_key(l) == key]
        if not found and key not in os.environ:
            sys.exit(f"Config key not set: {key}")
        print((found or [os.environ.get(key)])[-1])
    else:
        c, last = walk(load(), key)
        value = c.get(last, "") if c is not None else ""
        print(str(value).lower() if isinstance(value, bool) else value)
    if os.environ.get("FAKE_HERMES_PAUSE_AFTER") == f"config get {key}":
        # The installer held up once it has read this, as FAKE_PAUSE holds up the other stand-ins.
        sys.stdout.flush()
        at = Path(os.environ["FAKE_PAUSE_AT"])
        Path(f"{at}.reached").touch()
        for _ in range(1200):
            if at.exists():
                break
            time.sleep(0.05)
elif args[:2] == ["config", "set"]:
    note()
    key, value = args[2], args[3]
    if key.isupper():
        home.mkdir(parents=True, exist_ok=True)
        env.write_text("".join(l + "\n" for l in lines() if env_key(l) != key) + f"{key}={value}\n")
    else:
        c = load()
        parent, last = walk(c, key, make=True)
        parent[last] = {"true": True, "false": False}.get(value, value)
        save(c)
    if os.environ.get("FAKE_HERMES_KILL_AFTER") == f"config set {key}":
        # The installer killed outright once this command has done its work.
        os.kill(os.getppid(), signal.SIGKILL)
elif args[:2] == ["config", "unset"]:
    note()
    key = args[2]
    if key.isupper():
        env.write_text("".join(l + "\n" for l in lines() if env_key(l) != key))
    else:
        c = load()
        parent, last = walk(c, key)
        if parent is not None:
            parent.pop(last, None)
        save(c)
elif args[:2] in (["plugins", "enable"], ["plugins", "disable"]):
    note()
    if os.environ.get("FAKE_HERMES_KILL") == " ".join(args[:2]):
        # The installer killed outright as it waits on this command.
        os.kill(os.getppid(), signal.SIGKILL)
        sys.exit(1)
    if not (home / "plugins" / args[2] / "plugin.yaml").is_file():
        sys.exit(f"no plugin {args[2]}")
    c = load()
    plugins = c.setdefault("plugins", {"enabled": [], "disabled": []})
    on, off = ("enabled", "disabled") if args[1] == "enable" else ("disabled", "enabled")
    plugins[off] = [p for p in plugins.get(off, []) if p != args[2]]
    plugins[on] = sorted(set(plugins.get(on, [])) | {args[2]})
    save(c)
else:
    sys.exit(f"the hermes stand-in does not know: {args}")
'''

# What a move to our plugin changes in each gateway's folder in HOME, which going back puts back.
CHANGED = {"hermes": (".hermes", ("config.yaml", ".env", "plugins/marmot")),
           "openclaw": (".openclaw", ("openclaw.json", "extensions/marmot"))}
# An mv that cannot exchange two folders, as on macOS or before GNU coreutils 9.5.
MV_WITHOUT_EXCHANGE = f"""#!/bin/sh
for a; do [ "$a" = --exchange ] && {{ echo "mv: unrecognized option '--exchange'" >&2; exit 1; }}; done
exec {shutil.which("mv", path=SYSTEM_PATH)} "$@"
"""
MV_EXCHANGES = "--exchange" in subprocess.run(["mv", "--help"], capture_output=True, text=True,
                                              env={"PATH": SYSTEM_PATH}).stdout

# A systemctl that, as it starts or restarts an agent's unit, plays the core opening the agent's store, as
# MDK does: the store, in accounts/agent in the home the agent's settings name, is made the core's own
# generation (session.sqlite and its -wal file say which), forward only. An older core finds a newer store refused: noted in FAKE_LOG.refused, and
# the store left as it is. Otherwise it is FAKE_LOGGER, paused before the core starts and failed after, as
# when a connector's unit fails beside it.
FAKE_SYSTEMCTL_STORE = """#!/bin/sh
echo "$(basename "$0") $*" >> "$FAKE_LOG"
""" + FAKE_SERVICES + """
if [ -n "${FAKE_PAUSE:-}" ]; then case "$(basename "$0") $*" in "$FAKE_PAUSE"*)
    : >"$FAKE_PAUSE_AT.reached"
    n=0; while [ ! -e "$FAKE_PAUSE_AT" ] && [ "$n" -lt 1200 ]; do sleep 0.05; n=$((n + 1)); done ;;
esac; fi
case "$2" in restart | start)
    core="$HOME/.local/bin/marmot-agent"
    if grep -q '^# an older core' "$core"; then made=older; else made=new; fi
    for unit; do
        case $unit in marmot-agent-*-connector.service | -*) continue ;; marmot-agent-*.service) ;; *) continue ;; esac
        name=${unit#marmot-agent-}
        home=$(sed -n 's/^home = "\\(.*\\)"$/\\1/p' "$HOME/.local/share/marmot-agent/agents/${name%.service}/settings.toml")
        store="$home/accounts/agent"
        [ -d "$store" ] || continue
        if [ "$made" = older ] && [ "$(cat "$store/session.sqlite" 2>/dev/null)" = new ]; then
            echo "the older core cannot open the store of ${name%.service}" >>"$FAKE_LOG.refused"
            continue
        fi
        echo "$made" >"$store/session.sqlite"
        echo "$made" >"$store/session.sqlite-wal"
    done ;;
esac
if [ -n "${FAKE_FAIL:-}" ]; then case "$(basename "$0") $*" in "$FAKE_FAIL"*) echo "failing, as asked" >&2; exit 1 ;; esac; fi
""" + FAKE_READY

# Runs the install script named after it, as `bash script` does, and sends STOP_SIGNAL to the script's
# process group as it comes to step STOP_AT. A step is a call of act or put, through which the scripts
# change things, or an rm, cp or mv they run outside one: counted as each is entered, so once, in the
# subshell of a pipeline that runs it. The count is kept in the file STOP_COUNT, as a subshell counts
# too; with STOP_AT 0 it only counts. No hook in the scripts themselves: bash's DEBUG trap, which -T
# hands to functions and subshells.
STOPPED = r"""set -T
trap 'case ${FUNCNAME[0]:-}:$BASH_COMMAND in
    act:act\ * | put:put\ *) step=1 ;;
    *:rm\ * | *:cp\ * | *:mv\ *) case " ${FUNCNAME[*]:-} " in *" act "* | *" put "*) step=0 ;; *) step=1 ;; esac ;;
    *) step=0 ;;
esac
if [ "$step" = 1 ]; then
    read -r n <"$STOP_COUNT"; n=$((n + 1)); echo "$n" >"$STOP_COUNT"
    if [ "$n" = "$STOP_AT" ]; then kill -s "$STOP_SIGNAL" 0; fi
fi' DEBUG
. "$0" "$@"
"""


def mode(path: Path) -> int:
    return stat.S_IMODE(path.stat().st_mode)


class Machine:
    """A throwaway HOME and a PATH of stand-ins."""

    def __init__(self, test: unittest.TestCase, programs=PROGRAMS):
        self.dir = Path(tempfile.mkdtemp(prefix="marmot-install-"))
        test.addCleanup(shutil.rmtree, self.dir, True)
        self.home = self.dir / "home"
        self.home.mkdir()
        self.bin = self.dir / "bin"
        self.bin.mkdir()
        self.log = self.dir / "calls.log"
        self.log.touch()
        self.steps = self.dir / "steps"
        self.core = self.dir / "marmot-agent"
        self.write(self.core, FAKE_CORE)
        for name in ("systemctl", "launchctl", "docker", *programs):
            self.write(self.bin / name, FAKE_LOGGER)
        stand_ins = {"goose": FAKE_VERSIONED.format(version=" 1.59.2"), "pi": FAKE_VERSIONED.format(version="1.6.0"),
                     "agy": FAKE_VERSIONED.format(version="1.5.18"),
                     "openclaw": FAKE_OPENCLAW, "hermes": FAKE_HERMES}
        for name in programs:
            if name in stand_ins:
                self.write(self.bin / name, stand_ins[name])
        self.write(self.bin / "npm", FAKE_NPM)
        self.write(self.bin / "node", FAKE_NODE)
        self.key = self.dir / "model.key"
        self.key.write_text("not a real key\n")
        self.key.chmod(0o600)
        # Claude Code's stored sign-in, as `claude` keeps it on Linux after /login.
        self.claude = self.home / ".claude"
        self.claude.mkdir()
        (self.claude / ".credentials.json").write_text("{}")
        self.data = self.home / ".local/share/marmot-agent"
        self.units = self.home / ".config/systemd/user"

    @staticmethod
    def write(path: Path, text: str) -> None:
        path.write_text(text)
        path.chmod(0o755)

    def run(self, harness: str, *args: str, env=None, check=True, stop=None, here=HERE) -> subprocess.CompletedProcess:
        """Runs an install script, from this folder or another; with stop, a signal and a step (see
        STOPPED), stops it there."""
        environment = {
            "HOME": str(self.home),
            "PATH": f"{self.bin}:{SYSTEM_PATH}",
            "FAKE_LOG": str(self.log),
            "LANG": "C",
        }
        environment.update(env or {})
        script = ["bash", str(here / f"{harness}.sh")]
        if stop is not None:
            signal, step = stop
            self.steps.write_text("0\n")
            environment.update({"STOP_SIGNAL": signal, "STOP_AT": str(step), "STOP_COUNT": str(self.steps)})
            script = ["bash", "-c", STOPPED, str(here / f"{harness}.sh")]
        result = subprocess.run(
            [*script, *args],
            env=environment,
            stdin=subprocess.DEVNULL,
            capture_output=True,
            text=True,
            timeout=120,
            # Its own process group, which the signal goes to, as a terminal's or a service manager's does.
            start_new_session=stop is not None,
        )
        if check and result.returncode != 0:
            raise AssertionError(f"{harness}.sh failed ({result.returncode}):\n{result.stdout}\n{result.stderr}")
        return result

    def start(self, harness: str, *args: str, env=None) -> subprocess.Popen:
        """Starts an install script, in a process group of its own, and leaves it running, its output going to
        files beside the log."""
        environment = {"HOME": str(self.home), "PATH": f"{self.bin}:{SYSTEM_PATH}", "FAKE_LOG": str(self.log),
                       "LANG": "C", **(env or {})}
        out = tempfile.NamedTemporaryFile("w+", dir=self.dir, delete=False)
        process = subprocess.Popen(["bash", str(HERE / f"{harness}.sh"), *args], env=environment,
                                   stdin=subprocess.DEVNULL, stdout=out, stderr=subprocess.STDOUT, text=True,
                                   start_new_session=True)
        out.close()
        process.output_path = Path(out.name)
        return process

    @staticmethod
    def output(process: subprocess.Popen) -> str:
        return process.output_path.read_text()

    @staticmethod
    def until(*conditions) -> None:
        """Waits, for up to a minute, until one of the conditions holds."""
        for _ in range(1200):
            if any(condition() for condition in conditions):
                return
            time.sleep(0.05)

    def args(self, harness: str, *more: str, container=False) -> list:
        args = ["--yes", "--owner", OWNER]
        if harness not in PLUGIN:
            args += ["--cwd", str(self.home / "work")]
        if container:
            args += ["--container", "--model-key", str(self.key), *MODEL]
        return args + list(more)

    def calls(self) -> list:
        return self.log.read_text().splitlines()

    def services(self) -> list:
        """What the service managers have of ours: "enabled" and each service they start at login, and
        "running" and each they run, or start again and again (FAKE_SERVICES)."""
        kept = self.dir / "services"
        launchd = (self.home / "Library/LaunchAgents").glob("*.plist")
        return sorted([*(kept.read_text().splitlines() if kept.exists() else []), *(f"enabled {p.stem}" for p in launchd)])

    _STATE_FILES = ("calls.log", "calls.log.refused", "docker-tags", "docker-images", "services")

    def save_state(self, name: str) -> None:
        """Saves this machine's mutable home and stand-in state beside it, to restore at the same paths."""
        snap = self.dir / f".snap-{name}"
        if snap.exists():
            shutil.rmtree(snap)
        snap.mkdir()
        shutil.copytree(self.home, snap / "home", symlinks=True)
        for filename in self._STATE_FILES:
            src = self.dir / filename
            if src.exists():
                shutil.copy2(src, snap / filename)

    def restore_state(self, name: str) -> None:
        """Restores mutable state saved by save_state(name) into the exact same HOME paths."""
        snap = self.dir / f".snap-{name}"
        shutil.rmtree(self.home)
        shutil.copytree(snap / "home", self.home, symlinks=True)
        for filename in self._STATE_FILES:
            dst = self.dir / filename
            src = snap / filename
            if src.exists():
                shutil.copy2(src, dst)
            elif dst.exists():
                dst.unlink()

    def killed_as_it_ends(self, harness: str, *args: str) -> None:
        """Runs a gateway's install script, killed as its upgrade ends: the upgrade's record holds that of the change
        to the gateway's plugin (upgrade_end)."""
        self.save_state("before")
        self.run(harness, *args, stop=("KILL", 0))
        for step in range(int(self.steps.read_text()), 0, -1):
            self.restore_state("before")
            self.run(harness, *args, stop=("KILL", step), check=False)
            if (self.data / "upgrade/plugin-change").exists():
                return
        raise AssertionError("no step leaves the record of the change in the upgrade's")

    def files(self) -> list:
        """What is in HOME, but for Claude Code's sign-in."""
        return sorted(str(p.relative_to(self.home)) for p in self.home.rglob("*")
                      if not p.is_relative_to(self.claude))


def map_with_machines(test: unittest.TestCase, cases, setup, fn):
    """Runs fn(machine, state, case) in parallel across cases, reusing one snapshotted Machine per worker.

    Each worker prepares one Machine via setup(m) -> state, saves it with save_state("base"), and
    restores that snapshot into the exact same HOME path before each case assigned to it.
    """
    cases = list(cases)
    if not cases:
        return []
    workers = min(len(cases), os.cpu_count() or 4)
    machines = [Machine(test) for _ in range(workers)]
    buckets = [cases[i::workers] for i in range(workers)]

    def run_bucket(machine: Machine, bucket: list):
        state = setup(machine)
        machine.save_state("base")
        out = []
        for case in bucket:
            machine.restore_state("base")
            out.append(fn(machine, state, case))
        return out

    with ThreadPoolExecutor(max_workers=workers) as pool:
        grouped = list(pool.map(run_bucket, machines, buckets))
    results = [None] * len(cases)
    for offset, bucket_results in enumerate(grouped):
        for idx, value in enumerate(bucket_results):
            results[offset + idx * workers] = value
    return results


class DryRun(unittest.TestCase):
    """--dry-run writes nothing, and shows every file and command a real run would."""

    def test_every_harness(self):
        """Each harness, as the person has it, the same on Linux and on macOS (D-102)."""
        for system in ("Linux", "Darwin"):
            for harness in HARNESSES:
                with self.subTest(harness=harness, system=system):
                    self.dry_run(harness, system)

    def dry_run(self, harness: str, system: str) -> None:
        m = Machine(self)
        out = m.run(harness, *m.args(harness, "--binary", str(m.core), "--dry-run"),
                    env={"MARMOT_AGENT_OS": system}).stdout
        self.assertEqual(m.files(), [], "a dry run writes nothing")
        self.assertEqual(m.calls(), [], "a dry run only looks")
        agent = m.data / "agents" / harness
        self.assertIn(f"would write {agent}/settings.toml (mode 600):", out)
        self.assertIn(f'    | owner = "{OWNER}"', out)
        self.assertIn(f'    | home = "{agent}/home"', out)
        self.assertIn(f"would run: {m.home}/.local/bin/marmot-agent init {agent}/settings.toml", out)
        self.assertIn(f"would write {agent}/start (mode 700):", out)
        self.assertIn(f"    | exec '{m.home}/.local/bin/marmot-agent' run '{agent}/settings.toml'", out)
        self.assertNotIn("docker", out, "nothing runs in a container unless asked")
        if harness in PLUGIN:
            self.assertIn("    | [connector]", out)
            self.assertNotIn("cwd = ", out, "the gateway keeps the workspace it manages itself")
            self.assertNotIn(f"{agent}/connector", out, "the person's gateway is no service of ours")
        elif harness in SOCKET:
            self.assertIn("    | [connector]", out)
            self.assertIn(f"would write {agent}/connector (mode 700):", out)
        else:
            self.assertNotIn("[connector]", out)
            self.assertIn(f'    | cwd = "{m.home}/work"', out)
        if system == "Linux":
            unit = m.units / f"marmot-agent-{harness}.service"
            self.assertIn(f"would write {unit} (mode 644):", out)
            self.assertIn(f'    | ExecStart="{agent}/start"', out)
            self.assertIn("    | Restart=always", out, "the core is started again when its harness stops")
            connector = m.units / f"marmot-agent-{harness}-connector.service"
            self.assertEqual(str(connector) in out, harness in SOCKET)
            if harness in SOCKET:
                self.assertIn(f"    | BindsTo=marmot-agent-{harness}.service", out)
                self.assertIn(f"    | ExecStart=\"{agent}/connector\"", out)
            self.assertIn("would run: systemctl --user daemon-reload", out)
            self.assertIn(f"would run: systemctl --user restart marmot-agent-{harness}.service", out)
            self.assertNotIn("launchctl", out)
        else:
            plist = m.home / f"Library/LaunchAgents/org.marmot.marmot-agent.{harness}.plist"
            self.assertIn(f"would write {plist} (mode 644):", out)
            self.assertIn(f"    |         <string>{agent}/start</string>", out)
            self.assertIn("    |     <key>KeepAlive</key><true/>", out)
            self.assertIn(f"would run: launchctl bootstrap gui/{os.getuid()} {plist}", out)
            self.assertNotIn("systemctl", out)
            connector = m.home / f"Library/LaunchAgents/org.marmot.marmot-agent.{harness}.connector.plist"
            self.assertEqual(str(connector) in out, harness in SOCKET)

    def test_harness_sections(self):
        m = Machine(self)
        expected = {
            "codex": ["[codex]", f'program = "{m.bin}/codex"'],
            "opencode": ["[acp]", 'name = "opencode"', f'command = ["{m.bin}/opencode", "acp"]'],
            "cursor": ["[acp]", 'name = "cursor"', f'command = ["{m.bin}/cursor-agent", "--trust", "acp"]'],
            "antigravity": ["[acp]", 'name = "antigravity"', f'command = ["{m.bin}/agy", "acp"]'],
            "goose": ["[acp]", 'name = "goose"', f'command = ["{m.bin}/goose", "acp"]'],
            "pi": ["[pi]", f'program = "{m.bin}/pi"'],
        }
        for harness, lines in expected.items():
            with self.subTest(harness=harness):
                out = m.run(harness, *m.args(harness, "--binary", str(m.core), "--dry-run")).stdout
                for line in lines:
                    self.assertIn(f"    | {line}", out)
                self.assertIn(f'    | cwd = "{m.home}/work"', out)
                self.assertNotIn("    | args = ", out)
                for variable in ("MODEL_BASE_URL", "MODEL_HOST", "MODEL_NAME"):
                    self.assertNotIn(variable, out, "the harness's own settings choose its model")

    def test_plugin_harnesses(self):
        """What a dry run says it would do to the person's own OpenClaw and Hermes."""
        m = Machine(self)
        agent = m.data / "agents/openclaw"
        out = m.run("openclaw", *m.args("openclaw", "--binary", str(m.core), "--dry-run")).stdout
        self.assertIn("would run: sh -c cd ", out)
        self.assertIn(f"would run: {m.bin}/openclaw plugins install --force --accept-capabilities "
                      f"{m.data}/lib/packages/openclaw/marmot-agent-openclaw.tgz", out)
        self.assertNotIn("plugins enable", out, "installing a plugin enables it")
        if REAL_NODE:
            self.assertIn(f'would run: {m.bin}/openclaw config set channels.marmot '
                          f'{{"enabled":true,"home":"{agent}/home"}} --strict-json', out)
            self.assertIn(f"would run: {m.bin}/openclaw config set approvals.exec "
                          '{"enabled":true,"mode":"session","sessionFilter":[":marmot:"]} --strict-json', out)
            self.assertIn(f"would run: {m.bin}/openclaw config set commands.ownerAllowFrom "
                          '["marmot:owner-in-own-chat"] --strict-json --expect-current-absent', out)
            self.assertIn(f"would run: {m.bin}/openclaw config set {Install.LEFT_OUT} "
                          '["marmot"] --strict-json --expect-current-absent', out)
        self.assertIn("openclaw gateway restart", out)
        agent = m.data / "agents/hermes"
        out = m.run("hermes", *m.args("hermes", "--binary", str(m.core), "--dry-run")).stdout
        self.assertIn(f"would copy {m.data}/lib/python/marmot_hermes to {m.home}/.hermes/plugins/marmot", out)
        self.assertIn(f"would run: {m.bin}/hermes plugins enable marmot", out)
        self.assertIn(f"would run: {m.bin}/hermes config set platforms.marmot.enabled true", out)
        self.assertIn(f"would run: {m.bin}/hermes config set platforms.marmot.home {agent}/home", out)
        self.assertIn(f"would run: {m.bin}/hermes config set MARMOT_ALLOW_ALL_USERS true", out)
        self.assertIn("hermes gateway restart", out)

    def test_plugin_harnesses_without_the_gateway(self):
        """A dry run goes on without the gateway, and says how to get it."""
        m = Machine(self, programs=())
        for harness, title in (("openclaw", "OpenClaw"), ("hermes", "Hermes")):
            with self.subTest(harness=harness):
                result = m.run(harness, *m.args(harness, "--binary", str(m.core), "--dry-run"))
                self.assertIn(f"missing: {title}", result.stderr)
                self.assertIn(f"would add the Marmot plugin to your {title}", result.stdout)

    def test_containers_on_request(self):
        """Pi and Goose run in a container only with --container, on the model it is given."""
        m = Machine(self)
        out = m.run("pi", *m.args("pi", "--binary", str(m.core), "--dry-run", container=True)).stdout
        self.assertIn("would run: docker build -q -t marmot-agents-pi", out)
        self.assertIn(f'    | program = "{m.data}/lib/tools/pi/pi.sh"', out)
        self.assertIn(f'    | args = ["{m.key}", "{m.data}/agents/pi/pi"]', out)
        # The script finds the folder of the files people send by the agent's home (D-253).
        self.assertIn(f"    | MARMOT_AGENT_HOME='{m.data}/agents/pi/home'", out)
        self.assertIn(str(m.key), out, "the key is named by its path")
        self.assertNotIn("not a real key", out, "the key is never read into a file")
        out = m.run("goose", *m.args("goose", "--binary", str(m.core), "--dry-run", "--model-url",
                                     "https://models.example/v1/", container=True)).stdout
        self.assertIn("would run: docker build -q -t marmot-agents-goose", out)
        self.assertIn(f'    | command = ["{m.data}/lib/tools/goose/goose-acp.sh", "{m.key}", '
                      f'"{m.data}/agents/goose/goose"]', out)
        self.assertIn("    | MODEL_BASE_URL='https://models.example/v1/'", out)
        self.assertIn("    | MODEL_NAME='some/model'", out)
        self.assertNotIn("| GOOSE_MODE='", out, "Goose runs in its own default mode, which asks nothing (D-100)")
        out = m.run("goose", *m.args("goose", "--binary", str(m.core), "--dry-run", "--goose-mode", "approve",
                                     container=True)).stdout
        self.assertIn("    | GOOSE_MODE='approve'", out)
        self.assertEqual([c for c in m.calls() if c != "docker info"], [])

    def test_goose_mode_reaches_the_persons_goose(self):
        m = Machine(self)
        out = m.run("goose", *m.args("goose", "--binary", str(m.core), "--dry-run", "--goose-mode", "auto")).stdout
        self.assertIn("    | GOOSE_MODE='auto'", out)

    def test_containers_are_linux_only(self):
        m = Machine(self)
        result = m.run("pi", *m.args("pi", "--binary", str(m.core), "--dry-run", container=True),
                       env={"MARMOT_AGENT_OS": "Darwin"}, check=False)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("Linux only", result.stderr)

    def test_download_is_announced(self):
        m = Machine(self)
        out = m.run("codex", *m.args("codex", "--dry-run", "--version", "v9.9.9")).stdout
        self.assertIn("would download marmot-agent-", out)
        self.assertIn("v9.9.9", out)
        self.assertIn("SHA256SUMS", out)


class Install(unittest.TestCase):
    """A real run, into the throwaway HOME, against the stand-ins."""

    def test_install_again_and_uninstall(self):
        m = Machine(self)
        out = m.run("codex", *m.args("codex", "--binary", str(m.core))).stdout
        agent = m.data / "agents/codex"
        self.assertIn(AGENT_KEY, out, "the agent's key is shown, to invite it")
        self.assertEqual((agent / "public-key").read_text().strip(), AGENT_KEY)
        self.assertEqual(mode(m.data), 0o700)
        self.assertEqual(mode(agent), 0o700)
        for name in ("settings.toml", "service.env", "choices", "public-key"):
            self.assertEqual(mode(agent / name), 0o600, name)
        self.assertEqual(mode(m.home / ".local/bin/marmot-agent"), 0o755)
        self.assertTrue((m.data / "lib/install/codex.sh").is_file())
        self.assertFalse((m.data / "lib/tools").exists(), "Codex needs no container files")
        self.assertEqual(sorted(p.name for p in m.data.iterdir()), ["agents", "install.lock", "lib"],
                         "nothing staged is left")
        unit = m.units / "marmot-agent-codex.service"
        self.assertEqual(mode(unit), 0o644)
        self.assertIn(f'ExecStart="{agent}/start"', unit.read_text())
        self.assertEqual(mode(agent / "start"), 0o700)
        self.assertEqual((agent / "harness").read_text(), "codex\n")
        self.assertTrue((m.home / "work").is_dir())
        settings = (agent / "settings.toml").read_text()
        self.assertIn(f'owner = "{OWNER}"', settings)
        self.assertIn('relays = ["wss://relay.eu.whitenoise.chat", "wss://relay.us.whitenoise.chat"]', settings)
        self.assertEqual(
            m.calls(),
            [
                f"marmot-agent init {agent}/settings.toml",
                "systemctl --user daemon-reload",
                "systemctl --user enable marmot-agent-codex.service",
                "systemctl --user restart marmot-agent-codex.service",
            ],
        )
        verify_units(self, [unit])

        # Again: the settings and the identity are kept; the core is not made again.
        (agent / "settings.toml").write_text(settings + "# edited\n")
        m.log.write_text("")
        m.run("codex", "--yes", "--binary", str(m.core))
        self.assertTrue((agent / "settings.toml").read_text().endswith("# edited\n"))
        self.assertNotIn("marmot-agent init", "\n".join(m.calls()))
        self.assertIn("systemctl --user restart marmot-agent-codex.service", m.calls())

        # Uninstall: the service goes, the agent's folder stays.
        m.log.write_text("")
        out = m.run("codex", "--uninstall").stdout
        self.assertFalse(unit.exists())
        self.assertEqual(
            m.calls(),
            ["systemctl --user disable --now marmot-agent-codex.service", "systemctl --user daemon-reload"],
        )
        self.assertTrue((agent / "settings.toml").is_file())
        self.assertTrue((agent / "home").is_dir())
        self.assertIn(f"kept the agent's folder, with its settings and identity: {agent}", out)

    def test_a_first_install_whose_init_was_stopped_runs_init_again(self):
        """#215: a first install stopped in `marmot-agent init` before it made an identity leaves files in
        the account home and no public-key file. The next run runs init again, which alone decides whether
        the home holds an identity, and makes the agent's identity; it is not refused for the files."""
        m = Machine(self)
        home = m.data / "agents/codex/home"
        m.write(m.core, FAKE_CORE.replace(
            "    init) home=", f'    init) mkdir -p "{home}"; echo partial >"{home}/app.sqlite"; exit 1 ;;\n    unused) home='))
        stopped = m.run("codex", *m.args("codex", "--binary", str(m.core)), check=False)
        self.assertNotEqual(stopped.returncode, 0)
        self.assertTrue((home / "app.sqlite").is_file())
        m.write(m.core, FAKE_CORE)
        m.log.write_text("")
        m.run("codex", *m.args("codex", "--binary", str(m.core)))
        self.assertIn(f"marmot-agent init {m.data}/agents/codex/settings.toml", m.calls())
        self.assertEqual((m.data / "agents/codex/public-key").read_text().strip(), AGENT_KEY)

    def test_socket_harness(self):
        m = Machine(self)
        m.run("claude-code", *m.args("claude-code", "--binary", str(m.core), "--name", "helper",
                                     "--display-name", 'My "helper"', "--permission-mode", "plan"))
        agent = m.data / "agents/helper"
        connector = agent / "connector"
        self.assertEqual(mode(connector), 0o700)
        text = connector.read_text()
        self.assertIn(f". '{agent}/service.env'", text)
        self.assertIn(f"exec '{m.bin}/node' '{m.data}/lib/packages/claude-code/src/main.ts'", text)
        self.assertIn(f"--home '{agent}/home' --cwd '{m.home}/work' --permission-mode 'plan'", text)
        self.assertIn('name = "My \\"helper\\""', (agent / "settings.toml").read_text())
        units = [m.units / "marmot-agent-helper.service", m.units / "marmot-agent-helper-connector.service"]
        for unit in units:
            self.assertTrue(unit.is_file())
        self.assertTrue(any(c.startswith("npm ci --omit=dev --no-fund --no-audit --prefix") for c in m.calls()))
        self.assertTrue((m.data / "lib/packages/claude-code/node_modules/a-package").is_dir())
        self.assertIn(
            "systemctl --user restart marmot-agent-helper.service marmot-agent-helper-connector.service", m.calls()
        )
        verify_units(self, units)
        # The choices not in the settings are remembered.
        m.log.write_text("")
        m.run("claude-code", "--yes", "--binary", str(m.core), "--name", "helper")
        self.assertIn("--permission-mode 'plan'", connector.read_text())
        m.run("claude-code", "--uninstall", "--name", "helper")
        for unit in units:
            self.assertFalse(unit.exists())

    def test_hermes(self):
        """Our plugin goes into the person's own Hermes, and comes out again; the rest of it is theirs."""
        m = Machine(self)
        hermes = m.home / ".hermes"
        hermes.mkdir()
        mine = {"model": {"default": "their-model"}, "platforms": {"telegram": {"enabled": True}}}
        (hermes / "config.yaml").write_text(json.dumps(mine))
        (hermes / ".env").write_text("THEIR_KEY=x\n")
        out = m.run("hermes", *m.args("hermes", "--binary", str(m.core))).stdout
        agent = m.data / "agents/hermes"
        config = json.loads((hermes / "config.yaml").read_text())
        self.assertEqual(config["platforms"]["marmot"], {"enabled": True, "home": f"{agent}/home"})
        self.assertEqual(config["platforms"]["telegram"], {"enabled": True})
        self.assertEqual(config["model"], mine["model"])
        self.assertIn("marmot", config["plugins"]["enabled"])
        self.assertEqual((hermes / ".env").read_text(), "THEIR_KEY=x\nMARMOT_ALLOW_ALL_USERS=true\n")
        plugin = hermes / "plugins/marmot"
        self.assertEqual(sorted(p.name for p in plugin.iterdir()),
                         sorted(p.name for p in (ROOT / "python/marmot_hermes").iterdir() if p.name != "__pycache__"))
        backups = sorted(p.name.split(".2")[0] for p in (agent / "backups").iterdir())
        self.assertEqual(backups, [".env", "config.yaml"], "their settings are copied before they change")
        self.assertEqual(json.loads(next((agent / "backups").glob("config.yaml.*")).read_text()), mine)
        self.assertEqual(mode(agent / "backups"), 0o700)
        self.assertIn("hermes gateway restart", out)
        self.assertEqual([u.name for u in m.units.iterdir()], ["marmot-agent-hermes.service"],
                         "the person's gateway is no service of ours")
        self.assertFalse((agent / "connector").exists())
        self.assertNotIn("cwd = ", (agent / "settings.toml").read_text())
        # Again: nothing new is recorded, and the plugin is replaced by the one installed now.
        (plugin / "stale.py").write_text("")
        m.run("hermes", "--yes", "--binary", str(m.core))
        self.assertFalse((plugin / "stale.py").exists())
        # Uninstall: what was added goes, and what was theirs stays.
        m.log.write_text("")
        m.run("hermes", "--uninstall")
        config = json.loads((hermes / "config.yaml").read_text())
        self.assertNotIn("marmot", config["platforms"])
        self.assertEqual(config["platforms"]["telegram"], {"enabled": True})
        self.assertNotIn("marmot", config["plugins"]["enabled"])
        self.assertEqual((hermes / ".env").read_text(), "THEIR_KEY=x\n")
        self.assertFalse(plugin.exists())
        self.assertIn("hermes config unset platforms.marmot", m.calls())

    def test_hermes_keeps_an_allow_all_it_had(self):
        # In each shape Hermes reads in its .env: put back with its value.
        for line in ("MARMOT_ALLOW_ALL_USERS=1", "export MARMOT_ALLOW_ALL_USERS=yes", "MARMOT_ALLOW_ALL_USERS = on"):
            with self.subTest(line=line):
                m = Machine(self)
                (m.home / ".hermes").mkdir()
                (m.home / ".hermes/.env").write_text(line + "\n")
                m.run("hermes", *m.args("hermes", "--binary", str(m.core), "--no-service"))
                self.assertEqual((m.home / ".hermes/.env").read_text(), "MARMOT_ALLOW_ALL_USERS=true\n")
                m.run("hermes", "--uninstall")
                value = line.split("=", 1)[1].strip()
                self.assertEqual((m.home / ".hermes/.env").read_text(), f"MARMOT_ALLOW_ALL_USERS={value}\n")

    def test_a_hermes_uninstall_that_failed_part_way_is_finished_by_a_run_again(self):
        """Each step of the uninstall made to fail in turn, a run again takes out the rest (#89). The platform,
        whose home marks the Hermes as this agent's, goes last: once it went first, a failure after it left the
        plugin, and MARMOT_ALLOW_ALL_USERS, for no later run to take out."""
        for step in ("config path", "config unset MARMOT_ALLOW_ALL_USERS", "plugins disable",
                     "config unset platforms.marmot"):
            with self.subTest(step=step):
                m = Machine(self)
                hermes = m.home / ".hermes"
                hermes.mkdir()
                (hermes / ".env").write_text("THEIR_KEY=x\n")
                m.run("hermes", *m.args("hermes", "--binary", str(m.core), "--no-service"))
                failed = m.run("hermes", "--uninstall", env={"FAKE_HERMES_FAIL": step}, check=False)
                self.assertNotEqual(failed.returncode, 0, failed.stdout)
                m.run("hermes", "--uninstall")
                config = json.loads((hermes / "config.yaml").read_text())
                self.assertNotIn("marmot", config["platforms"])
                self.assertNotIn("marmot", config["plugins"]["enabled"])
                self.assertEqual((hermes / ".env").read_text(), "THEIR_KEY=x\n")
                self.assertFalse((hermes / "plugins/marmot").exists())
                self.assertFalse((m.data / "agents/hermes/hermes-allow-all").exists())

    @unittest.skipUnless(REAL_NODE, "the OpenClaw installer reads JSON with node")
    def test_an_openclaw_uninstall_that_failed_part_way_is_finished_by_a_run_again(self):
        """Each step of the uninstall made to fail in turn, a run again takes out the rest (#89, #92). The
        plugin's uninstall, which takes out the channel whose home marks the OpenClaw as this agent's, goes
        last: once it went first, a failure after it left the approvals the install switched on. The owner's id
        may not stay without the plugin: it would then count for the person's other messengers (D-224)."""
        for step in ("config get commands.ownerAllowFrom", "config get commands.allowFrom",
                     "config unset commands.ownerAllowFrom", "config unset commands.allowFrom.marmot",
                     "config unset commands.allowFrom", "config unset approvals.exec", "plugins uninstall"):
            with self.subTest(step=step):
                m = Machine(self)
                state = m.home / ".openclaw"
                state.mkdir()
                mine = {"channels": {"telegram": {"enabled": True}}}
                (state / "openclaw.json").write_text(json.dumps(mine))
                m.run("openclaw", *m.args("openclaw", "--binary", str(m.core), "--no-service"))
                failed = m.run("openclaw", "--uninstall", env={"FAKE_OPENCLAW_FAIL": step}, check=False)
                self.assertNotEqual(failed.returncode, 0, failed.stdout)
                self.assertTrue((state / "extensions/marmot").exists())
                m.run("openclaw", "--uninstall")
                config = json.loads((state / "openclaw.json").read_text())
                self.assertEqual(config["channels"], mine["channels"])
                self.assertEqual(config.get("commands", {}), {})
                self.assertNotIn("exec", config.get("approvals", {}))
                self.assertFalse((state / "extensions/marmot").exists())
                self.assertFalse((m.data / "agents/openclaw/openclaw-approvals").exists())

    @unittest.skipUnless(REAL_NODE, "the OpenClaw installer reads JSON with node")
    def test_openclaw(self):
        """Our plugin goes into the person's own OpenClaw, and comes out again; the rest of it is theirs."""
        m = Machine(self)
        state = m.home / ".openclaw"
        state.mkdir()
        mine = {"channels": {"telegram": {"enabled": True}}, "agents": {"defaults": {"workspace": "/theirs"}}}
        (state / "openclaw.json").write_text(json.dumps(mine))
        out = m.run("openclaw", *m.args("openclaw", "--binary", str(m.core))).stdout
        agent = m.data / "agents/openclaw"
        config = json.loads((state / "openclaw.json").read_text())
        self.assertEqual(config["channels"]["marmot"], {"enabled": True, "home": f"{agent}/home"})
        self.assertEqual(config["channels"]["telegram"], {"enabled": True})
        self.assertEqual(config["agents"], mine["agents"], "their agent's settings are theirs")
        self.assertEqual(config["approvals"]["exec"],
                         {"enabled": True, "mode": "session", "sessionFilter": [":marmot:"]})
        self.assertEqual(config["commands"], self.OPENCLAW_COMMANDS)
        self.assertEqual(self.left_out(config), ["marmot"])
        self.assertIn("no longer makes the first person who pairs on another messenger its owner", out)
        self.assertEqual((state / "extensions/marmot/packed.tgz").read_text(), "a packed plugin\n")
        self.assertTrue(config["plugins"]["entries"]["marmot"]["enabled"])
        self.assertFalse([c for c in m.calls() if c.startswith("openclaw plugins enable")])
        lib = m.data / "lib/packages/openclaw"
        self.assertFalse((lib / "node_modules").exists(), "what only builds the plugin is removed")
        self.assertTrue(any(c.startswith("npm ci") for c in m.calls()))
        self.assertIn("npm pack --silent", m.calls())
        self.assertEqual(json.loads(next((agent / "backups").glob("openclaw.json.*")).read_text()), mine)
        self.assertIn("openclaw gateway restart", out)
        self.assertEqual([u.name for u in m.units.iterdir()], ["marmot-agent-openclaw.service"])
        # Uninstall: the plugin, its channel, the owner's id and the approvals the install switched on go. What
        # keeps the chats out of the memory stays, since OpenClaw still has them, and it says so.
        out = m.run("openclaw", "--uninstall").stdout
        config = json.loads((state / "openclaw.json").read_text())
        self.assertEqual(config["channels"], mine["channels"])
        self.assertEqual(config.get("commands", {}), {})
        self.assertEqual(self.left_out(config), ["marmot"])
        self.assertIn(self.LEFT_OUT, out)
        self.assertNotIn("exec", config.get("approvals", {}))
        self.assertFalse((state / "extensions/marmot").exists())

    def clawhub_plugin(self, m):
        (m.dir / "latest.json").write_text(json.dumps({"socket_protocol": "marmot.agent-control.v3"}))
        state = m.home / ".openclaw"
        plugin = state / "extensions/marmot"
        plugin.mkdir(parents=True)
        package = "@marmot-protocol/marmot-agent-openclaw"
        metadata = {
            "name": package,
            "version": "0.3.0",
            "marmot": {"socketProtocol": "marmot.agent-control.v3"},
        }
        record = {
            "source": "clawhub",
            "clawhubUrl": "https://clawhub.ai",
            "clawhubPackage": package,
            "clawhubFamily": "code-plugin",
            "version": metadata["version"],
        }
        files = {
            plugin / "package.json": json.dumps(metadata),
            plugin / "openclaw.plugin.json": json.dumps({"id": "marmot"}),
            plugin / "runtime.js": "contents installed by ClawHub",
            state / "marmot-clawhub-install.json": json.dumps(record),
        }
        for path, contents in files.items():
            path.write_text(contents)
        return state, files

    @unittest.skipUnless(REAL_NODE, "the OpenClaw installer reads JSON with node")
    def test_openclaw_pairs_without_replacing_clawhub_plugin(self):
        m = Machine(self)
        state, files = self.clawhub_plugin(m)
        config_path = state / "openclaw.json"
        other_channels = {"telegram": {"enabled": True}}
        config_path.write_text(json.dumps({
            "channels": other_channels,
            "plugins": {"entries": {"marmot": {"enabled": False}}},
        }))
        agent = m.data / "agents/openclaw"
        command = m.args("openclaw", "--binary", str(m.core))
        out = m.run("openclaw", *command).stdout
        self.assertIn("openclaw plugins enable marmot", out)
        config = json.loads(config_path.read_text())
        self.assertFalse(config["plugins"]["entries"]["marmot"]["enabled"])
        self.assertEqual(config["channels"]["marmot"], {"enabled": True, "home": f"{agent}/home"})
        self.assertEqual(config["commands"], self.OPENCLAW_COMMANDS)
        m.run("openclaw", *command)
        config = json.loads(config_path.read_text())
        self.assertFalse(config["plugins"]["entries"]["marmot"]["enabled"])
        m.run("openclaw", "--uninstall")
        config = json.loads(config_path.read_text())
        self.assertEqual(config["channels"], other_channels)
        self.assertEqual(config.get("commands", {}), {})
        self.assertNotIn("exec", config.get("approvals", {}))
        self.assertFalse(config["plugins"]["entries"]["marmot"]["enabled"])
        self.assertFalse([c for c in m.calls() if c.startswith((
            "openclaw plugins install", "openclaw plugins uninstall",
        ))])
        for path, contents in files.items():
            self.assertEqual(path.read_text(), contents)

    @unittest.skipUnless(REAL_NODE, "the OpenClaw installer reads JSON with node")
    def test_openclaw_clawhub_pairing_requires_compatible_core_protocol(self):
        for protocol in (None, "marmot.agent-control.v4"):
            with self.subTest(protocol=protocol):
                m = Machine(self)
                state, files = self.clawhub_plugin(m)
                metadata = m.dir / "latest.json"
                if protocol is None:
                    metadata.unlink()
                else:
                    metadata.write_text(json.dumps({"socket_protocol": protocol}))
                config = state / "openclaw.json"
                previous = '{"channels":{"telegram":{"enabled":true}}}\n'
                config.write_text(previous)
                result = m.run("openclaw", *m.args("openclaw", "--binary", str(m.core)), check=False)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("requires marmot.agent-control.v3", result.stderr)
                self.assertIn(protocol or "declares no socket protocol", result.stderr)
                self.assertFalse((m.data / "lib").exists())
                self.assertEqual(config.read_text(), previous)
                for path, contents in files.items():
                    self.assertEqual(path.read_text(), contents)

    @unittest.skipUnless(REAL_NODE, "the OpenClaw installer reads JSON with node")
    def test_openclaw_clawhub_pairing_failure_restores_config(self):
        m = Machine(self)
        state, files = self.clawhub_plugin(m)
        config = state / "openclaw.json"
        previous = '{"channels":{"telegram":{"enabled":true}}}\n'
        config.write_text(previous)
        result = m.run("openclaw", *m.args("openclaw", "--binary", str(m.core)),
                       env={"FAKE_OPENCLAW_FAIL": "config set approvals.exec"}, check=False)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("the openclaw stand-in fails config set approvals.exec", result.stderr)
        self.assertEqual(config.read_text(), previous)
        for path, contents in files.items():
            self.assertEqual(path.read_text(), contents)

    @unittest.skipUnless(REAL_NODE, "the OpenClaw installer reads JSON with node")
    def test_openclaw_does_not_restore_manual_plugin_over_clawhub_install(self):
        for config_contents in ("{}\n", '{"channels":{"marmot":{"socketPath":"/old/socket"}}}\n'):
            with self.subTest(config_contents=config_contents):
                m = Machine(self)
                state, files = self.clawhub_plugin(m)
                config = state / "openclaw.json"
                config.write_text(config_contents)
                Boundaries.imported(m, "openclaw", "OpenClaw")
                change = m.data / "agents/openclaw/plugin-change"
                config_copy, plugin_copy = m.dir / "config-copy", m.dir / "plugin-copy"
                config_copy.write_text("{}\n")
                plugin_copy.mkdir()
                (plugin_copy / "package.json").write_text('{"name":"marmot-agent-openclaw"}')
                previous = f"file\t{config}\t{config_copy}\nown\t{state / 'extensions/marmot'}\t{plugin_copy}\n"
                change.write_text(previous)
                result = m.run("openclaw", *m.args("openclaw", "--binary", str(m.core)), check=False)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("an interrupted manual install still holds OpenClaw backups", result.stderr)
                self.assertEqual(change.read_text(), previous)
                self.assertEqual(config.read_text(), config_contents)
                self.assertEqual(m.calls(), [])
                for path, contents in files.items():
                    self.assertEqual(path.read_text(), contents)

    @unittest.skipUnless(REAL_NODE, "the OpenClaw installer reads JSON with node")
    def test_openclaw_refuses_pairing_and_detach_when_inspection_fails(self):
        for env in (
            {"FAKE_OPENCLAW_FAIL": "plugins inspect"},
            {"FAKE_OPENCLAW_MALFORMED_INSPECT": "1"},
        ):
            with self.subTest(env=env):
                m = Machine(self)
                state, files = self.clawhub_plugin(m)
                config = state / "openclaw.json"
                config.write_text('{"channels":{"telegram":{"enabled":true}}}\n')
                command = m.args("openclaw", "--binary", str(m.core))
                before = config.read_bytes()
                result = m.run("openclaw", *command, env=env, check=False)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("could not inspect the Marmot plugin", result.stderr)
                self.assertEqual(config.read_bytes(), before)
                self.assertEqual(m.calls(), [])
                m.run("openclaw", *command)
                before, call_count = config.read_bytes(), len(m.calls())
                result = m.run("openclaw", "--uninstall", env=env, check=False)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("could not inspect the Marmot plugin", result.stderr)
                self.assertEqual(config.read_bytes(), before)
                self.assertFalse(any(call.startswith("openclaw ") for call in m.calls()[call_count:]))
                m.run("openclaw", "--uninstall")
                self.assertNotIn("marmot", json.loads(config.read_text())["channels"])
                for path, contents in files.items():
                    self.assertEqual(path.read_text(), contents)

    @unittest.skipUnless(REAL_NODE, "the OpenClaw installer reads JSON with node")
    def test_openclaw_refuses_unknown_clawhub_plugin_even_with_replace(self):
        for changed in (
            {"clawhubPackage": "@other-user/marmot"},
            {"clawhubUrl": "https://example.com"},
            {"version": "0.1.0"},
            None,  # OpenClaw can still find the scoped package after losing its install record.
        ):
            with self.subTest(changed=changed):
                m = Machine(self)
                state, files = self.clawhub_plugin(m)
                record = state / "marmot-clawhub-install.json"
                if changed is None:
                    record.unlink()
                    del files[record]
                else:
                    files[record] = json.dumps({**json.loads(files[record]), **changed})
                    record.write_text(files[record])
                Boundaries.imported(m, "openclaw", "OpenClaw")
                for flags in ((), ("--replace-plugin",)):
                    result = m.run("openclaw", *m.args("openclaw", "--binary", str(m.core), *flags),
                                   check=False)
                    self.assertNotEqual(result.returncode, 0)
                    self.assertIn("To pair, install a compatible", result.stderr)
                self.assertEqual(m.calls(), [])
                for path, contents in files.items():
                    self.assertEqual(path.read_text(), contents)

    @unittest.skipUnless(REAL_NODE, "the OpenClaw installer reads JSON with node")
    def test_openclaw_has_the_plugin_on_for_an_agent_new_to_it(self):
        """OpenClaw keeps a plugin off that was uninstalled, also once it is installed again, and an agent whose
        plugin is off answers nobody (#572). An update leaves one off that the person switched off, and says so."""
        m = Machine(self)
        config = m.home / ".openclaw/openclaw.json"
        args = m.args("openclaw", "--binary", str(m.core), "--no-service", "--name", "again")

        def switch() -> bool:
            return json.loads(config.read_text())["plugins"]["entries"]["marmot"]["enabled"]

        m.run("openclaw", *m.args("openclaw", "--binary", str(m.core), "--no-service"))
        m.run("openclaw", "--uninstall")
        self.assertFalse(switch(), "OpenClaw leaves it off")
        self.assertIn("openclaw plugins enable", m.run("openclaw", *args, "--dry-run").stdout)
        m.run("openclaw", *args)
        self.assertTrue(switch())
        off = json.loads(config.read_text())
        off["plugins"]["entries"]["marmot"]["enabled"] = False
        config.write_text(json.dumps(off))
        out = m.run("openclaw", *args).stdout
        self.assertFalse(switch())
        self.assertIn("openclaw plugins enable marmot", out)
        # Today's connector switched off, and then replaced: its channel names the same home, but this is no update.
        m = Machine(self)
        config = m.home / ".openclaw/openclaw.json"
        Boundaries.old_openclaw(m)
        old = json.loads(config.read_text())
        config.write_text(json.dumps({**old, "plugins": {"entries": {"marmot": {"enabled": False}}}}))
        m.run("openclaw", *m.args("openclaw", "--binary", str(m.core), "--no-service", "--replace-plugin"))
        self.assertTrue(switch())

    @unittest.skipUnless(REAL_NODE, "the OpenClaw installer reads JSON with node")
    def test_an_openclaw_that_refuses_its_settings_is_not_taken_for_one_without_the_agent(self):
        """For one setting that is wrong, OpenClaw tells nothing about any of them. An uninstall then took it for an
        OpenClaw without this agent, and left the plugin in without a word (#573)."""
        m = Machine(self)
        config = m.home / ".openclaw/openclaw.json"
        m.run("openclaw", *m.args("openclaw", "--binary", str(m.core), "--no-service"))
        good = json.loads(config.read_text())
        config.write_text(json.dumps({**good, "gateway": {"port": "a word"}}))
        stopped = m.run("openclaw", "--uninstall", check=False)
        self.assertNotEqual(stopped.returncode, 0, stopped.stdout)
        self.assertIn("openclaw doctor", stopped.stderr)
        plugin = m.home / ".openclaw/extensions/marmot"
        self.assertIn("marmot", json.loads(config.read_text())["channels"])
        self.assertTrue(plugin.exists())
        config.write_text(json.dumps(good))
        m.run("openclaw", "--uninstall")
        self.assertNotIn("marmot", json.loads(config.read_text())["channels"])
        self.assertFalse(plugin.exists())

    # What an install adds to an OpenClaw with no owner: the owner in their own chat, and everybody's commands (D-224).
    OPENCLAW_COMMANDS = {"allowFrom": {"marmot": ["*"]}, "ownerAllowFrom": ["marmot:owner-in-own-chat"]}
    # The messengers that OpenClaw's nightly sweep of the chats leaves out, to which it adds Marmot.
    LEFT_OUT = "plugins.entries.memory-core.config.memoryPolicy.excludeSessions.channels"

    @classmethod
    def left_out(cls, config):
        for key in cls.LEFT_OUT.split("."):
            config = config.get(key, {})
        return config or None

    def test_the_openclaw_owner_id_is_our_plugins(self):
        """OpenClaw takes for its owner whom the installer lists: the id the plugin gives, and no other."""
        line = next(l for l in (ROOT / "install/openclaw.sh").read_text().splitlines() if l.startswith("OUR_OWNER="))
        self.assertIn(f"export const OWNER = {line.split('=', 1)[1]};", (ROOT / "packages/openclaw/src/scope.ts").read_text())

    @unittest.skipUnless(REAL_NODE, "the OpenClaw installer reads JSON with node")
    def test_openclaw_keeps_whom_it_was_told_to_listen_to(self):
        """Whom the person listed as an owner, and who may type commands, stay, in their order: an install
        adds the owner's id once, and an uninstall takes only that out."""
        for allow, then in (
            ({"telegram": ["1"]}, {"telegram": ["1"], "marmot": ["*"]}),
            ({"marmot": ["*"]}, {"marmot": ["*"]}),
            # Listed one by one: the owner has another id in their own chat now.
            ({"marmot": ["u-7", "u-4"]}, {"marmot": ["u-7", "u-4", "owner-in-own-chat"]}),
            # A list for every messenger says it for Marmot too.
            ({"*": ["1"]}, {"*": ["1"]}),
            # Nobody may type one there, whoever else may.
            ({"*": ["1"], "marmot": []}, {"*": ["1"], "marmot": []}),
        ):
            with self.subTest(allow=allow):
                m = Machine(self)
                config = m.home / ".openclaw/openclaw.json"
                config.parent.mkdir()
                mine = {"native": False, "ownerAllowFrom": ["telegram:1", 42], "allowFrom": allow}
                memory = {"memoryPolicy": {"excludeSessions": {"channels": ["slack"], "chatTypes": ["direct"]}}}
                config.write_text(json.dumps({"commands": mine, "plugins": {"entries": {"memory-core": {"config": memory}}}}))
                args = m.args("openclaw", "--binary", str(m.core), "--no-service")
                out = m.run("openclaw", *args).stdout
                listed = {**mine, "ownerAllowFrom": ["telegram:1", 42, "marmot:owner-in-own-chat"], "allowFrom": then}
                self.assertEqual(json.loads(config.read_text())["commands"], listed)
                self.assertNotIn("who pairs on another messenger", out, "OpenClaw had an owner already")
                m.run("openclaw", *args)
                self.assertEqual(json.loads(config.read_text())["commands"], listed)
                m.run("openclaw", "--uninstall")
                self.assertEqual(json.loads(config.read_text())["commands"], mine)
                memory["memoryPolicy"]["excludeSessions"]["channels"].append("marmot")
                self.assertEqual(json.loads(config.read_text())["plugins"]["entries"]["memory-core"], {"config": memory})

    @unittest.skipUnless(REAL_NODE, "the OpenClaw installer reads JSON with node")
    def test_openclaw_lists_the_owner_once(self):
        """An install from before D-224 lists the owner with its next run, also when a run that did so was put
        back. After that the lists are the person's: an owner they took out stays out."""
        m = Machine(self)
        config = m.home / ".openclaw/openclaw.json"
        args = m.args("openclaw", "--binary", str(m.core))
        m.run("openclaw", *args)
        before = json.loads(config.read_text())
        del before["commands"], before["plugins"]["entries"]["memory-core"]
        config.write_text(json.dumps(before))
        (m.data / "agents/openclaw/openclaw-commands").unlink()
        failed = m.run("openclaw", *args, env={"FAKE_FAIL": "systemctl --user restart"}, check=False)
        self.assertNotEqual(failed.returncode, 0, failed.stdout)
        self.assertNotIn("commands", json.loads(config.read_text()))
        self.assertIsNone(self.left_out(json.loads(config.read_text())))
        m.run("openclaw", *args)
        self.assertEqual(json.loads(config.read_text())["commands"], self.OPENCLAW_COMMANDS)
        self.assertEqual(self.left_out(json.loads(config.read_text())), ["marmot"])
        theirs = {"allowFrom": {"marmot": ["owner-in-own-chat"]}, "ownerAllowFrom": ["telegram:1"]}
        config.write_text(json.dumps({**before, "commands": theirs}))
        m.run("openclaw", *args)
        self.assertEqual(json.loads(config.read_text())["commands"], theirs)
        self.assertIsNone(self.left_out(json.loads(config.read_text())))
        # They let nobody else type commands, and an uninstall does not let everybody.
        m.run("openclaw", "--uninstall")
        self.assertEqual(json.loads(config.read_text())["commands"], {**theirs, "allowFrom": {"marmot": []}})

    @unittest.skipUnless(REAL_NODE, "the OpenClaw installer reads JSON with node")
    def test_a_list_openclaw_does_not_hand_over_is_not_taken_for_none(self):
        """OpenClaw's command replaces a list whole, so one that could not be read would be lost. And where no
        list says who may type commands, the install lets everybody."""
        for path in ("commands.ownerAllowFrom", "commands.allowFrom", self.LEFT_OUT):
            with self.subTest(path=path):
                m = Machine(self)
                config = m.home / ".openclaw/openclaw.json"
                config.parent.mkdir()
                mine = {"ownerAllowFrom": ["telegram:1"], "allowFrom": {"*": ["1"]}}
                memory = {"config": {"memoryPolicy": {"excludeSessions": {"channels": ["slack"]}}}}
                config.write_text(json.dumps({"commands": mine, "plugins": {"entries": {"memory-core": memory}}}))
                failed = m.run("openclaw", *m.args("openclaw", "--binary", str(m.core), "--no-service"),
                               env={"FAKE_OPENCLAW_FAIL": f"config get {path}"}, check=False)
                self.assertIn(f"could not read its setting {path}", failed.stderr)
                after = json.loads(config.read_text())
                self.assertEqual(after["commands"], mine)
                self.assertEqual(self.left_out(after), ["slack"])

    @unittest.skipUnless(REAL_NODE, "the OpenClaw installer reads JSON with node")
    def test_openclaw_keeps_the_approvals_it_was_given(self):
        m = Machine(self)
        state = m.home / ".openclaw"
        state.mkdir()
        # Forwarding that is on is the person's: kept, and kept again by the uninstall.
        on = {"enabled": True, "mode": "targets", "targets": [{"channel": "telegram", "to": "1"}]}
        (state / "openclaw.json").write_text(json.dumps({"approvals": {"exec": on}}))
        out = m.run("openclaw", *m.args("openclaw", "--binary", str(m.core), "--no-service")).stdout
        self.assertIn("forwards approvals already", out)
        self.assertEqual(json.loads((state / "openclaw.json").read_text())["approvals"]["exec"], on)
        m.run("openclaw", "--uninstall")
        self.assertEqual(json.loads((state / "openclaw.json").read_text())["approvals"]["exec"], on)
        # Forwarding that is off is switched on, and put back as it was.
        m = Machine(self)
        state = m.home / ".openclaw"
        state.mkdir()
        off = {"enabled": False, "mode": "targets"}
        (state / "openclaw.json").write_text(json.dumps({"approvals": {"exec": off}}))
        m.run("openclaw", *m.args("openclaw", "--binary", str(m.core), "--no-service"))
        self.assertTrue(json.loads((state / "openclaw.json").read_text())["approvals"]["exec"]["enabled"])
        m.run("openclaw", "--uninstall")
        self.assertEqual(json.loads((state / "openclaw.json").read_text())["approvals"]["exec"], off)
        # The same with its keys in another order, as a tool that rewrites the file may leave them, is still the
        # setting the install wrote, and is put back (#92).
        m = Machine(self)
        state = m.home / ".openclaw"
        state.mkdir()
        (state / "openclaw.json").write_text(json.dumps({"approvals": {"exec": off}}))
        m.run("openclaw", *m.args("openclaw", "--binary", str(m.core), "--no-service"))
        config = json.loads((state / "openclaw.json").read_text())
        config["approvals"]["exec"] = dict(reversed(config["approvals"]["exec"].items()))
        (state / "openclaw.json").write_text(json.dumps(config))
        m.run("openclaw", "--uninstall")
        self.assertEqual(json.loads((state / "openclaw.json").read_text())["approvals"]["exec"], off)

    @unittest.skipUnless(REAL_NODE, "the OpenClaw installer reads JSON with node")
    def test_openclaw_keeps_approvals_forwarded_automatically(self):
        m = Machine(self)
        state = m.home / ".openclaw"
        state.mkdir()
        auto = {"enabled": "auto", "mode": "targets"}
        (state / "openclaw.json").write_text(json.dumps({"approvals": {"exec": auto}}))
        out = m.run("openclaw", *m.args("openclaw", "--binary", str(m.core), "--no-service")).stdout
        self.assertIn("forwards approvals already", out)
        self.assertEqual(json.loads((state / "openclaw.json").read_text())["approvals"]["exec"], auto)

    def test_npub_owner(self):
        m = Machine(self)
        m.run("opencode", "--yes", "--owner", NPUB, "--binary", str(m.core), "--no-service",
              "--cwd", str(m.home / "work"))
        self.assertIn(f'owner = "{NPUB_HEX}"', (m.data / "agents/opencode/settings.toml").read_text())
        self.assertFalse(m.units.exists(), "--no-service sets up no service")

    def test_bad_owner(self):
        m = Machine(self)
        bad = NPUB[:-1] + ("q" if NPUB[-1] != "q" else "p")
        data = [BECH32.index(c) for c in NPUB[5:-6]]
        padded = npub_with(data[:-1] + [data[-1] | 1])
        mixed = "npub1" + NPUB[5:].upper()
        for owner in ("abc", bad, "zz" * 32, padded, mixed):
            for dry in ((), ("--dry-run",)):
                with self.subTest(owner=owner, dry=dry):
                    # A mistyped npub stops a first install's dry run too, before anything is built.
                    result = m.run("codex", "--yes", "--owner", owner, "--binary", str(m.core), *dry,
                                   check=False)
                    self.assertNotEqual(result.returncode, 0)
                    self.assertIn("--owner must be a public key", result.stderr)
                    self.assertNotIn("would", result.stdout)
        self.assertEqual(m.files(), [])
        self.assertEqual(m.calls(), [])
        # An npub in capitals is the same key, kept in hex.
        m.run("opencode", "--yes", "--owner", NPUB.upper(), "--binary", str(m.core), "--no-service",
              "--cwd", str(m.home / "work"))
        self.assertIn(f'owner = "{NPUB_HEX}"', (m.data / "agents/opencode/settings.toml").read_text())

    def test_a_first_install_writes_the_welcome(self):
        """D-192: the reviewed template, with the harness's title and note, in the agent's folder."""
        m = Machine(self)
        out = m.run("codex", *m.args("codex", "--binary", str(m.core), "--no-service")).stdout
        # The agent's key as an npub too, which White Noise starts a chat with (BIP-173, checked by hand).
        self.assertIn("The same key as an npub: npub1ehxumnwdehxumnwdehxumnwdehxumnwdehxumnwdehxumnwdehxskccvaq",
                      out)
        welcome = m.data / "agents/codex/welcome.md"
        text = welcome.read_text()
        self.assertEqual(mode(welcome), 0o600)
        self.assertNotIn("{{", text)
        self.assertTrue(text.startswith("**Hello! I'm your Codex agent.**"))
        self.assertIn("\nCodex works in its folder", text)
        self.assertIn("/docs/using.md", text)
        self.assertLessEqual(len(text), 1000, "short enough to read in a chat")
        # The template goes with the support files, so a run of the installed script finds it too.
        self.assertEqual((m.data / "lib/install/welcome.md").read_text(), (HERE / "welcome.md").read_text())
        self.assertNotIn(str(m.home), text, "no path of this computer")

    def test_the_welcome_template_is_filled_as_it_is(self):
        """What the title and the note hold is put in as written: nothing in them means anything to awk, sed
        or the shell, and a placeholder in one is not filled in again."""
        m = Machine(self)
        root = m.dir / "checkout"
        shutil.copytree(HERE, root / "install", ignore=shutil.ignore_patterns("test_*.py", "__pycache__"))
        shutil.copy(ROOT / "LICENSE", root / "LICENSE")
        title = r"Co&dex \1 $(touch pwned) `id` {{HARNESS_NOTE}} %s \\"
        note = r"Note & \0 $HOME ${PATH} {{HARNESS_TITLE}} \n | / ' \""
        script = root / "install/codex.sh"
        text = script.read_text()
        text = text.replace("HARNESS_TITLE=Codex\n", f"HARNESS_TITLE={shlex.quote(title)}\n", 1)
        text = text.replace("harness_note() {\n", f"harness_note() {{\n    printf '%s\\n' {shlex.quote(note)}\n    return 0\n", 1)
        script.write_text(text)
        m.run("codex", *m.args("codex", "--binary", str(m.core), "--no-service"), here=root / "install")
        welcome = (m.data / "agents/codex/welcome.md").read_text()
        self.assertTrue(welcome.startswith(f"**Hello! I'm your {title} agent.**"), welcome)
        self.assertIn(f"\n{note}\n", welcome)
        self.assertFalse((m.dir / "pwned").exists() or (m.home / "pwned").exists())

    def test_a_welcome_without_a_note_drops_its_line(self):
        m = Machine(self)
        root = m.dir / "checkout"
        shutil.copytree(HERE, root / "install", ignore=shutil.ignore_patterns("test_*.py", "__pycache__"))
        shutil.copy(ROOT / "LICENSE", root / "LICENSE")
        script = root / "install/codex.sh"
        script.write_text(script.read_text().replace("harness_note() {", "unused_note() {", 1))
        m.run("codex", *m.args("codex", "--binary", str(m.core), "--no-service"), here=root / "install")
        welcome = (m.data / "agents/codex/welcome.md").read_text()
        template = (HERE / "welcome.md").read_text()
        self.assertEqual(welcome, template.replace("{{HARNESS_TITLE}}", "Codex").replace("{{HARNESS_NOTE}}\n\n", ""))

    def test_a_plugin_harness_writes_the_welcome(self):
        m = Machine(self)
        (m.home / ".hermes").mkdir()
        (m.home / ".hermes/config.yaml").write_text("{}")
        m.run("hermes", *m.args("hermes", "--binary", str(m.core)))
        text = (m.data / "agents/hermes/welcome.md").read_text()
        self.assertIn("I'm your Hermes agent.", text)
        self.assertIn("Hermes may also send its tool steps as messages", text)

    def test_a_cursor_agent_from_before_is_told_about_trust(self):
        """Cursor opens only folders it trusts, and the settings of an agent installed before that are kept."""
        m = Machine(self)
        first = m.run("cursor", *m.args("cursor", "--binary", str(m.core), "--no-service")).stdout
        self.assertNotIn("Workspace Trust Required", first)
        settings = m.data / "agents/cursor/settings.toml"
        self.assertIn("# With --trust, Cursor trusts the folder in cwd", settings.read_text())
        command = next(line for line in settings.read_text().splitlines() if line.startswith("command = "))
        self.assertIn('"--trust", ', command)
        # The line with it that is only a comment starts nothing.
        before = settings.read_text().replace(command, f"# {command}\n" + command.replace('"--trust", ', ""))
        settings.write_text(before)
        again = m.run("cursor", "--yes", "--binary", str(m.core), "--no-service").stdout
        self.assertIn('put "--trust"\nbefore "acp" in the "command" of its settings', again)
        self.assertEqual(settings.read_text(), before)

    def test_a_run_again_keeps_the_welcome(self):
        """The person's edit stays, and an agent installed before the welcome existed is not given one: it
        has greeted its owner its own way already."""
        m = Machine(self)
        m.run("codex", *m.args("codex", "--binary", str(m.core), "--no-service"))
        welcome = m.data / "agents/codex/welcome.md"
        welcome.write_text("my own welcome\n")
        m.run("codex", *m.args("codex", "--binary", str(m.core), "--no-service"))
        self.assertEqual(welcome.read_text(), "my own welcome\n")
        welcome.unlink()
        m.run("codex", *m.args("codex", "--binary", str(m.core), "--no-service"))
        self.assertFalse(welcome.exists(), "only a first install writes it")

    def test_a_dry_run_shows_the_welcome(self):
        m = Machine(self)
        out = m.run("codex", *m.args("codex", "--binary", str(m.core), "--dry-run")).stdout
        self.assertIn(f"would write {m.data}/agents/codex/welcome.md (mode 600):", out)
        self.assertIn("    | **Hello! I'm your Codex agent.**", out)
        self.assertEqual(m.files(), [])

    def test_another_owner_stops_a_run_again(self):
        """--owner given to an agent that has settings must name the owner they hold, compared as keys,
        or the run stops before it changes anything or starts the service again."""
        m = Machine(self)
        m.run("opencode", "--yes", "--owner", NPUB, "--binary", str(m.core), "--cwd", str(m.home / "work"))
        agent = m.data / "agents/opencode"
        settings = (agent / "settings.toml").read_text()
        # The same key, as hex in either case or as the npub, is the same owner.
        indented = settings.replace(f'owner = "{NPUB_HEX}"', f'  owner = "{NPUB_HEX}"')
        self.assertNotEqual(indented, settings)
        (agent / "settings.toml").write_text(indented)
        for same in (NPUB_HEX, NPUB_HEX.upper(), NPUB, NPUB.upper()):
            with self.subTest(owner=same):
                m.log.write_text("")
                out = m.run("opencode", "--yes", "--owner", same, "--binary", str(m.core)).stdout
                self.assertIn("is the one given with --owner", out)
                self.assertIn("systemctl --user restart marmot-agent-opencode.service", m.calls())
        (agent / "settings.toml").write_text(settings)
        before = m.files()
        stamps = {p: p.stat().st_mtime_ns for p in agent.iterdir()}
        data = [BECH32.index(c) for c in NPUB[5:-6]]
        self.assertEqual(npub_with(data), NPUB)
        padded = npub_with(data[:-1] + [data[-1] | 1])
        mixed = "npub1" + NPUB[5:].upper()
        for other in (OWNER, "npub1" + "q" * 58, padded, mixed, ""):
            with self.subTest(owner=other):
                m.log.write_text("")
                result = m.run("opencode", "--yes", "--owner", other, "--binary", str(m.core), check=False)
                self.assertNotEqual(result.returncode, 0)
                self.assertTrue("belongs to another owner than --owner" in result.stderr
                                or "--owner must be a public key" in result.stderr, result.stderr)
                self.assertEqual(m.calls(), [], "no service is stopped or started")
                self.assertEqual(m.files(), before)
                self.assertEqual({p: p.stat().st_mtime_ns for p in agent.iterdir()}, stamps)
                self.assertEqual((agent / "settings.toml").read_text(), settings)
        # Settings whose owner cannot be read stop it too, rather than pass unchecked.
        (agent / "settings.toml").write_text(settings.replace(f'owner = "{NPUB_HEX}"', "owner = 42"))
        result = m.run("opencode", "--yes", "--owner", NPUB, "--binary", str(m.core), check=False)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("names no owner this script can read", result.stderr)

    def test_owner_is_required_without_a_person(self):
        m = Machine(self)
        result = m.run("codex", "--yes", "--binary", str(m.core), check=False)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("give your public key with --owner", result.stderr)

    def test_missing_harness_stops_before_anything(self):
        m = Machine(self, programs=())
        if shutil.which("codex", path=SYSTEM_PATH):
            self.skipTest("this machine has codex in /usr/bin")
        result = m.run("codex", *m.args("codex", "--binary", str(m.core)), check=False)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("missing: Codex", result.stderr)
        self.assertIn("codex login", result.stderr)
        self.assertEqual(m.files(), [])

    def test_each_missing_harness_says_how_to_get_it(self):
        hints = {"goose": ("missing: Goose", "goose configure"),
                 "antigravity": ("missing: the Antigravity CLI (agy)", "agy acp --login"),
                 "pi": ("missing: Pi", "npm install -g @earendil-works/pi-coding-agent"),
                 "openclaw": ("missing: OpenClaw", "openclaw onboard"),
                 "hermes": ("missing: Hermes", "hermes setup")}
        for harness, (missing, how) in hints.items():
            with self.subTest(harness=harness):
                m = Machine(self, programs=())
                if shutil.which(harness, path=SYSTEM_PATH):
                    self.skipTest(f"this machine has {harness} in /usr/bin")
                result = m.run(harness, *m.args(harness, "--binary", str(m.core)), check=False)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn(missing, result.stderr)
                self.assertIn(how, result.stderr)
                self.assertEqual(m.files(), [])
                self.assertEqual(m.calls(), [])

    def test_an_older_harness_is_named(self):
        m = Machine(self)
        result = m.run("pi", *m.args("pi", "--binary", str(m.core), "--dry-run"), env={"FAKE_VERSION": "1.5.9"})
        self.assertIn("Pi 1.5.9 is older than 1.6.0", result.stderr)
        result = m.run("goose", *m.args("goose", "--binary", str(m.core), "--dry-run"), env={"FAKE_VERSION": "1.60.0"})
        self.assertNotIn("older", result.stderr)
        result = m.run("antigravity", *m.args("antigravity", "--binary", str(m.core), "--dry-run"),
                       env={"FAKE_VERSION": "1.5.10"})
        self.assertIn("Antigravity 1.5.10 is older than 1.5.18", result.stderr)
        # OpenClaw refuses a plugin for a newer release than itself, so an older one is missing.
        result = m.run("openclaw", *m.args("openclaw", "--binary", str(m.core)),
                       env={"FAKE_OPENCLAW_VERSION": "2026.10.10"}, check=False)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("missing: OpenClaw 2026.11.5 or later", result.stderr)

    def test_a_harness_whose_version_fails_is_named(self):
        """A --version that fails is reported as a missing prerequisite, not an installer that ends saying
        nothing (#92): under pipefail its status used to end the run at the assignment."""
        for harness, missing in (("pi", "missing: a working Pi"), ("hermes", "missing: a working Hermes"),
                                 ("openclaw", "missing: OpenClaw 2026.11.5 or later")):
            with self.subTest(harness=harness):
                m = Machine(self)
                m.write(m.bin / harness, '#!/bin/sh\necho "v1.0.0"\nexit 3\n')
                result = m.run(harness, *m.args(harness, "--binary", str(m.core)), check=False)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn(missing, result.stderr)
                self.assertEqual(m.calls(), [])

    def test_model_options_go_with_a_container(self):
        m = Machine(self)
        for harness in CONTAINER:
            with self.subTest(harness=harness):
                result = m.run(harness, *m.args(harness, "--binary", str(m.core), "--model", "x"), check=False)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("go with --container", result.stderr)
        for harness in PLUGIN:
            with self.subTest(harness=harness):
                result = m.run(harness, *m.args(harness, "--binary", str(m.core), "--container"), check=False)
                self.assertIn(f"takes no --container", result.stderr)
                result = m.run(harness, *m.args(harness, "--binary", str(m.core), "--cwd", "/x"), check=False)
                self.assertIn("takes no --cwd", result.stderr)
        self.assertEqual(m.files(), [])

    def test_a_native_agent_stays_native(self):
        m = Machine(self)
        m.run("pi", *m.args("pi", "--binary", str(m.core), "--no-service"))
        result = m.run("pi", "--yes", "--binary", str(m.core), "--no-service", "--container", "--model-key",
                       str(m.key), check=False)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("runs the Pi on your PATH", result.stderr)
        # And one in a container stays there, run again without --container.
        m.run("goose", *m.args("goose", "--binary", str(m.core), "--no-service", container=True))
        m.run("goose", "--yes", "--binary", str(m.core), "--no-service")
        self.assertIn("goose-acp.sh", (m.data / "agents/goose/settings.toml").read_text())
        self.assertIn("MODEL_BASE_URL=", (m.data / "agents/goose/service.env").read_text())

    def test_goose_in_a_container_is_given_no_file_tool_it_cannot_reach(self):
        # Goose in its container cannot reach the loopback address the ACP driver's file tool
        # listens on, so the installer switches the tool off there; on the host it stays on (D-110).
        m = Machine(self)
        m.run("goose", *m.args("goose", "--binary", str(m.core), "--no-service", container=True))
        settings = (m.data / "agents/goose/settings.toml").read_text()
        self.assertIn("send_files = false", settings)
        m.run("opencode", *m.args("opencode", "--binary", str(m.core), "--no-service"))
        self.assertNotIn("send_files", (m.data / "agents/opencode/settings.toml").read_text())

    def test_claude_code_needs_a_stored_sign_in(self):
        m = Machine(self)
        shutil.rmtree(m.claude)
        result = m.run("claude-code", *m.args("claude-code", "--binary", str(m.core)),
                       env={"ANTHROPIC_API_KEY": "not a real key"}, check=False)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("missing: a stored Claude Code sign-in", result.stderr)
        self.assertIn("the agent's service does not get it", result.stderr)
        self.assertIn("/login", result.stderr)
        result = m.run("claude-code", *m.args("claude-code", "--binary", str(m.core)), check=False)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("missing: a Claude Code sign-in", result.stderr)
        self.assertEqual(m.files(), [])
        self.assertNotIn("not a real key", "".join(p.read_text() for p in m.dir.rglob("*") if p.is_file()
                                                    and p != m.key))

    def test_old_node(self):
        m = Machine(self)
        result = m.run("claude-code", *m.args("claude-code", "--binary", str(m.core)),
                       env={"FAKE_NODE_MAJOR": "22"}, check=False)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("missing: Node 24", result.stderr)

    def test_a_container_harness_needs_an_endpoint_and_a_model(self):
        # There is no default endpoint or model: one would send people's work to a service they did
        # not choose (D-100). Each is asked for by name, and nothing is installed without them.
        for harness in sorted(CONTAINER):
            for left_out, message in (("--model-url", "missing: a model endpoint"), ("--model", "missing: a model\n")):
                with self.subTest(harness=harness, left_out=left_out):
                    m = Machine(self)
                    args = m.args(harness, "--binary", str(m.core), container=True)
                    at = args.index(left_out)
                    del args[at:at + 2]
                    result = m.run(harness, *args, check=False)
                    self.assertNotEqual(result.returncode, 0)
                    self.assertIn(message, result.stderr)
                    self.assertIn(left_out, result.stderr, "says which option gives it")
                    self.assertEqual(m.files(), [])
                    self.assertNotIn("numes", result.stdout + result.stderr)

    def test_model_key_must_be_private(self):
        m = Machine(self)
        m.key.chmod(0o644)
        result = m.run("pi", *m.args("pi", "--binary", str(m.core), container=True), check=False)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("chmod 600", result.stderr)
        self.assertEqual(m.files(), [])

    def test_model_key_outside_the_work_folder(self):
        m = Machine(self)
        (m.home / "work").mkdir()
        key = m.home / "work/key"
        key.write_text("x")
        key.chmod(0o600)
        result = m.run("pi", "--yes", "--owner", OWNER, "--cwd", str(m.home / "work"), "--container",
                       "--model-key", str(key), "--binary", str(m.core), check=False)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("must not be inside the work folder", result.stderr)

    def test_unknown_option(self):
        m = Machine(self)
        result = m.run("codex", "--model-key", str(m.key), check=False)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("takes no --model-key", result.stderr)


class Boundaries(unittest.TestCase):
    """What keeps an install from handing a harness the keys, or another agent's service."""

    def refused(self, m: Machine, harness: str, *args: str, message: str) -> subprocess.CompletedProcess:
        result = m.run(harness, *args, check=False)
        self.assertNotEqual(result.returncode, 0, result.stdout)
        self.assertIn(message, result.stderr)
        return result

    def test_work_folder_is_compared_with_links_and_dots_resolved(self):
        m = Machine(self)
        project = m.dir / "project"
        (project / "sub").mkdir(parents=True)
        key = project / "model.key"
        key.write_text("x")
        key.chmod(0o600)
        (m.dir / "link").symlink_to(project)
        common = ["--yes", "--owner", OWNER, "--binary", str(m.core), "--container", "--model-key", str(key), *MODEL]
        inside = "must not be inside the work folder"
        # The key's folder, named through `..`, through a link, and through a link to a folder below it.
        self.refused(m, "goose", *common, "--cwd", f"{project}/sub/..", message=inside)
        self.refused(m, "goose", *common, "--cwd", str(m.dir / "link"), message=inside)
        self.refused(m, "pi", *common, "--cwd", f"{m.dir}/link/sub/../", message=inside)
        # The key named through a link from outside the work folder.
        outside = m.dir / "outside.key"
        outside.symlink_to(key)
        self.refused(m, "pi", "--yes", "--owner", OWNER, "--binary", str(m.core), "--container", "--model-key",
                     str(outside), "--cwd", str(project), message=inside)
        # The folder that holds the agents, named through a link, and a work folder inside it.
        (m.dir / "home-link").symlink_to(m.home)
        self.refused(m, "codex", "--yes", "--owner", OWNER, "--binary", str(m.core),
                     "--cwd", str(m.dir / "home-link"), message="must not hold")
        self.refused(m, "codex", "--yes", "--owner", OWNER, "--binary", str(m.core),
                     "--cwd", f"{m.home}/x/../.local/share/marmot-agent/agents/codex/work", message="must not be inside")
        self.assertEqual(m.files(), [])
        # A link to a folder that holds neither is fine, and is written resolved.
        (m.dir / "fine").mkdir()
        (m.dir / "fine-link").symlink_to(m.dir / "fine")
        m.run("pi", *common, "--cwd", f"{m.dir}/fine-link/.", "--no-service")
        self.assertIn(f'cwd = "{m.dir}/fine"', (m.data / "agents/pi/settings.toml").read_text())

    def test_the_account_home_is_written_without_links(self):
        m = Machine(self)
        link = m.dir / "home-link"
        link.symlink_to(m.home)
        m.run("codex", *m.args("codex", "--binary", str(m.core), "--no-service"), env={"HOME": str(link)})
        self.assertIn(f'home = "{m.data}/agents/codex/home"', (m.data / "agents/codex/settings.toml").read_text())

    def test_another_harness_keeps_claude_codes_packages(self):
        m = Machine(self)
        m.run("claude-code", *m.args("claude-code", "--binary", str(m.core)))
        packages = m.data / "lib/packages/claude-code/node_modules/a-package"
        self.assertTrue(packages.is_dir())
        m.run("pi", *m.args("pi", "--binary", str(m.core), container=True))
        self.assertTrue(packages.is_dir(), "installing Pi leaves the Claude Code driver's packages")
        self.assertTrue((m.data / "lib/packages/claude-code/src/main.ts").is_file())
        self.assertTrue((m.data / "lib/tools/pi/pi.sh").is_file())

    def test_a_name_belongs_to_one_harness(self):
        m = Machine(self)
        m.run("codex", *m.args("codex", "--binary", str(m.core), "--name", "helper"))
        before = m.files()
        m.log.write_text("")
        for args in (m.args("goose", "--binary", str(m.core), "--name", "helper"), ["--uninstall", "--name", "helper"]):
            with self.subTest(args=args[0]):
                self.refused(m, "goose", *args, message='the agent "helper" runs codex')
        self.assertEqual(m.files(), before)
        self.assertEqual(m.calls(), [])

    def test_a_saved_choice_is_only_data(self):
        m = Machine(self)
        work = m.home / "$(touch pwned)`touch pwned2`$HOME"
        m.run("claude-code", "--yes", "--owner", OWNER, "--binary", str(m.core), "--cwd", str(work))
        m.run("claude-code", "--yes", "--binary", str(m.core))
        self.assertTrue(work.is_dir())
        self.assertIn(f"--cwd '{work}'", (m.data / "agents/claude-code/connector").read_text())
        self.assertEqual(list(m.home.glob("pwned*")) + list(Path.cwd().glob("pwned*")), [])

    def test_a_bad_model_url_stops_before_anything(self):
        m = Machine(self)
        result = m.run("goose", *m.args("goose", "--binary", str(m.core), "--model-url", "ftp://models.example",
                                        container=True), check=False)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("--model-url must start with http:// or https://", result.stderr)
        self.assertEqual(m.files(), [])
        self.assertEqual([c for c in m.calls() if c != "docker info"], [])

    def test_a_dry_run_leaves_a_data_folder_whose_name_has_new_in_it(self):
        m = Machine(self)
        data = m.dir / "data.new.1"
        installed = data / "marmot-agent/lib/install/codex.sh"
        installed.parent.mkdir(parents=True)
        installed.write_text("installed\n")
        m.run("codex", *m.args("codex", "--binary", str(m.core), "--dry-run"), env={"XDG_DATA_HOME": str(data)})
        self.assertEqual(installed.read_text(), "installed\n")

    def test_a_work_folder_or_key_given_again_is_written_into_the_kept_settings(self):
        m = Machine(self)
        m.run("pi", *m.args("pi", "--binary", str(m.core), "--no-service", container=True))
        settings = m.data / "agents/pi/settings.toml"
        edited = settings.read_text() + "# edited\n"
        settings.write_text(edited)
        # Run again with nothing new: the settings are kept as they are.
        m.run("pi", "--yes", "--binary", str(m.core), "--no-service")
        self.assertEqual(settings.read_text(), edited)
        # A new work folder and key file: those, and nothing else, change.
        key = m.dir / "other.key"
        key.write_text("another\n")
        key.chmod(0o600)
        out = m.run("pi", "--yes", "--binary", str(m.core), "--no-service", "--cwd", str(m.dir / "elsewhere"),
                    "--model-key", str(key)).stdout
        self.assertIn("with the work folder or the model key file given now", out)
        expected = edited.replace(f'cwd = "{m.home}/work"', f'cwd = "{m.dir}/elsewhere"').replace(
            f'"{m.key}"', f'"{key}"')
        self.assertNotEqual(expected, edited)
        self.assertEqual(settings.read_text(), expected)
        self.assertIn(f"MODEL_KEY={key}", (m.data / "agents/pi/choices").read_text())
        # Once more with nothing new: kept.
        m.run("pi", "--yes", "--binary", str(m.core), "--no-service")
        self.assertEqual(settings.read_text(), expected)

    def test_a_key_the_settings_no_longer_name_is_refused(self):
        m = Machine(self)
        m.run("goose", *m.args("goose", "--binary", str(m.core), "--no-service", container=True))
        agent = m.data / "agents/goose"
        settings = agent / "settings.toml"
        settings.write_text(settings.read_text().replace(f'"{m.key}"', '"/somewhere/else.key"'))
        before = settings.read_text(), (agent / "choices").read_text()
        key = m.dir / "other.key"
        key.write_text("another\n")
        key.chmod(0o600)
        result = m.run("goose", "--yes", "--binary", str(m.core), "--no-service", "--model-key", str(key),
                       check=False)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("does not name the model key file the agent was installed with", result.stderr)
        self.assertEqual((settings.read_text(), (agent / "choices").read_text()), before)

    @staticmethod
    def imported(m: Machine, harness: str, title: str) -> tuple:
        """An install of today's connector moved over as docs/move.md says: its home where it was, and
        the settings `marmot-agent import --settings` wrote in the agent's folder."""
        old_home = m.home / f".marmot-agents/{harness}"
        (old_home / "accounts").mkdir(parents=True)
        settings = m.data / f"agents/{harness}/settings.toml"
        settings.parent.mkdir(parents=True)
        settings.write_text(f"# Imported by `marmot-agent import` from a {title} install, at 20261122T000000Z.\n"
                            f"# The home before the import is backed up in {old_home}.backup-20261122T000000Z.\n"
                            f'home = "{old_home}"\nrelays = ["wss://relay.example"]\nowner = "{OWNER}"\n'
                            '\n[connector]\n')
        return old_home, settings

    def test_another_plugin_called_marmot_is_not_replaced_unasked(self):
        """Today's connectors put a plugin called marmot into Hermes and OpenClaw (docs/move.md)."""
        m = Machine(self)
        old = m.home / ".hermes/plugins/marmot"
        old.mkdir(parents=True)
        (old / "plugin.yaml").write_text("name: marmot\ndescription: the old connector's\n")
        self.refused(m, "hermes", *m.args("hermes", "--binary", str(m.core)), message="--replace-plugin")
        self.assertEqual(m.calls(), [])
        self.assertFalse(m.data.exists())
        # Replacing it without moving the install over would make a new identity, in none of its chats.
        self.refused(m, "hermes", *m.args("hermes", "--binary", str(m.core), "--replace-plugin"),
                     message="marmot-agent import")
        self.assertEqual(m.calls(), [])
        self.assertFalse(m.data.exists())
        old_home, settings = self.imported(m, "hermes", "Hermes")
        before = settings.read_text()
        m.run("hermes", *m.args("hermes", "--binary", str(m.core), "--no-service", "--replace-plugin"))
        kept = next((m.data / "agents/hermes/backups").glob("marmot.*"))
        self.assertEqual((kept / "plugin.yaml").read_text(), "name: marmot\ndescription: the old connector's\n")
        self.assertIn("marmot-agent's local socket", (old / "plugin.yaml").read_text())
        # The imported identity and home are kept, and the gateway points at that home.
        config = m.home / ".hermes/config.yaml"
        self.assertEqual(json.loads(config.read_text())["platforms"]["marmot"]["home"], str(old_home))
        self.assertEqual(settings.read_text(), before)
        self.assertFalse([c for c in m.calls() if c.startswith("marmot-agent init")])
        self.assertFalse((m.data / "agents/hermes/home").exists())
        self.assertEqual((m.data / "agents/hermes/harness").read_text(), "hermes\n")
        # Again, and then uninstalled: the same home, and no identity made.
        m.run("hermes", "--yes", "--binary", str(m.core), "--no-service")
        self.assertEqual(json.loads(config.read_text())["platforms"]["marmot"]["home"], str(old_home))
        self.assertFalse([c for c in m.calls() if c.startswith("marmot-agent init")])
        m.run("hermes", "--uninstall")
        self.assertNotIn("marmot", json.loads(config.read_text())["platforms"])

    def test_a_failed_hermes_replacement_puts_the_old_plugin_back(self):
        """Our plugin goes in place of the old one first; if a step after fails, both the old plugin and
        Hermes's settings come back, and run again, it finishes the move."""
        m = Machine(self)
        old = m.home / ".hermes/plugins/marmot"
        old.mkdir(parents=True)
        (old / "plugin.yaml").write_text("name: marmot\ndescription: the old connector's\n")
        self.imported(m, "hermes", "Hermes")
        config, env = m.home / ".hermes/config.yaml", m.home / ".hermes/.env"
        config.write_text(json.dumps({"plugins": {"enabled": ["marmot"]}, "platforms": {"marmot": {"enabled": True}}}))
        env.write_text(f"MARMOT_ALLOWED_USERS={OWNER}\n")
        before = config.read_text(), env.read_text()
        args = m.args("hermes", "--binary", str(m.core), "--no-service", "--replace-plugin")
        result = m.run("hermes", *args, env={"FAKE_HERMES_FAIL": "plugins enable"}, check=False)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("hermes plugins enable marmot", m.calls())
        self.assertEqual((old / "plugin.yaml").read_text(), "name: marmot\ndescription: the old connector's\n")
        self.assertEqual((config.read_text(), env.read_text()), before)
        backups = m.data / "agents/hermes/backups"
        self.assertIn("put your Hermes's settings and its old plugin back", result.stderr)
        self.assertIn(str(next(backups.glob("marmot.*"))), result.stderr)
        self.assertFalse((m.data / "agents/hermes/plugin-change").exists())
        m.run("hermes", *args)
        self.assertIn("marmot-agent's local socket", (old / "plugin.yaml").read_text())
        self.assertIn("MARMOT_ALLOW_ALL_USERS=true", env.read_text())

    def test_a_move_given_up_is_not_put_back_later(self):
        """A move killed part way, then given up as docs/move.md says (--uninstall, and the copies listed in
        before-move put back), is forgotten: a later move that fails puts back what the gateway had then,
        not what it had before the first."""
        m = Machine(self)
        hermes = m.home / ".hermes"
        old = hermes / "plugins/marmot"
        old.mkdir(parents=True)
        (old / "plugin.yaml").write_text("name: marmot\ndescription: the old connector's\n")
        self.imported(m, "hermes", "Hermes")
        config = hermes / "config.yaml"
        config.write_text(json.dumps({"plugins": {"enabled": ["marmot"]}, "platforms": {"marmot": {"enabled": True}}}))
        (hermes / ".env").write_text(f"MARMOT_ALLOWED_USERS={OWNER}\n")
        args = m.args("hermes", "--binary", str(m.core), "--no-service", "--replace-plugin")
        killed = m.run("hermes", *args, env={"FAKE_HERMES_KILL": "plugins enable"}, check=False)
        self.assertEqual(killed.returncode, -9, killed.stderr)
        agent = m.data / "agents/hermes"
        self.assertTrue((agent / "plugin-change").exists())
        uninstalled = m.run("hermes", "--uninstall")
        self.assertFalse((agent / "plugin-change").exists())
        self.assertIn("plugin-change", uninstalled.stdout)
        for line in (agent / "backups/before-move").read_text().splitlines():
            kind, path, copy = line.split("\t")
            if kind == "folder":
                shutil.rmtree(path, ignore_errors=True)
                shutil.copytree(copy, path)
            else:
                shutil.copy(copy, path)
        self.assertEqual((old / "plugin.yaml").read_text(), "name: marmot\ndescription: the old connector's\n")
        # The person goes on with the old connector, and adds a platform.
        now = {"plugins": {"enabled": ["marmot"]}, "platforms": {"marmot": {"enabled": True}, "telegram": {"enabled": True}}}
        config.write_text(json.dumps(now))
        failed = m.run("hermes", *args, env={"FAKE_HERMES_FAIL": "plugins enable"}, check=False)
        self.assertNotEqual(failed.returncode, 0)
        self.assertEqual(json.loads(config.read_text()), now)
        self.assertEqual((old / "plugin.yaml").read_text(), "name: marmot\ndescription: the old connector's\n")

    def test_settings_imported_for_another_harness_are_refused(self):
        m = Machine(self)
        self.imported(m, "hermes", "OpenClaw")
        self.refused(m, "hermes", *m.args("hermes", "--binary", str(m.core)),
                     message="were imported from a OpenClaw install, not from a Hermes install")

    @unittest.skipUnless(REAL_NODE, "the OpenClaw installer reads JSON with node")
    def test_another_openclaw_plugin_called_marmot_is_not_replaced_unasked(self):
        m = Machine(self)
        old = m.home / ".openclaw/extensions/marmot"
        old.mkdir(parents=True)
        (old / "package.json").write_text(json.dumps({"name": "@marmot-protocol/openclaw-marmot"}))
        self.refused(m, "openclaw", *m.args("openclaw", "--binary", str(m.core)), message="--replace-plugin")
        self.assertEqual(m.calls(), [])
        old_home, settings = self.imported(m, "openclaw", "OpenClaw")
        # Today's connector points the channel at its home, which the import keeps, with its socket, its
        # account and who may write, as its installer and the person set them.
        old_channel = {"enabled": True, "home": str(old_home), "socketPath": f"{old_home}/dev/wn-agent.sock",
                       "accountIdHex": "ab" * 32, "dm": {"allowFrom": [OWNER]},
                       "senderPolicy": {"allowedUsers": [OWNER]}}
        (m.home / ".openclaw/openclaw.json").write_text(json.dumps({"channels": {"marmot": old_channel}}))
        m.run("openclaw", *m.args("openclaw", "--binary", str(m.core), "--no-service", "--replace-plugin"))
        kept = next((m.data / "agents/openclaw/backups").glob("marmot.*"))
        self.assertEqual(json.loads((kept / "package.json").read_text())["name"], "@marmot-protocol/openclaw-marmot")
        config = json.loads((m.home / ".openclaw/openclaw.json").read_text())
        self.assertEqual(config["channels"]["marmot"], {"enabled": True, "home": str(old_home)})
        self.assertFalse([c for c in m.calls() if c.startswith("marmot-agent init")])
        m.run("openclaw", "--uninstall")
        self.assertNotIn("marmot", json.loads((m.home / ".openclaw/openclaw.json").read_text())["channels"])

    @staticmethod
    def old_openclaw(m: Machine):
        """An OpenClaw with today's connector's plugin in it, its channel as that plugin's installer and the
        person set it, and the install imported. Gives the old home, the channel and the plugin's folder."""
        old = m.home / ".openclaw/extensions/marmot"
        old.mkdir(parents=True)
        (old / "package.json").write_text(json.dumps({"name": "@marmot-protocol/openclaw-marmot"}))
        old_home, _ = Boundaries.imported(m, "openclaw", "OpenClaw")
        old_channel = {"enabled": True, "home": str(old_home), "socketPath": f"{old_home}/dev/wn-agent.sock",
                       "accountIdHex": "ab" * 32, "dm": {"allowFrom": [OWNER]},
                       "senderPolicy": {"allowedUsers": [OWNER]}}
        (m.home / ".openclaw/openclaw.json").write_text(json.dumps({"channels": {"marmot": old_channel}}))
        return old_home, old_channel, old

    @unittest.skipUnless(REAL_NODE, "the OpenClaw installer reads JSON with node")
    def test_an_openclaw_plugin_too_old_to_load_is_replaced(self):
        """A gateway that runs loads the old plugin again once its channel is out. Where this OpenClaw cannot load it,
        the command that took the channel out fails."""
        m = Machine(self)
        old_home, _, _ = self.old_openclaw(m)
        out = m.run("openclaw", *m.args("openclaw", "--binary", str(m.core), "--no-service", "--replace-plugin"),
                    env={"FAKE_OPENCLAW_NOT_APPLIED": "config unset channels.marmot"}).stdout
        self.assertIn("the old plugin's settings are out all the same", out)
        config = json.loads((m.home / ".openclaw/openclaw.json").read_text())
        self.assertEqual(config["channels"]["marmot"], {"enabled": True, "home": str(old_home)})

    @unittest.skipUnless(REAL_NODE, "the OpenClaw installer reads JSON with node")
    def test_a_failed_openclaw_replacement_puts_the_old_plugin_back(self):
        """The old channel comes out before our plugin goes in; if either fails, both are as they were."""
        for step in ("config unset channels.marmot", "plugins install"):
            with self.subTest(step):
                self.fails_to_replace(step)

    def fails_to_replace(self, step):
        m = Machine(self)
        _, old_channel, old = self.old_openclaw(m)
        result = m.run("openclaw", *m.args("openclaw", "--binary", str(m.core), "--no-service", "--replace-plugin"),
                       env={"FAKE_OPENCLAW_FAIL": step}, check=False)
        self.assertNotEqual(result.returncode, 0)
        self.assertNotIn("the old plugin's settings are out all the same", result.stdout)
        self.assertIn("openclaw config unset channels.marmot", m.calls())
        config = json.loads((m.home / ".openclaw/openclaw.json").read_text())
        self.assertEqual(config["channels"]["marmot"], old_channel)
        self.assertEqual(json.loads((old / "package.json").read_text())["name"], "@marmot-protocol/openclaw-marmot")
        # It says so, and where the copies are, should putting them back fail.
        backups = m.data / "agents/openclaw/backups"
        self.assertIn("put your OpenClaw's settings and its old plugin back", result.stderr)
        self.assertIn(str(next(backups.glob("openclaw.json.*"))), result.stderr)
        self.assertIn(str(next(backups.glob("marmot.*"))), result.stderr)
        # Run again, it finishes the move.
        m.run("openclaw", *m.args("openclaw", "--binary", str(m.core), "--no-service", "--replace-plugin"))
        config = json.loads((m.home / ".openclaw/openclaw.json").read_text())
        self.assertEqual(set(config["channels"]["marmot"]), {"enabled", "home"})

    def test_the_openclaw_channel_keys_are_our_plugins(self):
        """What a half-done move leaves is what our plugin's channel schema does not take."""
        schema = json.loads((ROOT / "packages/openclaw/openclaw.plugin.json").read_text())
        keys = set(schema["channelConfigs"]["marmot"]["schema"]["properties"])
        line = next(l for l in (ROOT / "install/openclaw.sh").read_text().splitlines() if l.startswith("OUR_CHANNEL_KEYS="))
        self.assertEqual(set(line.split("=", 1)[1].strip('"').split()), keys)

    @unittest.skipUnless(REAL_NODE, "the OpenClaw installer reads JSON with node")
    def test_a_half_done_openclaw_move_is_finished(self):
        """Our plugin in, and the old plugin's settings left in its channel, which OpenClaw then refuses to
        read or change at all: a run takes out what our plugin does not take, from the file itself."""
        m = Machine(self)
        old_home, old_channel, old = self.old_openclaw(m)
        (old / "package.json").write_text(json.dumps({"name": "marmot-agent-openclaw"}))
        config_file = m.home / ".openclaw/openclaw.json"
        mine = {"channels": {"marmot": old_channel, "other": {"token": "theirs"}}, "gateway": {"port": 18789}}
        config_file.write_text(json.dumps(mine))
        # A run whose core is refused has changed nothing there either (D-226).
        m.run("codex", *m.args("codex", "--binary", str(m.core), "--no-service"))
        m.write(m.dir / "older", OLDER_CORE)
        self.refused(m, "openclaw", *m.args("openclaw", "--binary", str(m.dir / "older"), "--replace-plugin"),
                     message="nothing was installed: ")
        self.assertEqual(json.loads(config_file.read_text()), mine)
        out = m.run("openclaw", *m.args("openclaw", "--binary", str(m.core), "--no-service", "--replace-plugin",
                                       "--dry-run")).stdout
        self.assertIn("would take accountIdHex, dm, senderPolicy, socketPath out of channels.marmot", out)
        self.assertEqual(json.loads(config_file.read_text()), mine)
        out = m.run("openclaw", *m.args("openclaw", "--binary", str(m.core), "--no-service", "--replace-plugin")).stdout
        config = json.loads(config_file.read_text())
        self.assertEqual(config["channels"]["marmot"], {"enabled": True, "home": str(old_home)})
        self.assertEqual(config["channels"]["other"], {"token": "theirs"})
        self.assertEqual(config["gateway"], {"port": 18789})
        self.assertIn("accountIdHex, dm, senderPolicy, socketPath", out)
        # The copy kept first has them.
        kept = sorted((m.data / "agents/openclaw/backups").glob("openclaw.json.*"))
        self.assertEqual(len(kept), 2)
        self.assertEqual(json.loads(kept[0].read_text()), mine)
        self.assertNotIn("openclaw config unset channels.marmot", m.calls())

    @unittest.skipUnless(REAL_NODE, "the OpenClaw installer reads JSON with node")
    def test_a_half_done_openclaw_move_that_goes_back_keeps_the_old_settings(self):
        """A run killed while it puts a failed move back can leave the old settings with our plugin still in, which
        looks like a half-done move. A run with another core puts the old plugin back first (upgrade_begin): then the
        settings are that plugin's again, and nothing is taken out of them."""
        m = Machine(self)
        _, old_channel, old = self.old_openclaw(m)
        args = m.args("openclaw", "--binary", str(m.core), "--replace-plugin")
        fails = {"FAKE_OPENCLAW_FAIL": "config set channels.marmot"}
        m.save_state("before")
        m.run("openclaw", *args, env=fails, stop=("KILL", 0), check=False)
        last = int(m.steps.read_text())
        m.restore_state("before")
        m.run("openclaw", *args, env=fails, stop=("KILL", last), check=False)
        # What putting it back does first.
        _, config_file, copy = (m.data / "agents/openclaw/plugin-change").read_text().splitlines()[0].split("\t")
        shutil.copy(copy, config_file)
        self.assertIn("marmot-agent-openclaw", (old / "package.json").read_text())
        m.write(m.core, FAKE_CORE + "# another\n")
        m.run("openclaw", *args, env={"FAKE_OPENCLAW_FAIL": "plugins install"}, check=False)
        self.assertIn("@marmot-protocol/openclaw-marmot", (old / "package.json").read_text())
        self.assertEqual(json.loads(Path(config_file).read_text())["channels"]["marmot"], old_channel)

    @unittest.skipUnless(REAL_NODE, "the OpenClaw installer reads JSON with node")
    def test_an_openclaw_plugin_found_in_a_load_path_counts(self):
        """OpenClaw loads a plugin from plugins.load.paths with no install record, in place of one it installed;
        also a checkout of ours, by its package name, which would stay in place of the one installed (#92)."""
        for package in ("@marmot-protocol/openclaw-marmot", "marmot-agent-openclaw"):
            with self.subTest(package=package):
                m = Machine(self)
                found = m.home / "plugins/marmot"
                found.mkdir(parents=True)
                (found / "package.json").write_text(json.dumps({"name": package}))
                (m.home / ".openclaw").mkdir()
                (m.home / ".openclaw/openclaw.json").write_text(
                    json.dumps({"plugins": {"load": {"paths": [str(found)]}}}))
                self.imported(m, "openclaw", "OpenClaw")
                result = self.refused(m, "openclaw",
                                      *m.args("openclaw", "--binary", str(m.core), "--replace-plugin"),
                                      message="plugins.load.paths")
                self.assertIn(str(found), result.stderr)
                self.assertEqual(m.calls(), [])

    def test_one_gateway_serves_one_agent(self):
        m = Machine(self)
        m.run("hermes", *m.args("hermes", "--binary", str(m.core), "--no-service"))
        before = (m.home / ".hermes/config.yaml").read_text()
        self.refused(m, "hermes", *m.args("hermes", "--binary", str(m.core), "--name", "second"),
                     message="already connects to the agent whose home is")
        self.assertEqual((m.home / ".hermes/config.yaml").read_text(), before)
        # Uninstalling the second leaves the first in place.
        m.run("hermes", "--uninstall", "--name", "second")
        self.assertEqual((m.home / ".hermes/config.yaml").read_text(), before)

    def test_goose_needs_x86_64(self):
        m = Machine(self)
        result = m.run("goose", *m.args("goose", "--binary", str(m.core), container=True),
                       env={"MARMOT_AGENT_MACHINE": "aarch64"}, check=False)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("x86_64 only", result.stderr)
        self.assertEqual(m.files(), [])

    def test_without_a_service_the_launcher_has_the_environment(self):
        m = Machine(self)
        out = m.run("goose", *m.args("goose", "--binary", str(m.core), "--no-service",
                                     "--model-url", "https://models.example/v1", container=True)).stdout
        start = m.data / "agents/goose/start"
        self.assertIn(f"Run it with: {start}", out)
        m.log.write_text("")
        subprocess.run([str(start)], check=True, env={"PATH": SYSTEM_PATH, "FAKE_LOG": str(m.log)})
        self.assertIn("with MODEL_BASE_URL=https://models.example/v1", m.calls())


class Moved(unittest.TestCase):
    """An install of today's coding connector moved over (D-160): `marmot-agent import <old home> --settings
    <the agent's settings>`, then the harness's installer, with no flag of its own. It runs the core, and for
    Claude Code its connector, as the agent's services, on the settings the import wrote, unchanged, and the
    identity in the old home; it never runs `init`. The new core's first open of the old home is copied, and
    put back should the install fail after it (D-159), even with that core installed for another agent."""

    # Each coding harness, with the import's title for its connector and the section it writes for it.
    SECTIONS = {
        "codex": ("Codex", '[codex]\ncwd = "{cwd}"\n'),
        "opencode": ("OpenCode", '[acp]\nname = "opencode"\ncommand = ["opencode", "acp"]\ncwd = "{cwd}"\n'),
        "goose": ("Goose", '[acp]\nname = "goose"\ncommand = ["goose", "acp"]\ncwd = "{cwd}"\n'),
        "pi": ("Pi", '[pi]\ncwd = "{cwd}"\n'),
        "claude-code": ("Claude Code", "[connector]\n"),
    }
    # The import's name for each connector (Connector in crates/marmot-agent/src/import/mod.rs).
    CONNECTORS = {"codex": "Codex", "opencode": "OpenCode", "goose": "Goose", "pi": "Pi", "claude-code": "Claude"}

    @classmethod
    def moved(cls, m: Machine, harness: str, cwd=None, title=None, section=None) -> tuple:
        """The old home as today's connector left it, with a store wn-agent opened, and the settings the
        import writes for the harness, in the agent's folder (docs/move.md)."""
        own_title, own_section = cls.SECTIONS[harness]
        cwd = cwd or str(m.home / "work")
        old_home = m.home / f".marmot-agents/{harness}"
        store = old_home / "accounts/agent"
        store.mkdir(parents=True)
        for name, text in (("session.sqlite", "wn-agent\n"), ("session.sqlite-wal", "wn-agent\n"),
                           ("secret.json", "not a real secret\n")):
            (store / name).write_text(text)
            (store / name).chmod(0o600)
        for folder in (old_home, old_home / "accounts", store):
            folder.chmod(0o700)
        settings = m.data / f"agents/{harness}/settings.toml"
        settings.parent.mkdir(parents=True)
        settings.write_text(
            f"# Imported by `marmot-agent import` from a {title or own_title} install, at 20261126T090000Z.\n"
            f"# The home before the import is backed up in {old_home}.backup-20261126T090000Z.\n"
            f'home = "{old_home}"\nrelays = ["wss://relay.example"]\nowner = "{OWNER}"\n'
            f'prompt = {{ people = ["{OWNER}", "{"ef" * 32}"] }}\napprove = "owner"\ninvite = ["{"ef" * 32}"]\n'
            "# Only the folders the old connector let files be sent from; never the working folder.\n"
            f'files_from = ["{m.home / "media"}"]\n\n' + (section or own_section).format(cwd=cwd))
        settings.chmod(0o600)
        return old_home, settings

    @staticmethod
    def store(old_home: Path) -> str:
        """Which core's store the old home has, as its database and -wal file say, or what is wrong."""
        store = old_home / "accounts/agent"
        found = {(store / n).read_text().strip() for n in ("session.sqlite", "session.sqlite-wal")}
        if (store / "secret.json").read_text() != "not a real secret\n":
            return "its secret is gone or changed"
        return found.pop() if len(found) == 1 else f"mixed: {sorted(found)}"

    @staticmethod
    def args(m: Machine, harness: str, *more: str) -> list:
        """What a person moving over gives: no --owner, which the settings name; --cwd for Claude Code
        only, whose connector takes it on its command line."""
        cwd = ["--cwd", str(m.home / "work")] if harness in SOCKET else []
        return ["--yes", "--binary", str(m.core), *cwd, *more]

    @staticmethod
    def another_agent(m: Machine) -> None:
        """Another agent installed first, with the same core: the move's core is not new to the account."""
        m.run("cursor", *m.args("cursor", "--binary", str(m.core), "--name", "other"))
        m.log.write_text("")

    def test_the_import_names_each_harness_as_its_installer_reads_it(self):
        """The installers know imported settings by the first line the import writes, with the title of the
        connector, which must be the installer's HARNESS_TITLE: read from both sides' sources, as the real
        import needs today's connector to run."""
        source = (ROOT / "crates/marmot-agent/src/import/mod.rs").read_text()
        self.assertIn('"# Imported by `marmot-agent import` from a {} install, at {}.\\n\\\n', source)
        for harness, (title, _) in self.SECTIONS.items():
            with self.subTest(harness=harness):
                self.assertIn(f'            Self::{self.CONNECTORS[harness]} => "{title}",\n', source)

    def test_each_coding_harness_takes_an_install_moved_over(self):
        for harness in self.SECTIONS:
            with self.subTest(harness=harness):
                m = Machine(self)
                m.write(m.bin / "systemctl", FAKE_SYSTEMCTL_STORE)
                self.another_agent(m)
                old_home, settings = self.moved(m, harness)
                before = settings.read_text()
                agent = m.data / "agents" / harness
                out = m.run(harness, *self.args(m, harness)).stdout
                self.assertIn(f"using the settings marmot-agent import wrote in {settings}", out)
                self.assertIn(f"the agent keeps the identity it was imported with, in {old_home}", out)
                # The settings as the import wrote them, the identity in the old home, and no init.
                self.assertEqual(settings.read_text(), before)
                self.assertFalse([c for c in m.calls() if c.startswith("marmot-agent init")])
                self.assertFalse((agent / "home").exists())
                self.assertFalse((agent / "public-key").exists())
                self.assertEqual((agent / "harness").read_text(), f"{harness}\n")
                # The core, and Claude Code's connector, run as the agent's services, on that home.
                self.assertIn(f"run '{settings}'", (agent / "start").read_text())
                units = [f"marmot-agent-{harness}.service"]
                if harness in SOCKET:
                    units.append(f"marmot-agent-{harness}-connector.service")
                    connector = (agent / "connector").read_text()
                    self.assertIn(f"--home '{old_home}' --cwd '{m.home / 'work'}'", connector)
                for unit in units:
                    self.assertTrue((m.units / unit).is_file(), unit)
                self.assertIn(f"systemctl --user enable {' '.join(units)}", m.calls())
                self.assertIn(f"systemctl --user restart {' '.join(units)}", m.calls())
                # Its first start was copied first, though the core was there already (D-159), and the copy
                # is gone once the move is done.
                self.assertIn("kept a copy of the agent's account home", out)
                self.assertEqual(self.store(old_home), "new")
                self.assertFalse((m.data / "upgrade").exists())
                self.assertTrue((agent / "moved").is_file())
                # Again: the same settings and home, no init, and no copy, the store being the core's now.
                m.log.write_text("")
                again = m.run(harness, *self.args(m, harness)).stdout
                self.assertEqual(settings.read_text(), before)
                self.assertNotIn("kept a copy", again)
                self.assertFalse([c for c in m.calls() if c.startswith("marmot-agent init")])
                self.assertFalse((agent / "home").exists())

    def test_a_failure_after_the_first_start_puts_back_the_old_connectors_store(self):
        """The new core opened the old home and then failed, or a later step did: the home is put back as
        the import left it, the agent left stopped, and run again once fixed, the move is done. A core that
        stops or is not ready in time fails its systemctl restart (Type=notify), and Claude Code's connector
        that never connects is waited for, up to a bound (D-178): either is a failed start, not a move done."""
        for harness, fail, said in (
                ("codex", {"FAKE_FAIL": "systemctl --user restart"},
                 "the agent's core did not start: it stopped, or did not say it was ready within 120 seconds"),
                ("claude-code", {"FAKE_FAIL": "systemctl --user restart"}, "failing, as asked"),
                ("claude-code", {"FAKE_NOT_READY": "connector", "MARMOT_AGENT_READY_WAIT": "1"},
                 "the Claude Code connector did not connect to the agent's core within 1 seconds "
                 "(its logs: journalctl --user -u marmot-agent-claude-code-connector)")):
            with self.subTest(harness=harness, fail=fail):
                m = Machine(self)
                m.write(m.bin / "systemctl", FAKE_SYSTEMCTL_STORE)
                self.another_agent(m)
                old_home, settings = self.moved(m, harness)
                before = settings.read_text()
                agent = m.data / "agents" / harness
                failed = m.run(harness, *self.args(m, harness), env=fail, check=False)
                self.assertNotEqual(failed.returncode, 0)
                self.assertIn(said, failed.stderr)
                self.assertIn(f"put back the account home {old_home}", failed.stdout)
                self.assertEqual(self.store(old_home), "wn-agent", failed.stderr)
                self.assertEqual(mode(old_home / "accounts/agent/secret.json"), 0o600)
                self.assertIn(f'the agent "{harness}" is left stopped, its account home as marmot-agent import left it',
                              failed.stderr)
                self.assertNotIn("systemctl --user start", failed.stderr)
                # Its new services do not start at the next login, before the installer runs again.
                for unit in [f"marmot-agent-{harness}.service"] + ([f"marmot-agent-{harness}-connector.service"]
                                                                   if harness in SOCKET else []):
                    self.assertIn(f"systemctl --user disable {unit}", m.calls())
                self.assertFalse((m.data / "upgrade").exists())
                self.assertFalse((agent / "moved").exists())
                self.assertEqual(settings.read_text(), before)
                m.run(harness, *self.args(m, harness))
                self.assertEqual(self.store(old_home), "new")
                self.assertTrue((agent / "moved").is_file())
                self.assertEqual(settings.read_text(), before)

    def test_settings_imported_for_another_harness_are_refused(self):
        """Before anything is changed: Codex's settings in OpenCode's agent folder, or in Cursor's, whose
        harness has no connector today."""
        for harness in ("opencode", "cursor", "claude-code"):
            with self.subTest(harness=harness):
                m = Machine(self)
                _, settings = self.moved(m, "codex")
                if harness != "codex":
                    settings.parent.rename(m.data / "agents" / harness)
                settings = m.data / "agents" / harness / "settings.toml"
                before = settings.read_text()
                result = m.run(harness, *self.args(m, harness), check=False)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("were imported from a Codex install, not from a", result.stderr)
                self.assertEqual(m.calls(), [])
                self.assertEqual(settings.read_text(), before)
                self.assertEqual(sorted(p.name for p in settings.parent.iterdir()), ["settings.toml"])

    def test_the_program_the_import_carried_over_is_the_one_checked(self):
        """The old service's harness program, carried over as a whole path, need not be on PATH; one the
        settings name that is not there stops the install, before anything changes."""
        for harness, section in (("codex", '[codex]\nprogram = "{program}"\ncwd = "{cwd}"\n'),
                                 ("goose", '[acp]\nname = "goose"\ncommand = ["{program}", "acp"]\ncwd = "{cwd}"\n')):
            with self.subTest(harness=harness):
                m = Machine(self, programs=())
                program = m.dir / "elsewhere" / harness
                program.parent.mkdir()
                _, settings = self.moved(m, harness, section=section.replace("{program}", str(program)))
                result = m.run(harness, *self.args(m, harness), check=False)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("get what is missing above", result.stderr)
                self.assertEqual(m.calls(), [])
                m.write(program, FAKE_VERSIONED.format(version=" 1.59.2"))
                out = m.run(harness, *self.args(m, harness)).stdout
                if harness == "goose":
                    self.assertIn(f"found Goose 1.59.2 at {program}", out)
                self.assertIn(f"systemctl --user restart marmot-agent-{harness}.service", m.calls())

    def test_a_work_folder_holding_or_inside_the_old_home_or_its_backup_is_refused(self):
        """The old home and the import's backup of it stay out of the installer's data folder, and hold the
        agent's keys: the harness, which reads anything in its work folder, never works in or above one."""
        for harness in ("codex", "claude-code"):
            for name in ("home", "inside", "parent", "backup"):
                with self.subTest(harness=harness, folder=name):
                    m = Machine(self)
                    old_home = m.home / f".marmot-agents/{harness}"
                    backup = Path(f"{old_home}.backup-20261126T090000Z")
                    cwd = {"home": old_home, "inside": old_home / "work", "parent": old_home.parent,
                           "backup": backup}[name]
                    _, settings = self.moved(m, harness, cwd=str(cwd))
                    backup.mkdir()
                    before = settings.read_text()
                    args = ["--cwd", str(cwd)] if harness in SOCKET else []
                    result = m.run(harness, "--yes", "--binary", str(m.core), *args, check=False)
                    self.assertNotEqual(result.returncode, 0)
                    kept = backup if name == "backup" else old_home
                    self.assertIn(f"must not hold or be inside {kept}, which holds the agent's keys", result.stderr)
                    self.assertEqual((m.calls(), settings.read_text()), ([], before))
                    self.assertEqual(sorted(p.name for p in settings.parent.iterdir()), ["settings.toml"])

    def test_a_work_folder_written_with_an_escape_is_refused(self):
        """The installer reads the settings' cwd as written, and the core decodes it as TOML: an escape could
        name the old home to the core and something else to the installer's check, so one is refused."""
        m = Machine(self)
        _, settings = self.moved(m, "codex", cwd=str(m.home / "work"))
        escaped = settings.read_text().replace(f'cwd = "{m.home / "work"}"', 'cwd = "\\u002emarmot-agents/codex"')
        settings.write_text(escaped)
        result = m.run("codex", *self.args(m, "codex"), check=False)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("holds a backslash: write the folder without escapes", result.stderr)
        self.assertEqual((m.calls(), settings.read_text()), ([], escaped))

    def test_a_work_folder_the_import_left_is_kept_and_checked_as_cwd_is(self):
        """The import's work folder is your home unless it was given --cwd, which holds the agents' folder:
        refused before anything is changed. Until the move is done, --cwd does not rewrite the settings the
        import wrote; the folder is changed there. Claude Code's connector needs --cwd, which the settings
        do not say."""
        m = Machine(self)
        _, settings = self.moved(m, "codex", cwd=str(m.home))
        before = settings.read_text()
        result = m.run("codex", *self.args(m, "codex"), check=False)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn(f"the work folder the import wrote in {settings}, {m.home} (write another there as cwd), "
                      "must not hold", result.stderr)
        self.assertEqual((m.calls(), settings.read_text()), ([], before))
        refused = m.run("codex", *self.args(m, "codex", "--cwd", str(m.home / "work")), check=False)
        self.assertNotEqual(refused.returncode, 0)
        self.assertIn("names the work folder the import wrote; to change it, write it there as cwd", refused.stderr)
        self.assertEqual((m.calls(), settings.read_text()), ([], before))
        settings.write_text(before.replace(f'cwd = "{m.home}"', f'cwd = "{m.home / "work"}"'))
        m.run("codex", *self.args(m, "codex"))
        # Once the move is done, --cwd given again replaces the folder, as for any agent.
        m.run("codex", *self.args(m, "codex", "--cwd", str(m.home / "other")))
        self.assertIn(f'cwd = "{m.home / "other"}"', settings.read_text())
        m = Machine(self)
        self.moved(m, "claude-code")
        result = m.run("claude-code", "--yes", "--binary", str(m.core), check=False)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("give --cwd, the folder Claude Code works in", result.stderr)
        self.assertEqual(m.calls(), [])


class Interrupted(unittest.TestCase):
    """A move from today's connector's plugin (--replace-plugin) stopped at any step leaves the gateway
    with the old plugin or ours, set up to start, and the same command run again finishes the move. Each
    run is stopped at one step, for every step the script takes: by SIGTERM, after which it puts back
    what it changed, and by SIGKILL, after which the next run finishes the change or, should that fail,
    puts back what the killed run found. Ours is the move finished: our plugin set up to start, and the
    core's service enabled and started. A run killed after ours is in and before the core is started
    leaves the change noted as under way, and the next run finishes it."""

    # Our plugin is in, set up to start, and the core it points at is not yet: a SIGKILL may leave it,
    # with the change noted as under way, so that the next run finishes it.
    STARTING = "ours, its core not started"

    def every_step(self, harness: str, make, state, done, fail: dict, windows=(), mv=None) -> None:
        """make(m) sets up the old install and gives what state(m, made) and done(m, made) need. state
        says "old", "ours" (our plugin in and set up to start; the core's service is checked here) or
        what is wrong; done lists what else is wrong once the move is finished. fail is the environment
        that makes the stand-in fail a step that comes after the old plugin is out. windows are states a
        SIGKILL may leave that no order of the gateway's own commands avoids, each left by exactly one
        step, and finished by the next run. mv, given, stands in for mv."""

        def machine() -> Machine:
            m = Machine(self)
            if mv:
                m.write(m.bin / "mv", mv)
            return m

        m = machine()
        made = make(m)
        args = m.args(harness, "--binary", str(m.core), "--replace-plugin")
        m.run(harness, *args, stop=("KILL", 0))
        steps = int(m.steps.read_text())
        self.assertGreater(steps, 10)
        cases = [(signal, step) for signal in ("TERM", "KILL") for step in range(1, steps + 1)]
        agent = f"agents/{harness}"

        def started(m: Machine) -> bool:
            unit = f"marmot-agent-{harness}.service"
            calls = m.calls()
            return f"systemctl --user enable {unit}" in calls and f"systemctl --user restart {unit}" in calls

        def full(m: Machine, made) -> str:
            after = state(m, made)
            return self.STARTING if after == "ours" and not started(m) else after

        def snapshot(path: Path):
            if path.is_dir():
                return {str(f.relative_to(path)): f.read_text() for f in sorted(path.rglob("*")) if f.is_file()}
            return path.read_text() if path.is_file() else None

        def found(m: Machine) -> dict:
            """What the move changes, as the gateway has it."""
            gateway, changed = CHANGED[harness]
            return {str(m.home / gateway / name): snapshot(m.home / gateway / name) for name in changed}

        def finished(m: Machine, made, before: dict) -> list:
            """What is wrong once a run said it finished: the move, and the copies going back names."""
            wrong = [] if full(m, made) == "ours" else [full(m, made)]
            wrong += done(m, made)
            if (m.data / agent / "plugin-change").exists():
                wrong.append("the change is still marked as under way")
            if (m.data / agent / "backups/.copying").exists():
                wrong.append("a copy half made is left")
            # Going back puts each copy before-move lists in its place (docs/move.md): what the gateway had.
            listed = m.data / agent / "backups/before-move"
            lines = [line.split("\t") for line in listed.read_text().splitlines()] if listed.exists() else []
            if not lines:
                wrong.append("no list of the copies kept before the move")
            for kind, path, copy in lines:
                if not copy or snapshot(Path(copy)) != before.get(path):
                    wrong.append(f"before-move does not keep {path} as it was")
            if sorted(path for _, path, _ in lines) != sorted(before):
                wrong.append(f"before-move lists {[path for _, path, _ in lines]}, not {sorted(before)}")
            return wrong

        def setup(m: Machine):
            if mv:
                m.write(m.bin / "mv", mv)
            made = make(m)
            return made, found(m), m.args(harness, "--binary", str(m.core), "--replace-plugin")

        def one(m: Machine, prepared, case):
            made, before, m_args = prepared
            signal, step = case
            stopped = m.run(harness, *m_args, stop=(signal, step), check=False)
            after = full(m, made)
            under_way = (m.data / agent / "plugin-change").exists()
            plain = failed = after_failure = None
            if signal == "KILL" and (under_way or after not in ("old", "ours")):
                # Killed the same way and run again as it was, it finishes, from the copies the killed run
                # took: it takes no more of the old plugin.
                m.save_state("killed")
                kept = sorted(p.name for p in (m.data / agent / "backups").glob("marmot.*"))
                result = m.run(harness, *m_args, check=False)
                plain = (result, finished(m, made, before),
                         not under_way or kept == sorted(p.name for p in (m.data / agent / "backups").glob("marmot.*")))
                m.restore_state("killed")
                failed = m.run(harness, *m_args, env=fail, check=False)
                after_failure = full(m, made)
            again = m.run(harness, *m_args, check=False)
            wrong = finished(m, made, before) if again.returncode == 0 else ["the run again failed"]
            return case, stopped, after, under_way, plain, failed, after_failure, again, wrong

        in_windows = []
        for (signal, step), stopped, after, under_way, plain, failed, after_failure, again, wrong in map_with_machines(self, cases, setup, one):
            with self.subTest(signal=signal, step=step):
                said = f"after SIG{signal} at step {step}:\n{stopped.stdout}\n{stopped.stderr}"
                self.assertNotEqual(stopped.returncode, 0, "the run was stopped")
                if signal == "KILL" and after in windows:
                    in_windows.append(after)
                elif signal == "KILL" and after == self.STARTING:
                    self.assertTrue(under_way, f"the change is noted as under way until the core is started {said}")
                else:
                    self.assertIn(after, ("old", "ours"), said)
                if signal == "TERM":
                    self.assertFalse(under_way, f"a change put back or finished {said}")
                if plain is not None:
                    result, plain_wrong, same_copies = plain
                    self.assertEqual(result.returncode, 0, f"{said}\nthen again:\n{result.stdout}\n{result.stderr}")
                    self.assertEqual(plain_wrong, [], f"{said}\nthen again:\n{result.stdout}")
                    self.assertTrue(same_copies, f"the next run took more copies of the plugin, {said}")
                if failed is not None:
                    # What the killed run found is put back, not what it left.
                    self.assertNotEqual(failed.returncode, 0)
                    self.assertEqual(after_failure, "old", f"{said}\nthen failing:\n{failed.stdout}\n{failed.stderr}")
                self.assertEqual(again.returncode, 0, again.stderr)
                self.assertEqual(wrong, [], again.stdout)
        self.assertEqual(sorted(in_windows), sorted(windows), "each window is left by one step")

    def hermes(self, mv=None, windows=()):
        ours = sorted(str(f.relative_to(ROOT / "python/marmot_hermes")) for f in (ROOT / "python/marmot_hermes").rglob("*")
                      if f.is_file() and "__pycache__" not in f.parts and not f.name.startswith("test_"))
        old_plugin = {"plugin.yaml": "name: marmot\ndescription: the old connector's\n", "adapter.py": "# the old one\n"}

        def make(m: Machine):
            # As MDK's install-hermes-marmot.sh leaves it: the plugin enabled, its platform's settings in
            # extra, and who may write to it in .env (docs/reference/current-connectors.md).
            old_home, _ = Boundaries.imported(m, "hermes", "Hermes")
            hermes = m.home / ".hermes"
            (hermes / "plugins/marmot").mkdir(parents=True)
            for name, text in old_plugin.items():
                (hermes / "plugins/marmot" / name).write_text(text)
            extra = {"home": str(old_home), "socket_path": f"{old_home}/dev/wn-agent.sock", "account_id_hex": "cd" * 32}
            (hermes / "config.yaml").write_text(json.dumps({
                "plugins": {"enabled": ["marmot"]},
                "platforms": {"marmot": {"enabled": True, "extra": extra}, "telegram": {"enabled": True}}}))
            (hermes / ".env").write_text(f"THEIR_KEY=x\nMARMOT_ALLOWED_USERS={OWNER}\n")
            return old_home, extra

        def plugin(m: Machine):
            folder = m.home / ".hermes/plugins/marmot"
            return {str(f.relative_to(folder)): f.read_text() for f in folder.rglob("*") if f.is_file()} if folder.is_dir() else {}

        def state(m: Machine, made):
            old_home, extra = made
            hermes = m.home / ".hermes"
            config = json.loads((hermes / "config.yaml").read_text())
            env = (hermes / ".env").read_text().splitlines()
            platform = config.get("platforms", {}).get("marmot", {})
            files = plugin(m)
            if not ("marmot" in config.get("plugins", {}).get("enabled", []) and platform.get("enabled") is True):
                return f"the plugin or its platform is not enabled: {config}"
            if config["platforms"].get("telegram") != {"enabled": True}:
                return "their other settings changed"
            if files == old_plugin:
                # The old one, as it was set up: never with everyone let through.
                if platform.get("extra") != extra or env != ["THEIR_KEY=x", f"MARMOT_ALLOWED_USERS={OWNER}"]:
                    return f"the old plugin, with settings changed: {platform}, {env}"
                return "old"
            if sorted(files) == ours:
                # Hermes reads a platform's other keys and its extra into one, extra winning (gateway/config.py).
                home = {**platform, **platform.get("extra", {})}.get("home")
                return "ours" if home == str(old_home) else f"our plugin, pointed at {home}"
            return f"neither plugin: {sorted(files)}"

        def done(m: Machine, made):
            wrong = []
            hermes = m.home / ".hermes"
            if "MARMOT_ALLOW_ALL_USERS=true" not in (hermes / ".env").read_text().splitlines():
                wrong.append("not everyone the core lets through is let through")
            leftovers = sorted(p.name for p in hermes.iterdir() if p.name.startswith(".marmot-agent"))
            leftovers += [p.name for p in (hermes / "plugins").iterdir() if p.name != "marmot"]
            if leftovers:
                wrong.append(f"left over: {leftovers}")
            return wrong

        self.every_step("hermes", make, state, done, fail={"FAKE_HERMES_FAIL": "plugins enable"}, windows=windows, mv=mv)

    def test_hermes(self):
        """Where mv cannot exchange two folders, ours goes in by two renames, with neither between."""
        self.hermes(mv=MV_WITHOUT_EXCHANGE, windows=("neither plugin: []",))

    @unittest.skipUnless(MV_EXCHANGES, "mv cannot exchange two folders here (GNU coreutils 9.5 and later can)")
    def test_hermes_exchanging(self):
        """Where mv can exchange two folders, ours goes in in one step, and Hermes always has a plugin."""
        self.hermes()

    @unittest.skipUnless(REAL_NODE, "the OpenClaw installer reads JSON with node")
    def test_openclaw(self):
        def make(m: Machine):
            old_home, old_channel, _ = Boundaries.old_openclaw(m)
            return old_home, old_channel

        def state(m: Machine, made):
            old_home, old_channel = made
            state = m.home / ".openclaw"
            config = json.loads((state / "openclaw.json").read_text())
            channel = config.get("channels", {}).get("marmot")
            package = state / "extensions/marmot/package.json"
            name = json.loads(package.read_text()).get("name") if package.is_file() else None
            if name == "@marmot-protocol/openclaw-marmot":
                return "old" if channel == old_channel else f"the old plugin, with its channel {channel}"
            if name == "marmot-agent-openclaw":
                entry = config.get("plugins", {}).get("entries", {}).get("marmot", {})
                if channel == {"enabled": True, "home": str(old_home)} and entry.get("enabled") is True:
                    return "ours"
                return f"our plugin, with its channel {channel}"
            return "neither plugin"

        def done(m: Machine, made):
            config = json.loads((m.home / ".openclaw/openclaw.json").read_text())
            lists = config.get("commands"), Install.left_out(config)
            return [] if lists == (Install.OPENCLAW_COMMANDS, ["marmot"]) else [f"OpenClaw's lists are {lists}"]

        # OpenClaw refuses settings in the channel that the plugin installed does not take, so the old
        # plugin's channel comes out before ours goes in, and ours is set only once ours is in.
        self.every_step("openclaw", make, state, done, fail={"FAKE_OPENCLAW_FAIL": "plugins install"},
                        windows=("the old plugin, with its channel None", "our plugin, with its channel None"))


class Upgrade(unittest.TestCase):
    """Every agent runs the one core, with the one set of support files. An install over an older one,
    here of another agent of the same harness, that fails or is stopped at any step leaves both as they
    were, or, once it is finished, both new: never the new core with the old files, or the other way
    round. Stopped by SIGTERM, it puts back what it changed; killed by SIGKILL, the same command run
    again finishes the upgrade, or, should that fail, puts back what the killed run found."""

    HARNESS = "claude-code"
    # The parts of the support files Claude Code's install replaces.
    PARTS = ("LICENSE", "install", "packages/claude-code")

    def older(self, m: Machine) -> None:
        """An agent installed with an older core and older support files."""
        older = m.dir / "older-core"
        m.write(older, OLDER_CORE)
        m.run(self.HARNESS, *m.args(self.HARNESS, "--binary", str(older), "--name", "first"))
        lib = m.data / "lib"
        (lib / "LICENSE").write_text((lib / "LICENSE").read_text() + "an older licence\n")
        for part in self.PARTS[1:]:
            (lib / part / "OLDER").write_text("an older file\n")

    def args(self, m: Machine) -> list:
        return m.args(self.HARNESS, "--binary", str(m.core), "--name", "second")

    @staticmethod
    def snapshot(m: Machine) -> dict:
        """The core and the support files every agent starts with."""
        core = m.home / ".local/bin/marmot-agent"
        files = {"core": core.read_text() if core.exists() else None}
        lib = m.data / "lib"
        for path in sorted(lib.rglob("*")) if lib.exists() else []:
            files[str(path.relative_to(lib))] = path.read_text() if path.is_file() else "(a folder)"
        return files

    def setUp(self):
        m = Machine(self)
        self.older(m)
        self.before = self.snapshot(m)
        m.run(self.HARNESS, *self.args(m))
        self.after = self.snapshot(m)
        self.assertNotEqual(self.before, self.after)
        self.assertEqual(self.after["core"], FAKE_CORE)
        self.assertNotIn("install/OLDER", self.after)

    def state(self, m: Machine) -> str:
        now = self.snapshot(m)
        if now == self.before:
            return "older"
        if now == self.after:
            return "new"
        changed = sorted(k for k in set(now) | set(self.before) if now.get(k) != self.before.get(k))
        return f"mixed: {changed}"

    def leftovers(self, m: Machine) -> list:
        return sorted(p.name for p in m.data.iterdir() if p.name not in ("agents", "lib", "install.lock"))

    def failed(self, fail: str) -> None:
        m = Machine(self)
        self.older(m)
        result = m.run(self.HARNESS, *self.args(m), env={"FAKE_FAIL": fail}, check=False)
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(self.state(m), "older", result.stderr)
        self.assertEqual(self.leftovers(m), [], "nothing staged or kept is left")
        m.run(self.HARNESS, *self.args(m))
        self.assertEqual(self.state(m), "new")
        self.assertEqual(self.leftovers(m), [])

    def test_a_failure_preparing_the_new_files_keeps_the_older_core(self):
        self.failed("npm ci")

    def test_a_failure_once_the_new_core_is_in_puts_back_the_older_one(self):
        self.failed("systemctl --user restart")

    # The services of agent "second", as Machine.services() names them once it is installed.
    SECOND = {system: sorted(f"{has} {service}" for has in ("enabled", "running") for service in services)
              for system, services in (
                  ("Linux", ("marmot-agent-second.service", "marmot-agent-second-connector.service")),
                  ("Darwin", ("org.marmot.marmot-agent.second", "org.marmot.marmot-agent.second.connector")))}

    def test_a_first_install_that_fails_leaves_no_core_and_no_service(self):
        """#487: the agent's service, enabled and started before the start failed, is stopped and taken out of
        what starts at login, or systemd and launchd would try to start it for ever, with no core there. The
        agent's folder stays, with its identity, and the last line says where. A run again that fails leaves
        as little, and one that does not finishes the install with the same identity."""
        for system, fail in (
                ("Linux", {"FAKE_FAIL": "systemctl --user restart"}),
                ("Linux", {"FAKE_FAIL": "systemctl"}),  # Out of reach, as in a shell without a login session.
                ("Linux", {"FAKE_NOT_READY": "connector", "MARMOT_AGENT_READY_WAIT": "1"}),
                ("Darwin", {"FAKE_FAIL": "launchctl bootstrap", "MA_BOOTSTRAP_WAIT": "1"}),
                ("Darwin", {"FAKE_NOT_READY": "start", "MARMOT_AGENT_READY_WAIT": "1"}),
                ("Darwin", {"FAKE_NOT_READY": "connector", "MARMOT_AGENT_READY_WAIT": "1"})):
            with self.subTest(system=system, fail=fail):
                m = Machine(self)
                env = {"MARMOT_AGENT_OS": system}
                if system == "Darwin":
                    m.write(m.bin / "stat", Ready.BSD_STAT)
                agent = m.data / "agents/second"
                for run in ("the first", "again"):
                    failed = m.run(self.HARNESS, *self.args(m), env={**env, **fail}, check=False)
                    self.assertNotEqual(failed.returncode, 0, run)
                    self.assertEqual(self.snapshot(m), {"core": None}, run)
                    self.assertEqual(m.services(), [], f"{run}:\n{failed.stderr}")
                    self.assertIn(f"with its settings and identity, is kept: {agent}", failed.stderr.splitlines()[-1], run)
                    self.assertNotIn("start it again with", failed.stderr, run)
                    self.assertIn("took the marmot-agent core out again, as there was none before it", failed.stderr, run)
                    self.assertNotIn("did not stop", failed.stderr, run)
                    if fail == {"FAKE_FAIL": "systemctl"} and run == "again":
                        self.assertIn("failing, as asked\nerror: systemd could not say whether the agent's services "
                                      "stopped", failed.stderr)
                    self.assertEqual((agent / "public-key").read_text().strip(), AGENT_KEY)
                    self.assertTrue((agent / "home").is_dir())
                m.run(self.HARNESS, *self.args(m), env=env)
                self.assertEqual(m.services(), self.SECOND[system])
                self.assertEqual([c for c in m.calls() if c.startswith("marmot-agent init")],
                                 [f"marmot-agent init {agent}/settings.toml"], "one identity, made once")

    def test_another_harness_puts_back_an_upgrade_it_cannot_finish(self):
        """A run of another harness, which has none of Claude Code's files to put in, finds an upgrade a
        killed run left under way, at any step, even before Claude Code's own files were touched: it puts
        back what that run found, then installs as if none had run, the killed run's service gone too."""
        reference = Machine(self)
        self.older(reference)
        reference.run("codex", *reference.args("codex", "--binary", str(reference.core)))
        expected = self.snapshot(reference), reference.services()
        steps = Machine(self)
        self.older(steps)
        steps.run(self.HARNESS, *self.args(steps), stop=("KILL", 0))
        def one(m: Machine, _, step: int):
            m.run(self.HARNESS, *self.args(m), stop=("KILL", step), check=False)
            if not (m.data / "upgrade").exists():
                return step, False, False, None, None, None
            untouched_here = not (m.data / "upgrade/lib/packages").exists()
            started = "running marmot-agent-second.service" in m.services()
            out = m.run("codex", *m.args("codex", "--binary", str(m.core))).stdout
            return step, True, (untouched_here, started), out, (self.snapshot(m), m.services()), self.leftovers(m)

        tried = untouched = started = 0
        for step, was_under_way, at_kill, out, found, left in map_with_machines(
                self, range(1, int(steps.steps.read_text()) + 1), self.older, one):
            if not was_under_way:
                continue
            tried += 1
            untouched += at_kill[0]
            started += at_kill[1]
            self.assertIn("a run of another installer, or for another agent, before this one stopped part way", out, f"killed at step {step}")
            self.assertEqual(found, expected, f"killed at step {step}")
            self.assertEqual(left, [])
        self.assertGreater(untouched, 0, "some step leaves the upgrade under way before Claude Code's own files")
        self.assertGreater(tried, untouched)
        self.assertGreater(started, 0, "some step leaves the killed run's service started")

    def test_another_agent_puts_back_a_first_install_it_cannot_finish(self):
        """#487: the first install of agent "second" killed as its service starts, then one of agent "third", of
        the same harness: that one sets up no service but its own, so it takes "second"'s out again before it
        installs, and says where its folder is. "second" installed again goes on with the same identity."""
        m = Machine(self)
        self.older(m)
        first = m.services()
        pause = m.dir / "pause"
        killed = m.start(self.HARNESS, *self.args(m),
                         env={"FAKE_PAUSE": "systemctl --user restart", "FAKE_PAUSE_AT": str(pause)})
        self.addCleanup(killed.kill)
        m.until(pause.with_name("pause.reached").exists, lambda: killed.poll() is not None)
        killed.kill()
        killed.wait()
        pause.touch()
        self.assertEqual(m.services(), sorted(first + self.SECOND["Linux"]), m.output(killed))
        out = m.run(self.HARNESS, *m.args(self.HARNESS, "--binary", str(m.core), "--name", "third")).stdout
        third = [service.replace("second", "third") for service in self.SECOND["Linux"]]
        self.assertEqual(m.services(), sorted(first + third), out)
        self.assertIn(f"with its settings and identity, is kept: {m.data}/agents/second.", out)
        m.run(self.HARNESS, *self.args(m))
        self.assertEqual(m.services(), sorted(first + third + self.SECOND["Linux"]))
        self.assertEqual(m.calls().count(f"marmot-agent init {m.data}/agents/second/settings.toml"), 1)

    def test_a_second_install_waits_for_one_under_way(self):
        """Two installs in one home at once: the second waits until the first is done, and so never takes
        over, finishes or puts back an upgrade the first is still making. The lock is taken with flock,
        or, without it, as on macOS, with perl."""
        self.one_at_a_time(None)
        without = Path(tempfile.mkdtemp(prefix="marmot-install-"))
        self.addCleanup(shutil.rmtree, without, True)
        for folder in SYSTEM_PATH.split(":"):
            for program in Path(folder).iterdir():
                if program.name != "flock" and not os.path.lexists(without / program.name):
                    (without / program.name).symlink_to(program)
        self.one_at_a_time(str(without))

    def one_at_a_time(self, system_path):
        m = Machine(self)
        self.older(m)
        path = {"PATH": f"{m.bin}:{system_path}"} if system_path else {}
        pause = m.dir / "pause"
        first = m.start(self.HARNESS, *self.args(m),
                        env={"FAKE_PAUSE": "systemctl --user restart", "FAKE_PAUSE_AT": str(pause), **path})
        self.addCleanup(first.kill)
        reached = pause.with_name("pause.reached")
        for _ in range(1200):
            if reached.exists() or first.poll() is not None:
                break
            time.sleep(0.05)
        self.assertTrue(reached.exists(), m.output(first))
        # Another agent of the same harness, whose install fails once it has prepared its files.
        second = m.start(self.HARNESS, *m.args(self.HARNESS, "--binary", str(m.core), "--name", "third"),
                         env={"FAKE_FAIL": "npm ci", **path})
        self.addCleanup(second.kill)
        for _ in range(1200):
            if "waiting for it" in m.output(second) or second.poll() is not None:
                break
            time.sleep(0.05)
        pause.touch()
        self.assertEqual(first.wait(timeout=120), 0, m.output(first))
        self.assertNotEqual(second.wait(timeout=120), 0, m.output(second))
        self.assertIn("waiting for it", m.output(second))
        self.assertEqual(self.state(m), "new", m.output(second))
        self.assertEqual(self.leftovers(m), [])

    def test_a_stop_while_the_record_is_removed_puts_back_nothing(self):
        """The upgrade is done once its record leaves its place, whole: a TERM as the record is being
        removed, some of it gone, leaves the new core and files, never the old core with new files."""
        m = Machine(self)
        self.older(m)
        rm = shutil.which("rm", path=SYSTEM_PATH)
        # An rm that, given the record, removes the copies of the old files and is then stopped with the
        # installer, as a TERM to both would.
        m.write(m.bin / "rm", f"""#!/bin/sh
for a; do
    if [ -f "$a/list" ] && [ ! -e "$FAKE_LOG.removing" ]; then
        : >"$FAKE_LOG.removing"
        {rm} -rf "$a/lib"
        kill -s TERM "$PPID"
        exit 143
    fi
done
exec {rm} "$@"
""")
        result = m.run(self.HARNESS, *self.args(m), check=False)
        self.assertTrue((m.dir / "calls.log.removing").exists(), "the record was removed")
        self.assertEqual(result.returncode, 143, result.stderr)
        self.assertEqual(self.state(m), "new", result.stderr)
        (m.bin / "rm").unlink()
        m.run(self.HARNESS, *self.args(m))
        self.assertEqual(self.state(m), "new")
        self.assertEqual(self.leftovers(m), [])

    def test_a_failed_upgrade_keeps_the_image_its_scripts_were_made_for(self):
        """Pi and Goose in a container: an upgrade that fails after building its image leaves the image
        tagged for the scripts it puts back, and the next one tags its own."""
        for harness in ("pi", "goose"):
            with self.subTest(harness=harness):
                m = Machine(self)
                m.write(m.bin / "docker", FAKE_DOCKER)
                args = m.args(harness, "--binary", str(m.core), container=True)
                m.run(harness, *args)
                tags = m.dir / "docker-tags"
                before = json.loads(tags.read_text())
                self.assertEqual(list(before), [f"marmot-agents-{harness}:latest"])
                failed = m.run(harness, *args, env={"FAKE_FAIL": "systemctl --user restart"}, check=False)
                self.assertNotEqual(failed.returncode, 0)
                self.assertEqual(json.loads(tags.read_text()), before, failed.stderr)
                m.run(harness, *args)
                after = json.loads(tags.read_text())
                self.assertEqual(list(after), [f"marmot-agents-{harness}:latest"])
                self.assertNotEqual(after, before)

    def test_container_upgrade_starts_the_new_image_and_restores_the_old_tag_on_failure(self):
        """Pi and Goose in a container: an upgrade starts the service on the image being installed,
        keeping the rollback record until startup succeeds, and restores the old tag if startup fails (#285)."""
        systemctl_run = r'''#!/usr/bin/env python3
import os, subprocess, sys, tomllib
from pathlib import Path

args = sys.argv[1:]
log = Path(os.environ["FAKE_LOG"])
with log.open("a") as f:
    f.write("systemctl " + " ".join(args) + "\n")
if args[:2] == ["--user", "show"]:
    print(os.environ.get("FAKE_ACTIVE", "inactive"))
    sys.exit(0)
if args[:2] == ["--user", "restart"]:
    data = Path(os.environ["HOME"]) / ".local/share/marmot-agent"
    record = data / "upgrade/image"
    records = log.parent / "upgrade-image-at-start"
    with records.open("a") as f:
        f.write((record.read_text().strip() if record.is_file() else "MISSING") + "\n")
    for unit in args[2:]:
        if not unit.startswith("marmot-agent-") or not unit.endswith(".service"):
            continue
        name = unit[len("marmot-agent-"):-len(".service")]
        agent = data / "agents" / name
        cfg = tomllib.loads((agent / "settings.toml").read_text())
        if "pi" in cfg:
            sec = cfg["pi"]
            cmd = [sec["program"], *sec.get("args", []), "--version"]
        elif "acp" in cfg:
            sec = cfg["acp"]
            cmd = list(sec["command"])
        else:
            continue
        env_out = subprocess.check_output(
            ["sh", "-c", f'set -a; . "{agent / "service.env"}"; set +a; env -0'],
            env={"PATH": os.environ["PATH"], "HOME": os.environ["HOME"]},
        )
        env = dict(os.environ)
        for item in env_out.decode().split("\0"):
            if "=" in item:
                k, v = item.split("=", 1)
                env[k] = v
        ran = subprocess.run(cmd, cwd=sec["cwd"], env=env, stdin=subprocess.DEVNULL,
                             capture_output=True, text=True)
        if ran.returncode != 0:
            sys.stderr.write(ran.stderr)
            sys.exit(ran.returncode)
'''
        for harness in ("pi", "goose"):
            with self.subTest(harness=harness):
                m = Machine(self)
                m.write(m.bin / "docker", FAKE_DOCKER)
                m.write(m.bin / "systemctl", systemctl_run)
                args = m.args(harness, "--binary", str(m.core), container=True)
                tags = m.dir / "docker-tags"
                runs = m.dir / "docker-runs"
                records = m.dir / "upgrade-image-at-start"

                # First install: builds image:1 and starts the service with it.
                m.run(harness, *args)
                old_id = json.loads(tags.read_text())[f"marmot-agents-{harness}:latest"]
                self.assertEqual(old_id, "image:1")
                self.assertEqual(runs.read_text().splitlines(), [f"marmot-agents-{harness}\t{old_id}"])

                # Upgrade whose new image (image:2) fails at service start: must attempt image:2,
                # hold the rollback record pointing to image:1 during start, and restore image:1.
                runs.unlink()
                records.unlink()
                failed = m.run(harness, *args, env={"FAKE_DOCKER_RUN_FAIL": "image:2"}, check=False)
                self.assertNotEqual(failed.returncode, 0, "broken new image must fail the upgrade")
                self.assertEqual(runs.read_text().splitlines(), [f"marmot-agents-{harness}\timage:2"],
                                 "service startup must use the new image being installed, not the previous image")
                self.assertEqual(records.read_text().splitlines(), [f"marmot-agents-{harness}\t{old_id}"],
                                 "rollback record must hold the previous image while the new service starts")
                self.assertEqual(json.loads(tags.read_text()), {f"marmot-agents-{harness}:latest": old_id},
                                 "failed startup must restore the previous live tag and leave no staging tag")

                # Subsequent upgrade (image:3) succeeds: starts image:3, preserves rollback record during
                # start, then leaves image:3 live and retires the upgrade record.
                runs.unlink()
                records.unlink()
                m.run(harness, *args)
                self.assertEqual(runs.read_text().splitlines(), [f"marmot-agents-{harness}\timage:3"])
                self.assertEqual(records.read_text().splitlines(), [f"marmot-agents-{harness}\t{old_id}"])
                self.assertEqual(json.loads(tags.read_text()), {f"marmot-agents-{harness}:latest": "image:3"})
                self.assertFalse((m.data / "upgrade").exists())

    def test_a_failed_upgrade_puts_back_the_gateway_plugin(self):
        """Hermes and OpenClaw: an update of our plugin in the person's gateway that fails puts back the
        plugin it found, with the core it found, and the next one puts in its own."""
        for harness, plugin in (("hermes", ".hermes/plugins/marmot"), ("openclaw", ".openclaw/extensions/marmot")):
            if harness == "openclaw" and not REAL_NODE:
                continue
            with self.subTest(harness=harness):
                m = Machine(self)
                older = m.dir / "older-core"
                m.write(older, OLDER_CORE)
                args = m.args(harness, "--binary", str(older))
                m.run(harness, *args)
                (m.home / plugin / "OLDER").write_text("an older file\n")
                args = m.args(harness, "--binary", str(m.core))
                failed = m.run(harness, *args, env={"FAKE_FAIL": "systemctl --user restart"}, check=False)
                self.assertNotEqual(failed.returncode, 0)
                self.assertTrue((m.home / plugin / "OLDER").exists(), failed.stderr)
                self.assertEqual((m.home / ".local/bin/marmot-agent").read_text(), OLDER_CORE, failed.stderr)
                m.run(harness, *args)
                self.assertFalse((m.home / plugin / "OLDER").exists())
                self.assertEqual((m.home / ".local/bin/marmot-agent").read_text(), FAKE_CORE)
                self.assertEqual(list((m.data / f"agents/{harness}/backups").glob("marmot.*")), [],
                                 "no copy of our own plugin is kept once the update is done")

    @staticmethod
    def judged(found: dict, expected: tuple):
        """None if what together(m) found is all of one of the installs expected: "older", "new", or
        "codex", the core and the shared files new beside this harness's older ones; else what is wrong."""
        shared = ("core", "install files")
        wanted = {"older": lambda part: "older", "new": lambda part: "new",
                  "codex": lambda part: "new" if part in shared else "older"}
        for install in expected:
            if all(found[part] == wanted[install](part) for part in found):
                return None
        return f"expected the {' or the '.join(expected)} install, found " + \
            ", ".join(f"the {part} {state}" for part, state in found.items())

    def every_step_together(self, harness: str, args, older, together, stopped_env=None) -> None:
        """What goes with the core, Pi's image or the person's Hermes plugin, stays with the files it
        was made for, whatever step an upgrade is stopped at (InstallUpgrade.tla, U1): stopped by TERM;
        killed, then run again, or run again and failing, or followed by Codex's install. older(m) puts
        in an older install, marking each part of it; together(m) says which install each part is of,
        older or new (generations). Checked once nothing is left under way. A run stopped by TERM puts
        back what it changed as it ends, so it leaves nothing under way, and the whole of one install:
        the older or the new; only a kill leaves something under way. After a kill, the next run of the
        same harness finishes the install, all of it new; a run that fails puts back all of it, the core
        and a plugin change too, all of it older; and Codex's install, which cannot finish another
        harness's upgrade, puts it all back, then installs the core and the files every install
        replaces, new, beside the older ones of this harness. stopped_env is the stopped run's, not the
        runs' after it (#197)."""
        m = Machine(self)
        m.write(m.bin / "docker", FAKE_DOCKER)
        older(m)
        m.run(harness, *args(m), stop=("KILL", 0), env=stopped_env, check=stopped_env is None)
        steps = int(m.steps.read_text())
        self.assertGreater(steps, 10)
        cases = [(signal, step) for signal in ("TERM", "KILL") for step in range(1, steps + 1)]

        def under_way(m: Machine) -> bool:
            return (m.data / "upgrade").exists() or (m.data / f"agents/{harness}/plugin-change").exists()

        def setup(m: Machine):
            m.write(m.bin / "docker", FAKE_DOCKER)
            older(m)

        def one(m: Machine, _, case):
            signal, step = case
            found = []
            stopped = m.run(harness, *args(m), stop=(signal, step), env=stopped_env, check=False)
            said = f"after SIG{signal} at step {step}"
            is_under_way = under_way(m)
            if not is_under_way:
                found.append((said, self.judged(together(m), ("older", "new")), stopped.stderr))
            elif signal == "TERM":
                found.append((said, "something is left under way", stopped.stderr))
            if signal == "TERM" or not is_under_way:
                return found
            m.save_state("killed")
            for then in ("again", "failing", "codex"):
                m.restore_state("killed")
                if then == "codex":
                    ran = m.run("codex", *m.args("codex", "--binary", str(m.core), "--name", "other"), check=False)
                else:
                    env = {"FAKE_FAIL": "systemctl --user restart"} if then == "failing" else {}
                    ran = m.run(harness, *args(m), env=env, check=False)
                if then == "again" and ran.returncode != 0:
                    found.append((f"{said}, then {then}", "the run failed", ran.stderr))
                elif then == "failing" and (ran.returncode == 0 or "failing, as asked" not in ran.stderr):
                    found.append((f"{said}, then {then}", "the run did not fail as asked", ran.stderr))
                elif under_way(m):
                    found.append((f"{said}, then {then}", "something is left under way", ran.stderr))
                else:
                    expected = {"again": ("new",), "failing": ("older",), "codex": ("codex",)}[then]
                    found.append((f"{said}, then {then}", self.judged(together(m), expected), ran.stderr))
            return found

        for found in map_with_machines(self, cases, setup, one):
            for said, wrong, stderr in found:
                with self.subTest(said):
                    self.assertIsNone(wrong, f"{said}:\n{stderr}")

    @staticmethod
    def shared_generations(m: Machine) -> dict:
        """Which install the core and the files every install replaces are of: older, new, or what is
        wrong with them. older(m) marks the older install's."""
        core = m.home / ".local/bin/marmot-agent"
        if not core.is_file():
            core_is = "not there"
        else:
            text = core.read_text()
            core_is = "older" if text == OLDER_CORE else "new" if text == FAKE_CORE else "another core"
        install = m.data / "lib/install"
        files_are = "not there" if not (install / "lib.sh").is_file() else \
            "older" if (install / "OLDER").exists() else "new"
        return {"core": core_is, "install files": files_are}

    @staticmethod
    def mark_older(m: Machine) -> None:
        """Marks the core and the shared files of the install there as older."""
        (m.data / "lib/install/OLDER").write_text("an older file\n")

    @classmethod
    def pi_together(cls, m: Machine) -> dict:
        """Which install Pi's scripts, the image tagged for them, the core and the shared files are of."""
        tag = json.loads((m.dir / "docker-tags").read_text()).get("marmot-agents-pi:latest")
        scripts = m.data / "lib/tools/pi"
        return {**cls.shared_generations(m),
                "Pi's scripts": "not there" if not scripts.is_dir() else
                "older" if (scripts / "OLDER").exists() else "new",
                "image": "not tagged" if not tag else "older" if tag == m.older_image else "new"}

    def test_every_step_keeps_the_image_with_its_scripts(self):
        def args(m: Machine) -> list:
            return m.args("pi", "--binary", str(m.core), container=True)

        def older(m: Machine) -> None:
            first = m.dir / "older-core"
            m.write(first, OLDER_CORE)
            m.run("pi", *m.args("pi", "--binary", str(first), container=True))
            (m.data / "lib/tools/pi/OLDER").write_text("an older file\n")
            self.mark_older(m)
            m.older_image = json.loads((m.dir / "docker-tags").read_text())["marmot-agents-pi:latest"]

        self.every_step_together("pi", args, older, self.pi_together)

    def test_a_lookup_docker_cannot_answer_never_takes_the_tag_away(self):
        """Pi: when docker cannot say which image the tag names, as when it cannot be reached for a
        moment, the image is not noted as none, which would have a run that puts the upgrade back take the
        tag off the image the old scripts run: the install stops, whatever step it is stopped at too."""
        def args(m: Machine) -> list:
            return m.args("pi", "--binary", str(m.core), container=True)

        def older(m: Machine) -> None:
            first = m.dir / "older-core"
            m.write(first, OLDER_CORE)
            m.run("pi", *m.args("pi", "--binary", str(first), container=True))
            (m.data / "lib/tools/pi/OLDER").write_text("an older file\n")
            self.mark_older(m)
            m.older_image = json.loads((m.dir / "docker-tags").read_text())["marmot-agents-pi:latest"]

        self.every_step_together("pi", args, older, self.pi_together, stopped_env={"FAKE_DOCKER_FAIL": "image inspect"})

    def test_a_put_back_docker_cannot_answer_keeps_the_record(self):
        """Pi: a first install killed once its tag moved, and put back by Codex's install while docker
        cannot say whether the tag is there: the upgrade's record is kept, not retired with the tag left on,
        and the next install, with docker back, takes the tag away."""
        m = Machine(self)
        m.write(m.bin / "docker", FAKE_DOCKER)
        args = m.args("pi", "--binary", str(m.core), container=True)
        m.run("pi", *args, stop=("KILL", 0))
        steps = int(m.steps.read_text())
        for step in range(1, steps + 1):
            m = Machine(self)
            m.write(m.bin / "docker", FAKE_DOCKER)
            m.run("pi", *m.args("pi", "--binary", str(m.core), container=True), stop=("KILL", step), check=False)
            tags = m.dir / "docker-tags"
            tagged = tags.exists() and "marmot-agents-pi:latest" in json.loads(tags.read_text())
            if tagged and (m.data / "upgrade").exists():
                break
        else:
            self.fail("no step leaves the tag moved and the upgrade under way")
        codex = m.args("codex", "--binary", str(m.core), "--name", "other")
        ran = m.run("codex", *codex, env={"FAKE_DOCKER_FAIL": "image inspect"}, check=False)
        self.assertNotEqual(ran.returncode, 0, ran.stdout)
        self.assertTrue((m.data / "upgrade").exists(), ran.stderr)
        m.run("codex", *codex)
        self.assertFalse((m.data / "upgrade").exists())
        self.assertNotIn("marmot-agents-pi:latest", json.loads(tags.read_text()))

    def test_every_step_keeps_the_hermes_plugin_with_its_core(self):
        plugin = ".hermes/plugins/marmot"

        def args(m: Machine) -> list:
            return m.args("hermes", "--binary", str(m.core))

        def older(m: Machine) -> None:
            first = m.dir / "older-core"
            m.write(first, OLDER_CORE)
            m.run("hermes", *m.args("hermes", "--binary", str(first)))
            (m.data / "lib/python/marmot_hermes/OLDER").write_text("an older file\n")
            (m.home / plugin / "OLDER").write_text("an older file\n")
            self.mark_older(m)

        def together(m: Machine) -> dict:
            found = self.shared_generations(m)
            for name, folder in (("Hermes files", m.data / "lib/python/marmot_hermes"), ("plugin", m.home / plugin)):
                found[name] = "not there" if not (folder / "plugin.yaml").is_file() else \
                    "older" if (folder / "OLDER").exists() else "new"
            return found

        self.every_step_together("hermes", args, older, together)

    def test_every_step(self):
        m = Machine(self)
        self.older(m)
        # The first agent's services run throughout; the second's are there only once its install is done (#487).
        services = {"older": m.services(), "new": sorted(m.services() + self.SECOND["Linux"])}
        m.run(self.HARNESS, *self.args(m), stop=("KILL", 0))
        steps = int(m.steps.read_text())
        self.assertGreater(steps, 10)
        cases = [(signal, step) for signal in ("TERM", "KILL") for step in range(1, steps + 1)]

        def one(m: Machine, _, case):
            signal, step = case
            stopped = m.run(self.HARNESS, *self.args(m), stop=(signal, step), check=False)
            after = self.state(m), m.services()
            under_way = (m.data / "upgrade").exists()
            failed = after_failure = None
            if signal == "KILL" and under_way:
                # On the same killed state, a run that fails puts back what the killed run found.
                m.save_state("killed")
                failed = m.run(self.HARNESS, *self.args(m), env={"FAKE_FAIL": "systemctl --user restart"},
                               check=False)
                after_failure = (self.state(m), m.services(), self.leftovers(m))
                m.restore_state("killed")
            again = m.run(self.HARNESS, *self.args(m), check=False)
            return (case, stopped, after, under_way, failed, after_failure, again, (self.state(m), m.services()),
                    self.leftovers(m))

        taken_over = 0
        for (signal, step), stopped, after, under_way, failed, after_failure, again, finished, left in map_with_machines(self, cases, self.older, one):
            taken_over += failed is not None
            with self.subTest(signal=signal, step=step):
                said = f"after SIG{signal} at step {step}:\n{stopped.stdout}\n{stopped.stderr}"
                self.assertNotEqual(stopped.returncode, 0, "the run was stopped")
                if signal == "TERM" or not under_way:
                    self.assertIn(after, services.items(), said)
                if signal == "TERM":
                    self.assertFalse(under_way, f"an upgrade put back or finished {said}")
                if failed is not None:
                    self.assertNotEqual(failed.returncode, 0)
                    self.assertEqual(after_failure, ("older", services["older"], []),
                                     f"{said}\nthen failing:\n{failed.stderr}")
                self.assertEqual(again.returncode, 0, f"{said}\nthen again:\n{again.stderr}")
                self.assertEqual(finished, ("new", services["new"]), again.stdout)
                self.assertFalse(any(name.startswith((".upgrade", "upgrade")) for name in left), left)
        self.assertGreater(taken_over, 0, "some step leaves an upgrade under way for the next run")


    # The account store (D-159): an older agent, "first", upgraded in place, whose core opens its store as it
    # starts (FAKE_SYSTEMCTL_STORE).
    STORE = "agents/first/home"

    def older_store(self, m: Machine, harness=None) -> None:
        """Agent "first" of the harness, installed with an older core that has opened its store: a database
        with its -wal file, a secret and the folder of the socket, each the owner's alone."""
        harness = harness or self.HARNESS
        m.write(m.bin / "systemctl", FAKE_SYSTEMCTL_STORE)
        older = m.dir / "older-core"
        m.write(older, OLDER_CORE)
        m.run(harness, *m.args(harness, "--binary", str(older), "--name", "first"))
        self.mark_older(m)
        home = m.data / self.STORE
        store = home / "accounts/agent"
        store.mkdir(parents=True)
        for name, text in (("session.sqlite", "older\n"), ("session.sqlite-wal", "older\n"),
                           ("secret.json", "not a real secret\n")):
            (store / name).write_text(text)
            (store / name).chmod(0o600)
        for folder in (home, home / "accounts", store):
            folder.chmod(0o700)
        (home / "socket").mkdir(mode=0o700)
        (home / "socket/marmot-agent.sock").write_text("")

    def store_args(self, m: Machine, harness=None) -> list:
        harness = harness or self.HARNESS
        return m.args(harness, "--binary", str(m.core), "--name", "first")

    def store_of(self, m: Machine) -> str:
        """Which core's store agent "first" has, as its database and its -wal file say, or what is wrong."""
        store = m.data / self.STORE / "accounts/agent"
        refused = m.dir / "calls.log.refused"
        if refused.exists():
            return refused.read_text().strip()
        found = {(store / name).read_text().strip() if (store / name).exists() else "none"
                 for name in ("session.sqlite", "session.sqlite-wal")}
        secret = store / "secret.json"
        if not secret.is_file() or secret.read_text() != "not a real secret\n":
            return "its secret is gone or changed"
        return found.pop() if len(found) == 1 else f"mixed: {sorted(found)}"

    def no_copy(self, m: Machine) -> None:
        """No copy of the home is left anywhere: in the upgrade's record, or beside the home."""
        self.assertFalse((m.data / "upgrade").exists())
        self.assertEqual([p.name for p in (m.data / "agents/first").iterdir() if "marmot-agent-" in p.name], [])
        self.assertEqual(self.leftovers(m), [])

    START = "systemctl --user start marmot-agent-first.service marmot-agent-first-connector.service"

    def test_a_failure_once_the_new_core_started_puts_back_the_store(self):
        """An upgrade that fails after the new core opened the agent's store puts the store back as it was
        with the older core, the agent's services stopped first and left stopped, and prints the command
        that starts them; the next upgrade puts the new core in, and its store goes forward. With mv that
        can exchange two folders and with one that cannot."""
        for exchanges in (True, False):
            if exchanges and not MV_EXCHANGES:
                continue
            with self.subTest(exchanges=exchanges):
                m = Machine(self)
                if not exchanges:
                    m.write(m.bin / "mv", MV_WITHOUT_EXCHANGE)
                self.older_store(m)
                m.log.write_text("")
                failed = m.run(self.HARNESS, *self.store_args(m), env={"FAKE_FAIL": "systemctl --user restart"},
                               check=False)
                self.assertNotEqual(failed.returncode, 0)
                self.assertIn("failing, as asked", failed.stderr)
                units = "marmot-agent-first.service marmot-agent-first-connector.service"
                calls = [c for c in m.calls() if c.split(" ")[:3] in (["systemctl", "--user", verb] for verb in
                                                                       ("stop", "restart", "start"))]
                self.assertEqual(calls, [f"systemctl --user stop {units}", f"systemctl --user restart {units}",
                                         f"systemctl --user stop {units}"], failed.stderr)
                self.assertIn(f'the agent "first" is left stopped; start it again with: {self.START}\n',
                              failed.stderr)
                self.assertEqual(self.shared_generations(m), {"core": "older", "install files": "older"})
                self.assertEqual(self.store_of(m), "older", failed.stderr)
                self.assertIn("put back the account home", failed.stdout)
                home = m.data / self.STORE
                self.assertEqual(mode(home / "accounts/agent/secret.json"), 0o600)
                self.assertEqual(mode(home), 0o700)
                self.no_copy(m)
                m.run(self.HARNESS, *self.store_args(m))
                self.assertEqual(self.shared_generations(m), {"core": "new", "install files": "new"})
                self.assertEqual(self.store_of(m), "new")
                self.no_copy(m)

    def test_a_put_back_restores_the_units_the_older_core_ran_under(self):
        """D-178: the older release's units, Type=exec, under which an older core runs (it never says it is
        ready, which a Type=notify unit waits for), are put back with that core, and systemd reads them again
        before the installer says how to start the agent."""
        m = Machine(self)
        self.older_store(m)
        units = [m.units / "marmot-agent-first.service", m.units / "marmot-agent-first-connector.service"]
        older = {unit: unit.read_text().replace("Type=notify\nNotifyAccess=main\nTimeoutStartSec=120\n", "Type=exec\n")
                 for unit in units}
        for unit, text in older.items():
            unit.write_text(text)
        m.log.write_text("")
        failed = m.run(self.HARNESS, *self.store_args(m), env={"FAKE_FAIL": "systemctl --user restart"}, check=False)
        self.assertNotEqual(failed.returncode, 0)
        self.assertIn("put back the account home", failed.stdout)
        for unit, text in older.items():
            self.assertEqual(unit.read_text(), text, unit.name)
        calls = m.calls()
        restart = max(i for i, c in enumerate(calls) if c.startswith("systemctl --user restart"))
        self.assertIn("systemctl --user daemon-reload", calls[restart:], "systemd reads the units put back")
        self.no_copy(m)
        m.run(self.HARNESS, *self.store_args(m))
        self.assertIn("\nType=notify\n", units[0].read_text())

    def test_a_service_that_does_not_stop_stops_the_upgrade_before_the_copy(self):
        """An upgrade whose agent's services are still running, or waiting to start again, once they were
        stopped, or that cannot reach systemd to ask, copies nothing and puts nothing new in: the older core
        and its store stay as they were."""
        for env, said in (({"FAKE_ACTIVE": "activating"}, "the agent's services did not stop"),
                          ({"FAKE_FAIL": "systemctl"}, "systemd could not say whether the agent's services stopped")):
            with self.subTest(env=env):
                m = Machine(self)
                self.older_store(m)
                failed = m.run(self.HARNESS, *self.store_args(m), env=env, check=False)
                self.assertNotEqual(failed.returncode, 0)
                self.assertIn(said, failed.stderr)
                self.assertEqual("did not stop" in failed.stderr, "FAKE_ACTIVE" in env, failed.stderr)
                self.assertNotIn("the new ones", failed.stderr, "nor says that they are in")
                self.assertEqual(self.shared_generations(m), {"core": "older", "install files": "older"})
                self.assertEqual(self.store_of(m), "older")
                self.assertFalse((m.data / "upgrade/stores/first/home").exists(), "nothing was copied")
                # Once the services stop, the next run finishes the upgrade, and the store goes forward.
                m.run(self.HARNESS, *self.store_args(m))
                self.assertEqual(self.shared_generations(m), {"core": "new", "install files": "new"})
                self.assertEqual(self.store_of(m), "new")
                self.no_copy(m)

    def test_a_successful_upgrade_removes_the_copy(self):
        """While the upgrade is under way, the copy of the store is in the upgrade's record alone, the
        owner's alone, each file with its mode, and nothing of it is printed; once the upgrade is done it is
        gone. Installed again with the same core, nothing is copied."""
        m = Machine(self)
        self.older_store(m)
        home = m.data / self.STORE
        pause = m.dir / "pause"
        run = m.start(self.HARNESS, *self.store_args(m),
                      env={"FAKE_PAUSE": "systemctl --user restart", "FAKE_PAUSE_AT": str(pause)})
        self.addCleanup(run.kill)
        m.until(lambda: pause.with_name("pause.reached").exists(), lambda: run.poll() is not None)
        self.assertTrue(pause.with_name("pause.reached").exists(), m.output(run))
        record = m.data / "upgrade/stores/first"
        copy = record / "home"
        self.assertEqual(mode(record), 0o700)
        self.assertEqual(mode(record.parent), 0o700)
        self.assertEqual((record / "where").read_text().splitlines()[0], str(home))
        expected = {str(p.relative_to(home)): (mode(p), p.read_text() if p.is_file() else None)
                    for p in home.rglob("*")
                    if not p.is_relative_to(home / "socket") and p.name != ".marmot-runtime.lock"}
        found = {str(p.relative_to(copy)): (mode(p), p.read_text() if p.is_file() else None) for p in copy.rglob("*")}
        self.assertEqual(found, expected, "the whole home but MDK's lock and the socket's folder, each file with its mode")
        self.assertEqual(mode(copy), mode(home))
        self.assertEqual(found["accounts/agent/session.sqlite"][1], "older\n", "taken before the new core started")
        pause.touch()
        self.assertEqual(run.wait(timeout=120), 0, m.output(run))
        self.assertNotIn("not a real secret", m.output(run))
        self.assertEqual(self.store_of(m), "new")
        self.no_copy(m)
        m.log.write_text("")
        m.run(self.HARNESS, *self.store_args(m))
        self.assertNotIn("systemctl --user stop marmot-agent-first.service marmot-agent-first-connector.service",
                         m.calls(), "the same core again opens no store anew, so none is copied")

    def test_init_refused_on_a_home_with_an_identity_puts_the_upgrade_back(self):
        """An agent whose public-key file was lost, with a home that holds an identity: `marmot-agent init`
        refuses it, before it opens the store (the core's own test, D-173), and the install stops, says what
        to do, and puts back the older core; its store is as it was, with --no-start too."""
        for no_start in (False, True):
            with self.subTest(no_start=no_start):
                m = Machine(self)
                self.older_store(m)
                (m.data / "agents/first/public-key").unlink()
                m.write(m.core, FAKE_CORE.replace(
                    "    init) home=", '    init) echo "the home already has an identity" >&2; exit 1 ;;\n    unused) home='))
                failed = m.run(self.HARNESS, *self.store_args(m), *(["--no-start"] if no_start else []), check=False)
                self.assertNotEqual(failed.returncode, 0)
                self.assertIn("the home already has an identity", failed.stderr)
                self.assertIn(f"write its public key into {m.data}/agents/first/public-key", failed.stderr)
                self.assertEqual(self.shared_generations(m), {"core": "older", "install files": "older"})
                self.assertEqual(self.store_of(m), "older", failed.stderr)
                self.no_copy(m)

    def test_the_core_does_not_start_on_a_home_being_put_back(self):
        """#217: while a put back of the agent's home is under way, marked in the upgrade's record, the
        agent's start refuses to run the core, which a service manager could start on the home part put
        back, as after a reboot; once the put back is finished, it runs the core."""
        m = Machine(self)
        self.older_store(m)
        record = m.data / "upgrade/stores/first"
        record.mkdir(parents=True)
        (record / "restoring").touch()
        m.log.write_text("")
        start = [str(m.data / "agents/first/start")]
        env = {"HOME": str(m.home), "PATH": f"{m.bin}:{SYSTEM_PATH}", "FAKE_LOG": str(m.log)}
        refused = subprocess.run(start, env=env, capture_output=True, text=True)
        self.assertNotEqual(refused.returncode, 0)
        self.assertIn("is being put back as it was before an upgrade; run the installer again", refused.stderr)
        self.assertEqual(m.calls(), [])
        (record / "restoring").unlink()
        subprocess.run(start, env=env, check=True)
        self.assertIn(f"marmot-agent run {m.data}/agents/first/settings.toml", m.calls())

    def test_the_start_refuses_a_home_being_put_back_before_the_copy_is_kept(self):
        """#217: an agent whose start an older release wrote, without that refusal: an upgrade writes the start
        again before it stops the agent to copy its home, so that no put back of that copy, as after a step
        that fails before the launchers are written in their turn, runs beside a start that would let a
        service manager run the core on the home part put back."""
        m = Machine(self)
        self.older_store(m)
        start = m.data / "agents/first/start"
        start.write_text("".join(line for line in start.read_text().splitlines(keepends=True)
                                 if "restoring" not in line and not line.startswith(("    ", "fi"))))
        self.assertNotIn("restoring", start.read_text())
        pause = m.dir / "pause"
        run = m.start(self.HARNESS, *self.store_args(m),
                      env={"FAKE_PAUSE": "systemctl --user stop", "FAKE_PAUSE_AT": str(pause)})
        self.addCleanup(run.kill)
        m.until(lambda: pause.with_name("pause.reached").exists(), lambda: run.poll() is not None)
        self.assertTrue(pause.with_name("pause.reached").exists(), m.output(run))
        self.assertFalse((m.data / "upgrade/stores/first/home").exists(), "the copy is not kept yet")
        self.assertIn(f"{m.data}/upgrade/stores/first/restoring", start.read_text())
        pause.touch()
        self.assertEqual(run.wait(timeout=120), 0, m.output(run))

    def test_a_home_that_cannot_be_copied_back_whole_says_so(self):
        """#217: a put back whose copy fails part way leaves the home incomplete, and marked: the error says
        to fix what failed and run the installer again before starting the agent, and that run finishes it."""
        m = Machine(self)
        self.older_store(m)
        home = m.data / self.STORE
        cp = shutil.which("cp", path=SYSTEM_PATH)
        m.write(m.bin / "cp", f'#!/bin/sh\nfor last; do :; done\n[ "$last" != "{home}/" ] || exit 1\nexec {cp} "$@"\n')
        failed = m.run(self.HARNESS, *self.store_args(m), env={"FAKE_FAIL": "systemctl --user restart"}, check=False)
        self.assertNotEqual(failed.returncode, 0)
        self.assertIn(f"the account home {home} could not be put back whole (above), and is left incomplete: fix "
                      "what failed, then run the installer again before you start the agent", failed.stderr)
        self.assertTrue((m.data / "upgrade/stores/first/restoring").is_file())
        (m.bin / "cp").unlink()
        m.run(self.HARNESS, *self.store_args(m))
        self.assertEqual(self.store_of(m), "new")
        self.no_copy(m)

    def test_a_name_with_a_newline_is_copied_and_put_back(self):
        """#217: an entry of the account home whose name holds a newline is copied and put back whole, as
        any other."""
        m = Machine(self)
        self.older_store(m)
        odd = m.data / self.STORE / "line\nbreak"
        odd.write_text("kept\n")
        failed = m.run(self.HARNESS, *self.store_args(m), env={"FAKE_FAIL": "systemctl --user restart"}, check=False)
        self.assertIn("put back the account home", failed.stdout, failed.stderr)
        self.assertEqual(odd.read_text(), "kept\n")
        self.assertEqual(self.store_of(m), "older")
        self.no_copy(m)

    def test_a_kill_while_the_store_goes_back_is_finished_by_the_next_run(self):
        """An upgrade that fails once the new core has opened the store, killed at any step as it puts the
        store back: the next run of the same agent, with --no-start, finishes putting the store back before
        it ends the upgrade, so the agent's home is never left half put back or missing. Neither it nor an
        install for another agent starts this one's services, which the killed run had stopped; one that
        puts its store back says how to start them."""
        fail = {"FAKE_FAIL": "systemctl --user restart"}
        m = Machine(self)
        self.older_store(m)
        m.run(self.HARNESS, *self.store_args(m), env=fail, stop=("KILL", 0), check=False)
        steps = int(m.steps.read_text())

        def one(m: Machine, _, step: int):
            m.run(self.HARNESS, *self.store_args(m), env=fail, stop=("KILL", step), check=False)
            m.save_state("killed")
            found = []
            for then in ("no-start", "codex"):
                m.restore_state("killed")
                m.log.write_text("")
                if then == "no-start":
                    ran = m.run(self.HARNESS, *self.store_args(m), "--no-start", check=False)
                else:
                    ran = m.run("codex", *m.args("codex", "--binary", str(m.core), "--name", "other"), check=False)
                calls = m.calls()
                starts = [c for c in calls if c.startswith(("systemctl --user start", "systemctl --user restart"))
                          and "marmot-agent-first" in c]
                wrong = None
                if ran.returncode != 0:
                    wrong = "the run failed"
                elif then == "no-start" and self.START not in ran.stdout:
                    wrong = "how to start all of the agent's services is not said"
                elif (m.data / "upgrade").exists():
                    wrong = "something is left under way"
                elif starts:
                    wrong = f"the agent's services are started: {starts}"
                elif self.store_of(m) not in ("older", "new"):
                    wrong = f"the store is {self.store_of(m)}"
                elif then == "codex" and self.store_of(m) != "older":
                    wrong = f"the store is {self.store_of(m)}"
                elif then == "codex" and "put back the account home" in ran.stdout and self.START not in ran.stdout:
                    wrong = "how to start the agent is not said"
                found.append((f"killed at step {step}, then {then}", wrong, ran.stderr))
            return found

        for found in map_with_machines(self, range(1, steps + 1), self.older_store, one):
            for said, wrong, stderr in found:
                with self.subTest(said):
                    self.assertIsNone(wrong, f"{said}:\n{stderr}")

    def test_every_step_keeps_the_store_with_its_core(self):
        """The store goes with the core, whatever step an upgrade of the agent is stopped at: never the older
        core with the store the new one made (U1, as every_step_together checks it). A killed upgrade that the
        same agent's install finishes leaves the new store and removes the copy; one that fails puts it back,
        and so does Codex's install, which cannot finish it (D-154)."""
        def together(m: Machine) -> dict:
            return {**self.shared_generations(m), "store": self.store_of(m)}

        self.every_step_together(self.HARNESS, self.store_args, self.older_store, together)

    def test_another_core_puts_back_an_upgrade_whose_store_moved(self):
        """An upgrade killed after the new core opened the agent's store, then the same agent installed with
        the older core, with --no-start or without: that run does not take the upgrade over, which would end it
        with the copy gone and the older core on the new store. It puts it back first, the store with it, then
        installs the older core on the older store."""
        def killed(step: int) -> Machine:
            m = Machine(self)
            self.older_store(m)
            m.run(self.HARNESS, *self.store_args(m), stop=("KILL", step), check=False)
            return m

        def moved(step: int) -> bool:
            m = killed(step)
            return (m.data / "upgrade/stores/first/home").is_dir() and self.store_of(m) == "new"

        counted = Machine(self)
        self.older_store(counted)
        counted.run(self.HARNESS, *self.store_args(counted), stop=("KILL", 0))
        steps = int(counted.steps.read_text())
        step = next((s for s in range(steps, 0, -1) if moved(s)), None)
        self.assertIsNotNone(step, "some step leaves the upgrade under way once the new core opened the store")
        for no_start in (True, False):
            with self.subTest(no_start=no_start):
                m = killed(step)
                older = m.dir / "older-core"
                ran = m.run(self.HARNESS, *m.args(self.HARNESS, "--binary", str(older), "--name", "first"),
                            *(["--no-start"] if no_start else []), check=False)
                self.assertEqual(ran.returncode, 0, ran.stderr)
                self.assertEqual(self.shared_generations(m)["core"], "older")
                self.assertEqual(self.store_of(m), "older", ran.stderr)
                self.no_copy(m)
                self.assertIn("with another marmot-agent core", ran.stdout)

    @unittest.skipUnless(shutil.which("flock", path=SYSTEM_PATH), "holds MDK's lock with flock")
    def test_a_store_that_cannot_go_back_keeps_the_new_core(self):
        """An upgrade that fails after the new core opened the store, while something else holds MDK's lock on
        the agent's home: the store cannot go back, so neither do the core and the support files, which are
        left new beside the new store, never the older core beside it. The record is kept, and the error says
        to run the installer again once nothing holds the home; that run, the lock let go, finishes the
        upgrade. The wait for the lock is cut from a minute to a second."""
        m = Machine(self)
        self.older_store(m)
        m.write(m.bin / "flock", '#!/bin/sh\nif [ "$1" = -w ] && [ "$2" = 60 ]; then shift 2; set -- -w 1 "$@"; fi\n'
                f'exec {shutil.which("flock", path=SYSTEM_PATH)} "$@"\n')
        pause = m.dir / "pause"
        run = m.start(self.HARNESS, *self.store_args(m),
                      env={"FAKE_PAUSE": "systemctl --user restart", "FAKE_PAUSE_AT": str(pause),
                           "FAKE_FAIL": "systemctl --user restart"})
        self.addCleanup(run.kill)
        m.until(lambda: pause.with_name("pause.reached").exists(), lambda: run.poll() is not None)
        self.assertTrue(pause.with_name("pause.reached").exists(), m.output(run))
        held = os.open(m.data / self.STORE / ".marmot-runtime.lock", os.O_WRONLY | os.O_APPEND)
        try:
            fcntl.flock(held, fcntl.LOCK_EX)
            pause.touch()
            self.assertNotEqual(run.wait(timeout=120), 0)
            out = m.output(run)
            self.assertIn("failing, as asked", out)
            self.assertEqual(self.shared_generations(m), {"core": "new", "install files": "new"}, out)
            self.assertEqual(self.store_of(m), "new", out)
            self.assertTrue((m.data / "upgrade/stores/first/home").is_dir(), "the record and its copy are kept")
            self.assertIn("Run this again once nothing holds the agent's account home", out)
            self.assertNotIn("put back the account home", out)
        finally:
            os.close(held)
        m.run(self.HARNESS, *self.store_args(m))
        self.assertEqual(self.shared_generations(m), {"core": "new", "install files": "new"})
        self.assertEqual(self.store_of(m), "new")
        self.no_copy(m)

    def test_the_start_command_on_macos_is_quoted(self):
        """How to start an agent left stopped, on macOS: each plist's path one word, a home with spaces too."""
        record = Path(tempfile.mkdtemp(prefix="marmot-install-")) / "first"
        self.addCleanup(shutil.rmtree, record.parent, True)
        record.mkdir()
        (record / "where").write_text("/the home\norg.marmot.marmot-agent.first\norg.marmot.marmot-agent.first.connector\n")
        launchd = "/Users/some one/Library/LaunchAgents"
        said = subprocess.run(["bash", "-c", '. "$1"; OS=Darwin; MA_LAUNCHD_DIR="$2"; services_hint "$3"',
                               "bash", str(HERE / "lib.sh"), launchd, str(record)],
                              capture_output=True, text=True, check=True).stdout
        command = said.split("start it again with: ", 1)[1].strip()
        uid = os.getuid()
        self.assertEqual(shlex.split(command), [
            "launchctl", "bootstrap", f"gui/{uid}", f"{launchd}/org.marmot.marmot-agent.first.plist", "&&",
            "launchctl", "bootstrap", f"gui/{uid}", f"{launchd}/org.marmot.marmot-agent.first.connector.plist"])

    def test_the_checksum_of_a_file_whose_name_holds_a_backslash(self):
        """#217: the checksum a store copy is kept for is the file's, whatever its name: sha256sum escapes a
        name with a backslash, and marks its line so, which the hash taken from its first field then held."""
        folder = Path(tempfile.mkdtemp(prefix="marmot-install-"))
        self.addCleanup(shutil.rmtree, folder, True)
        core = folder / "back\\slash"
        core.write_text("a core\n")
        said = subprocess.run(["bash", "-c", '. "$1"; sha256_of "$2"', "bash", str(HERE / "lib.sh"), str(core)],
                              capture_output=True, text=True, check=True).stdout
        self.assertEqual(said.strip(), hashlib.sha256(b"a core\n").hexdigest())

class Older(unittest.TestCase):
    """An older core does not go over a newer one unless asked to (D-226): every agent on the account runs the
    one core, and an older one opens no store that a newer one has moved forward."""

    # A core from before `marmot-agent version`, as v0.1.0 and v0.2.0-rc.1 to rc.11 are.
    SILENT = fake_core()
    # One that a signal ends before it has answered, and one that cannot be run at all.
    STOPPED, BROKEN = fake_core(says="kill $$"), "#!/nonexistent\n"
    NEW, OLD = "0.2.0-rc.12 (commit 11111111, MDK 22222222)", "0.2.0-rc.11 (commit 33333333, MDK 44444444)"

    @staticmethod
    def installed(m: Machine) -> str:
        return (m.home / ".local/bin/marmot-agent").read_text()

    @staticmethod
    def everything(m: Machine) -> tuple:
        """All that an install changes: what is in HOME, with modes and contents, and what it asked of the service
        managers and of the programs it runs."""
        return ({str(p.relative_to(m.home)): (mode(p), p.read_bytes() if p.is_file() else None)
                 for p in m.home.rglob("*")}, m.services(), m.calls())

    def account(self, m: Machine, text: str, channel: str) -> None:
        """Two agents on the core given, codex and pi, on a channel."""
        m.write(m.core, text)
        for harness in ("pi", "codex"):
            m.run(harness, *m.args(harness, "--binary", str(m.core), "--channel", channel))

    # The ways to install a core, each made to give the one with the text given: the arguments, and what else
    # Machine.run takes.
    def binary(self, m: Machine, text: str) -> tuple:
        m.write(m.dir / "offered", text)
        return ["--binary", str(m.dir / "offered")], {}

    def release(self, m: Machine, text: str) -> tuple:
        m.write(m.core, text)
        return ["--version", "v0.1.0"], {"env": {"MARMOT_AGENT_RELEASES": Download.release(self, m, tag="v0.1.0")}}

    def unpacked(self, m: Machine, text: str) -> tuple:
        """The script of a release unpacked by hand, its core beside it."""
        self.release(m, text)
        archive, = (m.dir / "releases/download/v0.1.0").glob("*.tar.gz")
        subprocess.run(["tar", "-xzf", str(archive), "-C", str(m.dir)], check=True)
        folder, = m.dir.glob("marmot-agent-*")
        return [], {"here": folder / "install"}

    def source(self, m: Machine, text: str) -> tuple:
        """A checkout, and a cargo that builds this core from it."""
        tree = m.dir / "checkout"
        shutil.copytree(HERE, tree / "install")
        for name in ("LICENSE", "Cargo.toml"):
            shutil.copy(ROOT / name, tree)
        self.binary(m, text)
        m.write(m.bin / "cargo", f"#!/bin/sh\nmkdir -p target/release && cp '{m.dir}/offered' target/release/marmot-agent\n")
        return ["--from-source"], {"here": tree / "install"}

    def stable(self, m: Machine, text: str) -> tuple:
        """The stable channel, whose latest release this core is."""
        _, how = self.release(m, text)
        (m.dir / "releases/latest").mkdir()
        (m.dir / "releases/latest/download").symlink_to(m.dir / "releases/download/v0.1.0")
        return ["--channel", "stable"], how

    def killed(self, m: Machine, text: str, harness: str = "codex") -> tuple:
        """--binary again, after an upgrade of codex to a core newer still was killed, with all it had started, as
        by a power cut, with that one in place."""
        newest, pause = m.dir / "newest", m.dir / "pause"
        m.write(newest, fake_core("0.3.0-rc.1 (commit 55555555, MDK 66666666)", "270 9 8"))
        run = m.start(harness, *m.args(harness, "--binary", str(newest)),
                      env={"FAKE_PAUSE": "systemctl --user restart", "FAKE_PAUSE_AT": str(pause)})
        self.addCleanup(run.kill)
        m.until((m.dir / "pause.reached").exists, lambda: run.poll() is not None)
        os.killpg(run.pid, signal.SIGKILL)
        run.wait()
        self.assertEqual(self.installed(m), newest.read_text(), m.output(run))
        return self.binary(m, text)

    def test_an_older_core_is_refused_unless_asked_for(self):
        """Each way #488 names, for one more agent. Refused, the run has changed nothing, and says which core is
        there, which was offered, and which agents --allow-downgrade may cost; given that, the older core goes in.
        So too one that may be older, as the one there was ended by a signal when it was asked. A dry run, which
        has no core to ask, says that the run may stop there."""
        older = "the marmot-agent offered, {}, is older than the one every agent on this account runs, {}.".format
        for way, channel, there, offered, why in (
                (self.binary, "stable", FAKE_CORE, OLDER_CORE, older(self.OLD, self.NEW)),
                (self.unpacked, "stable", FAKE_CORE, OLDER_CORE, older(self.OLD, self.NEW)),
                (self.source, "stable", FAKE_CORE, OLDER_CORE, older(self.OLD, self.NEW)),
                (self.release, "stable", FAKE_CORE, self.SILENT, older("v0.1.0", self.NEW)),
                (self.stable, "staging", FAKE_CORE, self.SILENT, older("the latest stable release", self.NEW)),
                (self.stable, "staging", self.SILENT + "# newer\n", self.SILENT,
                 older("the latest stable release", "one from the staging channel")),
                (self.killed, "stable", FAKE_CORE, OLDER_CORE, older(self.OLD, self.NEW)),
                (self.binary, "stable", self.STOPPED, FAKE_CORE, "the marmot-agent offered, or the one there, did not "
                                                                 "say which account stores it opens (above),")):
            with self.subTest(way=way.__name__, why=why):
                m = Machine(self)
                self.account(m, there, channel)
                args, how = way(m, offered)
                args = m.args("codex", "--name", "third", *args)
                before = self.everything(m)
                self.assertIn("would stop here, with nothing changed, if that marmot-agent is older than",
                              m.run("codex", *args, "--dry-run", **how).stdout)
                refused = m.run("codex", *args, **how, check=False)
                self.assertNotEqual(refused.returncode, 0)
                self.assertEqual(self.everything(m), before, refused.stderr)
                self.assertIn(f"nothing was installed: {why}", refused.stderr)
                self.assertRegex(refused.stderr, "--allow-downgrade .* may no longer start: codex, pi\n$")
                unknown = there == self.STOPPED
                self.assertEqual("marmot-agent version: no answer\n" in refused.stderr, unknown, refused.stderr)
                allowed = m.run("codex", *args, "--allow-downgrade", **how)
                self.assertEqual(self.installed(m), offered)
                goes_in = "a marmot-agent that may be the older one" if unknown else "the older marmot-agent"
                self.assertRegex(allowed.stderr, f"installing {goes_in}, as --allow-downgrade says: .* may no longer "
                                                 "start: codex, pi\n")
                self.assertNotIn("Restart them", allowed.stdout, "started again, they would be on the older core")

    def test_a_refused_update_changes_nothing_for_any_harness(self):
        """The harness's own steps, such as those for a gateway's plugin, come after the refusal."""
        for harness in HARNESSES:
            with self.subTest(harness):
                m = Machine(self)
                m.run(harness, *m.args(harness, "--binary", str(m.core)))
                way, _ = self.binary(m, OLDER_CORE)
                before = self.everything(m)
                refused = m.run(harness, *m.args(harness, *way), check=False)
                self.assertIn("nothing was installed: ", refused.stderr)
                self.assertEqual(self.everything(m), before)

    def test_a_refused_gateway_install_leaves_a_killed_upgrade_as_it_is(self):
        """A gateway's script puts back what another harness's killed run left before it reads the gateway, but it
        compares the cores before that: put back by a run that is then refused, the core before the killed run
        would be left with stores that agents started since have moved forward."""
        for harness, killed in (("hermes", "claude-code"), ("openclaw", "claude-code"), ("openclaw", "hermes")):
            with self.subTest(harness, killed=killed):
                m = Machine(self)
                args = m.args(killed, "--binary", str(m.core))
                m.run(killed, *args)
                if killed == "hermes":
                    way, _ = self.binary(m, OLDER_CORE)
                    m.killed_as_it_ends(killed, *args)
                else:
                    way, _ = self.killed(m, OLDER_CORE, killed)
                before = self.everything(m)
                refused = m.run(harness, *m.args(harness, *way), check=False)
                self.assertIn("nothing was installed: ", refused.stderr)
                self.assertEqual(self.everything(m), before)
                # One that is not older puts it back, and goes in, fetched once.
                goes_in = m.run(harness, *m.args(harness, "--binary", str(m.core)))
                self.assertEqual(goes_in.stdout.count("installing marmot-agent from "), 1, goes_in.stdout)
                self.assertEqual(self.installed(m), FAKE_CORE)
                self.assertFalse((m.data / "upgrade").exists())

    def test_the_core_that_is_there_is_not_older(self):
        """Not even one that does not say what it opens, on a machine that goes from staging to stable."""
        m = Machine(self)
        self.account(m, self.SILENT, "staging")
        m.run("codex", *m.args("codex", "--binary", str(m.core), "--channel", "stable"))

    def test_only_a_core_that_opens_older_stores_is_older(self):
        """No ordinary update is refused by mistake, and an MDK that moved one of its three kinds of store alone
        still counts. A None is a core from before `marmot-agent version`, and "" one that fails at it: then, as with
        any other answer, nothing goes in either. What is refused goes in with --allow-downgrade."""
        for what, channel, there, args, offered, goes_in in (
                ("a newer MDK", "staging", "268 8 7", (), "268 9 7", True),
                ("the same MDK, as from source at the same commit", "staging", "268 9 7", (), "268 9 7", True),
                ("staging to a stable of the same MDK", "staging", "268 9 7", ("--channel", "stable"), "268 9 7", True),
                ("staging to a stable of a later MDK", "staging", "268 9 7", ("--channel", "stable"), "270 9 8", True),
                ("the first core that says it", "staging", None, ("--channel", "stable"), "268 9 7", True),
                ("the first core with a store for its state", "stable", "268 9 7", (), "268 9 7 1", True),
                ("staging, before it was said", "staging", None, (), None, True),
                ("stable, before it was said", "stable", None, (), None, True),
                ("an older account store", "stable", "268 9 7", (), "264 9 7", False),
                ("an older shared store", "stable", "268 9 7", (), "268 8 7", False),
                ("an older cache", "stable", "268 9 7", (), "268 9 6", False),
                ("one older, though another is newer", "stable", "268 9 7", (), "270 8 7", False),
                ("one from before the state had a store", "stable", "268 9 7 1", (), "268 9 7", False),
                ("the one there fails to say it", "stable", "", (), "268 9 7", False),
                ("both fail to say it, as on a full disk", "stable", "", (), "", False),
                ("the one there cannot be run at all", "stable", self.BROKEN, (), "268 9 7", False),
                ("a signal ends the one offered", "stable", None, (), self.STOPPED, False)):
            with self.subTest(what):
                m = Machine(self)
                cores = [f"{self.SILENT}# {name}\n" if says is None else says if says.endswith("\n") else
                         fake_core(name, says) for name, says in (("there", there), ("offered", offered))]
                m.run("codex", *m.args("codex", "--binary", str(m.core), "--no-service", "--channel", channel))
                m.write(m.home / ".local/bin/marmot-agent", cores[0])
                way, _ = self.binary(m, cores[1])
                # A temporary folder nobody can write to, in which a core cannot say it, changes nothing.
                ran = m.run("codex", *m.args("codex", *way, "--no-service", *args), env={"TMPDIR": "/nonexistent"},
                            check=False)
                self.assertEqual((ran.returncode == 0, self.installed(m)), (goes_in, cores[goes_in]), ran.stderr)
                if not goes_in:
                    m.run("codex", *m.args("codex", *way, "--no-service", "--allow-downgrade", *args))
                    self.assertEqual(self.installed(m), cores[1])

    def test_an_update_names_the_other_agents_that_run_the_core_before_it(self):
        """They run it until they are started again, which the install leaves to the person: it says that they may, as
        a service may have been started again by itself meanwhile. One that is stopped starts on the new core anyway,
        and an install that brings no other core changes nothing for any."""
        for system, restart in (
                ("Linux", "systemctl --user restart marmot-agent-claude-code.service marmot-agent-goose.service"),
                ("Darwin", " && ".join(f"launchctl kickstart -k gui/{os.getuid()}/org.marmot.marmot-agent.{name}"
                                       for name in ("claude-code", "goose")))):
            with self.subTest(system=system):
                m = Machine(self)
                env = {"MARMOT_AGENT_OS": system}
                if system == "Darwin":
                    m.write(m.bin / "stat", Ready.BSD_STAT)
                way, _ = self.binary(m, OLDER_CORE)
                for harness in ("claude-code", "codex", "goose", "pi"):
                    out = m.run(harness, *m.args(harness, *way), env=env).stdout
                    self.assertNotIn("still run", out)
                services = m.dir / "services"
                services.write_text("".join(line for line in services.read_text().splitlines(True) if "pi" not in line))
                args = m.args("codex", "--binary", str(m.core))
                out = m.run("codex", *args, env=env).stdout
                self.assertIn("These agents may still run the marmot-agent from before, until they are started again: "
                              f"claude-code, goose\nRestart them, which ends what they are doing: {restart}\n", out)
                self.assertNotIn("still run", m.run("codex", *args, env=env).stdout)

    def containers(self) -> Machine:
        """Codex, a Pi of the person's own, and three Pis in containers: one runs, one is stopped and one has no
        service."""
        m = Machine(self)
        way, _ = self.binary(m, OLDER_CORE)
        m.run("codex", *m.args("codex", *way))
        m.run("pi", *m.args("pi", *way, "--name", "native"))
        for name, more in (("running", []), ("stopped", []), ("by-hand", ["--no-service"])):
            m.run("pi", *m.args("pi", *way, "--name", name, *more, container=True))
        services = m.dir / "services"
        services.write_text("".join(line for line in services.read_text().splitlines(True) if "stopped" not in line))
        return m

    def rerun(self, m: Machine, out: str) -> None:
        """Runs the commands an install printed for the three containers, and checks what they leave."""
        self.assertIn("cannot open the files people send, also after a restart: by-hand, running, stopped\n", out)
        self.assertIn("Then start these again yourself, as they have no service: by-hand\n", out)
        commands = re.search("Run Pi's installer again for them, .*?: (.*)\n", out)[1].split(" && ")
        own = {"by-hand": ["--no-service"], "running": [], "stopped": ["--no-start"]}
        self.assertEqual(len(commands), len(own))
        for (name, more), command in zip(own.items(), commands):
            script, *args = shlex.split(command)
            self.assertEqual(Path(script), HERE / "pi.sh")
            self.assertEqual(args, ["--name", name, "--binary", str(m.core), *more])
            last = m.run("pi", *args, here=Path(script).parent).stdout
            self.assertIn(f"MARMOT_AGENT_HOME='{m.data}/agents/{name}/home'\n",
                          (m.data / "agents" / name / "service.env").read_text())
        self.assertNotIn("Pi's installer", last)
        self.assertEqual((m.data / "lib/tools/pi/pi.sh").read_text(), (ROOT / "tools/pi/pi.sh").read_text())
        self.assertFalse((m.units / "marmot-agent-by-hand.service").exists())
        self.assertNotIn("running marmot-agent-stopped", "\n".join(m.services()), "a stopped agent stays stopped")

    def test_an_install_names_each_pi_container_that_lacks_a_part_of_the_inbox(self):
        """The core tells Pi of the files people send, but a container opens them only with a launcher that mounts
        them and an environment that names the agent's home (D-253). A restart brings neither. Either can be from
        before the other, as after Pi's installer took an older release or was put back. The commands named bring
        both. A Pi outside a container only restarts."""
        for old_launcher, old_environment in ((True, True), (True, False), (False, True)):
            with self.subTest(old_launcher=old_launcher, old_environment=old_environment):
                m = self.containers()
                launcher = m.data / "lib/tools/pi/pi.sh"
                if old_launcher:
                    launcher.write_text("# from before\n")
                for name in ("running", "stopped", "by-hand") if old_environment else ():
                    env = m.data / "agents" / name / "service.env"
                    lines = env.read_text().splitlines(True)
                    env.write_text("".join(line for line in lines if "MARMOT_AGENT_HOME=" not in line))
                args = m.args("codex", "--binary", str(m.core))
                out = m.run("codex", *args).stdout
                self.assertIn("Restart them, which ends what they are doing: systemctl --user restart "
                              "marmot-agent-native.service\n", out)
                # Said until it is done, also by an install that brings no other core.
                out = m.run("codex", *args).stdout
                self.assertNotIn("still run", out)
                self.rerun(m, out)

                # Up to date, they only restart, as any other agent.
                m.write(m.core, FAKE_CORE + "# newer\n")
                out = m.run("codex", *args).stdout
                self.assertNotIn("Pi's installer", out)
                self.assertIn(" marmot-agent-native.service marmot-agent-running.service\n", out)

    def test_an_install_names_no_script_that_would_bring_an_old_launcher_again(self):
        """The installed scripts can be newer than the Pi launcher installed beside them, which they would copy onto
        itself, for this run's own agent too. A release whose launcher does not mount the files has a core that tells
        Pi of none, so nothing is said."""
        m = self.containers()
        (m.data / "lib/tools/pi/pi.sh").write_text("# from before\n")
        for harness, args in (("codex", m.args("codex")), ("pi", ["--yes", "--name", "running"])):
            with self.subTest(harness):
                out = m.run(harness, *args, "--binary", str(m.core), here=m.data / "lib/install").stdout
                self.assertIn("after a restart: by-hand, running, stopped\n", out)
                self.assertIn("The support files beside this script are too old for it: use a newer checkout", out)
                self.assertIn(f": install/pi.sh --name by-hand --binary '{m.core}' --no-service && ", out)
        way, how = self.source(m, FAKE_CORE + "# newer\n")
        self.assertNotIn("Pi's installer", m.run("codex", *m.args("codex", *way), **how).stdout)


class Ready(unittest.TestCase):
    """A start counts once the core, and Claude Code's connector, say they are ready (D-178): on Linux the core
    tells systemd (Type=notify), on macOS it makes a file its launcher names, and the connector makes one on
    both. Until then an upgrade is not ended and its copy of the store is kept; one not ready in time is put
    back, as any failed start is (D-159)."""

    DARWIN = {"MARMOT_AGENT_OS": "Darwin"}
    # macOS's stat, as the installer calls it there, on this machine's.
    BSD_STAT = f"""#!/bin/sh
[ "$1 $2" = "-f %Lp" ] && exec {shutil.which("stat", path=SYSTEM_PATH)} -c %a "$3"
exec {shutil.which("stat", path=SYSTEM_PATH)} "$@"
"""

    def older(self, m: Machine, harness: str, env: dict) -> None:
        if env.get("MARMOT_AGENT_OS") == "Darwin":
            m.write(m.bin / "stat", self.BSD_STAT)
        older = m.dir / "older-core"
        m.write(older, OLDER_CORE)
        m.run(harness, *m.args(harness, "--binary", str(older)), env=env)

    def test_the_core_and_the_connector_are_launched_to_say_they_are_ready(self):
        m = Machine(self)
        m.run("claude-code", *m.args("claude-code", "--binary", str(m.core), "--name", "helper"))
        agent = m.data / "agents/helper"
        core = (m.units / "marmot-agent-helper.service").read_text()
        for line in ("Type=notify", "NotifyAccess=main", "TimeoutStartSec=120"):
            self.assertIn(f"\n{line}\n", core)
        self.assertIn("\nType=exec\n", (m.units / "marmot-agent-helper-connector.service").read_text())
        self.assertNotIn("MARMOT_AGENT_READY_FILE", (agent / "start").read_text(), "systemd hears it from the core")
        self.assertIn(f"export MARMOT_AGENT_READY_FILE='{agent}/connector.ready'\n", (agent / "connector").read_text())
        self.assertTrue((agent / "connector.ready").is_file())

    def test_on_macos_an_upgrade_ends_once_the_core_and_the_connector_are_ready(self):
        for harness in ("codex", "claude-code"):
            with self.subTest(harness=harness):
                m = Machine(self)
                self.older(m, harness, self.DARWIN)
                agent = m.data / "agents" / harness
                out = m.run(harness, *m.args(harness, "--binary", str(m.core)), env=self.DARWIN).stdout
                self.assertIn(f"export MARMOT_AGENT_READY_FILE='{agent}/core.ready'\n", (agent / "start").read_text())
                self.assertTrue((agent / "core.ready").is_file())
                self.assertEqual((harness in SOCKET), (agent / "connector.ready").is_file())
                self.assertEqual((m.home / ".local/bin/marmot-agent").read_text(), FAKE_CORE)
                self.assertIn("kept a copy of the agent's account home", out)
                self.assertFalse((m.data / "upgrade").exists(), "the upgrade ended, its copy of the store with it")

    def test_a_start_that_launchd_refuses_at_first_is_tried_again(self):
        """#450: for a moment after `launchctl print` no longer shows a service that was stopped, launchd can still
        refuse to start it. That must not undo the upgrade. One it goes on refusing is a failed start, whose reason
        is said once."""
        for refused, finished in ((2, True), (1000, False)):
            with self.subTest(refused=refused):
                m = Machine(self)
                self.older(m, "claude-code", self.DARWIN)
                launchd = m.dir / "launchd"
                launchd.mkdir()
                (m.bin / "launchctl").rename(launchd / "launchctl")
                m.write(m.bin / "launchctl", f"""#!/bin/sh
tries="{launchd}/tries-$(basename "$3")"
if [ "$1" = bootstrap ] && echo >>"$tries" && [ "$(wc -l <"$tries")" -le {refused} ]; then
    echo "Bootstrap failed: 5: Input/output error" >&2
    exit 5
fi
exec "{launchd}/launchctl" "$@"
""")
                result = m.run("claude-code", *m.args("claude-code", "--binary", str(m.core)),
                               env={**self.DARWIN, "MA_BOOTSTRAP_WAIT": "2"}, check=False)
                self.assertEqual(result.returncode == 0, finished, result.stderr)
                self.assertEqual((m.home / ".local/bin/marmot-agent").read_text(), FAKE_CORE if finished else OLDER_CORE)
                self.assertEqual(result.stderr.count("Bootstrap failed"), 0 if finished else 1, result.stderr)
                running = [service for service in m.services() if service.startswith("running ")]
                self.assertEqual(len(running), 2 if finished else 0, "the core's service and the connector's")

    def test_a_core_or_a_connector_not_ready_in_time_is_a_failed_start(self):
        uid = os.getuid()
        for system, harness, launcher, said in (
                ("Darwin", "codex", "start", "the agent's core did not say it was ready within 1 seconds "
                                             "(its logs: {agent}/logs/core.log)"),
                ("Darwin", "claude-code", "connector", "the Claude Code connector did not connect to the agent's "
                                                       "core within 1 seconds (its logs: {agent}/logs/connector.log)"),
                ("Linux", "claude-code", "connector", "the Claude Code connector did not connect to the agent's "
                                                      "core within 1 seconds")):
            with self.subTest(system=system, harness=harness):
                m = Machine(self)
                env = {"MARMOT_AGENT_OS": system}
                self.older(m, harness, env)
                enabled = [service for service in m.services() if service.startswith("enabled ")]
                agent = m.data / "agents" / harness
                failed = m.run(harness, *m.args(harness, "--binary", str(m.core)),
                               env={**env, "FAKE_NOT_READY": launcher, "MARMOT_AGENT_READY_WAIT": "1"}, check=False)
                self.assertNotEqual(failed.returncode, 0)
                self.assertIn(said.format(agent=agent), failed.stderr)
                self.assertEqual((m.home / ".local/bin/marmot-agent").read_text(), OLDER_CORE, failed.stderr)
                self.assertIn("put back the account home", failed.stdout)
                self.assertIn(f'the agent "{harness}" is left stopped; start it again with: ', failed.stderr)
                if system == "Darwin":
                    self.assertIn(f"launchctl bootstrap gui/{uid} ", failed.stderr)
                self.assertEqual(m.services(), enabled, "stopped, and still set up: only a first install's go (#487)")
                self.assertFalse((m.data / "upgrade").exists())


class Stop(unittest.TestCase):
    """A service that does not stop in time is killed. The core ends every stop by itself, within a limit of
    its own (D-220), which must stay under what each service manager gives it."""

    # What launchd gives a service whose file has no ExitTimeOut, on macOS 26 and 27.
    LAUNCHD_DEFAULT = 5

    @staticmethod
    def core_limit() -> float:
        """The core's limit in seconds, read from its source."""
        source = (ROOT / "crates/marmot-agent/src/stop.rs").read_text()
        unit, number = re.search(r"^pub const LIMIT: Duration = Duration::from_(secs|millis)\((\d+)\);$",
                                 source, re.MULTILINE).groups()
        return int(number) / {"secs": 1, "millis": 1000}[unit]

    def test_the_core_ends_a_stop_before_a_service_manager_kills_it(self):
        for system, line in (("Linux", r"TimeoutStopSec=(\d+)"),
                             ("Darwin", r"    <key>ExitTimeOut</key><integer>(\d+)</integer>")):
            with self.subTest(system=system):
                m = Machine(self)
                out = m.run("claude-code", *m.args("claude-code", "--binary", str(m.core), "--dry-run"),
                            env={"MARMOT_AGENT_OS": system}).stdout
                given = [int(seconds) for seconds in re.findall(rf"^    \| {line}$", out, re.MULTILINE)]
                self.assertEqual(len(given), 2, "the core's service and the connector's")
                self.assertLess(self.core_limit(), min(given))

    def test_the_core_ends_a_stop_in_time_under_an_older_launchd_file(self):
        """An upgrade writes the files of the agent it runs for, while every agent on the machine runs the new
        core: another agent's file may be an older one, which names no limit."""
        self.assertLess(self.core_limit(), self.LAUNCHD_DEFAULT)

    def test_a_launchd_service_is_waited_for_until_it_is_killed(self):
        """A service that ignores its stop is gone only once launchd has killed it. The installer waits longer
        than that, by a clock that each of its short sleeps moves on by a second here."""
        m = Machine(self)
        m.write(m.bin / "launchctl", "#!/bin/sh\nexit 0\n")
        script = ('. "$1"; sleep() { SECONDS=$((SECONDS + 1)); }; '
                  'launchd_bootout org.marmot.marmot-agent.codex || echo "$SECONDS $MA_STOP_WAIT"')
        out = subprocess.run(["bash", "-c", script, "_", str(HERE / "lib.sh")], capture_output=True, text=True,
                             env={**os.environ, "PATH": f"{m.bin}:{os.environ['PATH']}"}, check=True).stdout
        waited, killed = map(int, out.split())
        self.assertGreater(waited, killed)


class TwoAgents(unittest.TestCase):
    """Two agents of one gateway harness in one home share the core and the support files, and each
    has its own change to a gateway's plugin. A run for one agent never finishes an upgrade that holds
    another agent's plugin change, or one to another gateway: it puts that upgrade back first, the
    other's change with it, so no change is left to put stale copies back later (#180)."""

    @staticmethod
    def args(m: Machine, name: str, core=None) -> list:
        return m.args("hermes", "--binary", str(core or m.core), "--name", name)

    @staticmethod
    def own_hermes(m: Machine) -> dict:
        """The second agent's Hermes, beside the first's in ~/.hermes."""
        return {"HERMES_HOME": str(m.home / ".hermes-b")}

    @staticmethod
    def gateway(m: Machine, folder: str = ".hermes") -> dict:
        """The files of a Hermes. A folder put back empty may stay: replace_dir makes the one above."""
        root = m.home / folder
        return {str(p.relative_to(root)): p.read_text() for p in sorted(root.rglob("*")) if p.is_file()}

    @staticmethod
    def under_way(m: Machine) -> list:
        return sorted(str(p.relative_to(m.data)) for p in [*m.data.glob("agents/*/plugin-change"), m.data / "upgrade"]
                      if p.exists())

    def older(self, m: Machine) -> None:
        """Two Hermes agents, a and b, each in a Hermes of its own, installed with an older core."""
        first = m.dir / "older-core"
        m.write(first, OLDER_CORE)
        m.run("hermes", *self.args(m, "a", first))
        m.run("hermes", *self.args(m, "b", first), env=self.own_hermes(m))
        for marked in (m.data / "lib/python/marmot_hermes", m.data / "lib/install",
                       m.home / ".hermes/plugins/marmot", m.home / ".hermes-b/plugins/marmot"):
            (marked / "OLDER").write_text("an older file\n")

    def test_another_agent_puts_back_an_upgrade_it_cannot_finish(self):
        """Agent a's upgrade is killed at any step; then agent b's install, into its own Hermes, puts a's
        upgrade back, a's Hermes as it was with it, and installs its own. Before, b took the upgrade over
        and ended it with only its own change, leaving a's Hermes changed and a's record of the change
        under way, to put back stale copies over a later install."""
        counting = Machine(self)
        self.older(counting)
        counting.run("hermes", *self.args(counting, "a"), stop=("KILL", 0))
        steps = int(counting.steps.read_text())

        def setup(m: Machine):
            self.older(m)
            return self.gateway(m)

        def one(m: Machine, before, step: int):
            m.run("hermes", *self.args(m, "a"), stop=("KILL", step), check=False)
            left = (m.data / "upgrade").exists()
            killed = self.gateway(m)
            ran = m.run("hermes", *self.args(m, "b"), env=self.own_hermes(m), check=False)
            core = (m.home / ".local/bin/marmot-agent").read_text()
            return (step, left, before, killed, ran, self.gateway(m), self.gateway(m, ".hermes-b"), core,
                    (m.data / "lib/install/OLDER").exists(), self.under_way(m))

        put_back = 0
        for step, left, before, killed, ran, a, b, core, files_older, under_way in map_with_machines(self, range(1, steps + 1), setup, one):
            put_back += left and killed != before
            with self.subTest(step=step):
                said = f"a killed at step {step}, then b:\n{ran.stdout}\n{ran.stderr}"
                self.assertEqual(ran.returncode, 0, said)
                self.assertEqual(under_way, [], said)
                # A run of a stopped part way through its upgrade is put back with it; one stopped
                # after, its upgrade done, is left as it is.
                self.assertEqual(a, before if left else killed, said)
                self.assertNotIn("plugins/marmot/OLDER", b, said)
                self.assertEqual((core, files_older), (FAKE_CORE, False), said)
        self.assertGreater(put_back, 0, "some step leaves a's Hermes changed and its upgrade under way")

    def test_the_same_agent_and_gateway_finish_the_upgrade(self):
        """The agent whose run was killed part way through changing its gateway's plugin, run again with
        the same gateway, takes the upgrade over and finishes the change: what it finds names its own
        gateway's settings file (MA_GATEWAY)."""
        for harness in ("hermes", "openclaw"):
            if harness == "openclaw" and not REAL_NODE:
                continue
            with self.subTest(harness=harness):
                m = Machine(self)
                m.save_state("clean")
                args = m.args(harness, "--binary", str(m.core))
                m.run(harness, *args, stop=("KILL", 0))
                for step in range(int(m.steps.read_text()), 0, -1):
                    m.restore_state("clean")
                    m.run(harness, *args, stop=("KILL", step), check=False)
                    if (m.data / f"agents/{harness}/plugin-change").exists() and (m.data / "upgrade").exists():
                        break
                else:
                    self.fail("no step leaves a plugin change under way")
                out = m.run(harness, *args).stdout
                self.assertIn("this one finishes that", out)
                self.assertIn("plugin; this one finishes it", out)
                self.assertEqual(self.under_way(m), [])

    def test_the_same_agent_into_another_hermes_puts_back_the_first(self):
        """An agent's run killed once our plugin is in its Hermes, then its run again into another Hermes:
        the first Hermes is put back as it was, not left with half a change no run finishes, and the
        second gets the plugin, with copies of its own settings."""
        m = Machine(self)
        first = m.dir / "older-core"
        m.write(first, OLDER_CORE)
        m.run("codex", *m.args("codex", "--binary", str(first), "--name", "c"))
        before = self.gateway(m)
        killed = m.run("hermes", *self.args(m, "a"), env={"FAKE_HERMES_KILL": "plugins enable"}, check=False)
        self.assertNotEqual(killed.returncode, 0, killed.stdout)
        ran = m.run("hermes", *self.args(m, "a"), env=self.own_hermes(m), check=False)
        self.assertEqual(ran.returncode, 0, ran.stderr)
        self.assertEqual(self.gateway(m), before, ran.stdout)
        self.assertIn("plugins/marmot/plugin.yaml", self.gateway(m, ".hermes-b"))
        self.assertEqual(self.under_way(m), [], ran.stdout)

    def test_runs_for_two_agents_into_one_hermes_then_a_failure_put_back_all_of_it(self):
        """Agents a and b put into one Hermes, a's run killed once our plugin is in and before the
        Hermes names a's home, then b's the same way, then a's again, failing: the core, the support
        files and the Hermes are all as they were before a's first run. Before, a's last run put back
        its own change first, and then b's, whose copies are of what a's first run left: our plugin,
        beside the older core."""
        m = Machine(self)
        first = m.dir / "older-core"
        m.write(first, OLDER_CORE)
        m.run("codex", *m.args("codex", "--binary", str(first), "--name", "c"))
        before = (Upgrade.snapshot(m), self.gateway(m))
        kill = {"FAKE_HERMES_KILL": "plugins enable"}
        for name in ("a", "b"):
            killed = m.run("hermes", *self.args(m, name), env=kill, check=False)
            self.assertNotEqual(killed.returncode, 0, killed.stdout)
            self.assertTrue((m.home / ".hermes/plugins/marmot/plugin.yaml").exists(), killed.stdout)
        failed = m.run("hermes", *self.args(m, "a"), env={"FAKE_FAIL": "systemctl --user restart"}, check=False)
        self.assertNotEqual(failed.returncode, 0, failed.stdout)
        self.assertEqual((Upgrade.snapshot(m), self.gateway(m)), before, failed.stderr)
        self.assertEqual(self.under_way(m), [], failed.stderr)

    def test_another_agent_into_a_gateway_a_killed_run_named_puts_that_run_back(self):
        """Agent a's run into a gateway no agent had, killed just after the gateway names a's home, or as
        its upgrade ends, then agent b's into the same gateway: b's puts a's upgrade back, the gateway's
        settings with it, before it reads whom the gateway serves, and installs. Before, b read a's half-made
        settings first and stopped, saying the gateway was a's, and the recovery that would take them out
        never ran."""
        for harness, kill in (("hermes", {"FAKE_HERMES_KILL_AFTER": "config set platforms.marmot.home"}),
                              ("hermes", None),
                              ("openclaw", {"FAKE_OPENCLAW_KILL_AFTER": "config set channels.marmot"})):
            if harness == "openclaw" and not REAL_NODE:
                continue
            with self.subTest(harness=harness, kill=kill):
                m = Machine(self)
                first = m.dir / "older-core"
                m.write(first, OLDER_CORE)
                m.run("codex", *m.args("codex", "--binary", str(first), "--name", "c"))
                args = lambda name: m.args(harness, "--binary", str(m.core), "--name", name)
                if kill:
                    killed = m.run(harness, *args("a"), env=kill, check=False)
                    self.assertNotEqual(killed.returncode, 0, killed.stdout)
                else:
                    # Not a's first install, which b's would put back anyway (D-227): it had another Hermes before.
                    m.run(harness, *args("a"), env=self.own_hermes(m))
                    m.killed_as_it_ends(harness, *args("a"))
                self.assertIn(str(m.data / "agents/a/home"), (m.home / CHANGED[harness][0] / CHANGED[harness][1][0]).read_text())
                ran = m.run(harness, *args("b"), check=False)
                said = f"{ran.stdout}\n{ran.stderr}"
                self.assertEqual(ran.returncode, 0, said)
                self.assertIn("or for another agent, before this one stopped part way", ran.stdout)
                settings = (m.home / CHANGED[harness][0] / CHANGED[harness][1][0]).read_text()
                self.assertIn(str(m.data / "agents/b/home"), settings, said)
                self.assertNotIn(str(m.data / "agents/a/home"), settings, said)
                self.assertEqual(self.under_way(m), [], said)

    def test_a_first_install_reads_the_gateway_only_under_the_lock(self):
        """Agents a and b installed at once into one Hermes, in a home with no agent yet: b's run held
        up just after it reads whom the Hermes serves, then a's run. a's waits for b's to end, then
        finds b's home in the Hermes and stops; b's installs. Before, a first install took the lock
        only once it put the core in, so a's ran to its end while b's was held up, and b's then put
        its home over a's in the Hermes, which a's agent was left cut off from."""
        m = Machine(self)
        pause = m.dir / "pause"
        b = m.start("hermes", *self.args(m, "b"), env={"FAKE_HERMES_PAUSE_AFTER": "config get platforms.marmot.home",
                                                      "FAKE_PAUSE_AT": str(pause)})
        self.addCleanup(b.kill)
        reached = pause.with_name("pause.reached")
        m.until(reached.exists, lambda: b.poll() is not None)
        self.assertTrue(reached.exists(), m.output(b))
        a = m.start("hermes", *self.args(m, "a"))
        self.addCleanup(a.kill)
        m.until(lambda: "waiting for it" in m.output(a), lambda: a.poll() is not None)
        pause.touch()
        self.assertEqual(b.wait(timeout=120), 0, m.output(b))
        self.assertNotEqual(a.wait(timeout=120), 0, m.output(a))
        self.assertIn("waiting for it", m.output(a))
        self.assertIn(f"already connects to the agent whose home is {m.data / 'agents/b/home'}", m.output(a))
        config = json.loads((m.home / ".hermes/config.yaml").read_text())
        self.assertEqual(config["platforms"]["marmot"]["home"], str(m.data / "agents/b/home"))

    def test_a_refused_first_install_hands_the_lock_on(self):
        """A first install into a Hermes that serves another agent is refused, and takes away the data
        folder it made for the lock, the lock file with it. A run that waited for that lock opens the
        file again, so a run after it waits for it in turn, not taking a lock of its own on a new file
        while it holds one on a file that is gone."""
        m = Machine(self)
        (m.home / ".hermes").mkdir()
        (m.home / ".hermes/config.yaml").write_text(json.dumps({"platforms": {"marmot": {"home": "/elsewhere"}}}))
        held, holds = m.dir / "held", m.dir / "holds"
        refused = m.start("hermes", *self.args(m, "a"), env={"FAKE_HERMES_PAUSE_AFTER": "config get platforms.marmot.home",
                                                            "FAKE_PAUSE_AT": str(held)})
        self.addCleanup(refused.kill)
        m.until(held.with_name("held.reached").exists, lambda: refused.poll() is not None)
        self.assertTrue(m.data.exists(), m.output(refused))
        codex = lambda name, env: m.start("codex", *m.args("codex", "--binary", str(m.core), "--name", name), env=env)
        waited = codex("c", {"FAKE_PAUSE": "systemctl --user restart", "FAKE_PAUSE_AT": str(holds)})
        self.addCleanup(waited.kill)
        reached = holds.with_name("holds.reached")
        m.until(lambda: "waiting for it" in m.output(waited), reached.exists, lambda: waited.poll() is not None)
        self.assertIn("waiting for it", m.output(waited))
        held.touch()
        self.assertNotEqual(refused.wait(timeout=120), 0, m.output(refused))
        self.assertIn("already connects to the agent whose home is /elsewhere", m.output(refused))
        m.until(reached.exists, lambda: waited.poll() is not None)
        self.assertTrue(reached.exists(), m.output(waited))
        after = codex("d", {})
        self.addCleanup(after.kill)
        m.until(lambda: "waiting for it" in m.output(after), lambda: after.poll() is not None)
        self.assertIn("waiting for it", m.output(after))
        holds.touch()
        self.assertEqual(waited.wait(timeout=120), 0, m.output(waited))
        self.assertEqual(after.wait(timeout=120), 0, m.output(after))


class FilesFrom(unittest.TestCase):
    """A gateway's agent may send the files in the folder its gateway works in (D-090): the installer
    reads that folder from the gateway's own settings and lists it in `files_from` (provisional). It never
    lists the home itself (D-099), nor a folder that holds or lies in the agents' data, which would stop
    the core, nor one that holds or lies in the gateway's media cache, which holds the files people sent
    it on any platform, nor one that holds the gateway's own folder; then it lists none, and says how to.
    The folder it lists is there when the core starts, which opens it then or never."""

    def install(self, m: Machine, harness: str, env=None) -> str:
        return m.run(harness, *m.args(harness, "--binary", str(m.core), "--no-service"), env=env).stdout

    def settings(self, m: Machine, harness: str, env=None) -> tuple:
        out = self.install(m, harness, env)
        text = (m.data / f"agents/{harness}/settings.toml").read_text()
        return tomllib.loads(text).get("files_from"), text, out

    def hermes(self, m: Machine, terminal: dict, home=None) -> None:
        home = home or m.home / ".hermes"
        home.mkdir(parents=True)
        (home / "config.yaml").write_text(json.dumps({"terminal": terminal}))

    def openclaw(self, m: Machine, config: dict, state=None) -> None:
        state = state or m.home / ".openclaw"
        state.mkdir(parents=True, exist_ok=True)
        (state / "openclaw.json").write_text(json.dumps(config))

    def assertNone(self, files, text: str, out: str) -> None:
        self.assertIsNone(files, text)
        self.assertIn("# files_from = [", text)
        self.assertIn("The agent sends no files until you list a folder with files_from", out)

    def test_hermes_lists_the_folder_its_commands_run_in(self):
        for cwd, listed in (("{dir}/projects", "{dir}/projects"), ("~/projects", "{home}/projects")):
            with self.subTest(cwd=cwd):
                m = Machine(self)
                where = {"dir": m.dir, "home": m.home}
                self.hermes(m, {"cwd": cwd.format(**where), "backend": "local"})
                files, _, out = self.settings(m, "hermes")
                self.assertEqual(files, [listed.format(**where)])
                self.assertTrue(Path(files[0]).is_dir(), "the core opens the folder when it starts")
                self.assertIn(f"The agent may send the files in {files[0]} to a chat", out)

    def test_hermes_in_the_home_or_a_sandbox_lists_none(self):
        for terminal in ({"cwd": "."}, {}, {"cwd": "~"}, {"cwd": "/srv/projects", "backend": "docker"},
                         {"cwd": "~/.local/share"}, {"cwd": "~/.local/share/marmot-agent/agents"}):
            with self.subTest(terminal=terminal):
                m = Machine(self)
                self.hermes(m, terminal)
                self.assertNone(*self.settings(m, "hermes"))

    def test_hermes_in_a_folder_that_holds_or_lies_in_its_own_lists_none(self):
        """Hermes keeps its media cache, the files people sent it and the ones it made, in its home."""
        for cwd, hermes_home in (("~/.hermes/cache/documents", None), ("~/.hermes", None),
                                 ("{dir}/gateway", "{dir}/gateway/hermes"), ("{dir}/gateway/work", "{dir}/gateway")):
            with self.subTest(cwd=cwd, hermes_home=hermes_home):
                m = Machine(self)
                home = Path(hermes_home.format(dir=m.dir)) if hermes_home else None
                self.hermes(m, {"cwd": cwd.format(dir=m.dir)}, home)
                env = {"HERMES_HOME": str(home)} if home else None
                self.assertNone(*self.settings(m, "hermes", env))

    @unittest.skipUnless(REAL_NODE, "the OpenClaw installer reads JSON with node")
    def test_openclaw_lists_the_workspace_of_the_agent_its_channel_goes_to(self):
        two = {"ownership": "explicit", "entries": {"main": {"workspace": "~/main"}, "coding": {"workspace": "~/coding"}}}
        for config, env, listed in (({"agents": {"defaults": {"workspace": "{dir}/theirs"}}}, {}, "{dir}/theirs"),
                                    ({"agents": {"defaults": {"workspace": "{dir}/theirs"}, "entries": {"main": {
                                        "workspace": "~/main"}}}}, {}, "{home}/main"),
                                    ({}, {}, "{home}/.openclaw/workspace"),
                                    ({}, {"OPENCLAW_PROFILE": "work"}, "{home}/.openclaw-work/workspace"),
                                    ({"agents": two, "bindings": [{"agentId": "coding", "match": {"channel": "marmot"}}]},
                                     {}, "{home}/coding"),
                                    # A binding for another account of the channel, which the plugin has not.
                                    ({"agents": {**two, "defaults": {"systemAgent": {"agentId": "main"}}}, "bindings": [
                                        {"agentId": "coding", "match": {"channel": "marmot", "accountId": "other"}}]},
                                     {}, "{home}/main")):
            with self.subTest(config=config, env=env):
                m = Machine(self)
                where = {"dir": m.dir, "home": m.home}
                config = json.loads(json.dumps(config).replace("{dir}", str(m.dir)))
                profile = env.get("OPENCLAW_PROFILE")
                self.openclaw(m, config, m.home / f".openclaw-{profile}" if profile else None)
                files, _, out = self.settings(m, "openclaw", env)
                self.assertEqual(files, [listed.format(**where)], out)
                self.assertTrue(Path(files[0]).is_dir(), "the core opens the folder when it starts")

    @unittest.skipUnless(REAL_NODE, "the OpenClaw installer reads JSON with node")
    def test_openclaw_whose_chats_may_go_to_more_than_one_agent_lists_none(self):
        two = {"ownership": "explicit", "entries": {"main": {"workspace": "~/main"}, "coding": {"workspace": "~/coding"}}}
        for config in ({"agents": two},
                       {"agents": two, "bindings": [{"agentId": "main", "match": {"channel": "marmot"}},
                                                    {"agentId": "coding", "match": {"channel": "marmot", "peer": {
                                                        "kind": "group", "id": "c-1"}}}]},
                       {"agents": two, "bindings": [{"agentId": "coding", "match": {"channel": "marmot", "peer": {
                           "kind": "group", "id": "c-1"}}}]}):
            with self.subTest(config=config):
                m = Machine(self)
                self.openclaw(m, config)
                files, text, out = self.settings(m, "openclaw")
                self.assertNone(files, text, out)
                self.assertIn("list the workspace of the agent that takes them", text)

    @unittest.skipUnless(REAL_NODE, "the OpenClaw installer reads JSON with node")
    def test_openclaw_in_a_folder_that_holds_its_state_or_its_media_lists_none(self):
        for workspace, state in (("~/.openclaw/media/outbound", None), ("~/.openclaw/media", None),
                                 ("{dir}/gateway", "{dir}/gateway/state")):
            with self.subTest(workspace=workspace, state=state):
                m = Machine(self)
                state = Path(state.format(dir=m.dir)) if state else None
                self.openclaw(m, {"agents": {"defaults": {"workspace": workspace.format(dir=m.dir)}}}, state)
                env = {"OPENCLAW_STATE_DIR": str(state)} if state else None
                self.assertNone(*self.settings(m, "openclaw", env))

    def test_a_run_again_adds_files_from_to_kept_settings_without_one_and_keeps_one_that_is_there(self):
        m = Machine(self)
        self.hermes(m, {"cwd": str(m.dir / "projects")})
        files, text, _ = self.settings(m, "hermes")
        self.assertEqual(files, [str(m.dir / "projects")])
        settings = m.data / "agents/hermes/settings.toml"
        # Settings from before the installer listed a folder.
        older = "\n".join(line for line in text.splitlines() if "files_from" not in line and "D-090" not in line)
        settings.write_text(older + "\n")
        files, again, out = self.settings(m, "hermes")
        self.assertEqual(files, [str(m.dir / "projects")])
        self.assertEqual(tomllib.loads(again)["connector"], tomllib.loads(text)["connector"])
        self.assertIn(f"The agent may send the files in {m.dir / 'projects'} to a chat", out)
        # One the person changed is theirs, even when Hermes now works elsewhere.
        settings.write_text(again.replace(str(m.dir / "projects"), str(m.dir / "mine")))
        (m.home / ".hermes/config.yaml").write_text(json.dumps({"terminal": {"cwd": str(m.dir / "elsewhere")}}))
        files, kept, out = self.settings(m, "hermes")
        self.assertEqual(files, [str(m.dir / "mine")])
        self.assertEqual(kept.count("files_from"), again.count("files_from"))
        self.assertFalse((m.dir / "elsewhere").exists())
        self.assertIn("files_from in its settings lists the folders", out)
        self.assertNotIn(str(m.dir / "elsewhere"), out)
        # None to list, and a run again adds no second comment.
        m = Machine(self)
        self.hermes(m, {})
        _, first, _ = self.settings(m, "hermes")
        _, second, _ = self.settings(m, "hermes")
        self.assertEqual(first, second)

    # The line `marmot-agent import` writes above the old connector's media folders (import/mod.rs).
    IMPORTED = "# Only the folders the old connector let files be sent from; never the working folder."

    def moved(self, m: Machine, harness: str, title: str, listed: list) -> Path:
        """An install of today's connector moved over, its settings as the import wrote them, with the
        old connector's media folders in `files_from`; and that connector's plugin in the gateway."""
        if harness == "hermes":
            old = m.home / ".hermes/plugins/marmot"
            old.mkdir(parents=True)
            (old / "plugin.yaml").write_text("name: marmot\ndescription: the old connector's\n")
        else:
            old = m.home / ".openclaw/extensions/marmot"
            old.mkdir(parents=True)
            (old / "package.json").write_text(json.dumps({"name": "@marmot-protocol/openclaw-marmot"}))
        old_home, settings = Boundaries.imported(m, harness, title)
        text = settings.read_text().replace("\n[connector]\n", "")
        line = "files_from = [" + ", ".join(json.dumps(str(f)) for f in listed) + "]"
        settings.write_text(f"{text}{self.IMPORTED}\n{line}\n\n[connector]\n")
        if harness == "openclaw":
            channel = {"enabled": True, "home": str(old_home), "socketPath": f"{old_home}/dev/wn-agent.sock"}
            config = json.loads((m.home / ".openclaw/openclaw.json").read_text())
            (m.home / ".openclaw/openclaw.json").write_text(json.dumps({**config, "channels": {"marmot": channel}}))
        return settings

    def replace(self, m: Machine, harness: str) -> tuple:
        out = m.run(harness, *m.args(harness, "--binary", str(m.core), "--no-service", "--replace-plugin")).stdout
        text = (m.data / f"agents/{harness}/settings.toml").read_text()
        return tomllib.loads(text).get("files_from"), text, out

    def test_a_moved_gateway_lists_its_folder_beside_the_old_connectors(self):
        """`--replace-plugin` lists the gateway's folder as a fresh install does (D-119), after the old
        connector's media folders, which stay; a run again lists it once."""
        for listed in ([], ["{dir}/media"], ["{dir}/media", "{dir}/more"]):
            with self.subTest(listed=listed):
                m = Machine(self)
                old = [f.format(dir=m.dir) for f in listed]
                self.hermes(m, {"cwd": str(m.dir / "projects"), "backend": "local"})
                self.moved(m, "hermes", "Hermes", old)
                files, text, out = self.replace(m, "hermes")
                self.assertEqual(files, [*old, str(m.dir / "projects")], text)
                self.assertTrue((m.dir / "projects").is_dir(), "the core opens the folder when it starts")
                self.assertNotIn(self.IMPORTED, text, "the import's comment says what is listed no longer")
                self.assertIn(f"and {m.dir / 'projects'}, where Hermes works", out)
                again, text_again, _ = self.replace(m, "hermes")
                self.assertEqual(again, files)
                self.assertEqual(text_again, text)

    def test_a_moved_gateway_in_its_home_or_a_sandbox_lists_only_the_old_folders(self):
        """The same exclusions as a fresh install: then the old connector's folders are all there is. The
        agent's home stays where the old connector had it, out of the agents' data, and a folder that holds
        or lies in it is not listed either, or the core would not start; nor one that holds or lies in the
        backup of it the import took, which the import leaves out of files_from too."""
        backup = "~/.marmot-agents/hermes.backup-20261122T000000Z"  # as Boundaries.imported names it
        for terminal in ({"cwd": "."}, {"cwd": "/srv/projects", "backend": "docker"}, {"cwd": "~/.hermes/cache"},
                         {"cwd": "~/.marmot-agents/hermes/work"}, {"cwd": "~/.marmot-agents"},
                         {"cwd": backup}, {"cwd": f"{backup}/work"}):
            with self.subTest(terminal=terminal):
                m = Machine(self)
                self.hermes(m, terminal)
                settings = self.moved(m, "hermes", "Hermes", [str(m.dir / "media")])
                before = settings.read_text()
                files, text, out = self.replace(m, "hermes")
                self.assertEqual(files, [str(m.dir / "media")])
                self.assertEqual(text, before)
                self.assertIn("files_from in its settings lists the folders", out)

    def test_a_moved_gateway_leaves_a_files_from_the_person_wrote_otherwise(self):
        """Only the line the import wrote, with its comment directly above it, is changed. A line the
        person wrote, or changed so it is no longer one the import writes, is theirs, even one in a single
        line: it is left as it is, and the installer says how to add the folder."""
        mine = {
            "several lines": 'files_from = [\n  "/srv/mine",\n]',
            "a trailing comma": 'files_from = ["/srv/mine",]',
            "a comment after it": 'files_from = ["/srv/mine"]  # mine',
            "no comment above, empty": "files_from = []",
            "no comment above": 'files_from = ["/srv/mine"]',
            "another comment above": '# Mine.\nfiles_from = ["/srv/mine"]',
        }
        for case, line in mine.items():
            with self.subTest(case=case):
                m = Machine(self)
                self.hermes(m, {"cwd": str(m.dir / "projects"), "backend": "local"})
                settings = self.moved(m, "hermes", "Hermes", [])
                text = settings.read_text()
                if case.startswith("no comment") or case.startswith("another"):
                    text = text.replace(f"{self.IMPORTED}\n", "")
                text = text.replace("files_from = []", line)
                settings.write_text(text)
                files, after, out = self.replace(m, "hermes")
                self.assertEqual(files, tomllib.loads(text).get("files_from"))
                self.assertEqual(after, text)
                self.assertIn(f"add {m.dir / 'projects'}", out)

    def test_a_moved_gateway_already_listing_its_folder_changes_nothing(self):
        """The old connector may have let files be sent from the folder the gateway works in: it is
        listed once, and the settings are left as the import wrote them."""
        m = Machine(self)
        listed = [str(m.dir / "projects")]
        self.hermes(m, {"cwd": listed[0], "backend": "local"})
        before = self.moved(m, "hermes", "Hermes", listed).read_text()
        files, text, out = self.replace(m, "hermes")
        self.assertEqual((files, text), (listed, before))
        self.assertIn(f"and {listed[0]}, where Hermes works", out)

    def test_a_moved_gateway_that_works_elsewhere_now_lists_the_new_folder(self):
        """The folder the installer added is its own while its comment stays above the line: run again
        after the gateway has moved to another folder, it lists that one in its place."""
        m = Machine(self)
        old = [str(m.dir / "media")]
        self.hermes(m, {"cwd": str(m.dir / "projects"), "backend": "local"})
        self.moved(m, "hermes", "Hermes", old)
        files, _, _ = self.replace(m, "hermes")
        self.assertEqual(files, [*old, str(m.dir / "projects")])
        (m.home / ".hermes/config.yaml").write_text(
            json.dumps({"terminal": {"cwd": str(m.dir / "elsewhere"), "backend": "local"}}))
        files, text, out = self.replace(m, "hermes")
        self.assertEqual(files, [*old, str(m.dir / "elsewhere")], text)
        self.assertTrue((m.dir / "elsewhere").is_dir())
        self.assertIn(f"and {m.dir / 'elsewhere'}, where Hermes works", out)
        again, text_again, _ = self.replace(m, "hermes")
        self.assertEqual((again, text_again), (files, text))

    def test_a_moved_gateway_folder_is_written_as_it_is_named(self):
        """A folder's name is copied into the line as it is, whatever characters it holds."""
        for name in ("R&D", "a\\b", "R&D\\&1"):
            with self.subTest(name=name):
                m = Machine(self)
                old = [str(m.dir / "media")]
                self.hermes(m, {"cwd": str(m.dir / name), "backend": "local"})
                self.moved(m, "hermes", "Hermes", old)
                files, text, _ = self.replace(m, "hermes")
                self.assertEqual(files, [*old, str(m.dir / name)], text)
                again, text_again, _ = self.replace(m, "hermes")
                self.assertEqual((again, text_again), (files, text))

    @unittest.skipUnless(REAL_NODE, "the OpenClaw installer reads JSON with node")
    def test_a_moved_openclaw_lists_its_workspace_beside_the_old_connectors(self):
        m = Machine(self)
        self.openclaw(m, {"agents": {"defaults": {"workspace": str(m.dir / "theirs")}}})
        self.moved(m, "openclaw", "OpenClaw", [str(m.dir / "media")])
        files, text, out = self.replace(m, "openclaw")
        self.assertEqual(files, [str(m.dir / "media"), str(m.dir / "theirs")], out)
        self.assertTrue((m.dir / "theirs").is_dir())


class Wrappers(unittest.TestCase):
    """The scripts that start a harness's container check its mounts again, and wait for the core."""

    def setUp(self):
        self.m = Machine(self)
        self.agent = self.m.dir / "agent"
        (self.agent / "home/socket").mkdir(parents=True)
        (self.agent / "state/x").mkdir(parents=True)
        self.work = self.m.dir / "work"
        self.work.mkdir()

    def run_script(self, script: str, *args: str, timeout=30, cwd=None, env=None) -> subprocess.CompletedProcess:
        environment = {"PATH": f"{self.m.bin}:{SYSTEM_PATH}", "FAKE_LOG": str(self.m.log), "HOME": str(self.m.home),
                       "MODEL_BASE_URL": "https://models.example/v1", "MODEL_NAME": "some/model"}
        environment.update(env or {})
        for name in [k for k, v in environment.items() if v is None]:
            del environment[name]
        return subprocess.run([str(ROOT / script), *args], env=environment, cwd=cwd or self.work,
                              stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=timeout)

    def serve_core(self, after=0.0):
        """Plays the core: its token and its socket, in the agent's home, after a while."""
        home = self.agent / "home"

        def core():
            import socket
            import time
            time.sleep(after)
            (home / "connector.token").write_text("ab" * 32)
            listener = socket.socket(socket.AF_UNIX)
            listener.bind(str(home / "socket/marmot-agent.sock"))
            self.addCleanup(listener.close)

        import threading
        thread = threading.Thread(target=core)
        thread.start()
        return thread

    def wrappers(self, work: Path) -> list:
        """Each container script, as its harness's install starts it, on a work folder."""
        home, state = self.agent / "home", self.agent / "state"
        return [
            ("tools/goose/goose-acp.sh", [str(self.m.key), str(self.agent / "goose")], work),
            ("tools/pi/pi.sh", [str(self.m.key), str(self.agent / "pi"), "--version"], work),
            ("packages/openclaw/run.sh", [str(home), str(state), str(work), str(self.m.key)], self.work),
            ("python/hermes/run.sh", [str(home), str(work), "v", str(self.m.key)], self.work),
        ]

    def test_the_folder_of_every_agent_is_kept_out_of_the_work_folder(self):
        data = self.m.dir / "around/data"
        (data / "agents/other/home").mkdir(parents=True)
        (self.m.dir / "into-data").symlink_to(data / "agents/other")
        env = {"MARMOT_AGENT_DATA": str(data)}
        for work in (data / "agents/other/home", self.m.dir / "into-data/home", self.m.dir / "around"):
            for script, args, cwd in self.wrappers(work):
                with self.subTest(script=script, work=str(work)):
                    result = self.run_script(script, *args, cwd=cwd, env=env)
                    self.assertEqual(result.returncode, 2, result.stderr)
                    self.assertIn("the work folder and the agents' folder must not hold one another", result.stderr)
        self.assertEqual([c for c in self.m.calls() if c.startswith("docker run")], [])
        # A work folder beside it is fine.
        self.serve_core().join()
        for script, args, cwd in self.wrappers(self.work):
            with self.subTest(script=script, work="beside"):
                result = self.run_script(script, *args, cwd=cwd, env=env)
                self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(len([c for c in self.m.calls() if c.startswith("docker run")]), 4)

    def test_no_container_script_has_a_default_endpoint_or_model(self):
        # Each needs both from its environment, as the installer writes them (D-100).
        self.serve_core().join()
        for name in ("MODEL_BASE_URL", "MODEL_NAME"):
            for script, args, cwd in self.wrappers(self.work):
                with self.subTest(script=script, without=name):
                    result = self.run_script(script, *args, cwd=cwd, env={name: None})
                    self.assertEqual(result.returncode, 2, result.stderr)
                    self.assertIn(f"set {name}", result.stderr)
        self.assertEqual([c for c in self.m.calls() if c.startswith("docker run")], [])
        # Goose takes the endpoint as one address, as the others do, and Goose's own mode unless told.
        result = self.run_script("tools/goose/goose-acp.sh", str(self.m.key), str(self.agent / "goose"),
                                 env={"MODEL_BASE_URL": "https://models.example/api/v1/"})
        self.assertEqual(result.returncode, 0, result.stderr)
        run = [c for c in self.m.calls() if c.startswith("docker run")][-1]
        self.assertIn("-e MODEL_HOST=https://models.example ", run)
        self.assertIn("-e MODEL_BASE_PATH=api/v1/chat/completions ", run)
        self.assertIn("-e MODEL_NAME=some/model ", run)
        self.assertNotIn("GOOSE_MODE", run)

    def test_openclaw_passes_on_the_plugins_lines_only(self):
        import re
        source = "".join(p.read_text() for p in sorted((ROOT / "packages/openclaw/src").glob("*.ts")))
        calls = re.findall(r'(?:\bsay|this\.warn)\((["`])((?:(?!\1).)*)\1\)', source)
        self.assertGreaterEqual(len(calls), 11, "the plugin's messages are found in its source")
        lines = []
        for _, message in calls:
            for did in ("sent without its native message", "cut to fit"):
                lines.append(re.sub(r"\$\{[^}]*\}", lambda m: did if "did" in m.group(0) else "a_kind/of-it.1", message))
        plugin = sorted({f"marmot-agent-openclaw: {line}" for line in lines})
        plugin.append("2026-11-21T10:00:00.123+00:00 marmot-agent-openclaw: OpenClaw's run of a message failed")
        gateway = [
            "2026-11-21T10:00:00.123Z [gateway] what someone said in the chat",
            "marmot-agent-openclaw: what someone said in the chat",
            "marmot-agent-openclaw: OpenClaw's run of a message failed: what someone said",
            "marmot-agent-openclaw: OpenClaw refused a call (what someone said, in full)",
        ]
        output = self.m.dir / "gateway.out"
        output.write_text("\n".join(plugin + gateway) + "\n")
        self.m.write(self.m.bin / "docker", 'echo "docker $*" >> "$FAKE_LOG"\n[ "$1" = run ] && cat "$FAKE_OUTPUT"\nexit 0\n')
        self.serve_core().join()
        result = self.run_script("packages/openclaw/run.sh", str(self.agent / "home"), str(self.agent / "state"),
                                 str(self.work), str(self.m.key), env={"FAKE_OUTPUT": str(output)})
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stderr.splitlines(), plugin)

    def test_a_gateway_sees_its_work_folder_where_the_core_does(self):
        """A gateway's plugin hands the core the path its agent names (D-090): the container mounts the work
        folder at the same path, and its gateway works there."""
        self.serve_core().join()
        for script, args, _ in self.wrappers(self.work)[2:]:
            with self.subTest(script=script):
                result = self.run_script(script, *args)
                self.assertEqual(result.returncode, 0, result.stderr)
                run = [c for c in self.m.calls() if c.startswith("docker run")][-1]
                self.assertIn(f" --mount type=bind,source={self.work},target={self.work} ", run)
                self.assertIn(f" -w {self.work} ", run)
                self.assertIn(f" -e MARMOT_WORK={self.work} ", run)
                self.assertNotIn(":/work", run)
        comma = self.m.dir / "a,b"
        comma.mkdir()
        for script, args, _ in self.wrappers(comma)[2:]:
            with self.subTest(script=script, work="a,b"):
                result = self.run_script(script, *args)
                self.assertEqual(result.returncode, 2, result.stderr)
                self.assertIn("must not have a comma", result.stderr)

    def test_a_work_folder_holding_the_state_is_refused(self):
        home, state = self.agent / "home", self.agent / "state"
        cases = [
            ("tools/goose/goose-acp.sh", [str(self.m.key), str(self.m.dir)], "must not hold one another"),
            ("packages/openclaw/run.sh", [str(home), str(state), str(self.m.dir), str(self.m.key)], "must not hold"),
            ("packages/openclaw/run.sh", [str(home), str(state), str(state / "x/../x"), str(self.m.key)], "must not be inside"),
            ("python/hermes/run.sh", [str(home), str(self.agent), "v", str(self.m.key)], "must not hold"),
        ]
        (self.m.dir / "link").symlink_to(self.m.dir)
        cases.append(("python/hermes/run.sh", [str(home), str(self.m.dir / "link"), "v", str(self.m.key)], "must not hold"))
        for script, args, message in cases:
            with self.subTest(script=script, work=args[-3] if len(args) > 2 else args[-1]):
                result = self.run_script(script, *args)
                self.assertEqual(result.returncode, 2, result.stderr)
                self.assertIn(message, result.stderr)
        self.assertEqual([c for c in self.m.calls() if c.startswith("docker run")], [])

    def test_openclaw_waits_for_the_core(self):
        home = self.agent / "home"
        self.serve_core(after=2)
        result = self.run_script("packages/openclaw/run.sh", str(home), str(self.agent / "state"), str(self.work),
                                 str(self.m.key))
        self.assertEqual(result.returncode, 0, result.stderr)
        run = [c for c in self.m.calls() if c.startswith("docker run")]
        self.assertEqual(len(run), 1)
        self.assertIn("--log-driver=none", run[0])
        self.assertIn(f"--mount type=bind,source={home}/connector.token,target=/marmot/connector.token,readonly",
                      run[0])
        self.assertFalse((home / "connector.token").is_dir())


class PutBack(unittest.TestCase):
    """How lib.sh puts back an upgrade that did not end, with a step of it failing, which no stand-in
    makes fail: run on lib.sh's own functions."""

    def lib(self, script: str, **env) -> subprocess.CompletedProcess:
        return subprocess.run(["bash", "-c", f'. "{HERE}/lib.sh"; DRY_RUN=0\n{script}'],
                              capture_output=True, text=True, env={**os.environ, **env})

    def test_another_installer_cannot_put_back_a_manual_plugin_over_clawhub(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            upgrade, plugin, backup = (root / name for name in ("upgrade", "plugin", "backup"))
            for path in (upgrade, plugin, backup):
                path.mkdir()
            package = plugin / "package.json"
            installed = json.dumps({"name": "@marmot-protocol/marmot-agent-openclaw"})
            package.write_text(installed)
            (backup / "package.json").write_text(json.dumps({"name": "marmot-agent-openclaw"}))
            record = root / "plugin-change"
            record.write_text(f"own\t{plugin}\t{backup}\n")
            (upgrade / "list").touch()
            (upgrade / "plugin-changes").write_text(f"{record}\n")
            ran = self.lib(
                'store_records() { echo "unexpected recovery" >&2; return 1; }\n'
                'upgrade_put_back other; echo "upgrade status $?"\n'
                'put_back_change "$RECORD"; echo "change status $?"',
                MA_UPGRADE=str(upgrade), RECORD=str(record),
            )
            self.assertIn("upgrade status 1", ran.stdout)
            self.assertIn("change status 1", ran.stdout)
            self.assertIn("an interrupted manual install still holds OpenClaw backups", ran.stderr)
            self.assertNotIn("unexpected recovery", ran.stderr)
            self.assertEqual(package.read_text(), installed)
            self.assertTrue(record.is_file())
            self.assertTrue((backup / "package.json").is_file())

    def test_a_plugin_change_that_fails_to_go_back_keeps_the_ones_before_it(self):
        """The plugin changes an upgrade lists go back the last first, as each one's copies are of what
        the one before it left. One that fails stops the rest, so an earlier one never puts back its
        older copies while a later one is still to go back."""
        with tempfile.TemporaryDirectory() as tmp:
            tmp = Path(tmp)
            upgrade = tmp / "upgrade"
            upgrade.mkdir()
            records = [tmp / name / "plugin-change" for name in ("first", "second")]
            for record in records:
                record.parent.mkdir()
                record.write_text("")
            (upgrade / "plugin-changes").write_text("".join(f"{r}\n" for r in records))
            log = tmp / "put-back"
            ran = self.lib(
                'put_back_change() { case $1 in */second/*) return 1 ;; esac; printf "%s\\n" "$1" >>"$LOG"; }\n'
                'upgrade_put_back_changes; echo "status $?"',
                MA_UPGRADE=str(upgrade), LOG=str(log))
            self.assertIn("status 1", ran.stdout, ran.stderr)
            self.assertFalse(log.exists(), "nothing put back before the one that failed")
            self.assertTrue(all(r.exists() for r in records))

    def test_the_change_of_a_run_that_fails_goes_back_in_its_turn(self):
        """A run that fails puts its own plugin change back in the same replay as the others its upgrade
        lists, the last first: listed before another, it goes back after it, as the other's copies may
        be of what this one left. Before, it went back first, and the other's copies over it (#180). One
        that fails to go back still stops those before it."""
        for failing, expected in ((None, ["second", "first"]), ("second", [])):
            with self.subTest(failing=failing), tempfile.TemporaryDirectory() as tmp:
                tmp = Path(tmp)
                data = tmp / "data"
                upgrade = data / "upgrade"
                upgrade.mkdir(parents=True)
                (upgrade / "list").write_text("")
                records = [tmp / name / "plugin-change" for name in ("first", "second")]
                for record in records:
                    record.parent.mkdir()
                    record.write_text("")
                (upgrade / "plugin-changes").write_text("".join(f"{r}\n" for r in records))
                log = tmp / "put-back"
                ran = self.lib(
                    'put_back_change() { r=${1:-$MA_CHANGE}; case $r in */$FAILING/*) return 1 ;; esac\n'
                    '    basename "$(dirname "$r")" >>"$LOG"; }\n'
                    'image_put_back_from() { return 0; }\n'
                    'HARNESS_TITLE=Hermes MA_UPGRADING=1 MA_CHANGING=1 MA_PREPARED=0 MA_WORK="" MA_STAGED=0\n'
                    'finish 1',
                    MA_DATA=str(data), MA_UPGRADE=str(upgrade), MA_CORE=str(tmp / "core"), MA_LIB=str(tmp / "lib"),
                    MA_CHANGE=str(records[0]), LOG=str(log), FAILING=failing or "none")
                self.assertEqual(log.read_text().split() if log.exists() else [], expected, ran.stderr)
                self.assertEqual([r.exists() for r in records], [bool(failing)] * 2, ran.stderr)

    def test_a_record_of_this_runs_change_that_cannot_be_removed_keeps_the_upgrade(self):
        """A run that fails puts its own plugin change back, and then cannot remove the record of it: the
        record stays, with the copy of our plugin it names, the replay stops before the changes listed
        before it, and the upgrade's record is kept, for the next run to put the same copies back. Before,
        the copy went and the replay went on, retiring the upgrade with the record naming a copy gone."""
        with tempfile.TemporaryDirectory() as tmp:
            tmp = Path(tmp)
            data = tmp / "data"
            upgrade = data / "upgrade"
            upgrade.mkdir(parents=True)
            (upgrade / "list").write_text("")
            records = [tmp / name / "plugin-change" for name in ("first", "second")]
            copy = tmp / "second" / "backups" / "marmot.copy"
            copy.mkdir(parents=True)
            records[0].parent.mkdir()
            records[0].write_text("")
            records[1].write_text(f"own\t{tmp / 'plugin'}\t{copy}\n")
            (upgrade / "plugin-changes").write_text("".join(f"{r}\n" for r in records))
            log = tmp / "put-back"
            ran = self.lib(
                'put_back_change() { basename "$(dirname "${1:-$MA_CHANGE}")" >>"$LOG"; }\n'
                'image_put_back_from() { return 0; }\n'
                'rm() { if [ "$#" -eq 2 ] && [ "$2" = "$MA_CHANGE" ]; then echo "rm: cannot remove" >&2; return 1; fi\n'
                '    command rm "$@"; }\n'
                'HARNESS_TITLE=Hermes MA_UPGRADING=1 MA_CHANGING=1 MA_PREPARED=0 MA_WORK="" MA_STAGED=0\n'
                'finish 1',
                MA_DATA=str(data), MA_UPGRADE=str(upgrade), MA_CORE=str(tmp / "core"), MA_LIB=str(tmp / "lib"),
                MA_CHANGE=str(records[1]), LOG=str(log))
            self.assertEqual(log.read_text().split(), ["second"], ran.stderr)
            self.assertEqual([r.exists() for r in records], [True, True], ran.stderr)
            self.assertTrue(copy.exists(), ran.stderr)
            self.assertTrue((upgrade / "plugin-changes").exists(), ran.stderr)

    def test_a_home_waits_for_a_new_agents_service_to_stop(self):
        """#487: a second try at a first install fails, and the agent's service does not stop: its home, which
        that try kept a copy of, and the service's file stay as they are however often the put back is tried,
        as the core may start on the home at any time. Both go back once the service has stopped."""
        with tempfile.TemporaryDirectory() as tmp:
            tmp = Path(tmp)
            record = tmp / "upgrade/stores/new"
            for folder in (record / "home", tmp / "home", tmp / "units"):
                folder.mkdir(parents=True)
            (record / "where").write_text(f"{tmp / 'home'}\nmarmot-agent-new.service\n")
            (record / "new").write_text("")
            (record / "home/store").write_text("older")
            (tmp / "home/store").write_text("newer")
            (tmp / "units/marmot-agent-new.service").write_text("")
            ran = self.lib(
                'systemctl() { case "$*" in *" show "*) echo "$STATE" ;; esac; }\n'
                'for STATE in deactivating deactivating inactive; do\n'
                '    store_put_back "$RECORD" >/dev/null; echo "$? $(cat "$HOME_DIR/store") $(ls "$MA_SYSTEMD_DIR")"\n'
                'done', OS="Linux", RECORD=str(record), HOME_DIR=str(tmp / "home"),
                MA_SYSTEMD_DIR=str(tmp / "units"))
            self.assertEqual(ran.stdout.splitlines(), ["1 newer marmot-agent-new.service"] * 2 + ["0 older "], ran.stderr)

    def test_a_change_names_this_gateway_only_when_its_path_is_the_same(self):
        """changes_ours compares the settings file a plugin change names with this run's gateway as they
        are written: a backslash in a path is a backslash, not an escape. Before, awk -v read the path
        given, so /profiles/\\141/config.yaml was taken for the gateway /profiles/a/config.yaml."""
        with tempfile.TemporaryDirectory() as tmp:
            tmp = Path(tmp)
            upgrade = tmp / "upgrade"
            upgrade.mkdir()
            record = tmp / "agents" / "a" / "plugin-change"
            record.parent.mkdir(parents=True)
            record.write_text(f"file\t{tmp}/profiles/a/config.yaml\t\n")
            (upgrade / "plugin-changes").write_text(f"{record}\n")
            for gateway, ours in ((f"{tmp}/profiles/a/config.yaml", True), (f"{tmp}/profiles/\\141/config.yaml", False)):
                with self.subTest(gateway=gateway):
                    ran = self.lib('if changes_ours; then echo ours; else echo other; fi',
                                   MA_UPGRADE=str(upgrade), MA_AGENT_DIR=str(record.parent), MA_GATEWAY=gateway)
                    self.assertEqual(ran.stdout.strip(), "ours" if ours else "other", ran.stderr)

    def test_an_upgrade_of_this_harness_is_ours_however_its_parts_are_written(self):
        """upgrade_ours looks each part of the upgrade up in lib_parts, through a pipe, with pipefail on as
        the scripts run: grep reads all of it, so lib_parts never writes into a pipe grep has left. Before,
        grep -q left at the first match, and lib_parts, writing after it, failed with SIGPIPE: the part
        was taken for another harness's, and the run put back an upgrade it was to finish, now and then."""
        with tempfile.TemporaryDirectory() as tmp:
            upgrade = Path(tmp) / "upgrade"
            upgrade.mkdir()
            (upgrade / "list").write_text("core\tpresent\npart\tLICENSE\tpresent\n")
            ran = self.lib("set -o pipefail\n"
                           "lib_parts() { printf 'LICENSE\\n'; sleep 0.2; printf 'install\\n'; }\n"
                           "if upgrade_ours; then echo ours; else echo other; fi",
                           MA_UPGRADE=str(upgrade))
            self.assertEqual(ran.stdout.strip(), "ours", ran.stderr)

    def test_a_plugin_change_that_cannot_go_back_in_place_keeps_the_upgrade(self):
        """A run stopped once it had moved its plugin change into the upgrade's record puts the change
        back in its place as it ends. When it cannot, the upgrade's record is kept, the change in it,
        and not retired with the core put back beside the changed plugin."""
        with tempfile.TemporaryDirectory() as tmp:
            tmp = Path(tmp)
            data = tmp / "data"
            upgrade = data / "upgrade"
            upgrade.mkdir(parents=True)
            (upgrade / "list").write_text("")
            (upgrade / "plugin-change").write_text("")
            # Its place is in a folder that is gone, so it cannot be put there.
            (upgrade / "plugin-change.path").write_text(f"{tmp / 'gone/plugin-change'}\n")
            ran = self.lib(
                'image_put_back_from() { return 0; }\n'
                'MA_UPGRADING=1 MA_CHANGING=0 MA_PREPARED=0 MA_WORK="" MA_STAGED=0\nfinish 1',
                MA_DATA=str(data), MA_UPGRADE=str(upgrade), MA_CORE=str(tmp / "core"), MA_LIB=str(tmp / "lib"))
            self.assertTrue((upgrade / "plugin-change").exists(), ran.stderr)
            self.assertTrue((upgrade / "list").exists(), "the upgrade is still under way")
            self.assertIn("Run this again", ran.stderr)


BUNDLED_CONNECTOR_VERSION = "0.1.0"


class Download(unittest.TestCase):
    """The default: a release download, checked against its SHA256SUMS."""

    def release(self, m: Machine, tamper=False, strip_schema=False, tag="v1.2.3") -> str:
        target = subprocess.run(
            ["bash", "-c", f'. "{HERE}/lib.sh"; OS=$(uname -s); MA_MACHINE=$(uname -m); release_target'],
            capture_output=True, text=True, check=True,
        ).stdout
        folder = m.dir / "releases/download" / tag
        folder.mkdir(parents=True, exist_ok=True)
        subprocess.run(
            [str(ROOT / "tools/release/package.sh"), str(m.core), target, str(folder)],
            check=True, capture_output=True,
        )
        asset = folder / f"marmot-agent-{target}.tar.gz"
        repack = m.dir / "repack-core"
        shutil.rmtree(repack, ignore_errors=True)
        repack.mkdir(parents=True)
        subprocess.run(["tar", "-xzf", str(asset), "-C", str(repack)], check=True)
        tree = repack / f"marmot-agent-{target}"
        # The tests below compare standalone connector releases with the connector bundled in the
        # core archive, so the bundled one carries a fixed version, whatever the checkout's is.
        for rel in ("packages/claude-code/package.json", "packages/openclaw/package.json"):
            pkg = tree / rel
            if pkg.exists():
                data = json.loads(pkg.read_text())
                data["version"] = BUNDLED_CONNECTOR_VERSION
                pkg.write_text(json.dumps(data, indent=2) + "\n")
        if strip_schema:
            schema = tree / "fixtures/socket/schema.json"
            if schema.exists():
                schema.unlink()
        subprocess.run(["tar", "-czf", str(asset), "-C", str(repack), f"marmot-agent-{target}"], check=True)
        shutil.rmtree(repack)
        digest = hashlib.sha256(asset.read_bytes()).hexdigest()
        if tamper:
            digest = ("0" if digest[0] != "0" else "1") + digest[1:]
        (folder / "SHA256SUMS").write_text(f"{digest}  {asset.name}\n")
        return f"file://{m.dir}/releases"

    def connector_release(
        self,
        m: Machine,
        track: str,
        tag: str,
        version: str,
        protocol="marmot.agent-control.v3",
        prerelease=False,
        tamper=False,
        omit_latest=False,
        omit_tarball=False,
    ) -> Path:
        folder = m.dir / "releases/download" / tag
        folder.mkdir(parents=True, exist_ok=True)
        if not omit_tarball:
            subprocess.run(
                [str(ROOT / "tools/release/package_connector.sh"), track, str(folder)],
                check=True, capture_output=True,
            )
            asset = folder / f"marmot-agent-{track}.tar.gz"
            # Stamp the requested version into the packaged connector manifest so tests prove the
            # standalone archive overlaid the connector bundled in the core archive.
            repack = m.dir / f"repack-{tag}"
            shutil.rmtree(repack, ignore_errors=True)
            repack.mkdir(parents=True)
            subprocess.run(["tar", "-xzf", str(asset), "-C", str(repack)], check=True)
            root = repack / f"marmot-agent-{track}"
            if track == "claude-code":
                pkg = root / "packages/claude-code/package.json"
                data = json.loads(pkg.read_text())
                data["version"] = version
                pkg.write_text(json.dumps(data, indent=2) + "\n")
            elif track == "openclaw":
                pkg = root / "packages/openclaw/package.json"
                data = json.loads(pkg.read_text())
                data["version"] = version
                pkg.write_text(json.dumps(data, indent=2) + "\n")
            elif track == "hermes":
                init = root / "python/marmot_hermes/__init__.py"
                before = init.read_text()
                after, count = re.subn(
                    r'^__version__\s*=\s*"[^"]*"',
                    f'__version__ = "{version}"',
                    before,
                    count=1,
                    flags=re.M,
                )
                self.assertEqual(count, 1, "expected __version__ assignment in marmot_hermes/__init__.py")
                init.write_text(after)
            subprocess.run(["tar", "-czf", str(asset), "-C", str(repack), f"marmot-agent-{track}"], check=True)
            shutil.rmtree(repack)
            digest = hashlib.sha256(asset.read_bytes()).hexdigest()
            if tamper:
                digest = ("0" if digest[0] != "0" else "1") + digest[1:]
            (folder / "SHA256SUMS").write_text(f"{digest}  {asset.name}\n")
        if not omit_latest:
            (folder / "latest.json").write_text(json.dumps({
                "track": track,
                "tag": tag,
                "version": version,
                "prerelease": prerelease,
                "socket_protocol": protocol,
            }) + "\n")
        return folder

    def test_download(self):
        m = Machine(self)
        url = self.release(m)
        m.run("codex", *m.args("codex", "--version", "v1.2.3", "--no-service"), env={"MARMOT_AGENT_RELEASES": url})
        core = m.home / ".local/bin/marmot-agent"
        self.assertEqual(core.read_text(), FAKE_CORE)
        self.assertTrue((m.data / "lib/install/codex.sh").is_file())
        self.assertIn("marmot-agent init", "\n".join(m.calls()))

    def test_checksum_mismatch(self):
        m = Machine(self)
        url = self.release(m, tamper=True)
        result = m.run("codex", *m.args("codex", "--version", "v1.2.3", "--no-service"),
                       env={"MARMOT_AGENT_RELEASES": url}, check=False)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("does not match its checksum", result.stderr)
        self.assertFalse((m.home / ".local/bin/marmot-agent").exists())

    def test_explicit_connector_version_overlays_standalone_archive(self):
        for track, check_file, expected in (
            ("claude-code", "packages/claude-code/package.json", '"version": "0.1.1"'),
            ("openclaw", "packages/openclaw/package.json", '"version": "0.1.1"'),
            ("hermes", "python/marmot_hermes/__init__.py", '__version__ = "0.1.1"'),
        ):
            with self.subTest(track=track):
                m = Machine(self)
                url = self.release(m)
                tag = f"{track}-v0.1.1"
                self.connector_release(m, track, tag, "0.1.1", protocol="marmot.agent-control.v3")
                m.run(
                    track,
                    *m.args(track, "--version", "v1.2.3", "--connector-version", tag, "--no-service"),
                    env={"MARMOT_AGENT_RELEASES": url},
                )
                self.assertEqual((m.home / ".local/bin/marmot-agent").read_text(), FAKE_CORE)
                self.assertIn(expected, (m.data / "lib" / check_file).read_text())

    def test_connector_version_checksum_mismatch_leaves_install_untouched(self):
        m = Machine(self)
        url = self.release(m)
        self.connector_release(m, "claude-code", "claude-code-v0.1.1", "0.1.1", tamper=True)
        result = m.run(
            "claude-code",
            *m.args("claude-code", "--version", "v1.2.3", "--connector-version", "claude-code-v0.1.1", "--no-service"),
            env={"MARMOT_AGENT_RELEASES": url},
            check=False,
        )
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("does not match its checksum", result.stderr)
        self.assertFalse((m.home / ".local/bin/marmot-agent").exists())
        self.assertFalse((m.data / "lib").exists())

    def test_connector_version_protocol_mismatch_and_missing_manifest_refused(self):
        for case, kwargs, message in (
            ("mismatch", {"protocol": "marmot.agent-control.v4"}, "speaks marmot.agent-control.v4, but marmot-agent speaks marmot.agent-control.v3"),
            ("missing_latest", {"omit_latest": True}, "declares no socket_protocol in latest.json"),
        ):
            with self.subTest(case=case):
                m = Machine(self)
                url = self.release(m)
                self.connector_release(m, "claude-code", "claude-code-v0.1.1", "0.1.1", **kwargs)
                result = m.run(
                    "claude-code",
                    *m.args("claude-code", "--version", "v1.2.3", "--connector-version", "claude-code-v0.1.1", "--no-service"),
                    env={"MARMOT_AGENT_RELEASES": url},
                    check=False,
                )
                self.assertNotEqual(result.returncode, 0)
                self.assertIn(message, result.stderr)
                self.assertFalse((m.home / ".local/bin/marmot-agent").exists())
                self.assertFalse((m.data / "lib").exists())

    def test_connector_autodiscovery_picks_newest_compatible_newer_than_bundled(self):
        m = Machine(self)
        url = self.release(m)
        self.connector_release(m, "claude-code", "claude-code-v0.2.0", "0.2.0", protocol="marmot.agent-control.v4")
        self.connector_release(m, "claude-code", "claude-code-v0.1.3", "0.1.3", protocol="marmot.agent-control.v3", prerelease=True)
        self.connector_release(m, "claude-code", "claude-code-v0.1.1", "0.1.1", protocol="marmot.agent-control.v3")
        self.connector_release(m, "claude-code", "claude-code-v0.1.2", "0.1.2", protocol="marmot.agent-control.v3")
        api = m.dir / "releases.json"
        api.write_text(json.dumps([
            {"tag_name": "claude-code-v0.2.5-rc.1"},
            {"tag_name": "claude-code-v0.2.0"},
            {"tag_name": "claude-code-v0.1.3"},
            {"tag_name": "claude-code-v0.1.1"},
            {"tag_name": "claude-code-v0.1.2"},
            {"tag_name": "claude-code-v0.0.9"},
            {"tag_name": "v1.2.3"},
        ]))
        result = m.run(
            "claude-code",
            *m.args("claude-code", "--version", "v1.2.3", "--no-service"),
            env={"MARMOT_AGENT_RELEASES": url, "MARMOT_AGENT_RELEASES_API": f"file://{api}"},
        )
        installed_pkg = json.loads((m.data / "lib/packages/claude-code/package.json").read_text())
        self.assertEqual(installed_pkg["version"], "0.1.2")
        self.assertIn("skipping claude-code-v0.2.0", result.stderr)
        self.assertIn("skipping prerelease claude-code-v0.1.3", result.stderr)
        self.assertIn("using standalone claude-code connector release claude-code-v0.1.2", result.stderr)

    def test_staging_channel_installs_the_newest_release_candidate_and_is_kept(self):
        # D-202: --channel staging takes the newest core release, release candidate or stable, and
        # the machine keeps the channel, since its agents share one core, until --channel stable.
        m = Machine(self)
        url = self.release(m, tag="v1.3.0-rc.2")
        self.release(m)
        api = m.dir / "releases.json"
        api.write_text(json.dumps([
            {"tag_name": "v1.2.3"},
            {"tag_name": "v1.3.0-rc.1"},
            {"tag_name": "v1.3.0-rc.2"},
            {"tag_name": "v1.2.4-rc.1"},
            {"tag_name": "v1.3.0-beta.1"},
            {"tag_name": "claude-code-v9.0.0"},
        ]))
        env = {"MARMOT_AGENT_RELEASES": url, "MARMOT_AGENT_RELEASES_API": f"file://{api}"}
        result = m.run("codex", *m.args("codex", "--channel", "staging", "--no-service"), env=env)
        self.assertIn("the staging channel's newest release is v1.3.0-rc.2", result.stdout)
        self.assertIn("downloading marmot-agent v1.3.0-rc.2", result.stdout)
        self.assertEqual((m.data / "channel").read_text(), "staging\n")

        # Run again with no channel, as an upgrade does: it stays on staging.
        result = m.run("codex", *m.args("codex", "--no-service"), env=env)
        self.assertIn("using the staging channel", result.stdout)
        self.assertIn("downloading marmot-agent v1.3.0-rc.2", result.stdout)

        # Another agent on this machine shares the core, so it is on staging too.
        result = m.run("codex", *m.args("codex", "--name", "second", "--no-service"), env=env)
        self.assertIn("downloading marmot-agent v1.3.0-rc.2", result.stdout)

        m.run("codex", *m.args("codex", "--channel", "stable", "--version", "v1.2.3", "--no-service"), env=env)
        self.assertEqual((m.data / "channel").read_text(), "stable\n")

    def test_staging_channel_fails_without_a_releases_index(self):
        # Staging never falls back to an older stable core, which could not open a home that a
        # release candidate's MDK migrated.
        m = Machine(self)
        url = self.release(m)
        result = m.run(
            "codex",
            *m.args("codex", "--channel", "staging", "--no-service"),
            env={"MARMOT_AGENT_RELEASES": url, "MARMOT_AGENT_RELEASES_API": f"file://{m.dir}/missing.json"},
            check=False,
        )
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("could not list the releases", result.stderr)
        self.assertIn("curl: (37)", result.stderr)  # why
        self.assertFalse((m.home / ".local/bin/marmot-agent").exists())
        self.assertFalse((m.data / "channel").exists())

    def test_a_list_of_releases_that_github_refuses_says_to_try_later(self):
        # GitHub refuses an address that has asked too often within the hour. Catches a message that reads
        # as if the installer were broken, when waiting is all it takes (#627).
        m = Machine(self)
        url = self.release(m)
        api = "https://api.example/repos/o/r/releases"
        m.write(m.bin / "curl", f"""#!/usr/bin/env bash
case "$*" in
    *"{api}"*)
        echo "curl: (22) The requested URL returned error: $ANSWER" >&2
        case "$*" in *"--write-out %{{http_code}}"*) printf '%s' "$ANSWER" ;; esac
        exit 22
        ;;
esac
exec "{shutil.which("curl")}" "$@"
""")
        env = {"MARMOT_AGENT_RELEASES": url, "MARMOT_AGENT_RELEASES_API": api}
        for answer, too_often in (("403", True), ("429", True), ("404", False)):
            with self.subTest(answer=answer):
                staging = m.run("codex", *m.args("codex", "--channel", "staging", "--no-service"),
                                env={**env, "ANSWER": answer}, check=False)
                self.assertNotEqual(staging.returncode, 0)
                self.assertIn("could not list the releases", staging.stderr)
                self.assertIn(f"returned error: {answer}", staging.stderr)
                self.assertEqual("60 times an hour" in staging.stderr, too_often)
        # On stable the list only tells whether there is a newer connector than the core's own.
        stable = m.run("claude-code", *m.args("claude-code", "--version", "v1.2.3", "--no-service"),
                       env={**env, "ANSWER": "403"})
        for said in ("returned error: 403", "60 times an hour", "keeping the bundled connector"):
            self.assertIn(said, stable.stderr)

    def test_channel_takes_stable_or_staging(self):
        m = Machine(self)
        result = m.run("codex", *m.args("codex", "--channel", "nightly"), check=False)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("--channel takes stable or staging", result.stderr)

    def test_staging_connector_autodiscovery_takes_release_candidates(self):
        # On staging, a standalone connector release candidate newer than the bundled connector is
        # taken; on stable (test_connector_autodiscovery_picks_newest_compatible_newer_than_bundled)
        # it is skipped.
        m = Machine(self)
        url = self.release(m)
        self.connector_release(m, "claude-code", "claude-code-v0.2.0-rc.3", "0.2.0-rc.3", prerelease=True)
        self.connector_release(m, "claude-code", "claude-code-v0.1.2", "0.1.2")
        api = m.dir / "releases.json"
        api.write_text(json.dumps([
            {"tag_name": "claude-code-v0.1.2"},
            {"tag_name": "claude-code-v0.2.0-rc.3"},
            {"tag_name": "claude-code-v0.1.0-rc.9"},
        ]))
        result = m.run(
            "claude-code",
            *m.args("claude-code", "--channel", "staging", "--version", "v1.2.3", "--no-service"),
            env={"MARMOT_AGENT_RELEASES": url, "MARMOT_AGENT_RELEASES_API": f"file://{api}"},
        )
        self.assertIn("using standalone claude-code connector release claude-code-v0.2.0-rc.3", result.stderr)
        installed_pkg = json.loads((m.data / "lib/packages/claude-code/package.json").read_text())
        self.assertEqual(installed_pkg["version"], "0.2.0-rc.3")

    def test_connector_autodiscovery_keeps_bundled_when_no_newer_standalone(self):
        m = Machine(self)
        url = self.release(m)
        api = m.dir / "releases.json"
        # Neither tag has a tarball on disk: proving auto-discovery skips equal/older standalone releases
        # instead of downloading or downgrading the bundled 0.1.0 connector.
        api.write_text(json.dumps([
            {"tag_name": "claude-code-v0.1.0"},
            {"tag_name": "claude-code-v0.0.9"},
        ]))
        m.run(
            "claude-code",
            *m.args("claude-code", "--version", "v1.2.3", "--no-service"),
            env={"MARMOT_AGENT_RELEASES": url, "MARMOT_AGENT_RELEASES_API": f"file://{api}"},
        )
        installed_pkg = json.loads((m.data / "lib/packages/claude-code/package.json").read_text())
        self.assertEqual(installed_pkg["version"], "0.1.0")

    def test_missing_core_manifest_fails_closed(self):
        # Auto-discovery keeps bundled connector when the core release has no latest.json.
        m = Machine(self)
        url = self.release(m, strip_schema=True)
        self.connector_release(m, "claude-code", "claude-code-v0.2.0", "0.2.0", protocol="marmot.agent-control.v4")
        api = m.dir / "releases.json"
        api.write_text(json.dumps([{"tag_name": "claude-code-v0.2.0"}]))
        m.run(
            "claude-code",
            *m.args("claude-code", "--version", "v1.2.3", "--no-service"),
            env={"MARMOT_AGENT_RELEASES": url, "MARMOT_AGENT_RELEASES_API": f"file://{api}"},
        )
        installed_pkg = json.loads((m.data / "lib/packages/claude-code/package.json").read_text())
        self.assertEqual(installed_pkg["version"], "0.1.0")

        # Explicit --connector-version is refused when the core release declares no socket_protocol.
        m2 = Machine(self)
        url2 = self.release(m2, strip_schema=True)
        self.connector_release(m2, "claude-code", "claude-code-v0.2.0", "0.2.0", protocol="marmot.agent-control.v4")
        res = m2.run(
            "claude-code",
            *m2.args("claude-code", "--version", "v1.2.3", "--connector-version", "claude-code-v0.2.0", "--no-service"),
            env={"MARMOT_AGENT_RELEASES": url2},
            check=False,
        )
        self.assertNotEqual(res.returncode, 0)
        self.assertIn("marmot-agent declares no socket_protocol", res.stderr)
        self.assertFalse((m2.home / ".local/bin/marmot-agent").exists())
        self.assertFalse((m2.data / "lib").exists())

    def test_binary_connector_version_uses_binary_manifest_not_checkout(self):
        # A v4 binary run from this v3 checkout must reject a v3 connector and accept a v4 connector.
        m = Machine(self)
        url = self.release(m)
        self.connector_release(m, "claude-code", "claude-code-v0.1.1", "0.1.1", protocol="marmot.agent-control.v3")
        self.connector_release(m, "claude-code", "claude-code-v0.2.0", "0.2.0", protocol="marmot.agent-control.v4")
        v4_dir = m.dir / "v4-release"
        (v4_dir / "bin").mkdir(parents=True)
        v4_bin = v4_dir / "bin/marmot-agent"
        shutil.copy2(m.core, v4_bin)
        (v4_dir / "latest.json").write_text(json.dumps({"socket_protocol": "marmot.agent-control.v4"}) + "\n")

        bad = m.run(
            "claude-code",
            *m.args("claude-code", "--binary", str(v4_bin), "--connector-version", "claude-code-v0.1.1", "--no-service"),
            env={"MARMOT_AGENT_RELEASES": url},
            check=False,
        )
        self.assertNotEqual(bad.returncode, 0)
        self.assertIn("speaks marmot.agent-control.v3, but marmot-agent speaks marmot.agent-control.v4", bad.stderr)
        self.assertFalse((m.data / "lib").exists())

        m.run(
            "claude-code",
            *m.args("claude-code", "--binary", str(v4_bin), "--connector-version", "claude-code-v0.2.0", "--no-service"),
            env={"MARMOT_AGENT_RELEASES": url},
        )
        installed_pkg = json.loads((m.data / "lib/packages/claude-code/package.json").read_text())
        self.assertEqual(installed_pkg["version"], "0.2.0")

        # A bare --binary with no adjacent latest.json refuses --connector-version instead of reading the checkout.
        m2 = Machine(self)
        url2 = self.release(m2)
        self.connector_release(m2, "claude-code", "claude-code-v0.1.1", "0.1.1", protocol="marmot.agent-control.v3")
        bare = m2.run(
            "claude-code",
            *m2.args("claude-code", "--binary", str(m2.core), "--connector-version", "claude-code-v0.1.1", "--no-service"),
            env={"MARMOT_AGENT_RELEASES": url2},
            check=False,
        )
        self.assertNotEqual(bare.returncode, 0)
        self.assertIn("marmot-agent declares no socket_protocol", bare.stderr)
        self.assertFalse((m2.data / "lib").exists())

    def test_connector_autodiscovery_follows_pagination(self):
        m = Machine(self)
        url = self.release(m)
        self.connector_release(m, "claude-code", "claude-code-v0.1.1", "0.1.1", protocol="marmot.agent-control.v3")
        self.connector_release(m, "claude-code", "claude-code-v0.1.2", "0.1.2", protocol="marmot.agent-control.v3")
        page1 = m.dir / "page1.json"
        page2 = m.dir / "page2.json"
        page1.write_text(json.dumps([{"tag_name": "v1.2.3"}, {"tag_name": "claude-code-v0.1.1"}]))
        page2.write_text(json.dumps([{"tag_name": "claude-code-v0.1.2"}]))
        real_curl = shutil.which("curl")
        self.assertIsNotNone(real_curl)
        m.write(m.bin / "curl", f"""#!/usr/bin/env bash
set -euo pipefail
out="" hdr="" target=""
args=("$@")
i=0
while [ $i -lt ${{#args[@]}} ]; do
    case "${{args[$i]}}" in
        --output) i=$((i + 1)); out="${{args[$i]}}" ;;
        --dump-header) i=$((i + 1)); hdr="${{args[$i]}}" ;;
    esac
    i=$((i + 1))
done
target="${{args[${{#args[@]}}-1]}}"
case "$target" in
    "https://api.example/repos/o/r/releases?per_page=100")
        printf 'HTTP/2 200\\r\\nLink: <https://api.example/repos/o/r/releases?per_page=100&page=2>; rel="next"\\r\\n\\r\\n' > "$hdr"
        cp "{page1}" "$out"
        exit 0
        ;;
    "https://api.example/repos/o/r/releases?per_page=100&page=2")
        printf 'HTTP/2 200\\r\\n\\r\\n' > "$hdr"
        cp "{page2}" "$out"
        exit 0
        ;;
esac
exec "{real_curl}" "$@"
""")
        result = m.run(
            "claude-code",
            *m.args("claude-code", "--version", "v1.2.3", "--no-service"),
            env={"MARMOT_AGENT_RELEASES": url, "MARMOT_AGENT_RELEASES_API": "https://api.example/repos/o/r/releases"},
        )
        installed_pkg = json.loads((m.data / "lib/packages/claude-code/package.json").read_text())
        self.assertEqual(installed_pkg["version"], "0.1.2")
        self.assertIn("using standalone claude-code connector release claude-code-v0.1.2", result.stderr)

    def test_connector_autodiscovery_falls_back_on_download_error_but_fails_on_bad_checksum(self):
        # Missing tarball in discovery warns and falls back to bundled 0.1.0.
        m = Machine(self)
        url = self.release(m)
        self.connector_release(m, "claude-code", "claude-code-v0.1.2", "0.1.2", omit_tarball=True)
        api = m.dir / "releases.json"
        api.write_text(json.dumps([{"tag_name": "claude-code-v0.1.2"}]))
        result = m.run(
            "claude-code",
            *m.args("claude-code", "--version", "v1.2.3", "--no-service"),
            env={"MARMOT_AGENT_RELEASES": url, "MARMOT_AGENT_RELEASES_API": f"file://{api}"},
        )
        installed_pkg = json.loads((m.data / "lib/packages/claude-code/package.json").read_text())
        self.assertEqual(installed_pkg["version"], "0.1.0")
        self.assertIn("could not download", result.stderr)

        # Tampered checksum in discovery still aborts hard.
        m2 = Machine(self)
        url2 = self.release(m2)
        self.connector_release(m2, "claude-code", "claude-code-v0.1.2", "0.1.2", tamper=True)
        api2 = m2.dir / "releases.json"
        api2.write_text(json.dumps([{"tag_name": "claude-code-v0.1.2"}]))
        bad = m2.run(
            "claude-code",
            *m2.args("claude-code", "--version", "v1.2.3", "--no-service"),
            env={"MARMOT_AGENT_RELEASES": url2, "MARMOT_AGENT_RELEASES_API": f"file://{api2}"},
            check=False,
        )
        self.assertNotEqual(bad.returncode, 0)
        self.assertIn("does not match its checksum", bad.stderr)
        self.assertFalse((m2.data / "lib").exists())

    def test_connector_version_validation_and_dry_run(self):
        m = Machine(self)
        r1 = m.run("codex", *m.args("codex", "--connector-version", "claude-code-v0.1.1"), check=False)
        self.assertNotEqual(r1.returncode, 0)
        self.assertIn("takes no --connector-version", r1.stderr)

        r2 = m.run("openclaw", *m.args("openclaw", "--connector-version", "hermes-v0.1.1"), check=False)
        self.assertNotEqual(r2.returncode, 0)
        self.assertIn("must be a openclaw-v<version> release tag", r2.stderr)

        r3 = m.run("claude-code", *m.args("claude-code", "--connector-version", "claude-code-v0.1.1..bad"), check=False)
        self.assertNotEqual(r3.returncode, 0)
        self.assertIn("unsafe character", r3.stderr)

        dry = m.run("claude-code", *m.args("claude-code", "--dry-run", "--connector-version", "claude-code-v0.1.1"))
        self.assertIn("would download marmot-agent-claude-code.tar.gz (claude-code-v0.1.1)", dry.stdout)
        self.assertEqual(m.files(), [])

    def test_unpacked_core_archive_verifies_connector_version(self):
        # Running an installer from an unpacked core archive verifies --connector-version against
        # the protocol declaration inside the archive, without needing a separate latest.json.
        target = subprocess.run(
            ["bash", "-c", f'. "{HERE}/lib.sh"; OS=$(uname -s); MA_MACHINE=$(uname -m); release_target'],
            capture_output=True, text=True, check=True,
        ).stdout
        m = Machine(self)
        dist = m.dir / "dist"
        subprocess.run(
            [str(ROOT / "tools/release/package.sh"), str(m.core), target, str(dist)],
            check=True, capture_output=True,
        )
        unpack = m.dir / "unpacked"
        unpack.mkdir()
        subprocess.run(
            ["tar", "-xzf", str(dist / f"marmot-agent-{target}.tar.gz"), "-C", str(unpack)],
            check=True,
        )
        unpacked_root = unpack / f"marmot-agent-{target}"
        unpacked_install = unpacked_root / "install"

        self.connector_release(m, "claude-code", "claude-code-v0.1.1", "0.1.1", protocol="marmot.agent-control.v3")
        self.connector_release(m, "claude-code", "claude-code-v0.2.0", "0.2.0", protocol="marmot.agent-control.v4")
        releases_url = f"file://{m.dir}/releases"

        # Incompatible connector pin is refused before touching the install.
        bad = m.run(
            "claude-code",
            *m.args("claude-code", "--connector-version", "claude-code-v0.2.0", "--no-service"),
            env={"MARMOT_AGENT_RELEASES": releases_url},
            here=unpacked_install,
            check=False,
        )
        self.assertNotEqual(bad.returncode, 0)
        self.assertIn("speaks marmot.agent-control.v4, but marmot-agent speaks marmot.agent-control.v3", bad.stderr)
        self.assertFalse((m.data / "lib").exists())

        # Compatible connector pin succeeds from the unpacked archive.
        m.run(
            "claude-code",
            *m.args("claude-code", "--connector-version", "claude-code-v0.1.1", "--no-service"),
            env={"MARMOT_AGENT_RELEASES": releases_url},
            here=unpacked_install,
        )
        installed_pkg = json.loads((m.data / "lib/packages/claude-code/package.json").read_text())
        self.assertEqual(installed_pkg["version"], "0.1.1")

        # Stripping protocol metadata from the unpacked archive still fails closed.
        m2 = Machine(self)
        self.connector_release(m2, "claude-code", "claude-code-v0.1.1", "0.1.1", protocol="marmot.agent-control.v3")
        schema = unpacked_root / "fixtures/socket/schema.json"
        if schema.exists():
            schema.unlink()
        missing = m2.run(
            "claude-code",
            *m2.args("claude-code", "--connector-version", "claude-code-v0.1.1", "--no-service"),
            env={"MARMOT_AGENT_RELEASES": f"file://{m2.dir}/releases"},
            here=unpacked_install,
            check=False,
        )
        self.assertNotEqual(missing.returncode, 0)
        self.assertIn("marmot-agent declares no socket_protocol", missing.stderr)
        self.assertFalse((m2.data / "lib").exists())

        # On staging, the script in an unpacked release downloads the newest release instead of
        # installing the core beside it, which may be older than the one a staging machine runs.
        m3 = Machine(self)
        url3 = self.release(m3, tag="v1.3.0-rc.2")
        api = m3.dir / "releases.json"
        api.write_text(json.dumps([{"tag_name": "v1.2.3"}, {"tag_name": "v1.3.0-rc.2"}]))
        staged = m3.run(
            "codex",
            *m3.args("codex", "--channel", "staging", "--no-service"),
            env={"MARMOT_AGENT_RELEASES": url3, "MARMOT_AGENT_RELEASES_API": f"file://{api}"},
            here=unpacked_install,
        )
        self.assertIn("downloading marmot-agent v1.3.0-rc.2", staged.stdout)
        self.assertNotIn("installing the marmot-agent beside this script", staged.stdout)

    def test_default_download_rollover_verifies_against_downloaded_archive(self):
        # If /releases/latest/download rolls over to a newer protocol after the archive and
        # SHA256SUMS are fetched, compatibility checks still use the downloaded archive's protocol.
        target = subprocess.run(
            ["bash", "-c", f'. "{HERE}/lib.sh"; OS=$(uname -s); MA_MACHINE=$(uname -m); release_target'],
            capture_output=True, text=True, check=True,
        ).stdout
        m = Machine(self)
        latest_dir = m.dir / "releases/latest/download"
        latest_dir.mkdir(parents=True, exist_ok=True)
        subprocess.run(
            [str(ROOT / "tools/release/package.sh"), str(m.core), target, str(latest_dir)],
            check=True, capture_output=True,
        )
        asset = latest_dir / f"marmot-agent-{target}.tar.gz"
        digest = hashlib.sha256(asset.read_bytes()).hexdigest()
        (latest_dir / "SHA256SUMS").write_text(f"{digest}  {asset.name}\n")
        # Simulate latest.json belonging to the next release (v4) after rollover.
        (latest_dir / "latest.json").write_text(json.dumps({
            "track": "marmot-agent",
            "tag": "v2.0.0",
            "version": "2.0.0",
            "socket_protocol": "marmot.agent-control.v4",
        }) + "\n")

        self.connector_release(m, "claude-code", "claude-code-v0.1.1", "0.1.1", protocol="marmot.agent-control.v3")
        self.connector_release(m, "claude-code", "claude-code-v0.2.0", "0.2.0", protocol="marmot.agent-control.v4")
        releases_url = f"file://{m.dir}/releases"

        # v4 connector must be refused because the downloaded archive speaks v3, even though latest.json says v4.
        bad = m.run(
            "claude-code",
            *m.args("claude-code", "--connector-version", "claude-code-v0.2.0", "--no-service"),
            env={"MARMOT_AGENT_RELEASES": releases_url},
            check=False,
        )
        self.assertNotEqual(bad.returncode, 0)
        self.assertIn("speaks marmot.agent-control.v4, but marmot-agent speaks marmot.agent-control.v3", bad.stderr)
        self.assertFalse((m.data / "lib").exists())

        # v3 connector succeeds against the downloaded v3 archive despite the rolled-over v4 latest.json.
        m.run(
            "claude-code",
            *m.args("claude-code", "--connector-version", "claude-code-v0.1.1", "--no-service"),
            env={"MARMOT_AGENT_RELEASES": releases_url},
        )
        installed_pkg = json.loads((m.data / "lib/packages/claude-code/package.json").read_text())
        self.assertEqual(installed_pkg["version"], "0.1.1")

    def test_lock_is_current_on_darwin_uses_fstat(self):
        # On macOS, stat(/dev/fd/9) reports devfs st_dev so `[ /dev/fd/9 -ef "$file" ]` is always
        # false. Verify the non-Linux perl fstat(9) path succeeds for the open lock file and fails
        # once that file is unlinked and replaced.
        m = Machine(self)
        lock = m.dir / "install.lock"
        script = (
            '. "$1"; OS=Darwin; '
            'exec 9>>"$2"; '
            'lock_is_current "$2" || exit 10; '
            'rm -f "$2"; : >"$2"; '
            '! lock_is_current "$2" || exit 11'
        )
        subprocess.run(
            ["bash", "-c", script, "_", str(HERE / "lib.sh"), str(lock)],
            check=True,
        )

    def test_launchd_bootout_waits_for_unload_before_returning(self):
        # launchctl bootout returns asynchronously on macOS while launchd is still tearing down
        # the service. Verify launchd_bootout polls `launchctl print` until it fails, and fails
        # cleanly when the service stays loaded past MA_BOOTOUT_WAIT.
        m = Machine(self)
        counter = m.dir / "print-count"
        launchctl = m.bin / "launchctl"
        launchctl.write_text(
            f"""#!/bin/sh
echo "launchctl $*" >> "{m.log}"
case "$1" in
    bootout) exit 0 ;;
    print)
        n=$(cat "{counter}" 2>/dev/null || echo 0)
        n=$((n + 1))
        echo "$n" > "{counter}"
        [ "$n" -le "${{STAY_LOADED:-2}}" ] && exit 0
        exit 113 ;;
esac
exit 0
"""
        )
        launchctl.chmod(0o755)
        env = {**os.environ, "PATH": f"{m.bin}:{os.environ['PATH']}"}
        subprocess.run(
            ["bash", "-c", '. "$1"; launchd_bootout org.marmot.marmot-agent.hermes', "_", str(HERE / "lib.sh")],
            env=env,
            check=True,
        )
        self.assertEqual(int(counter.read_text().strip()), 3)

        counter.unlink()
        timeout = subprocess.run(
            ["bash", "-c", '. "$1"; MA_BOOTOUT_WAIT=1 launchd_bootout org.marmot.marmot-agent.hermes', "_", str(HERE / "lib.sh")],
            env={**env, "STAY_LOADED": "999"},
            check=False,
        )
        self.assertNotEqual(timeout.returncode, 0)


def verify_units(test: unittest.TestCase, units: list) -> None:
    """Has systemd read the units, where this machine can."""
    analyze = shutil.which("systemd-analyze")
    if not analyze:
        return
    result = subprocess.run([analyze, "verify", *map(str, units)], capture_output=True, text=True)
    # A unit another one names, such as the core for its connector, is found beside it; nothing else
    # systemd says about the machine itself counts.
    problems = [line for line in result.stderr.splitlines() if any(str(u) in line for u in units)]
    test.assertEqual(problems, [], result.stderr)


if __name__ == "__main__":
    unittest.main()
