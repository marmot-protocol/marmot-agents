#!/usr/bin/env bash
# Install marmot-agent with OpenRig, driven over ACP by the core: the core runs `rig acp serve`, and
# what you send goes to one member of your running team, as a task. OpenRig must already be installed, as
# `rig` on your PATH, with a team started. Run with --help for the options. The shared part is in lib.sh.
set -euo pipefail
# shellcheck source=lib.sh
. "$(dirname "${BASH_SOURCE[0]}")/lib.sh"

HARNESS=openrig
HARNESS_TITLE=OpenRig
HARNESS_KIND=builtin
HARNESS_OPTIONS="to"
HARNESS_SUPPORT=""
# Each team member works in the folder its team gives it.
HARNESS_OWN_FOLDER=1
# The release the driver was built and recorded against (fixtures/recordings/acp/openrig).
RIG_TESTED=0.8.4
RIG_START="rig up starter --cwd FOLDER (its starter team, in your project's folder)"
RIG_HOW="Install it (npm install -g @openrig/cli, then rig setup; see https://github.com/mvschwarz/openrig), start a team, such as with: $RIG_START, then run this again."

harness_check() {
    RIG=$(harness_program rig) || {
        RIG=rig
        missing "OpenRig (rig)" "$RIG_HOW"
        return 0
    }
    check_version "$RIG" "$RIG_TESTED" "$RIG_HOW"
    # An agent that is updated keeps the member its settings name, and needs no team running for it.
    if [ "$MA_FIRST" -eq 1 ] || [ -n "$TO_GIVEN" ]; then check_receiver; fi
}

# Settles which team member receives what is sent. OpenRig takes a task for a member it does not have
# and leaves it waiting for ever, so a mistyped name must stop here. Asked of the OpenRig the service
# will use, whatever this shell names.
check_receiver() {
    local seats seat default="" names=()
    seats=$(env -u OPENRIG_URL -u OPENRIG_HOME "$RIG" ps --nodes -A --json --limit 1000 \
        --fields canonicalSessionName,sessionStatus 2>/dev/null) || {
        missing "a running OpenRig" "Start your team, which starts it too, such as with: $RIG_START, then run this again."
        return 0
    }
    # One "member@team status" on each line, whatever spacing the JSON has.
    seats=$(printf '%s' "$seats" | tr -d '[:space:]' | tr '{' '\n' |
        sed -n 's/^"canonicalSessionName":"\([^"]*\)","sessionStatus":"\([^"]*\)".*/\1 \2/p')
    [ -n "$seats" ] || {
        missing "an OpenRig team" "Start one, such as with: $RIG_START, then run this again."
        return 0
    }
    while IFS= read -r seat; do names+=("${seat% *}"); done <<<"$seats"
    if [ -z "$TO" ]; then
        default=$(env -u OPENRIG_URL -u OPENRIG_HOME "$RIG" config get acp.to 2>/dev/null) || default=""
        if can_ask; then
            say "Your OpenRig team members:"
            printf '    %s\n' "${names[@]}"
            TO=$(ask "Which one receives your messages, such as the team's lead" "$default")
        else
            TO=$default
        fi
    fi
    if [ -z "$TO" ]; then
        missing "the team member who receives your messages" "Give one with --to. OpenRig has:" "${names[@]}"
    elif ! printf '%s\n' "${names[@]}" | grep -qxF -- "$TO"; then
        missing "a team member called $TO" "Give another with --to. OpenRig has:" "${names[@]}"
    elif ! printf '%s\n' "$seats" | grep -qxF -- "$TO running"; then
        warn "$TO is not running: what you send waits until you start its team, with: rig up ${TO#*@} --existing"
    fi
}

harness_prepare() { :; }

# The start script talks to the OpenRig checked above too, whatever the shell that runs it names:
# OpenRig takes an empty value as none.
harness_env() {
    say "OPENRIG_URL="
    say "OPENRIG_HOME="
}

harness_settings() {
    say "[acp]"
    say "name = \"openrig\""
    say "command = [$(toml_str "$RIG"), \"acp\", \"serve\", \"--to\", $(toml_str "$TO")]"
    say "cwd = $(toml_str "$CWD")"
}

# One line about the harness for the welcome the agent sends its owner (write_welcome).
harness_note() {
    say "What you send goes to one member of your OpenRig team, as a task; each task shows who has it. A message sent while the team works waits its turn. **Stop** only stops me waiting for the task: the team carries on with it."
}

main "$@"
