#!/bin/sh
# Run Pi in a throwaway container, on standard input and output, in the current folder.
#
#   tools/pi/pi.sh <model-key-file> <state-folder> [pi arguments...]
#
# For example, as a driver or a recorder starts it:
#   tools/pi/pi.sh <key> <state> --mode rpc
#
# - The current folder is mounted at the same path, and Pi works there, so it must not hold the
#   state folder or the key file, nor be inside the state folder: the script refuses to start if it
#   does, symbolic links resolved, since that mount would hand Pi every chat's sessions and the key.
#   Nor may it hold or be inside MARMOT_AGENT_DATA, the folder of every agent, when that is set.
# - The state folder holds what Pi keeps between runs: its settings and its sessions. Give the
#   same one each time for sessions to be resumed. It is created if missing. When MARMOT_AGENT_CHAT
#   names a chat (the driver sets it, as lowercase hex), only that chat's own folder inside it is
#   mounted, so one chat's Pi cannot read another chat's sessions. When the last argument is
#   `--version`, as when the driver asks Pi its version, an empty folder is mounted in its place.
# - MARMOT_AGENT_PI_EXTENSION, when set (the driver sets it), names one file, the driver's own Pi
#   extension, which is mounted read-only at the name given, so that `--extension <it>` loads it. It
#   must be an ordinary file outside the state folder.
# - MARMOT_AGENT_HOME, when set (install/pi.sh --container sets it), names the agent's home. The folder
#   where the core puts the files people send in the chat that MARMOT_AGENT_CHAT names, which is outside
#   that home, is then mounted read-only at the same path, so that Pi can open a file by the path a
#   prompt gives. No other chat's files are, and none at all when no chat is named.
# - The model key is mounted read-only. It is never built into the image, never put in an
#   environment variable, and never written anywhere.
# - Docker keeps no log of the container: what Pi writes holds prompts, replies and tool output.
# - The container runs as the calling user, so files Pi writes belong to them, and is removed when
#   Pi exits. Closing standard input stops Pi; so does SIGTERM, HUP or INT to this script. A chat's
#   container is named after its state folder, and one left running by a script that was killed
#   outright is removed when that chat's Pi next starts.
#
# MODEL_BASE_URL and MODEL_NAME, both required, name the endpoint and the model; PI_IMAGE the image.
set -eu
[ $# -ge 2 ] || { sed -n '2,33p' "$0"; exit 2; }
here=$(cd "$(dirname "$0")" && pwd)
key=$(realpath "$1"); state=$(realpath -m "$2"); shift 2
image=${PI_IMAGE:-marmot-agents-pi}
work=$(pwd -P)
inside() { case "$1/" in "${2%/}"/*) return 0 ;; esac; return 1; }
if inside "$state" "$work" || inside "$work" "$state"; then
    echo "error: the state folder and the working folder must not hold one another" >&2; exit 2
fi
if inside "$key" "$work"; then
    echo "error: the model key file must not be inside the working folder" >&2; exit 2
fi
# MARMOT_AGENT_DATA, which the installer sets, names the folder that holds every agent: the work folder
# must neither hold it nor be inside it, so it cannot reach another agent's keys either.
if [ -n "${MARMOT_AGENT_DATA:-}" ]; then
    data=$(realpath -m "$MARMOT_AGENT_DATA")
    if inside "$work" "$data" || inside "$data" "$work"; then
        echo "error: the work folder and the agents' folder must not hold one another" >&2; exit 2
    fi
fi
# The driver's extension, one file, read-only: never the state folder or anything in it.
# It is mounted at the name the driver gave, which `--extension` names, even when that name passes
# through a link, as a temporary folder can.
extension=""
extension_at=""
if [ -n "${MARMOT_AGENT_PI_EXTENSION:-}" ]; then
    extension_at=$(realpath -s "$MARMOT_AGENT_PI_EXTENSION")
    extension=$(realpath "$MARMOT_AGENT_PI_EXTENSION")
    [ -f "$extension" ] || { echo "error: MARMOT_AGENT_PI_EXTENSION must name a file" >&2; exit 2; }
    if inside "$extension" "$state"; then
        echo "error: the extension must not be inside the state folder" >&2; exit 2
    fi
fi
# There is no default model endpoint or model (D-100): the installer, a test or a person names both.
[ -n "${MODEL_BASE_URL:-}" ] || { echo "error: set MODEL_BASE_URL to an OpenAI-compatible model endpoint; there is no default" >&2; exit 2; }
[ -n "${MODEL_NAME:-}" ] || { echo "error: set MODEL_NAME to the model to use; there is no default" >&2; exit 2; }
run="$$-$(date +%s%N)"
name="pi-$run"
if [ -n "${MARMOT_AGENT_CHAT:-}" ]; then
    case $MARMOT_AGENT_CHAT in
        *[!0-9a-f]*) echo "error: MARMOT_AGENT_CHAT must be lowercase hex" >&2; exit 2 ;;
    esac
    state="$state/chats/$MARMOT_AGENT_CHAT"
    name="pi-chat-$(printf '%s' "$state" | sha256sum | cut -c1-32)"
fi
# This run's own files: the container's id once Docker has created it, and for `--version`, which
# needs no state, an empty folder to mount instead.
own=$(mktemp -d)
cid="$own/cid"
last=""
for last in "$@"; do :; done
if [ "$last" = "--version" ]; then
    state="$own/state"
fi
# A container outlives the `docker run` that started it if that is killed, so remove it when this
# script ends, however it ends short of SIGKILL. It is found by a label of this run's own, not by
# name: the chat's next Pi may already have taken the name. A container Docker is still creating
# is not listed yet, so if `docker run` has started and not exited, wait (a few seconds at most)
# until it has written the container's id. `docker run` runs in the background and the script
# waits for it, because a shell runs a trap only once its foreground command has returned.
pid=""
cleanup() {
    if [ -n "$pid" ]; then
        tries=0
        while [ ! -s "$cid" ] && [ "$tries" -lt 80 ] && kill -0 "$pid" 2>/dev/null; do
            sleep 0.1; tries=$((tries + 1))
        done
    fi
    ids=$(docker ps -aq --filter "label=marmot-agents.pi.run=$run" 2>/dev/null) || true
    [ -z "$ids" ] || docker rm -f $ids >/dev/null 2>&1 || true
    rm -rf "$own"
}
trap cleanup EXIT
trap 'exit 129' HUP
trap 'exit 130' INT
trap 'exit 143' TERM

# The files people sent in this chat, read-only: the chat's own folder in the one the core stages files
# in (`Inbox` in crates/marmot-agent/src/files.rs). Asking Pi its version needs none.
own_folder() {
    if [ -L "$1" ]; then
        echo "error: the folder of received files must not be a symlink" >&2; exit 2
    fi
    # The core, or another chat's Pi, can make it at the same moment.
    [ -e "$1" ] || mkdir -m 0700 "$1" 2>/dev/null || true
    if [ -L "$1" ] || [ ! -d "$1" ] || [ ! -O "$1" ]; then
        echo "error: the folder of received files must be an owned directory" >&2; exit 2
    fi
}
inbox=""
if [ -n "${MARMOT_AGENT_HOME:-}" ] && [ -n "${MARMOT_AGENT_CHAT:-}" ] && [ "$last" != "--version" ]; then
    agent_home=$(realpath -m "$MARMOT_AGENT_HOME")
    # As the core does, a runtime folder that is not absolute is passed over.
    inbox_base=${XDG_RUNTIME_DIR:-}
    case $inbox_base in /*) ;; *) inbox_base=${TMPDIR:-/tmp} ;; esac
    inbox="${inbox_base%/}/marmot-agent-inbox-$(printf %s "$agent_home" | sha256sum | cut -c1-16)"
    case $inbox in *,*) echo "error: the inbound attachment inbox path must not contain a comma" >&2; exit 2 ;; esac
    own_folder "$inbox"
    inbox_real=$(realpath "$inbox")
    if inside "$inbox_real" "$agent_home" || inside "$agent_home" "$inbox_real"; then
        echo "error: the inbound attachment inbox must stay outside the agent's home" >&2; exit 2
    fi
    if [ -n "${MARMOT_AGENT_DATA:-}" ]; then
        if inside "$inbox_real" "$data" || inside "$data" "$inbox_real"; then
            echo "error: the inbound attachment inbox must stay outside MARMOT_AGENT_DATA" >&2; exit 2
        fi
    fi
    chmod 0700 "$inbox"
    inbox="$inbox/$MARMOT_AGENT_CHAT"
    own_folder "$inbox"
    chmod 0700 "$inbox"
fi

docker image inspect "$image" >/dev/null 2>&1 || docker build -q -t "$image" "$here" >&2
mkdir -p "$state"
# A chat's container left over from a run whose script was killed outright, as SIGKILL does.
docker rm -f "$name" >/dev/null 2>&1 || true
# A command run in the background reads /dev/null unless told otherwise: hand it this script's
# standard input explicitly.
exec 3<&0
docker run --rm -i --name "$name" --label "marmot-agents.pi.run=$run" --cidfile "$cid" \
    --log-driver=none \
    --user "$(id -u):$(id -g)" \
    -v "$key:/run/secrets/model_key:ro" \
    -v "$state:/state" \
    -v "$work:$work" -w "$work" \
    ${extension:+-v "$extension:$extension_at:ro"} \
    ${inbox:+--mount "type=bind,source=$inbox,target=$inbox,readonly"} \
    -e MODEL_BASE_URL="$MODEL_BASE_URL" \
    -e MODEL_NAME="$MODEL_NAME" \
    -e THINKING="${THINKING:-low}" \
    "$image" pi "$@" <&3 3<&- &
pid=$!
exec 3<&-
status=0
wait "$pid" || status=$?
exit "$status"
